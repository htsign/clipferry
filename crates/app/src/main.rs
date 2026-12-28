#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]
// Windows 以外は画面確認用の仮実装なので、使われない部分があってよい
#![cfg_attr(not(windows), allow(dead_code))]

mod app;
mod config;
mod dib;
mod font;
mod licenses;
mod platform;
mod settings_file;
mod ui;
mod unlock;

use app::{App, UiCmd};
use clipferry_core::engine::lock;

fn main() {
    if !platform::single_instance() {
        return;
    }
    let hidden = std::env::args().any(|a| a == "--hidden");
    let (config, warning) = match config::Config::load() {
        config::Loaded::Ready(config, warning) => (config, warning),
        // 設定を読めるまで待つ。読めないままウィンドウが閉じたら、起動せずに終わる
        config::Loaded::Blocked(blocked) => match unlock::wait(blocked, hidden) {
            Some(x) => x,
            None => return,
        },
    };
    // 初めて使うときと、知らせることがあるときは、自動起動でもウィンドウを出す
    let show = !hidden || config.secret.is_none() || warning.is_some();
    let (app, rx) = match App::start(*config, warning) {
        Ok(x) => x,
        Err(e) => {
            eprintln!("起動できません: {e}");
            std::process::exit(1);
        }
    };
    if let Err(e) = platform::start_shell(app.clone()) {
        app.engine()
            .log(format!("クリップボードを監視できません: {e}"));
    }
    if show {
        app.open_window();
    }
    // ウィンドウは開くたびに作り、閉じたら描画の資源ごと解放する。常駐中は通信と監視だけになる
    while let Ok(cmd) = rx.recv() {
        match cmd {
            UiCmd::Quit => break,
            UiCmd::Open => {
                if let Err(e) = ui::run(&app) {
                    app.engine().log(format!("ウィンドウを開けません: {e}"));
                }
                *lock(&app.ctx) = None;
            }
        }
    }
    let r = lock(&app.config).save();
    if let Err(e) = r {
        eprintln!("設定を保存できません: {e}");
    }
    platform::stop_shell();
    app.engine().shutdown();
}
