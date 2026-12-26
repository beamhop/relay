use crate::http::Body; use std::time::Duration;
pub struct FetchOpts<'a> { pub allow_private: bool, pub timeout: Duration, pub ports: Option<&'a [u16]> }
pub async fn send(_r: hyper::Request<Body>, _o: FetchOpts<'_>) -> Result<hyper::Response<hyper::body::Incoming>, String> { Err("not built yet".into()) }
