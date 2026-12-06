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
