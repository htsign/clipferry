//! 除外の印が消えて残った写しの判定
//! GNOME は、コピー元のアプリが終了すると 1 つの形式だけを写して残す
//! そのため除外の印は消え、ファイルでは添えられたテキストだけが残る

use crate::platform::RawClip;
use clipferry_core::crypto::sha256;

/// 送らないテキストのハッシュを 1 件だけ覚える
#[derive(Default)]
pub struct Shadow {
    hash: Option<[u8; 32]>,
}

impl Shadow {
    /// 内容を除外したときに呼ぶ。`text` は除外した内容のうちのテキストで、その内容を覚える
    /// テキストが無いか読めなかったときは `None` を渡す。前に覚えたテキストは残る
    pub fn exclude(&mut self, text: Option<&RawClip>) {
        if let Some(hash) = text.and_then(text_hash) {
            self.hash = Some(hash);
        }
    }

    /// 内容を読んだときに呼び、その内容をアプリに渡してよいかを返す。覚えたテキストと同じなら渡さない
    /// 渡すときは覚えていたテキストを忘れる
    /// `attached` はファイルに添えられていたテキスト。渡すときにあれば、代わりにこれを覚える
    pub fn passes(&mut self, clip: &RawClip, attached: Option<&RawClip>) -> bool {
        // 長いテキストもあるので、比べる相手があるときだけハッシュを計算する
        if self.hash.is_some() && text_hash(clip) == self.hash {
            return false;
        }
        self.hash = attached.and_then(text_hash);
        true
    }
}

/// テキストならそのハッシュを返す
fn text_hash(clip: &RawClip) -> Option<[u8; 32]> {
    match clip {
        RawClip::Text(text) => Some(sha256(text.as_bytes())),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(s: &str) -> RawClip {
        RawClip::Text(s.into())
    }

    #[test]
    fn 除外した内容が印なしで現れても渡さない() {
        let mut shadow = Shadow::default();
        shadow.exclude(Some(&text("password")));

        assert!(!shadow.passes(&text("password"), None));
        assert!(!shadow.passes(&text("password"), None), "続けて現れたとき");
    }

    #[test]
    fn 別の内容を挟めば除外した内容と同じテキストも渡す() {
        for (case, other) in [
            ("別のテキスト", text("other")),
            ("画像", RawClip::Png(vec![1])),
            ("ファイル", RawClip::Files(vec!["/tmp/a".into()])),
        ] {
            let mut shadow = Shadow::default();
            shadow.exclude(Some(&text("password")));

            assert!(shadow.passes(&other, None), "{case}");
            assert!(
                shadow.passes(&text("password"), None),
                "{case}の後の同じテキスト"
            );
        }
    }

    #[test]
    fn 続けて除外したときは後の内容だけを渡さない() {
        let mut shadow = Shadow::default();
        shadow.exclude(Some(&text("first")));

        shadow.exclude(Some(&text("second")));

        assert!(!shadow.passes(&text("second"), None), "後の内容");
        assert!(shadow.passes(&text("first"), None), "先の内容");
    }

    #[test]
    fn ファイルに添えられたテキストが単独で現れても渡さない() {
        let mut shadow = Shadow::default();
        let files = RawClip::Files(vec!["/tmp/a".into()]);

        assert!(shadow.passes(&files, Some(&text("/tmp/a"))), "ファイル");
        assert!(!shadow.passes(&text("/tmp/a"), None), "添えられたテキスト");
    }

    #[test]
    fn 除外した内容のテキストを読めなくても前に除外した内容は渡さない() {
        let mut shadow = Shadow::default();
        shadow.exclude(Some(&text("password")));

        shadow.exclude(None);

        assert!(!shadow.passes(&text("password"), None));
    }
}
