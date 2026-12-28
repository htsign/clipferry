use crate::clip::{Clip, Header, Id, Payload};
use crate::crypto::Sealer;
use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Clone)]
pub struct Entry {
    pub clip: Arc<Clip>,
    pub hash: [u8; 32],
}

impl Entry {
    pub fn id(&self) -> Id {
        self.clip.header.id
    }
}

/// 新しい順の履歴。`store` があるときだけ、暗号化してディスクにも書く
pub struct History {
    entries: Vec<Entry>,
    limit: usize,
    dir: PathBuf,
    received: PathBuf,
    store: Option<Sealer>,
}

#[derive(Serialize, Deserialize)]
struct Meta {
    header: Header,
    #[serde(default)]
    files: Vec<PathBuf>,
    #[serde(default)]
    tops: Vec<PathBuf>,
}

impl History {
    /// `data` は `history/` と `received/` を置くフォルダー。`key` があれば前回の履歴を読み込む
    pub fn open(data: &Path, limit: usize, key: Option<&[u8; 32]>) -> Self {
        let mut h = Self {
            entries: vec![],
            limit,
            dir: data.join("history"),
            received: data.join("received"),
            store: key.map(sealer),
        };
        if h.store.is_some() {
            h.load();
        } else {
            // 前回が「メモリのみ」でも異常終了で残ることがあるため、起動時に消す
            let _ = std::fs::remove_dir_all(&h.dir);
        }
        h.remove_orphans(None);
        h
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn get(&self, id: Id) -> Option<&Entry> {
        self.entries.iter().find(|e| e.id() == id)
    }

    pub fn received_dir(&self, id: Id) -> PathBuf {
        self.received.join(id.to_string())
    }

    /// 同じ内容があれば古い方を消してから入れる。
    /// `newest` が false のとき（後から届いた分）は時刻順の位置に入れる
    pub fn add(&mut self, clip: Arc<Clip>, newest: bool, keep: Option<Id>) -> io::Result<()> {
        let e = Entry {
            hash: clip.content_hash(),
            clip,
        };
        if let Some(i) = self.entries.iter().position(|x| x.hash == e.hash) {
            let old = self.entries.remove(i);
            self.erase(&old, keep);
        }
        let at = if newest {
            0
        } else {
            let ts = e.clip.header.ts;
            self.entries
                .iter()
                .position(|x| x.clip.header.ts <= ts)
                .unwrap_or(self.entries.len())
        };
        let r = self.write_entry(&e);
        self.entries.insert(at, e);
        self.trim(keep);
        r.and(self.write_index())
    }

    pub fn remove(&mut self, id: Id, keep: Option<Id>) -> io::Result<()> {
        if let Some(i) = self.entries.iter().position(|e| e.id() == id) {
            let e = self.entries.remove(i);
            self.erase(&e, keep);
        }
        self.write_index()
    }

    pub fn clear(&mut self, keep: Option<Id>) -> io::Result<()> {
        for e in std::mem::take(&mut self.entries) {
            self.erase(&e, keep);
        }
        self.write_index()
    }

    pub fn set_limit(&mut self, limit: usize, keep: Option<Id>) -> io::Result<()> {
        self.limit = limit;
        self.trim(keep);
        self.write_index()
    }

    /// 保存方法を切り替える。「メモリのみ」にしたときはディスク上の履歴を消す
    pub fn set_store(&mut self, key: Option<&[u8; 32]>) -> io::Result<()> {
        self.store = key.map(sealer);
        if self.store.is_none() {
            return match std::fs::remove_dir_all(&self.dir) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
                _ => Ok(()),
            };
        }
        for e in &self.entries {
            self.write_entry(e)?;
        }
        self.write_index()
    }

    /// 終了時の後始末。「メモリのみ」なら受信ファイルも残さない
    pub fn close(&mut self) {
        if self.store.is_none() {
            let _ = std::fs::remove_dir_all(&self.received);
        }
    }

    fn trim(&mut self, keep: Option<Id>) {
        while self.entries.len() > self.limit {
            let e = self.entries.pop().expect("空ではない");
            self.erase(&e, keep);
        }
    }

    /// `keep` はいまクリップボードに載っているもの。貼り付けられなくなるので実ファイルは残す
    fn erase(&self, e: &Entry, keep: Option<Id>) {
        if self.store.is_some() {
            let _ = std::fs::remove_file(self.file(e.id()));
        }
        if keep != Some(e.id()) && matches!(e.clip.payload, Payload::Files { .. }) {
            let _ = std::fs::remove_dir_all(self.received_dir(e.id()));
        }
    }

    /// 履歴から参照されていない受信ファイルを消す
    pub fn remove_orphans(&self, keep: Option<Id>) {
        let Ok(rd) = std::fs::read_dir(&self.received) else {
            return;
        };
        for d in rd.flatten() {
            let id = d.file_name().to_str().and_then(Id::parse);
            // 自分が作った名前（32 桁の ID）以外には触らない
            if let Some(id) = id
                && keep != Some(id)
                && self.get(id).is_none()
            {
                let _ = std::fs::remove_dir_all(d.path());
            }
        }
    }

    fn file(&self, id: Id) -> PathBuf {
        self.dir.join(format!("{id}.bin"))
    }

    fn write_entry(&self, e: &Entry) -> io::Result<()> {
        let Some(s) = &self.store else { return Ok(()) };
        let (files, tops, bytes): (_, _, &[u8]) = match &e.clip.payload {
            Payload::Bytes(b) => (vec![], vec![], b),
            Payload::Files { files, tops } => (files.clone(), tops.clone(), &[]),
        };
        let meta = serde_json::to_vec(&Meta {
            header: e.clip.header.clone(),
            files,
            tops,
        })?;
        let mut plain = Vec::with_capacity(4 + meta.len() + bytes.len());
        plain.extend_from_slice(&(meta.len() as u32).to_be_bytes());
        plain.extend_from_slice(&meta);
        plain.extend_from_slice(bytes);
        write_atomic(&self.file(e.id()), &s.seal(&plain))
    }

    fn write_index(&self) -> io::Result<()> {
        let Some(s) = &self.store else { return Ok(()) };
        let ids: Vec<Id> = self.entries.iter().map(Entry::id).collect();
        write_atomic(
            &self.dir.join("index.bin"),
            &s.seal(&serde_json::to_vec(&ids)?),
        )
    }

    fn load(&mut self) {
        let s = self.store.as_ref().expect("保存が有効");
        let ids: Vec<Id> = std::fs::read(self.dir.join("index.bin"))
            .ok()
            .and_then(|b| s.open(&b).ok())
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default();
        let entries = ids.into_iter().filter_map(|id| {
            let plain = s.open(&std::fs::read(self.file(id)).ok()?).ok()?;
            let (len, rest) = plain.split_first_chunk::<4>()?;
            let (meta, bytes) = rest.split_at_checked(u32::from_be_bytes(*len) as usize)?;
            let m: Meta = serde_json::from_slice(meta).ok()?;
            let payload = if m.files.is_empty() {
                Payload::Bytes(bytes.into())
            } else {
                Payload::Files {
                    files: m.files,
                    tops: m.tops,
                }
            };
            let clip = Arc::new(Clip {
                header: m.header,
                payload,
            });
            Some(Entry {
                hash: clip.content_hash(),
                clip,
            })
        });
        self.entries = entries.take(self.limit).collect();
        // 索引にない残骸（書き込み途中の終了など）を消す
        if let Ok(rd) = std::fs::read_dir(&self.dir) {
            for f in rd.flatten() {
                let id = f
                    .path()
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .and_then(Id::parse);
                if let Some(id) = id
                    && self.get(id).is_none()
                {
                    let _ = std::fs::remove_file(f.path());
                }
            }
        }
    }
}

fn sealer(key: &[u8; 32]) -> Sealer {
    Sealer::new(key, *b"clipferry history")
}

/// `path` のフォルダーを、無い親も含めて作る
/// Unix で新しく作る `path` は本人だけが読める
/// 途中の親は既定の権限で作る
/// 既にあるフォルダーの権限は変えない
pub(crate) fn create_private_dir(path: &Path) -> io::Result<()> {
    // 空のパスはカレントフォルダーなので作らない
    if path.as_os_str().is_empty() {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    #[cfg_attr(not(unix), allow(unused_mut))]
    let mut b = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
    match b.create(path) {
        Err(e) if !path.is_dir() => Err(e),
        _ => Ok(()),
    }
}

/// 一時ファイルに書いてから置き換える
/// 残っている一時ファイルは消して作り直す
/// Unix で保存したファイルは本人だけが読める
/// 保存先フォルダーが無ければ作り、Unix では本人専用の権限にする
pub fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(d) = path.parent() {
        create_private_dir(d)?;
    }
    let tmp = path.with_extension("tmp");
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(&tmp)?;
    file.write_all(data)?;
    drop(file);
    std::fs::rename(&tmp, path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clip::Kind;

    fn text(s: &str, ts: i64) -> Arc<Clip> {
        Arc::new(Clip {
            header: Header {
                id: Id::random(),
                origin: Id::random(),
                origin_name: "t".into(),
                ts,
                kind: Kind::Text,
                items: vec![],
                size: s.len() as u64,
                catchup: false,
            },
            payload: Payload::Bytes(s.as_bytes().into()),
        })
    }
    fn texts(h: &History) -> Vec<String> {
        h.entries()
            .iter()
            .map(|e| e.clip.text().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn 上限と重複と時刻順() {
        let d = tempfile::tempdir().unwrap();
        let mut h = History::open(d.path(), 3, None);
        for (i, s) in ["a", "b", "c", "a"].iter().enumerate() {
            h.add(text(s, i as i64 * 10), true, None).unwrap();
        }
        assert_eq!(texts(&h), ["a", "c", "b"]);
        h.add(text("late", 15), false, None).unwrap();
        assert_eq!(texts(&h), ["a", "c", "late"]);
        h.set_limit(1, None).unwrap();
        assert_eq!(texts(&h), ["a"]);
        assert!(
            !d.path().join("history").exists(),
            "メモリのみなら何も書かない"
        );
    }

    #[test]
    fn 保存すると再起動後も残り_中身は暗号化される() {
        let d = tempfile::tempdir().unwrap();
        let key = [7u8; 32];
        let mut h = History::open(d.path(), 5, Some(&key));
        h.add(text("ひみつのテキスト", 1), true, None).unwrap();
        h.add(text("二番目", 2), true, None).unwrap();
        drop(h);
        let mut h = History::open(d.path(), 5, Some(&key));
        assert_eq!(texts(&h), ["二番目", "ひみつのテキスト"]);
        for f in std::fs::read_dir(d.path().join("history")).unwrap() {
            let b = std::fs::read(f.unwrap().path()).unwrap();
            let needle = "ひみつ".as_bytes();
            assert!(!b.windows(needle.len()).any(|w| w == needle));
        }
        h.set_store(None).unwrap();
        assert!(!d.path().join("history").exists());
        assert_eq!(h.entries().len(), 2, "切り替えてもメモリ上には残る");
        drop(h);
        assert!(History::open(d.path(), 5, Some(&key)).entries().is_empty());
    }

    #[test]
    fn 受信ファイルは履歴から消えたら削除_使用中は残す() {
        let d = tempfile::tempdir().unwrap();
        let mut h = History::open(d.path(), 1, None);
        let mk = |h: &History, ts| {
            let mut c = (*text("", ts)).clone();
            c.header.kind = Kind::Files;
            let dir = h.received_dir(c.header.id);
            std::fs::create_dir_all(&dir).unwrap();
            let f = dir.join(format!("{ts}.txt"));
            std::fs::write(&f, "x").unwrap();
            c.payload = Payload::Files {
                files: vec![f.clone()],
                tops: vec![f],
            };
            (Arc::new(c), dir)
        };
        let (a, da) = mk(&h, 1);
        let (b, db) = mk(&h, 2);
        let (c, dc) = mk(&h, 3);
        h.add(a.clone(), true, None).unwrap();
        h.add(b, true, Some(a.header.id)).unwrap();
        assert!(da.exists(), "クリップボードに載っている間は残す");
        h.add(c, true, None).unwrap();
        assert!(!db.exists() && dc.exists());
        h.close();
        assert!(!dc.exists());
    }

    #[cfg(unix)]
    #[test]
    fn 書きかけの一時ファイルが緩い権限で残り先に開かれていても_新しい中身は本人だけが読める() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("a.bin");
        let tmp = d.path().join("a.tmp");
        std::fs::write(&tmp, "前回の書きかけ").unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o666)).unwrap();
        let opened = std::fs::File::open(&tmp).unwrap();

        write_atomic(&path, b"new").unwrap();

        assert_eq!(
            io::read_to_string(opened).unwrap(),
            "前回の書きかけ",
            "先に開いたハンドルから読める中身"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"new", "保存した中身");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(
            format!("{:o}", mode & 0o777),
            "600",
            "保存したファイルの権限"
        );
    }

    #[cfg(unix)]
    #[test]
    fn 一時ファイルの残骸がシンボリックリンクでも_リンク先を変えずに通常のファイルとして保存する() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("a.bin");
        let target = d.path().join("target");
        std::fs::write(&target, "リンク先の中身").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::os::unix::fs::symlink(&target, d.path().join("a.tmp")).unwrap();

        write_atomic(&path, b"new").unwrap();

        assert_eq!(std::fs::read_to_string(&target).unwrap(), "リンク先の中身");
        let mode = std::fs::metadata(&target).unwrap().permissions().mode();
        assert_eq!(format!("{:o}", mode & 0o777), "644", "リンク先の権限");
        assert!(
            std::fs::symlink_metadata(&path).unwrap().is_file(),
            "保存したファイルがリンクになっている"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
    }

    #[cfg(unix)]
    #[test]
    fn 既にあるフォルダーに保存しても_フォルダーの権限は変わらない() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        std::fs::set_permissions(d.path(), std::fs::Permissions::from_mode(0o755)).unwrap();

        write_atomic(&d.path().join("a.bin"), b"new").unwrap();

        let mode = std::fs::metadata(d.path()).unwrap().permissions().mode();
        assert_eq!(format!("{:o}", mode & 0o777), "755");
    }

    #[cfg(unix)]
    #[test]
    fn 新しく作るフォルダーは保存先だけを本人専用にし_途中の親は既定の権限にする() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let default = d.path().join("default");
        std::fs::create_dir(&default).unwrap();
        let mode = |path: &Path| {
            let mode = std::fs::metadata(path).unwrap().permissions().mode();
            format!("{:o}", mode & 0o777)
        };

        write_atomic(&d.path().join("data/me/a.bin"), b"new").unwrap();

        assert_eq!(mode(&d.path().join("data/me")), "700", "保存先");
        assert_eq!(mode(&d.path().join("data")), mode(&default), "途中の親");
    }
}
