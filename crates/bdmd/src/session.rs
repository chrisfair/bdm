use bdm_core::config::Config;
use bdm_core::sessions::{SessionEntry, SessionKind};
use bdm_core::users::UserEntry;
use std::ffi::CString;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SystemAccount {
    pub username: String,
    pub uid: u32,
    pub gid: u32,
}

pub(crate) fn lookup_account(username: &str) -> Result<SystemAccount, String> {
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
            let _ = libc::ioctl(fd, libc::TIOCSCTTY as libc::c_ulong, 1);
            let _ = libc::fchown(fd, uid, gid);
            let _ = libc::dup2(fd, 0);
            if fd > 2 {
                libc::close(fd);
            }
        }
    }
}

pub(crate) fn parse_hyprland_verify_output(stdout: &[u8], stderr: &[u8]) -> bool {
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(stdout),
        String::from_utf8_lossy(stderr)
    );
    combined.contains("config ok")
}

pub(crate) fn resolve_greeter_command(
    cfg: &Config,
    acct: &SystemAccount,
    greeter_home: &str,
) -> Vec<String> {
    resolve_greeter_command_with(
        cfg,
        acct,
        greeter_home,
        "Hyprland",
        "/etc/bdm/greeter-hyprland.lua",
    )
}

pub(crate) fn resolve_greeter_command_with(
    cfg: &Config,
    acct: &SystemAccount,
    greeter_home: &str,
    hyprland_bin: &str,
    lua_cfg: &str,
) -> Vec<String> {
    if cfg.compositor.command.is_some() || cfg.compositor.kind.to_lowercase() != "hyprland" {
        return cfg.compositor.resolved_command();
    }

    if std::path::Path::new(lua_cfg).exists() {
        let runtime_dir = format!("/run/user/{}", acct.uid);
        let probe_runtime = if std::path::Path::new(&runtime_dir).exists() {
            runtime_dir
        } else {
            greeter_home.to_string()
        };
        let uid = acct.uid;
        let gid = acct.gid;

        let mut probe = Command::new(hyprland_bin);
        probe
            .args(["--verify-config", "-c", lua_cfg])
            .env_clear()
            .env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/bin:/bin")
            .env("HOME", greeter_home)
            .env("XDG_RUNTIME_DIR", &probe_runtime);
        unsafe {
            probe.pre_exec(move || {
                if libc::geteuid() == 0 {
                    if libc::setgid(gid) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                    if libc::setuid(uid) != 0 {
                        return Err(std::io::Error::last_os_error());
                    }
                }
                Ok(())
            });
        }

        match probe.output() {
            Ok(out) => {
                if parse_hyprland_verify_output(&out.stdout, &out.stderr) {
                    eprintln!("bdmd: detected Lua-config Hyprland; using {lua_cfg}");
                    return vec![hyprland_bin.into(), "--config".into(), lua_cfg.into()];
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

pub(crate) fn build_greeter_command(
    args: &[String],
    acct: &SystemAccount,
    greeter_home: &str,
    cfg: &Config,
    pam_env: &[(String, String)],
) -> Command {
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
        .env("XDG_VTNR", cfg.daemon.vt.to_string())
        .env("GTK_THEME", "Adwaita:dark")
        .env("XDG_RUNTIME_DIR", format!("/run/user/{}", acct.uid))
        .env(
            "DBUS_SESSION_BUS_ADDRESS",
            format!("unix:path=/run/user/{}/bus", acct.uid),
        )
        .current_dir(greeter_home);

    for (k, v) in pam_env {
        cmd.env(k, v);
    }
    cmd
}

pub(crate) fn ensure_greeter_home_dirs(greeter_home: &str, uid: u32, gid: u32) {
    let subdirs = [
        greeter_home.to_string(),
        format!("{greeter_home}/.config"),
        format!("{greeter_home}/.config/dconf"),
        format!("{greeter_home}/.cache"),
        format!("{greeter_home}/.local"),
        format!("{greeter_home}/.local/share"),
    ];
    for sub in &subdirs {
        let _ = std::fs::create_dir_all(sub);
        if let Ok(c_sub) = CString::new(sub.as_str()) {
            unsafe {
                if libc::geteuid() == 0 {
                    let _ = libc::chown(c_sub.as_ptr(), uid, gid);
                }
                let _ = libc::chmod(c_sub.as_ptr(), 0o700);
            }
        }
    }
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
    ensure_greeter_home_dirs(greeter_home, acct.uid, acct.gid);

    let args = resolve_greeter_command(cfg, &acct, greeter_home);
    eprintln!("bdmd: launching greeter compositor: {args:?}");

    let mut cmd = build_greeter_command(&args, &acct, greeter_home, cfg, pam_env);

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

pub(crate) fn build_user_command(
    user: &UserEntry,
    session: &SessionEntry,
    vt: u32,
    pam_env: &[(String, String)],
) -> Command {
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
    cmd
}

/// Launches either a Wayland or X11 user session with dropped privileges and proper XDG/PAM env.
pub fn spawn_user_session(
    user: &UserEntry,
    session: &SessionEntry,
    vt: u32,
    pam_env: &[(String, String)],
) -> Result<Child, String> {
    let mut cmd = build_user_command(user, session, vt, pam_env);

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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn env_map(cmd: &Command) -> HashMap<String, String> {
        cmd.get_envs()
            .filter_map(|(k, v)| Some((k.to_string_lossy().into_owned(), v?.to_string_lossy().into_owned())))
            .collect()
    }

    #[test]
    fn lookup_account_works_for_root_and_rejects_missing_or_nul() {
        let root = lookup_account("root").unwrap();
        assert_eq!(root.uid, 0);
        assert_eq!(root.gid, 0);
        assert!(lookup_account("bdm_nonexistent_acct_99999").is_err());
        assert!(lookup_account("bad\0name").is_err());
    }

    #[test]
    fn parse_hyprland_verify_output_and_resolve_greeter_command() {
        assert!(parse_hyprland_verify_output(b"config ok\n", b""));
        assert!(parse_hyprland_verify_output(b"", b"========\nconfig ok"));
        assert!(!parse_hyprland_verify_output(b"unexpected symbol near '#'", b""));

        let acct = SystemAccount {
            username: "greeter".into(),
            uid: unsafe { libc::getuid() },
            gid: unsafe { libc::getgid() },
        };

        let mut cage_cfg = Config::default();
        cage_cfg.compositor.kind = "cage".into();
        assert_eq!(resolve_greeter_command(&cage_cfg, &acct, "/tmp")[0], "cage");

        let mut custom_cfg = Config::default();
        custom_cfg.compositor.command = Some(vec!["my-comp".into(), "--flag".into()]);
        assert_eq!(
            resolve_greeter_command(&custom_cfg, &acct, "/tmp"),
            vec!["my-comp", "--flag"]
        );

        let hypr_cfg = Config::default();
        let resolved = resolve_greeter_command(&hypr_cfg, &acct, "/tmp");
        assert_eq!(resolved[0], "Hyprland");

        // Exercise non-ok output, spawn failure, missing runtime dir, and missing lua file fallbacks
        let dir = std::env::temp_dir().join(format!("bdm_probe_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let lua_file = dir.join("greeter-hyprland.lua");
        std::fs::write(&lua_file, "-- stub").unwrap();
        let lua_str = lua_file.to_string_lossy().into_owned();

        let no_rt_acct = SystemAccount {
            username: "greeter".into(),
            uid: 999_999,
            gid: 999_999,
        };
        let fb_non_ok =
            resolve_greeter_command_with(&hypr_cfg, &no_rt_acct, "/tmp", "false", &lua_str);
        assert_eq!(fb_non_ok, hypr_cfg.compositor.resolved_command());

        let fb_missing_bin = resolve_greeter_command_with(
            &hypr_cfg,
            &no_rt_acct,
            "/tmp",
            "/nonexistent-hyprland-bin",
            &lua_str,
        );
        assert_eq!(fb_missing_bin, hypr_cfg.compositor.resolved_command());

        let fb_no_lua = resolve_greeter_command_with(
            &hypr_cfg,
            &no_rt_acct,
            "/tmp",
            "true",
            "/nonexistent-greeter-hyprland.lua",
        );
        assert_eq!(fb_no_lua, hypr_cfg.compositor.resolved_command());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn build_greeter_and_user_commands_set_expected_args_and_env() {
        let cfg = Config::default();
        let acct = SystemAccount {
            username: "greeter".into(),
            uid: 941,
            gid: 941,
        };
        let args = vec!["Hyprland".into(), "--config".into(), "/etc/bdm/greeter-hyprland.lua".into()];
        let gcmd = build_greeter_command(
            &args,
            &acct,
            "/var/lib/bdm/greeter",
            &cfg,
            &[("XDG_SESSION_ID".into(), "1".into())],
        );
        let genv = env_map(&gcmd);
        assert_eq!(genv["HOME"], "/var/lib/bdm/greeter");
        assert_eq!(genv["XDG_CONFIG_HOME"], "/var/lib/bdm/greeter/.config");
        assert_eq!(genv["XDG_SESSION_CLASS"], "greeter");
        assert_eq!(genv["XDG_RUNTIME_DIR"], "/run/user/941");
        assert_eq!(genv["DBUS_SESSION_BUS_ADDRESS"], "unix:path=/run/user/941/bus");
        assert_eq!(genv["XDG_SESSION_ID"], "1");

        let user = UserEntry {
            username: "christopher".into(),
            display_name: "Christopher".into(),
            uid: 1000,
            gid: 1000,
            home: "/home/christopher".into(),
            shell: "/usr/bin/zsh".into(),
        };

        let wl_sess = SessionEntry {
            id: "wayland:hyprland-uwsm".into(),
            name: "Hyprland (uwsm-managed)".into(),
            exec: "uwsm start -e -D Hyprland hyprland.desktop".into(),
            desktop_names: Some("Hyprland;wlroots".into()),
            kind: SessionKind::Wayland,
        };
        let ucmd = build_user_command(
            &user,
            &wl_sess,
            1,
            &[("XDG_SESSION_ID".into(), "4".into())],
        );
        assert_eq!(ucmd.get_program(), "/usr/bin/zsh");
        let uargs: Vec<String> = ucmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(uargs, vec!["-l", "-c", "uwsm start -e -D Hyprland hyprland.desktop"]);
        let uenv = env_map(&ucmd);
        assert_eq!(uenv["DESKTOP_SESSION"], "wayland:hyprland-uwsm");
        assert_eq!(uenv["XDG_SESSION_TYPE"], "wayland");
        assert_eq!(uenv["XDG_CURRENT_DESKTOP"], "Hyprland;wlroots");
        assert_eq!(uenv["XDG_SESSION_DESKTOP"], "Hyprland");
        assert_eq!(uenv["DBUS_SESSION_BUS_ADDRESS"], "unix:path=/run/user/1000/bus");
        assert_eq!(uenv["XDG_SESSION_ID"], "4");

        let x11_sess = SessionEntry {
            id: "x11:xfce".into(),
            name: "Xfce".into(),
            exec: "startxfce4".into(),
            desktop_names: Some("XFCE".into()),
            kind: SessionKind::X11,
        };
        let xcmd = build_user_command(&user, &x11_sess, 2, &[]);
        assert_eq!(xcmd.get_program(), "xinit");
        let xargs: Vec<String> = xcmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(xargs, vec!["/usr/bin/zsh", "-l", "-c", "startxfce4", "--", "vt2", "-keeptty"]);
        let xenv = env_map(&xcmd);
        assert_eq!(xenv["XDG_SESSION_TYPE"], "x11");
        assert_eq!(xenv["XDG_VTNR"], "2");
    }

    #[test]
    fn creates_greeter_home_dirs_and_validates_spawn_error_paths() {
        let dir = std::env::temp_dir().join(format!("bdm_greeter_home_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let dir_str = dir.to_string_lossy().into_owned();
        let uid = unsafe { libc::getuid() };
        let gid = unsafe { libc::getgid() };
        ensure_greeter_home_dirs(&dir_str, uid, gid);
        assert!(dir.join(".config/dconf").is_dir());
        assert!(dir.join(".cache").is_dir());
        assert!(dir.join(".local/share").is_dir());
        let _ = std::fs::remove_dir_all(&dir);

        // Missing greeter user returns clear error
        let mut bad_cfg = Config::default();
        bad_cfg.daemon.greeter_user = "bdm_nonexistent_greeter_99999".into();
        assert!(spawn_greeter_compositor(&bad_cfg, &[]).is_err());

        // NUL username in spawn_user_session returns clear error before spawning
        let bad_user = UserEntry {
            username: "bad\0user".into(),
            display_name: "Bad".into(),
            uid: 1000,
            gid: 1000,
            home: "/tmp".into(),
            shell: "/bin/sh".into(),
        };
        let sess = SessionEntry {
            id: "wayland:test".into(),
            name: "Test".into(),
            exec: "true".into(),
            desktop_names: None,
            kind: SessionKind::Wayland,
        };
        assert!(spawn_user_session(&bad_user, &sess, 1, &[]).is_err());
    }
}
