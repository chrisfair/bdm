use bdm_core::config::Config;
use bdm_core::sessions::{SessionEntry, SessionKind};
use bdm_core::users::UserEntry;
use std::ffi::{CStr, CString};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};

struct SystemAccount {
    username: String,
    uid: u32,
    gid: u32,
    home: String,
}

fn lookup_account(username: &str) -> Result<SystemAccount, String> {
    let c_name = CString::new(username).map_err(|_| "invalid account name")?;
    unsafe {
        let pw = libc::getpwnam(c_name.as_ptr());
        if pw.is_null() {
            return Err(format!("account '{username}' not found in /etc/passwd"));
        }
        let home = if (*pw).pw_dir.is_null() {
            "/".to_string()
        } else {
            CStr::from_ptr((*pw).pw_dir).to_string_lossy().into_owned()
        };
        Ok(SystemAccount {
            username: username.to_string(),
            uid: (*pw).pw_uid,
            gid: (*pw).pw_gid,
            home,
        })
    }
}

/// Attach /dev/tty<vt> as the controlling terminal for the new session leader
/// and transfer ownership to uid:gid before dropping privileges.
unsafe fn attach_controlling_tty(tty_cstr: &CString, uid: u32, gid: u32) {
    unsafe {
        libc::setsid();
        let fd = libc::open(tty_cstr.as_ptr(), libc::O_RDWR);
        if fd >= 0 {
            let _ = libc::ioctl(fd, libc::TIOCSCTTY as libc::c_ulong, 0);
            let _ = libc::fchown(fd, uid, gid);
            let _ = libc::dup2(fd, 0);
            let _ = libc::dup2(fd, 1);
            let _ = libc::dup2(fd, 2);
            if fd > 2 {
                libc::close(fd);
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
    let args = cfg.compositor.resolved_command();
    let acct = lookup_account(&cfg.daemon.greeter_user)?;
    let vt = cfg.daemon.vt;
    let tty_cstr = CString::new(format!("/dev/tty{vt}")).map_err(|_| "invalid tty path")?;
    let c_user = CString::new(acct.username.as_str()).map_err(|_| "invalid greeter username")?;

    let mut cmd = Command::new(&args[0]);
    if args.len() > 1 {
        cmd.args(&args[1..]);
    }

    cmd.env_clear()
        .env("HOME", &acct.home)
        .env("USER", &acct.username)
        .env("LOGNAME", &acct.username)
        .env("PATH", "/usr/local/sbin:/usr/local/bin:/usr/bin:/bin")
        .env("BDM_SOCKET", &cfg.daemon.socket_path)
        .env("XDG_SESSION_TYPE", "wayland")
        .env("XDG_SESSION_CLASS", "greeter")
        .env("XDG_SEAT", "seat0")
        .env("XDG_VTNR", vt.to_string())
        .env("XDG_RUNTIME_DIR", format!("/run/user/{}", acct.uid))
        .current_dir(&acct.home);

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
        .env("XDG_SESSION_TYPE", session_type)
        .env("XDG_SESSION_CLASS", "user")
        .env("XDG_SEAT", "seat0")
        .env("XDG_VTNR", vt.to_string())
        .env("XDG_RUNTIME_DIR", format!("/run/user/{}", user.uid))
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
