use crate::crypto;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Id(pub [u8; 16]);

impl Id {
    pub fn random() -> Self {
        Self(crypto::random())
    }
    pub fn parse(s: &str) -> Option<Self> {
        crypto::unhex(s).map(Self)
    }
}
impl fmt::Display for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&crypto::hex(&self.0))
    }
}
impl fmt::Debug for Id {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{self}")
    }
}
impl Serialize for Id {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}
impl<'de> Deserialize<'de> for Id {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let s = String::deserialize(d)?;
        Id::parse(&s).ok_or_else(|| serde::de::Error::custom("ID は 32 桁の 16 進数"))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Text,
    Image,
    Files,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Item {
    pub name: String,
    #[serde(default)]
    pub mime: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Header {
    pub id: Id,
    pub origin: Id,
    #[serde(default)]
    pub origin_name: String,
    pub ts: i64,
    pub kind: Kind,
    #[serde(default)]
    pub items: Vec<Item>,
    pub size: u64,
    #[serde(default)]
    pub catchup: bool,
}

pub const MAX_ITEMS: usize = 2000;

impl Header {
    /// 相手から届いたヘッダーが矛盾していないか
    pub fn is_valid(&self) -> bool {
        match self.kind {
            Kind::Text => self.items.is_empty(),
            Kind::Image => self.items.len() == 1 && self.items[0].size == self.size,
            Kind::Files => {
                !self.items.is_empty()
                    && self.items.len() <= MAX_ITEMS
                    && self
                        .items
                        .iter()
                        .try_fold(0u64, |a, i| a.checked_add(i.size))
                        == Some(self.size)
            }
        }
    }
}

#[derive(Clone, Debug)]
pub enum Payload {
    Bytes(Arc<[u8]>),
    Files {
        /// `Header::items` と同じ順の実ファイル
        files: Vec<PathBuf>,
        /// クリップボードに載せる最上位のファイル・フォルダー
        tops: Vec<PathBuf>,
    },
}

#[derive(Clone, Debug)]
pub struct Clip {
    pub header: Header,
    pub payload: Payload,
}

impl Clip {
    pub fn text(&self) -> Option<&str> {
        match (&self.header.kind, &self.payload) {
            (Kind::Text, Payload::Bytes(b)) => std::str::from_utf8(b).ok(),
            _ => None,
        }
    }

    pub fn bytes(&self) -> Option<&Arc<[u8]>> {
        match &self.payload {
            Payload::Bytes(b) => Some(b),
            Payload::Files { .. } => None,
        }
    }

    /// 同じ内容かどうかを見分けるための値。ファイルは中身を読まず、名前と大きさで判定する
    pub fn content_hash(&self) -> [u8; 32] {
        content_hash(self.header.kind, &self.header.items, &self.payload)
    }
}

pub fn content_hash(kind: Kind, items: &[Item], payload: &Payload) -> [u8; 32] {
    let mut buf = vec![kind as u8];
    match payload {
        Payload::Bytes(b) => buf.extend_from_slice(&crypto::sha256(b)),
        Payload::Files { tops, .. } => {
            for i in items {
                buf.extend_from_slice(i.name.as_bytes());
                buf.push(0);
                buf.extend_from_slice(&i.size.to_be_bytes());
            }
            for t in tops {
                buf.extend_from_slice(t.to_string_lossy().as_bytes());
                buf.push(0);
            }
        }
    }
    crypto::sha256(&buf)
}

/// この端末でコピーされた内容
#[derive(Clone, Debug)]
pub enum Content {
    Text(String),
    Image { mime: String, data: Vec<u8> },
    Files(Vec<PathBuf>),
}

type Parts = (Kind, Vec<Item>, Payload, u64);

impl Content {
    /// フォルダーは中のファイルへ展開する。空なら None
    pub fn into_parts(self) -> std::io::Result<Option<Parts>> {
        Ok(match self {
            Content::Text(t) if t.is_empty() => None,
            Content::Text(t) => {
                let b: Arc<[u8]> = t.into_bytes().into();
                let n = b.len() as u64;
                Some((Kind::Text, vec![], Payload::Bytes(b), n))
            }
            Content::Image { data, .. } if data.is_empty() => None,
            Content::Image { mime, data } => {
                let n = data.len() as u64;
                let ext = if mime == "image/jpeg" {
                    "jpg"
                } else {
                    mime.rsplit('/').next().unwrap_or("png")
                };
                let item = Item {
                    name: format!("image.{ext}"),
                    mime,
                    size: n,
                };
                Some((Kind::Image, vec![item], Payload::Bytes(data.into()), n))
            }
            Content::Files(tops) => {
                let mut items = Vec::new();
                let mut files = Vec::new();
                for top in &tops {
                    let name = top.file_name().map(|n| n.to_string_lossy().into_owned());
                    let Some(name) = name else { continue };
                    expand(top, name, &mut items, &mut files)?;
                }
                if items.is_empty() {
                    return Ok(None);
                }
                let total = items.iter().map(|i: &Item| i.size).sum();
                Some((Kind::Files, items, Payload::Files { files, tops }, total))
            }
        })
    }
}

fn expand(
    path: &Path,
    name: String,
    items: &mut Vec<Item>,
    files: &mut Vec<PathBuf>,
) -> std::io::Result<()> {
    if items.len() > MAX_ITEMS {
        return Err(std::io::Error::other(format!(
            "ファイルが多すぎます（上限 {MAX_ITEMS} 個）"
        )));
    }
    // リンク先をたどると循環することがあるので、フォルダーへのリンクは送らない
    let link = std::fs::symlink_metadata(path)?.is_symlink();
    let meta = std::fs::metadata(path)?;
    if meta.is_dir() {
        if link {
            return Ok(());
        }
        let mut children: Vec<_> = std::fs::read_dir(path)?.collect::<Result<_, _>>()?;
        children.sort_by_key(|e| e.file_name());
        for c in children {
            expand(
                &c.path(),
                format!("{name}/{}", c.file_name().to_string_lossy()),
                items,
                files,
            )?;
        }
    } else if meta.is_file() {
        items.push(Item {
            name,
            mime: String::new(),
            size: meta.len(),
        });
        files.push(path.to_path_buf());
    }
    Ok(())
}

/// 相手から届いたファイル名を、Windows でも安全な相対パスにする。
/// 親フォルダーへ抜ける指定、ドライブ指定、予約名を無効にする
pub fn sanitize_path(name: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for part in name.split(['/', '\\']) {
        let mut s: String = part
            .chars()
            .map(|c| {
                if c.is_control() || r#"<>:"|?*"#.contains(c) {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        s.truncate(s.trim_end_matches(['.', ' ']).len());
        let s = s.trim_start();
        if s.is_empty() {
            continue;
        }
        let stem = s
            .split('.')
            .next()
            .unwrap_or("")
            .trim_end()
            .to_ascii_uppercase();
        let reserved = matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || (stem.chars().count() == 4
            && (stem.starts_with("COM") || stem.starts_with("LPT"))
            && stem
                .chars()
                .last()
                .is_some_and(|c| c.is_ascii_digit() || "¹²³".contains(c)));
        let s = if reserved {
            format!("_{s}")
        } else {
            s.to_owned()
        };
        out.push(shorten(&s));
    }
    if out.as_os_str().is_empty() {
        out.push("file");
    }
    out
}

/// 拡張子を残して 120 文字以内に縮める
fn shorten(s: &str) -> String {
    const MAX: usize = 120;
    if s.chars().count() <= MAX {
        return s.to_owned();
    }
    let ext = s
        .rsplit_once('.')
        .map(|(_, e)| e)
        .filter(|e| e.chars().count() <= 16);
    match ext {
        Some(e) => {
            let keep = MAX - e.chars().count() - 1;
            format!("{}.{e}", s.chars().take(keep).collect::<String>())
        }
        None => s.chars().take(MAX).collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 危険なファイル名を無害化する() {
        let p = |s: &str| sanitize_path(s).to_string_lossy().replace('\\', "/");
        assert_eq!(p("../../etc/passwd"), "etc/passwd");
        assert_eq!(p(r"C:\Windows\a.txt"), "C_/Windows/a.txt");
        assert_eq!(p("a/../b.txt"), "a/b.txt");
        assert_eq!(p("NUL.txt"), "_NUL.txt");
        assert_eq!(p("com1"), "_com1");
        assert_eq!(p("comet"), "comet");
        assert_eq!(p("x:stream"), "x_stream");
        assert_eq!(p("trailing. . "), "trailing");
        assert_eq!(p("/"), "file");
        assert_eq!(p("資料/見積 (最終).xlsx"), "資料/見積 (最終).xlsx");
        let long = p(&format!("{}.png", "あ".repeat(300)));
        assert!(long.ends_with(".png") && long.chars().count() == 120);
    }

    #[test]
    fn フォルダーを相対パスで展開する() {
        let d = tempfile::tempdir().unwrap();
        let top = d.path().join("top");
        std::fs::create_dir_all(top.join("sub")).unwrap();
        std::fs::write(top.join("a.txt"), "aaa").unwrap();
        std::fs::write(top.join("sub/b.txt"), "bb").unwrap();
        let (kind, items, _, size) = Content::Files(vec![top]).into_parts().unwrap().unwrap();
        assert_eq!(kind, Kind::Files);
        assert_eq!(size, 5);
        let names: Vec<_> = items.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["top/a.txt", "top/sub/b.txt"]);
    }
}
