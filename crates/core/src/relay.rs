use crate::clip::Id;
use crate::crypto::{Keys, Sealer, hex};
use crate::engine::{Inner, MessageSink, Out, RelayStatus, Via, send_clip};
use crate::pairing::relay_ws_base;
use crate::proto::Message;
use crate::receive::Assembler;
use futures_util::{SinkExt, StreamExt};
use std::io;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;
use tokio::time::{MissedTickBehavior, interval, sleep, timeout};
use tokio_tungstenite::tungstenite::{
    self, Message as Ws, client::IntoClientRequest, http::HeaderValue,
};

const CONNECT: Duration = Duration::from_secs(20);
const PING: Duration = Duration::from_secs(30);
const SILENCE: Duration = Duration::from_secs(75);

const RESEND: Duration = Duration::from_secs(120);

enum Failure {
    /// 設定を直さない限り成功しない
    Fatal(String),
    Retry(String),
}

pub async fn run(inner: Arc<Inner>, keys: Arc<Keys>) {
    let mut wait = 1;
    loop {
        set_status(&inner, RelayStatus::Connecting);
        let (fail, connected) = session(&inner, &keys).await;
        {
            let mut hub = inner.hub();
            hub.relay_tx = None;
            hub.relay_peers.clear();
        }
        if connected {
            wait = 1;
        }
        match fail {
            Failure::Fatal(m) => {
                set_status(&inner, RelayStatus::Error(m));
                // 中継側の設定が後から直ることもあるので、間隔を空けて試し続ける
                wait = 60;
            }
            Failure::Retry(m) => set_status(&inner, RelayStatus::Error(m)),
        }
        // 全端末が同時に繋ぎ直さないように少しずらす
        let jitter = u64::from(crate::crypto::random::<1>()[0]) * 2;
        sleep(Duration::from_millis(wait * 1000 + jitter)).await;
        wait = (wait * 2).min(60);
    }
}

fn set_status(inner: &Inner, s: RelayStatus) {
    inner.hub().relay_status = s;
    inner.changed();
}

async fn session(inner: &Arc<Inner>, keys: &Keys) -> (Failure, bool) {
    let s = inner.settings();
    let mut url = match relay_ws_base(&s.relay_url) {
        Ok(u) => u,
        Err(e) => return (Failure::Fatal(e), false),
    };
    let base = url.path().trim_end_matches('/').to_owned();
    url.set_path(&format!("{base}/v1/room/{}", hex(&keys.room)));
    url.set_query(Some(&format!(
        "device={}&since={}",
        s.device_id, s.relay_seq
    )));
    let mut req = match url.as_str().into_client_request() {
        Ok(r) => r,
        Err(e) => return (Failure::Fatal(e.to_string()), false),
    };
    let Ok(auth) = HeaderValue::from_str(&format!("Bearer {}", inner.relay_key().trim())) else {
        return (
            Failure::Fatal("アクセスキーに使えない文字があります".into()),
            false,
        );
    };
    req.headers_mut().insert("Authorization", auth);
    let token = HeaderValue::from_str(&hex(&keys.relay_token)).expect("16 進文字列");
    req.headers_mut().insert("X-Room-Token", token);

    let ws = match timeout(CONNECT, tokio_tungstenite::connect_async(req)).await {
        Err(_) => {
            return (
                Failure::Retry("中継に接続できません（時間切れ）".into()),
                false,
            );
        }
        Ok(Err(tungstenite::Error::Http(r))) => {
            let fail = match r.status().as_u16() {
                401 => Failure::Fatal("中継のアクセスキーが違います".into()),
                403 => Failure::Fatal("中継にこの部屋へ入ることを拒否されました".into()),
                404 => Failure::Fatal("中継が見つかりません。URL を確認してください".into()),
                409 => Failure::Fatal("接続できる端末数の上限に達しています".into()),
                503 => Failure::Fatal("中継にアクセスキーが設定されていません".into()),
                c => Failure::Retry(format!("中継がエラーを返しました（{c}）")),
            };
            return (fail, false);
        }
        Ok(Err(e)) => return (Failure::Retry(format!("中継に接続できません: {e}")), false),
        Ok(Ok((ws, _))) => ws,
    };
    let (tx, mut rx) = ws.split();
    let sealer = Sealer::relay(keys);
    let (out_tx, mut out_rx) = mpsc::unbounded_channel();
    {
        let mut hub = inner.hub();
        let _ = out_tx.send(Out::Hello);
        // 切断はすぐには分からないので、直前に送った分も届いていない可能性がある
        let resend = hub
            .relay_recent
            .take_if(|r| r.queued.is_none_or(|t| t.elapsed() < RESEND));
        if let Some(r) = resend {
            let clip = r.clip;
            let _ = out_tx.send(Out::Clip {
                clip,
                exclude: vec![],
                store: s.relay_deposit,
                catchup: false,
            });
        }
        hub.relay_tx = Some(out_tx.clone());
        hub.relay_status = RelayStatus::Connected;
    }
    inner.changed();

    let mut sink = RelaySink {
        tx,
        sealer: Sealer::relay(keys),
        exclude: vec![],
        store: false,
    };
    let send = async {
        let mut ping = interval(PING);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let r: io::Result<()> = tokio::select! {
                _ = ping.tick() => sink.tx.send(Ws::Text("ping".into())).await.map_err(io::Error::other),
                m = out_rx.recv() => match m {
                    None => return,
                    Some(Out::Hello) => {
                        (sink.exclude, sink.store) = (vec![], false);
                        sink.write(Message::Hello(inner.relay_hello()).encode()).await
                    }
                    Some(Out::Ack(_)) => Ok(()),
                    Some(Out::Clip { clip, exclude, store, catchup }) => {
                        (sink.exclude, sink.store) = (exclude, store);
                        let r = send_clip(inner, &clip, catchup, Via::Relay, &mut sink).await;
                        if r.is_err() {
                            inner.progress_end(clip.header.id, Via::Relay);
                        }
                        r
                    }
                },
            };
            if r.is_err() {
                return;
            }
        }
    };

    let recv = async {
        let mut asm = Assembler::new(inner.clone(), Via::Relay);
        loop {
            let m = match timeout(SILENCE, rx.next()).await {
                Ok(Some(Ok(m))) => m,
                _ => return,
            };
            match m {
                Ws::Text(t) => on_text(inner, &t, &out_tx),
                Ws::Binary(b) => {
                    let Some((kind, rest)) = b.split_first() else {
                        continue;
                    };
                    let Some((seq, f)) = rest.split_first_chunk::<8>() else {
                        continue;
                    };
                    if let Some(m) = sealer.open(f).ok().and_then(|p| Message::decode(&p)) {
                        if let Message::Hello(h) = m {
                            inner.hub().names.insert(h.id, h);
                            inner.lan_wake.notify_one();
                            inner.changed();
                        } else {
                            asm.handle(m, *kind == 1);
                        }
                    }
                    let seq = u64::from_be_bytes(*seq) as i64;
                    if seq > 0 {
                        inner.set_relay_seq(seq);
                    }
                }
                Ws::Close(_) => return,
                _ => {}
            }
        }
    };
    tokio::select! { () = send => {}, () = recv => {} }
    (
        Failure::Retry("中継との接続が切れました。繋ぎ直しています".into()),
        true,
    )
}

fn on_text(inner: &Inner, t: &str, out: &mpsc::UnboundedSender<Out>) {
    #[derive(serde::Deserialize)]
    #[serde(tag = "t", rename_all = "lowercase")]
    enum Info {
        Welcome { seq: i64 },
        Peers { ids: Vec<Id> },
    }
    match serde_json::from_str(t) {
        Ok(Info::Welcome { seq }) => {
            // 初回は、参加する前の分を受け取らない。番号が戻っていたら中継が作り直されている
            let mine = inner.settings().relay_seq;
            if mine < 0 || mine > seq {
                inner.set_relay_seq(seq);
            }
        }
        Ok(Info::Peers { ids }) => {
            let me = inner.device_id();
            let newcomer = {
                let mut hub = inner.hub();
                let n = ids.iter().any(|i| *i != me && !hub.relay_peers.contains(i));
                hub.relay_peers = ids;
                n
            };
            if newcomer {
                let _ = out.send(Out::Hello);
            }
            inner.changed();
        }
        Err(_) => {}
    }
}

fn frame(sealer: &Sealer, exclude: &[Id], store: bool, plain: &[u8]) -> Vec<u8> {
    let sealed = sealer.seal(plain);
    let n = exclude.len().min(255);
    let mut out = Vec::with_capacity(2 + n * 16 + sealed.len());
    out.push(u8::from(store));
    out.push(n as u8);
    for id in &exclude[..n] {
        out.extend_from_slice(&id.0);
    }
    out.extend_from_slice(&sealed);
    out
}

type Socket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

struct RelaySink {
    tx: futures_util::stream::SplitSink<Socket, Ws>,
    sealer: Sealer,
    exclude: Vec<Id>,
    store: bool,
}

impl MessageSink for RelaySink {
    async fn write(&mut self, plain: Vec<u8>) -> io::Result<()> {
        let f = frame(&self.sealer, &self.exclude, self.store, &plain);
        timeout(SILENCE, self.tx.send(Ws::Binary(f.into())))
            .await?
            .map_err(io::Error::other)
    }
}
