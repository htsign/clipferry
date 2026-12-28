//! 設定を読めるまで待つウィンドウ。読めるまで何も書かない

use crate::config::{Blocked, Config, Loaded};
use crate::platform;
use crate::ui;
use eframe::egui::{self, RichText};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

/// 読み込めた設定と、利用者に知らせる文
type Ready = (Box<Config>, Option<String>);

/// 設定を読めるまでウィンドウを出して待つ。読めないままウィンドウが閉じたら None
/// `hidden` なら、保管先に繋がらない間の最初の 30 秒はウィンドウを出さずに待つ
/// ウィンドウを出せなければ、標準エラーに理由を書いて終了コード 1 で終わる
pub fn wait(mut blocked: Blocked, hidden: bool) -> Option<Ready> {
    if hidden {
        let retry = |blocked: Blocked| blocked.retry(&platform::opener());
        match retry_quietly(blocked, retry, Instant::now, std::thread::sleep) {
            Loaded::Ready(config, warning) => return Some((config, warning)),
            Loaded::Blocked(still) => blocked = still,
        }
    }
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
            Ok(Box::new(Window::new(&cc.egui_ctx, blocked, &mut ready)))
        }),
    );
    if let Err(e) = result {
        eprintln!("{message}\nウィンドウを開けません: {e}");
        std::process::exit(1);
    }
    ready
}

/// 保管先に繋がらない間、ウィンドウを出さずに 1 秒おきに 30 秒まで `retry` を呼ぶ
/// 読めればその設定を返し、読めないまま終われば最後の待つ状態を返す
fn retry_quietly(
    mut blocked: Blocked,
    mut retry: impl FnMut(Blocked) -> Loaded,
    now: impl Fn() -> Instant,
    sleep: impl Fn(Duration),
) -> Loaded {
    const INTERVAL: Duration = Duration::from_secs(1);
    let end = now() + Duration::from_secs(30);
    while blocked.no_provider() && now() + INTERVAL <= end {
        sleep(INTERVAL);
        match retry(blocked) {
            Loaded::Blocked(still) => blocked = still,
            ready => return ready,
        }
    }
    Loaded::Blocked(blocked)
}

/// 待つウィンドウが、利用者の操作を待たずに行うこと
#[derive(Debug, PartialEq)]
enum Auto {
    /// この時間が過ぎたら再試行する。ロックの解除は求めない
    RetryAfter(Duration),
    /// ロックの解除を求めて読み込む
    Unlock,
}

/// 待つウィンドウが自動で行うことを決める
#[derive(Default)]
struct AutoPlan {
    /// 自動ではもうロックの解除を求めないか
    /// 一度自動で求めた後と、利用者の操作で求めて断られた後は true
    asked: bool,
}

impl AutoPlan {
    /// 待つ状態になるたびに呼び、次に自動で行うことを得る。無ければ None
    fn next(&mut self, blocked: &Blocked) -> Option<Auto> {
        if blocked.no_provider() || blocked.unreadable() {
            Some(Auto::RetryAfter(Duration::from_secs(2)))
        } else if blocked.locked() && !std::mem::replace(&mut self.asked, true) {
            Some(Auto::Unlock)
        } else {
            None
        }
    }

    /// ロックを解除できなかったときに呼ぶ
    /// 以後は自動では求めない
    fn unlock_refused(&mut self) {
        self.asked = true;
    }
}

/// `load` を別のスレッドで実行し、結果を返り値から受け取れるようにしてから `done` を呼ぶ
/// `load` が異常終了したら、読み込みの中断を理由に待つ状態を結果として送る
fn spawn_load(
    blocked: Blocked,
    load: fn(Blocked) -> Loaded,
    done: impl FnOnce() + Send + 'static,
) -> Receiver<Loaded> {
    let (tx, rx) = channel();
    let interrupted = blocked.interrupted();
    std::thread::spawn(move || {
        // `load` が使うのは `blocked` だけで、異常終了した後は誰も使わないので、`load` を `AssertUnwindSafe` で包んでよい
        let loaded = catch_unwind(AssertUnwindSafe(|| load(blocked)))
            .unwrap_or(Loaded::Blocked(interrupted));
        let _ = tx.send(loaded);
        done();
    });
    rx
}

/// ウィンドウから行う読み込みの種類
#[derive(Clone, Copy, PartialEq)]
enum Load {
    /// 自動の再試行。ロックの解除は求めず、画面も変えない
    Quiet,
    /// ロックされていれば解除を求める
    Unlock,
    /// 作り直す
    Reset,
}

impl Load {
    fn run(self) -> fn(Blocked) -> Loaded {
        match self {
            Self::Quiet => |b| b.retry(&platform::opener()),
            Self::Unlock => |b| b.retry(&platform::unlocking_opener()),
            Self::Reset => |b| b.reset(&platform::opener(), &platform::forget),
        }
    }
}

enum State {
    Waiting(Blocked),
    /// 作業スレッドで読み込んでいる
    Loading(Receiver<Loaded>, Load),
    /// ウィンドウが閉じるのを待つ
    Done,
}

/// 待つ間の画面の内容を決める値
/// 自動の再試行の間も、この値で画面を出し続ける
#[derive(Default)]
struct Shown {
    message: String,
    can_reset: bool,
    locked: bool,
}

struct Window<'a> {
    state: State,
    shown: Shown,
    plan: AutoPlan,
    /// 自動で再試行する時刻
    retry_at: Option<Instant>,
    /// 次に始める読み込み。読み込み中なら、それが終わった後に始める
    pending: Option<Load>,
    /// ロックの解除を求めたが、解除できなかった
    unlock_failed: bool,
    confirm_reset: bool,
    ready: &'a mut Option<Ready>,
}

impl<'a> Window<'a> {
    fn new(ctx: &egui::Context, blocked: Blocked, ready: &'a mut Option<Ready>) -> Self {
        let mut window = Self {
            state: State::Done,
            shown: Shown::default(),
            plan: AutoPlan::default(),
            retry_at: None,
            pending: None,
            unlock_failed: false,
            confirm_reset: false,
            ready,
        };
        window.wait_for(ctx, blocked);
        window
    }

    /// 待つ状態にして、自動で行うことを決める
    /// 作り直せない状態なら、作り直すかの確認を閉じ、予約した作り直しを捨てる
    fn wait_for(&mut self, ctx: &egui::Context, blocked: Blocked) {
        self.shown = Shown {
            message: blocked.message(),
            can_reset: blocked.can_reset(),
            locked: blocked.locked(),
        };
        if !self.shown.can_reset {
            self.confirm_reset = false;
            self.pending.take_if(|load| *load == Load::Reset);
        }
        match self.plan.next(&blocked) {
            Some(Auto::RetryAfter(wait)) => self.retry_at = Some(Instant::now() + wait),
            // 利用者が先に操作していれば、そちらを行う
            Some(Auto::Unlock) => {
                self.pending.get_or_insert(Load::Unlock);
            }
            None => {}
        }
        self.state = State::Waiting(blocked);
        ctx.request_repaint();
    }

    fn finish(&mut self, ctx: &egui::Context) {
        let State::Loading(rx, load) = &self.state else {
            return;
        };
        let load = *load;
        let Ok(loaded) = rx.try_recv() else {
            return;
        };
        match loaded {
            Loaded::Blocked(blocked) => {
                if load != Load::Quiet {
                    self.unlock_failed = load == Load::Unlock && blocked.locked();
                    if self.unlock_failed {
                        self.plan.unlock_refused();
                    }
                }
                self.wait_for(ctx, blocked);
            }
            Loaded::Ready(config, warning) => {
                *self.ready = Some((config, warning));
                self.state = State::Done;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    /// 読み込みの結果を受け取り、次の読み込みがあれば始める
    fn advance(&mut self, ctx: &egui::Context) {
        self.finish(ctx);
        if let Some(at) = self.retry_at
            && matches!(self.state, State::Waiting(_))
        {
            let rest = at.saturating_duration_since(Instant::now());
            if rest.is_zero() {
                self.retry_at = None;
                self.pending.get_or_insert(Load::Quiet);
            } else {
                ctx.request_repaint_after(rest);
            }
        }
        self.start(ctx);
    }

    /// 受けた操作に応じて読み込みを進める。終了するときは、読み込みが終わっていても結果を受け取らない
    /// `quit` は「終了」が押されたか閉じる要求があれば true、`clicked` は押されたボタンで始める読み込み
    fn proceed(&mut self, ctx: &egui::Context, quit: bool, clicked: Option<Load>) {
        if quit {
            self.state = State::Done;
        } else if clicked.is_some() {
            self.pending = clicked;
            self.start(ctx);
            ctx.request_repaint();
        } else {
            self.advance(ctx);
        }
    }

    /// 読み込みに時間がかかっても描画が止まらないよう、別のスレッドで行う
    fn start(&mut self, ctx: &egui::Context) {
        if !matches!(self.state, State::Waiting(_)) {
            return;
        }
        let Some(load) = self.pending.take() else {
            return;
        };
        let State::Waiting(blocked) = std::mem::replace(&mut self.state, State::Done) else {
            return;
        };
        self.retry_at = None;
        if load != Load::Quiet {
            self.confirm_reset = false;
            self.unlock_failed = false;
        }
        let repaint = ctx.clone();
        let results = spawn_load(blocked, load.run(), move || repaint.request_repaint());
        self.state = State::Loading(results, load);
        ctx.request_repaint();
    }

    /// 画面に「読み込んでいます」等と出す読み込み。待つ理由と操作を出すときは None
    fn shown_load(&self) -> Option<Load> {
        let running = match self.state {
            State::Loading(_, load) => Some(load),
            _ => None,
        };
        self.pending.or(running).filter(|&load| load != Load::Quiet)
    }

    fn loading_text(&self, load: Load) -> &'static str {
        match load {
            Load::Unlock if self.shown.locked => {
                "キーの保管先のロックの解除を待っています。解除を求める画面で応じてください"
            }
            // 作り直せるのは守る手段を得られずに待つときで、その間に保管先がロック中に変わると解除を求める
            Load::Unlock if self.shown.can_reset => {
                "読み込んでいます…\nロックの解除を求める画面が出たら、応じてください"
            }
            _ => "読み込んでいます…",
        }
    }
}

impl eframe::App for Window<'_> {
    /// 最小化中などは `ui` が呼ばれないので、ここで読み込みを進める
    /// `ui` が呼ばれるときは、押されたボタンを見てから `ui` で進める
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        let (visible, close) = ctx.input(|i| {
            let viewport = i.viewport();
            (viewport.visible(), viewport.close_requested())
        });
        if visible == Some(false) {
            self.proceed(ctx, close, None);
        }
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let p = ui::palette(ui);
        let frame = egui::Frame::new()
            .fill(ui.visuals().panel_fill)
            .inner_margin(egui::Margin::symmetric(14, 10));
        let mut clicked = None;
        let mut quit = false;
        egui::CentralPanel::default().frame(frame).show(ui, |ui| {
            ui::scroll(ui, |ui| {
                if matches!(self.state, State::Done) {
                    return;
                }
                if let Some(load) = self.shown_load() {
                    ui.label(self.loading_text(load));
                    quit = ui.button("終了").clicked();
                    return;
                }
                ui::section(ui, "起動できません", &p, |ui| {
                    ui.label(&self.shown.message);
                    if self.unlock_failed {
                        ui::note(ui, "ロックを解除できませんでした", p.bad);
                    }
                });
                if self.confirm_reset {
                    ui::note(
                        ui,
                        "作り直すと、保存したペアリングと履歴は消えます。続けますか？",
                        p.bad,
                    );
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new("作り直す").color(p.bad)).clicked() {
                            clicked = Some(Load::Reset);
                        }
                        if ui.button("やめる").clicked() {
                            self.confirm_reset = false;
                        }
                    });
                    return;
                }
                ui.horizontal(|ui| {
                    let retry = egui::Button::new(RichText::new("もう一度試す").color(p.on_accent))
                        .fill(p.accent);
                    if ui.add(retry).clicked() {
                        clicked = Some(Load::Unlock);
                    }
                    if self.shown.can_reset && ui.button("作り直す…").clicked() {
                        self.confirm_reset = true;
                    }
                    quit = ui.button("終了").clicked();
                });
            });
        });
        if quit {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        // eframe は閉じる要求の後にも `ui` を呼ぶので、その間に読み込みが終わっても起動しないようにする
        // 描く前に読み込みの結果を受け取ると、その描画で「終了」が消えてクリックを逃すので、描いた後に受け取る
        quit |= ctx.input(|i| i.viewport().close_requested());
        self.proceed(&ctx, quit, clicked);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::tests::{blocked, open_with, ready, test_vault};
    #[cfg(not(windows))]
    use platform::Unavailable;
    #[cfg(not(windows))]
    use std::cell::{Cell, RefCell};
    use std::path::Path;

    const KEY: [u8; 32] = [1; 32];

    /// `KEY` をペアリングキーとする設定を `dir` に保存する
    fn save_config(dir: &Path) {
        let mut config = ready(open_with(dir, &test_vault));
        config.secret = Some(KEY);
        config.save().unwrap();
    }

    #[cfg(not(windows))]
    type Reason = fn() -> Unavailable;

    #[cfg(not(windows))]
    const NO_PROVIDER: Reason = || Unavailable::NoProvider(String::new());
    #[cfg(not(windows))]
    const LOCKED: Reason = || Unavailable::Locked;

    /// `dir` に保存した設定を、守る手段が `why` の理由で得られずに待つ状態にする
    #[cfg(not(windows))]
    fn waiting(dir: &Path, why: Reason) -> Blocked {
        blocked(open_with(dir, &move |_| Err(why())))
    }

    /// 設定を保存した `dir` から、待つ状態を作る
    #[cfg(not(windows))]
    type Wait = fn(&Path) -> Blocked;

    #[cfg(not(windows))]
    const WAIT_NO_PROVIDER: Wait = |dir| waiting(dir, NO_PROVIDER);
    #[cfg(not(windows))]
    const WAIT_LOCKED: Wait = |dir| waiting(dir, LOCKED);
    #[cfg(not(windows))]
    const WAIT_UNREADABLE: Wait = |dir| {
        let path = dir.join("clipferry.json");
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        blocked(open_with(dir, &test_vault))
    };

    /// `first` の理由で待つ状態から、静かな再試行を偽の時計で動かす
    /// `answer` は n 回目 (1 から) の再試行で守る手段を得られない理由を返し、得られるなら None を返す
    /// 再試行は 1 回に `took` だけかかる
    ///
    /// 各回の再試行を始めた時刻と、読めたペアリングキーか待つ理由の文を返す
    #[cfg(not(windows))]
    fn run_quietly(
        first: Reason,
        took: Duration,
        answer: fn(usize) -> Option<Reason>,
    ) -> (Vec<Duration>, Result<Option<[u8; 32]>, String>) {
        let d = tempfile::tempdir().unwrap();
        save_config(d.path());
        let base = Instant::now();
        let clock = Cell::new(Duration::ZERO);
        let starts = RefCell::new(Vec::new());

        let loaded = retry_quietly(
            waiting(d.path(), first),
            |blocked| {
                starts.borrow_mut().push(clock.get());
                clock.set(clock.get() + took);
                match answer(starts.borrow().len()) {
                    Some(why) => blocked.retry(&move |_| Err(why())),
                    None => blocked.retry(&test_vault),
                }
            },
            || base + clock.get(),
            |wait| clock.set(clock.get() + wait),
        );

        let result = match loaded {
            Loaded::Ready(config, _) => Ok(config.secret),
            Loaded::Blocked(blocked) => Err(blocked.message()),
        };
        (starts.into_inner(), result)
    }

    // Windows の DPAPI は常に使えるので、守る手段を得られない状態が無い
    #[cfg(not(windows))]
    #[test]
    fn 自動起動では保管先に繋がらない間だけ_1_秒おきに_30_秒まで再試行する() {
        type Answer = fn(usize) -> Option<Reason>;
        let no_provider = Err("キーの保管先に繋がりません".to_owned());
        let locked = Err("キーの保管先がロックされています".to_owned());
        let cases: [(&str, Reason, Answer, _, _); 4] = [
            (
                "繋がらないまま",
                NO_PROVIDER,
                |_| Some(NO_PROVIDER),
                30,
                no_provider,
            ),
            (
                "途中で読める",
                NO_PROVIDER,
                |n| (n < 3).then_some(NO_PROVIDER),
                3,
                Ok(Some(KEY)),
            ),
            (
                "途中で別の理由に変わる",
                NO_PROVIDER,
                |n| Some(if n < 2 { NO_PROVIDER } else { LOCKED }),
                2,
                locked.clone(),
            ),
            ("はじめから別の理由", LOCKED, |_| None, 0, locked),
        ];
        for (case, first, answer, want_count, want) in cases {
            let (starts, got) = run_quietly(first, Duration::ZERO, answer);

            let want_starts: Vec<_> = (1..=want_count).map(Duration::from_secs).collect();
            assert_eq!(starts, want_starts, "{case}: 再試行した時刻");
            assert_eq!(got, want, "{case}: 結果");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn 自動起動の再試行は_1_回に時間がかかっても_30_秒を過ぎたら始めない() {
        let (starts, _) = run_quietly(NO_PROVIDER, Duration::from_secs(5), |_| Some(NO_PROVIDER));

        let last = *starts.last().expect("再試行する");
        assert!(last <= Duration::from_secs(30), "{starts:?}");
    }

    #[cfg(not(windows))]
    #[test]
    fn 待つ画面は保管先に繋がらないか設定ファイルを読めない間だけ自動で再試行しロックの解除は一度だけ自動で求める()
     {
        let retry = || Some(Auto::RetryAfter(Duration::from_secs(2)));
        // 1 回目と 2 回目に待つ理由と、その間に利用者が解除を頼んで断られたか
        let cases: [(&str, [Wait; 2], bool, _); 5] = [
            (
                "保管先に繋がらない",
                [WAIT_NO_PROVIDER; 2],
                false,
                [retry(), retry()],
            ),
            (
                "設定ファイルを読めない",
                [WAIT_UNREADABLE; 2],
                false,
                [retry(), retry()],
            ),
            (
                "ロック中",
                [WAIT_LOCKED; 2],
                false,
                [Some(Auto::Unlock), None],
            ),
            (
                "利用者が頼んだ解除を断られてロック中のまま",
                [WAIT_NO_PROVIDER, WAIT_LOCKED],
                true,
                [retry(), None],
            ),
            (
                "それ以外",
                [|dir| waiting(dir, || Unavailable::Missing); 2],
                false,
                [None, None],
            ),
        ];
        for (case, [first, second], refused, want) in cases {
            let [first, second] = [first, second].map(|wait| {
                let d = tempfile::tempdir().unwrap();
                save_config(d.path());
                wait(d.path())
            });
            let mut plan = AutoPlan::default();

            let before = plan.next(&first);
            if refused {
                plan.unlock_refused();
            }
            let after = plan.next(&second);

            assert_eq!([before, after], want, "{case}");
        }
    }

    /// 種類が `load` の読み込みが、結果を `loaded` として終わった状態にする
    fn end_load(window: &mut Window, load: Load, loaded: Loaded) {
        let (tx, results) = channel();
        tx.send(loaded).unwrap();
        window.state = State::Loading(results, load);
    }

    #[cfg(not(windows))]
    #[test]
    fn 作り直せない理由に変わったときだけ作り直す確認と予約を取り消す() {
        let cases: [(&str, Wait, bool); 4] = [
            ("設定ファイルを読めない", WAIT_UNREADABLE, false),
            (
                "読み込みが中断した",
                |dir| waiting(dir, NO_PROVIDER).interrupted(),
                false,
            ),
            ("繋がらないまま", WAIT_NO_PROVIDER, true),
            // この理由では自動の解除も始まるので、利用者の予約が優先することも確かめる
            ("ロック中に変わる", WAIT_LOCKED, true),
        ];
        let mut got = Vec::new();
        for (case, change, _) in cases {
            let d = tempfile::tempdir().unwrap();
            save_config(d.path());
            let ctx = egui::Context::default();
            let mut started = None;
            let mut window = Window::new(&ctx, waiting(d.path(), NO_PROVIDER), &mut started);
            window.confirm_reset = true;
            window.pending = Some(Load::Reset);
            end_load(&mut window, Load::Quiet, Loaded::Blocked(change(d.path())));

            window.finish(&ctx);

            let reserved = window.pending == Some(Load::Reset);
            got.push((case, window.confirm_reset, reserved));
        }

        let want = cases.map(|(case, _, kept)| (case, kept, kept));
        assert_eq!(
            got, want,
            "(変わった理由, 確認が開いているか, 予約があるか)"
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn 利用者が頼んだ解除を断られたら自動では求め直さない() {
        let d = tempfile::tempdir().unwrap();
        save_config(d.path());
        let ctx = egui::Context::default();
        let mut started = None;
        let mut window = Window::new(&ctx, waiting(d.path(), NO_PROVIDER), &mut started);
        let refused = Loaded::Blocked(waiting(d.path(), LOCKED));
        end_load(&mut window, Load::Unlock, refused);

        window.finish(&ctx);

        assert!(window.pending.is_none(), "次の読み込みを予約しない");
        assert!(window.unlock_failed, "解除できなかったことを知らせる");
    }

    #[test]
    fn 終了するときは同じ描画で読み込みが終わっていても起動しない() {
        let broken = tempfile::tempdir().unwrap();
        std::fs::create_dir(broken.path().join("clipferry.json")).unwrap();
        let d = tempfile::tempdir().unwrap();
        let ctx = egui::Context::default();
        let mut started = None;
        let before = blocked(open_with(broken.path(), &test_vault));
        let mut window = Window::new(&ctx, before, &mut started);
        end_load(&mut window, Load::Unlock, open_with(d.path(), &test_vault));

        window.proceed(&ctx, true, None);
        // ウィンドウが閉じるまでの間に、もう一度描かれる
        window.proceed(&ctx, false, None);

        assert!(started.is_none());
    }

    #[test]
    fn 読み込みのスレッドが異常終了しても理由を出してもう一度試せる() {
        let d = tempfile::tempdir().unwrap();
        save_config(d.path());
        let path = d.path().join("clipferry.json");
        let aside = d.path().join("退避した設定");
        std::fs::rename(&path, &aside).unwrap();
        // 設定ファイルのパスにフォルダーを置くと、どの OS でも読み込みに失敗して待つ状態になる
        std::fs::create_dir(&path).unwrap();
        let before = blocked(open_with(d.path(), &test_vault));
        let (tx, done) = channel();

        let results = spawn_load(
            before,
            |_| panic!("テストで起こした異常終了"),
            move || tx.send(()).unwrap(),
        );

        done.recv_timeout(Duration::from_secs(20))
            .expect("異常終了しても画面に知らせる");
        let after = blocked(results.try_recv().expect("知らせたときには結果がある"));
        assert!(
            after.message().contains("設定を読み込む処理が中断しました"),
            "{}",
            after.message()
        );
        assert!(!after.can_reset(), "作り直させない");
        std::fs::remove_dir(&path).unwrap();
        std::fs::rename(&aside, &path).unwrap();
        assert_eq!(ready(after.retry(&test_vault)).secret, Some(KEY));
    }
}
