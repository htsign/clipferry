// exe にアイコンを埋め込む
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
}
