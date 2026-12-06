use bdm_core::sessions::{SessionEntry, SessionKind};
use bdm_core::users::UserEntry;
use std::ffi::CString;
use std::os::unix::process::CommandExt;
use std::process::{Child, Command};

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
            // Wrap X11 desktop session via startx / xinit on the assigned VT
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
        cmd.env("XDG_SESSION_DESKTOP", desktops.split(';').next().unwrap_or(desktops));
    }

    for (k, v) in pam_env {
        cmd.env(k, v);
    }

    let uid = user.uid;
    let gid = user.gid;
    let c_user = CString::new(user.username.as_str()).map_err(|_| "invalid username")?;

    unsafe {
        cmd.pre_exec(move || {
            libc::setsid();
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
