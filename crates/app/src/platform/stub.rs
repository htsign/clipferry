use super::SetClip;
use crate::app::App;
use std::path::PathBuf;
use std::sync::Arc;

pub fn protect(b: &[u8]) -> std::io::Result<Vec<u8>> {
    Ok(b.to_vec())
}
pub fn unprotect(b: &[u8]) -> Option<Vec<u8>> {
    Some(b.to_vec())
}
pub fn computer_name() -> String {
    "TEST-PC".into()
}
pub fn user_name() -> String {
    "test-user".into()
}
pub fn notify(_title: &str, _text: &str) {}
pub fn set_tooltip(_peers: usize) {}
pub fn set_clipboard(_c: SetClip) {}
pub fn reload_hotkey() {}
pub fn autostart() -> bool {
    false
}
pub fn set_autostart(_on: bool) -> std::io::Result<()> {
    Ok(())
}
pub fn single_instance() -> bool {
    true
}
pub fn start_shell(_app: Arc<App>) -> std::io::Result<()> {
    Ok(())
}
pub fn stop_shell() {}
pub const FONTS: &[&str] = &["/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc"];
pub const EMOJI_FONTS: &[&str] = &[];
pub fn adopt_window(_hwnd: isize) {}
pub fn save_file_dialog(
    _owner: Option<isize>,
    _file_name: &str,
) -> std::io::Result<Option<PathBuf>> {
    Ok(None)
}
pub fn open_file_dialog(_owner: Option<isize>) -> std::io::Result<Option<PathBuf>> {
    Ok(None)
}
pub const HAS_FIREWALL: bool = true;
pub fn allow_firewall() {}
