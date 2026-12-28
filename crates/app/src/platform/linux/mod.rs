mod clipboard;
mod dirs;
mod vault;

use serde_json::Value;
use std::ffi::OsStr;
use vault::{Create, Find, MasterStore};

pub use dirs::default_dir;
#[cfg(test)]
pub use vault::{NoStore, Protection};
pub use vault::{Unavailable, Vault};

/// 常に「無い」と答える保管先
struct NoProvider;

impl NoProvider {
    const REASON: &str = "Secret Service に接続できません";
}

impl MasterStore for NoProvider {
    fn find(&self, _id: &str) -> Find {
        Find::NoProvider(Self::REASON.into())
    }

    fn create(&self, _id: &str, _key: &[u8; 32]) -> Create {
        Create::NoProvider(Self::REASON.into())
    }
}

/// 設定ファイルの記録 `protection` に合う守り方を得る
pub fn open_vault(protection: Option<&Value>) -> Result<Vault, Unavailable> {
    vault::resolve(protection, &NoProvider)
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
