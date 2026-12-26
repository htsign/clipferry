//! 設定ファイル。exe と同じフォルダーに置き、書き込めない場所なら %APPDATA% を使う。

use crate::platform;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use clipferry_core::crypto::random;
use clipferry_core::{Id, Settings};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hotkey {
    pub enabled: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
    pub win: bool,
    pub key: char,
}

impl Default for Hotkey {
    fn default() -> Self {
        Self {
            enabled: true,
            ctrl: true,
            alt: true,
            shift: false,
            win: false,
            key: 'V',
        }
    }
}

impl Hotkey {
    pub fn is_valid(&self) -> bool {
        self.key.is_ascii_uppercase() && (self.ctrl || self.alt || self.win)
    }
}

impl std::fmt::Display for Hotkey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for (on, name) in [
            (self.ctrl, "Ctrl"),
            (self.alt, "Alt"),
            (self.shift, "Shift"),
            (self.win, "Win"),
        ] {
            if on {
                write!(f, "{name}+")?;
            }
        }
        write!(f, "{}", self.key)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Theme {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiSettings {
    pub hotkey: Hotkey,
    pub theme: Theme,
    /// 履歴を選んだらウィンドウを閉じる
    pub close_on_pick: bool,
    /// 受信したら通知を出す
    pub notify: bool,
    /// パスワード管理アプリなどが付ける「記録しないで」の印に従う
    pub respect_exclusion: bool,
}

impl Default for UiSettings {
    fn default() -> Self {
        Self {
            hotkey: Hotkey::default(),
            theme: Theme::System,
            close_on_pick: true,
            notify: false,
            respect_exclusion: true,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct File {
    settings: Settings,
    ui: UiSettings,
    /// 以下 3 つは DPAPI で暗号化してある。同じ PC の同じユーザーでしか読めない
    secret: String,
    relay_key: String,
    history_key: String,
}

pub struct Config {
    pub settings: Settings,
    pub ui: UiSettings,
    pub secret: Option<[u8; 32]>,
    pub relay_key: String,
    pub history_key: [u8; 32],
    dir: PathBuf,
}

impl Config {
    /// 読み込めなかった項目があれば、2 つ目に理由が入る
    pub fn load() -> (Self, Option<String>) {
        let dir = choose_dir();
        let path = dir.join("clipferry.json");
        let mut warn = None;
        let file = match std::fs::read(&path) {
            Ok(b) => serde_json::from_slice(&b).unwrap_or_else(|e| {
                let bak = path.with_extension("json.broken");
                let _ = std::fs::rename(&path, &bak);
                warn = Some(format!(
                    "設定ファイルを読めなかったため初期化しました（元のファイル: {}）: {e}",
                    bak.display()
                ));
                File::default()
            }),
            Err(_) => File::default(),
        };
        let open = |s: &str| {
            (!s.is_empty()).then(|| {
                STANDARD
                    .decode(s)
                    .ok()
                    .and_then(|b| platform::unprotect(&b))
            })
        };
        let secret = open(&file.secret);
        let mut c = Self {
            secret: secret.clone().flatten().and_then(|b| b.try_into().ok()),
            relay_key: open(&file.relay_key)
                .flatten()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default(),
            history_key: open(&file.history_key)
                .flatten()
                .and_then(|b| b.try_into().ok())
                .unwrap_or_else(random),
            settings: file.settings,
            ui: file.ui,
            dir,
        };
        if secret.is_some() && c.secret.is_none() {
            // 別の PC へフォルダーごと移した場合。同じ端末 ID が 2 台になるのも防ぐ
            c.settings.device_id = Id::random();
            c.settings.device_name = String::new();
            c.settings.relay_seq = -1;
            warn = Some("別の PC かユーザーで作られた設定のため、ペアリングキーを読めません。もう一度ペアリングしてください".into());
        }
        if c.settings.device_name.is_empty() {
            c.settings.device_name = platform::computer_name();
        }
        c.settings.normalize();
        if !c.ui.hotkey.is_valid() {
            c.ui.hotkey = Hotkey::default();
        }
        if let Err(e) = c.save() {
            warn.get_or_insert(format!("設定を保存できません: {e}"));
        }
        (c, warn)
    }

    pub fn data_dir(&self) -> PathBuf {
        self.dir.join("data")
    }

    pub fn save(&self) -> std::io::Result<()> {
        let seal =
            |b: &[u8]| -> std::io::Result<String> { Ok(STANDARD.encode(platform::protect(b)?)) };
        let f = File {
            settings: self.settings.clone(),
            ui: self.ui.clone(),
            secret: self
                .secret
                .map(|s| seal(&s))
                .transpose()?
                .unwrap_or_default(),
            relay_key: if self.relay_key.is_empty() {
                String::new()
            } else {
                seal(self.relay_key.as_bytes())?
            },
            history_key: seal(&self.history_key)?,
        };
        clipferry_core::history::write_atomic(
            &self.dir.join("clipferry.json"),
            &serde_json::to_vec_pretty(&f)?,
        )
    }
}

fn choose_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("CLIPFERRY_HOME") {
        return d.into();
    }
    let exe = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(Path::to_path_buf));
    let fallback = std::env::var_os("APPDATA").map(|d| PathBuf::from(d).join("clipferry"));
    match (exe, fallback) {
        (Some(d), Some(f)) => {
            if writable(&d) {
                d
            } else {
                f
            }
        }
        (Some(d), None) => d,
        (None, Some(f)) => f,
        (None, None) => PathBuf::from("."),
    }
}

fn writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".clipferry-{}", std::process::id()));
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}
