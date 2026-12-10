//! Vérifier un mot de passe par PAM (service « login », comme le PamContext de Quickshell).
use std::ffi::{CStr, CString, c_char, c_int, c_void};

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
#[repr(C)]
struct PamConv {
    conv: extern "C" fn(c_int, *mut *const PamMessage, *mut *mut PamResponse, *mut c_void) -> c_int,
    appdata: *mut c_void,
}

#[link(name = "pam")]
unsafe extern "C" {
    fn pam_start(service: *const c_char, user: *const c_char, conv: *const PamConv, handle: *mut *mut c_void) -> c_int;
    fn pam_authenticate(handle: *mut c_void, flags: c_int) -> c_int;
    fn pam_set_item(handle: *mut c_void, item: c_int, value: *const c_void) -> c_int;
    fn pam_end(handle: *mut c_void, status: c_int) -> c_int;
}

const PAM_PROMPT_ECHO_OFF: c_int = 1;
const PAM_FAIL_DELAY: c_int = 10;

/// Le délai après un échec, c'est nous qui le gérons : on ne l'attend pas. Sans ça, libpam dort
/// environ 2 s avant de répondre « faux » (pam_faildelay) ; « juste » répond tout de suite.
extern "C" fn no_delay(_retval: c_int, _usec: libc::c_uint, _data: *mut c_void) {}
const PAM_PROMPT_ECHO_ON: c_int = 2;

/// Répond le mot de passe à chaque question de PAM (libpam libère les réponses).
extern "C" fn conv(n: c_int, msgs: *mut *const PamMessage, resp: *mut *mut PamResponse, data: *mut c_void) -> c_int {
    unsafe {
        let out = libc::calloc(n as usize, std::mem::size_of::<PamResponse>()) as *mut PamResponse;
        if out.is_null() {
            return 5; // PAM_BUF_ERR
        }
        let pass = data as *const c_char;
        for i in 0..n as usize {
            let m = *msgs.add(i);
            let style = (*m).msg_style;
            if style == PAM_PROMPT_ECHO_OFF || style == PAM_PROMPT_ECHO_ON {
                (*out.add(i)).resp = libc::strdup(pass);
            }
        }
        *resp = out;
    }
    0
}

/// Vrai si `password` est celui de l'utilisateur courant. Bloquant (PAM peut attendre) : depuis un fil.
/// Pas de test automatique : chaque échec compte pour pam_faillock, qui bloquerait le compte.
pub fn check(password: &str) -> bool {
    // Banc d'essai (un Hyprland imbriqué) : un mot de passe de test, sans PAM ni pam_faillock.
    if let Ok(t) = std::env::var("DOT_LOCK_TEST_PASSWORD") {
        return !t.is_empty() && t == password;
    }
    let user = unsafe {
        let pw = libc::getpwuid(libc::getuid());
        if pw.is_null() { return false }
        CStr::from_ptr((*pw).pw_name).to_owned()
    };
    let Ok(pass) = CString::new(password) else { return false };
    let service = CString::new(std::env::var("DOT_PAM_SERVICE").unwrap_or_else(|_| "login".into())).unwrap();
    let c = PamConv { conv, appdata: pass.as_ptr() as *mut c_void };
    let mut h: *mut c_void = std::ptr::null_mut();
    unsafe {
        if pam_start(service.as_ptr(), user.as_ptr(), &c, &mut h) != 0 {
            return false;
        }
        pam_set_item(h, PAM_FAIL_DELAY, no_delay as *const c_void);
        let r = pam_authenticate(h, 0);
        pam_end(h, r);
        r == 0
    }
}
