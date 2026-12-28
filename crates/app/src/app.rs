//! 画面・トレイ・クリップボード監視・通信を繋ぐ部分

use crate::config::{Config, UiSettings};
use crate::platform::{self, RawClip, SetClip};
use clipferry_core::clip::Content;
use clipferry_core::engine::lock;
use clipferry_core::{Clip, Engine, Event, Id, Kind, Payload, Settings};
use eframe::egui;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, OnceLock};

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
                    RawClip::Dib(d) => match crate::dib::to_png(&d) {
                        Ok(data) => Content::Image {
                            mime: "image/png".into(),
                            data,
                        },
                        Err(e) => {
                            self.engine()
                                .log(format!("コピーされた画像を読めません: {e}"));
                            return;
                        }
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
        if hotkey_changed {
            platform::reload_hotkey();
        }
        let _ = self.jobs.send(Job::SaveConfig);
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

fn to_set_clip(c: &Clip) -> Result<SetClip, String> {
    Ok(match (&c.header.kind, &c.payload) {
        (Kind::Text, _) => SetClip::Text(c.text().unwrap_or_default().to_owned()),
        (Kind::Image, Payload::Bytes(b)) => {
            let img = crate::dib::decode(b).map_err(|e| e.to_string())?;
            let png = if b.starts_with(b"\x89PNG") {
                b.to_vec()
            } else {
                crate::dib::encode_png(&img).map_err(|e| e.to_string())?
            };
            SetClip::Image {
                png,
                dib: crate::dib::from_rgba(&img),
            }
        }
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
    use crate::config::tests::open_volatile;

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
}
