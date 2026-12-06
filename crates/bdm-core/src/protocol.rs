use crate::sessions::SessionEntry;
use crate::users::UserEntry;
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};

const MAX_FRAME_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Request {
    GetState,
    Authenticate {
        username: String,
        password: String,
        session_id: String,
    },
    PowerAction {
        action: PowerOp,
    },
    Ping,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PowerOp {
    Suspend,
    Reboot,
    PowerOff,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Response {
    State {
        hostname: String,
        users: Vec<UserEntry>,
        sessions: Vec<SessionEntry>,
        last_user: Option<String>,
        last_session: Option<String>,
    },
    AuthOk {
        username: String,
        session_id: String,
    },
    AuthFailed {
        reason: String,
    },
    Ok,
    Error {
        message: String,
    },
    Pong,
}

pub fn write_frame<W: Write, T: Serialize>(w: &mut W, msg: &T) -> std::io::Result<()> {
    let payload = serde_json::to_vec(msg)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let len = payload.len() as u32;
    w.write_all(&len.to_be_bytes())?;
    w.write_all(&payload)?;
    w.flush()
}

pub fn read_frame<R: Read, T: for<'de> Deserialize<'de>>(r: &mut R) -> std::io::Result<T> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "invalid frame length",
        ));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    serde_json::from_slice(&buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn roundtrip_request_and_response_frames() {
        let req = Request::Authenticate {
            username: "christopher".into(),
            password: "secret".into(),
            session_id: "wayland:hyprland".into(),
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &req).unwrap();
        let decoded: Request = read_frame(&mut Cursor::new(&buf)).unwrap();
        assert_eq!(req, decoded);

        let resp = Response::AuthOk {
            username: "christopher".into(),
            session_id: "wayland:hyprland".into(),
        };
        buf.clear();
        write_frame(&mut buf, &resp).unwrap();
        let decoded_resp: Response = read_frame(&mut Cursor::new(&buf)).unwrap();
        assert_eq!(resp, decoded_resp);
    }

    #[test]
    fn rejects_empty_and_oversized_frames() {
        let zero = 0u32.to_be_bytes();
        let err = read_frame::<_, Request>(&mut Cursor::new(&zero)).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

        let huge = (MAX_FRAME_BYTES as u32 + 1).to_be_bytes();
        let err2 = read_frame::<_, Request>(&mut Cursor::new(&huge)).unwrap_err();
        assert_eq!(err2.kind(), std::io::ErrorKind::InvalidData);
    }

    #[test]
    fn rejects_oversized_write_corrupt_json_and_roundtrips_all_variants() {
        let oversized = Response::Error {
            message: "x".repeat(MAX_FRAME_BYTES + 16),
        };
        let mut sink = Vec::new();
        let err = write_frame(&mut sink, &oversized).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::InvalidData);

        let mut bad_frame = Vec::new();
        bad_frame.extend_from_slice(&(3u32).to_be_bytes());
        bad_frame.extend_from_slice(b"{{{");
        let err_json = read_frame::<_, Response>(&mut Cursor::new(&bad_frame)).unwrap_err();
        assert_eq!(err_json.kind(), std::io::ErrorKind::InvalidData);

        for req in [
            Request::Ping,
            Request::GetState,
            Request::PowerAction {
                action: PowerOp::Suspend,
            },
            Request::PowerAction {
                action: PowerOp::Reboot,
            },
            Request::PowerAction {
                action: PowerOp::PowerOff,
            },
        ] {
            let mut buf = Vec::new();
            write_frame(&mut buf, &req).unwrap();
            let got: Request = read_frame(&mut Cursor::new(&buf)).unwrap();
            assert_eq!(got, req);
        }

        for resp in [
            Response::Pong,
            Response::Ok,
            Response::AuthFailed {
                reason: "nope".into(),
            },
            Response::Error {
                message: "err".into(),
            },
        ] {
            let mut buf = Vec::new();
            write_frame(&mut buf, &resp).unwrap();
            let got: Response = read_frame(&mut Cursor::new(&buf)).unwrap();
            assert_eq!(got, resp);
        }
    }
}
