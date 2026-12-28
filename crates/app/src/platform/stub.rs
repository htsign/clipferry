use super::SetClip;
use crate::app::App;
use std::path::PathBuf;
use std::sync::Arc;

pub struct Vault;
impl Vault {
    pub fn seal(&self, _field: &str, plain: &[u8]) -> std::io::Result<Vec<u8>> {
        Ok(plain.to_vec())
    }
    pub fn open(&self, _field: &str, sealed: &[u8]) -> Option<Vec<u8>> {
        Some(sealed.to_vec())
    }
}
/// 守る手段を得られない理由
pub enum Unavailable {
    NoProvider(String),
}
impl Unavailable {
    pub fn message(&self) -> &'static str {
        match self {
            Self::NoProvider(_) => "キーの保管先に繋がりません",
        }
    }
}
pub fn open_vault() -> Result<Vault, Unavailable> {
    Ok(Vault)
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
