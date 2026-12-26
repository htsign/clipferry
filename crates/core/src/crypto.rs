use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};

#[derive(Debug)]
pub struct CryptoError;

impl std::fmt::Display for CryptoError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("復号できません（ペアリングキーが違うか、データが壊れています）")
    }
}
impl std::error::Error for CryptoError {}

pub fn random<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::fill(&mut b).expect("OS の乱数を取得できない");
    b
}

pub fn hex(b: &[u8]) -> String {
    use std::fmt::Write;
    b.iter()
        .fold(String::with_capacity(b.len() * 2), |mut s, x| {
            let _ = write!(s, "{x:02x}");
            s
        })
}

pub fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    let b = s.as_bytes();
    if b.len() != N * 2 || !b.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let mut out = [0u8; N];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}

fn derive<const N: usize>(ikm: &[u8], salt: Option<&[u8]>, info: &str) -> [u8; N] {
    let mut out = [0u8; N];
    Hkdf::<Sha256>::new(salt, ikm)
        .expand(info.as_bytes(), &mut out)
        .expect("HKDF の出力長が範囲外");
    out
}

/// ペアリングキーから導出した鍵一式
#[derive(Clone)]
pub struct Keys {
    pub room: [u8; 16],
    pub relay_token: [u8; 32],
    pub e2e: [u8; 32],
    pub lan: [u8; 32],
    pub discovery: [u8; 32],
}

impl Keys {
    pub fn new(secret: &[u8; 32]) -> Self {
        Self {
            room: derive(secret, None, "clipferry/1 room"),
            relay_token: derive(secret, None, "clipferry/1 relay-token"),
            e2e: derive(secret, None, "clipferry/1 e2e"),
            lan: derive(secret, None, "clipferry/1 lan"),
            discovery: derive(secret, None, "clipferry/1 discovery"),
        }
    }

    pub fn discovery_mac(&self, data: &[u8]) -> [u8; 16] {
        let mut mac = <Hmac<Sha256> as hmac::KeyInit>::new_from_slice(&self.discovery)
            .expect("HMAC は任意長の鍵を受け付ける");
        mac.update(data);
        let full = mac.finalize().into_bytes();
        let mut out = [0u8; 16];
        out.copy_from_slice(&full[..16]);
        out
    }

    /// (接続側→受け側, 受け側→接続側)
    pub fn lan_session(&self, client: &[u8; 32], server: &[u8; 32]) -> ([u8; 32], [u8; 32]) {
        let salt = [client.as_slice(), server.as_slice()].concat();
        (
            derive(&self.lan, Some(&salt), "clipferry/1 c2s"),
            derive(&self.lan, Some(&salt), "clipferry/1 s2c"),
        )
    }
}

pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// nonce を毎回乱数で作り、先頭に付ける形式（中継・ディスク保存用）
pub struct Sealer {
    cipher: Aes256Gcm,
    aad: Vec<u8>,
}

impl Sealer {
    pub fn new(key: &[u8; 32], aad: impl Into<Vec<u8>>) -> Self {
        Self {
            cipher: Aes256Gcm::new_from_slice(key).expect("鍵長は 32"),
            aad: aad.into(),
        }
    }

    pub fn relay(keys: &Keys) -> Self {
        Self::new(&keys.e2e, format!("clipferry/1 relay {}", hex(&keys.room)))
    }

    pub fn seal(&self, plain: &[u8]) -> Vec<u8> {
        self.seal_with(random::<12>(), plain)
    }

    pub fn seal_with(&self, nonce: [u8; 12], plain: &[u8]) -> Vec<u8> {
        let ct = self
            .cipher
            .encrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: plain,
                    aad: &self.aad,
                },
            )
            .expect("AES-GCM の暗号化に失敗");
        [nonce.as_slice(), &ct].concat()
    }

    pub fn open(&self, sealed: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let (nonce, ct) = sealed.split_at_checked(12).ok_or(CryptoError)?;
        let nonce: [u8; 12] = nonce.try_into().map_err(|_| CryptoError)?;
        self.cipher
            .decrypt(
                &Nonce::from(nonce),
                Payload {
                    msg: ct,
                    aad: &self.aad,
                },
            )
            .map_err(|_| CryptoError)
    }
}

/// nonce をカウンターで進める形式（LAN のセッション用）。並べ替えと再送を検出できる
pub struct Stream {
    cipher: Aes256Gcm,
    counter: u64,
}

impl Stream {
    pub fn new(key: &[u8; 32]) -> Self {
        Self {
            cipher: Aes256Gcm::new_from_slice(key).expect("鍵長は 32"),
            counter: 0,
        }
    }

    fn nonce(&mut self) -> Nonce<aes_gcm::aead::consts::U12> {
        let mut n = [0u8; 12];
        n[4..].copy_from_slice(&self.counter.to_be_bytes());
        self.counter += 1;
        Nonce::from(n)
    }

    pub fn seal(&mut self, plain: &[u8]) -> Vec<u8> {
        let n = self.nonce();
        self.cipher
            .encrypt(&n, plain)
            .expect("AES-GCM の暗号化に失敗")
    }

    pub fn open(&mut self, ct: &[u8]) -> Result<Vec<u8>, CryptoError> {
        let n = self.nonce();
        self.cipher.decrypt(&n, ct).map_err(|_| CryptoError)
    }
}
