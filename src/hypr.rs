//! Hyprland : ses commandes (Lua) et ses événements.
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;

fn socket(name: &str) -> Option<std::path::PathBuf> {
    let sig = std::env::var("HYPRLAND_INSTANCE_SIGNATURE").ok()?;
    let dir = std::env::var("XDG_RUNTIME_DIR").ok()?;
    Some(std::path::PathBuf::from(dir).join("hypr").join(sig).join(name))
}

/// Une requête à Hyprland (`j/monitors`, `dispatch …`) : sa réponse.
pub fn request(cmd: &str) -> Option<String> {
    let mut s = UnixStream::connect(socket(".socket.sock")?).ok()?;
    s.write_all(cmd.as_bytes()).ok()?;
    let mut out = String::new();
    s.read_to_string(&mut out).ok()?;
    Some(out)
}

/// Un dispatch Lua, comme `hyprctl dispatch 'hl.dsp…'`.
pub fn dispatch(lua: &str) {
    let lua = lua.to_string();
    std::thread::spawn(move || request(&format!("dispatch {lua}")));
}
