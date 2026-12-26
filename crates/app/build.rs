use std::path::PathBuf;

// exe にアイコンとライセンス一覧を埋め込む
fn main() {
    println!("cargo:rerun-if-changed=../../assets/icon.ico");
    println!("cargo:rerun-if-changed=build.rs");
    // 判定はビルドする側ではなく、動かす側の OS で行う
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = winresource::WindowsResource::new();
        res.set_icon("../../assets/icon.ico");
        res.set("ProductName", "clipferry");
        res.set("FileDescription", "clipferry");
        res.compile().expect("assets/icon.ico を埋め込めない");
    }
    licenses();
}

/// CLIPFERRY_LICENSES のファイル (scripts/generate-licenses.ps1 の出力) を OUT_DIR に写す。指定が無ければ空にする
fn licenses() {
    println!("cargo:rerun-if-env-changed=CLIPFERRY_LICENSES");
    let list = match std::env::var_os("CLIPFERRY_LICENSES").map(PathBuf::from) {
        Some(path) => {
            println!("cargo:rerun-if-changed={}", path.display());
            let list = std::fs::read(&path).unwrap_or_else(|e| {
                panic!(
                    "CLIPFERRY_LICENSES のファイルを読めない: {}: {e}",
                    path.display()
                )
            });
            assert!(!list.is_empty(), "CLIPFERRY_LICENSES のファイルが空");
            list
        }
        None => Vec::new(),
    };
    let out = PathBuf::from(std::env::var_os("OUT_DIR").expect("OUT_DIR"));
    std::fs::write(out.join("licenses.json"), list).expect("ライセンス一覧を書き出せない");
}
