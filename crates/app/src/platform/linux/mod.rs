mod clipboard;
mod dirs;
mod secret_service;
mod vault;

use secret_service::SecretService;
use serde_json::Value;
use std::ffi::OsStr;
use std::time::Duration;

pub use dirs::default_dir;
#[cfg(test)]
pub use vault::{NoStore, Protection};
pub use vault::{Unavailable, Vault};

/// 設定ファイルの記録 `protection` に合う守り方を得る関数を作る
///
/// 返す関数を通した保管先への問い合わせは、最初の問い合わせから 5 秒を過ぎると全て失敗する
pub fn opener() -> impl Fn(Option<&Value>) -> Result<Vault, Unavailable> {
    let store = secret_service();
    move |protection| vault::resolve(protection, &store)
}

/// `opener` と同じだが、記録した鍵がロック中なら、解除を求めて利用者の返事を待つ
pub fn unlocking_opener() -> impl Fn(Option<&Value>) -> Result<Vault, Unavailable> {
    let store = secret_service();
    move |protection| vault::resolve_unlocking(protection, &store)
}

/// `unlocking_opener` と同じように守り方を得る
/// 記録が無ければ鍵を作る。既定のコレクションがロック中か無いときは、解除か作成を利用者に求めてから作る
pub fn prompting_opener() -> impl Fn(Option<&Value>) -> Result<Vault, Unavailable> {
    let store = secret_service();
    move |protection| vault::resolve_prompting(protection, &store)
}

/// 設定ファイルの記録 `record` が指す、保管先の鍵の削除を試みる。失敗は知らせない
/// 保管先の応答を 5 秒まで待つ
pub fn forget(record: &Value) {
    vault::forget(record, &secret_service());
}

fn secret_service() -> SecretService {
    SecretService::new(Duration::from_secs(5))
}

pub fn computer_name() -> String {
    machine_or_default(&gethostname::gethostname())
}

fn machine_or_default(host: &OsStr) -> String {
    let name = host.to_string_lossy().into_owned();
    if name.is_empty() {
        "Linux".into()
    } else {
        name
    }
}

pub fn user_name() -> String {
    pick_user(std::env::var("USER").ok(), std::env::var("LOGNAME").ok())
}

fn pick_user(user: Option<String>, logname: Option<String>) -> String {
    [user, logname]
        .into_iter()
        .flatten()
        .find(|s| !s.is_empty())
        .unwrap_or_else(|| "user".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 端末名はホスト名とし空なら既定の名前にする() {
        for (case, host, want) in [
            ("ホスト名がある", "taro-pc", "taro-pc"),
            ("ホスト名が空", "", "Linux"),
        ] {
            assert_eq!(machine_or_default(OsStr::new(host)), want, "{case}");
        }
    }

    #[test]
    fn ユーザー名は空でない_user_を優先し無ければ_logname_から決める() {
        for (case, user, logname, want) in [
            ("両方ある", Some("taro"), Some("hanako"), "taro"),
            ("LOGNAME だけ", None, Some("hanako"), "hanako"),
            ("どちらも無い", None, None, "user"),
            ("USER が空", Some(""), Some("hanako"), "hanako"),
            ("どちらも空", Some(""), Some(""), "user"),
        ] {
            assert_eq!(
                pick_user(user.map(String::from), logname.map(String::from)),
                want,
                "{case}"
            );
        }
    }
}
