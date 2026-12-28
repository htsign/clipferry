//! 読み書きする形式を選び、クリップボードの内容とバイト列を相互に変換する

use super::{Offered, uri};
use crate::dib;
use crate::platform::{RawClip, SetClip};
use std::sync::Arc;

/// 自分が入れた内容であることを示す印
const ORIGIN: &str = "application/x-clipferry-origin";
const HINT: &str = "x-kde-passwordManagerHint";
const URI_LIST: &str = "text/uri-list";
const GNOME_FILES: &str = "x-special/gnome-copied-files";
const UTF8_TEXT: &str = "text/plain;charset=utf-8";
const UTF8_STRING: &str = "UTF8_STRING";
const PLAIN_TEXT: &str = "text/plain";
const STRING: &str = "STRING";
const PNG: &str = "image/png";
/// 読み取る画像の形式。優先する順に並べる
const IMAGES: [&str; 7] = [
    PNG,
    "image/jpeg",
    "image/webp",
    "image/gif",
    "image/bmp",
    "image/x-bmp",
    "image/x-MS-bmp",
];

/// 本文の候補の種類
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Files,
    Text,
    Image,
}

/// 読む形式の候補
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Candidates<'a> {
    /// パスワード管理アプリが付ける除外の印の形式。値は `is_secret` で判定し、本文として読まない
    pub hint: Option<&'a str>,
    /// 本文の形式。優先する順に並べる
    pub contents: Vec<(Kind, &'a str)>,
}

/// コピー元が出した形式の名前から、読む候補を選ぶ
/// 自分が入れた内容なら空を返す。除外の印は `respect_exclusion` のときだけ返す
pub fn candidates<'a>(names: &[&'a str], respect_exclusion: bool) -> Candidates<'a> {
    if names.contains(&ORIGIN) {
        return Candidates::default();
    }
    let find = |want: &str| names.iter().copied().find(|&name| name == want);
    let hint = find(HINT).filter(|_| respect_exclusion);
    let files = find(URI_LIST).or_else(|| find(GNOME_FILES));
    // 文字コードの名前を大文字で書くアプリがある
    let utf8 = names
        .iter()
        .copied()
        .find(|name| name.eq_ignore_ascii_case(UTF8_TEXT));
    let texts = [utf8, find(UTF8_STRING), find(PLAIN_TEXT), find(STRING)];
    let images = IMAGES.into_iter().filter_map(find);

    let contents = (files.map(|name| (Kind::Files, name)).into_iter())
        .chain(texts.into_iter().flatten().map(|name| (Kind::Text, name)))
        .chain(images.map(|name| (Kind::Image, name)))
        .collect();
    Candidates { hint, contents }
}

/// 除外の印の値から、内容を除外するかを返す。値を読めなかったときは `None` を渡す
pub fn is_secret(hint: Option<&[u8]>) -> bool {
    let Some(mut value) = hint else {
        return true;
    };
    while let [rest @ .., b'\n' | b'\r' | b'\0'] = value {
        value = rest;
    }
    value.is_empty() || value == b"secret"
}

/// 形式 `name` で読んだバイト列を `RawClip` にする。`kind` と `name` には、`candidates` が返した組を渡す
/// 使える内容が無ければ `None` を返す。呼び出し側は次の候補を読む
/// `host` はこの PC の名前
pub fn decode(kind: Kind, name: &str, mut data: Vec<u8>, host: &str) -> Option<RawClip> {
    if data.is_empty() {
        return None;
    }
    match kind {
        Kind::Files => {
            let paths = uri::to_paths(&data, host);
            (!paths.is_empty()).then_some(RawClip::Files(paths))
        }
        Kind::Image if name == PNG => {
            let len = dib::trim_png(&data)?.len();
            data.truncate(len);
            Some(RawClip::Png(data))
        }
        Kind::Image => Some(RawClip::Image(data)),
        Kind::Text => {
            // `text/plain` と `STRING` は、アプリによって文字コードが違う
            let text = match String::from_utf8(data) {
                Ok(text) => text,
                Err(e) if name == PLAIN_TEXT || name == STRING => {
                    e.as_bytes().iter().map(|&b| char::from(b)).collect()
                }
                Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
            };
            let text = text.trim_end_matches('\0').replace("\r\n", "\n");
            (!text.is_empty()).then_some(RawClip::Text(text))
        }
    }
}

/// 書き込む形式とバイト列を、優先する順に並べる
pub fn offer(clip: &SetClip) -> Offered {
    let mut formats: Vec<(&str, Arc<[u8]>)> = match clip {
        SetClip::Text(text) | SetClip::Secret(text) => {
            let data: Arc<[u8]> = text.replace("\r\n", "\n").into_bytes().into();
            // `STRING` は本来 Latin-1 だが、表せない文字が落ちないように UTF-8 のまま渡す
            [UTF8_TEXT, UTF8_STRING, PLAIN_TEXT, STRING, "TEXT"]
                .map(|name| (name, data.clone()))
                .into()
        }
        SetClip::Image { png } => vec![(PNG, png.as_slice().into())],
        // テキストの形式を付けると、このアプリの終了後に GNOME がパスをテキストとして残すことがあるので付けない
        SetClip::Files(paths) => {
            let uris: Vec<_> = paths
                .iter()
                .filter_map(|path| uri::from_path(path))
                .collect();
            let list: String = uris.iter().map(|uri| format!("{uri}\r\n")).collect();
            let gnome = format!("copy\n{}", uris.join("\n"));
            vec![
                (URI_LIST, list.into_bytes().into()),
                (GNOME_FILES, gnome.into_bytes().into()),
            ]
        }
    };
    if matches!(clip, SetClip::Secret(_)) {
        formats.push((HINT, Arc::from(&b"secret"[..])));
    }
    formats.push((ORIGIN, Arc::from(&[1][..])));
    formats
        .into_iter()
        .map(|(name, data)| (name.to_owned(), data))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    const ORIGIN: &str = "application/x-clipferry-origin";
    const HINT: &str = "x-kde-passwordManagerHint";
    const UTF8: &str = "text/plain;charset=utf-8";
    const GNOME: &str = "x-special/gnome-copied-files";

    #[derive(Debug, PartialEq)]
    enum Picked {
        Text(String),
        Files(Vec<PathBuf>),
        Png(Vec<u8>),
        Image(Vec<u8>),
    }

    fn picked(clip: RawClip) -> Picked {
        match clip {
            RawClip::Text(t) => Picked::Text(t),
            RawClip::Files(f) => Picked::Files(f),
            RawClip::Png(b) => Picked::Png(b),
            RawClip::Image(b) => Picked::Image(b),
        }
    }

    #[test]
    fn 読む候補はファイルとテキストと画像の順に選ぶ() {
        for (case, names, want) in [
            (
                "対応する形式が全てある",
                vec![
                    "image/x-MS-bmp",
                    "image/x-bmp",
                    "image/bmp",
                    "image/gif",
                    "image/webp",
                    "image/jpeg",
                    "image/png",
                    "STRING",
                    "text/plain",
                    "UTF8_STRING",
                    UTF8,
                    GNOME,
                    "text/uri-list",
                ],
                vec![
                    (Kind::Files, "text/uri-list"),
                    (Kind::Text, UTF8),
                    (Kind::Text, "UTF8_STRING"),
                    (Kind::Text, "text/plain"),
                    (Kind::Text, "STRING"),
                    (Kind::Image, "image/png"),
                    (Kind::Image, "image/jpeg"),
                    (Kind::Image, "image/webp"),
                    (Kind::Image, "image/gif"),
                    (Kind::Image, "image/bmp"),
                    (Kind::Image, "image/x-bmp"),
                    (Kind::Image, "image/x-MS-bmp"),
                ],
            ),
            (
                "ファイルの形式が gnome-copied-files だけ",
                vec!["text/plain", GNOME],
                vec![(Kind::Files, GNOME), (Kind::Text, "text/plain")],
            ),
            (
                "文字コードの名前が大文字",
                vec!["text/plain", "text/plain;charset=UTF-8"],
                vec![
                    (Kind::Text, "text/plain;charset=UTF-8"),
                    (Kind::Text, "text/plain"),
                ],
            ),
            (
                "対応する形式が無い",
                vec!["TARGETS", "image/tiff", "image/svg+xml"],
                vec![],
            ),
        ] {
            assert_eq!(candidates(&names, false).contents, want, "{case}");
        }
    }

    #[test]
    fn 使える内容が無い候補は飛ばして次の候補を選ぶ() {
        let png = crate::dib::encode_png(&image::RgbaImage::new(1, 1)).unwrap();
        let mut long = png.clone();
        long.extend_from_slice(&[0; 13]);
        let remote = b"file://hanako-pc/tmp/a\r\n".to_vec();
        let broken = png[..png.len() - 1].to_vec();

        for (case, offered, want) in [
            (
                "この PC のファイルがある",
                vec![
                    ("text/plain", b"a".to_vec()),
                    (GNOME, b"copy\nfile:///tmp/a".to_vec()),
                ],
                Some(Picked::Files(vec!["/tmp/a".into()])),
            ),
            (
                "ファイルが他の PC のものだけ",
                vec![
                    ("text/uri-list", remote.clone()),
                    ("text/plain", b"a".to_vec()),
                ],
                Some(Picked::Text("a".into())),
            ),
            (
                "テキストが空",
                vec![(UTF8, b"\0".to_vec()), ("image/png", long)],
                Some(Picked::Png(png)),
            ),
            (
                "PNG でない画像が 0 バイト",
                vec![("image/jpeg", vec![]), ("image/webp", b"webp".to_vec())],
                Some(Picked::Image(b"webp".to_vec())),
            ),
            (
                "PNG が壊れている",
                vec![
                    ("image/png", broken.clone()),
                    ("image/jpeg", b"jpeg".to_vec()),
                ],
                Some(Picked::Image(b"jpeg".to_vec())),
            ),
            (
                "どの候補も使えない",
                vec![
                    ("text/uri-list", remote),
                    (UTF8, vec![]),
                    ("image/png", broken),
                ],
                None,
            ),
        ] {
            let names: Vec<_> = offered.iter().map(|(name, _)| *name).collect();

            let contents = candidates(&names, false).contents;
            let got = contents.into_iter().find_map(|(kind, name)| {
                let (_, data) = offered.iter().find(|(n, _)| *n == name)?;
                decode(kind, name, data.clone(), "taro-pc")
            });

            assert_eq!(got.map(picked), want, "{case}");
        }
    }

    #[test]
    fn 自分が入れた内容なら読まない() {
        assert_eq!(
            candidates(&[UTF8, HINT, ORIGIN], true),
            Candidates::default()
        );
    }

    #[test]
    fn パスワードの印がある内容は無視する設定のときだけ除外する() {
        for (case, respect, hint, want) in [
            ("無視する設定", true, Some("secret"), true),
            ("無視する設定で印の値を読めない", true, None, true),
            ("無視する設定で印の値が別", true, Some("public"), false),
            (
                "無視する設定で印の値の末尾に改行と NUL がある",
                true,
                Some("secret\n\0"),
                true,
            ),
            ("無視する設定で印の値が空", true, Some(""), true),
            ("無視しない設定", false, Some("secret"), false),
        ] {
            let found = candidates(&[UTF8, HINT], respect);

            let excluded = found.hint == Some(HINT) && is_secret(hint.map(str::as_bytes));

            assert_eq!(excluded, want, "{case}");
            assert_eq!(found.contents, [(Kind::Text, UTF8)], "{case}");
        }
    }

    #[test]
    fn テキストは改行を揃え形式に合う文字コードで読む() {
        for (case, name, data, want) in [
            ("CRLF の改行", UTF8, &b"a\r\nb"[..], "a\nb"),
            ("末尾に NUL がある", UTF8, b"a\0", "a"),
            (
                "UTF-8 と決まった形式に不正なバイトがある",
                "UTF8_STRING",
                b"a\xffb",
                "a\u{fffd}b",
            ),
            (
                "文字コードが決まらない形式で UTF-8 として正しい",
                "text/plain",
                "あ".as_bytes(),
                "あ",
            ),
            (
                "文字コードが決まらない形式で UTF-8 として正しくない",
                "STRING",
                b"caf\xe9",
                "café",
            ),
        ] {
            assert_eq!(
                decode(Kind::Text, name, data.to_vec(), "taro-pc").map(picked),
                Some(Picked::Text(want.into())),
                "{case}"
            );
        }
    }

    #[test]
    fn 書き込む形式は内容の種類ごとに決まった順に並べる() {
        let text = |last: &[(&'static str, &'static [u8])]| {
            [UTF8, "UTF8_STRING", "text/plain", "STRING", "TEXT"]
                .map(|name| (name, &b"a\nb"[..]))
                .into_iter()
                .chain(last.iter().copied())
                .collect::<Vec<_>>()
        };
        for (case, clip, want) in [
            (
                "テキスト",
                SetClip::Text("a\r\nb".into()),
                text(&[(ORIGIN, &[1])]),
            ),
            (
                "秘密",
                SetClip::Secret("a\r\nb".into()),
                text(&[(HINT, b"secret"), (ORIGIN, &[1])]),
            ),
            (
                "画像",
                SetClip::Image {
                    png: b"png".to_vec(),
                },
                vec![("image/png", b"png"), (ORIGIN, &[1])],
            ),
            (
                "ファイル",
                SetClip::Files(vec!["/tmp/a b".into(), "/tmp/c".into()]),
                vec![
                    ("text/uri-list", b"file:///tmp/a%20b\r\nfile:///tmp/c\r\n"),
                    (GNOME, b"copy\nfile:///tmp/a%20b\nfile:///tmp/c"),
                    (ORIGIN, &[1]),
                ],
            ),
            (
                "絶対パスにできないファイルがある",
                SetClip::Files(vec!["".into(), "/tmp/c".into()]),
                vec![
                    ("text/uri-list", b"file:///tmp/c\r\n"),
                    (GNOME, b"copy\nfile:///tmp/c"),
                    (ORIGIN, &[1]),
                ],
            ),
        ] {
            let offered = offer(&clip);

            let got: Vec<_> = offered
                .iter()
                .map(|(name, data)| (name.as_str(), &data[..]))
                .collect();
            assert_eq!(got, want, "{case}");
        }
    }
}
