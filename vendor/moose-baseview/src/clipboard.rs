pub fn copy_to_clipboard(data: &str) {
    crate::platform::copy_to_clipboard(data)
}

/// The text on the system clipboard, where the platform can read it.
pub fn paste_from_clipboard() -> Option<String> {
    crate::platform::paste_from_clipboard()
}
