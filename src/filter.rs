//! NIP-01 filters. Ids, authors and tag values are kept as 16-byte keys (see `event::K16`), half the size of the
//! originals, since thousands of open subscriptions hold thousands of them each.
use crate::event::{EventRef, K16, k16, tag_key};
use crate::util::unhex;
use serde_json::Value;
use smallvec::SmallVec;

pub const MAX_VALUES: usize = 5000;

#[derive(Clone, Default, Debug)]
pub struct Filter {
    pub ids: Option<Box<[K16]>>,
    pub authors: Option<Box<[K16]>>,
    pub kinds: Option<Box<[u16]>>,
    pub tags: SmallVec<[(u8, Box<[K16]>); 1]>,
    pub since: u64,
    pub until: u64,
    pub limit: Option<u32>,
    pub search: Option<Box<[Box<str>]>>,
}

fn set<T: Ord>(mut v: Vec<T>) -> Box<[T]> {
    v.sort_unstable();
    v.dedup();
    v.into_boxed_slice()
}

impl Filter {
    pub fn all() -> Self {
        Filter { until: u64::MAX, ..Default::default() }
    }
    pub fn kinds(k: &[u16]) -> Self {
        Filter { kinds: Some(set(k.to_vec())), ..Self::all() }
    }
    pub fn with_authors(mut self, a: &[[u8; 32]]) -> Self {
        self.authors = Some(set(a.iter().map(k16).collect()));
        self
    }
    pub fn with_ids(mut self, a: &[[u8; 32]]) -> Self {
        self.ids = Some(set(a.iter().map(k16).collect()));
        self
    }
    pub fn with_tag(mut self, letter: u8, keys: Vec<K16>) -> Self {
        self.tags.push((letter, set(keys)));
        self
    }
    pub fn with_limit(mut self, n: u32) -> Self {
        self.limit = Some(n);
        self
    }

    pub fn parse(v: &Value, seed: u64) -> Result<Filter, String> {
        let Some(o) = v.as_object() else { return Err("invalid: filter must be an object".into()) };
        let mut f = Filter::all();
        let mut total = 0;
        for (k, v) in o {
            if let Some(a) = v.as_array() {
                total += a.len();
                if a.len() > MAX_VALUES || total > MAX_VALUES {
                    return Err(format!("invalid: too many values in one filter (max {MAX_VALUES})"));
                }
            }
            let int = || v.as_u64().ok_or_else(|| format!("invalid: \"{k}\" must be a non-negative integer"));
            match k.as_str() {
                "ids" | "authors" => {
                    let keys = v.as_array().and_then(|a| {
                        a.iter().map(|s| s.as_str().and_then(unhex::<32>).map(|b| k16(&b))).collect::<Option<Vec<_>>>()
                    });
                    let keys = keys.ok_or_else(|| format!("invalid: \"{k}\" must be an array of 64-char lowercase hex strings"))?;
                    *(if k == "ids" { &mut f.ids } else { &mut f.authors }) = Some(set(keys));
                }
                "kinds" => {
                    let kinds = v.as_array().and_then(|a| {
                        a.iter().map(|n| n.as_u64().and_then(|n| u16::try_from(n).ok())).collect::<Option<Vec<_>>>()
                    });
                    f.kinds = Some(set(kinds.ok_or("invalid: \"kinds\" must be an array of integers")?));
                }
                "since" => f.since = int()?,
                "until" => f.until = int()?,
                "limit" => f.limit = Some(int()?.min(u32::MAX as u64) as u32),
                "search" => {
                    let s = v.as_str().ok_or("invalid: \"search\" must be a string")?;
                    if s.chars().count() > 256 {
                        return Err("invalid: search query too long".into());
                    }
                    f.search = Some(crate::search::query_terms(s).into_boxed_slice());
                }
                _ => {
                    let b = k.as_bytes();
                    if b.len() != 2 || b[0] != b'#' || !b[1].is_ascii_alphabetic() {
                        return Err(format!("invalid: unsupported filter key \"{}\"", k.chars().take(40).collect::<String>()));
                    }
                    let vals = v
                        .as_array()
                        .and_then(|a| a.iter().map(|s| s.as_str().map(|s| tag_key(s, seed))).collect::<Option<Vec<_>>>())
                        .ok_or_else(|| format!("invalid: \"{k}\" must be an array of strings"))?;
                    f.tags.push((b[1], set(vals)));
                }
            }
        }
        Ok(f)
    }

    /// Nothing can ever match (an empty list, or an empty time range).
    pub fn is_empty(&self) -> bool {
        self.since > self.until
            || self.ids.as_ref().is_some_and(|v| v.is_empty())
            || self.authors.as_ref().is_some_and(|v| v.is_empty())
            || self.kinds.as_ref().is_some_and(|v| v.is_empty())
            || self.tags.iter().any(|t| t.1.is_empty())
    }

    /// Everything but `search`.
    pub fn matches(&self, e: EventRef) -> bool {
        let at = e.created_at();
        if at < self.since || at > self.until {
            return false;
        }
        if let Some(k) = &self.kinds {
            if k.binary_search(&e.kind()).is_err() {
                return false;
            }
        }
        if let Some(a) = &self.authors {
            if a.binary_search(&k16(e.pubkey())).is_err() {
                return false;
            }
        }
        if let Some(i) = &self.ids {
            if i.binary_search(&k16(e.id())).is_err() {
                return false;
            }
        }
        self.tags.iter().all(|(l, vals)| e.tag_keys().any(|(tl, k)| tl == *l && vals.binary_search(k).is_ok()))
    }

    pub fn matches_search(&self, content_lower: impl FnOnce() -> String) -> bool {
        match &self.search {
            None => true,
            Some(t) if t.is_empty() => true,
            Some(t) => crate::search::text_matches(&content_lower(), t),
        }
    }

    /// Number of values held, for limits on open subscriptions.
    pub fn weight(&self) -> usize {
        1 + self.ids.as_ref().map_or(0, |v| v.len())
            + self.authors.as_ref().map_or(0, |v| v.len())
            + self.kinds.as_ref().map_or(0, |v| v.len())
            + self.tags.iter().map(|t| t.1.len()).sum::<usize>()
            + if self.search.is_some() { 500 } else { 0 }
    }
    pub fn tag(&self, letter: u8) -> Option<&[K16]> {
        self.tags.iter().find(|t| t.0 == letter).map(|t| &*t.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::event::{Ev, Tags, tests::key};
    #[test]
    fn matching() {
        let mut t = Tags::default();
        t.push(["t", "Nostr"]);
        let r = Ev::sign(&key(1), 7, 100, t, String::new()).pack(3).unwrap();
        let v = r.view();
        let f = |s: &str| Filter::parse(&serde_json::from_str(s).unwrap(), 3).unwrap().matches(v);
        assert!(f("{}") && f(r##"{"#t":["x","Nostr"],"kinds":[7],"since":100,"until":100}"##));
        assert!(!f(r##"{"#t":["nostr"]}"##) && !f(r#"{"kinds":[]}"#) && !f(r#"{"since":101}"#) && !f(r#"{"until":99}"#));
        assert!(f(&format!(r#"{{"authors":["{}"]}}"#, crate::util::hex(v.pubkey()))));
        for bad in [r#"{"ids":["ab"]}"#, r#"{"foo":1}"#, r#"{"kinds":[70000]}"#, r#"{"since":-1}"#, "[]", r##"{"#tt":["a"]}"##] {
            assert!(Filter::parse(&serde_json::from_str(bad).unwrap(), 3).is_err(), "{bad}");
        }
    }
}
