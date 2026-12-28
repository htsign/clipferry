//! 中継への TLS の接続に失敗したときに画面に出す状態を確かめる
//! 信頼する CA を環境変数 SSL_CERT_FILE で差し替えるため、それが効く Linux でだけ動く
//!
//! relay_tls/ のファイルは全てテスト専用で、次の手順で作った（鍵は P-256）
//! - test-only-server.{crt,key}.der: `openssl req -newkey ec` で鍵と CSR を作り、`openssl ca -selfsign` で
//!   自己署名の証明書にした。CA:FALSE、DNS:localhost、期限は 2000 年から 2100 年まで。鍵は `openssl pkcs8 -topk8` で DER にした
//! - test-only-unrelated-ca.crt: `openssl req -x509` で作った、サーバーの証明書と無関係な CA。鍵は捨てた
#![cfg(target_os = "linux")]

use clipferry_core::crypto::random;
use clipferry_core::{Engine, Event, RelayStatus, Settings};
use rustls::pki_types::PrivatePkcs8KeyDer;
use rustls::{ServerConfig, ServerConnection};
use std::net::TcpListener;
use std::process::Command;
use std::sync::{Arc, mpsc};
use std::time::Duration;

const CHILD: &str = "CLIPFERRY_TEST_RELAY_TLS_CHILD";

/// `test` という名前のテストを、信頼する CA を `ca_file` だけにした別プロセスで動かし直し、その中で `body` を実行する
///
/// 環境変数はプロセス全体に効くので、並行して動く他のテストに影響しないように分ける
fn with_ca_file(test: &str, ca_file: &str, body: impl FnOnce()) {
    if std::env::var_os(CHILD).is_some() {
        return body();
    }
    let out = Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--nocapture"])
        .env(CHILD, "1")
        .env("SSL_CERT_FILE", ca_file)
        .env_remove("SSL_CERT_DIR")
        .output()
        .unwrap();
    let log = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success() && log.contains("1 passed"),
        "{log}{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

/// 中継に繋ごうとして、最初に出たエラーの文言
fn relay_error(url: &str) -> String {
    let dir = tempfile::tempdir().unwrap();
    let (tx, changed) = mpsc::channel();
    let engine = Engine::start(
        Settings {
            lan_enabled: false,
            relay_enabled: true,
            relay_url: url.into(),
            ..Settings::default()
        },
        Some(random()),
        "test-key".into(),
        dir.path().into(),
        random(),
        move |e| {
            if let Event::Changed = e {
                let _ = tx.send(());
            }
        },
    )
    .unwrap();
    loop {
        if let RelayStatus::Error(e) = engine.snapshot().relay {
            return e;
        }
        changed
            .recv_timeout(Duration::from_secs(20))
            .expect("時間切れ: 中継のエラー");
    }
}

/// 信頼されない証明書を出す TLS のサーバーを立て、ポート番号を返す
fn untrusted_server() -> u16 {
    // relay.rs と同じ理由で ring を使う
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let cert = include_bytes!("relay_tls/test-only-server.crt.der");
    let key = include_bytes!("relay_tls/test-only-server.key.der");
    let config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![cert.as_slice().into()],
            PrivatePkcs8KeyDer::from(key.as_slice()).into(),
        )
        .unwrap();
    let config = Arc::new(config);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || {
        for socket in listener.incoming() {
            let mut tls = ServerConnection::new(config.clone()).unwrap();
            // 相手が証明書を拒むので、必ず失敗する
            let _ = tls.complete_io(&mut socket.unwrap());
        }
    });
    port
}

#[test]
fn 信頼できる_ca_が無ければ_tls_の接続だけが準備で止まる() {
    with_ca_file(
        "信頼できる_ca_が無ければ_tls_の接続だけが準備で止まる",
        "/dev/null",
        || {
            for (case, url, want) in [
                (
                    "TLS",
                    "https://localhost:1",
                    "証明書を検証する準備に失敗しました",
                ),
                ("平文", "http://127.0.0.1:1", "中継に接続できません: "),
            ] {
                let got = relay_error(url);

                assert!(got.contains(want), "{case}: {got}");
            }
        },
    );
}

#[test]
fn サーバー証明書を信頼できなければ理由が状態に出る() {
    with_ca_file(
        "サーバー証明書を信頼できなければ理由が状態に出る",
        concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/relay_tls/test-only-unrelated-ca.crt"
        ),
        || {
            let port = untrusted_server();

            let got = relay_error(&format!("https://localhost:{port}"));

            assert_eq!(
                got,
                "中継に接続できません（サーバー証明書を信頼できません）"
            );
        },
    );
}
