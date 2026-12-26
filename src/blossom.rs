use crate::{app::App, http::{Req, Resp, reply}, util::Key32}; use serde_json::Value; use std::sync::Arc;
pub struct Blossom;
pub struct ListQuery { pub pubkey: Option<Key32>, pub status: Option<String>, pub kind: Option<String>, pub limit: usize, pub offset: usize }
impl Blossom {
    pub fn new(_: &crate::config::Config) -> Result<Self, String> { Ok(Blossom) }
    pub fn list(&self, _: &Arc<App>, _: ListQuery) -> (Vec<Value>, usize) { (vec![], 0) }
    pub fn get(&self, _: &Arc<App>, _: &str) -> Option<Value> { None }
    pub fn stats(&self, _: &Arc<App>) -> Value { Value::Null }
    pub fn totals(&self) -> (u64, u64) { (0, 0) }
    pub fn usage(&self, _: &Arc<App>, _: &Key32) -> (u64, u64) { (0, 0) }
    pub async fn set_status(&self, _: &Arc<App>, _: &str, _: &str, _: &str) -> Result<(), String> { Ok(()) }
    pub async fn remove(&self, _: &Arc<App>, _: &str, _: bool, _: &str) -> Result<bool, String> { Ok(false) }
    pub async fn remove_owner(&self, _: &Arc<App>, _: &Key32) -> Result<usize, String> { Ok(0) }
    pub fn blocklist(&self, _: &Arc<App>) -> Vec<Value> { vec![] }
    pub async fn unblock(&self, _: &Arc<App>, _: &str) -> Result<bool, String> { Ok(false) }
    pub async fn raw(&self, _: &Arc<App>, _: &str, _: &Req) -> Resp { reply(404, "text/plain", "") }
}
pub async fn route(_: Arc<App>, _: Req) -> Resp { reply(404, "text/plain", "not found") }
