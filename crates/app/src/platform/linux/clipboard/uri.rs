//! `file:` の URI とパスの変換

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode, percent_encode};
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};

/// URI のパスでエンコードするバイト
const ENCODED: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'/')
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~')
    .remove(b'!')
    .remove(b'$')
    .remove(b'&')
    .remove(b'\'')
    .remove(b'(')
    .remove(b')')
    .remove(b'*')
    .remove(b'+')
    .remove(b',')
    .remove(b';')
    .remove(b'=')
    .remove(b':')
    .remove(b'@');

/// `text/uri-list` か `x-special/gnome-copied-files` の内容から、この PC のファイルのパスを順に取り出す
/// `host` はこの PC の名前
pub fn to_paths(mut list: &[u8], host: &str) -> Vec<PathBuf> {
    // 末尾に NUL を付けるアプリがあっても、最後のファイルを捨てない
    while let [rest @ .., 0] = list {
        list = rest;
    }
    list.split(|&b| b == b'\n')
        .map(|line| line.strip_suffix(b"\r").unwrap_or(line))
        .filter_map(|line| to_path(line, host))
        .collect()
}

/// 1 行の URI がこの PC のファイルを指していれば、そのパスを返す
fn to_path(uri: &[u8], host: &str) -> Option<PathBuf> {
    let (scheme, rest) = uri.split_at_checked(5)?;
    if !scheme.eq_ignore_ascii_case(b"file:") {
        return None;
    }
    let path = match rest.strip_prefix(b"//") {
        Some(rest) => {
            let (authority, path) = rest.split_at(rest.iter().position(|&b| b == b'/')?);
            let local = authority.is_empty()
                || authority.eq_ignore_ascii_case(b"localhost")
                || authority.eq_ignore_ascii_case(host.as_bytes());
            local.then_some(path)?
        }
        None => rest,
    };
    let path: Vec<u8> = percent_decode(path).collect();
    (path.starts_with(b"/") && !path.contains(&0)).then(|| OsString::from_vec(path).into())
}

/// パスを `file:` の URI にする。相対パスは現在のディレクトリを起点にした絶対パスにする
/// 絶対パスにできなければ `None` を返す
pub fn from_path(path: &Path) -> Option<String> {
    // 相対パスのままでは、最初の要素がホスト名として読まれる
    let path = std::path::absolute(path).ok()?;
    let path = percent_encode(path.as_os_str().as_bytes(), ENCODED);
    Some(format!("file://{path}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ファイルの一覧からこの_pc_のパスを順に取り出す() {
        for (case, list, want) in [
            (
                "コメントと空行があり CRLF で区切る uri-list",
                "# comment\r\nfile:///home/taro/a%20b.txt\r\n\r\nfile:///tmp/%E3%81%82\r\n",
                ["/home/taro/a b.txt", "/tmp/あ"],
            ),
            (
                "LF で区切る uri-list",
                "file:///tmp/a\nfile:///tmp/b",
                ["/tmp/a", "/tmp/b"],
            ),
            (
                "切り取りの gnome-copied-files",
                "cut\nfile:///tmp/a\nfile:///tmp/b",
                ["/tmp/a", "/tmp/b"],
            ),
        ] {
            assert_eq!(
                to_paths(list.as_bytes(), "taro-pc"),
                want.map(PathBuf::from),
                "{case}"
            );
        }
    }

    #[test]
    fn この_pc_のファイルを指す_uri_だけを受け取る() {
        for (case, list, want) in [
            ("ホスト名が空", "file:///tmp/a", Some("/tmp/a")),
            ("ホスト名の部分が無い", "file:/tmp/a", Some("/tmp/a")),
            ("localhost", "file://localhost/tmp/a", Some("/tmp/a")),
            ("この PC の名前", "file://taro-pc/tmp/a", Some("/tmp/a")),
            ("大文字のスキーム", "FILE:///tmp/a", Some("/tmp/a")),
            (
                "大文字と小文字が違うこの PC の名前",
                "file://Taro-PC/tmp/a",
                Some("/tmp/a"),
            ),
            (
                "この PC の完全修飾名",
                "file://taro-pc.example.com/tmp/a",
                None,
            ),
            (
                "不正なパーセントエンコード",
                "file:///tmp/100%zz%",
                Some("/tmp/100%zz%"),
            ),
            ("他の PC の名前", "file://hanako-pc/tmp/a", None),
            ("ファイル以外の URI", "https://example.com/tmp/a", None),
            ("絶対パスでない", "file:tmp/a", None),
            ("NUL を含む", "file:///tmp/a%00b", None),
            ("末尾に生の NUL がある", "file:///tmp/a\0", Some("/tmp/a")),
            (
                "他の PC のファイルが混ざる",
                "file://hanako-pc/tmp/b\r\nfile:///tmp/a\r\n",
                Some("/tmp/a"),
            ),
        ] {
            assert_eq!(
                to_paths(list.as_bytes(), "taro-pc"),
                want.map(PathBuf::from).into_iter().collect::<Vec<_>>(),
                "{case}"
            );
        }
    }

    #[test]
    fn utf_8_でないパスも_uri_にして元に戻せる() {
        let path = PathBuf::from(OsString::from_vec(
            b"/tmp/\xff %#?[]aZ9-_.~!$&'()*+,;=:@".to_vec(),
        ));

        let uri = from_path(&path).unwrap();

        assert_eq!(uri, "file:///tmp/%FF%20%25%23%3F%5B%5DaZ9-_.~!$&'()*+,;=:@");
        assert_eq!(to_paths(uri.as_bytes(), "taro-pc"), [path]);
    }

    #[test]
    fn 相対パスは絶対パスの_uri_にする() {
        let uri = from_path(Path::new("data/a")).unwrap();

        assert_eq!(
            to_paths(uri.as_bytes(), "taro-pc"),
            [std::env::current_dir().unwrap().join("data/a")]
        );
    }
}
