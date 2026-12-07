use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::ptr;

const PAM_SUCCESS: c_int = 0;
const PAM_TTY: c_int = 3;
const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_PROMPT_ECHO_ON: c_int = 2;
const PAM_ERROR_MSG: c_int = 3;
const PAM_TEXT_INFO: c_int = 4;
const PAM_ESTABLISH_CRED: c_int = 0x0002;
const PAM_DELETE_CRED: c_int = 0x0004;
const PAM_SILENT: c_int = 0x8000;
const PAM_CONV_ERR: c_int = 19;

#[repr(C)]
struct PamHandle {
    _opaque: [u8; 0],
}

#[repr(C)]
struct PamMessage {
    msg_style: c_int,
    msg: *const c_char,
}

#[repr(C)]
struct PamResponse {
    resp: *mut c_char,
    resp_retcode: c_int,
}

type PamConvFn = extern "C" fn(
    num_msg: c_int,
    msg: *mut *const PamMessage,
    resp: *mut *mut PamResponse,
    appdata_ptr: *mut c_void,
) -> c_int;

#[repr(C)]
struct PamConv {
    conv: PamConvFn,
    appdata_ptr: *mut c_void,
}

unsafe extern "C" {
    fn pam_start(
        service_name: *const c_char,
        user: *const c_char,
        pam_conversation: *const PamConv,
        pamh: *mut *mut PamHandle,
    ) -> c_int;
    fn pam_end(pamh: *mut PamHandle, pam_status: c_int) -> c_int;
    fn pam_authenticate(pamh: *mut PamHandle, flags: c_int) -> c_int;
    fn pam_acct_mgmt(pamh: *mut PamHandle, flags: c_int) -> c_int;
    fn pam_setcred(pamh: *mut PamHandle, flags: c_int) -> c_int;
    fn pam_open_session(pamh: *mut PamHandle, flags: c_int) -> c_int;
    fn pam_close_session(pamh: *mut PamHandle, flags: c_int) -> c_int;
    fn pam_putenv(pamh: *mut PamHandle, name_value: *const c_char) -> c_int;
    fn pam_getenvlist(pamh: *mut PamHandle) -> *mut *mut c_char;
    fn pam_set_item(pamh: *mut PamHandle, item_type: c_int, item: *const c_void) -> c_int;
    fn pam_strerror(pamh: *mut PamHandle, errnum: c_int) -> *const c_char;
}

struct ConvData {
    password: CString,
}

extern "C" fn pam_conversation(
    num_msg: c_int,
    msg: *mut *const PamMessage,
    resp: *mut *mut PamResponse,
    appdata_ptr: *mut c_void,
) -> c_int {
    if num_msg <= 0 || msg.is_null() || resp.is_null() || appdata_ptr.is_null() {
        return PAM_CONV_ERR;
    }
    unsafe {
        let data = &*(appdata_ptr as *const ConvData);
        let count = num_msg as usize;
        let responses = libc::calloc(count, std::mem::size_of::<PamResponse>()) as *mut PamResponse;
        if responses.is_null() {
            return PAM_CONV_ERR;
        }
        for i in 0..count {
            let m = &*(*msg.add(i));
            let r = &mut *responses.add(i);
            match m.msg_style {
                PAM_PROMPT_ECHO_OFF | PAM_PROMPT_ECHO_ON => {
                    r.resp = libc::strdup(data.password.as_ptr());
                    if r.resp.is_null() {
                        libc::free(responses as *mut c_void);
                        return PAM_CONV_ERR;
                    }
                }
                PAM_ERROR_MSG | PAM_TEXT_INFO => {
                    r.resp = ptr::null_mut();
                }
                _ => {
                    r.resp = ptr::null_mut();
                }
            }
            r.resp_retcode = 0;
        }
        *resp = responses;
    }
    PAM_SUCCESS
}

pub struct PamSession {
    handle: *mut PamHandle,
    session_open: bool,
    cred_established: bool,
    _conv_data: Box<ConvData>,
}

// PamSession has exclusive ownership of its pam_handle_t and is only moved
// between threads under a Mutex (never accessed concurrently).
unsafe impl Send for PamSession {}

impl PamSession {
    /// Verify username/password credentials via PAM (pam_authenticate + pam_acct_mgmt)
    /// without establishing credentials or opening a session. Used by the parent daemon
    /// for instant auth feedback while keeping the parent's loginuid/logind session untouched.
    pub fn verify_credentials(
        service: &str,
        username: &str,
        password: &str,
        tty: &str,
    ) -> Result<(), String> {
        let c_service = CString::new(service).map_err(|_| "invalid PAM service name")?;
        let c_user = CString::new(username).map_err(|_| "invalid username")?;
        let c_pass = CString::new(password).map_err(|_| "invalid password")?;

        let mut conv_data = Box::new(ConvData { password: c_pass });
        let conv = PamConv {
            conv: pam_conversation,
            appdata_ptr: (&mut *conv_data as *mut ConvData) as *mut c_void,
        };

        let mut handle: *mut PamHandle = ptr::null_mut();
        let rc = unsafe { pam_start(c_service.as_ptr(), c_user.as_ptr(), &conv, &mut handle) };
        if rc != PAM_SUCCESS || handle.is_null() {
            return Err(format!("pam_start failed (code {rc})"));
        }

        let sess = Self {
            handle,
            session_open: false,
            cred_established: false,
            _conv_data: conv_data,
        };

        if let Ok(c_tty) = CString::new(tty) {
            unsafe {
                let _ = pam_set_item(sess.handle, PAM_TTY, c_tty.as_ptr() as *const c_void);
            }
        }

        let rc = unsafe { pam_authenticate(sess.handle, 0) };
        if rc != PAM_SUCCESS {
            return Err(sess.strerror(rc));
        }

        let rc = unsafe { pam_acct_mgmt(sess.handle, 0) };
        if rc != PAM_SUCCESS {
            return Err(sess.strerror(rc));
        }

        Ok(())
    }

    /// Authenticate a user and establish credentials without opening the PAM
    /// session yet, so the greeter session can close cleanly before the user
    /// session claims the VT in systemd-logind.
    pub fn authenticate(
        service: &str,
        username: &str,
        password: &str,
        tty: &str,
        env_vars: &[(&str, &str)],
    ) -> Result<Self, String> {
        let c_service = CString::new(service).map_err(|_| "invalid PAM service name")?;
        let c_user = CString::new(username).map_err(|_| "invalid username")?;
        let c_pass = CString::new(password).map_err(|_| "invalid password")?;

        let mut conv_data = Box::new(ConvData { password: c_pass });
        let conv = PamConv {
            conv: pam_conversation,
            appdata_ptr: (&mut *conv_data as *mut ConvData) as *mut c_void,
        };

        let mut handle: *mut PamHandle = ptr::null_mut();
        let rc = unsafe { pam_start(c_service.as_ptr(), c_user.as_ptr(), &conv, &mut handle) };
        if rc != PAM_SUCCESS || handle.is_null() {
            return Err(format!("pam_start failed (code {rc})"));
        }

        let mut sess = Self {
            handle,
            session_open: false,
            cred_established: false,
            _conv_data: conv_data,
        };

        if let Ok(c_tty) = CString::new(tty) {
            unsafe {
                let _ = pam_set_item(sess.handle, PAM_TTY, c_tty.as_ptr() as *const c_void);
            }
        }

        for (k, v) in env_vars {
            if let Ok(kv) = CString::new(format!("{k}={v}")) {
                unsafe {
                    let _ = pam_putenv(sess.handle, kv.as_ptr());
                }
            }
        }

        let rc = unsafe { pam_authenticate(sess.handle, 0) };
        if rc != PAM_SUCCESS {
            return Err(sess.strerror(rc));
        }

        let rc = unsafe { pam_acct_mgmt(sess.handle, 0) };
        if rc != PAM_SUCCESS {
            return Err(sess.strerror(rc));
        }

        let rc = unsafe { pam_setcred(sess.handle, PAM_ESTABLISH_CRED) };
        if rc != PAM_SUCCESS {
            return Err(sess.strerror(rc));
        }
        sess.cred_established = true;

        Ok(sess)
    }

    /// Open the PAM session (triggers pam_systemd / logind seat & runtime dir).
    pub fn open_session(&mut self) -> Result<(), String> {
        if self.session_open {
            return Ok(());
        }
        let rc = unsafe { pam_open_session(self.handle, 0) };
        if rc != PAM_SUCCESS {
            return Err(self.strerror(rc));
        }
        self.session_open = true;
        Ok(())
    }

    /// Open a non-interactive PAM session for the unprivileged greeter user so
    /// systemd-logind creates /run/user/<greeter_uid> and grants seat0 DRM/input.
    pub fn open_greeter_session(
        service: &str,
        username: &str,
        tty: &str,
        env_vars: &[(&str, &str)],
    ) -> Result<Self, String> {
        let c_service = CString::new(service).map_err(|_| "invalid PAM service name")?;
        let c_user = CString::new(username).map_err(|_| "invalid greeter username")?;
        let c_pass = CString::new("").unwrap();

        let mut conv_data = Box::new(ConvData { password: c_pass });
        let conv = PamConv {
            conv: pam_conversation,
            appdata_ptr: (&mut *conv_data as *mut ConvData) as *mut c_void,
        };

        let mut handle: *mut PamHandle = ptr::null_mut();
        let rc = unsafe { pam_start(c_service.as_ptr(), c_user.as_ptr(), &conv, &mut handle) };
        if rc != PAM_SUCCESS || handle.is_null() {
            return Err(format!("pam_start(greeter) failed (code {rc})"));
        }

        let mut sess = Self {
            handle,
            session_open: false,
            cred_established: false,
            _conv_data: conv_data,
        };

        if let Ok(c_tty) = CString::new(tty) {
            unsafe {
                let _ = pam_set_item(sess.handle, PAM_TTY, c_tty.as_ptr() as *const c_void);
            }
        }

        for (k, v) in env_vars {
            if let Ok(kv) = CString::new(format!("{k}={v}")) {
                unsafe {
                    let _ = pam_putenv(sess.handle, kv.as_ptr());
                }
            }
        }

        let rc = unsafe { pam_setcred(sess.handle, PAM_ESTABLISH_CRED) };
        if rc == PAM_SUCCESS {
            sess.cred_established = true;
        }

        let rc = unsafe { pam_open_session(sess.handle, 0) };
        if rc != PAM_SUCCESS {
            return Err(sess.strerror(rc));
        }
        sess.session_open = true;

        Ok(sess)
    }

    pub fn env_list(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        unsafe {
            let list = pam_getenvlist(self.handle);
            if list.is_null() {
                return out;
            }
            let mut idx = 0usize;
            loop {
                let entry = *list.add(idx);
                if entry.is_null() {
                    break;
                }
                if let Ok(s) = CStr::from_ptr(entry).to_str() {
                    if let Some((k, v)) = s.split_once('=') {
                        out.push((k.to_string(), v.to_string()));
                    }
                }
                libc::free(entry as *mut c_void);
                idx += 1;
            }
            libc::free(list as *mut c_void);
        }
        out
    }

    fn strerror(&self, code: c_int) -> String {
        unsafe {
            let ptr = pam_strerror(self.handle, code);
            if ptr.is_null() {
                format!("PAM error {code}")
            } else {
                CStr::from_ptr(ptr).to_string_lossy().into_owned()
            }
        }
    }
}

impl Drop for PamSession {
    fn drop(&mut self) {
        if self.handle.is_null() {
            return;
        }
        unsafe {
            if self.session_open {
                let _ = pam_close_session(self.handle, PAM_SILENT);
            }
            if self.cred_established {
                let _ = pam_setcred(self.handle, PAM_DELETE_CRED | PAM_SILENT);
            }
            let _ = pam_end(self.handle, PAM_SUCCESS);
        }
        self.handle = ptr::null_mut();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pam_conversation_handles_all_styles_and_null_guards() {
        let mut conv_data = Box::new(ConvData {
            password: CString::new("s3cr3t").unwrap(),
        });
        let appdata = (&mut *conv_data as *mut ConvData) as *mut c_void;

        // Invalid args return PAM_CONV_ERR
        let mut out_resp: *mut PamResponse = ptr::null_mut();
        assert_eq!(
            pam_conversation(0, ptr::null_mut(), &mut out_resp, appdata),
            PAM_CONV_ERR
        );
        assert_eq!(
            pam_conversation(1, ptr::null_mut(), &mut out_resp, appdata),
            PAM_CONV_ERR
        );
        assert_eq!(
            pam_conversation(1, ptr::null_mut(), ptr::null_mut(), ptr::null_mut()),
            PAM_CONV_ERR
        );

        // Exercise ECHO_OFF, ECHO_ON, ERROR_MSG, TEXT_INFO, and unknown style
        let prompt = CString::new("Password:").unwrap();
        let msgs = [
            PamMessage { msg_style: PAM_PROMPT_ECHO_OFF, msg: prompt.as_ptr() },
            PamMessage { msg_style: PAM_PROMPT_ECHO_ON, msg: prompt.as_ptr() },
            PamMessage { msg_style: PAM_ERROR_MSG, msg: prompt.as_ptr() },
            PamMessage { msg_style: PAM_TEXT_INFO, msg: prompt.as_ptr() },
            PamMessage { msg_style: 99, msg: prompt.as_ptr() },
        ];
        let mut msg_ptrs: Vec<*const PamMessage> = msgs.iter().map(|m| m as *const PamMessage).collect();

        let rc = pam_conversation(
            msg_ptrs.len() as c_int,
            msg_ptrs.as_mut_ptr(),
            &mut out_resp,
            appdata,
        );
        assert_eq!(rc, PAM_SUCCESS);
        assert!(!out_resp.is_null());

        unsafe {
            for i in 0..msg_ptrs.len() {
                let r = &*out_resp.add(i);
                assert_eq!(r.resp_retcode, 0);
                if i < 2 {
                    assert!(!r.resp.is_null());
                    assert_eq!(CStr::from_ptr(r.resp).to_str().unwrap(), "s3cr3t");
                    libc::free(r.resp as *mut c_void);
                } else {
                    assert!(r.resp.is_null());
                }
            }
            libc::free(out_resp as *mut c_void);
        }
    }

    #[test]
    fn rejects_nul_inputs_and_handles_pam_env_and_auth_failure() {
        assert!(PamSession::verify_credentials("bad\0svc", "u", "p", "/dev/tty1").is_err());
        assert!(PamSession::verify_credentials("bdm", "bad\0u", "p", "/dev/tty1").is_err());
        assert!(PamSession::verify_credentials("bdm", "u", "bad\0p", "/dev/tty1").is_err());

        assert!(PamSession::authenticate("bad\0svc", "u", "p", "/dev/tty1", &[]).is_err());
        assert!(PamSession::authenticate("bdm", "bad\0u", "p", "/dev/tty1", &[]).is_err());
        assert!(PamSession::authenticate("bdm", "u", "bad\0p", "/dev/tty1", &[]).is_err());

        assert!(PamSession::open_greeter_session("bad\0svc", "greeter", "/dev/tty1", &[]).is_err());
        assert!(PamSession::open_greeter_session("bdm", "bad\0u", "/dev/tty1", &[]).is_err());

        // Real libpam call for nonexistent user fails cleanly and exercises strerror + Drop
        let err = PamSession::verify_credentials(
            "bdm",
            "bdm_nonexistent_test_user_99999",
            "wrong",
            "/dev/tty1",
        );
        assert!(err.is_err());

        let err2 = PamSession::authenticate(
            "bdm",
            "bdm_nonexistent_test_user_99999",
            "wrong",
            "/dev/tty1",
            &[("XDG_SEAT", "seat0")],
        );
        assert!(err2.is_err());

        let err3 = PamSession::open_greeter_session(
            "bdm",
            "bdm_nonexistent_test_user_99999",
            "/dev/tty1",
            &[("XDG_SESSION_CLASS", "greeter")],
        );
        assert!(err3.is_err());

        // Verify env_list() and open_session() against a real pam_handle_t created via pam_start + pam_putenv
        let c_svc = CString::new("bdm").unwrap();
        let c_usr = CString::new("nobody").unwrap();
        let mut conv_data = Box::new(ConvData {
            password: CString::new("").unwrap(),
        });
        let conv = PamConv {
            conv: pam_conversation,
            appdata_ptr: (&mut *conv_data as *mut ConvData) as *mut c_void,
        };
        let mut handle: *mut PamHandle = ptr::null_mut();
        let rc = unsafe { pam_start(c_svc.as_ptr(), c_usr.as_ptr(), &conv, &mut handle) };
        if rc == PAM_SUCCESS && !handle.is_null() {
            let mut sess = PamSession {
                handle,
                session_open: false,
                cred_established: false,
                _conv_data: conv_data,
            };
            let kv = CString::new("BDM_UNIT_TEST=yes").unwrap();
            unsafe {
                let _ = pam_putenv(sess.handle, kv.as_ptr());
            }
            let envs = sess.env_list();
            assert!(envs.iter().any(|(k, v)| k == "BDM_UNIT_TEST" && v == "yes"));
            assert!(!sess.strerror(PAM_CONV_ERR).is_empty());
            // Unprivileged open_session fails cleanly; setting session_open exercises idempotent guard
            let _ = sess.open_session();
            sess.session_open = true;
            assert!(sess.open_session().is_ok());
            sess.session_open = false;
        }
    }
}
