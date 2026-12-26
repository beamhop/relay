//! Nostr events: parsing, canonical serialization, verification, and the packed record used both in memory
//! and on disk.
//!
//! A record is a fixed header, one 17-byte entry per single-letter tag, then the event's JSON. Matching a filter
//! only touches the first two parts, and sending an event copies the JSON straight out of the memory map.
use crate::util::{Key32, hex, push_hex, unhex};
use secp256k1::{Keypair, SECP256K1, XOnlyPublicKey, schnorr::Signature};
use serde::de::{self, DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use std::borrow::Cow;
use std::fmt;
use std::ops::Deref;
use std::sync::Arc;

/// 128-bit stand-in for an id, pubkey or tag value.
pub type K16 = [u8; 16];

/// First 16 bytes of an id or pubkey: matching a chosen one takes 2^128 work.
pub fn k16(b: &Key32) -> K16 {
    b[..16].try_into().unwrap()
}

/// Tag values that are 32-byte hex use their first 16 bytes; anything else is hashed with the database's secret seed.
pub fn tag_key(v: &str, seed: u64) -> K16 {
    match unhex::<32>(v) {
        Some(b) => k16(&b),
        None => xxhash_rust::xxh3::xxh3_128_with_seed(v.as_bytes(), seed).to_be_bytes(),
    }
}

/// All tags in one arena: a contact list with thousands of entries costs three allocations.
#[derive(Default, Clone)]
pub struct Tags {
    text: String,
    /// end offset of each value in `text`
    vals: Vec<u32>,
    /// end index of each tag in `vals`
    ends: Vec<u32>,
}
#[derive(Clone, Copy)]
pub struct Tag<'a> {
    tags: &'a Tags,
    from: usize,
    to: usize,
}
impl<'a> Tag<'a> {
    pub fn len(&self) -> usize {
        self.to - self.from
    }
    pub fn get(&self, i: usize) -> Option<&'a str> {
        let at = self.from + i;
        if at >= self.to {
            return None;
        }
        let start = if at == 0 { 0 } else { self.tags.vals[at - 1] as usize };
        Some(&self.tags.text[start..self.tags.vals[at] as usize])
    }
    pub fn name(&self) -> &'a str {
        self.get(0).unwrap_or("")
    }
    pub fn value(&self) -> &'a str {
        self.get(1).unwrap_or("")
    }
    pub fn iter(self) -> impl Iterator<Item = &'a str> {
        (0..self.len()).filter_map(move |i| self.get(i))
    }
}
impl Tags {
    pub fn len(&self) -> usize {
        self.ends.len()
    }
    pub fn is_empty(&self) -> bool {
        self.ends.is_empty()
    }
    pub fn iter(&self) -> impl Iterator<Item = Tag<'_>> {
        (0..self.ends.len()).map(move |i| Tag {
            tags: self,
            from: if i == 0 { 0 } else { self.ends[i - 1] as usize },
            to: self.ends[i] as usize,
        })
    }
    pub fn push<S: AsRef<str>>(&mut self, tag: impl IntoIterator<Item = S>) {
        for v in tag {
            self.push_val(v.as_ref());
        }
        self.ends.push(self.vals.len() as u32);
    }
    fn push_val(&mut self, v: &str) {
        self.text.push_str(v);
        self.vals.push(self.text.len() as u32);
    }
    pub fn from_vec(v: &[Vec<String>]) -> Self {
        let mut t = Tags::default();
        for tag in v {
            t.push(tag);
        }
        t
    }
    /// Value of the first tag with this name.
    pub fn find(&self, name: &str) -> Option<&str> {
        self.iter().find(|t| t.name() == name).map(|t| t.value())
    }
    pub fn has(&self, name: &str) -> bool {
        self.iter().any(|t| t.name() == name)
    }
    pub fn values<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a str> + 'a {
        self.iter().filter(move |t| t.name() == name).filter_map(|t| t.get(1))
    }
}

#[derive(Clone)]
pub struct Ev {
    pub id: Key32,
    pub pubkey: Key32,
    pub sig: [u8; 64],
    pub created_at: u64,
    pub kind: u16,
    pub tags: Tags,
    pub content: String,
}

pub struct ParseError {
    pub id: Option<String>,
    pub reason: &'static str,
}

/// Timestamps are stored in 5 bytes (good until the year 36812).
pub const MAX_TIME: u64 = (1 << 40) - 1;

/// JSON string escaping as every Nostr implementation does it for event ids.
pub fn push_escaped(out: &mut Vec<u8>, s: &str) {
    let b = s.as_bytes();
    let mut start = 0;
    for (i, &c) in b.iter().enumerate() {
        if c >= 0x20 && c != b'"' && c != b'\\' {
            continue;
        }
        out.extend_from_slice(&b[start..i]);
        start = i + 1;
        match c {
            b'"' => out.extend_from_slice(b"\\\""),
            b'\\' => out.extend_from_slice(b"\\\\"),
            b'\n' => out.extend_from_slice(b"\\n"),
            b'\r' => out.extend_from_slice(b"\\r"),
            b'\t' => out.extend_from_slice(b"\\t"),
            8 => out.extend_from_slice(b"\\b"),
            12 => out.extend_from_slice(b"\\f"),
            _ => out.extend_from_slice(format!("\\u{c:04x}").as_bytes()),
        }
    }
    out.extend_from_slice(&b[start..]);
}
pub fn push_json_str(out: &mut Vec<u8>, s: &str) {
    out.push(b'"');
    push_escaped(out, s);
    out.push(b'"');
}
pub fn push_num(out: &mut Vec<u8>, mut n: u64) {
    let mut buf = [0u8; 20];
    let mut i = 20;
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(&buf[i..]);
}

pub fn is_replaceable(k: u16) -> bool {
    k == 0 || k == 3 || (10000..20000).contains(&k)
}
pub fn is_ephemeral(k: u16) -> bool {
    (20000..30000).contains(&k)
}
pub fn is_addressable(k: u16) -> bool {
    (30000..40000).contains(&k)
}

impl Ev {
    pub fn parse(json: &str) -> Result<Ev, ParseError> {
        let mut raw = RawEv::default();
        let mut de = serde_json::Deserializer::from_str(json);
        let parsed = RawSeed(&mut raw).deserialize(&mut de).and_then(|_| de.end());
        let id = raw.id.as_deref().map(str::to_owned);
        let fail = |reason| Err(ParseError { id: id.clone(), reason });
        if let Err(e) = parsed {
            if let Some(r) = raw.error {
                return fail(r);
            }
            // serde_json refuses lone surrogates while decoding a string
            return fail(if e.is_syntax() && { let m = e.to_string(); m.contains("surrogate") || m.contains("hex escape") } {
                "invalid: strings must be valid unicode (lone surrogate)"
            } else {
                "invalid: malformed event"
            });
        }
        let Some(eid) = raw.id.as_deref().and_then(unhex) else { return fail("invalid: bad event id") };
        let Some(pubkey) = raw.pubkey.as_deref().and_then(unhex) else { return fail("invalid: bad pubkey") };
        let Some(sig) = raw.sig.as_deref().and_then(unhex) else { return fail("invalid: bad signature format") };
        let Some(created_at) = raw.created_at.filter(|t| *t <= MAX_TIME) else { return fail("invalid: bad created_at") };
        let Some(kind) = raw.kind.and_then(|k| u16::try_from(k).ok()) else { return fail("invalid: bad kind") };
        let Some(content) = raw.content else { return fail("invalid: content must be a string") };
        let Some(tags) = raw.tags else { return fail("invalid: tags must be an array") };
        if content.contains('\0') {
            return fail("invalid: content must not contain NUL characters");
        }
        if tags.text.contains('\0') {
            return fail("invalid: tag values must not contain NUL characters");
        }
        let ev = Ev { id: eid, pubkey, sig, created_at, kind, tags, content };
        if is_addressable(kind) && ev.d().len() > 1024 {
            return fail("invalid: \"d\" tag longer than 1024 bytes");
        }
        Ok(ev)
    }

    pub fn d(&self) -> &str {
        self.tags.find("d").unwrap_or("")
    }

    fn push_tags(&self, out: &mut Vec<u8>) {
        out.push(b'[');
        for (i, t) in self.tags.iter().enumerate() {
            out.extend_from_slice(if i == 0 { b"[" } else { b",[" });
            for (j, v) in t.iter().enumerate() {
                if j > 0 {
                    out.push(b',');
                }
                push_json_str(out, v);
            }
            out.push(b']');
        }
        out.push(b']');
    }

    /// `[0,"pubkey",created_at,kind,tags,"content"]`; returns the span holding `tags,"content"`.
    fn canonical(&self) -> (Vec<u8>, usize, usize) {
        let mut out = Vec::with_capacity(128 + self.content.len() + self.content.len() / 16 + self.tags.text.len() + self.tags.vals.len() * 4);
        out.extend_from_slice(b"[0,\"");
        push_hex(&mut out, &self.pubkey);
        out.extend_from_slice(b"\",");
        push_num(&mut out, self.created_at);
        out.push(b',');
        push_num(&mut out, self.kind as u64);
        out.push(b',');
        let tags_at = out.len();
        self.push_tags(&mut out);
        let tags_end = out.len();
        out.push(b',');
        push_json_str(&mut out, &self.content);
        out.push(b']');
        (out, tags_at, tags_end)
    }

    pub fn compute_id(&self) -> Key32 {
        crate::util::sha256(&self.canonical().0)
    }

    /// Checks the id and builds the packed record. The signature is checked separately (`verify_sig`).
    pub fn pack(&self, seed: u64) -> Option<Event> {
        let (canon, t0, t1) = self.canonical();
        if crate::util::sha256(&canon) != self.id {
            return None;
        }
        Some(self.pack_with(&canon, t0, t1, seed))
    }

    fn pack_with(&self, canon: &[u8], t0: usize, t1: usize, seed: u64) -> Event {
        let mut keys: Vec<u8> = Vec::new();
        for t in self.tags.iter() {
            let n = t.name().as_bytes();
            if let ([l], Some(v)) = (n, t.get(1)) {
                if l.is_ascii_alphabetic() && keys.len() < 17 * 60_000 {
                    keys.push(*l);
                    keys.extend_from_slice(&tag_key(v, seed));
                }
            }
        }
        let mut out = Vec::with_capacity(HEAD + keys.len() + canon.len() + 360);
        out.extend_from_slice(&self.id);
        out.extend_from_slice(&self.pubkey);
        out.extend_from_slice(&self.created_at.to_le_bytes());
        out.extend_from_slice(&self.expiration().unwrap_or(0).to_le_bytes());
        out.extend_from_slice(&self.kind.to_le_bytes());
        out.extend_from_slice(&((keys.len() / 17) as u16).to_le_bytes());
        out.extend_from_slice(&keys);
        out.extend_from_slice(b"{\"id\":\"");
        push_hex(&mut out, &self.id);
        out.extend_from_slice(b"\",\"pubkey\":\"");
        push_hex(&mut out, &self.pubkey);
        out.extend_from_slice(b"\",\"created_at\":");
        push_num(&mut out, self.created_at);
        out.extend_from_slice(b",\"kind\":");
        push_num(&mut out, self.kind as u64);
        out.extend_from_slice(b",\"tags\":");
        out.extend_from_slice(&canon[t0..t1]);
        out.extend_from_slice(b",\"content\":");
        out.extend_from_slice(&canon[t1 + 1..canon.len() - 1]);
        out.extend_from_slice(b",\"sig\":\"");
        push_hex(&mut out, &self.sig);
        out.extend_from_slice(b"\"}");
        Event(out.into())
    }

    pub fn verify_sig(&self) -> bool {
        let Ok(pk) = XOnlyPublicKey::from_byte_array(self.pubkey) else { return false };
        SECP256K1.verify_schnorr(&Signature::from_byte_array(self.sig), &self.id, &pk).is_ok()
    }

    /// NIP-40 expiration timestamp.
    pub fn expiration(&self) -> Option<u64> {
        self.tags.find("expiration").and_then(|v| v.parse::<u64>().ok()).filter(|t| *t > 0 && *t <= MAX_TIME)
    }

    pub fn sign(key: &Keypair, kind: u16, created_at: u64, tags: Tags, content: String) -> Ev {
        let mut ev = Ev { id: [0; 32], pubkey: key.x_only_public_key().0.serialize(), sig: [0; 64], created_at, kind, tags, content };
        ev.id = ev.compute_id();
        ev.sig = SECP256K1.sign_schnorr_with_rng(&ev.id, key, &mut secp256k1::rand::rng()).to_byte_array();
        ev
    }
}

const HEAD: usize = 84;

/// A packed record, borrowed (usually from the memory map).
#[derive(Clone, Copy)]
pub struct EventRef<'a>(pub &'a [u8]);
/// A packed record owned by the process and shared between subscribers.
#[derive(Clone)]
pub struct Event(pub Arc<[u8]>);

impl Event {
    pub fn view(&self) -> EventRef<'_> {
        EventRef(&self.0)
    }
}
impl<'a> EventRef<'a> {
    pub fn id(&self) -> &'a Key32 {
        self.0[..32].try_into().unwrap()
    }
    pub fn pubkey(&self) -> &'a Key32 {
        self.0[32..64].try_into().unwrap()
    }
    pub fn created_at(&self) -> u64 {
        u64::from_le_bytes(self.0[64..72].try_into().unwrap())
    }
    /// 0 when the event doesn't expire.
    pub fn expiration(&self) -> u64 {
        u64::from_le_bytes(self.0[72..80].try_into().unwrap())
    }
    pub fn kind(&self) -> u16 {
        u16::from_le_bytes(self.0[80..82].try_into().unwrap())
    }
    fn ntags(&self) -> usize {
        u16::from_le_bytes(self.0[82..84].try_into().unwrap()) as usize
    }
    pub fn tag_keys(&self) -> impl Iterator<Item = (u8, &'a K16)> + 'a {
        let b: &'a [u8] = &self.0[HEAD..HEAD + self.ntags() * 17];
        b.as_chunks::<17>().0.iter().map(|c| (c[0], c[1..].try_into().unwrap()))
    }
    pub fn has_tag(&self, letter: u8, key: &K16) -> bool {
        self.tag_keys().any(|(l, k)| l == letter && k == key)
    }
    pub fn json(&self) -> &'a [u8] {
        &self.0[HEAD + self.ntags() * 17..]
    }
    pub fn json_str(&self) -> &'a str {
        std::str::from_utf8(self.json()).unwrap_or("{}")
    }
    pub fn parse(&self) -> Option<Ev> {
        Ev::parse(self.json_str()).ok()
    }
    pub fn id_hex(&self) -> String {
        hex(self.id())
    }
    pub fn to_owned(self) -> Event {
        Event(self.0.into())
    }
}
impl Deref for Event {
    type Target = [u8];
    fn deref(&self) -> &[u8] {
        &self.0
    }
}

// ------------------------------------------------------------------ JSON

#[derive(Default)]
struct RawEv<'a> {
    id: Option<Cow<'a, str>>,
    pubkey: Option<Cow<'a, str>>,
    sig: Option<Cow<'a, str>>,
    created_at: Option<u64>,
    kind: Option<u64>,
    tags: Option<Tags>,
    content: Option<String>,
    error: Option<&'static str>,
}

struct CowStr<'a>(Cow<'a, str>);
impl<'de> de::Deserialize<'de> for CowStr<'de> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = CowStr<'de>;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a string")
            }
            fn visit_borrowed_str<E>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(CowStr(Cow::Borrowed(v)))
            }
            fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
                Ok(CowStr(Cow::Owned(v.to_owned())))
            }
        }
        d.deserialize_str(V)
    }
}

struct RawSeed<'r, 'a>(&'r mut RawEv<'a>);
impl<'de, 'r> DeserializeSeed<'de> for RawSeed<'r, 'de> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_map(self)
    }
}
impl<'de, 'r> Visitor<'de> for RawSeed<'r, 'de> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an event object")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut m: A) -> Result<(), A::Error> {
        let r = self.0;
        macro_rules! field {
            ($slot:expr, $why:expr) => {{
                match m.next_value() {
                    Ok(v) => $slot = Some(v),
                    Err(e) => {
                        if de_is_type_error(&e) {
                            r.error = Some($why);
                        }
                        return Err(e);
                    }
                }
            }};
        }
        while let Some(k) = m.next_key::<CowStr>()? {
            match &*k.0 {
                "id" => { let v: Option<CowStr>; field!(v, "invalid: bad event id"); r.id = v.map(|c| c.0) }
                "pubkey" => { let v: Option<CowStr>; field!(v, "invalid: bad pubkey"); r.pubkey = v.map(|c| c.0) }
                "sig" => { let v: Option<CowStr>; field!(v, "invalid: bad signature format"); r.sig = v.map(|c| c.0) }
                "created_at" => field!(r.created_at, "invalid: bad created_at"),
                "kind" => field!(r.kind, "invalid: bad kind"),
                "content" => field!(r.content, "invalid: content must be a string"),
                "tags" => {
                    let mut tags = Tags::default();
                    match m.next_value_seed(TagsSeed(&mut tags, 0)) {
                        Ok(()) => r.tags = Some(tags),
                        Err(e) => {
                            if de_is_type_error(&e) {
                                r.error = Some("invalid: tags must be arrays of strings, none empty");
                            }
                            return Err(e);
                        }
                    }
                }
                _ => {
                    m.next_value::<IgnoredAny>()?;
                }
            }
        }
        Ok(())
    }
}
fn de_is_type_error<E: fmt::Display>(e: &E) -> bool {
    let s = e.to_string();
    s.starts_with("invalid type") || s.starts_with("invalid value") || s.starts_with("invalid length")
}

/// depth 0: the list of tags; depth 1: one tag
struct TagsSeed<'r>(&'r mut Tags, u8);
impl<'de> DeserializeSeed<'de> for TagsSeed<'_> {
    type Value = ();
    fn deserialize<D: Deserializer<'de>>(self, d: D) -> Result<(), D::Error> {
        d.deserialize_seq(self)
    }
}
impl<'de> Visitor<'de> for TagsSeed<'_> {
    type Value = ();
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("an array")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut s: A) -> Result<(), A::Error> {
        if self.1 == 0 {
            while s.next_element_seed(TagsSeed(self.0, 1))?.is_some() {}
        } else {
            let before = self.0.vals.len();
            while let Some(v) = s.next_element::<CowStr>()? {
                self.0.push_val(&v.0);
            }
            if self.0.vals.len() == before {
                return Err(de::Error::invalid_length(0, &"a non-empty tag"));
            }
            self.0.ends.push(self.0.vals.len() as u32);
        }
        Ok(())
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    pub fn key(n: u8) -> Keypair {
        Keypair::from_seckey_byte_array(SECP256K1, [n.max(1); 32]).unwrap()
    }
    #[test]
    fn roundtrip() {
        let mut tags = Tags::default();
        tags.push(["e", &"ab".repeat(32), "wss://x"]);
        tags.push(["t", "héllo \"q\"\n"]);
        tags.push(["expiration", "123"]);
        let ev = Ev::sign(&key(1), 1, 1700000000, tags, "hi \u{1}\t\\ 🎉".into());
        assert!(ev.verify_sig());
        let rec = ev.pack(9).unwrap();
        let v = rec.view();
        assert_eq!((v.kind(), v.created_at(), v.expiration()), (1, 1700000000, 123));
        assert!(v.has_tag(b'e', &[0xab; 16]) && v.has_tag(b't', &tag_key("héllo \"q\"\n", 9)));
        let back = v.parse().unwrap();
        assert_eq!(back.id, ev.id);
        assert_eq!(back.content, ev.content);
        assert!(back.verify_sig() && back.pack(9).is_some());
        let js: serde_json::Value = serde_json::from_slice(v.json()).unwrap();
        assert_eq!(js["tags"][1][1], "héllo \"q\"\n");
        let mut bad = ev.clone();
        bad.content.push('x');
        assert!(bad.pack(9).is_none());
    }
    #[test]
    fn errors() {
        let e = |s: &str| Ev::parse(s).err().unwrap().reason;
        assert_eq!(e(r#"{"id":5}"#), "invalid: bad event id");
        assert_eq!(e(r#"{"kind":"x"}"#), "invalid: bad kind");
        assert_eq!(e(r#"{"tags":[[]]}"#), "invalid: tags must be arrays of strings, none empty");
        assert_eq!(e(r#"[1]"#), "invalid: malformed event");
        let ok = Ev::sign(&key(2), 1, 5, Tags::default(), "a".into()).pack(1).unwrap();
        let s = ok.view().json_str().replace("\"a\"", "\"\\ud800\"");
        assert!(e(&s).contains("surrogate"), "{}", e(&s));
    }
}
