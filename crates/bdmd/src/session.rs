use bdm_core::config::Config;
use bdm_core::sessions::{SessionEntry, SessionKind};
use bdm_core::users::UserEntry;
use std::ffi::CString;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};

struct SystemAccount {
    username: String,
    uid: u32,
    gid: u32,
}

fn lookup_account(username: &str) -> Result<SystemAccount, String> {
    let c_name = CString::new(username).map_err(|_| "invalid account name")?;
    unsafe {
        let pw = libc::getpwnam(c_name.as_ptr());
        if pw.is_null() {
            return Err(format!("account '{username}' not found in /etc/passwd"));
        }
        Ok(SystemAccount {
            username: username.to_string(),
            uid: (*pw).pw_uid,
            gid: (*pw).pw_gid,
        })
    }
}

/// Attach /dev/tty<vt> as the controlling terminal for the new session leader
/// and transfer ownership to uid:gid before dropping privileges.
/// Leaves stdout/stderr attached to systemd's journal for diagnostics.
unsafe fn attach_controlling_tty(tty_cstr: &CString, uid: u32, gid: u32) {
    unsafe {
        libc::setsid();
        let fd = libc::open(tty_cstr.as_ptr(), libc::O_RDWR);
        if fd >= 0 {
            let _ = libc::ioctl(fd, libc::TIOCSCTTY as libc::c_ulong, 0);
            let _ = libc::fchown(fd, uid, gid);
            let _ = libc::dup2(fd, 0);
            if fd > 2 {
                libc::close(fd);
            }
        }
    }
}

fn resolve_greeter_command(cfg: &Config, acct: &SystemAccount, greeter_home: &str) -> Vec<String> {
    if cfg.compositor.command.is_some() || cfg.compositor.kind.to_lowercase() != "hyprland" {
        return cfg.compositor.resolved_command();
    }

    let lua_cfg = "/etc/bdm/greeter-hyprland.lua";
    if std::path::Path::new(lua_cfg).exists() {
        let runtime_dir = format!("/run/user/{}", acct.uid);
        let probe_runtime = if std::path::Path::new(&runtime_dir).exists() {
            runtime_dir
        } else {
            greeter_home.to_string()
        };
        let uid = acct.uid;
        let gid = acct.gid;

        let mut probe = Command::new("Hyprland");
        probe
            .args(["--verify-config", "-c", lua_cfg])
            .env_clear()
            .env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/bin:/bin")
            .env("HOME", greeter_home)
            .env("XDG_RUNTIME_DIR", &probe_runtime);
        unsafe {
            probe.pre_exec(move || {
                if libc::setgid(gid) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::setuid(uid) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }

        match probe.output() {
            Ok(out) => {
                let combined = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                if combined.contains("config ok") {
                    eprintln!("bdmd: detected Lua-config Hyprland; using {lua_cfg}");
                    return vec!["Hyprland".into(), "--config".into(), lua_cfg.into()];
                }
                eprintln!(
                    "bdmd: Hyprland Lua config probe did not report 'config ok' (status={:?}), falling back to .conf",
                    out.status.code()
                );
            }
            Err(e) => {
                eprintln!("bdmd: Hyprland Lua config probe failed ({e}), falling back to .conf");
            }
        }
    }

    cfg.compositor.resolved_command()
}

/// Spawns the configured Wayland compositor hosting bdm-greeter under the
/// unprivileged greeter account on the assigned VT.
pub fn spawn_greeter_compositor(
    cfg: &Config,
    pam_env: &[(String, String)],
) -> Result<Child, String> {
    let acct = lookup_account(&cfg.daemon.greeter_user)?;
    let vt = cfg.daemon.vt;
    let tty_cstr = CString::new(format!("/dev/tty{vt}")).map_err(|_| "invalid tty path")?;
    let c_user = CString::new(acct.username.as_str()).map_err(|_| "invalid greeter username")?;

    // Ensure greeter has a writable home directory for Hyprland/GTK/WebKit caches.
    let greeter_home = "/var/lib/bdm/greeter";
    for sub in [
        greeter_home,
        "/var/lib/bdm/greeter/.config",
        "/var/lib/bdm/greeter/.config/dconf",
        "/var/lib/bdm/greeter/.cache",
        "/var/lib/bdm/greeter/.local",
        "/var/lib/bdm/greeter/.local/share",
    ] {
        let _ = std::fs::create_dir_all(sub);
        if let Ok(c_sub) = CString::new(sub) {
            unsafe {
                let _ = libc::chown(c_sub.as_ptr(), acct.uid, acct.gid);
                let _ = libc::chmod(c_sub.as_ptr(), 0o700);
            }
        }
    }

    let args = resolve_greeter_command(cfg, &acct, greeter_home);
    eprintln!("bdmd: launching greeter compositor: {args:?}");

    let mut cmd = Command::new(&args[0]);
    if args.len() > 1 {
        cmd.args(&args[1..]);
    }

    cmd.env_clear()
        .env("HOME", greeter_home)
        .env("XDG_CONFIG_HOME", format!("{greeter_home}/.config"))
        .env("XDG_CACHE_HOME", format!("{greeter_home}/.cache"))
        .env("XDG_DATA_HOME", format!("{greeter_home}/.local/share"))
        .env("USER", &acct.username)
        .env("LOGNAME", &acct.username)
        .env("SHELL", "/bin/sh")
        .env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/bin:/bin")
        .env("BDM_SOCKET", &cfg.daemon.socket_path)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XDG_SESSION_CLASS", "greeter")
        .env("XDG_SEAT", "seat0")
        .env("XDG_VTNR", vt.to_string())
        .env("XDG_RUNTIME_DIR", format!("/run/user/{}", acct.uid))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path=/run/user/{}/bus", acct.uid),
        )
        .current_dir(greeter_home);

    for (k, v) in pam_env {
        cmd.env(k, v);
    }

    let uid = acct.uid;
    let gid = acct.gid;

    unsafe {
        cmd.pre_exec(move || {
            attach_controlling_tty(&tty_cstr, uid, gid);
            if libc::initgroups(c_user.as_ptr(), gid) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::setgid(gid) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::setuid(uid) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    cmd.spawn()
        .map_err(|e| format!("failed to spawn greeter compositor '{}': {}", args[0], e))
}

/// Launches either a Wayland or X11 user session with dropped privileges and proper XDG/PAM env.
pub fn spawn_user_session(
    user: &UserEntry,
    session: &SessionEntry,
    vt: u32,
    pam_env: &[(String, String)],
) -> Result<Child, String> {
    let session_type = match session.kind {
        SessionKind::Wayland => "wayland",
        SessionKind::X11 => "x11",
    };

    let mut cmd = match session.kind {
        SessionKind::Wayland => {
            let mut c = Command::new(&user.shell);
            c.arg("-l").arg("-c").arg(&session.exec);
            c
        }
        SessionKind::X11 => {
            // Wrap X11 desktop session via xinit on the assigned VT
            let mut c = Command::new("xinit");
            c.arg(&user.shell)
                .arg("-l")
                .arg("-c")
                .arg(&session.exec)
                .arg("--")
                .arg(format!("vt{vt}"))
                .arg("-keeptty");
            c
        }
    };

    cmd.env_clear()
        .env("HOME", &user.home)
        .env("USER", &user.username)
        .env("LOGNAME", &user.username)
        .env("SHELL", &user.shell)
        .env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/bin:/bin")
        .env("DESKTOP_SESSION", &session.id)
        .env("XDG_SESSION_TYPE", session_type)
        .env("XDG_SESSION_CLASS", "user")
        .env("XDG_SEAT", "seat0")
        .env("XDG_VTNR", vt.to_string())
        .env("XDG_CONFIG_DIRS", "/etc/xdg")
        .env("XDG_DATA_DIRS", "/usr/local/share:/usr/share")
        .env("XDG_RUNTIME_DIR", format!("/run/user/{}", user.uid))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path=/run/user/{}/bus", user.uid),
        )
        .current_dir(&user.home);

    if let Some(desktops) = &session.desktop_names {
        cmd.env("XDG_CURRENT_DESKTOP", desktops);
        cmd.env(
            "XDG_SESSION_DESKTOP",
            desktops.split(';').next().unwrap_or(desktops),
        );
    }

    for (k, v) in pam_env {
        cmd.env(k, v);
    }

    let uid = user.uid;
    let gid = user.gid;
    let c_user = CString::new(user.username.as_str()).map_err(|_| "invalid username")?;
    let tty_cstr = CString::new(format!("/dev/tty{vt}")).map_err(|_| "invalid tty path")?;

    unsafe {
        cmd.pre_exec(move || {
            attach_controlling_tty(&tty_cstr, uid, gid);
            if libc::initgroups(c_user.as_ptr(), gid) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::setgid(gid) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            if libc::setuid(uid) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }

    cmd.spawn()
        .map_err(|e| format!("failed to launch session '{}': {}", session.name, e))
}
