pub use crate::platform::x11::window_thread::WindowThreadControl;
use crate::platform::x11::window_thread::WindowThreadHandle;

pub type WindowHandle = WindowThreadHandle;

pub fn copy_to_clipboard(_data: &str) {
    unimplemented!()
}

pub fn paste_from_clipboard() -> Option<String> {
    None
}
