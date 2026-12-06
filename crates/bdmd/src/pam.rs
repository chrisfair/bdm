use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::ptr;

const PAM_SUCCESS: c_int = 0;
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
    pub fn authenticate(
        service: &str,
        username: &str,
        password: &str,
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
