//! exe に埋め込んだ、外部ライブラリのライセンス一覧

use serde::Deserialize;
use std::collections::BTreeMap;

/// scripts/generate-licenses.ps1 の出力。一覧を指定せずにビルドしたときは空
const EMBEDDED: &str = include_str!(concat!(env!("OUT_DIR"), "/licenses.json"));

#[derive(Deserialize)]
struct Entry {
    name: String,
    text: String,
    crates: Vec<Crate>,
}

#[derive(Deserialize)]
struct Crate {
    name: String,
    version: String,
}

/// 同じライセンスの本文の集まり
pub struct License {
    pub name: String,
    pub texts: Vec<Text>,
}

/// 1 つの本文と、それが当たるライブラリ
pub struct Text {
    pub libraries: String,
    pub body: String,
}

/// 埋め込んだ一覧を返す。一覧を入れていないビルドでは空
pub fn embedded() -> Vec<License> {
    parse(EMBEDDED).expect("同梱のライセンス一覧")
}

/// 生成した一覧の JSON を、ライセンス名の順にまとめる。空の文字列は空の一覧にする
pub fn parse(json: &str) -> serde_json::Result<Vec<License>> {
    if json.is_empty() {
        return Ok(Vec::new());
    }
    let mut licenses = BTreeMap::new();
    for e in serde_json::from_str::<Vec<Entry>>(json)? {
        let license = licenses.entry(e.name.clone()).or_insert_with(|| License {
            name: e.name,
            texts: Vec::new(),
        });
        let libraries: Vec<String> = e
            .crates
            .iter()
            .map(|c| format!("{} {}", c.name, c.version).trim_end().to_owned())
            .collect();
        license.texts.push(Text {
            libraries: libraries.join("、"),
            body: e.text.replace("\r\n", "\n"),
        });
    }
    Ok(licenses.into_values().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 同じライセンスをまとめて名前の順に並べる() {
        let json = r#"[
            {"id": "MIT", "name": "MIT License", "text": "one", "crates": [
                {"name": "serde", "version": "1.0.0"}, {"name": "memchr", "version": "2.0.0"}]},
            {"id": "Apache-2.0", "name": "Apache License 2.0", "text": "apache", "crates": [
                {"name": "winit", "version": "0.30.0"}]},
            {"id": "MIT", "name": "MIT License", "text": "two", "crates": [
                {"name": "ring", "version": "0.17.0"}]}
        ]"#;

        let list = parse(json).unwrap();

        let got: Vec<_> = list
            .iter()
            .map(|l| {
                let bodies: Vec<_> = l.texts.iter().map(|t| t.body.as_str()).collect();
                (l.name.as_str(), bodies)
            })
            .collect();
        assert_eq!(
            got,
            [
                ("Apache License 2.0", vec!["apache"]),
                ("MIT License", vec!["one", "two"]),
            ]
        );
    }

    #[test]
    fn 本文ごとにライブラリを挙げて版が無ければ名前だけにする() {
        let json = r#"[
            {"id": "MIT", "name": "MIT License", "text": "one", "crates": [
                {"name": "serde", "version": "1.0.0"}, {"name": "memchr", "version": "2.0.0"}]},
            {"id": "MIT", "name": "MIT License", "text": "two", "crates": [
                {"name": "Rust standard library", "version": ""}]}
        ]"#;

        let list = parse(json).unwrap();

        let [one, two] = &list[0].texts[..] else {
            panic!("本文の数が 2 でない: {}", list[0].texts.len());
        };
        for library in ["serde 1.0.0", "memchr 2.0.0"] {
            assert!(one.libraries.contains(library), "{}", one.libraries);
        }
        assert_eq!(two.libraries, "Rust standard library");
    }

    #[test]
    fn 本文の改行を_lf_に揃える() {
        let json =
            r#"[{"id": "MIT", "name": "MIT License", "text": "a\r\n\r\nb\n", "crates": []}]"#;

        let list = parse(json).unwrap();

        assert_eq!(list[0].texts[0].body, "a\n\nb\n");
    }

    #[test]
    fn 一覧を入れていなければ空になる() {
        assert!(parse("").unwrap().is_empty());
    }

    #[test]
    fn 埋め込んだ一覧を読める() {
        let list = embedded();

        assert_eq!(list.is_empty(), EMBEDDED.is_empty());
    }
}
