//! Scores events for signs of spam: floods of the same text, link density, mention floods, new accounts posting fast.
use beamhop_plugin::serde::{Deserialize, Serialize};
use beamhop_plugin::serde_json::{Value, json};
use beamhop_plugin::{Decision, Incoming, Plugin, now_ms, plugin};
use std::collections::HashMap;

#[derive(Deserialize, Serialize, Clone)]
#[serde(crate = "beamhop_plugin::serde", rename_all = "camelCase", default)]
pub struct Settings {
    kinds: Vec<u16>,
    threshold: f64,
    action: String,
    exempt_pubkeys: Vec<String>,
    exempt_members: bool,
    duplicate_window_sec: u64,
    duplicate_max_pubkeys: usize,
    duplicate_min_length: usize,
    duplicate_weight: f64,
    repeat_max_per_pubkey: u32,
    repeat_weight: f64,
    max_links: usize,
    max_link_ratio: f64,
    link_weight: f64,
    max_mentions: usize,
    mention_weight: f64,
    new_account_age_sec: u64,
    new_account_events_per_minute: usize,
    new_account_link_weight: f64,
    rate_weight: f64,
}
impl Default for Settings {
    fn default() -> Self {
        Settings {
            kinds: vec![1, 1111, 42, 9802, 30023], threshold: 1.0, action: "reject".into(), exempt_pubkeys: vec![], exempt_members: false,
            duplicate_window_sec: 900, duplicate_max_pubkeys: 3, duplicate_min_length: 20, duplicate_weight: 1.0, repeat_max_per_pubkey: 3, repeat_weight: 0.6,
            max_links: 4, max_link_ratio: 0.5, link_weight: 0.6, max_mentions: 25, mention_weight: 1.0, new_account_age_sec: 3600,
            new_account_events_per_minute: 5, new_account_link_weight: 0.4, rate_weight: 1.0,
        }
    }
}

struct Seen {
    at: u64,
    /// pubkey → times posted
    by: Vec<(u64, u32)>,
}
#[derive(Default)]
pub struct SpamFilter {
    s: Settings,
    texts: HashMap<u64, Seen>,
    /// author → recent posts (ms)
    rate: HashMap<u64, Vec<u64>>,
}
/// Strangers decide how many different texts and authors there are.
const MAX_KEYS: usize = 50_000;

fn hash(s: &str) -> u64 {
    s.bytes().fold(0xcbf29ce484222325, |h, b| (h ^ b as u64).wrapping_mul(0x100000001b3))
}
fn is_link(w: &str) -> bool {
    w.contains("http://") || w.contains("https://") || w.starts_with("www.")
}

impl SpamFilter {
    fn score(&mut self, m: &Incoming, now: u64) -> (f64, Vec<String>) {
        let s = &self.s;
        let (mut score, mut why) = (0.0, vec![]);
        let words: Vec<&str> = m.event.content.split_whitespace().collect();
        let links = words.iter().filter(|w| is_link(w)).count();
        if links > s.max_links {
            score += s.link_weight;
            why.push(format!("{links} links"));
        } else if links >= 2 && links as f64 / words.len() as f64 > s.max_link_ratio {
            score += s.link_weight;
            why.push("mostly links".into());
        }
        let mentions = m.event.tags.iter().filter(|t| t.first().is_some_and(|n| n == "p")).count();
        if mentions > s.max_mentions {
            score += s.mention_weight;
            why.push(format!("{mentions} mentions"));
        }
        let author = hash(&m.event.pubkey);
        let text = words.iter().map(|w| if is_link(w) { "<url>".into() } else { w.to_lowercase() }).collect::<Vec<_>>().join(" ");
        if text.len() >= s.duplicate_min_length {
            if self.texts.len() >= MAX_KEYS {
                self.texts.clear();
            }
            let t = self.texts.entry(hash(&text)).or_insert(Seen { at: now, by: vec![] });
            if now - t.at > s.duplicate_window_sec * 1000 {
                t.by.clear();
            }
            t.at = now;
            let times = match t.by.iter_mut().find(|b| b.0 == author) {
                Some(b) => {
                    b.1 += 1;
                    b.1
                }
                None => {
                    // one more author than the limit is all the verdict needs
                    if t.by.len() <= s.duplicate_max_pubkeys {
                        t.by.push((author, 1));
                    }
                    1
                }
            };
            if t.by.len() > s.duplicate_max_pubkeys {
                score += s.duplicate_weight;
                why.push(format!("same text from {} authors", t.by.len()));
            }
            if times > s.repeat_max_per_pubkey {
                score += s.repeat_weight;
                why.push(format!("repeated {times} times"));
            }
        }
        if m.first_seen == 0 || now / 1000 < m.first_seen + s.new_account_age_sec {
            if self.rate.len() >= MAX_KEYS {
                self.rate.clear();
            }
            let r = self.rate.entry(author).or_default();
            r.retain(|t| now - t < 60_000);
            r.push(now);
            if r.len() > s.new_account_events_per_minute {
                score += s.rate_weight;
                why.push("new account posting fast".into());
            }
            if links > 0 {
                score += s.new_account_link_weight;
                why.push("new account posting links".into());
            }
        }
        (score, why)
    }
}

impl Plugin for SpamFilter {
    const VERSION: &str = env!("CARGO_PKG_VERSION");
    const DESCRIPTION: &str = "Scores posts for signs of spam: repeated text, link and mention floods, new accounts posting fast.";
    type Settings = Settings;
    fn schema() -> Value {
        let d = beamhop_plugin::serde_json::to_value(Settings::default()).unwrap();
        let p = |k: &str, kind: &str, title: &str, help: &str| (k.to_string(), json!({ "type": kind, "title": title, "description": help, "default": d[k] }));
        let mut m: Vec<(String, Value)> = vec![
            p("threshold", "number", "Spam score", "Posts scoring at least this much are spam"),
            p("action", "string", "What to do with spam", "reject tells the author; shadow pretends to accept"),
            p("kinds", "array", "Kinds to check", "Empty: every kind"),
            p("exemptPubkeys", "array", "Never check these authors", "Hex public keys"),
            p("exemptMembers", "boolean", "Never check members", ""),
            p("duplicateWindowSec", "integer", "Repeat window (seconds)", "How long a text is remembered"),
            p("duplicateMaxPubkeys", "integer", "Authors per text", "More authors posting the same text is a flood"),
            p("duplicateMinLength", "integer", "Shortest text to compare", "Leaves greetings alone"),
            p("duplicateWeight", "number", "Score for a flooded text", ""),
            p("repeatMaxPerPubkey", "integer", "Repeats per author", "The same author posting the same text more often than this"),
            p("repeatWeight", "number", "Score for repeating", ""),
            p("maxLinks", "integer", "Links per post", ""),
            p("maxLinkRatio", "number", "Share of links", "Links divided by words"),
            p("linkWeight", "number", "Score for too many links", ""),
            p("maxMentions", "integer", "Mentions per post", ""),
            p("mentionWeight", "number", "Score for too many mentions", ""),
            p("newAccountAgeSec", "integer", "New account age (seconds)", "Authors first seen less than this ago are new"),
            p("newAccountEventsPerMinute", "integer", "Posts a minute for new accounts", ""),
            p("newAccountLinkWeight", "number", "Score for links from new accounts", ""),
            p("rateWeight", "number", "Score for posting too fast", ""),
        ];
        for (k, v) in &mut m {
            match k.as_str() {
                "action" => v["enum"] = json!(["reject", "shadow"]),
                "kinds" => v["items"] = json!({ "type": "integer", "minimum": 0, "maximum": 65535 }),
                "exemptPubkeys" => v["items"] = json!({ "type": "string" }),
                "exemptMembers" => {}
                _ => v["minimum"] = json!(0),
            }
        }
        json!({ "type": "object", "properties": Value::Object(m.into_iter().collect()) })
    }
    fn configure(&mut self, s: Settings) {
        self.s = s;
    }
    fn on_event(&mut self, m: Incoming) -> Decision {
        let s = &self.s;
        let skip = m.ip.is_none() || m.role.is_some() || (s.exempt_members && m.member) || (!s.kinds.is_empty() && !s.kinds.contains(&m.event.kind))
            || s.exempt_pubkeys.contains(&m.event.pubkey);
        if skip {
            return Decision::Next;
        }
        let (score, why) = self.score(&m, now_ms());
        if score + 1e-9 < self.s.threshold {
            return Decision::Next;
        }
        if self.s.action == "shadow" { Decision::Shadow } else { Decision::Reject(format!("blocked: looks like spam ({})", why.join(", "))) }
    }
    fn on_timer(&mut self) {
        let (now, window) = (now_ms(), self.s.duplicate_window_sec * 1000);
        self.texts.retain(|_, t| now - t.at <= window);
        self.rate.retain(|_, r| r.last().is_some_and(|t| now - t < 60_000));
    }
}

plugin!(SpamFilter: write, timer);

#[cfg(test)]
mod tests {
    use super::*;
    use beamhop_plugin::Event;
    fn post(pk: &str, text: &str, first_seen: u64) -> Incoming {
        let event = Event { id: String::new(), pubkey: pk.into(), created_at: 0, kind: 1, tags: vec![], content: text.into() };
        Incoming { event, ip: Some("1.1.1.1".into()), authed: vec![], member: false, role: None, first_seen }
    }
    fn blocked(d: Decision) -> bool {
        matches!(d, Decision::Reject(_))
    }
    #[test]
    fn floods() {
        let mut f = SpamFilter::default();
        let text = "Buy the best coins right now, limited offer!";
        let r: Vec<bool> = ["a", "b", "c", "d", "e"].iter().map(|p| blocked(f.on_event(post(p, text, 1)))).collect();
        assert_eq!(r, [false, false, false, true, true]);
        assert!(!blocked(f.on_event(post("f", "gm", 1))));
        assert!((0..5).all(|i| !blocked(f.on_event(post("new", &format!("a perfectly normal post {i}"), 0)))));
        assert!(blocked(f.on_event(post("new", "one more in the same minute", 0))));
        assert!(blocked(f.on_event(post("n2", "https://a https://b https://c", 0))));
        assert!(!blocked(f.on_event(post("old", "https://a https://b https://c", 1))));
    }
}
