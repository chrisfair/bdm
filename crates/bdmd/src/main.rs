mod pam;
mod session;

use bdm_core::config::Config;
use bdm_core::protocol::{PowerOp, Request, Response, read_frame, write_frame};
use bdm_core::sessions::{SessionKind, discover_sessions};
use bdm_core::state::PersistentState;
use bdm_core::users::discover_users;
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

static STOP_REQUESTED: AtomicBool = AtomicBool::new(false);
static GREETER_CHILD_PID: AtomicI32 = AtomicI32::new(0);

extern "C" fn handle_stop_signal(_sig: libc::c_int) {
    STOP_REQUESTED.store(true, Ordering::SeqCst);
    let pid = GREETER_CHILD_PID.load(Ordering::SeqCst);
    if pid > 0 {
        unsafe {
            let _ = libc::kill(-pid, libc::SIGTERM);
        }
    }
}

struct PendingLaunch {
    username: String,
    session_id: String,
    password: String,
}

fn read_hostname() -> String {
    fs::read_to_string("/etc/hostname")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "linux".into())
}

fn run_power_op(op: PowerOp) -> Result<(), String> {
    let subcmd = match op {
        PowerOp::Suspend => "suspend",
        PowerOp::Reboot => "reboot",
        PowerOp::PowerOff => "poweroff",
    };
    let status = Command::new("systemctl")
        .arg(subcmd)
        .status()
        .map_err(|e| format!("systemctl {subcmd} failed: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("systemctl {subcmd} exited with {status}"))
    }
}

fn handle_client(
    mut stream: UnixStream,
    cfg: &Config,
    pending: &Arc<Mutex<Option<PendingLaunch>>>,
    greeter_worker_pid: &Arc<AtomicI32>,
) {
    loop {
        let req: Request = match read_frame(&mut stream) {
            Ok(r) => r,
            Err(_) => break,
        };

        let resp = match req {
            Request::Ping => Response::Pong,
            Request::GetState => {
                let state = PersistentState::load(Path::new(&cfg.daemon.state_file));
                Response::State {
                    hostname: read_hostname(),
                    users: discover_users(),
                    sessions: discover_sessions(),
                    last_user: if cfg.greeter.remember_last_user {
                        state.last_user
                    } else {
                        None
                    },
                    last_session: if cfg.greeter.remember_last_session {
                        state.last_session
                    } else {
                        None
                    },
                }
            }
            Request::PowerAction { action } => match run_power_op(action) {
                Ok(()) => Response::Ok,
                Err(message) => Response::Error { message },
            },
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

                let tty_path = format!("/dev/tty{}", cfg.daemon.vt);
                match pam::PamSession::verify_credentials(
                    &cfg.daemon.pam_service,
                    &user.username,
                    &password,
                    &tty_path,
                ) {
                    Ok(()) => {
                        eprintln!(
                            "bdmd: authenticated '{}' for session '{}'",
                            user.username, sess.id
                        );
                        let st = PersistentState {
                            last_user: Some(user.username.clone()),
                            last_session: Some(sess.id.clone()),
                        };
                        let _ = st.save(Path::new(&cfg.daemon.state_file));

                        *pending.lock().unwrap() = Some(PendingLaunch {
                            username: user.username.clone(),
                            session_id: sess.id.clone(),
                            password,
                        });

                        let resp = Response::AuthOk {
                            username: user.username,
                            session_id: sess.id,
                        };
                        let _ = write_frame(&mut stream, &resp);

                        // Give bdm-greeter a brief beat to stop plugins (e.g. wscreensavers)
                        // and exit, then terminate the greeter worker cleanly so the compositor
                        // never hangs waiting on hyprctl.
                        let worker_pid = greeter_worker_pid.load(Ordering::SeqCst);
                        if worker_pid > 0 {
                            thread::spawn(move || {
                                thread::sleep(Duration::from_millis(200));
                                unsafe {
                                    let _ = libc::kill(worker_pid, libc::SIGTERM);
                                }
                            });
                        }
                        break;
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

/// Runs inside an isolated child process so systemd-logind assigns the greeter
/// its own session scope and loginuid without polluting the parent daemon.
fn run_greeter_worker(cfg: &Config) -> i32 {
    unsafe {
        libc::signal(libc::SIGTERM, handle_stop_signal as *const () as libc::sighandler_t);
        libc::signal(libc::SIGINT, handle_stop_signal as *const () as libc::sighandler_t);
    }

    let vt_str = cfg.daemon.vt.to_string();
    let tty_path = format!("/dev/tty{}", cfg.daemon.vt);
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
            eprintln!("bdmd-greeter-worker: greeter PAM session failed ({e}), continuing");
            None
        }
    };
    let greeter_env = greeter_pam
        .as_ref()
        .map(|p| p.env_list())
        .unwrap_or_default();

    let mut child = match session::spawn_greeter_compositor(cfg, &greeter_env) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("bdmd-greeter-worker: {e}");
            drop(greeter_pam);
            return 1;
        }
    };

    let child_pid = child.id() as i32;
    GREETER_CHILD_PID.store(child_pid, Ordering::SeqCst);

    let mut term_deadline: Option<Instant> = None;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if STOP_REQUESTED.load(Ordering::SeqCst) {
                    if let Some(deadline) = term_deadline {
                        if Instant::now() >= deadline {
                            eprintln!("bdmd-greeter-worker: forcing greeter compositor shutdown");
                            unsafe {
                                let _ = libc::kill(-child_pid, libc::SIGKILL);
                            }
                            let _ = child.wait();
                            break;
                        }
                    } else {
                        unsafe {
                            let _ = libc::kill(-child_pid, libc::SIGTERM);
                        }
                        term_deadline = Some(Instant::now() + Duration::from_millis(1500));
                    }
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(_) => break,
        }
    }

    GREETER_CHILD_PID.store(0, Ordering::SeqCst);
    // Reap any lingering greeter children (e.g. wscreensavers) and close PAM session.
    unsafe {
        let _ = libc::kill(-child_pid, libc::SIGTERM);
    }
    drop(greeter_pam);
    0
}

/// Runs inside an isolated child process so pam_systemd / pam_loginuid create a
/// fresh user session scope and runtime environment cleanly for the logged-in user.
fn run_session_worker(cfg: &Config, username: &str, session_id: &str) -> i32 {
    let mut password = String::new();
    if std::io::stdin().read_to_string(&mut password).is_err() {
        eprintln!("bdmd-session-worker: failed to read password from stdin");
        return 1;
    }

    let Some(user) = discover_users().into_iter().find(|u| u.username == username) else {
        eprintln!("bdmd-session-worker: unknown user '{username}'");
        return 1;
    };
    let Some(sess) = discover_sessions().into_iter().find(|s| s.id == session_id) else {
        eprintln!("bdmd-session-worker: unknown session '{session_id}'");
        return 1;
    };

    let stype = match sess.kind {
        SessionKind::Wayland => "wayland",
        SessionKind::X11 => "x11",
    };
    let vt_str = cfg.daemon.vt.to_string();
    let tty_path = format!("/dev/tty{}", cfg.daemon.vt);
    let pam_env_in = [
        ("XDG_SESSION_TYPE", stype),
        ("XDG_SESSION_CLASS", "user"),
        ("XDG_SEAT", "seat0"),
        ("XDG_VTNR", vt_str.as_str()),
    ];

    let mut pam_sess = match pam::PamSession::authenticate(
        &cfg.daemon.pam_service,
        &user.username,
        &password,
        &tty_path,
        &pam_env_in,
    ) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("bdmd-session-worker: PAM authenticate failed for '{username}': {e}");
            return 1;
        }
    };
    // Clear password memory immediately after PAM authentication.
    password.clear();

    if let Err(e) = pam_sess.open_session() {
        eprintln!("bdmd-session-worker: pam_open_session failed for '{username}': {e}");
        return 1;
    }

    let pam_env = pam_sess.env_list();
    eprintln!(
        "bdmd-session-worker: launching '{}' ({}) for '{}'",
        sess.name, sess.exec, user.username
    );

    match session::spawn_user_session(&user, &sess, cfg.daemon.vt, &pam_env) {
        Ok(mut user_child) => {
            let status = user_child.wait();
            eprintln!(
                "bdmd-session-worker: session '{}' for '{}' exited ({:?})",
                sess.id, user.username, status
            );
        }
        Err(e) => {
            eprintln!("bdmd-session-worker: session launch failed: {e}");
            drop(pam_sess);
            return 1;
        }
    }

    drop(pam_sess);
    0
}

fn main() {
    let mut config_path = PathBuf::from("/etc/bdm/config.toml");
    let mut mode = "daemon".to_string();
    let mut worker_user = String::new();
    let mut worker_session = String::new();

    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--config" => {
                if let Some(p) = args.next() {
                    config_path = PathBuf::from(p);
                }
            }
            "--greeter-worker" => mode = "greeter-worker".into(),
            "--session-worker" => mode = "session-worker".into(),
            "--user" => {
                if let Some(u) = args.next() {
                    worker_user = u;
                }
            }
            "--session" => {
                if let Some(s) = args.next() {
                    worker_session = s;
                }
            }
            _ => {}
        }
    }

    let cfg = Config::load(&config_path).unwrap_or_else(|e| {
        eprintln!("bdmd: config error ({e}), falling back to defaults");
        Config::default()
    });

    if mode == "greeter-worker" {
        std::process::exit(run_greeter_worker(&cfg));
    }
    if mode == "session-worker" {
        std::process::exit(run_session_worker(&cfg, &worker_user, &worker_session));
    }

    let self_exe = std::env::current_exe().unwrap_or_else(|_| PathBuf::from("/usr/bin/bdmd"));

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
    let greeter_worker_pid = Arc::new(AtomicI32::new(0));

    let ipc_cfg = cfg.clone();
    let ipc_pending = Arc::clone(&pending);
    let ipc_worker_pid = Arc::clone(&greeter_worker_pid);

    thread::spawn(move || {
        for conn in listener.incoming().flatten() {
            let c = ipc_cfg.clone();
            let p = Arc::clone(&ipc_pending);
            let w = Arc::clone(&ipc_worker_pid);
            thread::spawn(move || handle_client(conn, &c, &p, &w));
        }
    });

    // Main supervising loop: runs greeter and user sessions in isolated worker
    // processes so systemd-logind sessions and VT ownership transition cleanly.
    loop {
        match Command::new(&self_exe)
            .arg("--greeter-worker")
            .arg("--config")
            .arg(&config_path)
            .spawn()
        {
            Ok(mut worker) => {
                greeter_worker_pid.store(worker.id() as i32, Ordering::SeqCst);
                let _ = worker.wait();
                greeter_worker_pid.store(0, Ordering::SeqCst);
            }
            Err(e) => {
                eprintln!("bdmd: failed to spawn greeter worker: {e}");
                thread::sleep(Duration::from_millis(cfg.daemon.restart_delay_ms.max(500)));
                continue;
            }
        }

        let next = pending.lock().unwrap().take();
        if let Some(launch) = next {
            // Brief settle for systemd-logind & DRM master release after greeter exit.
            thread::sleep(Duration::from_millis(150));

            eprintln!(
                "bdmd: starting session worker for '{}' ({})",
                launch.username, launch.session_id
            );
            match Command::new(&self_exe)
                .arg("--session-worker")
                .arg("--config")
                .arg(&config_path)
                .arg("--user")
                .arg(&launch.username)
                .arg("--session")
                .arg(&launch.session_id)
                .stdin(Stdio::piped())
                .spawn()
            {
                Ok(mut sess_worker) => {
                    if let Some(mut stdin) = sess_worker.stdin.take() {
                        let _ = stdin.write_all(launch.password.as_bytes());
                        drop(stdin);
                    }
                    let _ = sess_worker.wait();
                }
                Err(e) => {
                    eprintln!("bdmd: failed to spawn session worker: {e}");
                }
            }
        } else {
            // Greeter exited without authenticating (e.g. crashed) — brief backoff and restart.
            thread::sleep(Duration::from_millis(cfg.daemon.restart_delay_ms));
        }
    }
}
