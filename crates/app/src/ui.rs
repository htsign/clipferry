//! ウィンドウ。開いている間だけ存在する

use crate::app::{App, files_label, preview};
use crate::config::{Theme, UiSettings};
use crate::licenses::{self, License};
use crate::platform::{self, SetClip};
use crate::settings_file;
use clipferry_core::engine::lock;
use clipferry_core::settings::HISTORY_MAX;
use clipferry_core::{
    Entry, Id, Kind, LanStatus, Pairing, RelayStatus, Settings, Snapshot, now_ms,
};
use eframe::egui::{
    self, Align, Align2, Color32, CornerRadius, FontId, Key, Layout, RichText, Sense, Stroke,
    TextureHandle, Vec2, vec2,
};
use std::collections::{HashMap, HashSet};
use std::io::Write;
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::sync::{Arc, OnceLock};

const ICON: &[u8] = include_bytes!("../../../assets/icon-256.png");
const THUMB: u32 = 240;

/// どのウィンドウにも共通する、題名とアイコン
pub(crate) fn viewport() -> egui::ViewportBuilder {
    let icon = eframe::icon_data::from_png_bytes(ICON).expect("同梱のアイコン");
    egui::ViewportBuilder::default()
        .with_title("clipferry")
        .with_app_id("clipferry")
        .with_icon(icon)
}

/// 作ったばかりのウィンドウにアイコンを付けて前面に出し、ハンドルを返す。Windows 以外では None
pub(crate) fn adopt_window(cc: &eframe::CreationContext) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    let Ok(RawWindowHandle::Win32(h)) = cc.window_handle().map(|h| h.as_raw()) else {
        return None;
    };
    platform::adopt_window(h.hwnd.get());
    Some(h.hwnd.get())
}

pub fn run(app: &Arc<App>) -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: viewport()
            .with_inner_size([440.0, 620.0])
            .with_min_inner_size([360.0, 420.0]),
        centered: true,
        ..Default::default()
    };
    let app = app.clone();
    eframe::run_native(
        "clipferry",
        options,
        Box::new(move |cc| {
            let hwnd = adopt_window(cc);
            let window = Window::new(app.clone(), &cc.egui_ctx, hwnd);
            app.refresh_vault_in_background();
            Ok(Box::new(window))
        }),
    )
}

#[derive(Clone, Copy, PartialEq)]
enum Tab {
    History,
    Devices,
    Settings,
}

#[derive(Clone, PartialEq)]
struct Draft {
    settings: Settings,
    ui: UiSettings,
    secret: Option<[u8; 32]>,
    relay_key: String,
    peers: String,
}

impl Draft {
    fn read(app: &App) -> Self {
        let c = lock(&app.config);
        let mut settings = c.settings.clone();
        settings.relay_seq = 0;
        Self {
            peers: settings.lan_peers.join("\n"),
            settings,
            ui: c.ui.clone(),
            secret: c.secret,
            relay_key: c.relay_key.clone(),
        }
    }

    /// 確認が要る変化の一覧が `confirmed` と違えば、何も変えずにその一覧を返す
    /// `history_len` は今の履歴の件数、`persisted` は履歴をディスクに記録しているか
    fn import(
        &mut self,
        text: &str,
        confirmed: &[String],
        history_len: usize,
        persisted: bool,
    ) -> Result<Option<Vec<String>>, String> {
        let mut next = self.clone();
        settings_file::import(text, &mut next.settings, &mut next.ui)?;
        // normalize は peers から lan_peers を作り直す
        next.peers = next.settings.lan_peers.join("\n");
        let mut changes = settings_file::relay_change(&self.settings, &next.settings);
        // 履歴を記録する設定でも実際には記録していないことがあり、そのときはディスクから消える履歴が無い
        let current = Settings {
            history_persist: persisted,
            ..self.settings.clone()
        };
        changes.extend(settings_file::lost_history(
            &current,
            &next.settings,
            history_len,
        ));
        // 保留中に画面で設定を変えると一覧が変わるので、その場合は確認し直す
        if !changes.is_empty() && changes != confirmed {
            return Ok(Some(changes));
        }
        *self = next;
        Ok(None)
    }

    /// 入力中の値を、反映する形に直す
    fn normalize(&mut self) {
        self.settings.lan_peers = self
            .peers
            .lines()
            .map(|l| l.trim().to_owned())
            .filter(|l| !l.is_empty())
            .collect();
        self.settings.normalize();
    }

    fn pairing(&self) -> Option<Pairing> {
        let on = self.settings.relay_enabled;
        self.secret.map(|secret| Pairing {
            secret,
            relay_url: if on {
                self.settings.relay_url.trim().to_owned()
            } else {
                String::new()
            },
            relay_key: if on {
                self.relay_key.trim().to_owned()
            } else {
                String::new()
            },
        })
    }
}

type Decoded = (Id, Option<egui::ColorImage>);

enum FileOutcome {
    Exported,
    /// インポートするファイルの中身
    Read(String),
}

/// 取り消されたら `Ok(None)`
type FileResult = Result<Option<FileOutcome>, String>;

fn export_to_file(owner: Option<isize>, text: &str) -> FileResult {
    let path = platform::save_file_dialog(owner, "clipferry-settings.json")
        .map_err(|e| format!("保存先を選べません: {e}"))?;
    let Some(path) = path else { return Ok(None) };
    settings_file::replace_file(&path, |f| f.write_all(text.as_bytes()))
        .map_err(|e| format!("ファイルに書き込めません: {e}"))?;
    Ok(Some(FileOutcome::Exported))
}

fn read_from_file(owner: Option<isize>) -> FileResult {
    let path =
        platform::open_file_dialog(owner).map_err(|e| format!("ファイルを選べません: {e}"))?;
    let Some(path) = path else { return Ok(None) };
    let text = std::fs::read_to_string(path).map_err(|e| format!("ファイルを読めません: {e}"))?;
    Ok(Some(FileOutcome::Read(text)))
}

struct Window {
    app: Arc<App>,
    /// このウィンドウのハンドル。Windows 以外では None
    hwnd: Option<isize>,
    /// ファイルを選ぶ画面を開いている間は Some
    file_task: Option<Receiver<FileResult>>,
    /// 直前のエクスポートかインポートの結果
    file_result: Option<Result<&'static str, String>>,
    /// 確認を待っているインポートの、ファイルの中身と画面に出した変化の一覧
    pending_import: Option<(String, Vec<String>)>,
    /// 出した確認が見える位置まで、次の描画でスクロールする
    reveal_pending: bool,
    tab: Tab,
    query: String,
    selected: usize,
    scroll: bool,
    draft: Draft,
    applied: Draft,
    join: String,
    join_error: Option<String>,
    qr: Option<(String, TextureHandle)>,
    show_link: bool,
    confirm_reset: bool,
    confirm_clear: bool,
    copied_at: f64,
    autostart: bool,
    /// Some の間は、設定の代わりにライセンスの画面を出す
    licenses: Option<Vec<License>>,
    thumbs: HashMap<Id, Option<TextureHandle>>,
    thumb_asked: HashSet<Id>,
    thumb_tx: Sender<Decoded>,
    thumb_rx: Receiver<Decoded>,
}

pub(crate) struct Palette {
    pub(crate) accent: Color32,
    pub(crate) on_accent: Color32,
    ok: Color32,
    pub(crate) bad: Color32,
    row: Color32,
    row_on: Color32,
}

pub(crate) fn palette(ui: &egui::Ui) -> Palette {
    if ui.visuals().dark_mode {
        Palette {
            accent: Color32::from_rgb(0x4c, 0xc3, 0xb4),
            on_accent: Color32::from_rgb(0x06, 0x25, 0x2b),
            ok: Color32::from_rgb(0x5f, 0xd0, 0x8f),
            bad: Color32::from_rgb(0xff, 0x8f, 0x84),
            row: Color32::from_rgb(0x24, 0x2b, 0x2e),
            row_on: Color32::from_rgb(0x25, 0x45, 0x48),
        }
    } else {
        Palette {
            accent: Color32::from_rgb(0x0d, 0x74, 0x7c),
            on_accent: Color32::WHITE,
            ok: Color32::from_rgb(0x1c, 0x7c, 0x45),
            bad: Color32::from_rgb(0xb4, 0x2d, 0x22),
            row: Color32::WHITE,
            row_on: Color32::from_rgb(0xd5, 0xec, 0xea),
        }
    }
}

/// 日本語と絵文字のフォント。数 MB あるので、開き直すたびに読まないよう保持する
fn font_data() -> [Option<&'static [u8]>; 2] {
    static F: OnceLock<[Option<Vec<u8>>; 2]> = OnceLock::new();
    let f = F.get_or_init(|| {
        let read = |l: &[&str]| l.iter().find_map(|p| std::fs::read(p).ok());
        let mut jp = read(platform::FONTS);
        if let Some(b) = &mut jp {
            crate::font::center_lines(b);
        }
        [jp, read(platform::EMOJI_FONTS)]
    });
    f.each_ref().map(|x| x.as_deref())
}

pub(crate) fn style(ctx: &egui::Context) {
    let [jp, emoji] = font_data();
    let mut f = egui::FontDefinitions::default();
    for (name, data) in [("jp", jp), ("emoji", emoji)] {
        let Some(d) = data else { continue };
        f.font_data
            .insert(name.into(), Arc::new(egui::FontData::from_static(d)));
        for fam in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
            // 等幅では、英数字に元の等幅フォントを使う
            let at = usize::from(fam == egui::FontFamily::Monospace);
            let list = f.families.entry(fam).or_default();
            let at = if name == "jp" { at } else { list.len() };
            list.insert(at, name.into());
        }
    }
    ctx.set_fonts(f);
    ctx.style_mut_of(egui::Theme::Light, |s| {
        s.visuals.panel_fill = Color32::from_rgb(0xf1, 0xf5, 0xf5);
        s.visuals.extreme_bg_color = Color32::from_rgb(0xe9, 0xf0, 0xf0);
        s.visuals.override_text_color = Some(Color32::from_rgb(0x1a, 0x26, 0x29));
        s.visuals.weak_text_color = Some(Color32::from_rgb(0x55, 0x66, 0x6a));
        s.visuals.selection.bg_fill = Color32::from_rgb(0xa9, 0xd9, 0xd5);
        s.visuals.selection.stroke.color = Color32::from_rgb(0x08, 0x4a, 0x50);
        s.visuals.widgets.inactive.bg_stroke =
            Stroke::new(1.0, Color32::from_rgb(0xb4, 0xc4, 0xc5));
    });
    ctx.style_mut_of(egui::Theme::Dark, |s| {
        s.visuals.panel_fill = Color32::from_rgb(0x18, 0x1d, 0x1f);
        s.visuals.extreme_bg_color = Color32::from_rgb(0x15, 0x1a, 0x1c);
        s.visuals.override_text_color = Some(Color32::from_rgb(0xe6, 0xee, 0xee));
        s.visuals.weak_text_color = Some(Color32::from_rgb(0x9d, 0xad, 0xb0));
        s.visuals.selection.bg_fill = Color32::from_rgb(0x1e, 0x60, 0x62);
        s.visuals.selection.stroke.color = Color32::from_rgb(0xd8, 0xf5, 0xf1);
        s.visuals.widgets.inactive.bg_stroke =
            Stroke::new(1.0, Color32::from_rgb(0x4a, 0x58, 0x5b));
    });
    ctx.all_styles_mut(|s| {
        use egui::TextStyle::*;
        s.text_styles = [
            (Heading, FontId::proportional(17.0)),
            (Body, FontId::proportional(14.0)),
            (Button, FontId::proportional(14.0)),
            (Monospace, FontId::monospace(13.0)),
            (Small, FontId::proportional(12.0)),
        ]
        .into();
        s.spacing.item_spacing = vec2(8.0, 7.0);
        s.spacing.button_padding = vec2(10.0, 5.0);
        s.spacing.interact_size.y = 26.0;
        let r = CornerRadius::same(6);
        for w in [
            &mut s.visuals.widgets.inactive,
            &mut s.visuals.widgets.hovered,
            &mut s.visuals.widgets.active,
            &mut s.visuals.widgets.open,
            &mut s.visuals.widgets.noninteractive,
        ] {
            w.corner_radius = r;
        }
    });
}

fn set_theme(ctx: &egui::Context, t: Theme) {
    ctx.set_theme(match t {
        Theme::System => egui::ThemePreference::System,
        Theme::Light => egui::ThemePreference::Light,
        Theme::Dark => egui::ThemePreference::Dark,
    });
}

impl Window {
    fn new(app: Arc<App>, ctx: &egui::Context, hwnd: Option<isize>) -> Self {
        style(ctx);
        let draft = Draft::read(&app);
        set_theme(ctx, draft.ui.theme);
        *lock(&app.ctx) = Some(ctx.clone());
        let (thumb_tx, thumb_rx) = channel();
        Self {
            tab: if draft.secret.is_none() {
                Tab::Devices
            } else {
                Tab::History
            },
            app,
            hwnd,
            file_task: None,
            file_result: None,
            pending_import: None,
            reveal_pending: false,
            query: String::new(),
            selected: 0,
            scroll: false,
            applied: draft.clone(),
            draft,
            join: String::new(),
            join_error: None,
            qr: None,
            show_link: false,
            confirm_reset: false,
            confirm_clear: false,
            copied_at: -10.0,
            autostart: platform::autostart(),
            licenses: None,
            thumbs: HashMap::new(),
            thumb_asked: HashSet::new(),
            thumb_tx,
            thumb_rx,
        }
    }

    /// 入力の途中では反映せず、確定してから反映する
    fn sync(&mut self, ctx: &egui::Context, force: bool) {
        let current = Draft::read(&self.app);
        if self.draft == self.applied {
            if current != self.applied {
                self.draft = current.clone();
                self.applied = current;
            }
            return;
        }
        let busy = ctx.memory(|m| m.focused().is_some()) || ctx.input(|i| i.pointer.any_down());
        if busy && !force {
            return;
        }
        self.draft.normalize();
        let d = &self.draft;
        self.app.update(
            d.settings.clone(),
            d.ui.clone(),
            d.secret,
            d.relay_key.trim().to_owned(),
        );
        set_theme(ctx, d.ui.theme);
        self.draft = Draft::read(&self.app);
        self.applied = self.draft.clone();
    }

    /// ファイルを選ぶ画面を別のスレッドで開く。描画中に開くと、ウィンドウのメッセージ処理が再入する
    fn start_file_task(&mut self, ctx: &egui::Context, export: bool) {
        self.sync(ctx, true);
        self.file_result = None;
        self.pending_import = None;
        let text = export.then(|| settings_file::export(&self.draft.settings, &self.draft.ui));
        let (tx, rx) = channel();
        let (ctx, hwnd) = (ctx.clone(), self.hwnd);
        std::thread::spawn(move || {
            let result = match text {
                Some(text) => export_to_file(hwnd, &text),
                None => read_from_file(hwnd),
            };
            let _ = tx.send(result);
            ctx.request_repaint();
        });
        self.file_task = Some(rx);
    }

    fn finish_file_task(&mut self, ctx: &egui::Context) {
        let Some(rx) = &self.file_task else { return };
        let result = match rx.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => Err("ファイルを扱う処理が中断しました".into()),
        };
        self.file_task = None;
        self.file_result = match result {
            Ok(None) => None,
            Ok(Some(FileOutcome::Exported)) => Some(Ok("エクスポートしました")),
            Ok(Some(FileOutcome::Read(text))) => self.import(ctx, text, &[]),
            Err(e) => Some(Err(e)),
        };
    }

    /// 確認が要る変化があり、その一覧が `confirmed` と違えば、取り込まずに保留して `None` を返す
    fn import(
        &mut self,
        ctx: &egui::Context,
        text: String,
        confirmed: &[String],
    ) -> Option<Result<&'static str, String>> {
        // 開いている間の変更（トレイの一時停止など）を、古い値で上書きしないようにする
        self.sync(ctx, true);
        let history_len = self.app.engine().snapshot().entries.len();
        let persisted = lock(&self.app.config).engine_settings().history_persist;
        match self.draft.import(&text, confirmed, history_len, persisted) {
            Err(e) => Some(Err(e)),
            Ok(Some(changes)) => {
                self.pending_import = Some((text, changes));
                self.reveal_pending = true;
                None
            }
            Ok(None) => {
                self.sync(ctx, true);
                Some(Ok("インポートしました"))
            }
        }
    }

    fn pick(&mut self, ctx: &egui::Context, id: Id) {
        self.app.pick(id);
        self.selected = 0;
        self.scroll = true;
        if self.draft.ui.close_on_pick {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
    }
}

impl eframe::App for Window {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let snap = self.app.engine().snapshot();
        let p = palette(ui);
        while let Ok((id, img)) = self.thumb_rx.try_recv() {
            let t = img
                .map(|i| ctx.load_texture(format!("thumb-{id}"), i, egui::TextureOptions::LINEAR));
            self.thumbs.insert(id, t);
        }
        self.thumbs
            .retain(|id, _| snap.entries.iter().any(|e| e.id() == *id));
        self.finish_file_task(&ctx);

        let side = egui::Frame::new()
            .fill(ui.visuals().panel_fill)
            .inner_margin(egui::Margin::symmetric(14, 10));
        egui::Panel::top("tabs")
            .frame(side)
            .show_separator_line(false)
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (t, name) in [
                        (Tab::History, "履歴"),
                        (Tab::Devices, "端末"),
                        (Tab::Settings, "設定"),
                    ] {
                        let on = self.tab == t;
                        let text = RichText::new(name).size(15.0).color(if on {
                            p.on_accent
                        } else {
                            ui.visuals().text_color()
                        });
                        let b = egui::Button::new(text)
                            .fill(if on { p.accent } else { Color32::TRANSPARENT })
                            .stroke(Stroke::NONE);
                        if ui.add(b).clicked() {
                            self.tab = t;
                            self.licenses = None;
                        }
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        self.status(ui, &snap, &p)
                    });
                });
            });
        egui::CentralPanel::default().frame(side).show(ui, |ui| {
            let warning = lock(&self.app.warning).clone();
            if let Some(w) = warning {
                note(ui, &w, p.bad);
                if ui.button("閉じる").clicked() {
                    *lock(&self.app.warning) = None;
                }
                ui.add_space(6.0);
            }
            match self.tab {
                Tab::History => self.history(ui, &snap, &p),
                Tab::Devices => scroll(ui, |ui| self.devices(ui, &snap, &p)),
                Tab::Settings => match &self.licenses {
                    Some(list) => {
                        if license_screen(ui, list) {
                            self.licenses = None;
                        }
                    }
                    None => scroll(ui, |ui| self.settings(ui, &snap, &p)),
                },
            }
        });
        self.sync(&ctx, false);
        // 「3 分前」などの表示を進める
        ctx.request_repaint_after(std::time::Duration::from_secs(20));
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        let ctx = lock(&self.app.ctx).take();
        if let Some(c) = ctx {
            self.sync(&c, true);
        }
    }
}

pub(crate) fn scroll(ui: &mut egui::Ui, f: impl FnOnce(&mut egui::Ui)) {
    egui::ScrollArea::vertical()
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // スクロールバーと重ならないようにする
            ui.set_max_width(ui.available_width() - 10.0);
            f(ui);
        });
}

pub(crate) fn note(ui: &mut egui::Ui, text: &str, color: Color32) {
    ui.label(RichText::new(text).size(13.0).color(color));
}

fn weak(ui: &mut egui::Ui, text: &str) {
    ui.label(RichText::new(text).small().weak());
}

pub(crate) fn section(ui: &mut egui::Ui, title: &str, p: &Palette, f: impl FnOnce(&mut egui::Ui)) {
    ui.label(RichText::new(title).heading());
    egui::Frame::new()
        .fill(p.row)
        .corner_radius(8)
        .inner_margin(12)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            f(ui);
        });
    ui.add_space(12.0);
}

fn ago(ts: i64) -> String {
    match (now_ms() - ts) / 1000 {
        ..60 => "たった今".into(),
        s @ 60..3600 => format!("{} 分前", s / 60),
        s @ 3600..86400 => format!("{} 時間前", s / 3600),
        s => format!("{} 日前", s / 86400),
    }
}

fn size(n: u64) -> String {
    match n {
        0..1024 => format!("{n} B"),
        1024..1_048_576 => format!("{:.0} KB", n as f64 / 1024.0),
        _ => format!("{:.1} MB", n as f64 / 1_048_576.0),
    }
}

impl Window {
    fn status(&self, ui: &mut egui::Ui, snap: &Snapshot, p: &Palette) {
        let s = &self.applied.settings;
        let (text, color) = if self.applied.secret.is_none() {
            ("未設定".to_owned(), p.bad)
        } else if !s.send && !s.receive {
            ("一時停止中".to_owned(), p.bad)
        } else if snap.peers.is_empty() {
            ("接続なし".to_owned(), ui.visuals().weak_text_color())
        } else {
            (format!("{} 台と接続中", snap.peers.len()), p.ok)
        };
        ui.label(RichText::new(text).size(13.0).color(color));
        let (r, _) = ui.allocate_exact_size(vec2(8.0, 8.0), Sense::hover());
        ui.painter().circle_filled(r.center(), 4.0, color);
    }

    // ---- 履歴 ----

    fn history(&mut self, ui: &mut egui::Ui, snap: &Snapshot, p: &Palette) {
        let ctx = ui.ctx().clone();
        ui.horizontal(|ui| {
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                if self.confirm_clear {
                    if ui.button("やめる").clicked() {
                        self.confirm_clear = false;
                    }
                    if ui
                        .button(RichText::new("すべて消す").color(p.bad))
                        .clicked()
                    {
                        self.app.engine().clear();
                        self.confirm_clear = false;
                    }
                } else if ui
                    .add_enabled(!snap.entries.is_empty(), egui::Button::new("消去…"))
                    .clicked()
                {
                    self.confirm_clear = true;
                }
                let e = egui::TextEdit::singleline(&mut self.query)
                    .hint_text("検索")
                    .desired_width(f32::INFINITY);
                let r = ui.add(e);
                if r.changed() {
                    self.selected = 0;
                }
                // 開いてすぐ検索と矢印キーが使えるようにする
                if ctx.memory(|m| m.focused().is_none()) && !ctx.input(|i| i.pointer.any_down()) {
                    r.request_focus();
                }
            });
        });
        for t in &snap.transfers {
            let f = if t.total == 0 {
                1.0
            } else {
                t.done as f32 / t.total as f32
            };
            let way = if t.sending { "送信中" } else { "受信中" };
            ui.add(
                egui::ProgressBar::new(f)
                    .fill(p.accent)
                    .desired_height(20.0)
                    .text(
                        RichText::new(format!(
                            "{way}: {}（{} / {}）",
                            preview(&t.label, 24),
                            size(t.done),
                            size(t.total)
                        ))
                        .size(12.0),
                    ),
            );
        }

        let q = self.query.trim().to_lowercase();
        let list: Vec<&Entry> = snap
            .entries
            .iter()
            .filter(|e| q.is_empty() || matches(e, &q))
            .collect();
        if list.is_empty() {
            ui.add_space(60.0);
            ui.vertical_centered(|ui| {
                if snap.entries.is_empty() {
                    ui.label("まだ何もコピーされていません");
                    weak(
                        ui,
                        "この PC か、繋がっている端末でコピーすると、ここに並びます",
                    );
                } else {
                    ui.label("見つかりません");
                }
            });
            return;
        }
        let (up, down, enter, esc) = ctx.input_mut(|i| {
            (
                i.consume_key(egui::Modifiers::NONE, Key::ArrowUp),
                i.consume_key(egui::Modifiers::NONE, Key::ArrowDown),
                i.key_pressed(Key::Enter),
                i.key_pressed(Key::Escape),
            )
        });
        self.selected = self.selected.min(list.len() - 1);
        if up || down {
            self.selected = if up {
                self.selected.saturating_sub(1)
            } else {
                (self.selected + 1).min(list.len() - 1)
            };
            self.scroll = true;
        }
        if esc {
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
        }
        let mut chosen = enter.then(|| list[self.selected].id());
        let mut removed = None;
        egui::ScrollArea::vertical()
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 5.0;
                ui.set_max_width(ui.available_width() - 10.0);
                for (i, e) in list.iter().enumerate() {
                    let on = i == self.selected;
                    let (r, del) = self.row(ui, e, on, p);
                    if on && self.scroll {
                        r.scroll_to_me(None);
                        self.scroll = false;
                    }
                    if del {
                        removed = Some(e.id());
                    } else if r.clicked() {
                        chosen = Some(e.id());
                    }
                }
            });
        if let Some(id) = removed {
            self.app.engine().remove(id);
        } else if let Some(id) = chosen {
            self.pick(&ctx, id);
        }
    }

    fn row(
        &mut self,
        ui: &mut egui::Ui,
        e: &Entry,
        on: bool,
        p: &Palette,
    ) -> (egui::Response, bool) {
        let h = &e.clip.header;
        let image = h.kind == Kind::Image;
        let height = if image { 84.0 } else { 58.0 };
        let (rect, resp) =
            ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
        if !ui.is_rect_visible(rect) {
            return (resp, false);
        }
        let hover = resp.contains_pointer();
        let bg = if on || hover { p.row_on } else { p.row };
        ui.painter().rect_filled(rect, 8.0, bg);
        let inner = rect.shrink2(vec2(12.0, 8.0));
        let text = ui.visuals().text_color();
        let mut left = inner.left();

        let title = match h.kind {
            Kind::Text => preview(e.clip.text().unwrap_or_default(), 200),
            Kind::Files => files_label(&e.clip),
            Kind::Image => "画像".to_owned(),
        };
        if image {
            let area = egui::Rect::from_min_size(inner.min, vec2(120.0, inner.height()));
            match self.thumb(ui.ctx(), e) {
                Some(Some(t)) => {
                    let s = t.resolution_vec2();
                    let k = (area.width() / s.x).min(area.height() / s.y).min(1.0);
                    let r = egui::Rect::from_center_size(area.center(), s * k);
                    let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));
                    ui.painter().image(t.id(), r, uv, Color32::WHITE);
                }
                Some(None) => {
                    ui.painter().text(
                        area.center(),
                        Align2::CENTER_CENTER,
                        "表示できません",
                        FontId::proportional(12.0),
                        text,
                    );
                }
                None => {}
            }
            left += 132.0;
        }

        // 削除ボタンは、指している行と選択中の行にだけ出す
        let del_rect = egui::Rect::from_center_size(
            egui::pos2(inner.right() - 8.0, inner.center().y),
            Vec2::splat(26.0),
        );
        let mut deleted = false;
        let mut right = inner.right();
        if on || hover {
            let r = ui
                .interact(del_rect, resp.id.with("del"), Sense::click())
                .on_hover_text("この項目を消す");
            let c = if r.hovered() {
                p.bad
            } else {
                ui.visuals().weak_text_color()
            };
            let d = 4.5;
            let o = del_rect.center();
            for s in [1.0, -1.0] {
                ui.painter().line_segment(
                    [o + vec2(-d, -d * s), o + vec2(d, d * s)],
                    Stroke::new(1.6, c),
                );
            }
            deleted = r.clicked();
            right = del_rect.left() - 4.0;
        }
        let clip = egui::Rect::from_min_max(
            egui::pos2(left, inner.top()),
            egui::pos2(right, inner.bottom()),
        );
        let paint = ui.painter().with_clip_rect(clip.intersect(ui.clip_rect()));
        let line = |s: &str, size: f32, color: Color32| {
            let mut job = egui::text::LayoutJob::simple_singleline(
                s.to_owned(),
                FontId::proportional(size),
                color,
            );
            job.wrap = egui::text::TextWrapping::truncate_at_width(clip.width());
            ui.painter().layout_job(job)
        };
        let main = line(&title, 14.5, text);
        let kind = match h.kind {
            Kind::Text => format!("{} 文字", e.clip.text().unwrap_or_default().chars().count()),
            Kind::Image => size(h.size),
            Kind::Files if h.items.len() > 1 => format!("{} 個 {}", h.items.len(), size(h.size)),
            Kind::Files => size(h.size),
        };
        let meta = line(
            &format!("{} ・ {} ・ {kind}", h.origin_name, ago(h.ts)),
            12.0,
            ui.visuals().weak_text_color(),
        );
        let gap = 3.0;
        let top = inner.center().y - (main.size().y + gap + meta.size().y) / 2.0;
        let y2 = top + main.size().y + gap;
        paint.galley(egui::pos2(left, top), main, text);
        paint.galley(egui::pos2(left, y2), meta, text);
        (resp, deleted)
    }

    /// None は準備中、Some(None) は表示できない画像
    fn thumb(&mut self, ctx: &egui::Context, e: &Entry) -> Option<Option<TextureHandle>> {
        if let Some(t) = self.thumbs.get(&e.id()) {
            return Some(t.clone());
        }
        if self.thumb_asked.insert(e.id()) {
            let (clip, tx, ctx, id) = (e.clip.clone(), self.thumb_tx.clone(), ctx.clone(), e.id());
            std::thread::spawn(move || {
                let img = clip
                    .bytes()
                    .and_then(|b| crate::dib::decode(b).ok())
                    .map(|i| {
                        let k = (THUMB as f32 / i.width().max(i.height()) as f32).min(1.0);
                        let (w, h) = (
                            (i.width() as f32 * k) as u32,
                            (i.height() as f32 * k) as u32,
                        );
                        let s = image::imageops::thumbnail(&i, w.max(1), h.max(1));
                        egui::ColorImage::from_rgba_unmultiplied(
                            [s.width() as usize, s.height() as usize],
                            s.as_raw(),
                        )
                    });
                let _ = tx.send((id, img));
                ctx.request_repaint();
            });
        }
        None
    }

    // ---- 端末 ----

    fn devices(&mut self, ui: &mut egui::Ui, snap: &Snapshot, p: &Palette) {
        let Some(pairing) = self.draft.pairing() else {
            section(ui, "最初の端末として使う", p, |ui| {
                ui.label("この PC でペアリングキーを作ります。他の端末は、次に表示されるリンクか QR コードで参加します。");
                let b = egui::Button::new(RichText::new("キーを作る").color(p.on_accent))
                    .fill(p.accent);
                if ui.add(b).clicked() {
                    self.draft.secret = Some(Pairing::generate().secret);
                }
            });
            section(ui, "他の端末に参加する", p, |ui| {
                self.join_form(ui, p)
            });
            return;
        };

        section(ui, "繋がっている端末", p, |ui| {
            if snap.peers.is_empty() {
                ui.label("まだどの端末とも繋がっていません");
                weak(
                    ui,
                    "同じネットワークの端末は自動で見つかります。30 秒ほどかかることがあります",
                );
            }
            for d in &snap.peers {
                ui.horizontal(|ui| {
                    ui.label(RichText::new(&d.name).strong());
                    let os = match d.platform.as_str() {
                        "windows" => "Windows",
                        "android" => "Android",
                        o => o,
                    };
                    let way = d
                        .lan
                        .as_ref()
                        .map_or_else(|| "WAN".into(), |a| format!("LAN（{}）", host(a)));
                    weak(ui, &format!("{os} ・ {way}"));
                });
            }
        });

        section(ui, "端末を追加", p, |ui| {
            let link = pairing.to_link();
            ui.label("追加したい端末で、このリンクを貼り付けるか QR コードを読み取ります。");
            ui.horizontal(|ui| {
                let now = ui.input(|i| i.time);
                let done = now - self.copied_at < 2.0;
                if ui
                    .button(if done {
                        "コピーしました"
                    } else {
                        "リンクをコピー"
                    })
                    .clicked()
                {
                    platform::set_clipboard(SetClip::Secret(link.clone()));
                    self.copied_at = now;
                    ui.ctx()
                        .request_repaint_after(std::time::Duration::from_secs(2));
                }
                if ui
                    .button(if self.show_link {
                        "QR コードを隠す"
                    } else {
                        "QR コードを表示"
                    })
                    .clicked()
                {
                    self.show_link = !self.show_link;
                }
            });
            if self.show_link {
                if self.qr.as_ref().is_none_or(|(l, _)| *l != link) {
                    self.qr = qr(&link).map(|i| {
                        (
                            link.clone(),
                            ui.ctx()
                                .load_texture("qr", i, egui::TextureOptions::NEAREST),
                        )
                    });
                }
                if let Some((_, t)) = &self.qr {
                    let side = ui.available_width().min(260.0);
                    ui.vertical_centered(|ui| {
                        ui.add(egui::Image::new((t.id(), Vec2::splat(side))))
                    });
                }
            }
            weak(
                ui,
                "リンクと QR コードには鍵が入っています。自分の端末以外には渡さないでください。リンクは履歴に残らず、共有もされません",
            );
        });

        section(ui, "他の端末のグループに移る", p, |ui| {
            self.join_form(ui, p);
            ui.separator();
            if self.confirm_reset {
                note(
                    ui,
                    "キーを作り直すと、いまの端末とは繋がらなくなります。続けますか？",
                    p.bad,
                );
                ui.horizontal(|ui| {
                    if ui.button(RichText::new("作り直す").color(p.bad)).clicked() {
                        self.draft.secret = Some(Pairing::generate().secret);
                        self.confirm_reset = false;
                    }
                    if ui.button("やめる").clicked() {
                        self.confirm_reset = false;
                    }
                });
            } else if ui.button("ペアリングキーを作り直す…").clicked() {
                self.confirm_reset = true;
            }
            weak(
                ui,
                "端末をなくしたときは、キーを作り直して残りの端末を登録し直してください",
            );
        });
    }

    fn join_form(&mut self, ui: &mut egui::Ui, p: &Palette) {
        ui.label("他の端末でコピーしたリンクを貼り付けます。");
        ui.add(
            egui::TextEdit::singleline(&mut self.join)
                .hint_text("clipferry://pair?…")
                .desired_width(f32::INFINITY),
        );
        if ui
            .add_enabled(!self.join.trim().is_empty(), egui::Button::new("参加する"))
            .clicked()
        {
            match Pairing::from_link(&self.join) {
                Ok(x) => {
                    self.draft.secret = Some(x.secret);
                    if !x.relay_url.is_empty() {
                        self.draft.settings.relay_enabled = true;
                        self.draft.settings.relay_url = x.relay_url;
                        self.draft.relay_key = x.relay_key;
                    }
                    self.join.clear();
                    self.join_error = None;
                }
                Err(e) => self.join_error = Some(e.into()),
            }
        }
        if let Some(e) = &self.join_error {
            note(ui, e, p.bad);
        }
    }

    // ---- 設定 ----

    fn settings(&mut self, ui: &mut egui::Ui, snap: &Snapshot, p: &Palette) {
        let hotkey_error = lock(&self.app.hotkey_error).clone();
        let vault_error = lock(&self.app.vault_error).clone();
        let (unsaved, prompt_button) = {
            let c = lock(&self.app.config);
            (c.unsaved_notice(), c.prompt_button())
        };
        let unsaved = unsaved.map(|text| vault_error.unwrap_or(text));
        let prompting = self.app.prompting();
        let d = &mut self.draft;
        if let Some(text) = &unsaved {
            section(ui, "キーの保管", p, |ui| {
                note(ui, text, p.bad);
                if let Some(label) = prompt_button
                    && ui
                        .add_enabled(!prompting, egui::Button::new(label))
                        .clicked()
                {
                    self.app.prompt_vault_in_background();
                    ui.ctx().request_repaint();
                }
                if prompting {
                    weak(
                        ui,
                        "キーの保管先の返事を待っています。保管先の画面が出たら、そこで応じてください",
                    );
                }
            });
        }
        section(ui, "履歴", p, |ui| {
            ui.horizontal(|ui| {
                ui.label("保持する件数");
                ui.add(egui::Slider::new(
                    &mut d.settings.history_limit,
                    1..=HISTORY_MAX,
                ));
            });
            // 片方だけを無効にすると、もう片方を押した後に元の選択へ戻せない
            ui.add_enabled_ui(unsaved.is_none(), |ui| {
                ui.radio_value(
                    &mut d.settings.history_persist,
                    false,
                    "メモリにだけ保持する",
                );
            });
            weak(ui, "終了すると消えます。受信したファイルも消します");
            ui.add_enabled_ui(unsaved.is_none(), |ui| {
                ui.radio_value(
                    &mut d.settings.history_persist,
                    true,
                    "ディスクにも記録し、再起動後に復元する",
                );
            });
            weak(
                ui,
                if unsaved.is_none() {
                    "履歴は暗号化し、この PC のこのユーザーだけが読めるようにします。受信したファイルは、そのままの形で保存します"
                } else {
                    "キーを保管できないため選べません。今は履歴をメモリにだけ保持します"
                },
            );
            ui.checkbox(&mut d.ui.close_on_pick, "項目を選んだらウィンドウを閉じる");
        });
        section(ui, "共有", p, |ui| {
            ui.checkbox(&mut d.settings.send, "この PC でコピーした内容を送る");
            ui.checkbox(&mut d.settings.receive, "他の端末の内容を受け取る");
            ui.horizontal(|ui| {
                ui.label("種類");
                ui.checkbox(&mut d.settings.share_text, "テキスト");
                ui.checkbox(&mut d.settings.share_images, "画像");
                ui.checkbox(&mut d.settings.share_files, "ファイル");
            });
            ui.horizontal(|ui| {
                ui.label("1 回の上限");
                ui.add(
                    egui::DragValue::new(&mut d.settings.max_mb)
                        .range(1..=2048)
                        .suffix(" MB"),
                );
                ui.label("WAN では");
                ui.add(
                    egui::DragValue::new(&mut d.settings.relay_max_mb)
                        .range(1..=100)
                        .suffix(" MB"),
                );
            });
            ui.checkbox(
                &mut d.ui.respect_exclusion,
                "パスワードなど、記録しない指定のあるコピーを無視する",
            );
            ui.checkbox(&mut d.ui.notify, "受信したら通知を出す");
        });
        section(ui, "LAN", p, |ui| {
            ui.checkbox(
                &mut d.settings.lan_enabled,
                "同じネットワークの端末と直接繋ぐ",
            );
            match &snap.lan {
                LanStatus::Error(e) => note(ui, e, p.bad),
                LanStatus::Listening(n) => {
                    weak(ui, &format!("ポート {n}（TCP と UDP）で待ち受け中"))
                }
                LanStatus::Off => {}
            }
            if platform::HAS_FIREWALL && d.settings.lan_enabled {
                if ui.button("Windows ファイアウォールで許可…").clicked() {
                    platform::allow_firewall();
                }
                weak(
                    ui,
                    "LAN で繋がらないときに使います。管理者の確認が出ます。対象はプライベートとドメインのネットワークだけです",
                );
            }
            ui.add_enabled_ui(d.settings.lan_enabled, |ui| {
                ui.horizontal(|ui| {
                    ui.label("ポート");
                    ui.add(egui::DragValue::new(&mut d.settings.lan_port).range(1024..=65535));
                    weak(ui, "全端末で同じ値にします");
                });
                ui.label("自動で見つからない相手（1 行に 1 つ）");
                ui.add(
                    egui::TextEdit::multiline(&mut d.peers)
                        .hint_text("192.168.10.5 または 名前:ポート")
                        .desired_rows(2)
                        .desired_width(f32::INFINITY),
                );
            });
        });
        section(ui, "WAN（Cloudflare Workers）", p, |ui| {
            ui.checkbox(&mut d.settings.relay_enabled, "中継を使って外からも繋ぐ");
            match &snap.relay {
                RelayStatus::Off => {}
                RelayStatus::Connecting => weak(ui, "接続しています…"),
                RelayStatus::Connected => note(ui, "接続中", p.ok),
                RelayStatus::Error(e) => note(ui, e, p.bad),
            }
            ui.add_enabled_ui(d.settings.relay_enabled, |ui| {
                ui.label("中継の URL");
                ui.add(
                    egui::TextEdit::singleline(&mut d.settings.relay_url)
                        .hint_text("https://clipferry-relay.….workers.dev")
                        .desired_width(f32::INFINITY),
                );
                ui.label("アクセスキー");
                ui.add(
                    egui::TextEdit::singleline(&mut d.relay_key)
                        .password(true)
                        .desired_width(f32::INFINITY),
                );
                ui.checkbox(
                    &mut d.settings.relay_deposit,
                    "相手が切断中なら、中継に預けて後で届ける",
                );
                weak(
                    ui,
                    "暗号化したまま最大 24 時間、最新 20 件まで。256 KB 以下の内容が対象です",
                );
            });
            weak(
                ui,
                "中継は deploy-relay.cmd で用意できます。内容は端末側で暗号化するので、中継では読めません",
            );
        });
        section(ui, "この PC", p, |ui| {
            ui.horizontal(|ui| {
                ui.label("端末の名前");
                ui.add(
                    egui::TextEdit::singleline(&mut d.settings.device_name)
                        .desired_width(f32::INFINITY),
                );
            });
            if ui
                .checkbox(&mut self.autostart, "Windows の起動時に常駐を始める")
                .changed()
            {
                if let Err(e) = platform::set_autostart(self.autostart) {
                    self.app
                        .engine()
                        .log(format!("自動起動を変更できません: {e}"));
                }
                self.autostart = platform::autostart();
            }
            ui.horizontal(|ui| {
                let k = &mut d.ui.hotkey;
                ui.checkbox(&mut k.enabled, "ホットキー");
                ui.add_enabled_ui(k.enabled, |ui| {
                    let before = *k;
                    ui.toggle_value(&mut k.ctrl, "Ctrl");
                    ui.toggle_value(&mut k.alt, "Alt");
                    ui.toggle_value(&mut k.shift, "Shift");
                    ui.toggle_value(&mut k.win, "Win");
                    egui::ComboBox::from_id_salt("key")
                        .width(46.0)
                        .selected_text(k.key.to_string())
                        .show_ui(ui, |ui| {
                            for c in 'A'..='Z' {
                                ui.selectable_value(&mut k.key, c, c.to_string());
                            }
                        });
                    // 修飾キーなしだと、ふだんの文字入力を奪ってしまう
                    if !k.is_valid() {
                        *k = before;
                    }
                });
            });
            if let Some(e) = &hotkey_error {
                note(ui, e, p.bad);
            }
            ui.horizontal(|ui| {
                ui.label("配色");
                for (t, n) in [
                    (Theme::System, "Windows に合わせる"),
                    (Theme::Light, "明るい"),
                    (Theme::Dark, "暗い"),
                ] {
                    ui.selectable_value(&mut d.ui.theme, t, n);
                }
            });
        });
        let mut export = None;
        // 保留中のインポートへの答え。取り込むなら true
        let mut answer = None;
        section(ui, "設定の移行", p, |ui| {
            ui.add_enabled_ui(self.file_task.is_none(), |ui| {
                ui.horizontal(|ui| {
                    if ui.button("エクスポート").clicked() {
                        export = Some(true);
                    }
                    if ui.button("インポート").clicked() {
                        export = Some(false);
                    }
                });
            });
            if let Some((_, changes)) = &self.pending_import {
                let confirm = ui.scope(|ui| {
                    note(ui, "インポートすると、次のように変わります", p.bad);
                    for c in changes {
                        ui.horizontal_top(|ui| {
                            note(ui, "・", p.bad);
                            // 列に分けて、折り返した行と 2 行目以降の字下げを揃える
                            ui.vertical(|ui| {
                                for line in c.lines() {
                                    note(ui, line, p.bad);
                                }
                            });
                        });
                    }
                    ui.horizontal(|ui| {
                        if ui.button(RichText::new("取り込む").color(p.bad)).clicked() {
                            answer = Some(true);
                        }
                        if ui.button("やめる").clicked() {
                            answer = Some(false);
                        }
                    });
                });
                // 毎フレーム行うと、利用者がスクロールできなくなる
                if std::mem::take(&mut self.reveal_pending) {
                    confirm.response.scroll_to_me(None);
                }
            }
            match &self.file_result {
                Some(Ok(message)) => note(ui, message, p.ok),
                Some(Err(e)) => note(ui, e, p.bad),
                None => {}
            }
            weak(
                ui,
                "設定をファイルにして他の PC と揃えます。端末の名前、送る・受け取るの切り替え、記録しない指定のあるコピーを無視する設定、Windows の起動時に常駐を始める設定、ペアリングキー、アクセスキーは含まれません",
            );
        });
        if let Some(answer) = answer
            && let Some((text, changes)) = self.pending_import.take()
            && answer
        {
            let ctx = ui.ctx().clone();
            self.file_result = self.import(&ctx, text, &changes);
        }
        if let Some(export) = export {
            let ctx = ui.ctx().clone();
            self.start_file_task(&ctx, export);
        }
        egui::CollapsingHeader::new("記録").show(ui, |ui| {
            if snap.log.is_empty() {
                weak(ui, "問題は記録されていません");
            }
            for (ts, m) in snap.log.iter().rev().take(50) {
                ui.label(RichText::new(format!("{}: {m}", ago(*ts))).small());
            }
        });
        weak(ui, concat!("clipferry ", env!("CARGO_PKG_VERSION")));
        if ui.button("ライセンス情報を表示").clicked() {
            self.licenses = Some(licenses::embedded());
        }
    }
}

/// 外部ライブラリのライセンスの画面。「戻る」が押されたら true を返す
fn license_screen(ui: &mut egui::Ui, list: &[License]) -> bool {
    let back = ui.button("戻る").clicked();
    ui.label(RichText::new("ライセンス情報").heading());
    if list.is_empty() {
        ui.label("このビルドには、ライセンス一覧が含まれていません");
        return back;
    }
    // 設定の画面とは別のスクロール位置を持つ
    ui.push_id("licenses", |ui| {
        scroll(ui, |ui| {
            for license in list {
                egui::CollapsingHeader::new(&license.name).show(ui, |ui| {
                    for text in &license.texts {
                        ui.label(RichText::new(&text.libraries).strong());
                        weak(ui, &text.body);
                        ui.add_space(8.0);
                    }
                });
            }
        });
    });
    back
}

fn host(addr: &str) -> &str {
    addr.rsplit_once(':').map_or(addr, |(h, _)| h)
}

fn matches(e: &Entry, q: &str) -> bool {
    let h = &e.clip.header;
    h.origin_name.to_lowercase().contains(q)
        || match h.kind {
            Kind::Text => e.clip.text().unwrap_or_default().to_lowercase().contains(q),
            Kind::Files => h.items.iter().any(|i| i.name.to_lowercase().contains(q)),
            Kind::Image => "画像".contains(q),
        }
}

fn qr(s: &str) -> Option<egui::ColorImage> {
    let c = qrcode::QrCode::with_error_correction_level(s, qrcode::EcLevel::M).ok()?;
    let (n, quiet) = (c.width(), 4);
    let side = n + quiet * 2;
    let dark = c.to_colors();
    let px = (0..side * side)
        .map(|i| {
            let (x, y) = (i % side, i / side);
            let inside = (quiet..quiet + n).contains(&x) && (quiet..quiet + n).contains(&y);
            if inside && dark[(y - quiet) * n + x - quiet] == qrcode::Color::Dark {
                Color32::BLACK
            } else {
                Color32::WHITE
            }
        })
        .collect();
    Some(egui::ColorImage::new([side, side], px))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn draft(relay_url: &str) -> Draft {
        Draft {
            settings: Settings {
                relay_url: relay_url.into(),
                ..Settings::default()
            },
            ui: UiSettings::default(),
            secret: None,
            relay_key: String::new(),
            peers: String::new(),
        }
    }

    #[test]
    fn 取り込んだ_lan_の相手は画面の反映を経ても残る() {
        let mut draft = draft("");

        let result = draft.import(
            r#"{"lan_peers": ["192.0.2.1:50001", "pc-b.example.com"]}"#,
            &[],
            0,
            false,
        );
        draft.normalize();

        assert_eq!(result, Ok(None));
        assert_eq!(
            draft.settings.lan_peers,
            ["192.0.2.1:50001", "pc-b.example.com"]
        );
    }

    #[test]
    fn 履歴を消す確認はディスクに記録しているときだけ求める() {
        for (case, persisted, want) in [
            (
                "記録している",
                true,
                Some(vec!["ディスクに記録した履歴を消します".to_owned()]),
            ),
            ("保存できず記録していない", false, None),
        ] {
            let mut draft = draft("");
            draft.settings.history_persist = true;

            let result = draft.import(r#"{"history_persist": false}"#, &[], 1, persisted);

            assert_eq!(result, Ok(want), "{case}");
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn 秘密を保存しない間のインポートは履歴を消す確認を求めない() {
        let d = tempfile::tempdir().unwrap();
        let mut config = crate::config::tests::open_volatile(d.path());
        config.settings.history_persist = true;
        config.settings.lan_enabled = false;
        let (app, _ui_rx) = App::start(config, None).unwrap();
        let content = clipferry_core::clip::Content::Text("履歴".into());
        assert!(app.engine().local_copy(content).unwrap());
        let ctx = egui::Context::default();
        let mut window = Window::new(app, &ctx, None);

        let result = window.import(&ctx, r#"{"history_persist": false}"#.into(), &[]);

        assert_eq!(window.pending_import, None);
        assert_eq!(result, Some(Ok("インポートしました")));
    }

    #[test]
    fn 確認した変化と同じなら取り込む() {
        let text = r#"{"relay_url": "https://other.example.net"}"#;
        let mut draft = draft("https://relay.example.com");
        let confirmed = draft.import(text, &[], 0, false).unwrap().unwrap();

        let result = draft.import(text, &confirmed, 0, false);

        assert_eq!(result, Ok(None));
        assert_eq!(draft.settings.relay_url, "https://other.example.net");
    }

    #[test]
    fn 確認した後に変化の内容が変われば取り込まずに確認し直す() {
        let text = r#"{"relay_url": "https://other.example.net", "notify": true,
            "lan_peers": ["192.0.2.1:50001"], "history_limit": 10}"#;
        let mut draft = draft("https://relay.example.com");
        draft.settings.history_limit = 30;
        let confirmed = draft.import(text, &[], 11, false).unwrap().unwrap();
        draft.settings.relay_url = "https://changed.example.org".into();
        let before = draft.clone();

        let result = draft.import(text, &confirmed, 11, false);

        assert_eq!(
            result,
            Ok(Some(vec![
                "中継の接続先: https://changed.example.org\n\
                 → https://other.example.net\n\
                 アクセスキーも新しい接続先へ送られます"
                    .into(),
                "履歴の上限が 30 件から 10 件になり、古い項目を消します".into(),
            ]))
        );
        assert!(draft == before, "取り込み前の値から変わっている");
    }
}
