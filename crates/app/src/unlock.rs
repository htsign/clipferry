//! 設定を読めるまで待つウィンドウ。読めるまで何も書かない

use crate::config::{Blocked, Config, Loaded};
use crate::platform;
use crate::ui;
use eframe::egui::{self, RichText};
use std::sync::mpsc::{Receiver, TryRecvError, channel};

/// 読み込めた設定と、利用者に知らせる文
type Ready = (Box<Config>, Option<String>);

/// 設定を読めるまでウィンドウを出して待つ。読めないままウィンドウが閉じたら None
/// ウィンドウを出せなければ、標準エラーに理由を書いて終了コード 1 で終わる
pub fn wait(blocked: Blocked) -> Option<Ready> {
    let message = blocked.message();
    let mut ready = None;
    let options = eframe::NativeOptions {
        viewport: ui::viewport()
            .with_inner_size([440.0, 260.0])
            .with_min_inner_size([360.0, 220.0]),
        centered: true,
        ..Default::default()
    };
    let result = eframe::run_native(
        "clipferry",
        options,
        Box::new(|cc| {
            ui::adopt_window(cc);
            ui::style(&cc.egui_ctx);
            Ok(Box::new(Window {
                state: State::Waiting(blocked),
                confirm_reset: false,
                ready: &mut ready,
            }))
        }),
    );
    if let Err(e) = result {
        eprintln!("{message}\nウィンドウを開けません: {e}");
        std::process::exit(1);
    }
    ready
}

enum State {
    Waiting(Blocked),
    /// 作業スレッドで読み込んでいる
    Loading(Receiver<Loaded>),
    /// ウィンドウが閉じるのを待つ
    Done,
}

struct Window<'a> {
    state: State,
    confirm_reset: bool,
    ready: &'a mut Option<Ready>,
}

impl Window<'_> {
    /// 読み込みに時間がかかっても描画が止まらないよう、別のスレッドで行う
    fn start(&mut self, ctx: &egui::Context, load: fn(Blocked) -> Loaded) {
        let State::Waiting(blocked) = std::mem::replace(&mut self.state, State::Done) else {
            return;
        };
        self.confirm_reset = false;
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(load(blocked));
            ctx.request_repaint();
        });
        self.state = State::Loading(rx);
    }

    fn finish(&mut self, ctx: &egui::Context) {
        let State::Loading(rx) = &self.state else {
            return;
        };
        match rx.try_recv() {
            Ok(Loaded::Blocked(blocked)) => {
                self.state = State::Waiting(blocked);
                ctx.request_repaint();
            }
            Ok(Loaded::Ready(config, warning)) => {
                *self.ready = Some((config, warning));
                self.state = State::Done;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            Err(TryRecvError::Empty) => {}
            // 読み込みのスレッドが異常終了すると、渡した `Blocked` も失われて待ち直せないので終了する
            Err(TryRecvError::Disconnected) => {
                eprintln!("設定を読み込む処理が中断しました");
                self.state = State::Done;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }
}

impl eframe::App for Window<'_> {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let p = ui::palette(ui);
        let frame = egui::Frame::new()
            .fill(ui.visuals().panel_fill)
            .inner_margin(egui::Margin::symmetric(14, 10));
        let mut load: Option<fn(Blocked) -> Loaded> = None;
        let mut quit = false;
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            ui::scroll(ui, |ui| match &self.state {
                State::Waiting(blocked) => {
                    ui::section(ui, "起動できません", &p, |ui| {
                        ui.label(blocked.message());
                    });
                    if self.confirm_reset {
                        ui::note(
                            ui,
                            "作り直すと、保存したペアリングと履歴は消えます。続けますか？",
                            p.bad,
                        );
                        ui.horizontal(|ui| {
                            if ui.button(RichText::new("作り直す").color(p.bad)).clicked() {
                                load = Some(|b| b.reset(&platform::open_vault));
                            }
                            if ui.button("やめる").clicked() {
                                self.confirm_reset = false;
                            }
                        });
                        return;
                    }
                    ui.horizontal(|ui| {
                        let retry =
                            egui::Button::new(RichText::new("もう一度試す").color(p.on_accent))
                                .fill(p.accent);
                        if ui.add(retry).clicked() {
                            load = Some(|b| b.retry(&platform::open_vault));
                        }
                        if blocked.can_reset() && ui.button("作り直す…").clicked() {
                            self.confirm_reset = true;
                        }
                        quit = ui.button("終了").clicked();
                    });
                }
                State::Loading(_) => {
                    ui.label("読み込んでいます…");
                    quit = ui.button("終了").clicked();
                }
                State::Done => {}
            });
        });
        if quit {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // eframe は閉じる要求の後にも `ui` を呼ぶので、その間に読み込みが終わっても起動しないようにする
        // 描く前に読み込みの結果を受け取ると、その描画で「終了」が消えてクリックを逃すので、描いた後に受け取る
        if quit || ctx.input(|i| i.viewport().close_requested()) {
            self.state = State::Done;
        } else if let Some(load) = load {
            self.start(&ctx, load);
        } else {
            self.finish(&ctx);
        }
    }
}
