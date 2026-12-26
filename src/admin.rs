use crate::{app::App, http::{Req, Resp, reply}, util::Key32};
use std::sync::Arc;
pub struct Admin;
impl Admin { pub fn new(_: &crate::config::Config, _: &crate::store::Store, _: &crate::writer::Writer) -> Result<Self, String> { Ok(Admin) } }
pub async fn nip86(_: Arc<App>, _: Req) -> Resp { reply(501, "text/plain", "") }
pub async fn route(_: Arc<App>, _: Req) -> Resp { reply(501, "text/plain", "") }
pub async fn forget_logins(_: &App, _: Key32) -> Result<(), String> { Ok(()) }
pub async fn set_password(_: &App, _: Key32, _: &str) -> Result<(), String> { Ok(()) }
pub fn start(_: &Arc<App>) {}
