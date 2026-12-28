use clipferry_core::crypto::{Sealer, hex, random};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// マスター鍵の保管先
pub trait MasterStore {
    fn find(&self, id: &str) -> Find;
    fn create(&self, id: &str, key: &[u8; 32]) -> Create;
    /// `id` の項目の削除を試みる。失敗は知らせない
    fn delete(&self, id: &str);
    /// `id` の項目を読めるように、ロックの解除を利用者に求める。解除できたら true
    fn unlock(&self, id: &str) -> bool;
}

pub enum Find {
    Key([u8; 32]),
    Locked,
    Missing,
    NoProvider(String),
}

pub enum Create {
    Done,
    Locked,
    NoCollection,
    NoProvider(String),
    Failed(String),
}

/// 設定の秘密を守る手段
pub enum Vault {
    /// 鍵をどこにも置けないので、秘密をファイルに書かない
    Volatile(NoStore),
    Master {
        key: [u8; 32],
        protection: Protection,
    },
}

impl Vault {
    /// 項目名 `field` に結び付けて暗号化する。保存しないときは Err
    pub fn seal(&self, field: &str, plain: &[u8]) -> std::io::Result<Vec<u8>> {
        let sealer = self
            .sealer(field)
            .ok_or_else(|| std::io::Error::other("キーの保管先がありません"))?;
        Ok(sealer.seal(plain))
    }

    /// 復号できなければ None
    pub fn open(&self, field: &str, sealed: &[u8]) -> Option<Vec<u8>> {
        self.sealer(field)?.open(sealed).ok()
    }

    /// 設定ファイルに書く、秘密の守り方の記録。秘密を保存しないときは None
    pub fn protection(&self) -> Option<Value> {
        match self {
            Self::Volatile(_) => None,
            Self::Master { protection, .. } => {
                Some(serde_json::to_value(protection).expect("守り方の記録は JSON にできる"))
            }
        }
    }

    /// 秘密と履歴をディスクに残せるか
    pub fn saves(&self) -> bool {
        matches!(self, Self::Master { .. })
    }

    /// 保存できない間に画面に出す文
    pub fn notice(&self) -> Option<String> {
        const LOST: &str = "終了するとペアリングと履歴は消えます。";
        let Self::Volatile(why) = self else {
            return None;
        };
        Some(match why {
            NoStore::NoProvider => format!("キーの保管先が見つかりません。{LOST}"),
            NoStore::Locked | NoStore::NoCollection => {
                format!("キーの保管先がロックされています。{LOST}")
            }
            NoStore::Failed(reason) => {
                format!("キーの保管先にキーを保存できません。{LOST}\n{reason}")
            }
        })
    }

    fn sealer(&self, field: &str) -> Option<Sealer> {
        match self {
            Self::Volatile(_) => None,
            Self::Master { key, .. } => {
                Some(Sealer::new(key, format!("clipferry/1 config {field}")))
            }
        }
    }
}

/// 鍵を置けない理由
#[derive(Debug, PartialEq)]
pub enum NoStore {
    NoProvider,
    Locked,
    NoCollection,
    Failed(String),
}

/// 守る手段を今は得られない理由
#[derive(Debug, PartialEq)]
pub enum Unavailable {
    NoProvider(String),
    Locked,
    Missing,
    NeedPassphrase,
    UnknownFormat,
}

impl Unavailable {
    /// 保管先に繋がらないのが理由か
    pub fn no_provider(&self) -> bool {
        matches!(self, Self::NoProvider(_))
    }

    /// 保管先のロックが理由か
    pub fn locked(&self) -> bool {
        matches!(self, Self::Locked)
    }

    /// 画面に出す文
    pub fn message(&self) -> &'static str {
        match self {
            Self::NoProvider(_) => "キーの保管先に繋がりません",
            Self::Locked => "キーの保管先がロックされています",
            Self::Missing => "保管先にキーが見つかりません",
            Self::NeedPassphrase => "パスフレーズを入力してください",
            Self::UnknownFormat => "新しい版で作られた設定のため読めません",
        }
    }

    /// 記録した鍵を後で得られる見込みがあれば、秘密を保存しない `Vault` を返す
    /// 見込みが無ければ None
    pub fn unsaved_vault(&self) -> Option<Vault> {
        let why = match self {
            Self::NoProvider(_) => NoStore::NoProvider,
            Self::Locked => NoStore::Locked,
            Self::Missing | Self::NeedPassphrase | Self::UnknownFormat => return None,
        };
        Some(Vault::Volatile(why))
    }
}

/// 設定ファイルに書く、秘密の守り方の記録
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum Protection {
    SecretService { v: u8, id: String },
    Passphrase { v: u8 },
}

/// 設定ファイルの記録 `protection` に合う守り方を得る。記録が無ければ鍵を新しく作る
pub(super) fn resolve(
    protection: Option<&Value>,
    store: &dyn MasterStore,
) -> Result<Vault, Unavailable> {
    let Some(record) = protection else {
        return Ok(create(store));
    };
    match Protection::deserialize(record) {
        Ok(Protection::SecretService { v: 1, id }) => match store.find(&id) {
            Find::Key(key) => Ok(Vault::Master {
                key,
                protection: Protection::SecretService { v: 1, id },
            }),
            Find::Locked => Err(Unavailable::Locked),
            Find::Missing => Err(Unavailable::Missing),
            Find::NoProvider(reason) => Err(Unavailable::NoProvider(reason)),
        },
        Ok(Protection::Passphrase { v: 1 }) => Err(Unavailable::NeedPassphrase),
        _ => Err(Unavailable::UnknownFormat),
    }
}

/// `resolve` と同じように守り方を得る。記録した鍵がロック中なら、解除を求めてから取り出し直す
pub(super) fn resolve_unlocking(
    protection: Option<&Value>,
    store: &dyn MasterStore,
) -> Result<Vault, Unavailable> {
    let resolved = resolve(protection, store);
    if let Err(Unavailable::Locked) = resolved
        && let Some(Ok(Protection::SecretService { id, .. })) =
            protection.map(Protection::deserialize)
        && store.unlock(&id)
    {
        return resolve(protection, store);
    }
    resolved
}

/// 鍵を作って保管先に置く。置けなければ、秘密を保存しない `Vault::Volatile` を返す
fn create(store: &dyn MasterStore) -> Vault {
    let id = hex(&random::<16>());
    let key = random();
    let why = match store.create(&id, &key) {
        Create::Done => {
            let failed = match store.find(&id) {
                Find::Key(read) if read == key => {
                    return Vault::Master {
                        key,
                        protection: Protection::SecretService { v: 1, id },
                    };
                }
                Find::Key(_) => "読み戻した鍵が一致しません".to_owned(),
                Find::Locked => "読み戻すときに保管先がロックされていました".to_owned(),
                Find::Missing => "作った鍵が保管先に見つかりません".to_owned(),
                Find::NoProvider(reason) => reason,
            };
            store.delete(&id);
            NoStore::Failed(failed)
        }
        Create::Locked => NoStore::Locked,
        Create::NoCollection => NoStore::NoCollection,
        Create::NoProvider(_) => NoStore::NoProvider,
        Create::Failed(reason) => NoStore::Failed(reason),
    };
    Vault::Volatile(why)
}

/// 設定ファイルの記録 `record` が指す項目の削除を試みる
/// 保管先の項目を指す記録でなければ何もしない
pub(super) fn forget(record: &Value, store: &dyn MasterStore) {
    if let Ok(Protection::SecretService { v: 1, id }) = Protection::deserialize(record) {
        store.delete(&id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clipferry_core::crypto::unhex;
    use serde_json::json;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    const ID: &str = "00112233445566778899aabbccddeeff";
    const KEY: [u8; 32] = [7; 32];

    enum FakeStore {
        Usable(RefCell<HashMap<String, [u8; 32]>>),
        NoProvider,
        Locked,
        NoCollection,
        Unwritable,
        /// 書けたと答えるが、読み戻すと別の値になる
        Corrupting(RefCell<HashMap<String, [u8; 32]>>),
        /// 保管先を見てはならない場面で使う
        Untouchable,
    }

    impl FakeStore {
        fn empty() -> Self {
            Self::Usable(RefCell::default())
        }

        fn with_item(id: &str) -> Self {
            Self::Usable(RefCell::new(HashMap::from([(id.to_owned(), KEY)])))
        }
    }

    impl MasterStore for FakeStore {
        fn find(&self, id: &str) -> Find {
            match self {
                Self::Usable(items) => items
                    .borrow()
                    .get(id)
                    .map_or(Find::Missing, |key| Find::Key(*key)),
                Self::NoProvider => Find::NoProvider("繋がらない".into()),
                Self::Locked => Find::Locked,
                Self::NoCollection | Self::Unwritable => Find::Missing,
                Self::Corrupting(_) => Find::Key(KEY),
                Self::Untouchable => panic!("保管先を見ている"),
            }
        }

        fn create(&self, id: &str, key: &[u8; 32]) -> Create {
            match self {
                Self::Usable(items) => {
                    items.borrow_mut().insert(id.to_owned(), *key);
                    Create::Done
                }
                Self::NoProvider => Create::NoProvider("繋がらない".into()),
                Self::Locked => Create::Locked,
                Self::NoCollection => Create::NoCollection,
                Self::Unwritable => Create::Failed("書けない".into()),
                Self::Corrupting(items) => {
                    items.borrow_mut().insert(id.to_owned(), *key);
                    Create::Done
                }
                Self::Untouchable => panic!("保管先を見ている"),
            }
        }

        fn delete(&self, id: &str) {
            if let Self::Usable(items) | Self::Corrupting(items) = self {
                items.borrow_mut().remove(id);
            }
        }

        fn unlock(&self, _: &str) -> bool {
            panic!("ロックの解除を求めている");
        }
    }

    /// ロックの解除を求められる保管先
    struct LockableStore {
        locked: Cell<bool>,
        /// 利用者が解除を許すか
        allows: bool,
        has_item: bool,
        /// 解除を求められた項目の ID
        asked: RefCell<Vec<String>>,
    }

    impl MasterStore for LockableStore {
        fn find(&self, id: &str) -> Find {
            if self.locked.get() {
                Find::Locked
            } else if self.has_item && id == ID {
                Find::Key(KEY)
            } else {
                Find::Missing
            }
        }

        fn create(&self, _: &str, _: &[u8; 32]) -> Create {
            panic!("新しい鍵を作っている");
        }

        fn delete(&self, _: &str) {
            panic!("項目を削除している");
        }

        fn unlock(&self, id: &str) -> bool {
            self.asked.borrow_mut().push(id.to_owned());
            if self.allows {
                self.locked.set(false);
            }
            self.allows
        }
    }

    #[derive(Debug, PartialEq)]
    enum Outcome {
        Volatile(NoStore),
        Master { key: [u8; 32], record: Value },
        Unavailable(Unavailable),
    }

    fn outcome(protection: Option<&Value>, store: &FakeStore) -> Outcome {
        describe(resolve(protection, store))
    }

    fn describe(resolved: Result<Vault, Unavailable>) -> Outcome {
        match resolved {
            Ok(Vault::Volatile(why)) => Outcome::Volatile(why),
            Ok(Vault::Master { key, protection }) => Outcome::Master {
                key,
                record: serde_json::to_value(protection).unwrap(),
            },
            Err(why) => Outcome::Unavailable(why),
        }
    }

    /// 記録の無い状態から鍵を作らせ、鍵と ID を返す
    fn created(store: &FakeStore) -> ([u8; 32], String) {
        let Outcome::Master { key, record } = outcome(None, store) else {
            panic!("保管先が使えるのに鍵で守らない");
        };
        let id = record["id"].as_str().expect("記録に ID がある").to_owned();
        assert_eq!(record, json!({"kind": "secret-service", "v": 1, "id": id}));
        (key, id)
    }

    fn master(key: [u8; 32]) -> Vault {
        Vault::Master {
            key,
            protection: Protection::SecretService {
                v: 1,
                id: ID.into(),
            },
        }
    }

    #[test]
    fn 守り方は設定の記録と保管先の状態の組から決まる() {
        let secret_service = json!({"kind": "secret-service", "v": 1, "id": ID});
        let passphrase = json!({
            "kind": "passphrase", "v": 1, "kdf": "argon2id", "m": 65536, "t": 3, "p": 4,
            "salt": "AAAAAAAAAAAAAAAAAAAAAA==", "master": "AAAA",
        });
        for (case, protection, store, want) in [
            (
                "記録が無く保管先も無い",
                None,
                FakeStore::NoProvider,
                Outcome::Volatile(NoStore::NoProvider),
            ),
            (
                "記録が無く保管先がロック中",
                None,
                FakeStore::Locked,
                Outcome::Volatile(NoStore::Locked),
            ),
            (
                "記録が無く既定のコレクションも無い",
                None,
                FakeStore::NoCollection,
                Outcome::Volatile(NoStore::NoCollection),
            ),
            (
                "記録が無く保管先に書けない",
                None,
                FakeStore::Unwritable,
                Outcome::Volatile(NoStore::Failed("書けない".into())),
            ),
            (
                "記録した項目がある",
                Some(secret_service.clone()),
                FakeStore::with_item(ID),
                Outcome::Master {
                    key: KEY,
                    record: secret_service.clone(),
                },
            ),
            (
                "記録はあるが保管先が無い",
                Some(secret_service.clone()),
                FakeStore::NoProvider,
                Outcome::Unavailable(Unavailable::NoProvider("繋がらない".into())),
            ),
            (
                "記録はあるが保管先がロック中",
                Some(secret_service.clone()),
                FakeStore::Locked,
                Outcome::Unavailable(Unavailable::Locked),
            ),
            (
                "記録した項目が無く別の項目だけがある",
                Some(secret_service),
                FakeStore::with_item("ffeeddccbbaa99887766554433221100"),
                Outcome::Unavailable(Unavailable::Missing),
            ),
            (
                "パスフレーズの記録",
                Some(passphrase),
                FakeStore::Untouchable,
                Outcome::Unavailable(Unavailable::NeedPassphrase),
            ),
            (
                "知らない種類の記録",
                Some(json!({"kind": "tpm", "v": 1, "id": ID})),
                FakeStore::Untouchable,
                Outcome::Unavailable(Unavailable::UnknownFormat),
            ),
            (
                "知らない版の記録",
                Some(json!({"kind": "secret-service", "v": 2, "id": ID})),
                FakeStore::Untouchable,
                Outcome::Unavailable(Unavailable::UnknownFormat),
            ),
            (
                "形が合わない記録",
                Some(json!({"kind": "secret-service", "v": 1})),
                FakeStore::Untouchable,
                Outcome::Unavailable(Unavailable::UnknownFormat),
            ),
        ] {
            assert_eq!(outcome(protection.as_ref(), &store), want, "{case}");
        }

        let store = FakeStore::empty();
        let (key, id) = created(&store);
        assert!(unhex::<16>(&id).is_some(), "ID は 16 進 32 桁: {id}");
        assert!(
            matches!(store.find(&id), Find::Key(k) if k == key),
            "記録した ID で同じ鍵を取り出せる"
        );
        let (other_key, other_id) = created(&FakeStore::empty());
        assert_ne!(other_key, key, "鍵は作るたびに変わる");
        assert_ne!(other_id, id, "ID は作るたびに変わる");

        let store = FakeStore::Corrupting(RefCell::default());
        let unreadable = outcome(None, &store);
        assert!(
            matches!(unreadable, Outcome::Volatile(_)),
            "作った鍵を読み戻せなければ保存しない: {unreadable:?}"
        );
        let FakeStore::Corrupting(items) = store else {
            unreachable!();
        };
        assert!(items.borrow().is_empty(), "読み戻せなかった項目は残さない");
    }

    #[test]
    fn 記録した鍵がロック中のときだけ解除を求めて取り出し直す() {
        let record = json!({"kind": "secret-service", "v": 1, "id": ID});
        let got_key = || Outcome::Master {
            key: KEY,
            record: record.clone(),
        };
        for (case, locked, allows, has_item, want, want_asked) in [
            ("ロック中でない", false, true, true, got_key(), &[][..]),
            (
                "ロック中で解除できる",
                true,
                true,
                true,
                got_key(),
                &[ID][..],
            ),
            (
                "ロック中で解除を断られる",
                true,
                false,
                true,
                Outcome::Unavailable(Unavailable::Locked),
                &[ID][..],
            ),
            (
                "解除できたが記録した鍵が無い",
                true,
                true,
                false,
                Outcome::Unavailable(Unavailable::Missing),
                &[ID][..],
            ),
        ] {
            let store = LockableStore {
                locked: Cell::new(locked),
                allows,
                has_item,
                asked: RefCell::default(),
            };

            let got = describe(resolve_unlocking(Some(&record), &store));

            assert_eq!(got, want, "{case}");
            assert_eq!(
                *store.asked.borrow(),
                want_asked,
                "{case}: 解除を求めた項目"
            );
        }
    }

    #[test]
    fn 記録が保管先の項目を指すときだけその項目を消す() {
        const OTHER_ID: &str = "ffeeddccbbaa99887766554433221100";
        for (case, record, want) in [
            (
                "保管先の項目を指す記録",
                json!({"kind": "secret-service", "v": 1, "id": ID}),
                &[OTHER_ID][..],
            ),
            (
                "パスフレーズの記録",
                json!({"kind": "passphrase", "v": 1}),
                &[ID, OTHER_ID][..],
            ),
            (
                "知らない種類の記録",
                json!({"kind": "tpm", "v": 1, "id": ID}),
                &[ID, OTHER_ID][..],
            ),
            (
                "知らない版の記録",
                json!({"kind": "secret-service", "v": 2, "id": ID}),
                &[ID, OTHER_ID][..],
            ),
        ] {
            let items = [ID, OTHER_ID].map(|id| (id.to_owned(), KEY));
            let store = FakeStore::Usable(RefCell::new(HashMap::from(items)));

            forget(&record, &store);

            let FakeStore::Usable(items) = store else {
                unreachable!();
            };
            let mut left: Vec<_> = items.into_inner().into_keys().collect();
            left.sort();
            assert_eq!(left, want, "{case}: 残る項目");
        }
    }

    #[test]
    fn 保存しない間だけ理由に応じた文を出す() {
        const LOST: &str = "終了するとペアリングと履歴は消えます。";
        let locked = format!("キーの保管先がロックされています。{LOST}");
        for (case, vault, want) in [
            ("鍵で守る", master([1; 32]), None),
            (
                "保管先が無い",
                Vault::Volatile(NoStore::NoProvider),
                Some(format!("キーの保管先が見つかりません。{LOST}")),
            ),
            (
                "ロック中",
                Vault::Volatile(NoStore::Locked),
                Some(locked.clone()),
            ),
            (
                "既定のコレクションが無い",
                Vault::Volatile(NoStore::NoCollection),
                Some(locked),
            ),
            (
                "書けない",
                Vault::Volatile(NoStore::Failed("書けない理由".into())),
                Some(format!(
                    "キーの保管先にキーを保存できません。{LOST}\n書けない理由"
                )),
            ),
        ] {
            assert_eq!(vault.notice(), want, "{case}");
        }
    }

    #[test]
    fn 守る手段を得られない間は理由に応じた文を出す() {
        for (case, why, want) in [
            (
                "パスフレーズが要る",
                Unavailable::NeedPassphrase,
                "パスフレーズを入力してください",
            ),
            (
                "ロック中",
                Unavailable::Locked,
                "キーの保管先がロックされています",
            ),
            (
                "保管先が無い",
                Unavailable::NoProvider("繋がらない理由".into()),
                "キーの保管先に繋がりません",
            ),
            (
                "項目が無い",
                Unavailable::Missing,
                "保管先にキーが見つかりません",
            ),
            (
                "知らない形式",
                Unavailable::UnknownFormat,
                "新しい版で作られた設定のため読めません",
            ),
        ] {
            assert_eq!(why.message(), want, "{case}");
        }
    }

    #[test]
    fn マスター鍵で守った値は同じ鍵と同じ項目名でだけ元に戻せる() {
        let plain = b"0123456789abcdef0123456789abcdef";

        let sealed = master([1; 32]).seal("secret", plain).unwrap();

        assert!(
            !sealed.windows(plain.len()).any(|part| part == plain),
            "元の値がそのまま現れない"
        );
        for (case, vault, field, want) in [
            (
                "同じ鍵と項目名",
                master([1; 32]),
                "secret",
                Some(plain.to_vec()),
            ),
            ("別の項目名", master([1; 32]), "relay_key", None),
            ("別の鍵", master([2; 32]), "secret", None),
            (
                "保存しないとき",
                Vault::Volatile(NoStore::NoProvider),
                "secret",
                None,
            ),
        ] {
            assert_eq!(vault.open(field, &sealed), want, "{case}");
        }
    }
}
