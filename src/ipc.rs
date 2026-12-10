//! Les commandes : une ligne sur une socket Unix, comme `qs ipc call` le faisait.
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;

use smithay_client_toolkit::reexports::calloop::{generic::Generic, Interest, LoopHandle, Mode, PostAction};

use crate::wl::State;

pub fn path() -> PathBuf {
    let dir = std::env::var("XDG_RUNTIME_DIR").unwrap_or_else(|_| "/tmp".into());
    let name = std::env::var("DOT_SOCKET").unwrap_or_else(|_| "dot.sock".into());
    PathBuf::from(dir).join(name)
}

pub fn send(args: &[String]) -> anyhow::Result<()> {
    // `dot ipc call island control`, comme `qs ipc call …` : le « call » est facultatif.
    let args = if args.first().is_some_and(|a| a == "call") { &args[1..] } else { args };
    let mut s = UnixStream::connect(path())?;
    writeln!(s, "{}", args.join("\u{1f}"))?;
    let mut reply = String::new();
    BufReader::new(s).read_line(&mut reply)?;
    print!("{reply}");
    Ok(())
}

pub fn listen(handle: &LoopHandle<'static, State>, run: impl Fn(&[&str]) -> String + 'static) {
    let p = path();
    let _ = std::fs::remove_file(&p);
    let Ok(listener) = UnixListener::bind(&p) else { return };
    let _ = listener.set_nonblocking(true);
    let _ = handle.insert_source(Generic::new(listener, Interest::READ, Mode::Level), move |_, l, _| {
        while let Ok((mut s, _)) = l.accept() {
            let _ = s.set_nonblocking(false);
            let mut line = String::new();
            if BufReader::new(&s).read_line(&mut line).is_ok() {
                let parts: Vec<&str> = line.trim_end().split('\u{1f}').collect();
                let out = run(&parts);
                let _ = writeln!(s, "{out}");
            }
        }
        Ok(PostAction::Continue)
    });
}
