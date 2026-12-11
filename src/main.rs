//! Dot : le bureau, en Rust. `dot` lance le shell ; `dot ipc <cible> <fonction> [args]` lui parle.
mod apps;
mod clock;
mod greeter;
mod icons;
mod lock;
mod pam;
mod svc;
mod hypr;
mod ipc;
mod overview;
mod platform;
mod shell;
mod shot;
mod wallpaper;
mod wl;
mod drag;

slint::include_modules!();

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("ipc") {
        return ipc::send(&args[1..]);
    }
    platform::DotPlatform::install();
    // `dot window notes` : une seule fenêtre, sans le reste du bureau (tests, cage).
    // `dot greeter` : l'écran de connexion de greetd, seul aussi.
    let first = args.first().map(String::as_str);
    if matches!(first, Some("window" | "greeter")) {
        apps::STANDALONE.with(|s| s.set(true));
        let name = if first == Some("greeter") { "greeter".into() } else { args.get(1).cloned().unwrap_or_default() };
        shell::STANDALONE_APP.with(|a| *a.borrow_mut() = Some(name));
    }
    slint::run_event_loop_until_quit()?;
    Ok(())
}
