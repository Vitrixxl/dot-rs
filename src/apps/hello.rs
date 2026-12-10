use crate::HelloWindow;

pub fn open() -> HelloWindow {
    super::toplevel("hello", (300, 200), || HelloWindow::new().unwrap())
}
