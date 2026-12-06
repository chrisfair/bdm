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

fn power_subcommand(op: PowerOp) -> &'static str {
    match op {
        PowerOp::Suspend => "suspend",
        PowerOp::Reboot => "reboot",
        PowerOp::PowerOff => "poweroff",
    }
}

fn run_power_op(op: PowerOp) -> Result<(), String> {
    let subcmd = power_subcommand(op);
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
    stream: UnixStream,
    cfg: &Config,
    pending: &Arc<Mutex<Option<PendingLaunch>>>,
    greeter_worker_pid: &Arc<AtomicI32>,
) {
    handle_client_with(
        stream,
        cfg,
        pending,
        greeter_worker_pid,
        discover_users,
        discover_sessions,
        |svc, user, pass, tty| pam::PamSession::verify_credentials(svc, user, pass, tty),
        run_power_op,
    );
}

#[allow(clippy::too_many_arguments)]
fn handle_client_with<FU, FS, FV, FP>(
    mut stream: UnixStream,
    cfg: &Config,
    pending: &Arc<Mutex<Option<PendingLaunch>>>,
    greeter_worker_pid: &Arc<AtomicI32>,
    get_users: FU,
    get_sessions: FS,
    verify_creds: FV,
    power_op: FP,
) where
    FU: Fn() -> Vec<bdm_core::users::UserEntry>,
    FS: Fn() -> Vec<bdm_core::sessions::SessionEntry>,
    FV: Fn(&str, &str, &str, &str) -> Result<(), String>,
    FP: Fn(PowerOp) -> Result<(), String>,
{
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
                    users: get_users(),
                    sessions: get_sessions(),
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
            Request::PowerAction { action } => match power_op(action) {
                Ok(()) => Response::Ok,
                Err(message) => Response::Error { message },
            },
            Request::Authenticate {
                username,
                password,
                session_id,
            } => {
                let users = get_users();
                let sessions = get_sessions();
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
                match verify_creds(&cfg.daemon.pam_service, &user.username, &password, &tty_path) {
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

fn supervise_greeter_child(
    mut child: std::process::Child,
    stop_flag: &AtomicBool,
    term_grace: Duration,
) {
    let child_pid = child.id() as i32;
    GREETER_CHILD_PID.store(child_pid, Ordering::SeqCst);

    let mut term_deadline: Option<Instant> = None;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if stop_flag.load(Ordering::SeqCst) {
                    if let Some(deadline) = term_deadline {
                        if Instant::now() >= deadline {
                            eprintln!("bdmd-greeter-worker: forcing greeter compositor shutdown");
                            unsafe {
                                let _ = libc::kill(-child_pid, libc::SIGKILL);
                                let _ = libc::kill(child_pid, libc::SIGKILL);
                            }
                            let _ = child.wait();
                            break;
                        }
                    } else {
                        unsafe {
                            let _ = libc::kill(-child_pid, libc::SIGTERM);
                            let _ = libc::kill(child_pid, libc::SIGTERM);
                        }
                        term_deadline = Some(Instant::now() + term_grace);
                    }
                }
                thread::sleep(Duration::from_millis(25));
            }
            Err(_) => break,
        }
    }

    GREETER_CHILD_PID.store(0, Ordering::SeqCst);
    // Reap any lingering greeter children (e.g. wscreensavers)
    unsafe {
        let _ = libc::kill(-child_pid, libc::SIGTERM);
    }
}

fn bind_ipc_socket(sock_path: &Path) -> Result<UnixListener, String> {
    if let Some(parent) = sock_path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let _ = fs::remove_file(sock_path);
    let listener = UnixListener::bind(sock_path)
        .map_err(|e| format!("failed to bind {}: {e}", sock_path.display()))?;
    let _ = fs::set_permissions(sock_path, fs::Permissions::from_mode(0o666));
    Ok(listener)
}

fn read_password_from<R: Read>(mut reader: R) -> Result<String, String> {
    let mut password = String::new();
    reader
        .read_to_string(&mut password)
        .map_err(|_| "failed to read password from stdin".to_string())?;
    Ok(password)
}

fn build_greeter_worker_cmd(self_exe: &Path, config_path: &Path) -> Command {
    let mut cmd = Command::new(self_exe);
    cmd.arg("--greeter-worker")
        .arg("--config")
        .arg(config_path);
    cmd
}

fn build_session_worker_cmd(
    self_exe: &Path,
    config_path: &Path,
    username: &str,
    session_id: &str,
) -> Command {
    let mut cmd = Command::new(self_exe);
    cmd.arg("--session-worker")
        .arg("--config")
        .arg(config_path)
        .arg("--user")
        .arg(username)
        .arg("--session")
        .arg(session_id)
        .stdin(Stdio::piped());
    cmd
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

    let child = match session::spawn_greeter_compositor(cfg, &greeter_env) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("bdmd-greeter-worker: {e}");
            drop(greeter_pam);
            return 1;
        }
    };

    supervise_greeter_child(child, &STOP_REQUESTED, Duration::from_millis(1500));
    drop(greeter_pam);
    0
}

/// Runs inside an isolated child process so pam_systemd / pam_loginuid create a
/// fresh user session scope and runtime environment cleanly for the logged-in user.
fn run_session_worker(cfg: &Config, username: &str, session_id: &str) -> i32 {
    let mut password = match read_password_from(std::io::stdin()) {
        Ok(p) => p,
        Err(e) => {
            eprintln!("bdmd-session-worker: {e}");
            return 1;
        }
    };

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

#[derive(Debug, PartialEq, Eq)]
struct DaemonCli {
    config_path: PathBuf,
    mode: String,
    worker_user: String,
    worker_session: String,
}

fn parse_daemon_cli<I: IntoIterator<Item = String>>(iter: I) -> DaemonCli {
    let mut config_path = Config::default_path();
    let mut mode = "daemon".to_string();
    let mut worker_user = String::new();
    let mut worker_session = String::new();

    let mut args = iter.into_iter();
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

    DaemonCli {
        config_path,
        mode,
        worker_user,
        worker_session,
    }
}

fn main() {
    let cli = parse_daemon_cli(std::env::args().skip(1));
    let config_path = cli.config_path;
    let mode = cli.mode;
    let worker_user = cli.worker_user;
    let worker_session = cli.worker_session;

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
    let listener = bind_ipc_socket(sock_path).unwrap_or_else(|e| {
        eprintln!("bdmd: {e}");
        std::process::exit(1);
    });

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
        match build_greeter_worker_cmd(&self_exe, &config_path).spawn() {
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
            match build_session_worker_cmd(
                &self_exe,
                &config_path,
                &launch.username,
                &launch.session_id,
            )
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

#[cfg(test)]
mod tests {
    use super::*;
    use bdm_core::sessions::SessionEntry;
    use bdm_core::users::UserEntry;

    fn sample_users() -> Vec<UserEntry> {
        vec![UserEntry {
            username: "christopher".into(),
            display_name: "Christopher".into(),
            uid: 1000,
            gid: 1000,
            home: "/home/christopher".into(),
            shell: "/usr/bin/zsh".into(),
        }]
    }

    fn sample_sessions() -> Vec<SessionEntry> {
        vec![SessionEntry {
            id: "wayland:hyprland-uwsm".into(),
            name: "Hyprland (uwsm-managed)".into(),
            exec: "uwsm start -e -D Hyprland hyprland.desktop".into(),
            desktop_names: Some("Hyprland".into()),
            kind: SessionKind::Wayland,
        }]
    }

    #[test]
    fn parses_daemon_and_worker_cli_flags() {
        let cli = parse_daemon_cli(vec![
            "--config".into(),
            "/tmp/test.lua".into(),
            "--session-worker".into(),
            "--user".into(),
            "alice".into(),
            "--session".into(),
            "wayland:hyprland".into(),
            "--unknown".into(),
        ]);
        assert_eq!(cli.config_path, PathBuf::from("/tmp/test.lua"));
        assert_eq!(cli.mode, "session-worker");
        assert_eq!(cli.worker_user, "alice");
        assert_eq!(cli.worker_session, "wayland:hyprland");

        let g = parse_daemon_cli(vec!["--greeter-worker".into()]);
        assert_eq!(g.mode, "greeter-worker");

        assert_eq!(power_subcommand(PowerOp::Suspend), "suspend");
        assert_eq!(power_subcommand(PowerOp::Reboot), "reboot");
        assert_eq!(power_subcommand(PowerOp::PowerOff), "poweroff");
        assert!(!read_hostname().is_empty());

        handle_stop_signal(libc::SIGTERM);
        assert!(STOP_REQUESTED.load(Ordering::SeqCst));
        STOP_REQUESTED.store(false, Ordering::SeqCst);
    }

    #[test]
    fn handle_client_covers_ping_state_power_and_auth_flows() {
        let dir = std::env::temp_dir().join(format!("bdmd_ipc_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let mut cfg = Config::default();
        cfg.daemon.state_file = dir.join("state.json").to_string_lossy().into_owned();

        let pending: Arc<Mutex<Option<PendingLaunch>>> = Arc::new(Mutex::new(None));
        let worker_pid = Arc::new(AtomicI32::new(0));

        let (mut client, server) = UnixStream::pair().unwrap();
        let cfg_t = cfg.clone();
        let pending_t = Arc::clone(&pending);
        let pid_t = Arc::clone(&worker_pid);

        let srv = thread::spawn(move || {
            handle_client_with(
                server,
                &cfg_t,
                &pending_t,
                &pid_t,
                sample_users,
                sample_sessions,
                |_svc, _u, pass, _tty| {
                    if pass == "correct" {
                        Ok(())
                    } else {
                        Err("Authentication failure".into())
                    }
                },
                |op| match op {
                    PowerOp::Suspend => Ok(()),
                    _ => Err("denied".into()),
                },
            );
        });

        // 1. Ping
        write_frame(&mut client, &Request::Ping).unwrap();
        assert_eq!(read_frame::<_, Response>(&mut client).unwrap(), Response::Pong);

        // 2. GetState
        write_frame(&mut client, &Request::GetState).unwrap();
        match read_frame::<_, Response>(&mut client).unwrap() {
            Response::State { users, sessions, last_user, .. } => {
                assert_eq!(users.len(), 1);
                assert_eq!(sessions.len(), 1);
                assert!(last_user.is_none());
            }
            other => panic!("unexpected: {other:?}"),
        }

        // 3. PowerAction Ok and Error
        write_frame(&mut client, &Request::PowerAction { action: PowerOp::Suspend }).unwrap();
        assert_eq!(read_frame::<_, Response>(&mut client).unwrap(), Response::Ok);
        write_frame(&mut client, &Request::PowerAction { action: PowerOp::Reboot }).unwrap();
        assert_eq!(
            read_frame::<_, Response>(&mut client).unwrap(),
            Response::Error { message: "denied".into() }
        );

        // 4. Authenticate unknown user, unknown session, bad password, then good password
        write_frame(
            &mut client,
            &Request::Authenticate {
                username: "nobody".into(),
                password: "x".into(),
                session_id: "wayland:hyprland-uwsm".into(),
            },
        )
        .unwrap();
        assert_eq!(
            read_frame::<_, Response>(&mut client).unwrap(),
            Response::AuthFailed { reason: "Unknown user".into() }
        );

        write_frame(
            &mut client,
            &Request::Authenticate {
                username: "christopher".into(),
                password: "x".into(),
                session_id: "wayland:missing".into(),
            },
        )
        .unwrap();
        assert_eq!(
            read_frame::<_, Response>(&mut client).unwrap(),
            Response::AuthFailed { reason: "Unknown session".into() }
        );

        write_frame(
            &mut client,
            &Request::Authenticate {
                username: "christopher".into(),
                password: "wrong".into(),
                session_id: "wayland:hyprland-uwsm".into(),
            },
        )
        .unwrap();
        assert_eq!(
            read_frame::<_, Response>(&mut client).unwrap(),
            Response::AuthFailed { reason: "Authentication failure".into() }
        );

        write_frame(
            &mut client,
            &Request::Authenticate {
                username: "christopher".into(),
                password: "correct".into(),
                session_id: "wayland:hyprland-uwsm".into(),
            },
        )
        .unwrap();
        assert_eq!(
            read_frame::<_, Response>(&mut client).unwrap(),
            Response::AuthOk {
                username: "christopher".into(),
                session_id: "wayland:hyprland-uwsm".into(),
            }
        );

        srv.join().unwrap();

        let saved = PersistentState::load(Path::new(&cfg.daemon.state_file));
        assert_eq!(saved.last_user.as_deref(), Some("christopher"));
        assert_eq!(saved.last_session.as_deref(), Some("wayland:hyprland-uwsm"));
        let launch = pending.lock().unwrap().take().unwrap();
        assert_eq!(launch.username, "christopher");
        assert_eq!(launch.password, "correct");

        // Verify remember_last_* = false masks persisted state
        let mut no_rem_cfg = cfg.clone();
        no_rem_cfg.greeter.remember_last_user = false;
        no_rem_cfg.greeter.remember_last_session = false;
        let (mut c2, s2) = UnixStream::pair().unwrap();
        let p2 = Arc::clone(&pending);
        let w2 = Arc::clone(&worker_pid);
        let srv2 = thread::spawn(move || {
            handle_client_with(
                s2,
                &no_rem_cfg,
                &p2,
                &w2,
                sample_users,
                sample_sessions,
                |_, _, _, _| Ok(()),
                |_| Ok(()),
            );
        });
        write_frame(&mut c2, &Request::GetState).unwrap();
        match read_frame::<_, Response>(&mut c2).unwrap() {
            Response::State { last_user, last_session, .. } => {
                assert!(last_user.is_none());
                assert!(last_session.is_none());
            }
            other => panic!("unexpected: {other:?}"),
        }
        drop(c2);
        srv2.join().unwrap();

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn supervises_greeter_child_binds_socket_and_builds_worker_commands() {
        // 1. Normal fast exit
        let stop = AtomicBool::new(false);
        let child_ok = Command::new("true").spawn().unwrap();
        supervise_greeter_child(child_ok, &stop, Duration::from_millis(200));

        // 2. Graceful SIGTERM stop
        let stop_term = AtomicBool::new(true);
        let child_sleep = Command::new("sleep").arg("10").spawn().unwrap();
        supervise_greeter_child(child_sleep, &stop_term, Duration::from_millis(300));

        // 3. SIGKILL escalation when child traps SIGTERM
        let stop_kill = AtomicBool::new(true);
        let child_stubborn = Command::new("sh")
            .arg("-c")
            .arg("trap '' TERM; sleep 10")
            .spawn()
            .unwrap();
        supervise_greeter_child(child_stubborn, &stop_kill, Duration::from_millis(80));

        // 4. Socket binding + permissions + stale cleanup
        let dir = std::env::temp_dir().join(format!("bdmd_sock_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let sock = dir.join("nested/bdmd.sock");
        let _l1 = bind_ipc_socket(&sock).unwrap();
        assert!(sock.exists());
        let mode = fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o666);
        let _ = fs::remove_dir_all(&dir);

        // 5. Password reader & worker commands
        assert_eq!(
            read_password_from(std::io::Cursor::new(b"my-pass")).unwrap(),
            "my-pass"
        );
        let gcmd = build_greeter_worker_cmd(Path::new("/usr/bin/bdmd"), Path::new("/etc/bdm/config.lua"));
        let gargs: Vec<String> = gcmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(gargs, vec!["--greeter-worker", "--config", "/etc/bdm/config.lua"]);

        let scmd = build_session_worker_cmd(
            Path::new("/usr/bin/bdmd"),
            Path::new("/etc/bdm/config.lua"),
            "christopher",
            "wayland:hyprland-uwsm",
        );
        let sargs: Vec<String> = scmd.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
        assert_eq!(
            sargs,
            vec![
                "--session-worker",
                "--config",
                "/etc/bdm/config.lua",
                "--user",
                "christopher",
                "--session",
                "wayland:hyprland-uwsm",
            ]
        );
    }
}
