use crate::clip::{Clip, Content, Header, Id, Kind};
use crate::crypto::Keys;
use crate::history::{Entry, History};
use crate::pairing::relay_destination;
use crate::proto::{self, Hello, INLINE_MAX, Message};
use crate::settings::Settings;
use crate::{lan, now_ms, relay};
use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, RwLock};
use std::time::Instant;
use tokio::io::AsyncReadExt;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

/// 預かり分・追いつき分として受け付ける古さの上限（時計のずれを見込んで 25 時間）
const LATE_MAX_MS: i64 = 25 * 60 * 60 * 1000;
const ACK_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Via {
    Lan(Id),
    Relay,
}

/// アプリ側へ渡す通知
pub enum Event {
    /// 他の端末から届いた。`apply` ならクリップボードへ入れる
    Received { clip: Arc<Clip>, apply: bool },
    /// 画面に出している状態が変わった
    Changed,
    /// 中継の受信位置が進んだ。設定ファイルに保存する
    RelaySeq(i64),
}

#[derive(Clone, Debug, PartialEq)]
pub struct PeerInfo {
    pub id: Id,
    pub name: String,
    pub platform: String,
    pub lan: Option<String>,
    pub relay: bool,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub enum LanStatus {
    #[default]
    Off,
    Listening(u16),
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Default)]
pub enum RelayStatus {
    #[default]
    Off,
    Connecting,
    Connected,
    Error(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Transfer {
    pub id: Id,
    pub via: Via,
    pub sending: bool,
    pub label: String,
    pub done: u64,
    pub total: u64,
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub entries: Vec<Entry>,
    pub peers: Vec<PeerInfo>,
    pub lan: LanStatus,
    pub relay: RelayStatus,
    pub transfers: Vec<Transfer>,
    pub log: Vec<(i64, String)>,
}

/// 接続ごとの送信キューに入れるもの
pub enum Out {
    Clip {
        clip: Arc<Clip>,
        exclude: Vec<Id>,
        store: bool,
        catchup: bool,
    },
    Hello,
    Ack(Id),
}

pub struct LanConn {
    pub serial: u64,
    pub tx: mpsc::UnboundedSender<Out>,
    pub hello: Hello,
    pub addr: String,
    /// 接続を始めた側の端末 ID
    pub dialer: Id,
    pub since: Instant,
    pub abort: tokio::task::AbortHandle,
}

#[derive(Default)]
pub struct Hub {
    pub lan: HashMap<Id, LanConn>,
    pub relay_tx: Option<mpsc::UnboundedSender<Out>>,
    pub relay_peers: Vec<Id>,
    pub names: HashMap<Id, Hello>,
    /// 最後に中継へ渡した（渡そうとした）小さいクリップ。繋ぎ直したときに送り直す
    pub relay_recent: Option<RelayRecent>,
    pub lan_status: LanStatus,
    pub relay_status: RelayStatus,
    pub transfers: Vec<Transfer>,
    pub log: VecDeque<(i64, String)>,
    /// LAN で送って、まだ受け取りの返事がない (クリップ, 相手)
    pub unacked: HashSet<(Id, Id)>,
}

pub struct RelayRecent {
    pub clip: Arc<Clip>,
    /// 送信キューに入れた時刻。切断中で入れられなかったら None
    pub queued: Option<Instant>,
}

#[derive(Default)]
struct Seen {
    set: HashSet<Id>,
    order: VecDeque<Id>,
}

struct Last {
    hash: Option<[u8; 32]>,
    /// クリップボードが最後に変わった時刻
    changed: i64,
    /// いまクリップボードに載っているクリップ
    id: Option<Id>,
    clip: Option<Arc<Clip>>,
}

pub struct Inner {
    settings: RwLock<Settings>,
    keys: RwLock<Option<Arc<Keys>>>,
    relay_key: RwLock<String>,
    hub: Mutex<Hub>,
    history: Mutex<History>,
    seen: Mutex<Seen>,
    last: Mutex<Last>,
    events: Box<dyn Fn(Event) + Send + Sync>,
    rt: tokio::runtime::Handle,
    /// 中継で相手の LAN アドレスが分かったことを、LAN 側へ知らせる
    pub lan_wake: tokio::sync::Notify,
}

pub fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Inner {
    pub fn settings(&self) -> Settings {
        self.settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub fn device_id(&self) -> Id {
        self.settings
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .device_id
    }
    pub fn relay_key(&self) -> String {
        self.relay_key
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    pub fn hub(&self) -> MutexGuard<'_, Hub> {
        lock(&self.hub)
    }
    pub fn changed(&self) {
        (self.events)(Event::Changed);
    }
    pub fn event(&self, e: Event) {
        (self.events)(e);
    }

    pub fn hello(&self) -> Hello {
        let s = self.settings();
        Hello {
            id: s.device_id,
            name: s.device_name,
            platform: std::env::consts::OS.into(),
            version: env!("CARGO_PKG_VERSION").into(),
            lan: vec![],
        }
    }

    /// 中継で名乗るときは、LAN のアドレスも伝える。相手は同じネットワークにいれば直接繋ぎに来る
    pub fn relay_hello(&self) -> Hello {
        let mut h = self.hello();
        if let LanStatus::Listening(port) = self.hub().lan_status {
            h.lan = lan::local_nets()
                .iter()
                .map(|(ip, _)| format!("{ip}:{port}"))
                .take(8)
                .collect();
        }
        h
    }

    pub fn log(&self, msg: impl Into<String>) {
        {
            let mut h = self.hub();
            h.log.push_back((now_ms(), msg.into()));
            while h.log.len() > 200 {
                h.log.pop_front();
            }
        }
        self.changed();
    }

    pub fn received_dir(&self, id: Id) -> PathBuf {
        lock(&self.history).received_dir(id)
    }

    /// 受信してよい内容か
    pub fn accepts(&self, h: &Header) -> bool {
        let s = self.settings();
        s.receive && s.shares(h.kind) && h.size <= s.max_bytes() && h.origin != s.device_id
    }

    /// 初めて見る ID なら true
    pub fn mark_seen(&self, id: Id) -> bool {
        let mut s = lock(&self.seen);
        if !s.set.insert(id) {
            return false;
        }
        s.order.push_back(id);
        if s.order.len() > 1000
            && let Some(old) = s.order.pop_front()
        {
            s.set.remove(&old);
        }
        true
    }

    pub fn unmark_seen(&self, id: Id) {
        let mut s = lock(&self.seen);
        s.set.remove(&id);
        s.order.retain(|x| *x != id);
    }

    pub fn progress(&self, h: &Header, via: Via, sending: bool, done: u64) {
        {
            let mut hub = self.hub();
            if let Some(t) = hub
                .transfers
                .iter_mut()
                .find(|t| t.id == h.id && t.via == via)
            {
                t.done = done;
            } else {
                let label = match (h.kind, h.items.as_slice()) {
                    (Kind::Text, _) => "テキスト".into(),
                    (Kind::Image, _) => "画像".into(),
                    (Kind::Files, [one]) => one.name.clone(),
                    (Kind::Files, many) => format!("{} 個のファイル", many.len()),
                };
                hub.transfers.push(Transfer {
                    id: h.id,
                    via,
                    sending,
                    label,
                    done,
                    total: h.size,
                });
            }
        }
        self.changed();
    }

    pub fn progress_end(&self, id: Id, via: Via) {
        self.hub()
            .transfers
            .retain(|t| !(t.id == id && t.via == via));
        self.changed();
    }

    /// 組み立て終わったクリップを履歴に入れ、必要ならクリップボードへ反映させる
    pub fn received(&self, clip: Clip, late: bool) {
        let now = now_ms();
        if late && now - clip.header.ts > LATE_MAX_MS {
            return;
        }
        let clip = Arc::new(clip);
        let apply;
        {
            let mut last = lock(&self.last);
            apply = !late || clip.header.ts > last.changed;
            if apply {
                last.hash = Some(clip.content_hash());
                last.changed = if late { clip.header.ts } else { now };
                last.id = Some(clip.header.id);
                last.clip = Some(clip.clone());
            }
        }
        self.add_history(clip.clone(), !late);
        self.event(Event::Received { clip, apply });
        self.changed();
    }

    fn add_history(&self, clip: Arc<Clip>, newest: bool) {
        let keep = lock(&self.last).id;
        let r = lock(&self.history).add(clip, newest, keep);
        if let Err(e) = r {
            self.log(format!("履歴をディスクに保存できません: {e}"));
        }
    }

    /// 繋がった相手に、最後のクリップを渡す（相手側が古ければ反映される）
    pub fn catchup_clip(&self) -> Option<Arc<Clip>> {
        let s = self.settings();
        if !s.send {
            return None;
        }
        lock(&self.last)
            .clip
            .clone()
            .filter(|c| c.header.size <= INLINE_MAX && s.shares(c.header.kind))
            .filter(|c| now_ms() - c.header.ts < LATE_MAX_MS)
    }

    fn publish(self: &Arc<Self>, clip: Arc<Clip>) {
        let s = self.settings();
        let h = &clip.header;
        if !s.send || !s.shares(h.kind) {
            return;
        }
        if h.size > s.max_bytes() {
            self.log(format!("上限 {} MB を超えるため送りませんでした", s.max_mb));
            return;
        }
        let small = h.size <= INLINE_MAX;
        let mut note = None;
        let mut wait_ack = false;
        {
            let mut hub = self.hub();
            for c in hub.lan.values() {
                let _ = c.tx.send(Out::Clip {
                    clip: clip.clone(),
                    exclude: vec![],
                    store: false,
                    catchup: false,
                });
            }
            if s.relay_enabled {
                let on_lan: Vec<Id> = hub.lan.keys().copied().collect();
                let needed = hub
                    .relay_peers
                    .iter()
                    .any(|p| *p != s.device_id && !on_lan.contains(p));
                let store = small && s.relay_deposit;
                // LAN で繋がっている相手には中継で送らない。LAN の切断はすぐには分からないので、
                // 小さいものは返事を待ち、なければ中継で送り直す
                if small && s.relay_enabled && !on_lan.is_empty() {
                    hub.unacked.extend(on_lan.iter().map(|p| (h.id, *p)));
                    wait_ack = true;
                }
                if h.size > s.relay_max_bytes() {
                    if needed {
                        note = Some(format!(
                            "{} MB を超えるため中継には送りませんでした",
                            s.relay_max_mb
                        ));
                    }
                } else if needed || store {
                    let sent = hub.relay_tx.as_ref().is_some_and(|tx| {
                        tx.send(Out::Clip {
                            clip: clip.clone(),
                            exclude: on_lan,
                            store,
                            catchup: false,
                        })
                        .is_ok()
                    });
                    if small {
                        let queued = sent.then(Instant::now);
                        hub.relay_recent = Some(RelayRecent {
                            clip: clip.clone(),
                            queued,
                        });
                    }
                }
            }
        }
        if let Some(n) = note {
            self.log(n);
        }
        if wait_ack {
            let me = self.clone();
            self.rt.spawn(async move {
                tokio::time::sleep(ACK_WAIT).await;
                me.resend_unacked(clip);
            });
        }
    }

    /// LAN で返事がなかった相手にだけ、中継で送り直す
    fn resend_unacked(&self, clip: Arc<Clip>) {
        let mut hub = self.hub();
        let id = clip.header.id;
        let missing: Vec<Id> = hub
            .unacked
            .extract_if(|(c, _)| *c == id)
            .map(|(_, p)| p)
            .collect();
        if hub.relay_peers.iter().any(|p| missing.contains(p)) {
            let exclude = hub
                .relay_peers
                .iter()
                .filter(|p| !missing.contains(p))
                .copied()
                .collect();
            if let Some(tx) = &hub.relay_tx {
                let _ = tx.send(Out::Clip {
                    clip,
                    exclude,
                    store: false,
                    catchup: false,
                });
            }
        }
    }
}

/// メッセージの送り先
pub trait MessageSink: Send {
    fn write(&mut self, plain: Vec<u8>) -> impl Future<Output = io::Result<()>> + Send;
}

/// クリップをメッセージに分けて順に渡す。ファイルは読みながら送る
pub async fn send_clip<S: MessageSink>(
    inner: &Inner,
    clip: &Clip,
    catchup: bool,
    via: Via,
    sink: &mut S,
) -> io::Result<()> {
    use crate::clip::Payload;
    let mut h = clip.header.clone();
    h.catchup = catchup;
    let small = h.size <= INLINE_MAX;
    if let Payload::Bytes(b) = &clip.payload {
        if small {
            return sink.write(proto::encode_clip(&h, b)).await;
        }
        sink.write(Message::Begin(h.clone()).encode()).await?;
        let mut done = 0;
        for (i, part) in b.chunks(proto::CHUNK_SIZE).enumerate() {
            let r = sink.write(proto::encode_chunk(&h.id, i as u32, part)).await;
            done += part.len() as u64;
            inner.progress(&h, via, true, done);
            if r.is_err() || done == h.size {
                inner.progress_end(h.id, via);
            }
            r?;
        }
        return Ok(());
    }

    let Payload::Files { files, .. } = &clip.payload else {
        unreachable!()
    };
    if small {
        let mut all = Vec::with_capacity(h.size as usize);
        for (p, i) in files.iter().zip(&h.items) {
            match tokio::fs::read(p).await {
                Ok(b) if b.len() as u64 == i.size => all.extend_from_slice(&b),
                Ok(_) => return skip(inner, &i.name, "コピー後に内容が変わりました"),
                Err(e) => return skip(inner, &i.name, &e.to_string()),
            }
        }
        return sink.write(proto::encode_clip(&h, &all)).await;
    }

    sink.write(Message::Begin(h.clone()).encode()).await?;
    let r = send_files(inner, &h, files, via, sink).await;
    inner.progress_end(h.id, via);
    match r {
        Ok(None) => Ok(()),
        Ok(Some((name, why))) => {
            sink.write(Message::Abort(h.id).encode()).await?;
            skip(inner, &name, &why)
        }
        Err(e) => Err(e),
    }
}

fn skip(inner: &Inner, name: &str, why: &str) -> io::Result<()> {
    inner.log(format!("「{name}」を送れませんでした: {why}"));
    Ok(())
}

/// 通信の失敗は Err、ファイル側の問題は Ok(Some(ファイル名, 理由)) で返す
async fn send_files<S: MessageSink>(
    inner: &Inner,
    h: &Header,
    files: &[PathBuf],
    via: Via,
    sink: &mut S,
) -> io::Result<Option<(String, String)>> {
    let mut buf = Vec::with_capacity(proto::CHUNK_SIZE);
    let mut index = 0u32;
    let mut done = 0u64;
    for (p, item) in files.iter().zip(&h.items) {
        let mut f = match tokio::fs::File::open(p).await {
            Ok(f) => f.take(item.size),
            Err(e) => return Ok(Some((item.name.clone(), e.to_string()))),
        };
        let mut left = item.size;
        while left > 0 {
            let room = (proto::CHUNK_SIZE - buf.len()) as u64;
            let n = match (&mut f).take(room.min(left)).read_to_end(&mut buf).await {
                Ok(0) => {
                    return Ok(Some((
                        item.name.clone(),
                        "コピー後に内容が変わりました".into(),
                    )));
                }
                Ok(n) => n as u64,
                Err(e) => return Ok(Some((item.name.clone(), e.to_string()))),
            };
            left -= n;
            done += n;
            if buf.len() == proto::CHUNK_SIZE {
                sink.write(proto::encode_chunk(&h.id, index, &buf)).await?;
                index += 1;
                buf.clear();
                inner.progress(h, via, true, done);
            }
        }
    }
    if !buf.is_empty() {
        sink.write(proto::encode_chunk(&h.id, index, &buf)).await?;
    }
    Ok(None)
}

pub struct Engine {
    rt: Option<tokio::runtime::Runtime>,
    inner: Arc<Inner>,
    tasks: Mutex<JoinSet<()>>,
    history_key: [u8; 32],
}

impl Engine {
    /// `data`: 履歴と受信ファイルの置き場所。`history_key`: 履歴をディスクに書くときの鍵
    pub fn start(
        mut settings: Settings,
        secret: Option<[u8; 32]>,
        relay_key: String,
        data: PathBuf,
        history_key: [u8; 32],
        events: impl Fn(Event) + Send + Sync + 'static,
    ) -> io::Result<Self> {
        settings.normalize();
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("clipferry-net")
            .enable_all()
            .build()?;
        let key = settings.history_persist.then_some(&history_key);
        let history = History::open(&data, settings.history_limit, key);
        let handle = rt.handle().clone();
        let e = Self {
            rt: Some(rt),
            inner: Arc::new(Inner {
                settings: RwLock::new(settings),
                keys: RwLock::new(secret.map(|s| Arc::new(Keys::new(&s)))),
                relay_key: RwLock::new(relay_key),
                hub: Mutex::default(),
                history: Mutex::new(history),
                seen: Mutex::default(),
                last: Mutex::new(Last {
                    hash: None,
                    changed: now_ms(),
                    id: None,
                    clip: None,
                }),
                events: Box::new(events),
                rt: handle,
                lan_wake: tokio::sync::Notify::new(),
            }),
            tasks: Mutex::new(JoinSet::new()),
            history_key,
        };
        e.restart_network();
        Ok(e)
    }

    fn rt(&self) -> &tokio::runtime::Runtime {
        self.rt.as_ref().expect("Drop まで存在する")
    }

    fn restart_network(&self) {
        let mut tasks = lock(&self.tasks);
        tasks.abort_all();
        {
            let mut hub = self.inner.hub();
            for (_, c) in hub.lan.drain() {
                c.abort.abort();
            }
            hub.relay_tx = None;
            hub.relay_peers.clear();
            hub.transfers.clear();
            hub.unacked.clear();
            hub.lan_status = LanStatus::Off;
            hub.relay_status = RelayStatus::Off;
        }
        let s = self.inner.settings();
        let keys = self
            .inner
            .keys
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(keys) = keys {
            let _g = self.rt().enter();
            if s.lan_enabled {
                tasks.spawn(lan::run(self.inner.clone(), keys.clone()));
            }
            if s.relay_enabled {
                tasks.spawn(relay::run(self.inner.clone(), keys));
            }
        }
        self.inner.changed();
    }

    /// この端末でコピーされた内容を記録し、共有する。直前と同じ内容なら何もしない
    pub fn local_copy(&self, content: Content) -> io::Result<bool> {
        // ペアリングリンクには鍵が入っているので、履歴にも残さず、共有もしない
        if matches!(&content, Content::Text(t) if t.trim_start().starts_with("clipferry://pair")) {
            return Ok(false);
        }
        let Some((kind, items, payload, size)) = content.into_parts()? else {
            return Ok(false);
        };
        let hash = crate::clip::content_hash(kind, &items, &payload);
        let s = self.inner.settings();
        let clip = Arc::new(Clip {
            header: Header {
                id: Id::random(),
                origin: s.device_id,
                origin_name: s.device_name.clone(),
                ts: now_ms(),
                kind,
                items,
                size,
                catchup: false,
            },
            payload,
        });
        {
            let mut last = lock(&self.inner.last);
            if last.hash == Some(hash) {
                return Ok(false);
            }
            *last = Last {
                hash: Some(hash),
                changed: clip.header.ts,
                id: Some(clip.header.id),
                clip: Some(clip.clone()),
            };
        }
        self.inner.mark_seen(clip.header.id);
        self.inner.add_history(clip.clone(), true);
        self.inner.publish(clip);
        self.inner.changed();
        Ok(true)
    }

    /// 履歴の項目をもう一度コピーしたことにする。クリップボードへ入れるクリップを返す
    pub fn reuse(&self, id: Id) -> Option<Arc<Clip>> {
        let old = lock(&self.inner.history).get(id)?.clip.clone();
        let s = self.inner.settings();
        let mut clip = (*old).clone();
        clip.header.ts = now_ms();
        clip.header.origin = s.device_id;
        // 受信ファイルの置き場所は ID で決まるので、ファイルの ID は変えない。
        // 送るときだけ新しい ID にする
        let mut outgoing = clip.clone();
        outgoing.header.id = Id::random();
        outgoing.header.origin_name = s.device_name;
        let clip = Arc::new(clip);
        {
            let mut last = lock(&self.inner.last);
            *last = Last {
                hash: Some(clip.content_hash()),
                changed: clip.header.ts,
                id: Some(clip.header.id),
                clip: Some(Arc::new(outgoing.clone())),
            };
        }
        self.inner.mark_seen(outgoing.header.id);
        self.inner.add_history(clip.clone(), true);
        self.inner.publish(Arc::new(outgoing));
        self.inner.changed();
        Some(clip)
    }

    pub fn remove(&self, id: Id) {
        let keep = lock(&self.inner.last).id;
        let r = lock(&self.inner.history).remove(id, keep);
        self.report(r);
    }

    pub fn clear(&self) {
        let keep = lock(&self.inner.last).id;
        let r = lock(&self.inner.history).clear(keep);
        self.report(r);
    }

    fn report(&self, r: io::Result<()>) {
        if let Err(e) = r {
            self.inner.log(format!("履歴の更新に失敗しました: {e}"));
        }
        self.inner.changed();
    }

    /// 設定を反映する。通信に関わる項目が変わったときだけ繋ぎ直す
    pub fn configure(&self, mut s: Settings, secret: Option<[u8; 32]>, relay_key: String) {
        s.normalize();
        let old = self.inner.settings();
        let new_keys = secret.map(|x| Arc::new(Keys::new(&x)));
        let same_keys = {
            let mut k = self.inner.keys.write().unwrap_or_else(|e| e.into_inner());
            let same = k.as_ref().map(|k| k.room) == new_keys.as_ref().map(|k| k.room);
            *k = new_keys;
            same
        };
        let same_relay_key = self.inner.relay_key() == relay_key;
        *self
            .inner
            .relay_key
            .write()
            .unwrap_or_else(|e| e.into_inner()) = relay_key;
        // 受信位置はこちらが持っている値が最新。部屋か中継が変わったら最初から数える
        s.relay_seq =
            if same_keys && relay_destination(&s.relay_url) == relay_destination(&old.relay_url) {
                old.relay_seq
            } else {
                -1
            };
        let seq = s.relay_seq;
        *self
            .inner
            .settings
            .write()
            .unwrap_or_else(|e| e.into_inner()) = s.clone();
        if seq != old.relay_seq {
            self.inner.event(Event::RelaySeq(seq));
        }

        let keep = lock(&self.inner.last).id;
        let mut r = Ok(());
        {
            let mut h = lock(&self.inner.history);
            if s.history_persist != old.history_persist {
                r = h.set_store(s.history_persist.then_some(&self.history_key));
            }
            if s.history_limit != old.history_limit {
                r = r.and(h.set_limit(s.history_limit, keep));
            }
        }
        self.report(r);
        if !same_keys || !same_relay_key || !s.same_network(&old) {
            self.restart_network();
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let entries = lock(&self.inner.history).entries().to_vec();
        let me = self.inner.device_id();
        let hub = self.inner.hub();
        let mut peers: Vec<PeerInfo> = hub
            .lan
            .values()
            .map(|c| PeerInfo {
                id: c.hello.id,
                name: c.hello.name.clone(),
                platform: c.hello.platform.clone(),
                lan: Some(c.addr.clone()),
                relay: hub.relay_peers.contains(&c.hello.id),
            })
            .collect();
        for id in hub
            .relay_peers
            .iter()
            .filter(|p| **p != me && !hub.lan.contains_key(p))
        {
            let h = hub.names.get(id);
            peers.push(PeerInfo {
                id: *id,
                name: h.map_or_else(|| "（接続中）".into(), |h| h.name.clone()),
                platform: h.map(|h| h.platform.clone()).unwrap_or_default(),
                lan: None,
                relay: true,
            });
        }
        peers.sort_by(|a, b| (&a.name, a.id).cmp(&(&b.name, b.id)));
        Snapshot {
            entries,
            peers,
            lan: hub.lan_status.clone(),
            relay: hub.relay_status.clone(),
            transfers: hub.transfers.clone(),
            log: hub.log.iter().cloned().collect(),
        }
    }

    pub fn log(&self, msg: impl Into<String>) {
        self.inner.log(msg);
    }
}

impl Inner {
    pub fn set_relay_seq(&self, seq: i64) {
        let changed = {
            let mut s = self.settings.write().unwrap_or_else(|e| e.into_inner());
            std::mem::replace(&mut s.relay_seq, seq) != seq
        };
        if changed {
            self.event(Event::RelaySeq(seq));
        }
    }
}

impl Engine {
    /// 通信を止め、「メモリのみ」なら受信ファイルを消す。プロセスを終える直前に呼ぶ
    pub fn shutdown(&self) {
        lock(&self.tasks).abort_all();
        lock(&self.inner.history).close();
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.shutdown();
        if let Some(rt) = self.rt.take() {
            rt.shutdown_timeout(std::time::Duration::from_secs(1));
        }
        lock(&self.inner.history).close();
    }
}

impl Engine {
    /// 繋がっている端末の数
    pub fn peer_count(&self) -> usize {
        let me = self.inner.device_id();
        let hub = self.inner.hub();
        hub.lan.len()
            + hub
                .relay_peers
                .iter()
                .filter(|p| **p != me && !hub.lan.contains_key(p))
                .count()
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::clip::Item;
    use crate::receive::Assembler;
    use std::os::unix::fs::PermissionsExt;
    use std::process::Command;

    const CHILD: &str = "CLIPFERRY_TEST_UMASK_CHILD";

    /// `test` という名前のテストを、権限を何も落とさない umask の別プロセスで動かし直し、その中で `body` を実行する
    ///
    /// umask はプロセス全体に効くので、並行して動く他のテストに影響しないように分ける
    fn without_umask(test: &str, body: impl FnOnce()) {
        if std::env::var_os(CHILD).is_some() {
            return body();
        }
        let out = Command::new("sh")
            .args(["-c", r#"umask 000 && exec "$0" "$@""#])
            .arg(std::env::current_exe().unwrap())
            .args([test, "--exact", "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && log.contains("1 passed"),
            "{log}{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    #[test]
    fn 保存した履歴と受信フォルダーは本人だけが読め_サブフォルダーは既定の権限になる() {
        without_umask(
            "engine::tests::保存した履歴と受信フォルダーは本人だけが読め_サブフォルダーは既定の権限になる",
            || {
                let data = tempfile::tempdir().unwrap();
                let engine = Engine::start(
                    Settings {
                        history_persist: true,
                        ..Settings::default()
                    },
                    None,
                    String::new(),
                    data.path().into(),
                    [7; 32],
                    |_| {},
                )
                .unwrap();
                let id = Id::random();
                let header = Header {
                    id,
                    origin: Id::random(),
                    origin_name: "t".into(),
                    ts: now_ms(),
                    kind: Kind::Files,
                    items: vec![Item {
                        name: "sub/a.txt".into(),
                        mime: String::new(),
                        size: 1,
                    }],
                    size: 1,
                    catchup: false,
                };

                Assembler::new(engine.inner.clone(), Via::Relay)
                    .handle(Message::Clip(header, b"x".to_vec()), false);

                let want = [
                    ("history".to_owned(), "700"),
                    (format!("history/{id}.bin"), "600"),
                    ("history/index.bin".to_owned(), "600"),
                    (format!("received/{id}"), "700"),
                    (format!("received/{id}/sub"), "777"),
                ];
                let got = want.clone().map(|(path, _)| {
                    let mode = std::fs::metadata(data.path().join(&path))
                        .unwrap()
                        .permissions()
                        .mode();
                    (path, format!("{:o}", mode & 0o777))
                });
                assert_eq!(got, want.map(|(path, mode)| (path, mode.to_owned())));
            },
        );
    }
}
