//! NIP-50 full-text index: term → compressed lists of event numbers, built in the background by the writer thread.
//!
//! Key: `term \0 first evid`; value: varint gaps between evids, about two bytes per occurrence. Deleted events are
//! skipped when read. Queries walk the rarest term's list newest first and check the other terms on the event itself.
use crate::event::{Ev, EventRef};
use crate::filter::Filter;
use crate::store::{Emit, Snap, Res, Store, WTx};
use std::collections::BTreeMap;
use std::ops::Bound;
use std::time::Instant;

const MAX_TERM: usize = 24;
const CHUNK: usize = 1000;

fn is_cjk(c: char) -> bool {
    matches!(c as u32, 0x3040..=0x30ff | 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xac00..=0xd7af | 0xf900..=0xfaff | 0x20000..=0x2ffff | 0x0e00..=0x0e7f)
}
fn clip(s: &str) -> &str {
    let mut n = s.len().min(MAX_TERM);
    while !s.is_char_boundary(n) {
        n -= 1;
    }
    &s[..n]
}

/// Lowercase words; scripts written without spaces are split into overlapping character pairs.
pub fn terms(lower: &str, mut f: impl FnMut(&str)) {
    for w in lower.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()) {
        if w.is_ascii() || !w.chars().any(is_cjk) {
            f(clip(w));
            continue;
        }
        let at: Vec<usize> = w.char_indices().map(|c| c.0).chain([w.len()]).collect();
        if at.len() <= 3 {
            f(w);
            continue;
        }
        for p in at.windows(3) {
            f(&w[p[0]..p[2]]);
        }
    }
}

/// Terms of a search string. `key:value` extensions we don't implement are ignored, as NIP-50 asks.
pub fn query_terms(q: &str) -> Vec<Box<str>> {
    let mut out: Vec<Box<str>> = Vec::new();
    for w in q.split_whitespace() {
        if let Some((k, v)) = w.split_once(':') {
            if !v.is_empty() && !v.starts_with("//") && k.len() > 1 && k.bytes().all(|b| b.is_ascii_lowercase()) {
                continue;
            }
        }
        terms(&w.to_lowercase(), |t| {
            if out.len() < 16 && !out.iter().any(|o| **o == *t) {
                out.push(t.into());
            }
        });
    }
    out
}
/// Short ASCII terms only match whole words; expanding them would touch most of the index.
fn expands(term: &str) -> bool {
    term.len() >= 3
}
fn hit(word: &str, term: &str) -> bool {
    if expands(term) { word.starts_with(term) } else { word == term }
}
pub fn text_matches(lower: &str, query: &[Box<str>]) -> bool {
    score(lower, query) > 0.0
}
/// 0 unless every term occurs; higher for more occurrences in shorter texts.
fn score(lower: &str, query: &[Box<str>]) -> f32 {
    let mut hits = [0u32; 16];
    let mut words = 0u32;
    terms(lower, |w| {
        words += 1;
        for (i, q) in query.iter().enumerate() {
            if hit(w, q) {
                hits[i] += if w == &**q { 2 } else { 1 };
            }
        }
    });
    let mut s = 0.0;
    for h in &hits[..query.len().min(16)] {
        if *h == 0 {
            return 0.0;
        }
        s += (1.0 + *h as f32).ln();
    }
    s / (8.0 + words as f32).ln()
}

pub fn searchable(kind: u16) -> bool {
    !matches!(kind, 3..=8 | 13..=16 | 443..=445 | 1059 | 1060 | 9734 | 9735 | 10000..=10102 | 20000..=30009 | 30078)
}
pub fn text_of(e: &Ev) -> String {
    let mut s = String::with_capacity(e.content.len() + 32);
    s.push_str(&e.content);
    for t in e.tags.iter().filter(|t| matches!(t.name(), "title" | "summary" | "subject" | "name" | "description" | "t")) {
        s.push(' ');
        s.push_str(t.value());
    }
    s.to_lowercase()
}

fn varint(out: &mut Vec<u8>, mut n: u64) {
    while n >= 128 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}
fn decode(first: u64, v: &[u8], out: &mut Vec<u64>) {
    let (mut at, mut n, mut sh) = (first, 0u64, 0);
    out.push(at);
    for &b in v {
        n |= ((b & 127) as u64) << sh;
        if b & 128 != 0 {
            sh = (sh + 7).min(63);
        } else {
            at += n;
            out.push(at);
            (n, sh) = (0, 0);
        }
    }
}
fn last_of(first: u64, v: &[u8]) -> u64 {
    let mut o = Vec::new();
    decode(first, v, &mut o);
    *o.last().unwrap()
}
fn key(term: &str, evid: u64) -> Vec<u8> {
    let mut k = Vec::with_capacity(term.len() + 7);
    k.extend_from_slice(term.as_bytes());
    k.push(0);
    k.extend_from_slice(&evid.to_be_bytes()[2..]);
    k
}
fn key_evid(k: &[u8]) -> u64 {
    let mut e = [0u8; 8];
    e[2..].copy_from_slice(&k[k.len() - 6..]);
    u64::from_be_bytes(e)
}

/// Indexes up to `max` events after the last indexed one. Returns how many were looked at.
pub fn index_some(w: &mut WTx, max: usize) -> Res<usize> {
    let from: u64 = w.kv_get("meta", "indexed")?.unwrap_or(0);
    let mut post: BTreeMap<Box<str>, Vec<u64>> = BTreeMap::new();
    let (mut n, mut last) = (0, from);
    w.each_after(from, max, |evid, e| {
        n += 1;
        last = evid;
        if !searchable(e.kind()) {
            return;
        }
        let Some(ev) = e.parse() else { return };
        let mut left = 600;
        terms(&text_of(&ev), |t| {
            if left == 0 {
                return;
            }
            left -= 1;
            match post.get_mut(t) {
                Some(v) if v.last() == Some(&evid) => {}
                Some(v) => v.push(evid),
                None => {
                    post.insert(t.into(), vec![evid]);
                }
            }
        });
    })?;
    if n == 0 {
        return Ok(0);
    }
    let db = w.store.terms;
    for (term, evids) in post {
        let mut chunk = match db.get_lower_than_or_equal_to(&w.t, &key(&term, u64::MAX >> 16))? {
            Some((k, v)) if k.len() == term.len() + 7 && k.starts_with(term.as_bytes()) && v.len() < CHUNK => {
                let first = key_evid(k);
                Some((first, v.to_vec(), last_of(first, v)))
            }
            _ => None,
        };
        for e in evids {
            match &mut chunk {
                Some((_, v, last)) if v.len() < CHUNK => {
                    varint(v, e - *last);
                    *last = e;
                }
                _ => {
                    if let Some((first, v, _)) = chunk.take() {
                        db.put(&mut w.t, &key(&term, first), &v)?;
                    }
                    chunk = Some((e, Vec::new(), e));
                }
            }
        }
        if let Some((first, v, _)) = chunk {
            db.put(&mut w.t, &key(&term, first), &v)?;
        }
    }
    w.kv_put("meta", "indexed", &last)?;
    Ok(n)
}

/// Best matches of a search filter, most relevant first. Gives up looking for more at `deadline`.
pub fn search(s: &Store, t: &Snap, f: &Filter, limit: usize, deadline: Instant, mut visible: impl FnMut(EventRef) -> bool, mut emit: impl FnMut(EventRef) -> Emit) -> Res<()> {
    let Some(query) = f.search.as_deref().filter(|q| !q.is_empty() && !f.is_empty()) else { return Ok(()) };
    // chunks of the rarest term
    let mut best: Option<Vec<(u64, &[u8])>> = None;
    for term in query {
        let mut chunks = Vec::new();
        let lo = if expands(term) { term.as_bytes().to_vec() } else { key(term, 0) };
        let cap = best.as_ref().map_or(20_000, |b: &Vec<_>| b.len());
        for r in s.terms.prefix_iter(&t.t, if expands(term) { &lo } else { &lo[..term.len() + 1] })? {
            let (k, v) = r?;
            chunks.push((key_evid(k), v));
            if chunks.len() > cap {
                break;
            }
        }
        if best.as_ref().is_none_or(|b| chunks.len() < b.len()) {
            best = Some(chunks);
        }
    }
    let mut chunks = best.unwrap_or_default();
    chunks.sort_unstable_by_key(|c| std::cmp::Reverse(c.0));
    let want = (limit * 5).clamp(50, 1000).max(limit);
    let mut found: Vec<(f32, u64)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    let mut evids = Vec::new();
    let mut chunks = chunks.into_iter();
    let mut more = true;
    while more && found.len() < want && Instant::now() <= deadline {
        // a few at a time: a remote database is asked for all of them at once
        evids.clear();
        while evids.len() < 64 {
            let Some((first, v)) = chunks.next() else {
                more = false;
                break;
            };
            let from = evids.len();
            decode(first, v, &mut evids);
            evids[from..].reverse();
        }
        evids.retain(|e| seen.insert(*e));
        for some in evids.chunks(256) {
            if found.len() >= want || Instant::now() > deadline {
                break;
            }
            s.each(t, some, |e, r| {
                if found.len() >= want || !f.matches(r) || !visible(r) {
                    return;
                }
                let Some(ev) = r.parse() else { return };
                let sc = score(&text_of(&ev), query);
                if sc > 0.0 {
                    found.push((sc, e));
                }
            })?;
        }
    }
    found.sort_by(|a, b| b.0.total_cmp(&a.0).then(b.1.cmp(&a.1)));
    let best: Vec<u64> = found.into_iter().take(limit).map(|f| f.1).collect();
    s.each(t, &best, |_, r| {
        emit(r);
    })
}

/// Bound helper kept here so `store` doesn't need to know the key layout.
pub fn clear(w: &mut WTx) -> Res<()> {
    let db = w.store.terms;
    db.delete_range(&mut w.t, &(Bound::<&[u8]>::Unbounded, Bound::Unbounded))?;
    w.kv_put("meta", "indexed", &0u64)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Tags, tests::key as sk};
    use std::time::Duration;
    #[test]
    fn index_and_search() {
        let dir = crate::store::tests::tmp();
        let s = Store::open(&dir, 1 << 30).unwrap();
        for i in 0..3000u64 {
            let text = match i {
                10 => "Bitcoin mining in Amsterdam".to_string(),
                20 => "bitcoin bitcoin bitcoin".to_string(),
                30 => "日本語のテキスト".to_string(),
                _ => format!("filler word{i} common"),
            };
            let e = Ev::sign(&sk(1), 1, 1000 + i, Tags::default(), text).pack(s.seed).unwrap();
            let mut w = WTx::begin(&s).unwrap();
            w.save(&e).unwrap();
            w.commit().unwrap();
        }
        loop {
            let mut w = WTx::begin(&s).unwrap();
            let n = index_some(&mut w, 700).unwrap();
            w.commit().unwrap();
            if n == 0 {
                break;
            }
        }
        let find = |q: &str, limit| {
            let f = Filter::parse(&serde_json::json!({ "search": q }), s.seed).unwrap();
            let t = s.read().unwrap();
            let mut out = Vec::new();
            search(&s, &t, &f, limit, Instant::now() + Duration::from_secs(9), |_| true, |r| {
                out.push(r.created_at() - 1000);
                Emit::Sent
            })
            .unwrap();
            out
        };
        assert_eq!(find("BITCOIN", 10), [20, 10]);
        assert_eq!(find("bitcoin amster language:en", 10), [10]);
        assert_eq!(find("テキスト", 10), [30]);
        assert_eq!(find("word2999", 10), [2999]);
        assert_eq!(find("co", 10), Vec::<u64>::new());
        assert_eq!(find("common", 5000).len(), 2997);
        assert!(find("nothing", 10).is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
