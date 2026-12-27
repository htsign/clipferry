//! 2 台ぶんのエンジンを同じマシンで動かし、実際のソケットで確かめる。
//! 中継を使うテストは、環境変数 CLIPFERRY_TEST_RELAY に URL があるときだけ動く（キーは test-key）。

use clipferry_core::clip::Content;
use clipferry_core::crypto::random;
use clipferry_core::{Clip, Engine, Event, Kind, Payload, Settings};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

type Received = Arc<Mutex<Vec<(Arc<Clip>, bool)>>>;

struct Node {
    engine: Engine,
    got: Received,
    /// 最後に通知された中継の受信位置。通知が無ければ起動時の設定の値
    relay_seq: Arc<Mutex<i64>>,
    _dir: tempfile::TempDir,
}

fn port() -> u16 {
    std::net::TcpListener::bind("0.0.0.0:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

fn node(name: &str, secret: [u8; 32], edit: impl FnOnce(&mut Settings)) -> Node {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Settings {
        device_name: name.into(),
        lan_port: port(),
        ..Settings::default()
    };
    edit(&mut s);
    let got = Received::default();
    let g = got.clone();
    let relay_seq = Arc::new(Mutex::new(s.relay_seq));
    let seq = relay_seq.clone();
    let engine = Engine::start(
        s,
        Some(secret),
        "test-key".into(),
        dir.path().into(),
        random(),
        move |e| match e {
            Event::Received { clip, apply } => g.lock().unwrap().push((clip, apply)),
            Event::RelaySeq(n) => *seq.lock().unwrap() = n,
            Event::Changed => {}
        },
    )
    .unwrap();
    Node {
        engine,
        got,
        relay_seq,
        _dir: dir,
    }
}

fn until(what: &str, f: impl Fn() -> bool) {
    let t = Instant::now();
    while !f() {
        assert!(t.elapsed() < Duration::from_secs(20), "時間切れ: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

impl Node {
    fn texts(&self) -> Vec<String> {
        self.got
            .lock()
            .unwrap()
            .iter()
            .filter_map(|(c, _)| c.text().map(str::to_owned))
            .collect()
    }
    fn copy(&self, t: &str) -> bool {
        self.engine.local_copy(Content::Text(t.into())).unwrap()
    }
    fn on_lan(&self) -> usize {
        self.engine
            .snapshot()
            .peers
            .iter()
            .filter(|p| p.lan.is_some())
            .count()
    }
}

fn pair() -> (Node, Node) {
    let secret = random();
    let p = port();
    let a = node("A", secret, |s| s.lan_port = p);
    let b = node("B", secret, |s| {
        s.lan_peers = vec![format!("127.0.0.1:{p}")]
    });
    until("LAN 接続", || a.on_lan() == 1 && b.on_lan() == 1);
    (a, b)
}

#[test]
fn テキストが双方向に届き_送り返しが起きない() {
    let (a, b) = pair();
    assert!(a.copy("こんにちは"));
    until("B が受信", || b.texts() == ["こんにちは"]);
    // B のクリップボードに入った内容を、B の監視が拾っても共有し直さない
    assert!(!b.copy("こんにちは"));
    assert!(b.copy("返事 🎉"));
    until("A が受信", || a.texts() == ["返事 🎉"]);
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(b.texts().len(), 1);
    let h: Vec<_> = b
        .engine
        .snapshot()
        .entries
        .iter()
        .map(|e| e.clip.text().unwrap().to_owned())
        .collect();
    assert_eq!(h, ["返事 🎉", "こんにちは"]);

    // 履歴から選び直すと、相手にも届いて先頭に来る
    let id = b.engine.snapshot().entries[1].id();
    b.engine.reuse(id).unwrap();
    until("A に再送", || a.texts().len() == 2);
    assert_eq!(
        a.engine.snapshot().entries[0].clip.text(),
        Some("こんにちは")
    );
    assert_eq!(a.engine.snapshot().entries.len(), 2);
}

#[test]
fn 大きい画像と入れ子のファイルが壊れずに届く() {
    let (a, b) = pair();
    let img: Vec<u8> = (0..3_000_001u32)
        .map(|i| (i.wrapping_mul(2654435761) >> 24) as u8)
        .collect();
    a.engine
        .local_copy(Content::Image {
            mime: "image/png".into(),
            data: img.clone(),
        })
        .unwrap();
    until("画像", || b.got.lock().unwrap().len() == 1);
    assert_eq!(&b.got.lock().unwrap()[0].0.bytes().unwrap()[..], &img[..]);

    for big in [1000usize, 700_000] {
        let src = tempfile::tempdir().unwrap();
        let top = src.path().join("資料");
        std::fs::create_dir_all(top.join("sub")).unwrap();
        std::fs::write(top.join("空.txt"), "").unwrap();
        std::fs::write(top.join("sub/b.bin"), &img[..big]).unwrap();
        let single = src.path().join("単体.txt");
        std::fs::write(&single, "one").unwrap();
        let n = b.got.lock().unwrap().len();
        a.engine
            .local_copy(Content::Files(vec![top, single]))
            .unwrap();
        until("ファイル", || b.got.lock().unwrap().len() == n + 1);
        let c = b.got.lock().unwrap()[n].0.clone();
        assert_eq!(c.header.kind, Kind::Files);
        let Payload::Files { files, tops } = &c.payload else {
            panic!()
        };
        let names: Vec<_> = tops
            .iter()
            .map(|t| t.file_name().unwrap().to_str().unwrap())
            .collect();
        assert_eq!(names, ["資料", "単体.txt"]);
        let read = |n: &str| std::fs::read(files.iter().find(|f| f.ends_with(n)).unwrap()).unwrap();
        assert_eq!(read("b.bin"), &img[..big]);
        assert_eq!(read("空.txt"), b"");
        assert_eq!(read("単体.txt"), b"one");
    }
    until("進捗表示が消える", || {
        a.engine.snapshot().transfers.is_empty() && b.engine.snapshot().transfers.is_empty()
    });
}

#[test]
fn 鍵が違う相手とは繋がらない() {
    let p = port();
    let a = node("A", random(), |s| s.lan_port = p);
    let b = node("B", random(), |s| {
        s.lan_peers = vec![format!("127.0.0.1:{p}")]
    });
    std::thread::sleep(Duration::from_secs(2));
    assert_eq!((a.on_lan(), b.on_lan()), (0, 0));
}

#[test]
fn 双方が同時に接続しても一つに落ち着く() {
    let secret = random();
    let (p, q) = (port(), port());
    let a = node("A", secret, |s| {
        (s.lan_port, s.lan_peers) = (p, vec![format!("127.0.0.1:{q}")])
    });
    let b = node("B", secret, |s| {
        (s.lan_port, s.lan_peers) = (q, vec![format!("127.0.0.1:{p}")])
    });
    until("接続", || a.on_lan() == 1 && b.on_lan() == 1);
    std::thread::sleep(Duration::from_millis(500));
    a.copy("x");
    until("届く", || b.texts() == ["x"]);
    b.copy("y");
    until("届く", || a.texts() == ["y"]);
}

#[test]
fn 送信_受信_種類の設定に従う() {
    let (a, b) = pair();
    let secret = random();
    let p = port();
    let c = node("C", secret, |s| (s.lan_port, s.receive) = (p, false));
    let d = node("D", secret, |s| {
        (s.lan_peers, s.share_text) = (vec![format!("127.0.0.1:{p}")], false)
    });
    until("接続", || c.on_lan() == 1);
    d.copy("送らない");
    d.engine
        .local_copy(Content::Image {
            mime: "image/png".into(),
            data: vec![1; 10],
        })
        .unwrap();
    c.copy("受け取らない");
    a.copy("関係ない組には届く");
    until("別の組", || b.texts().len() == 1);
    assert!(c.got.lock().unwrap().is_empty());
    assert!(d.got.lock().unwrap().is_empty());
    assert_eq!(
        c.engine.snapshot().entries.len(),
        1,
        "自分のコピーは共有しなくても履歴に残る"
    );
}

#[test]
fn 繋がったときに最後のクリップを渡し_新しいコピーは上書きしない() {
    let secret = random();
    let p = port();
    let a = node("A", secret, |s| s.lan_port = p);
    a.copy("先にコピー");
    std::thread::sleep(Duration::from_millis(50));
    let b = node("B", secret, |s| {
        s.lan_peers = vec![format!("127.0.0.1:{p}")]
    });
    until("追いつき", || b.texts() == ["先にコピー"]);
    assert!(
        !b.got.lock().unwrap()[0].1,
        "起動前のコピーなので履歴だけに入れる"
    );
}

#[test]
fn 鍵が同じなら中継の接続先が変わったときだけ受信位置を最初に戻す() {
    for (name, url, want) in [
        ("表記だけが違う同じ接続先", "https://relay.example/", 7),
        ("別の接続先", "https://other.example", -1),
    ] {
        let secret = random();
        let a = node("A", secret, |s| {
            (s.lan_enabled, s.relay_url, s.relay_seq) = (false, "https://relay.example".into(), 7)
        });

        a.engine.configure(
            Settings {
                lan_enabled: false,
                relay_url: url.into(),
                ..Settings::default()
            },
            Some(secret),
            "test-key".into(),
        );

        assert_eq!(*a.relay_seq.lock().unwrap(), want, "{name}");
    }
}

fn relay() -> Option<String> {
    std::env::var("CLIPFERRY_TEST_RELAY").ok()
}

#[test]
fn 中継経由で届き_切断中の分も後から届く() {
    let Some(url) = relay() else { return };
    let secret = random();
    let cfg = |s: &mut Settings| {
        (s.lan_enabled, s.relay_enabled, s.relay_url) = (false, true, url.clone())
    };
    let a = node("A", secret, cfg);
    let b = node("B", secret, cfg);
    let ready = |n: &Node, name: &str| {
        n.engine
            .snapshot()
            .peers
            .iter()
            .any(|p| p.relay && p.name == name)
    };
    until("中継で相手が見える", || {
        ready(&a, "B") && ready(&b, "A")
    });
    a.copy("WAN こんにちは");
    until("中継で受信", || b.texts() == ["WAN こんにちは"]);

    let big: Vec<u8> = (0..1_500_000u32).map(|i| (i * 7) as u8).collect();
    a.engine
        .local_copy(Content::Image {
            mime: "image/png".into(),
            data: big.clone(),
        })
        .unwrap();
    until("分割した画像", || b.got.lock().unwrap().len() == 2);
    assert_eq!(&b.got.lock().unwrap()[1].0.bytes().unwrap()[..], &big[..]);

    // B の代わりに、同じ受信位置を持つ C が後から来る
    let c0 = node("C", secret, cfg);
    until("C が接続", || ready(&a, "C"));
    let c_id = a
        .engine
        .snapshot()
        .peers
        .iter()
        .find(|p| p.name == "C")
        .unwrap()
        .id;
    std::thread::sleep(Duration::from_millis(300));
    drop(c0);
    until("C が切断", || !ready(&a, "C"));
    a.copy("留守の間 1");
    a.copy("留守の間 2");
    until("B が受信", || b.texts().len() == 3);
    let c = node("C", secret, |s| {
        cfg(s);
        s.device_id = c_id;
        s.relay_seq = 1;
    });
    until("預かり分", || c.texts() == ["留守の間 1", "留守の間 2"]);
    let bad = node("X", secret, cfg);
    bad.engine.configure(
        Settings {
            relay_enabled: true,
            relay_url: url.clone(),
            lan_enabled: false,
            ..Settings::default()
        },
        Some(secret),
        "wrong".into(),
    );
    until(
        "キー違いの表示",
        || matches!(bad.engine.snapshot().relay, clipferry_core::RelayStatus::Error(e) if e.contains("アクセスキー")),
    );
}

#[test]
fn lan_と中継の両方で繋がっても二重に届かない() {
    let Some(url) = relay() else { return };
    let secret = random();
    let p = port();
    let a = node("A", secret, |s| {
        (s.lan_port, s.relay_enabled, s.relay_url) = (p, true, url.clone())
    });
    let b = node("B", secret, |s| {
        (s.lan_peers, s.relay_enabled, s.relay_url) =
            (vec![format!("127.0.0.1:{p}")], true, url.clone())
    });
    let both = |n: &Node| {
        n.engine
            .snapshot()
            .peers
            .iter()
            .any(|p| p.relay && p.lan.is_some())
    };
    until("両方で接続", || both(&a) && both(&b));
    for i in 0..5 {
        a.copy(&format!("t{i}"));
    }
    a.engine
        .local_copy(Content::Image {
            mime: "image/png".into(),
            data: vec![9; 800_000],
        })
        .unwrap();
    until("受信", || b.got.lock().unwrap().len() >= 6);
    std::thread::sleep(Duration::from_millis(800));
    assert_eq!(b.got.lock().unwrap().len(), 6);
}
