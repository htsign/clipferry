//! 画面なしの端末。相互接続の確認に使う。
//!   cargo run --example peer -- '<ペアリングリンク>' <名前> <ポート> [接続先...]
//! 標準入力に `text 内容` / `file パス` / `image パス` / `peers` を書く。

use clipferry_core::clip::Content;
use clipferry_core::{Engine, Event, Pairing, Payload, Settings};
use std::io::BufRead;

fn main() {
    let a: Vec<String> = std::env::args().skip(1).collect();
    let p = Pairing::from_link(&a[0]).expect("リンク");
    let s = Settings {
        device_name: a[1].clone(),
        lan_port: a[2].parse().expect("ポート"),
        lan_peers: a[3..].to_vec(),
        relay_enabled: !p.relay_url.is_empty(),
        relay_url: p.relay_url.clone(),
        ..Settings::default()
    };
    let dir = std::env::temp_dir().join(format!("clipferry-peer-{}", std::process::id()));
    let e = Engine::start(
        s,
        Some(p.secret),
        p.relay_key,
        dir,
        clipferry_core::crypto::random(),
        |e| {
            if let Event::Received { clip, apply } = e {
                let h = &clip.header;
                let body = match (&clip.payload, clip.text()) {
                    (_, Some(t)) => t.to_owned(),
                    (Payload::Bytes(b), _) => {
                        clipferry_core::crypto::hex(&clipferry_core::crypto::sha256(b))
                    }
                    (Payload::Files { files, .. }, _) => files
                        .iter()
                        .map(|f| {
                            let b = std::fs::read(f).unwrap_or_default();
                            let sum =
                                clipferry_core::crypto::hex(&clipferry_core::crypto::sha256(&b));
                            format!(
                                "{}={sum}",
                                f.file_name().unwrap_or_default().to_string_lossy()
                            )
                        })
                        .collect::<Vec<_>>()
                        .join(","),
                };
                println!(
                    "RECV {:?} from={} apply={apply} {body}",
                    h.kind, h.origin_name
                );
            }
        },
    )
    .expect("起動");
    for line in std::io::stdin().lock().lines().map_while(Result::ok) {
        let (cmd, arg) = line.split_once(' ').unwrap_or((&line, ""));
        let c = match cmd {
            "text" => Content::Text(arg.into()),
            "file" => Content::Files(vec![arg.into()]),
            "image" => Content::Image {
                mime: "image/png".into(),
                data: std::fs::read(arg).expect("画像"),
            },
            "peers" => {
                for p in e.snapshot().peers {
                    println!(
                        "PEER {} {} lan={:?} relay={}",
                        p.name, p.platform, p.lan, p.relay
                    );
                }
                continue;
            }
            _ => continue,
        };
        println!("SENT {:?}", e.local_copy(c));
    }
}
