use crate::clip::{Id, Kind};
use serde::{Deserialize, Serialize};

pub const DEFAULT_PORT: u16 = 47821;
pub const HISTORY_MAX: usize = 100;

/// 通信と履歴の設定。鍵は別に渡すので、ここには含めない
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub device_id: Id,
    pub device_name: String,

    pub lan_enabled: bool,
    pub lan_port: u16,
    /// 探索が届かない相手（別のサブネットや VPN）の `ホスト[:ポート]`
    pub lan_peers: Vec<String>,

    pub relay_enabled: bool,
    pub relay_url: String,
    /// 相手が切断中のとき、暗号化したまま中継に最大 24 時間預ける
    pub relay_deposit: bool,
    /// 最後に受け取った中継の番号。初回は -1
    pub relay_seq: i64,

    pub history_limit: usize,
    pub history_persist: bool,

    pub send: bool,
    pub receive: bool,
    pub share_text: bool,
    pub share_images: bool,
    pub share_files: bool,
    pub max_mb: u32,
    pub relay_max_mb: u32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            device_id: Id::random(),
            device_name: String::new(),
            lan_enabled: true,
            lan_port: DEFAULT_PORT,
            lan_peers: vec![],
            relay_enabled: false,
            relay_url: String::new(),
            relay_deposit: true,
            relay_seq: -1,
            history_limit: 20,
            history_persist: false,
            send: true,
            receive: true,
            share_text: true,
            share_images: true,
            share_files: true,
            max_mb: 100,
            relay_max_mb: 10,
        }
    }
}

impl Settings {
    pub fn normalize(&mut self) {
        self.history_limit = self.history_limit.clamp(1, HISTORY_MAX);
        self.max_mb = self.max_mb.clamp(1, 2048);
        self.relay_max_mb = self.relay_max_mb.clamp(1, 100);
        if self.lan_port == 0 {
            self.lan_port = DEFAULT_PORT;
        }
        self.lan_peers.retain(|p| !p.trim().is_empty());
    }

    pub fn shares(&self, k: Kind) -> bool {
        match k {
            Kind::Text => self.share_text,
            Kind::Image => self.share_images,
            Kind::Files => self.share_files,
        }
    }

    pub fn max_bytes(&self) -> u64 {
        u64::from(self.max_mb) * 1024 * 1024
    }

    pub fn relay_max_bytes(&self) -> u64 {
        u64::from(self.relay_max_mb.min(self.max_mb)) * 1024 * 1024
    }

    /// 変わったら通信を繋ぎ直す必要がある項目が同じか
    pub fn same_network(&self, o: &Self) -> bool {
        self.device_id == o.device_id
            && self.device_name == o.device_name
            && self.lan_enabled == o.lan_enabled
            && self.lan_port == o.lan_port
            && self.lan_peers == o.lan_peers
            && self.relay_enabled == o.relay_enabled
            && self.relay_url == o.relay_url
    }
}
