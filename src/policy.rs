//! Built-in content rules: allowed kinds and word filters, compiled once per settings change.
use crate::event::Ev;
use crate::settings::{FilterAction, Moderation};

pub enum Verdict {
    Pass,
    Reject(String),
    Shadow(String),
    /// accept, and file a report with this reason
    Report(String),
}

enum Test {
    Word(String),
    Regex(regex::Regex),
}
struct Rule {
    id: String,
    kinds: Vec<u16>,
    action: FilterAction,
    test: Test,
}
#[derive(Default)]
pub struct Policy {
    allow: Vec<u16>,
    block: Vec<u16>,
    rules: Vec<Rule>,
}

/// The regex engine never backtracks, so matching time is linear whatever the pattern.
pub fn regex(p: &str) -> Result<regex::Regex, String> {
    if p.len() > 1000 {
        return Err("pattern too long".into());
    }
    regex::RegexBuilder::new(p).case_insensitive(true).size_limit(1 << 20).dfa_size_limit(1 << 20).build().map_err(|e| {
        e.to_string().lines().last().unwrap_or("invalid pattern").trim().to_string()
    })
}

impl Policy {
    pub fn new(m: &Moderation) -> Policy {
        let rules = m.word_filters.iter().filter(|f| f.enabled && !f.pattern.is_empty()).filter_map(|f| {
            let test = if f.is_regex { Test::Regex(regex(&f.pattern).ok()?) } else { Test::Word(f.pattern.to_lowercase()) };
            Some(Rule { id: f.id.clone(), kinds: f.kinds.clone(), action: f.action, test })
        });
        Policy { allow: m.kind_allowlist.clone(), block: m.kind_blocklist.clone(), rules: rules.collect() }
    }
    pub fn check(&self, e: &Ev) -> Verdict {
        if (!self.allow.is_empty() && !self.allow.contains(&e.kind)) || self.block.contains(&e.kind) {
            return Verdict::Reject(format!("blocked: kind {} is not allowed on this relay", e.kind));
        }
        let mut lower = None;
        let mut out = Verdict::Pass;
        for r in &self.rules {
            if !r.kinds.is_empty() && !r.kinds.contains(&e.kind) {
                continue;
            }
            let hit = match &r.test {
                Test::Regex(x) => x.is_match(&e.content),
                Test::Word(w) => lower.get_or_insert_with(|| e.content.to_lowercase()).contains(w.as_str()),
            };
            if !hit {
                continue;
            }
            match r.action {
                FilterAction::Reject => return Verdict::Reject("blocked: content not allowed by relay policy".into()),
                FilterAction::Shadow => return Verdict::Shadow(format!("word filter {}", r.id)),
                FilterAction::Report => {
                    if matches!(out, Verdict::Pass) {
                        out = Verdict::Report(format!("word filter {}", r.id));
                    }
                }
            }
        }
        out
    }
}
