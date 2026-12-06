mod pam;
mod session;

use bdm_core::config::Config;
use bdm_core::protocol::{PowerOp, Request, Response, read_frame, write_frame};
use bdm_core::sessions::{SessionEntry, SessionKind, discover_sessions};
use bdm_core::state::PersistentState;
use bdm_core::users::{UserEntry, discover_users};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

struct PendingLaunch {
    user: UserEntry,
    session: SessionEntry,
    pam: pam::PamSession,
}

fn hostname() -> String {
    fs::read_to_string("/etc/hostname")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| "linux".into())
}

fn handle_client(
    mut stream: UnixStream,
    cfg: &Config,
    pending: &Arc<Mutex<Option<PendingLaunch>>>,
) {
    loop {
        let req: Request = match read_frame(&mut stream) {
            Ok(r) => r,
            Err(_) => break,
        };

        let resp = match req {
            Request::Ping => Response::Pong,
            Request::GetState => {
                let st = PersistentState::load(Path::new(&cfg.daemon.state_file));
                Response::State {
                    hostname: hostname(),
                    users: discover_users(),
                    sessions: discover_sessions(),
                    last_user: st.last_user,
                    last_session: st.last_session,
                }
            }
            Request::PowerAction { action } => {
                let arg = match action {
                    PowerOp::Suspend => "suspend",
                    PowerOp::Reboot => "reboot",
                    PowerOp::PowerOff => "poweroff",
                };
                match Command::new("systemctl").arg(arg).status() {
                    Ok(s) if s.success() => Response::Ok,
                    Ok(s) => Response::Error {
                        message: format!("systemctl {arg} exited with {s}"),
                    },
                    Err(e) => Response::Error {
                        message: format!("failed to run systemctl {arg}: {e}"),
                    },
                }
            }
            Request::Authenticate {
                username,
                password,
                session_id,
            } => {
                let users = discover_users();
                let sessions = discover_sessions();
                let Some(user) = users.into_iter().find(|u| u.username == username) else {
                    let _ = write_frame(
                        &mut stream,
                        &Response::AuthFailed {
                            reason: "Unknown user".into(),
                        },
                    );
                    continue;
                };
                let Some(sess) = sessions.into_iter().find(|s| s.id == session_id) else {
                    let _ = write_frame(
                        &mut stream,
                        &Response::AuthFailed {
                            reason: "Unknown session".into(),
                        },
                    );
                    continue;
                };

                let stype = match sess.kind {
                    SessionKind::Wayland => "wayland",
                    SessionKind::X11 => "x11",
                };
                let vt_str = cfg.daemon.vt.to_string();
                let tty_path = format!("/dev/tty{}", cfg.daemon.vt);
                let pam_env = [
                    ("XDG_SESSION_TYPE", stype),
                    ("XDG_SESSION_CLASS", "user"),
                    ("XDG_SEAT", "seat0"),
                    ("XDG_VTNR", vt_str.as_str()),
                ];

                match pam::PamSession::authenticate(
                    &cfg.daemon.pam_service,
                    &user.username,
                    &password,
                    &tty_path,
                    &pam_env,
                ) {
                    Ok(pam_sess) => {
                        let st = PersistentState {
                            last_user: Some(user.username.clone()),
                            last_session: Some(sess.id.clone()),
                        };
                        let _ = st.save(Path::new(&cfg.daemon.state_file));

                        *pending.lock().unwrap() = Some(PendingLaunch {
                            user: user.clone(),
                            session: sess.clone(),
                            pam: pam_sess,
                        });
                        Response::AuthOk {
                            username: user.username,
                            session_id: sess.id,
                        }
                    }
                    Err(reason) => Response::AuthFailed { reason },
                }
            }
        };

        if write_frame(&mut stream, &resp).is_err() {
            break;
        }
    }
}

fn main() {
    let mut config_path = PathBuf::from("/etc/bdm/config.toml");
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--config" {
            if let Some(p) = args.next() {
                config_path = PathBuf::from(p);
            }
        }
    }

    let cfg = Config::load(&config_path).unwrap_or_else(|e| {
        eprintln!("bdmd: config error ({e}), falling back to defaults");
        Config::default()
    });

    let sock_path = Path::new(&cfg.daemon.socket_path);
    if let Some(parent) = sock_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::remove_file(sock_path);

    let listener = UnixListener::bind(sock_path).unwrap_or_else(|e| {
        eprintln!("bdmd: failed to bind {}: {e}", sock_path.display());
        std::process::exit(1);
    });
    let _ = fs::set_permissions(sock_path, fs::Permissions::from_mode(0o666));

    let pending: Arc<Mutex<Option<PendingLaunch>>> = Arc::new(Mutex::new(None));
    let ipc_cfg = cfg.clone();
    let ipc_pending = Arc::clone(&pending);

    thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let c = ipc_cfg.clone();
            let p = Arc::clone(&ipc_pending);
            thread::spawn(move || handle_client(conn, &c, &p));
        }
    });

    let vt_str = cfg.daemon.vt.to_string();
    let tty_path = format!("/dev/tty{}", cfg.daemon.vt);

    // Main supervising loop: keeps greeter alive and transitions VT ownership cleanly into user sessions.
    loop {
        let greeter_pam_env = [
            ("XDG_SESSION_TYPE", "wayland"),
            ("XDG_SESSION_CLASS", "greeter"),
            ("XDG_SEAT", "seat0"),
            ("XDG_VTNR", vt_str.as_str()),
        ];
        let greeter_pam = match pam::PamSession::open_greeter_session(
            &cfg.daemon.pam_service,
            &cfg.daemon.greeter_user,
            &tty_path,
            &greeter_pam_env,
        ) {
            Ok(s) => Some(s),
            Err(e) => {
                eprintln!("bdmd: greeter PAM session failed ({e}), continuing without PAM env");
                None
            }
        };
        let greeter_env = greeter_pam
            .as_ref()
            .map(|p| p.env_list())
            .unwrap_or_default();

        match session::spawn_greeter_compositor(&cfg, &greeter_env) {
            Ok(mut greeter_child) => {
                let _ = greeter_child.wait();
            }
            Err(e) => {
                eprintln!("bdmd: {e}");
                drop(greeter_pam);
                thread::sleep(Duration::from_millis(cfg.daemon.restart_delay_ms.max(500)));
                continue;
            }
        }

        // Release the greeter logind session on the VT before opening the user session.
        drop(greeter_pam);

        let next = pending.lock().unwrap().take();
        if let Some(mut launch) = next {
            if let Err(e) = launch.pam.open_session() {
                eprintln!("bdmd: failed to open user PAM session: {e}");
                drop(launch.pam);
                continue;
            }
            let pam_env = launch.pam.env_list();
            match session::spawn_user_session(
                &launch.user,
                &launch.session,
                cfg.daemon.vt,
                &pam_env,
            ) {
                Ok(mut user_child) => {
                    let _ = user_child.wait();
                }
                Err(e) => {
                    eprintln!("bdmd: session launch failed: {e}");
                }
            }
            // Close the user PAM session cleanly after logout, then return to greeter.
            drop(launch.pam);
        } else {
            // Greeter exited without authenticating (e.g. crashed) — brief backoff and restart.
            thread::sleep(Duration::from_millis(cfg.daemon.restart_delay_ms));
        }
    }
}
