//! S3-compatible storage (AWS, R2, MinIO, ...) with path-style addresses: `<endpoint>/<bucket>/<sha256>`.
//!
//! With a public URL anyone can fetch `<publicUrl>/<sha256>`, so types that could run in a browser are stored as
//! downloads, and blobs that aren't approved live under a key nobody can guess until they are.
use super::disk::{FileBody, hash_hex};
use super::mime;
use crate::config::S3Config;
use crate::fetch::{FetchOpts, Pool};
use crate::http::{Body, full};
use crate::util::{hex, now, random};
use bytes::Bytes;
use http_body_util::{BodyExt, Limited};
use hyper::body::Incoming;
use hyper::{Request, Response};
use sha2::{Digest, Sha256};
use std::fs::File;
use std::sync::Arc;
use std::time::Duration;

pub struct S3 {
    cfg: S3Config,
    /// endpoint and bucket
    base: String,
    pool: Arc<Pool>,
}
#[derive(Clone, Copy)]
pub enum Payload<'a> {
    None,
    Bytes(&'a Bytes),
    /// file, size, sha256
    File(&'a Arc<File>, u64, &'a str),
}
const TIMEOUT: Duration = Duration::from_secs(30);
const EMPTY: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

fn hmac(key: &[u8], msg: &[u8]) -> [u8; 32] {
    let mut k = [0u8; 64];
    if key.len() > 64 { k[..32].copy_from_slice(&Sha256::digest(key)) } else { k[..key.len()].copy_from_slice(key) }
    let inner = Sha256::new().chain_update(k.map(|b| b ^ 0x36)).chain_update(msg).finalize();
    Sha256::new().chain_update(k.map(|b| b ^ 0x5c)).chain_update(inner).finalize().into()
}
/// Signature Version 4: (scope, signature) of a canonical request.
fn signature(secret: &str, region: &str, at: &str, canonical: &str) -> (String, String) {
    let scope = format!("{}/{region}/s3/aws4_request", &at[..8]);
    let to_sign = format!("AWS4-HMAC-SHA256\n{at}\n{scope}\n{}", hash_hex(canonical.as_bytes()));
    let k = hmac(format!("AWS4{secret}").as_bytes(), &at.as_bytes()[..8]);
    let k = [region.as_bytes(), b"s3", b"aws4_request", to_sign.as_bytes()].iter().fold(k, |k, m| hmac(&k, m));
    (scope, hex(&k))
}
/// `20260131T235959Z`
pub fn timestamp(t: u64) -> String {
    let (days, s) = (t / 86400 + 719_468, t % 86400);
    let (era, doe) = (days / 146_097, days % 146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + (m <= 2) as u64;
    format!("{y:04}{m:02}{:02}T{:02}{:02}{:02}Z", doy - (153 * mp + 2) / 5 + 1, s / 3600, s / 60 % 60, s % 60)
}
/// A key that isn't there. AWS answers 403 instead of 404 when the credentials may not list the bucket.
fn absent(status: u16) -> bool {
    status == 404 || status == 403
}
async fn text(r: Response<Incoming>) -> String {
    let b = tokio::time::timeout(TIMEOUT, Limited::new(r.into_body(), 64 << 10).collect()).await;
    b.ok().and_then(Result::ok).map(|b| String::from_utf8_lossy(&b.to_bytes()).into_owned()).unwrap_or_default()
}
async fn fail<T>(r: Response<Incoming>, op: &str, key: &str) -> Result<T, String> {
    let status = r.status();
    Err(format!("S3 {op} {key} failed: {status} {}", text(r).await.chars().take(300).collect::<String>()))
}
fn length(r: &Response<Incoming>) -> Option<u64> {
    r.headers().get("content-length")?.to_str().ok()?.trim().parse().ok()
}

impl S3 {
    pub fn new(cfg: &S3Config) -> Result<S3, String> {
        let base = format!("{}/{}", cfg.endpoint.trim_end_matches('/'), cfg.bucket);
        match base.parse::<hyper::Uri>() {
            Ok(u) if matches!(u.scheme_str(), Some("http" | "https")) && u.host().is_some() => {}
            _ => return Err("the S3 endpoint must be an http(s) address".into()),
        }
        let mut cfg = cfg.clone();
        cfg.public_url = cfg.public_url.map(|u| u.trim_end_matches('/').to_string()).filter(|u| !u.is_empty());
        if cfg.region.is_empty() {
            cfg.region = "auto".into();
        }
        Ok(S3 { cfg, base, pool: Default::default() })
    }
    pub fn public_url(&self, sha: &str) -> Option<String> {
        self.cfg.public_url.as_ref().map(|u| format!("{u}/{sha}"))
    }
    fn key(&self, sha: &str, thumb: bool, hidden: bool) -> String {
        let k = if hidden && self.cfg.public_url.is_some() {
            format!("quarantine-{}", hex(&hmac(self.cfg.secret_access_key.as_bytes(), sha.as_bytes())))
        } else {
            sha.to_string()
        };
        if thumb { k + ".thumb.webp" } else { k }
    }
    /// Where an object may be: first where its status says, then the other place (a move that was interrupted).
    fn places(&self, sha: &str, thumb: bool, hidden: bool) -> Vec<String> {
        let mut v = vec![self.key(sha, thumb, hidden), self.key(sha, thumb, !hidden)];
        v.dedup();
        v
    }

    /// `key` may carry a query, whose parameters must be in order and written as `name=value`.
    fn sign(&self, method: &str, key: &str, headers: &[(&'static str, String)], body: Payload) -> Result<Request<Body>, String> {
        let uri: hyper::Uri = format!("{}/{key}", self.base).parse().map_err(|_| "bad S3 address")?;
        let at = timestamp(now());
        let hash = match body {
            Payload::None => EMPTY.to_string(),
            Payload::Bytes(b) => hash_hex(b),
            Payload::File(_, _, sha) => sha.to_string(),
        };
        let mut signed = vec![("host", crate::fetch::host_header(&uri)), ("x-amz-content-sha256", hash.clone()), ("x-amz-date", at.clone())];
        signed.extend(headers.iter().filter(|h| h.0.starts_with("x-amz-")).cloned());
        signed.sort();
        let names = signed.iter().map(|h| h.0).collect::<Vec<_>>().join(";");
        let lines: String = signed.iter().map(|h| format!("{}:{}\n", h.0, h.1)).collect();
        let canonical = format!("{method}\n{}\n{}\n{lines}\n{names}\n{hash}", uri.path(), uri.query().unwrap_or(""));
        let (scope, sig) = signature(&self.cfg.secret_access_key, &self.cfg.region, &at, &canonical);
        let auth = format!("AWS4-HMAC-SHA256 Credential={}/{scope}, SignedHeaders={names}, Signature={sig}", self.cfg.access_key_id);
        let mut r = Request::builder().method(method).uri(uri).header("authorization", auth);
        for (k, v) in signed.iter().chain(headers.iter().filter(|h| !h.0.starts_with("x-amz-"))) {
            r = r.header(*k, v);
        }
        let (b, n) = match body {
            Payload::None => (full(Bytes::new()), 0),
            Payload::Bytes(b) => (full(b.clone()), b.len() as u64),
            Payload::File(f, n, _) => (FileBody::new(f.clone(), 0, n).boxed_unsync(), n),
        };
        if matches!(method, "PUT" | "POST") {
            r = r.header("content-length", n);
        }
        r.body(b).map_err(|e| e.to_string())
    }

    /// One request, tried three times: every operation here can safely be repeated.
    async fn request(&self, method: &str, key: &str, headers: &[(&'static str, String)], body: Payload<'_>, timeout: Duration) -> Result<Response<Incoming>, String> {
        for attempt in 0.. {
            let req = self.sign(method, key, headers, body)?;
            let r = self.pool.send(req, FetchOpts { allow_private: true, timeout, ports: None }).await;
            let again = match &r {
                Ok(r) => r.status() == 429 || r.status().is_server_error(),
                Err(_) => true,
            };
            if !again || attempt == 2 {
                return r.map_err(|e| format!("S3 {method} {key}: {e}"));
            }
            tokio::time::sleep(Duration::from_millis(rand::random_range(0..250 << attempt))).await;
        }
        unreachable!()
    }

    async fn put_key(&self, key: &str, body: Payload<'_>, kind: &str) -> Result<(), String> {
        let safe = mime::inline_safe(kind);
        let mut h = vec![("content-type", if safe { kind } else { mime::OCTETS }.to_string())];
        if !safe {
            h.push(("content-disposition", "attachment".into()));
        }
        let size = match body {
            Payload::File(_, n, _) => n,
            _ => 0,
        };
        let r = self.request("PUT", key, &h, body, TIMEOUT + Duration::from_secs(size >> 19)).await?;
        if r.status().is_success() { Ok(()) } else { fail(r, "PUT", key).await }
    }
    async fn head(&self, key: &str) -> Result<Option<Option<u64>>, String> {
        let r = self.request("HEAD", key, &[], Payload::None, TIMEOUT).await?;
        match r.status().as_u16() {
            s if absent(s) => Ok(None),
            200..=299 => Ok(Some(length(&r))),
            _ => fail(r, "HEAD", key).await,
        }
    }
    pub async fn delete_key(&self, key: &str) -> Result<(), String> {
        let r = self.request("DELETE", key, &[], Payload::None, TIMEOUT).await?;
        if r.status().is_success() || r.status() == 404 { Ok(()) } else { fail(r, "DELETE", key).await }
    }
    /// Copies, then deletes. False when neither key has the object; true too when an earlier try had moved it.
    async fn move_key(&self, from: &str, to: &str) -> Result<bool, String> {
        let h = [("x-amz-copy-source", format!("/{}/{from}", self.cfg.bucket))];
        let r = self.request("PUT", to, &h, Payload::None, TIMEOUT * 4).await?;
        let status = r.status().as_u16();
        if !(200..300).contains(&status) && !absent(status) {
            return fail(r, "COPY", from).await;
        }
        // a copy can fail with status 200
        let body = text(r).await;
        let (error, denied) = (body.contains("<Error>") || absent(status), status == 403 || body.contains("AccessDenied"));
        if !error {
            self.delete_key(from).await?;
            return Ok(true);
        }
        if !absent(status) && !denied && !body.contains("NoSuchKey") {
            return Err(format!("S3 COPY {from} failed: {}", body.chars().take(300).collect::<String>()));
        }
        if denied && self.head(from).await?.is_some() {
            return Err(format!("S3 COPY {from} was denied"));
        }
        Ok(self.head(to).await?.is_some())
    }

    pub async fn get_key(&self, key: &str) -> Result<Option<Body>, String> {
        let r = self.request("GET", key, &[], Payload::None, TIMEOUT).await?;
        match r.status().as_u16() {
            s if absent(s) => Ok(None),
            200..=299 => Ok(Some(r.into_body().map_err(std::io::Error::other).boxed_unsync())),
            _ => fail(r, "GET", key).await,
        }
    }
    async fn begin(&self, key: &str) -> Result<String, String> {
        let r = self.request("POST", &format!("{key}?uploads="), &[("content-type", mime::OCTETS.into())], Payload::None, TIMEOUT).await?;
        if !r.status().is_success() {
            return fail(r, "POST", key).await;
        }
        let b = text(r).await;
        let id = b.split_once("<UploadId>").and_then(|b| b.1.split_once("</UploadId>")).ok_or("S3 gave no upload id")?.0.replace("&amp;", "&");
        Ok(id.bytes().map(|b| if b.is_ascii_alphanumeric() || b"-._~".contains(&b) { (b as char).to_string() } else { format!("%{b:02X}") }).collect())
    }
    async fn part(&self, key: &str, id: &str, n: usize, b: &Bytes) -> Result<String, String> {
        let r = self.request("PUT", &format!("{key}?partNumber={n}&uploadId={id}"), &[], Payload::Bytes(b), TIMEOUT + Duration::from_secs(b.len() as u64 >> 17)).await?;
        if !r.status().is_success() {
            return fail(r, "PUT", key).await;
        }
        r.headers().get("etag").and_then(|e| e.to_str().ok()).map(String::from).ok_or_else(|| "S3 gave no ETag for a part".into())
    }
    async fn complete(&self, key: &str, id: &str, tags: &[String]) -> Result<(), String> {
        let parts: String = tags.iter().enumerate().map(|(i, t)| format!("<Part><PartNumber>{}</PartNumber><ETag>{}</ETag></Part>", i + 1, t.replace('&', "&amp;").replace('<', "&lt;"))).collect();
        let b = Bytes::from(format!("<CompleteMultipartUpload xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\">{parts}</CompleteMultipartUpload>"));
        let r = self.request("POST", &format!("{key}?uploadId={id}"), &[("content-type", "application/xml".into())], Payload::Bytes(&b), TIMEOUT * 10).await?;
        let status = r.status();
        // this can fail with status 200, or succeed at a try whose answer got lost
        let b = text(r).await;
        if (status.is_success() && !b.contains("<Error>")) || (b.contains("NoSuchUpload") && self.head(key).await?.is_some()) {
            return Ok(());
        }
        Err(format!("S3 could not put {key} together: {status} {}", b.chars().take(300).collect::<String>()))
    }

    pub async fn put(&self, sha: &str, thumb: bool, hidden: bool, body: Payload<'_>, kind: &str) -> Result<(), String> {
        self.put_key(&self.key(sha, thumb, hidden), body, kind).await
    }
    /// (body, its length, whether it's the requested range rather than the whole object)
    pub async fn get(&self, sha: &str, thumb: bool, hidden: bool, range: Option<(u64, u64)>) -> Result<Option<(Body, Option<u64>, bool)>, String> {
        let h: Vec<_> = range.map(|(a, b)| ("range", format!("bytes={a}-{b}"))).into_iter().collect();
        for key in self.places(sha, thumb, hidden) {
            let r = self.request("GET", &key, &h, Payload::None, TIMEOUT).await?;
            if absent(r.status().as_u16()) {
                continue;
            }
            if !r.status().is_success() {
                return fail(r, "GET", &key).await;
            }
            let (n, part) = (length(&r), r.status() == 206);
            return Ok(Some((r.into_body().map_err(std::io::Error::other).boxed_unsync(), n, part)));
        }
        Ok(None)
    }
    pub async fn has(&self, sha: &str, hidden: bool, size: u64) -> Result<bool, String> {
        for key in self.places(sha, false, hidden) {
            if let Some(n) = self.head(&key).await? {
                return Ok(n.is_none_or(|n| n == size));
            }
        }
        Ok(false)
    }
    pub async fn delete(&self, sha: &str) -> Result<(), String> {
        for key in self.places(sha, false, false).into_iter().chain(self.places(sha, true, false)) {
            self.delete_key(&key).await?;
        }
        Ok(())
    }
    /// Moves a blob out of public reach, or back.
    pub async fn hide(&self, sha: &str, hidden: bool, thumb: bool) -> Result<(), String> {
        if self.cfg.public_url.is_none() {
            return Ok(());
        }
        if !self.move_key(&self.key(sha, false, !hidden), &self.key(sha, false, hidden)).await? {
            return Err(format!("S3: {sha} is not in the bucket"));
        }
        if thumb {
            self.move_key(&self.key(sha, true, !hidden), &self.key(sha, true, hidden)).await?;
        }
        Ok(())
    }
    /// Whether blobs that aren't public have other names under these settings.
    pub fn hides_differently(&self, other: &S3) -> bool {
        self.key("x", false, true) != other.key("x", false, true)
    }
    /// Renames a hidden blob from what it was called under the previous settings for this bucket.
    pub async fn adopt(&self, before: &S3, sha: &str, thumb: bool) -> Result<(), String> {
        for t in [false, true].into_iter().take(1 + thumb as usize) {
            self.move_key(&before.key(sha, t, true), &self.key(sha, t, true)).await?;
        }
        Ok(())
    }
    /// Writes, reads and removes a small object, so a wrong setup shows right away instead of with the first upload.
    pub async fn check(&self) -> Result<(), String> {
        let key = format!("beamhop-startup-check-{}", hex(&random::<6>()));
        self.put_key(&key, Payload::Bytes(&Bytes::from_static(b"ok")), "text/plain").await?;
        let r = self.request("GET", &key, &[], Payload::None, TIMEOUT).await?;
        if !r.status().is_success() {
            return fail(r, "GET", &key).await;
        }
        if text(r).await != "ok" {
            return Err("the bucket returned something else than what was written".into());
        }
        self.delete_key(&key).await
    }
}

/// An object of unknown size, written in parts from a thread that may block. Holds one part in memory.
pub struct Parts {
    s3: Arc<S3>,
    key: String,
    max: usize,
    rt: tokio::runtime::Handle,
    buf: Vec<u8>,
    id: Option<String>,
    tags: Vec<String>,
    size: u64,
}
impl Parts {
    pub fn new(s3: Arc<S3>, key: String, max: usize, rt: tokio::runtime::Handle) -> Parts {
        Parts { s3, key, max, rt, buf: Vec::new(), id: None, tags: vec![], size: 0 }
    }
    fn send(&mut self) -> Result<(), String> {
        let id = match self.id.clone() {
            Some(i) => i,
            None => self.id.insert(self.rt.block_on(self.s3.begin(&self.key))?).clone(),
        };
        let b = Bytes::from(std::mem::take(&mut self.buf));
        self.tags.push(self.rt.block_on(self.s3.part(&self.key, &id, self.tags.len() + 1, &b))?);
        Ok(())
    }
    /// Returns the object's size once it's there as a whole.
    pub fn finish(mut self) -> Result<u64, String> {
        let r = (|| {
            if self.id.is_none() {
                let b = Bytes::from(std::mem::take(&mut self.buf));
                self.rt.block_on(self.s3.put_key(&self.key, Payload::Bytes(&b), mime::OCTETS))?;
            } else {
                self.send()?;
                self.rt.block_on(self.s3.complete(&self.key, self.id.as_ref().unwrap(), &self.tags))?;
            }
            match self.rt.block_on(self.s3.head(&self.key))? {
                Some(n) if n.is_none_or(|n| n == self.size) => Ok(self.size),
                _ => Err(format!("{} is not in the bucket as it should be", self.key)),
            }
        })();
        if r.is_err() {
            self.abort();
        }
        r
    }
    /// Parts already sent would go on costing money.
    pub fn abort(self) {
        if let Some(id) = &self.id {
            let _ = self.rt.block_on(self.s3.delete_key(&format!("{}?uploadId={id}", self.key)));
        }
    }
}
impl std::io::Write for Parts {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        if self.buf.len() == self.max {
            self.send().map_err(std::io::Error::other)?;
        }
        let n = b.len().min(self.max - self.buf.len());
        self.buf.extend_from_slice(&b[..n]);
        self.size += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn signing() {
        // RFC 4231, test case 2
        assert_eq!(hex(&hmac(b"Jefe", b"what do ya want for nothing?")), "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843");
        // the example in Amazon's documentation
        let c = format!("GET\n/test.txt\n\nhost:examplebucket.s3.amazonaws.com\nrange:bytes=0-9\nx-amz-content-sha256:{EMPTY}\nx-amz-date:20130524T000000Z\n\nhost;range;x-amz-content-sha256;x-amz-date\n{EMPTY}");
        let s = signature("wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY", "us-east-1", "20130524T000000Z", &c);
        assert_eq!(s.1, "f0e8bdb87c964420e857bd35b5d6ed310bd44f0170aba48dd91039c6036bdb41");
        assert_eq!(timestamp(0), "19700101T000000Z");
        assert_eq!(timestamp(1_709_210_096), "20240229T123456Z");
        assert_eq!(timestamp(1_798_761_599), "20261231T235959Z");
    }
}
