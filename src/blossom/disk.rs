//! Blob bytes on disk: `<root>/ab/cd/<sha256>`, written to `<root>/tmp` first and renamed into place.
use crate::http::Body;
use crate::util::{hex, random, sha256};
use bytes::Bytes;
use http_body_util::BodyExt;
use hyper::body::{Frame, SizeHint};
use parking_lot::Mutex;
use sha2::{Digest, Sha256};
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use tokio::task::JoinHandle;

/// Bytes read or written at once, per transfer.
pub const CHUNK: usize = 128 << 10;

/// Buffers go round instead of being allocated: filled on one thread and freed on another, they'd make the allocator
/// hold on to many times what's in use.
static SPARE: Mutex<Vec<Vec<u8>>> = Mutex::new(Vec::new());
pub struct Chunk(pub Vec<u8>);
impl Chunk {
    /// Empty, with room for CHUNK bytes.
    pub fn new() -> Chunk {
        Chunk(SPARE.lock().pop().unwrap_or_else(|| Vec::with_capacity(CHUNK)))
    }
}
impl AsRef<[u8]> for Chunk {
    fn as_ref(&self) -> &[u8] {
        &self.0
    }
}
impl Drop for Chunk {
    fn drop(&mut self) {
        let mut s = SPARE.lock();
        if s.len() < 8 {
            self.0.clear();
            s.push(std::mem::take(&mut self.0));
        }
    }
}

/// A file being received; removed unless it was moved into place.
pub struct Temp {
    pub path: PathBuf,
    pub file: Arc<File>,
}
impl Temp {
    pub fn new(root: &Path) -> io::Result<Temp> {
        let dir = root.join("tmp");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(hex(&random::<12>()));
        let file = File::options().read(true).write(true).create_new(true).open(&path)?;
        Ok(Temp { path, file: file.into() })
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        // freeing a large file's pages takes a while
        let p = std::mem::take(&mut self.path);
        match tokio::runtime::Handle::try_current() {
            Ok(h) => drop(h.spawn_blocking(move || std::fs::remove_file(p))),
            Err(_) => drop(std::fs::remove_file(p)),
        }
    }
}

/// Appends to a temp file, hashing on the way.
pub struct Sink {
    pub temp: Temp,
    hash: Sha256,
    pub size: u64,
}
impl Sink {
    pub fn new(root: &Path) -> io::Result<Sink> {
        Ok(Sink { temp: Temp::new(root)?, hash: Sha256::new(), size: 0 })
    }
    pub fn write(&mut self, b: &[u8]) -> io::Result<()> {
        self.hash.update(b);
        self.temp.file.write_all_at(b, self.size)?;
        self.size += b.len() as u64;
        Ok(())
    }
    pub fn finish(self) -> Got {
        Got { sha: hex(&self.hash.finalize()), temp: self.temp, size: self.size }
    }
}
/// A received blob, not stored yet.
pub struct Got {
    pub temp: Temp,
    pub sha: String,
    pub size: u64,
}

pub fn path(root: &Path, key: &str) -> PathBuf {
    root.join(&key[..2]).join(&key[2..4]).join(key)
}
fn sync_dir(d: &Path) -> io::Result<()> {
    File::open(d)?.sync_all()
}
/// Moves a complete file into place; both its bytes and its name are on disk when this returns.
pub fn store(root: &Path, key: &str, t: &Temp) -> io::Result<()> {
    t.file.sync_all()?;
    let to = path(root, key);
    let dir = to.parent().unwrap();
    let new = !dir.exists();
    std::fs::create_dir_all(dir)?;
    match std::fs::rename(&t.path, &to) {
        // received before the storage was switched to another disk
        Err(e) if e.kind() == io::ErrorKind::CrossesDevices => {
            let near = Temp::new(root)?;
            std::fs::copy(&t.path, &near.path)?;
            near.file.sync_all()?;
            std::fs::rename(&near.path, &to)?;
        }
        r => r?,
    }
    sync_dir(dir)?;
    if new {
        sync_dir(dir.parent().unwrap())?;
        sync_dir(root)?;
    }
    Ok(())
}
pub fn store_bytes(root: &Path, key: &str, b: &[u8]) -> io::Result<()> {
    let t = Temp::new(root)?;
    t.file.write_all_at(b, 0)?;
    store(root, key, &t)
}
pub fn remove(root: &Path, key: &str) -> io::Result<()> {
    match std::fs::remove_file(path(root, key)) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}
/// Removes what interrupted uploads left behind. Only for the server's start: other commands may run next to it.
pub fn sweep(root: &Path) -> io::Result<usize> {
    let dir = root.join("tmp");
    std::fs::create_dir_all(&dir)?;
    let mut n = 0;
    // the file `Place::check` writes ends up in a folder no blob can have, as h isn't a hex digit
    let checks = path(root, "check-");
    let checks = std::fs::read_dir(checks.parent().unwrap()).into_iter().flatten();
    for f in std::fs::read_dir(dir)?.chain(checks).flatten() {
        n += std::fs::remove_file(f.path()).is_ok() as usize;
    }
    Ok(n)
}

fn read(f: &File, at: u64, left: u64) -> io::Result<Bytes> {
    let n = left.min(CHUNK as u64) as usize;
    if n < 16 << 10 {
        let mut b = vec![0; n];
        f.read_exact_at(&mut b, at)?;
        return Ok(b.into());
    }
    let mut b = Chunk::new();
    b.0.resize(n, 0);
    f.read_exact_at(&mut b.0, at)?;
    Ok(Bytes::from_owner(b))
}

/// Part of a file as a response or request body, holding one chunk at a time.
pub struct FileBody {
    file: Arc<File>,
    at: u64,
    left: u64,
    first: Option<Bytes>,
    next: Option<JoinHandle<io::Result<Bytes>>>,
}
impl FileBody {
    pub fn new(file: Arc<File>, at: u64, len: u64) -> FileBody {
        FileBody { file, at, left: len, first: None, next: None }
    }
    /// Opens a blob of `size` bytes and reads the first chunk. None when it's missing or incomplete.
    pub fn open(p: &Path, size: Option<u64>, range: Option<(u64, u64)>) -> io::Result<Option<(Body, u64)>> {
        let f = match File::open(p) {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let len = f.metadata()?.len();
        if size.is_some_and(|s| s != len) {
            return Ok(None);
        }
        let (at, n) = range.map_or((0, len), |(a, b)| (a, b - a + 1));
        let mut b = FileBody::new(f.into(), at, n);
        b.first = Some(read(&b.file, at, n)?);
        Ok(Some((b.boxed_unsync(), n)))
    }
}
impl hyper::body::Body for FileBody {
    type Data = Bytes;
    type Error = io::Error;
    fn poll_frame(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        if self.left == 0 {
            return Poll::Ready(None);
        }
        let r = match self.first.take() {
            Some(b) => Ok(b),
            None => {
                let (f, at, left) = (self.file.clone(), self.at, self.left);
                let h = self.next.get_or_insert_with(|| tokio::task::spawn_blocking(move || read(&f, at, left)));
                let r = ready!(Pin::new(h).poll(cx)).unwrap_or_else(|_| Err(io::Error::other("read failed")));
                self.next = None;
                r
            }
        };
        match r {
            Ok(b) => {
                self.at += b.len() as u64;
                self.left -= b.len() as u64;
                Poll::Ready(Some(Ok(Frame::data(b))))
            }
            Err(e) => {
                self.left = 0;
                Poll::Ready(Some(Err(e)))
            }
        }
    }
    fn is_end_stream(&self) -> bool {
        self.left == 0
    }
    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left)
    }
}

pub fn hash_hex(b: &[u8]) -> String {
    hex(&sha256(b))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn files() {
        let root = std::env::temp_dir().join(format!("beamhop-disk-{}", hex(&random::<8>())));
        let mut s = Sink::new(&root).unwrap();
        let data: Vec<u8> = (0..300_000u32).map(|i| (i * 7) as u8).collect();
        data.chunks(1000).for_each(|c| s.write(c).unwrap());
        let g = s.finish();
        assert_eq!((g.size, g.sha.as_str()), (300_000, hash_hex(&data).as_str()));
        store(&root, &g.sha, &g.temp).unwrap();
        let p = path(&root, &g.sha);
        for r in [None, Some((0, 0)), Some((1000, 299_999)), Some((131_071, 131_073))] {
            let (b, n) = FileBody::open(&p, Some(300_000), r).unwrap().unwrap();
            let (from, to) = r.unwrap_or((0, 299_999));
            assert_eq!(n, to - from + 1);
            assert!(b.collect().await.unwrap().to_bytes() == data[from as usize..=to as usize]);
        }
        // a short file isn't the blob
        assert!(FileBody::open(&p, Some(300_001), None).unwrap().is_none());
        remove(&root, &g.sha).unwrap();
        remove(&root, &g.sha).unwrap();
        assert!(FileBody::open(&p, None, None).unwrap().is_none());
        let _t = Temp::new(&root).unwrap();
        // a storage check cut short, next to a blob that stays
        store_bytes(&root, "check-0123456789ab", b"ok").unwrap();
        store_bytes(&root, &g.sha, b"blob").unwrap();
        assert_eq!(sweep(&root).unwrap(), 2);
        assert!(p.exists() && !path(&root, "check-0123456789ab").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }
}
