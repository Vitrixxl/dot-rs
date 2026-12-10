//! Le verrouillage (à venir : ext-session-lock + PAM).
pub fn lock() {
    crate::svc::spawn(&["loginctl", "lock-session"]);
}
