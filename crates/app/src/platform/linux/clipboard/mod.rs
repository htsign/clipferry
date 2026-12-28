//! X11 と Wayland のクリップボードに共通の処理

mod format;
mod shadow;
mod uri;

use std::sync::Arc;

/// 書き込む内容。形式の名前とバイト列の組を、優先する順に並べる
pub type Offered = Arc<[(String, Arc<[u8]>)]>;
