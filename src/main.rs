//! Dot : le bureau, en Rust. `dot` lance le shell ; `dot ipc <cible> <fonction> [args]` lui parle.
mod apps;
mod clock;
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

slint::include_modules!();

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("ipc") {
        return ipc::send(&args[1..]);
    }
    platform::DotPlatform::install();
    // `dot window notes` : une seule fenêtre, sans le reste du bureau (tests, cage).
    if args.first().map(String::as_str) == Some("window") {
        apps::STANDALONE.with(|s| s.set(true));
        let name = args.get(1).cloned().unwrap_or_default();
        shell::STANDALONE_APP.with(|a| *a.borrow_mut() = Some(name));
    }
    slint::run_event_loop_until_quit()?;
    Ok(())
}
