use bdm_core::protocol::{PowerOp, Request, Response, read_frame, write_frame};
use bdm_core::sessions::{SessionEntry, discover_sessions};
use bdm_core::users::{UserEntry, discover_users};
use std::fs;
use std::os::unix::net::UnixStream;

#[derive(Debug, Clone)]
pub struct GreeterState {
    pub hostname: String,
    pub users: Vec<UserEntry>,
    pub sessions: Vec<SessionEntry>,
    pub last_user: Option<String>,
    pub last_session: Option<String>,
}

pub enum Backend {
    Daemon { socket_path: String },
    Preview,
}

impl Backend {
    pub fn fetch_state(&self) -> Result<GreeterState, String> {
        match self {
            Backend::Preview => {
                let hostname = fs::read_to_string("/etc/hostname")
                    .map(|s| s.trim().to_string())
                    .unwrap_or_else(|_| "preview".into());
                let users = discover_users();
                let sessions = discover_sessions();
                let last_user = std::env::var("USER").ok();
                let last_session = sessions.first().map(|s| s.id.clone());
                Ok(GreeterState {
                    hostname,
                    users,
                    sessions,
                    last_user,
                    last_session,
                })
            }
            Backend::Daemon { socket_path } => match self.send(socket_path, &Request::GetState)? {
                Response::State {
                    hostname,
                    users,
                    sessions,
                    last_user,
                    last_session,
                } => Ok(GreeterState {
                    hostname,
                    users,
                    sessions,
                    last_user,
                    last_session,
                }),
                other => Err(format!("unexpected daemon response: {other:?}")),
            },
        }
    }

    pub fn authenticate(
        &self,
        username: &str,
        password: &str,
        session_id: &str,
    ) -> Result<(), String> {
        match self {
            Backend::Preview => {
                if password.is_empty() {
                    Err("Preview mode: enter any non-empty password to simulate login".into())
                } else {
                    Ok(())
                }
            }
            Backend::Daemon { socket_path } => {
                let req = Request::Authenticate {
                    username: username.to_string(),
                    password: password.to_string(),
                    session_id: session_id.to_string(),
                };
                match self.send(socket_path, &req)? {
                    Response::AuthOk { .. } => Ok(()),
                    Response::AuthFailed { reason } => Err(reason),
                    Response::Error { message } => Err(message),
                    other => Err(format!("unexpected response: {other:?}")),
                }
            }
        }
    }

    pub fn power_action(&self, action: PowerOp) -> Result<(), String> {
        match self {
            Backend::Preview => Err(format!("Preview mode: skipped power action {action:?}")),
            Backend::Daemon { socket_path } => {
                match self.send(socket_path, &Request::PowerAction { action })? {
                    Response::Ok => Ok(()),
                    Response::Error { message } => Err(message),
                    other => Err(format!("unexpected response: {other:?}")),
                }
            }
        }
    }

    fn send(&self, socket_path: &str, req: &Request) -> Result<Response, String> {
        let mut stream = UnixStream::connect(socket_path)
            .map_err(|e| format!("cannot connect to bdmd at {socket_path}: {e}"))?;
        write_frame(&mut stream, req).map_err(|e| format!("IPC write failed: {e}"))?;
        read_frame(&mut stream).map_err(|e| format!("IPC read failed: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bdm_core::sessions::SessionKind;
    use std::os::unix::net::UnixListener;
    use std::thread;

    #[test]
    fn preview_backend_behavior() {
        let b = Backend::Preview;
        let st = b.fetch_state().unwrap();
        assert!(!st.hostname.is_empty());

        assert!(b.authenticate("alice", "", "wayland:hyprland").is_err());
        assert!(b.authenticate("alice", "pw", "wayland:hyprland").is_ok());
        assert!(b.power_action(PowerOp::Reboot).is_err());
    }

    #[test]
    fn daemon_backend_roundtrips_state_auth_and_power() {
        let sock_path = std::env::temp_dir().join(format!("bdm_client_test_{}.sock", std::process::id()));
        let _ = fs::remove_file(&sock_path);
        let listener = UnixListener::bind(&sock_path).unwrap();

        let srv = thread::spawn(move || {
            for _ in 0..6 {
                let (mut conn, _) = listener.accept().unwrap();
                let req: Request = read_frame(&mut conn).unwrap();
                let resp = match req {
                    Request::GetState => Response::State {
                        hostname: "testbox".into(),
                        users: vec![UserEntry {
                            username: "chris".into(),
                            display_name: "Chris".into(),
                            uid: 1000,
                            gid: 1000,
                            home: "/home/chris".into(),
                            shell: "/bin/zsh".into(),
                        }],
                        sessions: vec![SessionEntry {
                            id: "wayland:hyprland".into(),
                            name: "Hyprland".into(),
                            exec: "start-hyprland".into(),
                            desktop_names: Some("Hyprland".into()),
                            kind: SessionKind::Wayland,
                        }],
                        last_user: Some("chris".into()),
                        last_session: Some("wayland:hyprland".into()),
                    },
                    Request::Authenticate { password, username, session_id } => {
                        if password == "good" {
                            Response::AuthOk { username, session_id }
                        } else if password == "err" {
                            Response::Error { message: "boom".into() }
                        } else if password == "weird" {
                            Response::Pong
                        } else {
                            Response::AuthFailed { reason: "wrong pass".into() }
                        }
                    }
                    Request::PowerAction { action } => match action {
                        PowerOp::Suspend => Response::Ok,
                        PowerOp::Reboot => Response::Error { message: "denied".into() },
                        PowerOp::PowerOff => Response::Pong,
                    },
                    Request::Ping => Response::Pong,
                };
                write_frame(&mut conn, &resp).unwrap();
            }
        });

        let b = Backend::Daemon {
            socket_path: sock_path.to_string_lossy().into_owned(),
        };

        let st = b.fetch_state().unwrap();
        assert_eq!(st.hostname, "testbox");
        assert_eq!(st.users.len(), 1);
        assert_eq!(st.sessions.len(), 1);
        assert_eq!(st.last_user.as_deref(), Some("chris"));

        assert!(b.authenticate("chris", "good", "wayland:hyprland").is_ok());
        assert_eq!(
            b.authenticate("chris", "bad", "wayland:hyprland").unwrap_err(),
            "wrong pass"
        );
        assert_eq!(
            b.authenticate("chris", "err", "wayland:hyprland").unwrap_err(),
            "boom"
        );
        assert!(b.authenticate("chris", "weird", "wayland:hyprland").is_err());

        assert!(b.power_action(PowerOp::Suspend).is_ok());
        assert!(srv.join().is_ok());

        // Second tiny server for remaining error branches
        let _ = fs::remove_file(&sock_path);
        let listener2 = UnixListener::bind(&sock_path).unwrap();
        let srv2 = thread::spawn(move || {
            for resp in [
                Response::Error { message: "denied".into() },
                Response::Pong,
                Response::Pong,
            ] {
                let (mut conn, _) = listener2.accept().unwrap();
                let _: Request = read_frame(&mut conn).unwrap();
                write_frame(&mut conn, &resp).unwrap();
            }
        });
        assert_eq!(b.power_action(PowerOp::Reboot).unwrap_err(), "denied");
        assert!(b.power_action(PowerOp::PowerOff).is_err());
        assert!(b.fetch_state().is_err());
        assert!(srv2.join().is_ok());

        let _ = fs::remove_file(&sock_path);
        // Missing socket returns clear error
        assert!(b.fetch_state().is_err());
    }
}
