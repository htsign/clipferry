use crate::crypto::random;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use url::Url;

/// 端末間で共有する情報。リンクの文字列または QR コードで受け渡す
#[derive(Clone, PartialEq, Debug)]
pub struct Pairing {
    pub secret: [u8; 32],
    pub relay_url: String,
    pub relay_key: String,
}

impl Pairing {
    pub fn generate() -> Self {
        Self {
            secret: random(),
            relay_url: String::new(),
            relay_key: String::new(),
        }
    }

    pub fn to_link(&self) -> String {
        let mut u = Url::parse("clipferry://pair").expect("固定の URL");
        {
            let mut q = u.query_pairs_mut();
            q.append_pair("v", "1")
                .append_pair("s", &URL_SAFE_NO_PAD.encode(self.secret));
            if !self.relay_url.is_empty() {
                q.append_pair("r", &self.relay_url)
                    .append_pair("k", &self.relay_key);
            }
        }
        u.into()
    }

    pub fn from_link(s: &str) -> Result<Self, &'static str> {
        let u = Url::parse(s.trim()).map_err(|_| "ペアリングリンクの形式ではありません")?;
        if u.scheme() != "clipferry" || u.host_str() != Some("pair") {
            return Err("ペアリングリンクの形式ではありません");
        }
        let get = |k: &str| {
            u.query_pairs()
                .find(|(n, _)| n == k)
                .map(|(_, v)| v.into_owned())
        };
        if get("v").as_deref() != Some("1") {
            return Err("このリンクの形式には対応していません。アプリを更新してください");
        }
        let secret = get("s")
            .and_then(|s| URL_SAFE_NO_PAD.decode(s).ok())
            .and_then(|b| <[u8; 32]>::try_from(b).ok())
            .ok_or("ペアリングリンクが途中で切れています")?;
        Ok(Self {
            secret,
            relay_url: get("r").unwrap_or_default(),
            relay_key: get("k").unwrap_or_default(),
        })
    }
}

/// 中継の URL を WebSocket 用に直す。暗号化しない接続はテスト用に localhost だけ認める
pub fn relay_ws_base(url: &str) -> Result<Url, String> {
    let mut u = parse_relay_url(url).map_err(|_| "中継の URL が正しくありません".to_owned())?;
    let local = matches!(u.host_str(), Some("localhost" | "127.0.0.1"));
    let scheme = match u.scheme() {
        "https" | "wss" => "wss",
        "http" | "ws" if local => "ws",
        _ => return Err("中継の URL は https で始めてください".into()),
    };
    u.set_scheme(scheme)
        .map_err(|_| "中継の URL が正しくありません".to_owned())?;
    Ok(u)
}

fn parse_relay_url(url: &str) -> Result<Url, url::ParseError> {
    let s = url.trim();
    if s.contains("://") {
        Url::parse(s)
    } else {
        Url::parse(&format!("https://{s}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn リンクを往復できる() {
        let mut p = Pairing::generate();
        assert_eq!(Pairing::from_link(&p.to_link()).unwrap(), p);
        p.relay_url = "https://clipferry-relay.example.workers.dev".into();
        p.relay_key = "a+b/c=&d".into();
        assert_eq!(
            Pairing::from_link(&format!("  {}\n", p.to_link())).unwrap(),
            p
        );
        assert!(Pairing::from_link("https://example.com").is_err());
        assert!(Pairing::from_link("clipferry://pair?v=1&s=AAAA").is_err());
    }

    #[test]
    fn 平文の中継はローカルだけ() {
        assert_eq!(relay_ws_base("example.com").unwrap().scheme(), "wss");
        assert_eq!(
            relay_ws_base("http://127.0.0.1:8787").unwrap().scheme(),
            "ws"
        );
        assert!(relay_ws_base("http://example.com").is_err());
    }
}
