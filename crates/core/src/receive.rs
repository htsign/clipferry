use crate::clip::{Clip, Header, Id, Kind, Payload, sanitize_path};
use crate::engine::{Inner, Via};
use crate::history::create_private_dir;
use crate::proto::Message;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;

const MAX_INCOMING: usize = 4;

/// 1 つの接続から届くメッセージをクリップに組み立てる
pub struct Assembler {
    inner: Arc<Inner>,
    via: Via,
    incoming: HashMap<Id, Incoming>,
}

struct Incoming {
    header: Header,
    late: bool,
    next: u32,
    got: u64,
    sink: Sink,
}

enum Sink {
    Mem(Vec<u8>),
    Files(FileSink),
}

struct FileSink {
    dir: PathBuf,
    paths: Vec<PathBuf>,
    sizes: Vec<u64>,
    current: usize,
    left: u64,
    file: Option<File>,
}

impl FileSink {
    fn new(dir: PathBuf, h: &Header) -> io::Result<Self> {
        create_private_dir(&dir)?;
        // 無害化の結果として同じ名前になったものは番号で区別する
        let mut used = HashSet::new();
        let mut paths = Vec::with_capacity(h.items.len());
        for i in &h.items {
            let rel = sanitize_path(&i.name);
            let mut cand = rel.clone();
            let mut n = 2;
            while !used.insert(cand.to_string_lossy().to_lowercase()) {
                let stem = rel.file_stem().unwrap_or_default().to_string_lossy();
                let name = match rel.extension() {
                    Some(e) => format!("{stem} ({n}).{}", e.to_string_lossy()),
                    None => format!("{stem} ({n})"),
                };
                cand = rel.with_file_name(name);
                n += 1;
            }
            paths.push(dir.join(cand));
        }
        let sizes: Vec<u64> = h.items.iter().map(|i| i.size).collect();
        let mut s = Self {
            dir,
            paths,
            left: sizes[0],
            sizes,
            current: 0,
            file: None,
        };
        s.open()?;
        s.advance()?;
        Ok(s)
    }

    fn open(&mut self) -> io::Result<()> {
        let p = &self.paths[self.current];
        if let Some(d) = p.parent() {
            // サブフォルダーの権限は貼り付け先に写るので、本人専用にしない
            // 親の `received/<ID>` が本人専用なので、中のファイルは他の利用者に読まれない
            std::fs::create_dir_all(d)?;
        }
        self.file = Some(File::options().write(true).create_new(true).open(p)?);
        Ok(())
    }

    /// 書き終えたファイルを閉じて次へ進む。0 バイトのファイルもここで作られる
    fn advance(&mut self) -> io::Result<()> {
        while self.left == 0 && self.current < self.paths.len() {
            self.file = None;
            self.current += 1;
            if self.current < self.paths.len() {
                self.left = self.sizes[self.current];
                self.open()?;
            }
        }
        Ok(())
    }

    fn write(&mut self, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            let f = self
                .file
                .as_mut()
                .ok_or_else(|| io::Error::other("宣言より多いデータ"))?;
            let n = (self.left.min(data.len() as u64)) as usize;
            f.write_all(&data[..n])?;
            self.left -= n as u64;
            data = &data[n..];
            self.advance()?;
        }
        Ok(())
    }

    fn finish(&self) -> Payload {
        let mut tops: Vec<PathBuf> = Vec::new();
        for p in &self.paths {
            let first = p
                .strip_prefix(&self.dir)
                .ok()
                .and_then(|r| r.components().next());
            if let Some(c) = first {
                let t = self.dir.join(c);
                if !tops.contains(&t) {
                    tops.push(t);
                }
            }
        }
        Payload::Files {
            files: self.paths.clone(),
            tops,
        }
    }
}

impl Assembler {
    pub fn new(inner: Arc<Inner>, via: Via) -> Self {
        Self {
            inner,
            via,
            incoming: HashMap::new(),
        }
    }

    /// `late` は中継に預けられていた分
    pub fn handle(&mut self, m: Message, late: bool) {
        match m {
            Message::Clip(h, data) => {
                let late = late || h.catchup;
                if h.kind == Kind::Files && h.is_valid() {
                    // 小さいファイルも同じ経路で書き出す
                    let id = h.id;
                    if self.begin(h, late) && !data.is_empty() {
                        self.chunk(id, 0, &data);
                    }
                } else if h.is_valid() && self.inner.accepts(&h) && self.inner.mark_seen(h.id) {
                    self.finish(h, Payload::Bytes(data.into()), late);
                }
            }
            Message::Begin(h) => {
                let late = late || h.catchup;
                self.begin(h, late);
            }
            Message::Chunk { id, index, data } => self.chunk(id, index, &data),
            Message::Abort(id) => self.drop_incoming(id),
            Message::Hello(_) | Message::Ping | Message::Pong | Message::Ack(_) => {}
        }
    }

    fn begin(&mut self, h: Header, late: bool) -> bool {
        if !h.is_valid()
            || !self.inner.accepts(&h)
            || self.incoming.len() >= MAX_INCOMING
            || !self.inner.mark_seen(h.id)
        {
            return false;
        }
        let sink = if h.kind == Kind::Files {
            match FileSink::new(self.inner.received_dir(h.id), &h) {
                Ok(s) => Sink::Files(s),
                Err(e) => {
                    self.inner.log(format!("受信ファイルを作成できません: {e}"));
                    let _ = std::fs::remove_dir_all(self.inner.received_dir(h.id));
                    self.inner.unmark_seen(h.id);
                    return false;
                }
            }
        } else {
            // 宣言された大きさをそのまま信じて確保しない
            Sink::Mem(Vec::with_capacity(h.size.min(1 << 20) as usize))
        };
        let id = h.id;
        self.inner.progress(&h, self.via, false, 0);
        self.incoming.insert(
            id,
            Incoming {
                header: h,
                late,
                next: 0,
                got: 0,
                sink,
            },
        );
        self.finish_if_done(id);
        true
    }

    fn chunk(&mut self, id: Id, index: u32, data: &[u8]) {
        let Some(inc) = self.incoming.get_mut(&id) else {
            return;
        };
        let ok = index == inc.next && inc.got + data.len() as u64 <= inc.header.size;
        let r = if !ok {
            Err(io::Error::other("データの順序または大きさが合いません"))
        } else {
            match &mut inc.sink {
                Sink::Mem(v) => {
                    v.extend_from_slice(data);
                    Ok(())
                }
                Sink::Files(f) => f.write(data),
            }
        };
        if let Err(e) = r {
            self.inner.log(format!("受信を中止しました: {e}"));
            self.drop_incoming(id);
            return;
        }
        inc.next += 1;
        inc.got += data.len() as u64;
        self.inner.progress(&inc.header, self.via, false, inc.got);
        self.finish_if_done(id);
    }

    fn finish_if_done(&mut self, id: Id) {
        if self.incoming.get(&id).is_none_or(|i| i.got < i.header.size) {
            return;
        }
        let i = self.incoming.remove(&id).expect("直前に確認済み");
        self.inner.progress_end(id, self.via);
        let payload = match i.sink {
            Sink::Mem(v) => Payload::Bytes(v.into()),
            Sink::Files(f) => f.finish(),
        };
        self.finish(i.header, payload, i.late);
    }

    fn finish(&self, mut h: Header, payload: Payload, late: bool) {
        if let (Kind::Text, Payload::Bytes(b)) = (h.kind, &payload)
            && std::str::from_utf8(b).is_err()
        {
            return;
        }
        h.catchup = false;
        self.inner.received(Clip { header: h, payload }, late);
    }

    fn drop_incoming(&mut self, id: Id) {
        if let Some(i) = self.incoming.remove(&id) {
            self.inner.progress_end(id, self.via);
            // 別の経路や再接続で同じものが届いたら受け取れるようにする
            self.inner.unmark_seen(id);
            if let Sink::Files(f) = i.sink {
                let dir = f.dir.clone();
                drop(f);
                let _ = std::fs::remove_dir_all(dir);
            }
        }
    }
}

impl Drop for Assembler {
    fn drop(&mut self) {
        for id in self.incoming.keys().copied().collect::<Vec<_>>() {
            self.drop_incoming(id);
        }
    }
}
