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

/// 中継の URL から、認証情報を含み得る部分（ユーザー名、パスワード、クエリ、フラグメント）を除いて返す
/// 除く部分が無ければ、前後の空白だけを除いた文字列を返す
/// 除いたときは、スキームが無ければ `https://` を補い、末尾の `/` を付けない
/// URL として読めないか、認証情報を分けられなければ `None`
pub fn strip_relay_credentials(url: &str) -> Option<String> {
    let s = url.trim();
    let u = parse_relay_url(s).ok()?;
    // `https:/user:pass@…` のような書き間違いでは、認証情報がパスに入る
    if !s.contains("://") && u.path().contains('@') {
        return None;
    }
    // 表記が変わると、取り込んだ端末が中継へ繋ぎ直す
    if u.username().is_empty()
        && u.password().is_none()
        && u.query().is_none()
        && u.fragment().is_none()
    {
        return Some(s.to_owned());
    }
    without_credentials(u)
}

/// 中継の URL が実際に指す接続先を、ユーザー名、パスワード、クエリ、フラグメントを除いて返す
/// スキームが無ければ `https://` を補い、末尾の `/` を付けない
/// `https:/user:pass@…` のような書き間違いでパスに入った認証情報は残る
/// URL として読めないか、認証情報を分けられなければ、前後の空白だけを除いて返す
/// その場合は認証情報、クエリ、フラグメントが残る
/// `wss` は `https` に、`ws` は `http` に揃える。どちらも繋がる相手は同じになる
pub fn relay_destination(url: &str) -> String {
    parse_relay_url(url)
        .ok()
        .and_then(|mut u| {
            match u.scheme() {
                "wss" => u.set_scheme("https").ok()?,
                "ws" => u.set_scheme("http").ok()?,
                _ => {}
            }
            without_credentials(u)
        })
        .unwrap_or_else(|| url.trim().to_owned())
}

fn without_credentials(mut u: Url) -> Option<String> {
    u.set_username("").ok()?;
    u.set_password(None).ok()?;
    u.set_query(None);
    u.set_fragment(None);
    Some(u.as_str().trim_end_matches('/').to_owned())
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

    #[test]
    fn 中継の接続先は_websocket_のスキームで書いても同じになる() {
        for (case, url, want) in [
            (
                "https と同じ相手に繋がる wss",
                "wss://relay.example.com",
                "https://relay.example.com",
            ),
            (
                "http と同じ相手に繋がる ws",
                "ws://localhost:8787",
                "http://localhost:8787",
            ),
        ] {
            assert_eq!(relay_destination(url), want, "{case}");
        }
    }
}
