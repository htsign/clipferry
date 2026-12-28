//! OS に依存する処理。Windows 以外では、まだ実装していない処理の代わりに stub の仮実装を使う

use std::path::PathBuf;

/// クリップボードから読んだままの内容
pub enum RawClip {
    Text(String),
    Files(Vec<PathBuf>),
    Png(Vec<u8>),
    #[cfg(windows)]
    Dib(Vec<u8>),
    /// PNG 以外の形式で符号化された画像（JPEG 等）
    #[cfg(not(windows))]
    Image(Vec<u8>),
}

/// クリップボードへ入れる内容
pub enum SetClip {
    Text(String),
    /// 履歴やクラウドに残らないようにして入れる（ペアリングリンク用）
    Secret(String),
    Files(Vec<PathBuf>),
    Image {
        png: Vec<u8>,
        #[cfg(windows)]
        dib: Vec<u8>,
    },
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::*;

#[cfg(not(windows))]
mod linux;
#[cfg(not(windows))]
pub use linux::*;
#[cfg(not(windows))]
mod stub;
#[cfg(not(windows))]
pub use stub::*;
