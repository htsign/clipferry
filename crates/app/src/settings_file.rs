//! 設定を別の端末へ移すためのファイル

use crate::config::{Hotkey, Theme, UiSettings};
use clipferry_core::pairing::{relay_destination, relay_ws_base, strip_relay_credentials};
use clipferry_core::{Id, Settings};
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::Path;

/// ファイルに書く項目
/// `None` の項目は書き出さない
#[derive(Default, PartialEq, Serialize, Deserialize)]
struct Shared {
    #[serde(skip_serializing_if = "Option::is_none")]
    theme: Option<Theme>,
    #[serde(skip_serializing_if = "Option::is_none")]
    hotkey: Option<Hotkey>,
    #[serde(skip_serializing_if = "Option::is_none")]
    close_on_pick: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notify: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    share_text: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    share_images: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    share_files: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    max_mb: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    relay_max_mb: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    relay_deposit: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    history_limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    history_persist: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lan_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lan_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    lan_peers: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    relay_enabled: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    relay_url: Option<String>,
}

/// 端末間で共有してよい項目だけを JSON にする
/// 中継の URL は `strip_relay_credentials` で認証情報を含み得る部分を除いて書く
/// 除いた結果が `None` か、`relay_ws_base` が認めない URL なら `relay_url` の項目を書き出さない
pub fn export(settings: &Settings, ui: &UiSettings) -> String {
    let shared = Shared {
        theme: Some(ui.theme),
        hotkey: Some(ui.hotkey),
        close_on_pick: Some(ui.close_on_pick),
        notify: Some(ui.notify),
        share_text: Some(settings.share_text),
        share_images: Some(settings.share_images),
        share_files: Some(settings.share_files),
        max_mb: Some(settings.max_mb),
        relay_max_mb: Some(settings.relay_max_mb),
        relay_deposit: Some(settings.relay_deposit),
        history_limit: Some(settings.history_limit),
        history_persist: Some(settings.history_persist),
        lan_enabled: Some(settings.lan_enabled),
        lan_port: Some(settings.lan_port),
        lan_peers: Some(settings.lan_peers.clone()),
        relay_enabled: Some(settings.relay_enabled),
        relay_url: strip_relay_credentials(&settings.relay_url)
            .filter(|url| relay_ws_base(url).is_ok()),
    };
    serde_json::to_string_pretty(&shared).expect("書き出しは失敗しない")
}

/// `export` で書き出した内容のうち、ファイルにある項目だけを今の設定に上書きする
/// 使えないファイルなら画面に出す説明文を返し、今の設定は変えない
pub fn import(text: &str, settings: &mut Settings, ui: &mut UiSettings) -> Result<(), String> {
    let shared: Shared =
        serde_json::from_str(text).map_err(|e| format!("設定のファイルとして読めません: {e}"))?;
    if shared == Shared::default() {
        return Err("取り込める設定がファイルにありません".into());
    }
    if shared.hotkey.is_some_and(|k| !k.is_valid()) {
        return Err("ファイルのホットキーは使えません".into());
    }
    if let Some(url) = &shared.relay_url
        && !url.trim().is_empty()
    {
        relay_ws_base(url).map_err(|e| format!("ファイルの{e}"))?;
    }
    // 項目を足したときに反映の漏れがコンパイルエラーになるよう、`..` を使わずに分解する
    let Shared {
        theme,
        hotkey,
        close_on_pick,
        notify,
        share_text,
        share_images,
        share_files,
        max_mb,
        relay_max_mb,
        relay_deposit,
        history_limit,
        history_persist,
        lan_enabled,
        lan_port,
        lan_peers,
        relay_enabled,
        relay_url,
    } = shared;
    overwrite(&mut ui.theme, theme);
    overwrite(&mut ui.hotkey, hotkey);
    overwrite(&mut ui.close_on_pick, close_on_pick);
    overwrite(&mut ui.notify, notify);
    overwrite(&mut settings.share_text, share_text);
    overwrite(&mut settings.share_images, share_images);
    overwrite(&mut settings.share_files, share_files);
    overwrite(&mut settings.max_mb, max_mb);
    overwrite(&mut settings.relay_max_mb, relay_max_mb);
    overwrite(&mut settings.relay_deposit, relay_deposit);
    overwrite(&mut settings.history_limit, history_limit);
    overwrite(&mut settings.history_persist, history_persist);
    overwrite(&mut settings.lan_enabled, lan_enabled);
    overwrite(&mut settings.lan_port, lan_port);
    overwrite(&mut settings.lan_peers, lan_peers);
    overwrite(&mut settings.relay_enabled, relay_enabled);
    overwrite(&mut settings.relay_url, relay_url);
    Ok(())
}

/// `before` の設定を `after` に変えると中継の接続先が変わるなら、その説明を返す
/// 変わらないか、`after` の接続先が空なら空を返す
pub fn relay_change(before: &Settings, after: &Settings) -> Vec<String> {
    // 設定の文字列のままでは、改行や似た文字で別の接続先に見せかけられる
    let [before, after] = [before, after]
        .map(|s| relay_destination(&s.relay_url).unwrap_or_else(|| s.relay_url.trim().to_owned()));
    if after.is_empty() || after == before {
        return Vec::new();
    }
    let before = if before.is_empty() { "なし" } else { &before };
    vec![format!(
        "中継の接続先: {before}\n→ {after}\nアクセスキーも新しい接続先へ送られます"
    )]
}

/// `before` の設定を `after` に変えると消える履歴の説明を返す
/// `history_len` は今の履歴の件数で、0 なら何も消えない
/// `after` の上限は、適用するときと同じ範囲に丸めて扱う
pub fn lost_history(before: &Settings, after: &Settings, history_len: usize) -> Vec<String> {
    let mut after = after.clone();
    after.normalize();
    let mut lost = Vec::new();
    if history_len > 0 && before.history_persist && !after.history_persist {
        lost.push("ディスクに記録した履歴を消します".into());
    }
    if after.history_limit < history_len {
        lost.push(format!(
            "履歴の上限が {} 件から {} 件になり、古い項目を消します",
            before.history_limit, after.history_limit
        ));
    }
    lost
}

/// `path` のファイルを `write` が書いた内容に丸ごと置き換える
/// 途中で失敗したら `path` のファイルを変えず、書きかけのファイルも残さない
pub fn replace_file(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    // 保存先の名前に足すと長さの上限を超え得るので、保存先の名前は使わない
    let temp = path.with_file_name(format!("clipferry-export-{}.tmp", Id::random()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let written = write(&mut file).and_then(|()| file.sync_all());
    drop(file);
    written
        .and_then(|()| fs::rename(&temp, path))
        .inspect_err(|_| {
            // 返すのは元のエラーなので、後始末の失敗は捨てる
            let _ = fs::remove_file(&temp);
        })
}

fn overwrite<T>(current: &mut T, new: Option<T>) {
    if let Some(v) = new {
        *current = v;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};
    use std::collections::BTreeMap;
    use std::io::Write;

    /// 端末 ID 以外の全項目を既定値から変えた設定
    fn customized() -> (Settings, UiSettings) {
        let settings = Settings {
            device_name: "PC-A".into(),
            lan_enabled: false,
            lan_port: 50000,
            lan_peers: vec!["192.0.2.1:50001".into(), "pc-b.example.com".into()],
            relay_enabled: true,
            relay_url: "https://relay.example.com/clip".into(),
            relay_deposit: false,
            relay_seq: 7,
            history_limit: 30,
            history_persist: true,
            send: false,
            receive: false,
            share_text: false,
            share_images: false,
            share_files: false,
            max_mb: 50,
            relay_max_mb: 5,
            ..Settings::default()
        };
        let ui = UiSettings {
            hotkey: Hotkey {
                enabled: false,
                ctrl: false,
                alt: false,
                shift: true,
                win: true,
                key: 'C',
            },
            theme: Theme::Dark,
            close_on_pick: false,
            notify: true,
            respect_exclusion: false,
        };
        (settings, ui)
    }

    #[test]
    fn 端末間で共有してよい項目だけを書き出す() {
        let (settings, ui) = customized();

        let exported: Value = serde_json::from_str(&export(&settings, &ui)).unwrap();

        assert_eq!(
            exported,
            json!({
                "theme": "dark",
                "hotkey": {
                    "enabled": false,
                    "ctrl": false,
                    "alt": false,
                    "shift": true,
                    "win": true,
                    "key": "C",
                },
                "close_on_pick": false,
                "notify": true,
                "share_text": false,
                "share_images": false,
                "share_files": false,
                "max_mb": 50,
                "relay_max_mb": 5,
                "relay_deposit": false,
                "history_limit": 30,
                "history_persist": true,
                "lan_enabled": false,
                "lan_port": 50000,
                "lan_peers": ["192.0.2.1:50001", "pc-b.example.com"],
                "relay_enabled": true,
                "relay_url": "https://relay.example.com/clip",
            })
        );
    }

    #[test]
    fn 中継の_url_は使えるものだけを認証情報を除いて書き出す() {
        for (case, url, want) in [
            (
                "直す所が無い",
                " https://Relay.example.com/ ",
                Some("https://Relay.example.com/"),
            ),
            (
                "ユーザー名とパスワード",
                "https://user:pass@relay.example.com",
                Some("https://relay.example.com"),
            ),
            (
                "ユーザー名だけ",
                "https://token@relay.example.com/clip",
                Some("https://relay.example.com/clip"),
            ),
            (
                "クエリ",
                "https://relay.example.com/clip?key=secret",
                Some("https://relay.example.com/clip"),
            ),
            (
                "フラグメント",
                "https://relay.example.com/clip#secret",
                Some("https://relay.example.com/clip"),
            ),
            (
                "スキームが無い",
                "relay.example.com",
                Some("relay.example.com"),
            ),
            (
                "スキームが無く認証情報がある",
                "user:pass@relay.example.com/clip",
                Some("https://relay.example.com/clip"),
            ),
            (
                "認証情報を分けられない",
                "https:/user:pass@relay.example.com",
                None,
            ),
            ("URL として読めない", "https://user:pass@", None),
            ("接続側が認めない", "http://relay.example.com", None),
            ("空", "", None),
        ] {
            let settings = Settings {
                relay_url: url.into(),
                ..Settings::default()
            };

            let exported: Value =
                serde_json::from_str(&export(&settings, &UiSettings::default())).unwrap();

            assert_eq!(
                exported.get("relay_url"),
                want.map(Value::from).as_ref(),
                "{case}"
            );
        }
    }

    #[test]
    fn 書き出した設定を別の端末に取り込むと共有する項目が全て揃う() {
        let (source, source_ui) = customized();
        let before = Settings {
            device_name: "PC-B".into(),
            ..Settings::default()
        };
        let before_ui = UiSettings::default();
        let (mut settings, mut ui) = (before.clone(), before_ui.clone());

        let result = import(&export(&source, &source_ui), &mut settings, &mut ui);

        assert_eq!(result, Ok(()));
        assert_eq!(
            settings,
            Settings {
                device_id: before.device_id,
                device_name: before.device_name,
                relay_seq: before.relay_seq,
                send: before.send,
                receive: before.receive,
                ..source
            }
        );
        assert_eq!(
            ui,
            UiSettings {
                respect_exclusion: before_ui.respect_exclusion,
                ..source_ui
            }
        );
    }

    #[test]
    fn ファイルにある共有する項目だけを今の設定に上書きする() {
        let (before, before_ui) = customized();
        let (mut settings, mut ui) = (before.clone(), before_ui.clone());
        let file = json!({
            "theme": "light",
            "max_mb": 60,
            "history_limit": null,
            "device_id": Settings::default().device_id,
            "device_name": "PC-B",
            "relay_seq": 99,
            "send": true,
            "receive": true,
            "respect_exclusion": true,
            "知らない項目": {"a": 1},
        });

        let result = import(&file.to_string(), &mut settings, &mut ui);

        assert_eq!(result, Ok(()));
        assert_eq!(
            settings,
            Settings {
                max_mb: 60,
                ..before
            }
        );
        assert_eq!(
            ui,
            UiSettings {
                theme: Theme::Light,
                ..before_ui
            }
        );
    }

    #[test]
    fn 中継の_url_が空白だけのファイルも取り込める() {
        let (mut settings, mut ui) = customized();

        let result = import(r#"{"relay_url": " "}"#, &mut settings, &mut ui);

        assert_eq!(result, Ok(()));
        assert_eq!(settings.relay_url, " ");
    }

    #[test]
    fn 使えないファイルは拒み今の設定を変えない() {
        for (case, text) in [
            ("JSON として読めない", r#"{"max_mb": 60"#),
            (
                "値が合わない項目が混ざっている",
                r#"{"max_mb": 60, "notify": false, "theme": "未知"}"#,
            ),
            (
                "使えないホットキーが混ざっている",
                r#"{"max_mb": 60, "notify": false, "hotkey":
                    {"enabled": true, "ctrl": false, "alt": false, "shift": true, "win": false, "key": "V"}}"#,
            ),
            (
                "使えない中継の URL が混ざっている",
                r#"{"max_mb": 60, "notify": false, "relay_url": "http://relay.example.com"}"#,
            ),
            (
                "知っている項目が無い",
                r#"{"settings": {"max_mb": 60}, "ui": {"notify": false}}"#,
            ),
        ] {
            let (before, before_ui) = customized();
            let (mut settings, mut ui) = (before.clone(), before_ui.clone());

            let result = import(text, &mut settings, &mut ui);

            assert!(result.is_err(), "{case}");
            assert_eq!(settings, before, "{case}");
            assert_eq!(ui, before_ui, "{case}");
        }
    }

    #[test]
    fn 中継の接続先が変わるときだけ確認が要る() {
        for (case, before, after, want) in [
            (
                "別の接続先に変わる",
                "https://relay.example.com",
                "https://other.example.net",
                vec![
                    "中継の接続先: https://relay.example.com\n\
                     → https://other.example.net\n\
                     アクセスキーも新しい接続先へ送られます",
                ],
            ),
            (
                "取り込み前が空",
                "",
                "https://other.example.net",
                vec![
                    "中継の接続先: なし\n\
                     → https://other.example.net\n\
                     アクセスキーも新しい接続先へ送られます",
                ],
            ),
            (
                "取り込み前が URL として読めない",
                " relay example.com ",
                "https://other.example.net",
                vec![
                    "中継の接続先: relay example.com\n\
                     → https://other.example.net\n\
                     アクセスキーも新しい接続先へ送られます",
                ],
            ),
            (
                "認証情報が付いている",
                "https://user:pass@relay.example.com",
                "https://relay.example.com@other.example.net",
                vec![
                    "中継の接続先: https://relay.example.com\n\
                     → https://other.example.net\n\
                     アクセスキーも新しい接続先へ送られます",
                ],
            ),
            (
                "改行で今の接続先に見せかけている",
                "https://relay.example.com",
                "https://relay.example.com\n\n\n.evil.example.net",
                vec![
                    "中継の接続先: https://relay.example.com\n\
                     → https://relay.example.com.evil.example.net\n\
                     アクセスキーも新しい接続先へ送られます",
                ],
            ),
            (
                "同じ接続先の書き方だけが違う",
                "https://user:pass@relay.example.com",
                " Relay.example.com/ ",
                vec![],
            ),
            ("取り込み後が空", "https://relay.example.com", " ", vec![]),
        ] {
            let [before, after] = [before, after].map(|url| Settings {
                relay_url: url.into(),
                ..Settings::default()
            });

            let changes = relay_change(&before, &after);

            assert_eq!(changes, want, "{case}");
        }
    }

    #[test]
    fn 消える履歴があるときだけ消え方を説明する() {
        const DISK: &str = "ディスクに記録した履歴を消します";
        // 設定は (history_persist, history_limit)
        for (case, before, after, history_len, want) in [
            ("記録をやめる", (true, 30), (false, 30), 1, vec![DISK]),
            (
                "記録をやめるが履歴が無い",
                (true, 30),
                (false, 30),
                0,
                vec![],
            ),
            ("記録を始める", (false, 30), (true, 30), 1, vec![]),
            (
                "下げた上限を 1 件超える",
                (true, 30),
                (true, 10),
                11,
                vec!["履歴の上限が 30 件から 10 件になり、古い項目を消します"],
            ),
            (
                "下げた上限にちょうど収まる",
                (false, 30),
                (false, 10),
                10,
                vec![],
            ),
            (
                "丸めた上限を超える",
                (false, 30),
                (false, 0),
                2,
                vec!["履歴の上限が 30 件から 1 件になり、古い項目を消します"],
            ),
            (
                "丸めた上限にちょうど収まる",
                (false, 30),
                (false, 0),
                1,
                vec![],
            ),
            (
                "記録をやめて上限も超える",
                (true, 30),
                (false, 10),
                11,
                vec![
                    DISK,
                    "履歴の上限が 30 件から 10 件になり、古い項目を消します",
                ],
            ),
        ] {
            let [before, after] =
                [before, after].map(|(history_persist, history_limit)| Settings {
                    history_persist,
                    history_limit,
                    ..Settings::default()
                });

            let lost = lost_history(&before, &after, history_len);

            assert_eq!(lost, want, "{case}");
        }
    }

    /// `dir` の直下の全ファイル（名前 → 中身）
    fn files_in(dir: &Path) -> BTreeMap<String, String> {
        std::fs::read_dir(dir)
            .unwrap()
            .map(|e| {
                let e = e.unwrap();
                let body = std::fs::read_to_string(e.path()).unwrap();
                (e.file_name().into_string().unwrap(), body)
            })
            .collect()
    }

    #[test]
    fn 書き込みが途中で失敗したらフォルダーの中身は元のまま() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("settings.json");
        std::fs::write(&path, "元の設定").unwrap();

        let result = replace_file(&path, |f| {
            f.write_all("書きかけ".as_bytes())?;
            Err(io::ErrorKind::StorageFull.into())
        });

        assert!(result.is_err());
        assert_eq!(
            files_in(d.path()),
            BTreeMap::from([("settings.json".into(), "元の設定".into())])
        );
    }

    #[test]
    fn 書き込みが成功したら既にあるファイルが新しい内容に丸ごと置き換わる() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("settings.json");
        std::fs::write(&path, "新しい設定より長い元の設定").unwrap();

        let result = replace_file(&path, |f| f.write_all("新しい設定".as_bytes()));

        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            files_in(d.path()),
            BTreeMap::from([("settings.json".into(), "新しい設定".into())])
        );
    }
}
