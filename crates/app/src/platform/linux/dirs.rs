use std::ffi::OsString;
use std::path::PathBuf;

/// 端末ごとのフォルダーに分けずに使う保存先。無ければ None
pub fn default_dir() -> Option<PathBuf> {
    config_dir(std::env::var_os("XDG_CONFIG_HOME"), std::env::home_dir())
}

fn config_dir(xdg: Option<OsString>, home: Option<PathBuf>) -> Option<PathBuf> {
    xdg.map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .or_else(|| home.map(|dir| dir.join(".config")))
        .map(|dir| dir.join("clipferry"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 保存先は絶対パスの_xdg_config_home_を優先し無ければホームから決める() {
        for (case, xdg, home, want) in [
            (
                "絶対パスの XDG_CONFIG_HOME",
                Some("/xdg"),
                Some("/home/taro"),
                Some("/xdg/clipferry"),
            ),
            (
                "XDG_CONFIG_HOME が無い",
                None,
                Some("/home/taro"),
                Some("/home/taro/.config/clipferry"),
            ),
            (
                "空の XDG_CONFIG_HOME",
                Some(""),
                Some("/home/taro"),
                Some("/home/taro/.config/clipferry"),
            ),
            (
                "相対パスの XDG_CONFIG_HOME",
                Some("xdg"),
                Some("/home/taro"),
                Some("/home/taro/.config/clipferry"),
            ),
            ("どちらも無い", None, None, None),
        ] {
            assert_eq!(
                config_dir(xdg.map(OsString::from), home.map(PathBuf::from)),
                want.map(PathBuf::from),
                "{case}"
            );
        }
    }
}
