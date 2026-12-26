//! OS に依存する処理。Windows 以外は画面を確認するための仮実装

use std::path::PathBuf;

/// クリップボードから読んだままの内容
pub enum RawClip {
    Text(String),
    Files(Vec<PathBuf>),
    Png(Vec<u8>),
    Dib(Vec<u8>),
}

/// クリップボードへ入れる内容
pub enum SetClip {
    Text(String),
    /// 履歴やクラウドに残らないようにして入れる（ペアリングリンク用）
    Secret(String),
    Files(Vec<PathBuf>),
    Image {
        png: Vec<u8>,
        dib: Vec<u8>,
    },
}

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use self::windows::*;

#[cfg(not(windows))]
mod stub;
#[cfg(not(windows))]
pub use stub::*;
