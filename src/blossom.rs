pub struct Blossom;
impl Blossom { pub fn new(_: &crate::config::Config) -> Result<Self, String> { Ok(Blossom) } }
pub async fn route(_: std::sync::Arc<crate::app::App>, _: crate::http::Req) -> crate::http::Resp { crate::http::reply(404, "text/plain", "not found") }
