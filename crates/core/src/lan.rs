use crate::clip::Id;
use crate::crypto::{Keys, Stream, random};
use crate::engine::{Inner, LanConn, LanStatus, MessageSink, Out, Via, send_clip};
use crate::proto::{Discovery, MAX_FRAME, Message};
use crate::receive::Assembler;
use crate::settings::DEFAULT_PORT;
use std::collections::{HashMap, HashSet};
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};

const ANNOUNCE: Duration = Duration::from_secs(30);
const HANDSHAKE: Duration = Duration::from_secs(10);
const PING: Duration = Duration::from_secs(45);
const SILENCE: Duration = Duration::from_secs(120);
/// ID の大きい側も、これだけ待って繋がらなければ自分から接続する（片側だけ受信を塞いでいる場合）
const FALLBACK: Duration = Duration::from_secs(4);

static SERIAL: AtomicU64 = AtomicU64::new(1);

struct Lan {
    inner: Arc<Inner>,
    keys: Arc<Keys>,
    dialing: Mutex<HashSet<Id>>,
    first_heard: Mutex<HashMap<Id, Instant>>,
    sessions: Mutex<JoinSet<()>>,
}

pub async fn run(inner: Arc<Inner>, keys: Arc<Keys>) {
    let s = inner.settings();
    let lan = Arc::new(Lan {
        inner: inner.clone(),
        keys,
        dialing: Mutex::default(),
        first_heard: Mutex::default(),
        sessions: Mutex::new(JoinSet::new()),
    });
    let _stop = StopSessions(lan.clone());
    let port = s.lan_port;
    // 設定変更で繋ぎ直した直後は、前のソケットが閉じ切っていないことがある
    let mut listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await;
    for _ in 0..10 {
        if listener.is_ok() {
            break;
        }
        sleep(Duration::from_millis(200)).await;
        listener = TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await;
    }
    let status = match &listener {
        Ok(_) => LanStatus::Listening(port),
        Err(e) => LanStatus::Error(format!("ポート {port} を使えません: {e}")),
    };
    inner.hub().lan_status = status;
    inner.changed();

    let accept = async {
        let Ok(l) = listener else {
            return std::future::pending().await;
        };
        let slots = Arc::new(Semaphore::new(16));
        loop {
            let Ok((sock, addr)) = l.accept().await else {
                sleep(Duration::from_millis(200)).await;
                continue;
            };
            // 認証前の接続を溜めすぎない
            let Ok(permit) = slots.clone().try_acquire_owned() else {
                continue;
            };
            lan.clone().spawn_session(sock, addr, None, Some(permit));
        }
    };
    let discover = async {
        match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).await {
            Ok(u) => lan.discovery(u, port).await,
            Err(e) => {
                inner.log(format!("自動検出を使えません: {e}"));
                std::future::pending().await
            }
        }
    };
    let manual = async {
        let mut tick = interval(Duration::from_secs(15));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tick.tick().await;
            for p in &s.lan_peers {
                lan.clone().dial_manual(p).await;
            }
        }
    };
    // 探索のブロードキャストが届かなくても、中継で教わったアドレスへ直接繋ぐ
    let introduced = async {
        // 起動時は、待ち受けを始めたことを中継経由の相手にも伝える
        if let Some(tx) = &inner.hub().relay_tx {
            let _ = tx.send(Out::Hello);
        }
        loop {
            lan.dial_introduced();
            tokio::select! {
                () = inner.lan_wake.notified() => {}
                () = sleep(Duration::from_secs(5)) => {}
            }
        }
    };
    tokio::join!(accept, discover, manual, introduced);
}

/// 通信を止めたとき、接続の途中のものも含めてすべて終わらせる
struct StopSessions(Arc<Lan>);

impl Drop for StopSessions {
    fn drop(&mut self) {
        crate::engine::lock(&self.0.sessions).abort_all();
    }
}

/// ブロードキャスト先。仮想アダプターが複数あっても届くよう、アダプターごとに送る
fn broadcast_targets() -> Vec<Ipv4Addr> {
    let mut v: Vec<Ipv4Addr> = local_nets()
        .into_iter()
        .map(|(ip, mask)| Ipv4Addr::from(u32::from(ip) | !u32::from(mask)))
        .collect();
    v.sort();
    v.dedup();
    v
}

/// この端末の (アドレス, ネットマスク)。1 台しか入らないネットワークは除く
pub fn local_nets() -> Vec<(Ipv4Addr, Ipv4Addr)> {
    if_addrs::get_if_addrs()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.is_loopback())
        .filter_map(|i| match i.addr {
            if_addrs::IfAddr::V4(a) => Some((a.ip, a.netmask)),
            _ => None,
        })
        .filter(|(_, m)| !matches!(u32::from(*m), 0 | u32::MAX))
        .collect()
}

fn same_net(nets: &[(Ipv4Addr, Ipv4Addr)], ip: Ipv4Addr) -> bool {
    nets.iter()
        .any(|(a, m)| *a != ip && (u32::from(*a) ^ u32::from(ip)) & u32::from(*m) == 0)
}

impl Lan {
    /// 中継にはいるが LAN で繋がっていない相手のうち、同じネットワークにいるものへ繋ぐ
    fn dial_introduced(self: &Arc<Self>) {
        let nets = local_nets();
        let targets: Vec<(Id, Vec<SocketAddr>)> = {
            let hub = self.inner.hub();
            hub.relay_peers
                .iter()
                .filter(|p| !hub.lan.contains_key(p))
                .filter_map(|p| hub.names.get(p))
                .map(|h| {
                    let near =
                        |a: &SocketAddr| matches!(a.ip(), IpAddr::V4(ip) if same_net(&nets, ip));
                    (
                        h.id,
                        h.lan
                            .iter()
                            .filter_map(|a| a.parse().ok())
                            .filter(near)
                            .take(8)
                            .collect(),
                    )
                })
                .collect()
        };
        for (id, addrs) in targets {
            if !addrs.is_empty() {
                self.heard(id, addrs);
            }
        }
    }

    async fn discovery(self: &Arc<Self>, udp: UdpSocket, port: u16) {
        if let Err(e) = udp.set_broadcast(true) {
            self.inner.log(format!("自動検出を使えません: {e}"));
        }
        let me = self.inner.device_id();
        let announce = async {
            let mut nets = Vec::new();
            let mut last: Option<Instant> = None;
            let mut burst = 3;
            loop {
                let now = broadcast_targets();
                if now != nets {
                    // ネットワークが変わったら、すぐに知らせる
                    nets = now;
                    burst = 3;
                    if let Some(tx) = &self.inner.hub().relay_tx {
                        let _ = tx.send(Out::Hello);
                    }
                }
                if burst > 0 || last.is_none_or(|t| t.elapsed() >= ANNOUNCE) {
                    let p = Discovery {
                        reply: false,
                        id: me,
                        port,
                    }
                    .encode(&self.keys);
                    for b in &nets {
                        let _ = udp.send_to(&p, (*b, port)).await;
                    }
                    last = Some(Instant::now());
                    burst -= i32::from(burst > 0);
                }
                sleep(Duration::from_secs(if burst > 0 { 1 } else { 5 })).await;
            }
        };
        let listen = async {
            let mut buf = [0u8; 128];
            loop {
                let (n, from) = match udp.recv_from(&mut buf).await {
                    Ok(x) => x,
                    Err(_) => {
                        // Windows では、相手が閉じていると受信側でエラーになることがある
                        sleep(Duration::from_millis(50)).await;
                        continue;
                    }
                };
                let Some(d) = Discovery::decode(&buf[..n], &self.keys) else {
                    continue;
                };
                if d.id == me {
                    continue;
                }
                if !d.reply {
                    let r = Discovery {
                        reply: true,
                        id: me,
                        port,
                    }
                    .encode(&self.keys);
                    let _ = udp.send_to(&r, from).await;
                }
                if d.port != 0 {
                    self.heard(d.id, vec![SocketAddr::new(from.ip(), d.port)]);
                }
            }
        };
        tokio::join!(announce, listen);
    }

    fn heard(self: &Arc<Self>, id: Id, addrs: Vec<SocketAddr>) {
        let mut heard = crate::engine::lock(&self.first_heard);
        if self.inner.hub().lan.contains_key(&id) {
            heard.remove(&id);
            return;
        }
        let first = *heard.entry(id).or_insert_with(Instant::now);
        drop(heard);
        if self.inner.device_id() < id || first.elapsed() >= FALLBACK {
            self.clone().dial(id, addrs);
        }
    }

    fn dial(self: Arc<Self>, id: Id, addrs: Vec<SocketAddr>) {
        if !crate::engine::lock(&self.dialing).insert(id) {
            return;
        }
        let me = self.clone();
        crate::engine::lock(&self.sessions).spawn(async move {
            let mut found = None;
            for addr in addrs {
                if let Ok(Ok(sock)) =
                    timeout(Duration::from_secs(4), TcpStream::connect(addr)).await
                {
                    found = Some((sock, addr));
                    break;
                }
            }
            crate::engine::lock(&me.dialing).remove(&id);
            if let Some((sock, addr)) = found {
                let id = me.inner.device_id();
                me.spawn_session(sock, addr, Some(id), None);
            }
        });
    }

    async fn dial_manual(self: Arc<Self>, peer: &str) {
        let peer = peer.trim();
        let target = if peer
            .rsplit_once(':')
            .is_some_and(|(h, p)| !h.contains(':') && p.parse::<u16>().is_ok())
        {
            peer.to_owned()
        } else {
            format!("{peer}:{DEFAULT_PORT}")
        };
        let Ok(Ok(addrs)) = timeout(HANDSHAKE, tokio::net::lookup_host(target)).await else {
            return;
        };
        let Some(addr) = addrs.into_iter().find(SocketAddr::is_ipv4) else {
            return;
        };
        if self.inner.hub().lan.values().any(|c| {
            c.addr.split(':').next() == Some(&addr.ip().to_string())
                && (c.addr == addr.to_string() || !addr.ip().is_loopback())
        }) {
            return;
        }
        if let Ok(Ok(sock)) = timeout(Duration::from_secs(5), TcpStream::connect(addr)).await {
            let me = self.inner.device_id();
            self.spawn_session(sock, addr, Some(me), None);
        }
    }

    /// `dialer` があれば自分から接続したもの
    fn spawn_session(
        self: Arc<Self>,
        sock: TcpStream,
        addr: SocketAddr,
        dialer: Option<Id>,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) {
        let me = self.clone();
        let mut set = crate::engine::lock(&self.sessions);
        while set.try_join_next().is_some() {}
        set.spawn(async move {
            // 相手が別のグループだったり途中で切れたりするのは普通のことなので、記録しない
            let _ = me.session(sock, addr, dialer, permit).await;
        });
    }

    async fn session(
        &self,
        mut sock: TcpStream,
        addr: SocketAddr,
        dialer: Option<Id>,
        permit: Option<tokio::sync::OwnedSemaphorePermit>,
    ) -> io::Result<()> {
        let _ = sock.set_nodelay(true);
        let me = self.inner.device_id();
        let (rkey, wkey) = timeout(
            HANDSHAKE,
            handshake(&mut sock, &self.keys, dialer.is_some()),
        )
        .await??;
        let (r, w) = sock.into_split();
        let mut r = FrameReader {
            r,
            s: Stream::new(&rkey),
        };
        let mut w = FrameWriter {
            w,
            s: Stream::new(&wkey),
        };
        w.send(&Message::Hello(self.inner.hello()).encode()).await?;
        let hello = match Message::decode(&timeout(HANDSHAKE, r.read()).await??) {
            Some(Message::Hello(h)) if h.id != me => h,
            _ => return Ok(()),
        };
        drop(permit);

        let peer = hello.id;
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::unbounded_channel();
        let writer = tokio::spawn(write_loop(self.inner.clone(), w, rx, peer));
        let abort = writer.abort_handle();
        let _guard = SessionGuard {
            inner: self.inner.clone(),
            peer,
            serial,
            writer: abort.clone(),
        };
        {
            let mut hub = self.inner.hub();
            let dialer = dialer.map_or(peer, |_| me);
            if let Some(old) = hub.lan.get(&peer) {
                // 双方が同時に接続したときは、ID の小さい側からの接続を残す
                let both_new = old.since.elapsed() < Duration::from_secs(5);
                if both_new && old.dialer != dialer && old.dialer == me.min(peer) {
                    return Ok(());
                }
                old.abort.abort();
            }
            if let Some(clip) = self.inner.catchup_clip() {
                let _ = tx.send(Out::Clip {
                    clip,
                    exclude: vec![],
                    store: false,
                    catchup: true,
                });
            }
            hub.names.insert(peer, hello.clone());
            hub.lan.insert(
                peer,
                LanConn {
                    serial,
                    tx: tx.clone(),
                    hello,
                    addr: addr.to_string(),
                    dialer,
                    since: Instant::now(),
                    abort,
                },
            );
        }
        crate::engine::lock(&self.first_heard).remove(&peer);
        self.inner.changed();

        let mut asm = Assembler::new(self.inner.clone(), Via::Lan(peer));
        loop {
            let frame = tokio::select! {
                f = timeout(SILENCE, r.read()) => f??,
                () = tx.closed() => return Ok(()),
            };
            match Message::decode(&frame) {
                Some(Message::Ping) => {
                    let _ = tx.send(Out::Hello);
                }
                Some(Message::Ack(id)) => {
                    self.inner.hub().unacked.remove(&(id, peer));
                }
                Some(m) => {
                    if let Message::Clip(h, _) = &m {
                        let _ = tx.send(Out::Ack(h.id));
                    }
                    asm.handle(m, false);
                }
                None => {}
            }
        }
    }
}

struct SessionGuard {
    inner: Arc<Inner>,
    peer: Id,
    serial: u64,
    writer: tokio::task::AbortHandle,
}

impl Drop for SessionGuard {
    fn drop(&mut self) {
        self.writer.abort();
        {
            let mut hub = self.inner.hub();
            if hub
                .lan
                .get(&self.peer)
                .is_some_and(|c| c.serial == self.serial)
            {
                hub.lan.remove(&self.peer);
            }
        }
        self.inner.changed();
    }
}

async fn write_loop(
    inner: Arc<Inner>,
    mut w: FrameWriter,
    mut rx: mpsc::UnboundedReceiver<Out>,
    peer: Id,
) {
    let mut ping = interval(PING);
    ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
    ping.reset();
    loop {
        let r = tokio::select! {
            _ = ping.tick() => w.send(&Message::Ping.encode()).await,
            m = rx.recv() => match m {
                None => return,
                // LAN では PING への返事として使う
                Some(Out::Hello) => w.send(&Message::Pong.encode()).await,
                Some(Out::Ack(id)) => w.send(&Message::Ack(id).encode()).await,
                Some(Out::Clip { clip, catchup, .. }) => {
                    let via = Via::Lan(peer);
                    let r = send_clip(&inner, &clip, catchup, via, &mut w).await;
                    if r.is_err() {
                        inner.progress_end(clip.header.id, via);
                    }
                    r
                }
            },
        };
        if r.is_err() {
            return;
        }
    }
}

/// (読み取り鍵, 書き込み鍵)
async fn handshake(
    sock: &mut TcpStream,
    keys: &Keys,
    client: bool,
) -> io::Result<([u8; 32], [u8; 32])> {
    let mine: [u8; 32] = random();
    let mut hello = [0u8; 36];
    hello[..4].copy_from_slice(b"CFL1");
    hello[4..].copy_from_slice(&mine);
    sock.write_all(&hello).await?;
    let mut theirs = [0u8; 36];
    sock.read_exact(&mut theirs).await?;
    if &theirs[..4] != b"CFL1" {
        return Err(io::Error::other("clipferry ではない接続"));
    }
    let theirs: [u8; 32] = theirs[4..].try_into().expect("長さは固定");
    Ok(if client {
        let (c2s, s2c) = keys.lan_session(&mine, &theirs);
        (s2c, c2s)
    } else {
        keys.lan_session(&theirs, &mine)
    })
}

struct FrameReader {
    r: OwnedReadHalf,
    s: Stream,
}

impl FrameReader {
    async fn read(&mut self) -> io::Result<Vec<u8>> {
        let n = self.r.read_u32().await? as usize;
        if !(16..=MAX_FRAME).contains(&n) {
            return Err(io::Error::other("フレーム長が範囲外"));
        }
        // 認証前の相手に大きな確保をさせないよう、届いた分だけ広げる
        let mut buf = Vec::with_capacity(n.min(512 * 1024));
        if (&mut self.r).take(n as u64).read_to_end(&mut buf).await? != n {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.s.open(&buf).map_err(io::Error::other)
    }
}

struct FrameWriter {
    w: OwnedWriteHalf,
    s: Stream,
}

impl FrameWriter {
    async fn send(&mut self, plain: &[u8]) -> io::Result<()> {
        let ct = self.s.seal(plain);
        let mut out = Vec::with_capacity(4 + ct.len());
        out.extend_from_slice(&(ct.len() as u32).to_be_bytes());
        out.extend_from_slice(&ct);
        timeout(SILENCE, self.w.write_all(&out)).await?
    }
}

impl MessageSink for FrameWriter {
    async fn write(&mut self, plain: Vec<u8>) -> io::Result<()> {
        self.send(&plain).await
    }
}
