//! clipferry の通信・暗号化・履歴。OS に依存する処理は含まない。
//! 仕様は docs/PROTOCOL.md を参照。

pub mod clip;
pub mod crypto;
pub mod engine;
pub mod history;
mod lan;
pub mod pairing;
pub mod proto;
mod receive;
mod relay;
pub mod settings;

pub use clip::{Clip, Header, Id, Item, Kind, Payload};
pub use engine::{Engine, Event, LanStatus, PeerInfo, RelayStatus, Snapshot, Transfer};
pub use history::Entry;
pub use pairing::Pairing;
pub use settings::Settings;

/// 現在時刻（UNIX ミリ秒）
pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}
