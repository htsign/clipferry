//! Android 版と共有するテストベクトル。値を変えたら `UPDATE_VECTORS=1 cargo test` で書き直す

use clipferry_core::crypto::{Keys, Sealer, Stream, hex, unhex};
use clipferry_core::proto::{Discovery, Message};
use clipferry_core::{Header, Id, Kind, Pairing};

#[test]
fn test_vectors() {
    let bytes = |start: u8, n: usize| {
        (0..n)
            .map(|i| start.wrapping_add(i as u8))
            .collect::<Vec<u8>>()
    };
    let secret: [u8; 32] = bytes(0, 32).try_into().unwrap();
    let (c, s): ([u8; 32], [u8; 32]) = (
        bytes(100, 32).try_into().unwrap(),
        bytes(200, 32).try_into().unwrap(),
    );
    let keys = Keys::new(&secret);
    let (c2s, s2c) = keys.lan_session(&c, &s);
    let plain = "clipferry テスト".as_bytes();
    let mut st = Stream::new(&c2s);
    let id = Id(unhex("00112233445566778899aabbccddeeff").unwrap());
    let p = Pairing {
        secret,
        relay_url: "https://relay.example.workers.dev".into(),
        relay_key: "k+/= あ&".into(),
    };
    let text = "こんにちは";
    let h = Header {
        id,
        origin: Id(secret[..16].try_into().unwrap()),
        origin_name: "PC".into(),
        ts: 1_766_660_000_000,
        kind: Kind::Text,
        items: vec![],
        size: text.len() as u64,
        catchup: false,
    };
    let v = serde_json::json!({
        "secret": hex(&secret),
        "room": hex(&keys.room),
        "relay_token": hex(&keys.relay_token),
        "client_random": hex(&c),
        "server_random": hex(&s),
        "lan_c2s": hex(&c2s),
        "lan_s2c": hex(&s2c),
        "plain": hex(plain),
        "lan_frame0": hex(&st.seal(plain)),
        "lan_frame1": hex(&st.seal(plain)),
        "nonce12": hex(&bytes(50, 12)),
        "relay_frame": hex(&Sealer::relay(&keys).seal_with(bytes(50, 12).try_into().unwrap(), plain)),
        "device_id": id.to_string(),
        "nonce8": hex(&bytes(70, 8)),
        "discovery": hex(&Discovery { reply: true, id, port: 47821 }.encode_with(&keys, bytes(70, 8).try_into().unwrap())),
        "relay_url": p.relay_url,
        "relay_key": p.relay_key,
        "link": p.to_link(),
        "clip_message": hex(&Message::Clip(h, text.into()).encode()),
    });
    let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../docs/test-vectors.json");
    let now = serde_json::to_string_pretty(&v).unwrap() + "\n";
    if std::env::var_os("UPDATE_VECTORS").is_some() {
        std::fs::write(path, &now).unwrap();
    }
    let saved = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
    assert_eq!(
        saved, now,
        "仕様が変わっています。Android 版も直してから UPDATE_VECTORS=1 で更新してください"
    );
}
