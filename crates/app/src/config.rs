//! 設定ファイルの読み書き。履歴と受信ファイルも、設定ファイルと同じフォルダーに置く
//!
//! フォルダーは、次のうち最初に当てはまるものを使う
//! - 環境変数 `CLIPFERRY_HOME` があるとき: `$CLIPFERRY_HOME/data/<マシン名>+<ユーザー名>`
//! - Linux: `$XDG_CONFIG_HOME/clipferry`（`XDG_CONFIG_HOME` が無いか絶対パスでなければ `~/.config/clipferry`）
//! - Windows: exe と同じフォルダーの `data\<マシン名>+<ユーザー名>`
//!   （書き込めなければ `%APPDATA%\clipferry\data\<マシン名>+<ユーザー名>`）

use crate::platform;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use clipferry_core::clip::sanitize_path;
use clipferry_core::crypto::random;
use clipferry_core::{Id, Settings};
use serde::{Deserialize, Serialize};
use std::ffi::OsString;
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
    /// 以下 3 つは `Vault` で暗号化してある
    secret: String,
    relay_key: String,
    history_key: String,
    /// 上の 3 つの守り方の記録
    #[serde(skip_serializing_if = "Option::is_none")]
    protection: Option<serde_json::Value>,
}

pub struct Config {
    pub settings: Settings,
    pub ui: UiSettings,
    pub secret: Option<[u8; 32]>,
    pub relay_key: String,
    pub history_key: [u8; 32],
    dir: PathBuf,
    vault: platform::Vault,
    /// 秘密を保存できない間、設定ファイルに残しておく元の守り方の記録
    kept_record: Option<serde_json::Value>,
}

/// 設定の読み込みの結果
pub enum Loaded {
    /// 読み込めなかった項目があれば、2 つ目に理由が入る
    Ready(Box<Config>, Option<String>),
    Blocked(Blocked),
}

/// 設定を読めるまで何も書かずに待つ状態
pub struct Blocked {
    dir: PathBuf,
    why: Why,
}

/// 設定を読めない理由
enum Why {
    File(std::io::Error),
    Vault(platform::Unavailable),
    Interrupted,
}

impl Blocked {
    /// 待っている理由を、画面に出す文にする
    pub fn message(&self) -> String {
        match &self.why {
            Why::File(e) => format!(
                "設定ファイルを読めません\n{e}\n{}",
                settings_path(&self.dir).display()
            ),
            Why::Vault(u) => u.message().to_owned(),
            Why::Interrupted => "設定を読み込む処理が中断しました".to_owned(),
        }
    }

    /// 保管先に繋がらないので待っているか
    pub fn no_provider(&self) -> bool {
        matches!(&self.why, Why::Vault(u) if u.no_provider())
    }

    /// 保管先がロックされているので待っているか
    pub fn locked(&self) -> bool {
        matches!(&self.why, Why::Vault(u) if u.locked())
    }

    /// 設定ファイルを読めないので待っているか
    pub fn unreadable(&self) -> bool {
        matches!(self.why, Why::File(_))
    }

    /// 読み込みの処理が中断したときに使う、同じフォルダーの待つ状態
    pub fn interrupted(&self) -> Self {
        Self {
            dir: self.dir.clone(),
            why: Why::Interrupted,
        }
    }

    /// `reset` で作り直せるか。設定ファイル自体を読めないときと、読み込みが中断したときは false
    pub fn can_reset(&self) -> bool {
        matches!(self.why, Why::Vault(_))
    }

    /// ファイルの読み込みからやり直す
    /// 設定ファイルが無いか JSON として読めなければ、何も書かずに待つ状態を返す
    pub fn retry(self, opener: &Opener) -> Loaded {
        Config::read(self.dir, opener, Origin::Retry)
    }

    /// 秘密と端末固有の値を捨てて作り直す。他の設定は残す
    /// 作り直した設定を保存できたら、元の守り方の記録を `forget` に渡す
    pub fn reset(self, opener: &Opener, forget: &Forget) -> Loaded {
        Config::read(self.dir, opener, Origin::Reset(forget))
    }
}

/// 設定の秘密を守る手段を得る関数
pub type Opener =
    dyn Fn(Option<&serde_json::Value>) -> Result<platform::Vault, platform::Unavailable>;

/// 使わなくなった守り方の記録を受け取り、それが指す鍵の削除を試みる関数
pub type Forget = dyn Fn(&serde_json::Value);

/// 守るものが無い設定ファイルの、秘密を守る手段を得る。記録 `record` の鍵を得られなければ、次のようにする
/// - その鍵を後で得られる見込みがあれば、秘密を保存しない手段にする。呼ぶたびに保管先の項目が増えないようにするため
/// - 見込みが無ければ、記録が無いときと同じ手段にする
pub fn open_unprotected(
    record: Option<&serde_json::Value>,
    opener: &Opener,
) -> Result<platform::Vault, platform::Unavailable> {
    opener(record).or_else(|e| match record.and(e.unsaved_vault()) {
        Some(vault) => Ok(vault),
        None => opener(None),
    })
}

/// 設定を読み込むきっかけ
#[derive(Clone, Copy)]
enum Origin<'a> {
    /// 起動
    Start,
    /// 待つ状態からの再試行
    Retry,
    /// 秘密と端末固有の値を捨てる作り直し
    /// 作り直した設定を保存できたら、中の関数に元の守り方の記録を渡す
    Reset(&'a Forget),
}

impl Config {
    pub fn load() -> Loaded {
        let exe_dir = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(Path::to_path_buf));
        let location = choose_location(
            std::env::var_os("CLIPFERRY_HOME"),
            platform::default_dir(),
            exe_dir,
            std::env::var_os("APPDATA"),
        );
        let opener = platform::opener();
        match location {
            Location::Direct(dir) => Self::open(dir, &opener),
            Location::PerDevice(bases) => {
                let device = device_folder(&platform::computer_name(), &platform::user_name());
                Self::load_from(&bases, &device, &opener)
            }
        }
    }

    /// `bases` のうち書き込める最初の候補の `data/<device>` から読み込む
    /// どれにも書き込めなければ最後の候補を使う。`bases` は空でないこと
    fn load_from(bases: &[PathBuf], device: &str, opener: &Opener) -> Loaded {
        Self::open(choose_dir(bases, device), opener)
    }

    /// `dir` の直下から読み込む
    fn open(dir: PathBuf, opener: &Opener) -> Loaded {
        Self::read(dir, opener, Origin::Start)
    }

    fn read(dir: PathBuf, opener: &Opener, origin: Origin) -> Loaded {
        let reset = matches!(origin, Origin::Reset(_));
        let path = settings_path(&dir);
        let mut warn = None;
        let mut file = match std::fs::read(&path) {
            Ok(b) => match serde_json::from_slice(&b) {
                Ok(file) => file,
                Err(e) if matches!(origin, Origin::Retry) => {
                    return Loaded::Blocked(Blocked {
                        dir,
                        why: Why::File(e.into()),
                    });
                }
                Err(e) => {
                    let bak = path.with_extension("json.broken");
                    let _ = std::fs::rename(&path, &bak);
                    warn = Some(format!(
                        "設定ファイルを読めなかったため初期化しました（元のファイル: {}）: {e}",
                        bak.display()
                    ));
                    File::default()
                }
            },
            Err(e)
                if e.kind() == std::io::ErrorKind::NotFound && !matches!(origin, Origin::Retry) =>
            {
                File::default()
            }
            Err(e) => {
                return Loaded::Blocked(Blocked {
                    dir,
                    why: Why::File(e),
                });
            }
        };
        // 履歴の鍵が無い履歴は読めないので、記録する設定でも守るものに数えない
        let nothing_to_protect = file.secret.is_empty()
            && file.relay_key.is_empty()
            && (!file.settings.history_persist || file.history_key.is_empty());
        // 作り直すときは、記録した鍵を使わない
        let record = file.protection.as_ref().filter(|_| !reset);
        // 守るものが無ければ、記録した鍵を得られなくても待たずに起動する
        let opened = if nothing_to_protect {
            open_unprotected(record, opener)
        } else {
            opener(record)
        };
        let vault = match opened {
            Ok(v) => v,
            Err(e) => {
                return Loaded::Blocked(Blocked {
                    dir,
                    why: Why::Vault(e),
                });
            }
        };
        // 秘密を保存できないまま起動するときは、記録を捨てない
        let kept_record = record.filter(|_| !vault.saves()).cloned();
        if reset {
            file.secret.clear();
            file.relay_key.clear();
            file.history_key.clear();
        }
        let open = |field: &str, s: &str| {
            (!s.is_empty()).then(|| STANDARD.decode(s).ok().and_then(|b| vault.open(field, &b)))
        };
        let secret = open("secret", &file.secret);
        let mut c = Self {
            secret: secret.clone().flatten().and_then(|b| b.try_into().ok()),
            relay_key: open("relay_key", &file.relay_key)
                .flatten()
                .and_then(|b| String::from_utf8(b).ok())
                .unwrap_or_default(),
            history_key: open("history_key", &file.history_key)
                .flatten()
                .and_then(|b| b.try_into().ok())
                .unwrap_or_else(random),
            settings: file.settings,
            ui: file.ui,
            dir,
            vault,
            kept_record,
        };
        // マシン名とユーザー名が同じ別の PC や、再インストールした PC がこの設定を開いた場合
        let undecryptable = secret.is_some() && c.secret.is_none();
        if reset || undecryptable {
            // 同じ端末 ID の端末が 2 台になるのを防ぐ
            c.settings.device_id = Id::random();
            c.settings.device_name = String::new();
            c.settings.relay_seq = -1;
        }
        if undecryptable {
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
        } else if let Origin::Reset(forget) = origin
            && let Some(record) = &file.protection
        {
            // 保存できなければ元の設定ファイルが残り、次の起動でその鍵が要る
            // そのため、保存できた後にだけ鍵を消す
            forget(record);
        }
        Loaded::Ready(Box::new(c), warn)
    }

    /// エンジンに渡す設定。秘密を保存できない間は、履歴をメモリだけに置かせる
    pub fn engine_settings(&self) -> Settings {
        let mut settings = self.settings.clone();
        settings.history_persist &= self.vault.saves();
        settings
    }

    /// 秘密を保存できない間に、画面に出す文
    pub fn unsaved_notice(&self) -> Option<String> {
        self.vault.notice()
    }

    /// 利用者がロックの解除か保管先の作成を許せば保存できるときに、それを頼むボタンに出す文。他のときは None
    pub fn prompt_button(&self) -> Option<&'static str> {
        self.vault.prompt_button()
    }

    /// ロックの解除か保管先の作成を頼んでも保存できないままのときに、画面に出す文
    pub fn prompt_failure(&self) -> Option<&'static str> {
        self.vault.prompt_failure()
    }

    /// 秘密と履歴をディスクに残せるか
    pub fn saves(&self) -> bool {
        self.vault.saves()
    }

    /// 秘密を保存できない間、設定ファイルに残している守り方の記録
    pub fn kept_record(&self) -> Option<&serde_json::Value> {
        self.kept_record.as_ref()
    }

    /// 秘密を守る手段を `vault` に替えて、設定を保存する
    /// `vault` が秘密を保存しない手段なら、手段を替えるだけで、設定ファイルは書かない
    ///
    /// 保存できなければ元の手段に戻して Err を返す
    /// そのとき `vault` の鍵が新しく作ったものなら、その守り方の記録を `forget` に渡す
    pub fn replace_vault(
        &mut self,
        vault: platform::Vault,
        forget: &dyn Fn(&serde_json::Value),
    ) -> std::io::Result<()> {
        if !vault.saves() {
            self.vault = vault;
            return Ok(());
        }
        let recorded = self.vault.protection().or_else(|| self.kept_record.clone());
        let old = std::mem::replace(&mut self.vault, vault);
        let saved = self.save();
        if saved.is_ok() {
            self.kept_record = None;
        } else {
            let unused = std::mem::replace(&mut self.vault, old);
            // 記録が指す鍵は保管先から取り出しただけのものなので、後で使えるように残す
            if let Some(record) = unused.protection()
                && recorded.as_ref() != Some(&record)
            {
                forget(&record);
            }
        }
        saved
    }

    /// 設定・履歴・受信ファイルを置くフォルダー
    pub fn data_dir(&self) -> PathBuf {
        self.dir.clone()
    }

    /// 秘密を保存できない間は、秘密を書かない
    /// その間も、読み込んだ守り方の記録は元のまま残す
    /// ただし作り直したときは残さない
    pub fn save(&self) -> std::io::Result<()> {
        let seal = |field: &str, b: &[u8]| -> std::io::Result<String> {
            Ok(STANDARD.encode(self.vault.seal(field, b)?))
        };
        let mut f = File {
            settings: self.settings.clone(),
            ui: self.ui.clone(),
            protection: self.vault.protection().or_else(|| self.kept_record.clone()),
            ..File::default()
        };
        if self.vault.saves() {
            if let Some(secret) = self.secret {
                f.secret = seal("secret", &secret)?;
            }
            if !self.relay_key.is_empty() {
                f.relay_key = seal("relay_key", self.relay_key.as_bytes())?;
            }
            f.history_key = seal("history_key", &self.history_key)?;
        }
        clipferry_core::history::write_atomic(
            &settings_path(&self.dir),
            &serde_json::to_vec_pretty(&f)?,
        )
    }
}

fn settings_path(dir: &Path) -> PathBuf {
    dir.join("clipferry.json")
}

/// 保存先の決め方
#[derive(Debug, PartialEq)]
enum Location {
    /// このフォルダーの直下に置く
    Direct(PathBuf),
    /// いずれかの候補の下に作る、端末ごとのフォルダーに置く
    PerDevice(Vec<PathBuf>),
}

/// `CLIPFERRY_HOME` があればそれを、無ければ OS の既定の保存先 `default_dir` を使う
/// どちらも無ければ、exe のフォルダー、`APPDATA` の下の `clipferry` の順に候補にする
fn choose_location(
    clipferry_home: Option<OsString>,
    default_dir: Option<PathBuf>,
    exe_dir: Option<PathBuf>,
    appdata: Option<OsString>,
) -> Location {
    if let Some(home) = clipferry_home {
        return Location::PerDevice(vec![home.into()]);
    }
    if let Some(dir) = default_dir {
        return Location::Direct(dir);
    }
    let fallback = appdata.map(|d| PathBuf::from(d).join("clipferry"));
    let mut bases: Vec<PathBuf> = exe_dir.into_iter().chain(fallback).collect();
    if bases.is_empty() {
        bases.push(".".into());
    }
    Location::PerDevice(bases)
}

fn choose_dir(bases: &[PathBuf], device: &str) -> PathBuf {
    let (last, rest) = bases.split_last().expect("保存先の候補がある");
    let folder = |base: &PathBuf| base.join("data").join(device);
    for base in rest {
        let dir = folder(base);
        if writable(&dir) {
            return dir;
        }
    }
    folder(last)
}

/// `dir` が無ければ作る
fn writable(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let probe = dir.join(format!(".clipferry-{}", std::process::id()));
    let ok = std::fs::write(&probe, b"").is_ok();
    let _ = std::fs::remove_file(&probe);
    ok
}

fn device_folder(machine: &str, user: &str) -> String {
    // `+` はマシン名（ホスト名）に使えず、最初の `+` が必ずユーザー名との境目になるので、組が違えばフォルダー名も違う
    let name = format!("{machine}+{user}").replace(['/', '\\'], "_");
    sanitize_path(&name).to_string_lossy().into_owned()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use clipferry_core::history::History;
    #[cfg(not(windows))]
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeMap;
    #[cfg(not(windows))]
    use std::rc::Rc;

    fn put(path: PathBuf, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    #[cfg(windows)]
    pub(crate) use platform::open_vault as test_vault;

    #[cfg(not(windows))]
    const MASTER_ID: &str = "00112233445566778899aabbccddeeff";

    /// 固定のマスター鍵で守る
    #[cfg(not(windows))]
    pub(crate) fn test_vault(
        _: Option<&serde_json::Value>,
    ) -> Result<platform::Vault, platform::Unavailable> {
        Ok(platform::Vault::Master {
            key: [9; 32],
            protection: platform::Protection::SecretService {
                v: 1,
                id: MASTER_ID.into(),
            },
        })
    }

    /// `test_vault` の守り方の記録
    #[cfg(not(windows))]
    pub(crate) fn test_record() -> serde_json::Value {
        serde_json::json!({"kind": "secret-service", "v": 1, "id": MASTER_ID})
    }

    /// `test_vault` とは別の鍵を指す、守り方の記録
    #[cfg(not(windows))]
    pub(crate) fn other_record() -> serde_json::Value {
        serde_json::json!({
            "kind": "secret-service", "v": 1, "id": "ffeeddccbbaa99887766554433221100",
        })
    }

    pub(crate) fn ready(loaded: Loaded) -> Config {
        let Loaded::Ready(config, _) = loaded else {
            panic!("設定を読み込めない");
        };
        *config
    }

    pub(crate) fn blocked(loaded: Loaded) -> Blocked {
        let Loaded::Blocked(blocked) = loaded else {
            panic!("読めるまで待つ状態にならない");
        };
        blocked
    }

    fn load_from(bases: &[PathBuf], device: &str) -> Config {
        ready(Config::load_from(bases, device, &test_vault))
    }

    pub(crate) fn open_with(dir: &Path, opener: &Opener) -> Loaded {
        Config::open(dir.to_path_buf(), opener)
    }

    fn open(dir: PathBuf) -> Config {
        ready(Config::open(dir, &test_vault))
    }

    /// `base` の下の全ファイル（相対パス → 中身）
    fn snapshot(base: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut files = BTreeMap::new();
        let mut dirs = vec![base.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for e in std::fs::read_dir(dir).unwrap() {
                let path = e.unwrap().path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    let body = std::fs::read(&path).unwrap();
                    files.insert(path.strip_prefix(base).unwrap().to_path_buf(), body);
                }
            }
        }
        files
    }

    #[test]
    fn 保存先は_clipferry_home_と_os_の既定と_exe_のフォルダーの順に優先する() {
        for (case, clipferry_home, default_dir, want) in [
            (
                "CLIPFERRY_HOME と OS の既定の保存先がある",
                Some("home"),
                Some("default"),
                Location::PerDevice(vec!["home".into()]),
            ),
            (
                "CLIPFERRY_HOME が無く OS の既定の保存先がある",
                None,
                Some("default"),
                Location::Direct("default".into()),
            ),
            (
                "どちらも無い",
                None,
                None,
                Location::PerDevice(vec!["exe".into(), Path::new("appdata").join("clipferry")]),
            ),
        ] {
            let got = choose_location(
                clipferry_home.map(OsString::from),
                default_dir.map(PathBuf::from),
                Some("exe".into()),
                Some("appdata".into()),
            );

            assert_eq!(got, want, "{case}");
        }
    }

    #[test]
    fn 端末フォルダー名はマシン名とユーザー名をファイル名に使える形で繋ぐ() {
        for (case, machine, user, want) in [
            ("使える文字だけ", "PC-A", "taro", "PC-A+taro"),
            ("上の組と - の位置だけが違う", "PC", "A-taro", "PC+A-taro"),
            ("フォルダーの区切り", "a/b", r"c\d", "a_b+c_d"),
            ("末尾の空白とピリオド", "PC-A", "taro. .", "PC-A+taro"),
        ] {
            assert_eq!(device_folder(machine, user), want, "{case}");
        }
    }

    #[test]
    fn 同じフォルダーを使っても自分の端末フォルダーの外のファイルには触れない() {
        let d = tempfile::tempdir().unwrap();
        let base = d.path();
        let other = tempfile::tempdir().unwrap();
        let next = other.path().join("次の候補");
        let bases = [base.to_path_buf(), next.clone()];
        let id = Id::random();
        let put_data = |dir: &Path| {
            put(dir.join("history/index.bin"), "索引");
            put(dir.join(format!("history/{id}.bin")), "履歴");
            put(dir.join(format!("received/{id}/a.txt")), "受信");
        };
        put(base.join("clipferry.json"), "更新前の版の設定");
        put_data(&base.join("data"));
        let other_device = base.join("data/PC-A-taro");
        put(other_device.join("clipferry.json"), "端末 A の設定");
        put_data(&other_device);
        let before = snapshot(base);

        let b = load_from(&bases, "PC-B-taro");
        b.save().unwrap();
        for key in [Some(&b.history_key), None] {
            History::open(&b.data_dir(), 5, key).close();
        }

        let b_dir = Path::new("data/PC-B-taro");
        assert_eq!(b.data_dir(), base.join(b_dir));
        let mut after = snapshot(base);
        assert!(after.remove(&b_dir.join("clipferry.json")).is_some());
        assert_eq!(after, before, "書くのは自分の設定だけ");
        assert!(!next.exists(), "使わない候補には何も作らない");
    }

    #[test]
    fn 同じフォルダーを使っても端末_id_とキーは端末ごとに保たれる() {
        let d = tempfile::tempdir().unwrap();
        let bases = [d.path().to_path_buf()];
        let old = File::default();
        put(
            d.path().join("clipferry.json"),
            &serde_json::to_string(&old).unwrap(),
        );

        let mut a = load_from(&bases, "PC-A-taro");
        a.secret = Some([1; 32]);
        a.save().unwrap();
        let mut b = load_from(&bases, "PC-B-taro");
        let b_first_secret = b.secret;
        b.secret = Some([2; 32]);
        b.save().unwrap();
        let again = load_from(&bases, "PC-A-taro");

        assert_ne!(
            a.settings.device_id, old.settings.device_id,
            "更新前の版の設定を引き継がない"
        );
        assert_ne!(b.settings.device_id, a.settings.device_id);
        assert_eq!(b_first_secret, None, "端末 A のキーを引き継がない");
        assert_eq!(again.settings.device_id, a.settings.device_id);
        assert_eq!(again.secret, Some([1; 32]));
        assert_eq!(again.history_key, a.history_key);
    }

    #[test]
    fn 先頭の候補に書き込めなければ次の候補に保存する() {
        let d = tempfile::tempdir().unwrap();
        let blocked = d.path().join("先頭の候補");
        put(blocked.join("data"), "");
        let next = d.path().join("次の候補");

        let c = load_from(&[blocked, next.clone()], "PC-A-taro");
        c.save().expect("次の候補に保存できる");

        let dir = next.join("data/PC-A-taro");
        assert_eq!(c.data_dir(), dir);
        assert!(dir.join("clipferry.json").is_file());
    }

    #[test]
    fn 渡したフォルダーをそのまま使うときは直下に保存して読み直せる() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().join("clipferry");

        let mut c = open(dir.clone());
        c.secret = Some([1; 32]);
        c.save().unwrap();
        let again = open(dir.clone());

        let names: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(names, ["clipferry.json"], "階層を作らない");
        assert_eq!(again.settings.device_id, c.settings.device_id);
        assert_eq!(again.secret, Some([1; 32]));
    }

    #[test]
    fn 設定ファイルが在るのに読めなければ何も変えずに待ち読めれば元のまま読める() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().to_path_buf();
        let mut saved = open(dir.clone());
        saved.secret = Some([1; 32]);
        saved.save().unwrap();
        let path = dir.join("clipferry.json");
        let aside = dir.join("退避した設定");
        std::fs::rename(&path, &aside).unwrap();
        // 設定ファイルのパスにフォルダーを置くと、どの OS でも読み込みが NotFound 以外のエラーで失敗する
        put(path.join("中のファイル"), "");
        let before = snapshot(&dir);

        let waiting = blocked(Config::open(dir.clone(), &test_vault));

        assert_eq!(snapshot(&dir), before, "保存先のファイルを変えない");

        std::fs::remove_dir_all(&path).unwrap();
        std::fs::rename(&aside, &path).unwrap();
        let again = ready(waiting.retry(&test_vault));

        assert_eq!(again.settings.device_id, saved.settings.device_id);
        assert_eq!(again.secret, Some([1; 32]));
        assert_eq!(again.history_key, saved.history_key);
    }

    #[test]
    fn 待っている間に設定ファイルが無くなるか壊れても作り直さずに待ち読めれば元のまま読める() {
        for (case, body) in [("無い", None), ("JSON として読めない", Some("{"))] {
            let d = tempfile::tempdir().unwrap();
            let dir = d.path().to_path_buf();
            let saved = open(dir.clone());
            let path = dir.join("clipferry.json");
            let original = std::fs::read(&path).unwrap();
            std::fs::remove_file(&path).unwrap();
            // 設定ファイルのパスにフォルダーを置くと、どの OS でも読み込みに失敗して待つ状態になる
            std::fs::create_dir(&path).unwrap();
            let waiting = blocked(Config::open(dir.clone(), &test_vault));
            std::fs::remove_dir(&path).unwrap();
            if let Some(body) = body {
                std::fs::write(&path, body).unwrap();
            }
            let before = snapshot(&dir);

            let retried = waiting.retry(&test_vault);

            let Loaded::Blocked(still) = retried else {
                panic!("{case}: 待ち続けずに起動する");
            };
            assert_eq!(snapshot(&dir), before, "{case}: 保存先のファイルを変えない");
            let message = still.message();
            assert!(
                message.starts_with("設定ファイルを読めません\n"),
                "{case}: {message}"
            );
            assert!(!still.can_reset(), "{case}: 作り直させない");

            std::fs::write(&path, &original).unwrap();
            let again = ready(still.retry(&test_vault));

            assert_eq!(
                again.settings.device_id, saved.settings.device_id,
                "{case}: 端末 ID"
            );
            assert_eq!(again.history_key, saved.history_key, "{case}: 履歴の鍵");
        }
    }

    #[test]
    fn 秘密を復号できなければ端末_id_を作り直して知らせる() {
        let d = tempfile::tempdir().unwrap();
        let mut old = File {
            secret: "Base64 でない値".into(),
            ..File::default()
        };
        old.settings.relay_seq = 7;
        put(
            d.path().join("clipferry.json"),
            &serde_json::to_string(&old).unwrap(),
        );

        let loaded = Config::open(d.path().to_path_buf(), &test_vault);

        let Loaded::Ready(new, warning) = loaded else {
            panic!("設定を読み込めない");
        };
        assert_ne!(new.settings.device_id, old.settings.device_id);
        assert_eq!(new.secret, None);
        assert_eq!(new.settings.relay_seq, -1);
        assert_eq!(
            warning.as_deref(),
            Some(
                "別の PC かユーザーで作られた設定のため、ペアリングキーを読めません。もう一度ペアリングしてください"
            )
        );
    }

    #[cfg(not(windows))]
    fn no_vault(_: Option<&serde_json::Value>) -> Result<platform::Vault, platform::Unavailable> {
        Err(platform::Unavailable::NoProvider(String::new()))
    }

    /// 記録した鍵は得られないが、新しい鍵なら作れる
    #[cfg(not(windows))]
    fn new_vault_only(
        protection: Option<&serde_json::Value>,
    ) -> Result<platform::Vault, platform::Unavailable> {
        match protection {
            Some(_) => no_vault(protection),
            None => test_vault(None),
        }
    }

    /// 記録した鍵は得られるが、新しい鍵は作れない
    #[cfg(not(windows))]
    fn recorded_vault_only(
        protection: Option<&serde_json::Value>,
    ) -> Result<platform::Vault, platform::Unavailable> {
        match protection {
            Some(_) => test_vault(protection),
            None => no_vault(protection),
        }
    }

    /// 秘密を保存しない
    #[cfg(not(windows))]
    fn volatile_vault(
        _: Option<&serde_json::Value>,
    ) -> Result<platform::Vault, platform::Unavailable> {
        Ok(platform::Vault::Volatile(platform::NoStore::NoProvider))
    }

    /// 消してはならない鍵がある場面で使う
    #[cfg(not(windows))]
    pub(crate) fn keep_key(_: &serde_json::Value) {
        panic!("消してはならない鍵を消そうとしている");
    }

    /// 秘密を保存しない状態で `dir` の設定を開く
    #[cfg(not(windows))]
    pub(crate) fn open_volatile(dir: &Path) -> Config {
        ready(Config::open(dir.to_path_buf(), &volatile_vault))
    }

    /// 守り方の記録 `record` だけがある設定を `dir` に置き、`record` が指す鍵を `why` の理由で得られないまま開く
    /// 秘密を保存しない状態になり、`record` は残る
    #[cfg(not(windows))]
    pub(crate) fn open_unsaved(
        dir: &Path,
        record: serde_json::Value,
        why: fn() -> platform::Unavailable,
    ) -> Config {
        let file = File {
            protection: Some(record),
            ..File::default()
        };
        put(
            dir.join("clipferry.json"),
            &serde_json::to_string(&file).unwrap(),
        );
        ready(Config::open(dir.to_path_buf(), &move |_| Err(why())))
    }

    #[cfg(not(windows))]
    #[test]
    fn 守る手段を替えると今の秘密が保存され開き直しても読める() {
        let d = tempfile::tempdir().unwrap();
        let mut c = open_unsaved(d.path(), other_record(), || platform::Unavailable::Locked);
        c.secret = Some([1; 32]);
        c.relay_key = "中継のキー".into();

        c.replace_vault(test_vault(None).unwrap(), &keep_key)
            .expect("設定を保存できる");

        assert_eq!(c.unsaved_notice(), None);
        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(d.path().join("clipferry.json")).unwrap())
                .unwrap();
        assert_eq!(json.get("protection"), Some(&test_record()));
        let again = open(d.path().to_path_buf());
        assert_eq!(again.secret, Some([1; 32]));
        assert_eq!(again.relay_key, "中継のキー");
        assert_eq!(again.history_key, c.history_key);
    }

    #[cfg(not(windows))]
    #[test]
    fn 守る手段を替えた設定を保存できなければ元の状態に戻し新しく作った鍵だけを消す() {
        for (case, kept, want) in [
            ("残してある記録の鍵を取り出した", test_record(), vec![]),
            ("新しい鍵を作った", other_record(), vec![test_record()]),
        ] {
            let d = tempfile::tempdir().unwrap();
            let path = d.path().join("clipferry.json");
            let mut c = open_unsaved(d.path(), kept, || platform::Unavailable::Locked);
            c.secret = Some([1; 32]);
            let notice = c.unsaved_notice();
            let before = std::fs::read(&path).unwrap();
            // 書きかけのファイルのパスにフォルダーを置くと、root で動かしても保存だけが失敗する
            let obstacle = path.with_extension("tmp");
            std::fs::create_dir(&obstacle).unwrap();
            let forgotten = Rc::new(RefCell::new(Vec::new()));
            let log = forgotten.clone();

            let result = c.replace_vault(test_vault(None).unwrap(), &move |record| {
                log.borrow_mut().push(record.clone());
            });

            assert!(result.is_err(), "{case}: 失敗を返す");
            assert_eq!(*forgotten.borrow(), want, "{case}: 鍵を消す記録");
            assert_eq!(c.unsaved_notice(), notice, "{case}: 画面に出す文");
            let after = std::fs::read(&path).unwrap();
            assert!(after == before, "{case}: 設定ファイルを変えない");
            std::fs::remove_dir(&obstacle).unwrap();
            c.save().unwrap();
            let after = std::fs::read(&path).unwrap();
            assert!(
                after == before,
                "{case}: 次に保存するときも秘密を書かず、元の記録を残す"
            );
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn マスター鍵で守って保存した秘密は読み取れず守り方の記録から元に戻せる() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().to_path_buf();
        let mut saved = open(dir.clone());
        saved.secret = Some([1; 32]);
        saved.relay_key = "中継のキー".into();

        saved.save().unwrap();

        let text = std::fs::read_to_string(dir.join("clipferry.json")).unwrap();
        for (case, plain) in [
            ("ペアリングキー", &[1; 32][..]),
            ("中継のキー", saved.relay_key.as_bytes()),
            ("履歴の鍵", &saved.history_key),
        ] {
            let bare = text.as_bytes().windows(plain.len()).any(|w| w == plain);
            assert!(!bare, "{case}がそのまま現れない");
            assert!(
                !text.contains(&STANDARD.encode(plain)),
                "{case}の Base64 が現れない"
            );
        }
        let json: serde_json::Value = serde_json::from_str(&text).unwrap();
        assert_eq!(json.get("protection"), Some(&test_record()));

        let again = ready(Config::open(dir, &|protection| {
            if protection == Some(&test_record()) {
                test_vault(protection)
            } else {
                no_vault(protection)
            }
        }));

        assert_eq!(again.secret, Some([1; 32]));
        assert_eq!(again.relay_key, "中継のキー");
        assert_eq!(again.history_key, saved.history_key);
    }

    #[cfg(not(windows))]
    #[test]
    fn 秘密を保存しないときは設定だけを残しペアリング前の状態で開き直せる() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().to_path_buf();
        let mut saved = open_volatile(&dir);
        saved.secret = Some([1; 32]);
        saved.relay_key = "中継のキー".into();
        saved.settings.device_name = "端末名".into();
        saved.settings.history_persist = true;
        saved.ui.notify = true;

        saved.save().expect("秘密を保存しなくても設定は書ける");

        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("clipferry.json")).unwrap()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "settings": saved.settings,
                "ui": saved.ui,
                "secret": "",
                "relay_key": "",
                "history_key": "",
            })
        );

        let Loaded::Ready(again, warning) = Config::open(dir, &volatile_vault) else {
            panic!("設定を読み込めない");
        };

        assert_eq!(warning, None);
        assert_eq!(again.secret, None);
        assert_eq!(again.relay_key, "");
        assert_eq!(again.settings, saved.settings, "端末 ID も変わらない");
        assert_eq!(again.ui, saved.ui);
    }

    #[cfg(not(windows))]
    #[test]
    fn 履歴を記録する設定でも秘密を保存しない間はエンジンに記録させない() {
        let cases: [(&str, &Opener, bool); 2] = [
            ("保存しない", &volatile_vault, false),
            ("保存できる", &test_vault, true),
        ];
        for (case, opener, want) in cases {
            let d = tempfile::tempdir().unwrap();
            let mut c = ready(Config::open(d.path().to_path_buf(), opener));
            c.settings.history_persist = true;

            let got = c.engine_settings();

            let want = Settings {
                history_persist: want,
                ..c.settings.clone()
            };
            assert_eq!(got, want, "{case}");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn 守るものがある設定だけが記録した守る手段を待つ() {
        let lost: &Opener = &new_vault_only;
        let kept: &Opener = &recorded_vault_only;
        for (case, secret, relay_key, history_persist, history_key, opener, waits) in [
            ("守るものが無い", "", "", false, "暗号文", lost, false),
            (
                "守るものが無く記録した鍵を得られる",
                "",
                "",
                false,
                "暗号文",
                kept,
                false,
            ),
            (
                "ペアリングキーがある",
                "暗号文",
                "",
                false,
                "暗号文",
                lost,
                true,
            ),
            (
                "中継のキーがある",
                "",
                "暗号文",
                false,
                "暗号文",
                lost,
                true,
            ),
            ("履歴を記録する", "", "", true, "暗号文", lost, true),
            (
                "履歴を記録するが履歴の鍵が無い",
                "",
                "",
                true,
                "",
                lost,
                false,
            ),
        ] {
            let d = tempfile::tempdir().unwrap();
            let file = File {
                settings: Settings {
                    history_persist,
                    ..Settings::default()
                },
                secret: secret.into(),
                relay_key: relay_key.into(),
                history_key: history_key.into(),
                protection: Some(test_record()),
                ..File::default()
            };
            put(
                d.path().join("clipferry.json"),
                &serde_json::to_string(&file).unwrap(),
            );

            let loaded = Config::open(d.path().to_path_buf(), opener);

            assert_eq!(matches!(loaded, Loaded::Blocked(_)), waits, "{case}");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn 守るものが無い設定は記録した鍵が保管先に無く新しい鍵を置けるときだけ鍵を変える() {
        type Reason = fn() -> platform::Unavailable;
        const LOST: &str = "終了するとペアリングと履歴は消えます。";
        let recorded = other_record();
        let cases: [(&str, Reason, bool, _, _); 4] = [
            (
                "ロック中",
                || platform::Unavailable::Locked,
                true,
                Some(format!("キーの保管先がロックされています。{LOST}")),
                &recorded,
            ),
            (
                "保管先に繋がらない",
                || platform::Unavailable::NoProvider(String::new()),
                true,
                Some(format!("キーの保管先が見つかりません。{LOST}")),
                &recorded,
            ),
            (
                "保管先に無い",
                || platform::Unavailable::Missing,
                true,
                None,
                &test_record(),
            ),
            (
                "保管先に無く新しい鍵も置けない",
                || platform::Unavailable::Missing,
                false,
                Some(format!("キーの保管先がまだ作られていません。{LOST}")),
                &recorded,
            ),
        ];
        for (case, why, can_create, notice, protection) in cases {
            let d = tempfile::tempdir().unwrap();
            let path = d.path().join("clipferry.json");
            let file = File {
                history_key: "暗号文".into(),
                protection: Some(recorded.clone()),
                ..File::default()
            };
            put(path.clone(), &serde_json::to_string(&file).unwrap());
            let created = Rc::new(Cell::new(0));
            let counter = created.clone();

            let mut c = ready(Config::open(d.path().to_path_buf(), &move |record| {
                if record.is_some() {
                    return Err(why());
                }
                if !can_create {
                    let why = platform::NoStore::NoCollection;
                    return Ok(platform::Vault::Volatile(why));
                }
                counter.set(counter.get() + 1);
                test_vault(None)
            }));
            c.secret = Some([1; 32]);
            c.relay_key = "中継のキー".into();
            c.save().unwrap();

            let renewed = notice.is_none();
            assert_eq!(created.get(), i32::from(renewed), "{case}: 作った鍵の数");
            assert_eq!(c.unsaved_notice(), notice, "{case}: 画面に出す文");
            let json: serde_json::Value =
                serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
            assert_eq!(
                json.get("protection"),
                Some(protection),
                "{case}: 守り方の記録"
            );
            for field in ["secret", "relay_key", "history_key"] {
                assert_eq!(json[field] != "", renewed, "{case}: {field} を書くか");
            }
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn 作り直しても秘密を保存できなければ元の守り方の記録を残さない() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().to_path_buf();
        let mut old = open(dir.clone());
        old.secret = Some([1; 32]);
        old.save().unwrap();
        let waiting = blocked(Config::open(dir.clone(), &no_vault));

        ready(waiting.reset(&volatile_vault, &|_| {}));

        let json: serde_json::Value =
            serde_json::from_slice(&std::fs::read(dir.join("clipferry.json")).unwrap()).unwrap();
        assert_eq!(json.get("protection"), None);
    }

    #[cfg(not(windows))]
    #[test]
    fn 作り直した設定を保存できたときだけ元の鍵を消す() {
        // 元の記録と新しい記録を取り違えたら失敗するように、`test_vault` とは別の鍵の記録にする
        let recorded = other_record();
        let cases: [(&str, &Opener, bool, &[serde_json::Value]); 3] = [
            (
                "新しい鍵を置けた",
                &test_vault,
                true,
                std::slice::from_ref(&recorded),
            ),
            (
                "新しい鍵を置けず秘密を保存しない",
                &volatile_vault,
                true,
                std::slice::from_ref(&recorded),
            ),
            ("新しい設定を保存できない", &test_vault, false, &[]),
        ];
        for (case, opener, can_save, want) in cases {
            let d = tempfile::tempdir().unwrap();
            let path = d.path().join("clipferry.json");
            let file = File {
                secret: "暗号文".into(),
                protection: Some(recorded.clone()),
                ..File::default()
            };
            put(path.clone(), &serde_json::to_string(&file).unwrap());
            if !can_save {
                // 書きかけのファイルのパスにフォルダーを置くと、root で動かしても保存だけが失敗する
                std::fs::create_dir(path.with_extension("tmp")).unwrap();
            }
            let before = std::fs::read(&path).unwrap();
            let waiting = blocked(Config::open(d.path().to_path_buf(), &no_vault));
            let forgotten = Rc::new(RefCell::new(Vec::new()));
            let log = forgotten.clone();

            ready(waiting.reset(opener, &move |record| log.borrow_mut().push(record.clone())));

            let saved = std::fs::read(&path).unwrap() != before;
            assert_eq!(saved, can_save, "{case}: 設定ファイルが変わるか");
            assert_eq!(*forgotten.borrow(), want, "{case}: 鍵を消す記録");
        }
    }

    // Windows の DPAPI は常に使えるので、守る手段を得られない状態が無い
    #[cfg(not(windows))]
    #[test]
    fn 守る手段を一時的に得られなければ何も変えずに待ち得られれば元のまま読める() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().to_path_buf();
        let mut saved = open(dir.clone());
        saved.secret = Some([1; 32]);
        saved.relay_key = "中継のキー".into();
        saved.settings.relay_seq = 7;
        saved.save().unwrap();
        put(dir.join("history/index.bin"), "索引");
        put(dir.join("received/a/a.txt"), "受信");
        let before = snapshot(&dir);

        let waiting = blocked(Config::open(dir.clone(), &no_vault));

        assert_eq!(snapshot(&dir), before, "保存先のファイルを変えない");

        let again = ready(waiting.retry(&test_vault));

        assert_eq!(again.settings.device_id, saved.settings.device_id);
        assert_eq!(again.secret, Some([1; 32]));
        assert_eq!(again.relay_key, "中継のキー");
        assert_eq!(again.settings.relay_seq, 7);
        assert_eq!(again.history_key, saved.history_key);
    }

    #[cfg(not(windows))]
    #[test]
    fn 守る手段を得られない設定を作り直すと秘密と端末固有の値だけが新しくなる() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().to_path_buf();
        let mut old = open(dir.clone());
        old.secret = Some([1; 32]);
        old.relay_key = "中継のキー".into();
        old.settings.device_name = "前の端末名".into();
        old.settings.relay_seq = 7;
        old.settings.send = false;
        old.ui.notify = true;
        old.save().unwrap();
        let waiting = blocked(Config::open(dir.clone(), &no_vault));

        let Loaded::Ready(new, warning) = waiting.reset(&new_vault_only, &|_| {}) else {
            panic!("設定を読み込めない");
        };

        assert_eq!(warning, None, "自分で選んだ作り直しは警告しない");
        assert_eq!(new.secret, None);
        assert_eq!(new.relay_key, "");
        assert_ne!(new.history_key, old.history_key);
        assert_ne!(new.settings.device_id, old.settings.device_id);
        assert_eq!(new.settings.device_name, platform::computer_name());
        assert_eq!(new.settings.relay_seq, -1);
        assert!(!new.settings.send, "他の設定は残る");
        assert!(new.ui.notify, "画面の設定も残る");

        let again = open(dir);
        assert_eq!(again.secret, None);
        assert_eq!(again.relay_key, "");
        assert_eq!(again.history_key, new.history_key);
        assert_eq!(again.settings, new.settings);
        assert_eq!(again.ui, new.ui);
    }

    #[test]
    fn 設定ファイルを読めずに待つときは理由とパスを伝えて作り直させない() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("clipferry.json");
        std::fs::create_dir(&path).unwrap();
        let reason = std::fs::read(&path).unwrap_err().to_string();

        let waiting = blocked(Config::open(d.path().to_path_buf(), &test_vault));

        assert_eq!(
            waiting.message(),
            format!("設定ファイルを読めません\n{reason}\n{}", path.display())
        );
        assert!(!waiting.can_reset());
    }

    #[cfg(not(windows))]
    #[test]
    fn 守る手段を得られずに待つときは理由を伝えて作り直せる() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().to_path_buf();
        let mut saved = open(dir.clone());
        saved.secret = Some([1; 32]);
        saved.save().unwrap();

        let waiting = blocked(Config::open(dir, &no_vault));

        assert_eq!(waiting.message(), "キーの保管先に繋がりません");
        assert!(waiting.can_reset());
    }

    #[cfg(not(windows))]
    #[test]
    fn 守る手段をまた得られなければ作り直さずに待ち続ける() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().to_path_buf();
        let mut saved = open(dir.clone());
        saved.secret = Some([1; 32]);
        saved.save().unwrap();
        let before = snapshot(&dir);
        let waiting = blocked(Config::open(dir.clone(), &no_vault));

        let still = blocked(waiting.reset(&no_vault, &keep_key));

        assert!(still.can_reset());
        assert_eq!(snapshot(&dir), before, "保存先のファイルを変えない");
    }

    #[cfg(not(windows))]
    #[test]
    fn 作り直すときに設定ファイルを読めなければ何も変えずに待つ() {
        let d = tempfile::tempdir().unwrap();
        let dir = d.path().to_path_buf();
        let mut saved = open(dir.clone());
        saved.secret = Some([1; 32]);
        saved.save().unwrap();
        let waiting = blocked(Config::open(dir.clone(), &no_vault));
        std::fs::remove_file(dir.join("clipferry.json")).unwrap();
        put(dir.join("clipferry.json/中のファイル"), "");
        let before = snapshot(&dir);

        let still = blocked(waiting.reset(&test_vault, &keep_key));

        assert!(!still.can_reset());
        assert_eq!(snapshot(&dir), before, "保存先のファイルを変えない");
    }
}
