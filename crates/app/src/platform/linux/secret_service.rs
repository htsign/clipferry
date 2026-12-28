use super::vault::{Create, Find, MasterStore};
use secret_service::{EncryptionType, Error, SecretService as Service};
use std::cell::{Cell, OnceCell};
use std::collections::HashMap;
use std::future::Future;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;

/// Secret Service (gnome-keyring 等) を使う、マスター鍵の保管先
pub struct SecretService {
    limit: Duration,
    /// 待つのをやめる時刻。無ければ次の問い合わせで決める
    deadline: Cell<Option<Instant>>,
    runtime: OnceCell<Runtime>,
    /// 全ての問い合わせで使う接続
    /// 提供側には、項目を作った接続にしか中身を読ませないものがある
    service: OnceCell<Service<'static>>,
}

impl SecretService {
    /// `limit` は最初の問い合わせから数えた時間の上限
    /// 上限を過ぎた後の問い合わせは全て失敗する
    /// ロックの解除かコレクションの作成を頼んだときは、提供側が返事をした後の最初の問い合わせから数え直す
    pub fn new(limit: Duration) -> Self {
        Self {
            limit,
            deadline: Cell::new(None),
            runtime: OnceCell::new(),
            service: OnceCell::new(),
        }
    }

    /// `query` を期限まで実行する。接続できないか期限が来たら、理由を `report_unavailable` に渡す
    fn run<T>(
        &self,
        query: impl AsyncFnOnce(&Service<'static>) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let deadline = self.deadline();
        self.block_on(within(deadline, async {
            query(self.service().await?).await
        }))
    }

    fn deadline(&self) -> Instant {
        let deadline = self
            .deadline
            .get()
            .unwrap_or_else(|| Instant::now() + self.limit);
        self.deadline.set(Some(deadline));
        deadline
    }

    /// `future` をランタイムで終わりまで動かす。接続できないか時間切れなら、理由を `report_unavailable` に渡す
    fn block_on<T>(&self, future: impl Future<Output = Result<T, Failure>>) -> Result<T, Failure> {
        let result = self.runtime().and_then(|runtime| runtime.block_on(future));
        if let Err(Failure::NoProvider(reason)) = &result {
            report_unavailable(reason);
        }
        result
    }

    /// 接続してから `request` で提供側に頼む。できたら true。できなければ `what` と理由を標準エラーに書く
    ///
    /// 接続は期限で打ち切る。`request` は、渡された期限を使うかを自分で決める
    fn ask(
        &self,
        what: &str,
        request: impl AsyncFnOnce(&Service<'static>, Instant) -> Result<(), Failure>,
    ) -> bool {
        let deadline = self.deadline();
        let result = self.block_on(async {
            let service = within(deadline, self.service()).await?;
            request(service, deadline).await
        });
        // 利用者の返事を待った時間のせいで、後の問い合わせが時間切れにならないようにする
        self.deadline.set(None);
        if let Err(Failure::Query(e)) = &result {
            report(what, &e.to_string());
        }
        result.is_ok()
    }

    /// 全ての問い合わせで使う接続。無ければ繋ぐ
    async fn service(&self) -> Result<&Service<'static>, Failure> {
        if let Some(service) = self.service.get() {
            return Ok(service);
        }
        let service = connect().await?;
        Ok(self.service.get_or_init(|| service))
    }

    /// 接続を動かすランタイム。無ければ作る
    fn runtime(&self) -> Result<&Runtime, Failure> {
        if let Some(runtime) = self.runtime.get() {
            return Ok(runtime);
        }
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .map_err(|e| Failure::NoProvider(e.to_string()))?;
        Ok(self.runtime.get_or_init(|| runtime))
    }
}

impl Drop for SecretService {
    fn drop(&mut self) {
        let Some(runtime) = self.runtime.take() else {
            return;
        };
        self.service.take();
        // ランタイムをそのまま破棄すると、終わらないブロッキング処理 (名前解決等) を待ち続ける
        runtime.shutdown_background();
    }
}

/// 問い合わせの失敗
enum Failure {
    /// 接続できないか、時間内に応答が無い
    NoProvider(String),
    /// 接続した後の失敗
    Query(Error),
}

impl From<Error> for Failure {
    fn from(e: Error) -> Self {
        Self::Query(e)
    }
}

fn report_unavailable(reason: &str) {
    report("Secret Service を使えません", reason);
}

/// `what` と `reason` を標準エラーに 1 行で書く
/// このプロセスで最後に書いた行と同じなら、何も書かない
/// 自動の再試行で同じ行が並ばないようにする
fn report(what: &str, reason: &str) {
    static LAST: Mutex<String> = Mutex::new(String::new());
    let line = format!("{what}: {}", reason.replace('\n', " "));
    let mut last = LAST.lock().unwrap_or_else(PoisonError::into_inner);
    if *last != line {
        eprintln!("{line}");
        *last = line;
    }
}

async fn within<T>(
    deadline: Instant,
    query: impl Future<Output = Result<T, Failure>>,
) -> Result<T, Failure> {
    tokio::time::timeout_at(deadline.into(), query)
        .await
        .unwrap_or_else(|_| Err(Failure::NoProvider("時間内に応答がありません".into())))
}

async fn connect() -> Result<Service<'static>, Failure> {
    Service::connect(EncryptionType::Dh)
        .await
        .map_err(|e| Failure::NoProvider(e.to_string()))
}

/// 項目を探すときに指定する属性
fn search_attributes(id: &str) -> HashMap<&str, &str> {
    HashMap::from([("application", "clipferry"), ("id", id)])
}

/// 項目を作るときに付ける属性
fn item_attributes(id: &str) -> HashMap<&str, &str> {
    let mut attributes = search_attributes(id);
    attributes.insert("xdg:schema", "jp.htsign.clipferry.MasterKey");
    attributes
}

async fn find(service: &Service<'_>, id: &str) -> Result<Find, Failure> {
    let found = service.search_items(search_attributes(id)).await?;
    if let Some(item) = found.unlocked.first() {
        let secret = item.get_secret().await?;
        return Ok(secret.try_into().map_or(Find::Missing, Find::Key));
    }
    if !found.locked.is_empty() {
        return Ok(Find::Locked);
    }
    // ロック中は項目を検索結果に含めない提供側があり得るので、項目が無いと決める前に確かめる
    Ok(match service.get_default_collection().await {
        Ok(collection) if collection.is_locked().await? => Find::Locked,
        Ok(_) | Err(Error::NoResult) => Find::Missing,
        Err(e) => return Err(e.into()),
    })
}

async fn create(service: &Service<'_>, id: &str, key: &[u8; 32]) -> Result<Create, Failure> {
    let collection = match service.get_default_collection().await {
        Err(Error::NoResult) => return Ok(Create::NoCollection),
        other => other?,
    };
    // ロック中のまま作ろうとすると、提供側が解錠の画面を求めることがある
    if collection.is_locked().await? {
        return Ok(Create::Locked);
    }
    collection
        .create_item(
            "Clipferry",
            item_attributes(id),
            key,
            false,
            "application/octet-stream",
        )
        .await?;
    Ok(Create::Done)
}

/// `id` の項目のロックの解除を頼む。項目が見つからなければ、既定のコレクションの解除を頼む
///
/// 解除するものを探す問い合わせは `deadline` で打ち切る
/// 解除を頼んだ後は、提供側の画面で利用者が返事をするまで打ち切らずに待つ
async fn unlock(service: &Service<'_>, id: &str, deadline: Instant) -> Result<(), Failure> {
    let found = within(deadline, async {
        Ok(service.search_items(search_attributes(id)).await?)
    })
    .await?;
    if let Some(item) = found.locked.first() {
        item.unlock().await?;
    } else if found.unlocked.is_empty() {
        unlock_default(service, deadline).await?;
    }
    Ok(())
}

/// 既定のコレクションのロックの解除を頼む。期限の扱いは `unlock` と同じ
async fn unlock_default(service: &Service<'_>, deadline: Instant) -> Result<(), Failure> {
    let collection = within(deadline, async {
        Ok(service.get_default_collection().await?)
    })
    .await?;
    collection.unlock().await?;
    Ok(())
}

/// 既定のコレクションの作成を頼む
///
/// 依頼と提供側の画面の返事待ちが 1 つの呼び出しなので、期限で打ち切らない
async fn create_default(service: &Service<'_>) -> Result<(), Failure> {
    service.create_collection("Default", "default").await?;
    Ok(())
}

async fn delete(service: &Service<'_>, id: &str) -> Result<(), Failure> {
    for item in service.search_items(search_attributes(id)).await?.unlocked {
        item.delete().await?;
    }
    Ok(())
}

impl MasterStore for SecretService {
    fn find(&self, id: &str) -> Find {
        self.run(async |service| find(service, id).await)
            .unwrap_or_else(|failure| {
                Find::NoProvider(match failure {
                    Failure::NoProvider(reason) => reason,
                    // 画面には「繋がりません」としか出ないので、ここでも理由を書く
                    Failure::Query(e) => {
                        let reason = e.to_string();
                        report_unavailable(&reason);
                        reason
                    }
                })
            })
    }

    fn create(&self, id: &str, key: &[u8; 32]) -> Create {
        self.run(async |service| create(service, id, key).await)
            .unwrap_or_else(|failure| match failure {
                Failure::NoProvider(reason) => Create::NoProvider(reason),
                Failure::Query(e) => Create::Failed(e.to_string()),
            })
    }

    fn delete(&self, id: &str) {
        let _ = self.run(async |service| delete(service, id).await);
    }

    fn unlock(&self, id: &str) -> bool {
        self.ask(
            "ロックを解除できません",
            async |service, deadline| unlock(service, id, deadline).await,
        )
    }

    fn unlock_default(&self) -> bool {
        self.ask(
            "ロックを解除できません",
            async |service, deadline| unlock_default(service, deadline).await,
        )
    }

    fn create_default(&self) -> bool {
        self.ask(
            "コレクションを作成できません",
            async |service, _| create_default(service).await,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clipferry_core::crypto::hex;
    use std::os::unix::net::UnixListener;
    use std::path::Path;
    use std::process::Command;
    use std::sync::mpsc::{self, RecvTimeoutError};

    const CHILD: &str = "CLIPFERRY_TEST_SECRET_SERVICE_CHILD";
    const LIMIT: Duration = Duration::from_secs(5);
    const ID: &str = "00112233445566778899aabbccddeeff";
    const OTHER_ID: &str = "ffeeddccbbaa99887766554433221100";
    const KEY: [u8; 32] = [7; 32];

    /// 既定のコレクションを作って解錠する
    const UNLOCKED: &str =
        "printf %s testpw | gnome-keyring-daemon --foreground --unlock --components=secrets";
    /// 既定のコレクションを作らない
    const NO_COLLECTION: &str = "gnome-keyring-daemon --foreground --components=secrets";

    /// `command` に引数を足して実行し、このモジュールの `test` という名前のテストだけを別プロセスで動かす
    fn rerun(command: &mut Command, test: &str) {
        let (_, module) = module_path!().split_once("::").unwrap();
        let out = command
            .args([&format!("{module}::{test}"), "--exact", "--nocapture"])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let log = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && log.contains("1 passed"),
            "{log}{}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// `test` という名前のテストを、セッションバスを `socket` にした別プロセスで動かし直し、その中で `body` を実行する
    ///
    /// 環境変数はプロセス全体に効くので、並行して動く他のテストに影響しないように分ける
    fn with_bus(test: &str, socket: &Path, body: impl FnOnce()) {
        if std::env::var_os(CHILD).is_some() {
            return body();
        }
        rerun(
            Command::new(std::env::current_exe().unwrap()).env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}", socket.display()),
            ),
            test,
        );
    }

    /// `test` という名前のテストを、`start` で起動した空の gnome-keyring だけが見える別プロセスで動かし直し、
    /// その中で `body` を実行する。環境変数 CLIPFERRY_TEST_KEYRING が無ければ何もしない
    ///
    /// バスとフォルダーをテストごとに新しくするので、利用者のキーリングにも並行して動く他のテストにも影響しない
    fn with_keyring(test: &str, start: &str, body: impl FnOnce()) {
        if std::env::var_os(CHILD).is_some() {
            return body();
        }
        if std::env::var_os("CLIPFERRY_TEST_KEYRING").is_none() {
            return;
        }
        let dirs = [
            "HOME",
            "XDG_RUNTIME_DIR",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
        ]
        .map(|name| (name, tempfile::tempdir().unwrap()));
        // gnome-keyring-daemon はバスが終了しても残ることがあるので、シェルから止める
        let script = format!(
            r#"{start} >/dev/null &
            trap 'kill $!; wait' EXIT
            gdbus wait --session --timeout 10 org.freedesktop.secrets && "$0" "$@""#
        );
        rerun(
            Command::new("dbus-run-session")
                .args(["--", "sh", "-c", &script])
                .arg(std::env::current_exe().unwrap())
                .envs(dirs.iter().map(|(name, dir)| (name, dir.path())))
                // 残っていると、XDG_RUNTIME_DIR を変えても利用者のデーモンに繋がる
                .env_remove("GNOME_KEYRING_CONTROL")
                // 残っていると、利用者の画面に解除や作成の画面が出る
                .env_remove("DISPLAY")
                .env_remove("WAYLAND_DISPLAY"),
            test,
        );
    }

    /// Secret Service の `method` を直に呼び、gdbus の形式の返り値を得る
    fn call(method: &str, arg: &str) -> String {
        let out = Command::new("gdbus")
            .args(["call", "--session", "--dest", "org.freedesktop.secrets"])
            .args(["--object-path", "/org/freedesktop/secrets", "--method"])
            .arg(format!("org.freedesktop.Secret.Service.{method}"))
            .arg(arg)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    }

    fn lock_default_collection() {
        let alias = call("ReadAlias", "default");
        let path = alias.split('\'').nth(1).unwrap();
        assert_eq!(
            call("Lock", &format!("['{path}']")),
            format!("([objectpath '{path}'], objectpath '/')"),
            "画面を出さずにロックできる"
        );
    }

    /// 既定のコレクションにある `ID` の項目の中身を `secret` にする。項目が無ければ作る
    fn put(secret: &[u8]) {
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap()
            .block_on(async {
                let service = Service::connect(EncryptionType::Plain).await.unwrap();
                let collection = service.get_default_collection().await.unwrap();
                let attributes = HashMap::from([("application", "clipferry"), ("id", ID)]);
                collection
                    .create_item("", attributes, secret, true, "application/octet-stream")
                    .await
                    .unwrap();
            });
    }

    fn find(store: &SecretService, id: &str) -> String {
        match store.find(id) {
            Find::Key(key) => format!("Key({})", hex(&key)),
            Find::Locked => "Locked".into(),
            Find::Missing => "Missing".into(),
            Find::NoProvider(reason) => format!("NoProvider({reason})"),
        }
    }

    fn create(store: &SecretService, id: &str) -> String {
        match store.create(id, &KEY) {
            Create::Done => "Done".into(),
            Create::Locked => "Locked".into(),
            Create::NoCollection => "NoCollection".into(),
            Create::NoProvider(reason) => format!("NoProvider({reason})"),
            Create::Failed(reason) => format!("Failed({reason})"),
        }
    }

    #[test]
    fn 作った鍵は同じ_id_でだけ取り出せる() {
        with_keyring(
            "作った鍵は同じ_id_でだけ取り出せる",
            UNLOCKED,
            || {
                let store = SecretService::new(LIMIT);

                let created = create(&store, ID);

                assert_eq!(created, "Done");
                let key = format!("Key({})", hex(&KEY));
                assert_eq!(find(&store, ID), key, "作った直後");
                let store = SecretService::new(LIMIT);
                assert_eq!(find(&store, ID), key, "繋ぎ直した後");
                assert_eq!(find(&store, OTHER_ID), "Missing", "別の ID");
            },
        );
    }

    #[test]
    fn 既定のコレクションがロック中なら取り出しも作成もロック中と分かる() {
        with_keyring(
            "既定のコレクションがロック中なら取り出しも作成もロック中と分かる",
            UNLOCKED,
            || {
                assert_eq!(create(&SecretService::new(LIMIT), ID), "Done");
                lock_default_collection();

                let store = SecretService::new(LIMIT);

                assert_eq!(find(&store, ID), "Locked", "作った ID の取り出し");
                assert_eq!(find(&store, OTHER_ID), "Locked", "無い ID の取り出し");
                assert_eq!(create(&store, OTHER_ID), "Locked", "作成");
            },
        );
    }

    #[test]
    fn 既定のコレクションが無ければ鍵は見つからず作れもしない() {
        with_keyring(
            "既定のコレクションが無ければ鍵は見つからず作れもしない",
            NO_COLLECTION,
            || {
                assert_eq!(call("ReadAlias", "default"), "(objectpath '/',)");

                let store = SecretService::new(LIMIT);

                assert_eq!(find(&store, ID), "Missing", "取り出し");
                assert_eq!(create(&store, ID), "NoCollection", "作成");
            },
        );
    }

    #[test]
    fn 解除の画面を出せなければ既定のコレクションはロック中のまま() {
        with_keyring(
            "解除の画面を出せなければ既定のコレクションはロック中のまま",
            UNLOCKED,
            || {
                lock_default_collection();
                let store = SecretService::new(LIMIT);

                let unlocked = store.unlock_default();

                assert!(!unlocked, "解除できない");
                assert_eq!(create(&store, ID), "Locked", "その後の鍵の作成");
            },
        );
    }

    #[test]
    fn 作成の画面を出せなければ既定のコレクションは無いまま() {
        with_keyring(
            "作成の画面を出せなければ既定のコレクションは無いまま",
            NO_COLLECTION,
            || {
                let store = SecretService::new(LIMIT);

                let created = store.create_default();

                assert!(!created, "作成できない");
                assert_eq!(create(&store, ID), "NoCollection", "その後の鍵の作成");
            },
        );
    }

    #[test]
    fn 中身が_32_バイトの項目だけを鍵として取り出す() {
        with_keyring(
            "中身が_32_バイトの項目だけを鍵として取り出す",
            UNLOCKED,
            || {
                let key = format!("Key({})", hex(&KEY));
                for (len, expected) in [(31, "Missing"), (32, key.as_str()), (33, "Missing")] {
                    put(&vec![KEY[0]; len]);

                    let got = find(&SecretService::new(LIMIT), ID);

                    assert_eq!(got, expected, "{len} バイト");
                }
            },
        );
    }

    #[test]
    fn 削除すると指定した_id_の鍵だけが消える() {
        with_keyring(
            "削除すると指定した_id_の鍵だけが消える",
            UNLOCKED,
            || {
                let store = SecretService::new(LIMIT);
                for id in [ID, OTHER_ID] {
                    assert_eq!(create(&store, id), "Done");
                }

                store.delete(ID);

                assert_eq!(find(&store, ID), "Missing", "指定した ID");
                let key = format!("Key({})", hex(&KEY));
                assert_eq!(find(&store, OTHER_ID), key, "別の ID");
            },
        );
    }

    #[test]
    fn バスに繋がらなければ保管先が無いと分かる() {
        let dir = tempfile::tempdir().unwrap();
        with_bus(
            "バスに繋がらなければ保管先が無いと分かる",
            &dir.path().join("missing"),
            || {
                for (case, got) in [
                    ("取り出し", find(&SecretService::new(LIMIT), ID)),
                    ("作成", create(&SecretService::new(LIMIT), ID)),
                ] {
                    assert!(got.starts_with("NoProvider("), "{case}: {got}");
                }
            },
        );
    }

    #[test]
    fn 応答しないバスには解除も作成も上限を過ぎれば頼むのをやめる() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("bus");
        let _silent = UnixListener::bind(&socket).unwrap();
        with_bus(
            "応答しないバスには解除も作成も上限を過ぎれば頼むのをやめる",
            &socket,
            || {
                type Prompt = fn(&SecretService) -> bool;
                let prompts: [(&str, Prompt); 2] = [
                    ("解除", |store| store.unlock_default()),
                    ("作成", |store| store.create_default()),
                ];
                for (case, prompt) in prompts {
                    let (tx, answer) = mpsc::channel();
                    let worker = std::thread::spawn(move || {
                        let store = SecretService::new(Duration::from_millis(500));
                        tx.send(prompt(&store)).unwrap();
                    });

                    let done = match answer.recv_timeout(Duration::from_secs(20)) {
                        Ok(done) => done,
                        Err(RecvTimeoutError::Timeout) => panic!("{case}: 上限を超えて待っている"),
                        Err(RecvTimeoutError::Disconnected) => {
                            std::panic::resume_unwind(worker.join().unwrap_err())
                        }
                    };

                    assert!(!done, "{case}");
                }
            },
        );
    }

    #[test]
    fn 応答しないバスを待つ時間は問い合わせの回数によらず上限までになる() {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("bus");
        let _silent = UnixListener::bind(&socket).unwrap();
        with_bus(
            "応答しないバスを待つ時間は問い合わせの回数によらず上限までになる",
            &socket,
            || {
                // 問い合わせのたびに上限まで待つと合計 50 秒になり、20 秒の打ち切りとの差が処理の遅さに埋もれない
                const PAIRS: usize = 50;
                let (tx, answers) = mpsc::channel();
                let worker = std::thread::spawn(move || {
                    let store = SecretService::new(Duration::from_millis(500));
                    let mut got = Vec::new();
                    for _ in 0..PAIRS {
                        got.push(find(&store, ID));
                        got.push(create(&store, ID));
                    }
                    tx.send(got).unwrap();
                });

                let got = match answers.recv_timeout(Duration::from_secs(20)) {
                    Ok(got) => got,
                    Err(RecvTimeoutError::Timeout) => panic!("上限を超えて待っている"),
                    Err(RecvTimeoutError::Disconnected) => {
                        std::panic::resume_unwind(worker.join().unwrap_err())
                    }
                };

                assert!(got.iter().all(|a| a.starts_with("NoProvider(")), "{got:?}");
            },
        );
    }
}
