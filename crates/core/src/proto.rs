use crate::clip::{Header, Id};
use serde::{Deserialize, Serialize};

pub const CHUNK_SIZE: usize = 256 * 1024;
/// これ以下のクリップは 1 メッセージで送る
pub const INLINE_MAX: u64 = 256 * 1024;
/// LAN で受け付ける 1 フレームの上限
pub const MAX_FRAME: usize = 4 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub id: Id,
    pub name: String,
    pub platform: String,
    #[serde(default)]
    pub version: String,
    /// 中継で送るときだけ付ける、LAN で待ち受けているアドレス（`IP:ポート`）
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub lan: Vec<String>,
}

#[derive(Debug, PartialEq)]
pub enum Message {
    Hello(Hello),
    Clip(Header, Vec<u8>),
    Begin(Header),
    Chunk {
        id: Id,
        index: u32,
        data: Vec<u8>,
    },
    Abort(Id),
    Ping,
    Pong,
    /// LAN で 1 メッセージのクリップを受け取った
    Ack(Id),
}

impl Message {
    pub fn encode(&self) -> Vec<u8> {
        match self {
            Message::Hello(h) => [&[1u8][..], &to_json(h)].concat(),
            Message::Clip(h, data) => encode_clip(h, data),
            Message::Begin(h) => [&[3u8][..], &to_json(h)].concat(),
            Message::Chunk { id, index, data } => encode_chunk(id, *index, data),
            Message::Abort(id) => [&[5u8][..], &id.0].concat(),
            Message::Ping => vec![6],
            Message::Pong => vec![7],
            Message::Ack(id) => [&[8u8][..], &id.0].concat(),
        }
    }

    /// 解釈できないものは None。将来の種別が増えても切断しないよう、呼び出し側は読み飛ばす
    pub fn decode(b: &[u8]) -> Option<Self> {
        let (&t, b) = b.split_first()?;
        Some(match t {
            1 => Message::Hello(serde_json::from_slice(b).ok()?),
            2 => {
                let (len, b) = b.split_first_chunk::<4>()?;
                let (h, data) = b.split_at_checked(u32::from_be_bytes(*len) as usize)?;
                let h: Header = serde_json::from_slice(h).ok()?;
                if h.size != data.len() as u64 {
                    return None;
                }
                Message::Clip(h, data.to_vec())
            }
            3 => Message::Begin(serde_json::from_slice(b).ok()?),
            4 => {
                let (id, b) = b.split_first_chunk::<16>()?;
                let (idx, data) = b.split_first_chunk::<4>()?;
                Message::Chunk {
                    id: Id(*id),
                    index: u32::from_be_bytes(*idx),
                    data: data.to_vec(),
                }
            }
            5 => Message::Abort(Id(b.try_into().ok()?)),
            6 => Message::Ping,
            7 => Message::Pong,
            8 => Message::Ack(Id(b.try_into().ok()?)),
            _ => return None,
        })
    }
}

pub fn encode_clip(h: &Header, data: &[u8]) -> Vec<u8> {
    let json = to_json(h);
    let mut out = Vec::with_capacity(5 + json.len() + data.len());
    out.push(2);
    out.extend_from_slice(&(json.len() as u32).to_be_bytes());
    out.extend_from_slice(&json);
    out.extend_from_slice(data);
    out
}

pub fn encode_chunk(id: &Id, index: u32, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(21 + data.len());
    out.push(4);
    out.extend_from_slice(&id.0);
    out.extend_from_slice(&index.to_be_bytes());
    out.extend_from_slice(data);
    out
}

fn to_json<T: Serialize>(v: &T) -> Vec<u8> {
    serde_json::to_vec(v).expect("常に JSON にできる")
}

/// 探索パケット（47 バイト）
#[derive(Debug, PartialEq, Clone, Copy)]
pub struct Discovery {
    pub reply: bool,
    pub id: Id,
    pub port: u16,
}

impl Discovery {
    pub const LEN: usize = 47;

    pub fn encode(&self, keys: &crate::crypto::Keys) -> [u8; Self::LEN] {
        self.encode_with(keys, crate::crypto::random())
    }

    pub fn encode_with(&self, keys: &crate::crypto::Keys, nonce: [u8; 8]) -> [u8; Self::LEN] {
        let mut b = [0u8; Self::LEN];
        b[..4].copy_from_slice(b"CFD1");
        b[4] = if self.reply { 2 } else { 1 };
        b[5..21].copy_from_slice(&self.id.0);
        b[21..23].copy_from_slice(&self.port.to_be_bytes());
        b[23..31].copy_from_slice(&nonce);
        let mac = keys.discovery_mac(&b[..31]);
        b[31..].copy_from_slice(&mac);
        b
    }

    pub fn decode(b: &[u8], keys: &crate::crypto::Keys) -> Option<Self> {
        if b.len() != Self::LEN || &b[..4] != b"CFD1" || !matches!(b[4], 1 | 2) {
            return None;
        }
        if !crate::crypto::ct_eq(&keys.discovery_mac(&b[..31]), &b[31..]) {
            return None;
        }
        Some(Self {
            reply: b[4] == 2,
            id: Id(b[5..21].try_into().ok()?),
            port: u16::from_be_bytes([b[21], b[22]]),
        })
    }
}
