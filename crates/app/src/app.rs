//! 画面・トレイ・クリップボード監視・通信を繋ぐ部分

use crate::config::{Config, Forget, Opener, UiSettings, open_unprotected};
use crate::platform::{self, RawClip, SetClip};
use clipferry_core::clip::Content;
use clipferry_core::engine::lock;
use clipferry_core::{Clip, Engine, Event, Id, Kind, Payload, Settings};
use eframe::egui;
use image::ImageResult;
use std::cell::Cell;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, TryLockError};
use std::thread::JoinHandle;

/// メインスレッド（画面）への指示
#[derive(Debug, PartialEq, Clone, Copy)]
pub enum UiCmd {
    Open,
    Quit,
}

/// 作業スレッドへの依頼。画像の変換やファイルの列挙で、他を待たせないようにする
enum Job {
    Copied(RawClip),
    Apply(Arc<Clip>),
    SaveConfig,
}

pub struct App {
    pub config: Mutex<Config>,
    engine: OnceLock<Engine>,
    jobs: Sender<Job>,
    ui_tx: Sender<UiCmd>,
    /// 開いているウィンドウ
    pub ctx: Mutex<Option<egui::Context>>,
    pub hotkey_error: Mutex<Option<String>>,
    /// 秘密の保存を始められなかったときに、`Config::unsaved_notice` の代わりに画面に出す文
    pub vault_error: Mutex<Option<String>>,
    /// 保管先を確かめている間はロックする。同時に 2 回確かめると、保管先に鍵が 2 つできることがある
    refreshing: Mutex<()>,
    /// 利用者にロックの解除か保管先の作成を求めている間は true
    prompting: AtomicBool,
    /// 設定を変えてからエンジンに反映するまでロックする
    /// 別のスレッドが先に読んだ古い設定を、後からエンジンに反映しないようにする
    configuring: Mutex<()>,
    pub warning: Mutex<Option<String>>,
    /// 一時停止する前の (送る, 受け取る)
    before_pause: Mutex<Option<(bool, bool)>>,
}

impl App {
    pub fn start(
        config: Config,
        warning: Option<String>,
    ) -> std::io::Result<(Arc<Self>, Receiver<UiCmd>)> {
        let (ui_tx, ui_rx) = channel();
        let (jobs, job_rx) = channel();
        let (settings, secret, key, data, hkey) = (
            config.engine_settings(),
            config.secret,
            config.relay_key.clone(),
            config.data_dir(),
            config.history_key,
        );
        let app = Arc::new(Self {
            config: Mutex::new(config),
            engine: OnceLock::new(),
            jobs,
            ui_tx,
            ctx: Mutex::default(),
            hotkey_error: Mutex::default(),
            vault_error: Mutex::default(),
            refreshing: Mutex::default(),
            prompting: AtomicBool::default(),
            configuring: Mutex::default(),
            warning: Mutex::new(warning),
            before_pause: Mutex::default(),
        });
        // エンジンはこの App を通じて通知するので、循環しないよう弱参照で持つ
        let weak = Arc::downgrade(&app);
        let engine = Engine::start(settings, secret, key, data, hkey, move |e| {
            if let Some(app) = weak.upgrade() {
                app.on_event(e);
            }
        })?;
        let _ = app.engine.set(engine);
        let weak = Arc::downgrade(&app);
        std::thread::Builder::new()
            .name("clipferry-worker".into())
            .spawn(move || {
                while let Ok(job) = job_rx.recv() {
                    let Some(app) = weak.upgrade() else { return };
                    app.run_job(job);
                }
            })?;
        Ok((app, ui_rx))
    }

    pub fn engine(&self) -> &Engine {
        self.engine.get().expect("start で設定済み")
    }

    fn on_event(&self, e: Event) {
        match e {
            Event::Received { clip, apply } => {
                if lock(&self.config).ui.notify {
                    let h = &clip.header;
                    let what = match h.kind {
                        Kind::Text => preview(clip.text().unwrap_or_default(), 80),
                        Kind::Image => "画像".into(),
                        Kind::Files => files_label(&clip),
                    };
                    platform::notify(&format!("{} から受信", h.origin_name), &what);
                }
                if apply {
                    let _ = self.jobs.send(Job::Apply(clip));
                }
            }
            Event::Changed => {
                self.repaint();
                platform::set_tooltip(self.engine.get().map_or(0, |e| e.peer_count()));
            }
            Event::RelaySeq(n) => {
                lock(&self.config).settings.relay_seq = n;
                let _ = self.jobs.send(Job::SaveConfig);
            }
        }
    }

    pub fn repaint(&self) {
        if let Some(c) = &*lock(&self.ctx) {
            c.request_repaint();
        }
    }

    fn run_job(&self, job: Job) {
        match job {
            Job::Copied(raw) => {
                let content = match raw {
                    RawClip::Text(t) => Content::Text(t),
                    RawClip::Files(f) => Content::Files(f),
                    RawClip::Png(data) => Content::Image {
                        mime: "image/png".into(),
                        data,
                    },
                    #[cfg(windows)]
                    RawClip::Dib(d) => match self.copied_image(crate::dib::to_png(&d)) {
                        Some(c) => c,
                        None => return,
                    },
                    #[cfg(not(windows))]
                    RawClip::Image(b) => match self.copied_image(convert_to_png(&b)) {
                        Some(c) => c,
                        None => return,
                    },
                };
                if let Err(e) = self.engine().local_copy(content) {
                    self.engine()
                        .log(format!("コピーされた内容を読めません: {e}"));
                }
            }
            Job::Apply(clip) => match to_set_clip(&clip) {
                Ok(c) => platform::set_clipboard(c),
                Err(e) => self
                    .engine()
                    .log(format!("クリップボードに入れられません: {e}")),
            },
            Job::SaveConfig => {
                let r = lock(&self.config).save();
                if let Err(e) = r {
                    self.engine().log(format!("設定を保存できません: {e}"));
                }
            }
        }
    }

    /// PNG への変換の結果を履歴の内容にする
    /// 失敗ならログに出して None を返す
    fn copied_image(&self, png: ImageResult<Vec<u8>>) -> Option<Content> {
        match png {
            Ok(data) => Some(Content::Image {
                mime: "image/png".into(),
                data,
            }),
            Err(e) => {
                self.engine()
                    .log(format!("コピーされた画像を読めません: {e}"));
                None
            }
        }
    }

    /// クリップボード監視から呼ばれる
    pub fn copied(&self, raw: RawClip) {
        let _ = self.jobs.send(Job::Copied(raw));
    }

    pub fn respect_exclusion(&self) -> bool {
        lock(&self.config).ui.respect_exclusion
    }

    pub fn open_window(&self) {
        if let Some(c) = &*lock(&self.ctx) {
            c.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            c.send_viewport_cmd(egui::ViewportCommand::Focus);
            c.request_repaint();
        } else {
            let _ = self.ui_tx.send(UiCmd::Open);
        }
    }

    pub fn quit(&self) {
        let _ = self.ui_tx.send(UiCmd::Quit);
        if let Some(c) = &*lock(&self.ctx) {
            c.send_viewport_cmd(egui::ViewportCommand::Close);
            c.request_repaint();
        }
    }

    /// 履歴の項目をクリップボードへ入れ、他の端末にも送る
    pub fn pick(&self, id: Id) {
        if let Some(clip) = self.engine().reuse(id) {
            let _ = self.jobs.send(Job::Apply(clip));
        }
    }

    pub fn update(
        &self,
        settings: Settings,
        ui: UiSettings,
        secret: Option<[u8; 32]>,
        relay_key: String,
    ) {
        let (hotkey_changed, engine_settings);
        let configuring = lock(&self.configuring);
        {
            let mut c = lock(&self.config);
            hotkey_changed = c.ui.hotkey != ui.hotkey;
            let seq = c.settings.relay_seq;
            c.settings = settings;
            c.settings.relay_seq = seq;
            c.ui = ui;
            c.secret = secret;
            c.relay_key = relay_key.clone();
            engine_settings = c.engine_settings();
        }
        self.engine().configure(engine_settings, secret, relay_key);
        drop(configuring);
        if hotkey_changed {
            platform::reload_hotkey();
        }
        let _ = self.jobs.send(Job::SaveConfig);
    }

    /// 秘密を保存しないで動いているなら、保管先の鍵で守れるかを `opener` で確かめ、守れるなら保存を始める
    /// 守れなければ保存しないまま、画面に出す理由だけを新しくする
    ///
    /// 設定を保存できなければ、保存しない状態に戻して Err を返す
    /// そのとき新しく作った鍵があれば、その守り方の記録を `forget` に渡す
    ///
    /// 保管先の応答を待つことがあるので、画面とは別のスレッドから呼ぶ
    /// 他の呼び出しが確かめている間は、何もせずに Ok を返す
    pub fn refresh_vault(&self, opener: &Opener, forget: &Forget) -> std::io::Result<()> {
        let _refreshing = match self.refreshing.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return Ok(()),
        };
        self.start_saving(opener, forget)
    }

    /// `refresh_vault` の本体。`refreshing` をロックしてから呼ぶ
    /// 設定を保存できなければ、画面に出す文を `vault_error` に入れる
    fn start_saving(&self, opener: &Opener, forget: &Forget) -> std::io::Result<()> {
        let record = {
            let c = lock(&self.config);
            if c.saves() {
                return Ok(());
            }
            c.kept_record().cloned()
        };
        // 応答を待つ間に画面が止まらないように、`config` をロックせずに呼ぶ
        let vault = match open_unprotected(record.as_ref(), opener) {
            Ok(vault) => vault,
            Err(_) => return Ok(()),
        };
        // 鍵の削除も保管先の応答を待つので、`config` のロックを外してから行う
        let unused = Cell::new(None);
        let configuring = lock(&self.configuring);
        let (saved, engine_settings, secret, relay_key) = {
            let mut c = lock(&self.config);
            let saved = c.replace_vault(vault, &|record| unused.set(Some(record.clone())));
            (saved, c.engine_settings(), c.secret, c.relay_key.clone())
        };
        self.engine().configure(engine_settings, secret, relay_key);
        drop(configuring);
        if let Some(record) = unused.take() {
            forget(&record);
        }
        if let Err(e) = &saved {
            *lock(&self.vault_error) = Some(format!(
                "キーの保管先は使えますが、設定を保存できなかったためキーを保存していません。終了するとペアリングと履歴は消えます。\n{e}"
            ));
        }
        saved
    }

    /// `refresh_vault` と同じように保存を始める
    /// `opener` には、利用者の返事を待つものを渡す
    /// 他の呼び出しが確かめている間は、終わるのを待つ。その間に保存が始まれば何もしない
    /// `vault_error` の前の文を消し、保存を始められない理由の文があれば入れる
    pub fn prompt_vault(&self, opener: &Opener, forget: &Forget) {
        let _refreshing = self
            .refreshing
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        *lock(&self.vault_error) = None;
        if self.start_saving(opener, forget).is_ok() {
            let failure = lock(&self.config).prompt_failure();
            *lock(&self.vault_error) = failure.map(String::from);
        }
    }

    /// 別のスレッドで `prompt_vault` を行う。前に頼んだ処理が終わっていなければ、何もしない
    pub fn prompt_vault_in_background(self: &Arc<Self>) {
        self.spawn_prompt(|app| {
            app.prompt_vault(&platform::prompting_opener(), &platform::forget);
        });
    }

    /// `prompting` を true にして `prompt` を別のスレッドで実行する
    /// `prompt` が終わるか panic したら、false に戻して描画を頼む
    /// 既に true なら何もせずに None を返す
    fn spawn_prompt(
        self: &Arc<Self>,
        prompt: impl FnOnce(&App) + Send + 'static,
    ) -> Option<JoinHandle<()>> {
        struct Prompting(Arc<App>);
        impl Drop for Prompting {
            fn drop(&mut self) {
                self.0.prompting.store(false, Ordering::SeqCst);
                self.0.repaint();
            }
        }
        if self.prompting.swap(true, Ordering::SeqCst) {
            return None;
        }
        *lock(&self.vault_error) = None;
        let prompting = Prompting(self.clone());
        Some(std::thread::spawn(move || prompt(&prompting.0)))
    }

    /// 利用者にロックの解除か保管先の作成を求めている最中か
    pub fn prompting(&self) -> bool {
        self.prompting.load(Ordering::SeqCst)
    }

    /// 秘密を保存しないで動いているなら、別のスレッドで `refresh_vault` を行い、終わったら描画を頼む
    pub fn refresh_vault_in_background(self: &Arc<Self>) {
        if lock(&self.config).saves() {
            return;
        }
        *lock(&self.vault_error) = None;
        let app = self.clone();
        std::thread::spawn(move || {
            // 失敗は `refresh_vault` が `vault_error` に入れる
            let _ = app.refresh_vault(&platform::opener(), &platform::forget);
            app.repaint();
        });
    }

    pub fn paused(&self) -> bool {
        let c = lock(&self.config);
        !c.settings.send && !c.settings.receive
    }

    pub fn set_paused(&self, paused: bool) {
        let (mut s, ui, secret, key) = {
            let c = lock(&self.config);
            (
                c.settings.clone(),
                c.ui.clone(),
                c.secret,
                c.relay_key.clone(),
            )
        };
        let mut before = lock(&self.before_pause);
        (s.send, s.receive) = if paused {
            *before = Some((s.send, s.receive));
            (false, false)
        } else {
            before.take().unwrap_or((true, true))
        };
        drop(before);
        self.update(s, ui, secret, key);
        self.repaint();
    }
}

#[cfg(not(windows))]
fn convert_to_png(b: &[u8]) -> ImageResult<Vec<u8>> {
    crate::dib::encode_png(&crate::dib::decode(b)?)
}

#[cfg(windows)]
fn set_image(b: &[u8]) -> Result<SetClip, String> {
    let img = crate::dib::decode(b).map_err(|e| e.to_string())?;
    let png = if b.starts_with(b"\x89PNG") {
        b.to_vec()
    } else {
        crate::dib::encode_png(&img).map_err(|e| e.to_string())?
    };
    Ok(SetClip::Image {
        png,
        dib: crate::dib::from_rgba(&img),
    })
}

/// PNG は展開せずに構造だけを確かめ、末尾の余りを落とす
#[cfg(not(windows))]
fn set_image(b: &[u8]) -> Result<SetClip, String> {
    let png = if b.starts_with(b"\x89PNG") {
        crate::dib::trim_png(b)
            .ok_or("PNG が壊れています")?
            .to_vec()
    } else {
        convert_to_png(b).map_err(|e| e.to_string())?
    };
    Ok(SetClip::Image { png })
}

fn to_set_clip(c: &Clip) -> Result<SetClip, String> {
    Ok(match (&c.header.kind, &c.payload) {
        (Kind::Text, _) => SetClip::Text(c.text().unwrap_or_default().to_owned()),
        (Kind::Image, Payload::Bytes(b)) => set_image(b)?,
        (_, Payload::Files { tops, .. }) => {
            let tops: Vec<_> = tops.iter().filter(|p| p.exists()).cloned().collect();
            if tops.is_empty() {
                return Err("元のファイルが見つかりません".into());
            }
            SetClip::Files(tops)
        }
        _ => return Err("対応していない内容です".into()),
    })
}

pub fn files_label(c: &Clip) -> String {
    let names: Vec<_> = match &c.payload {
        Payload::Files { tops, .. } => tops
            .iter()
            .filter_map(|t| t.file_name())
            .map(|n| n.to_string_lossy().into_owned())
            .collect(),
        Payload::Bytes(_) => vec![],
    };
    names.join("、")
}

/// 空白を詰めて `max` 文字までにする
pub fn preview(s: &str, max: usize) -> String {
    let mut out = String::new();
    // 長大なテキストでも先頭だけ見れば足りる
    for (n, w) in s.split_whitespace().take(max).enumerate() {
        if n > 0 {
            out.push(' ');
        }
        out.push_str(&w.chars().take(max).collect::<String>());
        if out.chars().count() > max {
            return out.chars().take(max).chain(['…']).collect();
        }
    }
    out
}

#[cfg(all(test, not(windows)))]
mod tests {
    use super::*;
    use crate::config::tests::{
        keep_key, open_unsaved, open_volatile, open_with, other_record, ready, test_record,
        test_vault,
    };
    use clipferry_core::history::History;
    use clipferry_core::{Header, Item};
    use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
    use platform::Unavailable;
    use std::cell::RefCell;
    use std::io::Cursor;
    use std::path::Path;
    use std::rc::Rc;
    use std::sync::mpsc::RecvTimeoutError;
    use std::time::Duration;

    fn encode(img: &RgbImage, format: ImageFormat) -> Vec<u8> {
        let mut out = Cursor::new(Vec::new());
        img.write_to(&mut out, format).unwrap();
        out.into_inner()
    }

    fn sample() -> RgbImage {
        RgbImage::from_fn(5, 3, |x, y| Rgb([x as u8 * 50, y as u8 * 80, 200]))
    }

    fn received_image(mime: &str, data: &[u8]) -> Clip {
        let size = data.len() as u64;
        Clip {
            header: Header {
                id: Id([1; 16]),
                origin: Id([2; 16]),
                origin_name: String::new(),
                ts: 0,
                kind: Kind::Image,
                items: vec![Item {
                    name: String::new(),
                    mime: mime.into(),
                    size,
                }],
                size,
                catchup: false,
            },
            payload: Payload::Bytes(data.into()),
        }
    }

    fn png_to_set(c: &Clip) -> Vec<u8> {
        match to_set_clip(c) {
            Ok(SetClip::Image { png, .. }) => png,
            Ok(_) => panic!("画像として入れない"),
            Err(e) => panic!("画像を入れられない: {e}"),
        }
    }

    #[test]
    fn 受信した_png_は展開せず末尾の余りだけ落として入れる() {
        // 幅が dib::decode の上限を超えるので、展開すると失敗する
        let png = encode(&RgbImage::new(20_001, 1), ImageFormat::Png);

        let mut long = png.clone();
        long.extend_from_slice(&[0; 13]);

        let set = png_to_set(&received_image("image/png", &long));

        assert!(set == png, "受け取った PNG から余りだけを除いて入れる");
    }

    #[test]
    fn 受信した_png_以外の画像は同じ画素の_png_にして入れる() {
        let bmp = encode(&sample(), ImageFormat::Bmp);

        let set = png_to_set(&received_image("image/bmp", &bmp));

        let decoded = image::load_from_memory_with_format(&set, ImageFormat::Png).unwrap();
        assert_eq!(
            decoded.into_rgba8(),
            DynamicImage::from(sample()).into_rgba8()
        );
    }

    #[test]
    fn 受信した画像が壊れていれば入れない() {
        let png = encode(&sample(), ImageFormat::Png);

        let set = to_set_clip(&received_image("image/png", &png[..png.len() / 2]));

        assert!(set.is_err());
    }

    #[test]
    fn コピーされた_png_以外の画像は同じ画素の_png_にして履歴に入れる() {
        let d = tempfile::tempdir().unwrap();
        let mut config = open_volatile(d.path());
        config.settings.lan_enabled = false;
        let (app, _ui_rx) = App::start(config, None).unwrap();
        let bmp = encode(&sample(), ImageFormat::Bmp);

        app.run_job(Job::Copied(RawClip::Image(bmp)));

        let entries = app.engine().snapshot().entries;
        assert_eq!(entries.len(), 1);
        let clip = &entries[0].clip;
        assert_eq!(clip.header.items[0].mime, "image/png");
        let png = clip.bytes().unwrap();
        let decoded = image::load_from_memory_with_format(png, ImageFormat::Png).unwrap();
        assert_eq!(
            decoded.into_rgba8(),
            DynamicImage::from(sample()).into_rgba8()
        );
    }

    #[test]
    fn コピーされた_png_以外の画像が壊れていれば履歴に入れない() {
        let d = tempfile::tempdir().unwrap();
        let mut config = open_volatile(d.path());
        config.settings.lan_enabled = false;
        let (app, _ui_rx) = App::start(config, None).unwrap();

        app.run_job(Job::Copied(RawClip::Image(b"broken".to_vec())));

        let snap = app.engine().snapshot();
        assert!(snap.entries.is_empty());
        assert!(
            snap.log
                .iter()
                .any(|(_, m)| m.contains("コピーされた画像を読めません"))
        );
    }

    #[test]
    fn 履歴を記録する設定でも秘密を保存しない間は起動後も設定の変更後もディスクに記録しない() {
        let d = tempfile::tempdir().unwrap();
        let history = d.path().join("history");
        let mut config = open_volatile(d.path());
        config.settings.history_persist = true;
        config.settings.lan_enabled = false;
        let (settings, ui) = (config.settings.clone(), config.ui.clone());

        let (app, _ui_rx) = App::start(config, None).unwrap();
        let copied = app.engine().local_copy(Content::Text("起動後".into()));

        assert!(copied.unwrap(), "コピーした内容を受け付ける");
        assert!(!history.exists(), "起動後のコピーを書かない");

        app.update(settings, ui, None, String::new());
        let copied = app.engine().local_copy(Content::Text("変更後".into()));

        assert!(copied.unwrap(), "コピーした内容を受け付ける");
        assert!(!history.exists(), "設定の変更後のコピーを書かない");
    }

    /// 他の端末を探さずに起動する
    fn start(mut config: Config) -> Arc<App> {
        config.settings.lan_enabled = false;
        App::start(config, None).unwrap().0
    }

    #[test]
    fn 保存しない間に確かめ直すと残してある記録と保管先の状態に合う守り方になる() {
        type Open = fn(&Path) -> Config;
        let cases: [(&str, Open, &Opener, _, _); 3] = [
            (
                "残してある記録の鍵を取り出せる",
                |dir| open_unsaved(dir, test_record(), || Unavailable::Locked),
                &|record| {
                    assert_eq!(record, Some(&test_record()), "残してある記録の鍵を使う");
                    test_vault(record)
                },
                None,
                test_record(),
            ),
            (
                "記録が無く新しい鍵を作れる",
                open_volatile,
                &|record| {
                    assert_eq!(record, None);
                    test_vault(record)
                },
                None,
                test_record(),
            ),
            (
                "繋がらなかった保管先がロック中に変わる",
                |dir| {
                    open_unsaved(dir, other_record(), || {
                        Unavailable::NoProvider(String::new())
                    })
                },
                &|record| {
                    assert!(record.is_some(), "新しい鍵を作ろうとしている");
                    Err(Unavailable::Locked)
                },
                Some("キーの保管先がロックされています。終了するとペアリングと履歴は消えます。"),
                other_record(),
            ),
        ];
        for (case, open, opener, notice, protection) in cases {
            let d = tempfile::tempdir().unwrap();
            let app = start(open(d.path()));

            app.refresh_vault(opener, &keep_key).unwrap();

            let got = lock(&app.config).unsaved_notice();
            assert_eq!(got.as_deref(), notice, "{case}: 画面に出す文");
            let json: serde_json::Value =
                serde_json::from_slice(&std::fs::read(d.path().join("clipferry.json")).unwrap())
                    .unwrap();
            assert_eq!(
                json.get("protection"),
                Some(&protection),
                "{case}: 守り方の記録"
            );
        }
    }

    #[test]
    fn 履歴を記録する設定なら保存を始められたときだけそれまでの履歴もディスクに記録する() {
        for (case, can_save, want, want_forgotten) in [
            ("設定を保存できる", true, &["確かめる前"][..], vec![]),
            ("設定を保存できない", false, &[][..], vec![test_record()]),
        ] {
            let d = tempfile::tempdir().unwrap();
            let mut config = open_volatile(d.path());
            config.settings.history_persist = true;
            let history_key = config.history_key;
            let app = start(config);
            let copied = app.engine().local_copy(Content::Text("確かめる前".into()));
            assert!(copied.unwrap(), "{case}: コピーした内容を受け付ける");
            if !can_save {
                // 書きかけのファイルのパスにフォルダーを置くと、root で動かしても保存だけが失敗する
                std::fs::create_dir(d.path().join("clipferry.tmp")).unwrap();
            }

            let forgotten = Rc::new(RefCell::new(Vec::new()));
            let (log, screen) = (forgotten.clone(), app.clone());

            let result = app.refresh_vault(&test_vault, &move |record| {
                assert!(screen.config.try_lock().is_ok(), "設定をロックしたまま消す");
                log.borrow_mut().push(record.clone());
            });

            assert_eq!(result.is_ok(), can_save, "{case}: 結果");
            assert_eq!(*forgotten.borrow(), want_forgotten, "{case}: 鍵を消す記録");
            let saved = History::open(d.path(), 5, Some(&history_key));
            let texts: Vec<_> = saved
                .entries()
                .iter()
                .map(|e| e.clip.text().unwrap())
                .collect();
            assert_eq!(texts, want, "{case}: ディスクの履歴");
        }
    }

    #[test]
    fn 保存しない間にしたペアリングは保存を始めても切れない() {
        let d = tempfile::tempdir().unwrap();
        let mut config = open_volatile(d.path());
        config.secret = Some([1; 32]);
        config.settings.relay_seq = 7;
        let app = start(config);

        app.refresh_vault(&test_vault, &keep_key).unwrap();

        let config = lock(&app.config);
        assert!(config.saves(), "保存を始める");
        assert_eq!(
            config.settings.relay_seq, 7,
            "ペアリングが変わり、中継の受信位置が最初に戻っている"
        );
    }

    #[test]
    fn 元から秘密を保存しているなら保管先を確かめ直さない() {
        let d = tempfile::tempdir().unwrap();
        let app = start(ready(open_with(d.path(), &test_vault)));

        let result = app.refresh_vault(&|_| panic!("保管先に触れている"), &keep_key);

        assert!(result.is_ok());
    }

    #[test]
    fn 保管先の応答を待つ間も画面は設定を読める() {
        let d = tempfile::tempdir().unwrap();
        let app = start(open_volatile(d.path()));
        let screen = app.clone();

        let result = app.refresh_vault(
            &move |record| {
                assert!(screen.config.try_lock().is_ok(), "設定をロックしたまま待つ");
                test_vault(record)
            },
            &keep_key,
        );

        assert!(result.is_ok());
    }

    #[test]
    fn 他の呼び出しが保管先を確かめている間は重ねて確かめない() {
        let d = tempfile::tempdir().unwrap();
        let app = start(open_volatile(d.path()));
        let screen = app.clone();

        let result = app.refresh_vault(
            &move |record| {
                let again = screen.refresh_vault(&|_| panic!("重ねて確かめている"), &keep_key);
                assert!(again.is_ok());
                test_vault(record)
            },
            &keep_key,
        );

        assert!(result.is_ok());
    }

    #[test]
    fn 保管先を確かめる途中で_panic_しても次に確かめれば保存を始める() {
        let d = tempfile::tempdir().unwrap();
        let app = start(open_volatile(d.path()));
        let first = app.clone();
        let panicked = std::thread::spawn(move || {
            first.refresh_vault(&|_| panic!("保管先を確かめる途中の panic"), &keep_key)
        })
        .join();
        assert!(panicked.is_err(), "1 回目は panic する");

        app.refresh_vault(&test_vault, &keep_key).unwrap();

        assert!(lock(&app.config).saves(), "2 回目で保存を始める");
    }

    #[test]
    fn 他が保管先を確かめている間に頼むと終わりを待ち保存が始まっていなければ頼む() {
        for (case, first_saves) in [("始まっていない", false), ("始まった", true)] {
            let d = tempfile::tempdir().unwrap();
            let app = start(open_volatile(d.path()));
            let (entered_tx, entered) = channel();
            let (release, released) = channel::<()>();
            let checking = app.clone();
            let first = std::thread::spawn(move || {
                checking.refresh_vault(
                    &move |record| {
                        entered_tx.send(()).unwrap();
                        released.recv().unwrap();
                        if first_saves {
                            test_vault(record)
                        } else {
                            Ok(platform::Vault::Volatile(platform::NoStore::Locked))
                        }
                    },
                    &keep_key,
                )
            });
            entered.recv().unwrap();
            let (asked_tx, asked) = channel();
            let asking = app.clone();
            let second = std::thread::spawn(move || {
                asking.prompt_vault(
                    &move |record| {
                        asked_tx.send(()).unwrap();
                        test_vault(record)
                    },
                    &keep_key,
                )
            });

            let early = asked.recv_timeout(Duration::from_millis(200));
            release.send(()).unwrap();
            first.join().unwrap().unwrap();
            second.join().unwrap();

            assert_eq!(early, Err(RecvTimeoutError::Timeout), "{case}: 待たない");
            assert_eq!(asked.try_recv().is_ok(), !first_saves, "{case}: 頼むか");
            assert!(lock(&app.config).saves(), "{case}: 保存を始める");
        }
    }

    #[test]
    fn 頼んでも保存できなければ理由の文を出し次に頼んで保存できれば消す() {
        let d = tempfile::tempdir().unwrap();
        let app = start(open_volatile(d.path()));
        let refused = platform::Vault::Volatile(platform::NoStore::Locked).prompt_failure();

        app.prompt_vault(
            &|_| Ok(platform::Vault::Volatile(platform::NoStore::Locked)),
            &keep_key,
        );
        let after_refusal = lock(&app.vault_error).clone();
        app.prompt_vault(&test_vault, &keep_key);

        assert_eq!(after_refusal.as_deref(), refused);
        assert_eq!(*lock(&app.vault_error), None);
    }

    #[test]
    fn 頼んで鍵を得ても設定を保存できなければその理由の文を出す() {
        let d = tempfile::tempdir().unwrap();
        let app = start(open_volatile(d.path()));
        // 書きかけのファイルのパスにフォルダーを置くと、root で動かしても保存だけが失敗する
        std::fs::create_dir(d.path().join("clipferry.tmp")).unwrap();

        app.prompt_vault(&test_vault, &|_| {});

        let error = lock(&app.vault_error).clone();
        assert!(
            error.as_ref().is_some_and(|text| {
                text.contains("キーの保管先は使えますが、設定を保存できなかったため")
            }),
            "画面に出す文: {error:?}"
        );
    }

    #[test]
    fn 頼んでいる間は重ねて頼まず処理が_panic_しても次に頼める() {
        let d = tempfile::tempdir().unwrap();
        let app = start(open_volatile(d.path()));
        let (release, released) = channel::<()>();

        let first = app.spawn_prompt(move |_| {
            released.recv().unwrap();
            panic!("頼む処理の途中の panic");
        });
        let again = app.spawn_prompt(|_| panic!("重ねて頼んでいる"));

        assert!(again.is_none(), "重ねて頼まない");
        assert!(app.prompting(), "頼んでいる最中");
        release.send(()).unwrap();
        assert!(first.expect("1 回目は頼む").join().is_err());
        assert!(!app.prompting(), "panic した後は頼んでいない");
    }
}
