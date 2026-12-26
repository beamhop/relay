//! Outbound HTTP/1.1, for mirroring, object storage and web push. The host is resolved here and the connection goes to
//! exactly the address that was checked, so a DNS server can't swap in a private one in between.
use crate::http::Body;
use crate::util::{canonical, is_private};
use hyper::body::Incoming;
use hyper::client::conn::http1::{self, SendRequest};
use hyper::header::{HOST, HeaderValue};
use hyper::{Request, Response, Uri};
use hyper_util::rt::TokioIo;
use parking_lot::Mutex;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};
use tokio::net::TcpStream;
use tokio_rustls::{TlsConnector, rustls};

pub struct FetchOpts<'a> {
    /// allow loopback and private networks
    pub allow_private: bool,
    /// until the response headers are in; the body is up to the caller
    pub timeout: Duration,
    /// ports that may be connected to; None: any
    pub ports: Option<&'a [u16]>,
}
/// The error for a private address or a port that isn't allowed.
pub const REFUSED: &str = "address not allowed";
pub const TIMEOUT: &str = "timed out";

pub async fn send(req: Request<Body>, o: FetchOpts<'_>) -> Result<Response<Incoming>, String> {
    tokio::time::timeout(o.timeout, async {
        let mut c = connect(req.uri(), &o).await?;
        c.send_request(prepare(req)?).await.map_err(|e| format!("request failed: {e}"))
    }).await.map_err(|_| TIMEOUT)?
}

/// Idle connections to one server.
#[derive(Default)]
pub struct Pool(Mutex<Vec<(Instant, SendRequest<Body>)>>);

impl Pool {
    /// `send`, reusing connections. All requests must go to the same origin.
    pub async fn send(self: &Arc<Self>, req: Request<Body>, o: FetchOpts<'_>) -> Result<Response<Incoming>, String> {
        tokio::time::timeout(o.timeout, async {
            let idle = {
                let mut p = self.0.lock();
                p.retain(|(at, c)| at.elapsed() < Duration::from_secs(20) && !c.is_closed());
                p.pop()
            };
            let mut c = match idle {
                Some((_, c)) => c,
                None => connect(req.uri(), &o).await?,
            };
            let r = c.send_request(prepare(req)?).await.map_err(|e| format!("request failed: {e}"))?;
            let pool = self.clone();
            tokio::spawn(async move {
                // ready again once the response body has been read
                if c.ready().await.is_ok() {
                    let mut p = pool.0.lock();
                    if p.len() < 8 {
                        p.push((Instant::now(), c));
                    }
                }
            });
            Ok(r)
        }).await.map_err(|_| TIMEOUT)?
    }
}

/// `host` or `host:port` as sent in the Host header.
pub fn host_header(u: &Uri) -> String {
    match u.port_u16() {
        Some(p) if p != default_port(u) => format!("{}:{p}", u.host().unwrap_or("")),
        _ => u.host().unwrap_or("").to_string(),
    }
}
fn default_port(u: &Uri) -> u16 {
    if u.scheme_str() == Some("https") { 443 } else { 80 }
}

fn prepare(mut req: Request<Body>) -> Result<Request<Body>, String> {
    if !req.headers().contains_key(HOST) {
        let h = HeaderValue::from_str(&host_header(req.uri())).map_err(|_| "bad host")?;
        req.headers_mut().insert(HOST, h);
    }
    *req.uri_mut() = req.uri().path_and_query().map_or("/", |p| p.as_str()).parse().map_err(|_| "bad path")?;
    Ok(req)
}

async fn resolve(host: &str, port: u16, o: &FetchOpts<'_>) -> Result<Vec<SocketAddr>, String> {
    if o.ports.is_some_and(|p| !p.contains(&port)) {
        return Err(REFUSED.into());
    }
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    if !o.allow_private && (name == "localhost" || name.ends_with(".localhost")) {
        return Err(REFUSED.into());
    }
    let all: Vec<SocketAddr> = match host.parse::<IpAddr>() {
        Ok(ip) => vec![(ip, port).into()],
        Err(_) => tokio::net::lookup_host((host, port)).await.map_err(|_| "could not resolve the host")?.collect(),
    };
    if !o.allow_private && all.iter().any(|a| is_private(a.ip())) {
        return Err(REFUSED.into());
    }
    if all.is_empty() { Err("could not resolve the host".into()) } else { Ok(all) }
}

async fn connect(u: &Uri, o: &FetchOpts<'_>) -> Result<SendRequest<Body>, String> {
    let host = u.host().ok_or("no host")?.trim_start_matches('[').trim_end_matches(']');
    let tls = match u.scheme_str() {
        Some("https") => true,
        Some("http") => false,
        _ => return Err("not an http(s) address".into()),
    };
    let mut last = String::new();
    for a in resolve(host, u.port_u16().unwrap_or(default_port(u)), o).await? {
        let s = match tokio::time::timeout(Duration::from_secs(10), TcpStream::connect(a)).await {
            Ok(Ok(s)) => s,
            Ok(Err(e)) => {
                last = format!("could not connect: {e}");
                continue;
            }
            Err(_) => {
                last = "could not connect in time".into();
                continue;
            }
        };
        // a connection to one of this machine's own public addresses has the same address on both ends
        if !o.allow_private && s.local_addr().is_ok_and(|l| canonical(l.ip()) == canonical(a.ip())) {
            return Err(REFUSED.into());
        }
        let _ = s.set_nodelay(true);
        if !tls {
            return handshake(TokioIo::new(s)).await;
        }
        static TLS: LazyLock<TlsConnector> = LazyLock::new(|| connector(rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() }));
        return secure(&TLS, host, s).await;
    }
    Err(last)
}

fn connector(roots: rustls::RootCertStore) -> TlsConnector {
    // deprecated for its lack of post-quantum key exchange; the alternative needs a C toolchain
    #[allow(deprecated)]
    let c = rustls::ClientConfig::builder_with_provider(rustls::crypto::ring::default_provider().into())
        .with_safe_default_protocol_versions().expect("ring supports the default versions")
        .with_root_certificates(roots).with_no_client_auth();
    Arc::new(c).into()
}
async fn secure(tls: &TlsConnector, host: &str, s: TcpStream) -> Result<SendRequest<Body>, String> {
    let name = rustls::pki_types::ServerName::try_from(host.to_string()).map_err(|_| "bad host name")?;
    let s = tls.connect(name, s).await.map_err(|e| format!("TLS failed: {e}"))?;
    handshake(TokioIo::new(s)).await
}

async fn handshake<T: hyper::rt::Read + hyper::rt::Write + Unpin + Send + 'static>(io: T) -> Result<SendRequest<Body>, String> {
    let (c, conn) = http1::Builder::new().max_buf_size(64 << 10).handshake(io).await.map_err(|e| format!("could not connect: {e}"))?;
    tokio::spawn(async move {
        let _ = conn.await;
    });
    Ok(c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn https() {
        // a server for relay.test, certified by itself
        let c = rcgen::generate_simple_self_signed(["relay.test".to_string()]).unwrap();
        let der = c.cert.der().clone();
        #[allow(deprecated)]
        let server = rustls::ServerConfig::builder_with_provider(rustls::crypto::ring::default_provider().into())
            .with_safe_default_protocol_versions().unwrap().with_no_client_auth()
            .with_single_cert(vec![der.clone()], rustls::pki_types::PrivateKeyDer::try_from(c.signing_key.serialize_der()).unwrap()).unwrap();
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = l.local_addr().unwrap();
        tokio::spawn(async move {
            let a = tokio_rustls::TlsAcceptor::from(Arc::new(server));
            while let Ok((s, _)) = l.accept().await {
                if let Ok(mut s) = a.accept(s).await {
                    let mut b = [0; 1000];
                    let n = s.read(&mut b).await.unwrap();
                    assert!(b[..n].starts_with(b"GET /x?y HTTP/1.1\r\n"));
                    s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi").await.unwrap();
                }
            }
        });
        let mut roots = rustls::RootCertStore::empty();
        roots.add(der).unwrap();
        let (own, public) = (connector(roots), connector(rustls::RootCertStore { roots: webpki_roots::TLS_SERVER_ROOTS.to_vec() }));
        let dial = || async { TcpStream::connect(at).await.unwrap() };
        let mut c = secure(&own, "relay.test", dial().await).await.unwrap();
        let req = Request::builder().uri("https://relay.test/x?y").body(crate::http::full("")).unwrap();
        let r = c.send_request(prepare(req).unwrap()).await.unwrap();
        assert_eq!(r.into_body().collect().await.unwrap().to_bytes(), "hi");
        // the wrong name, and a certificate nobody vouches for
        for (tls, host) in [(&own, "other.test"), (&public, "relay.test")] {
            assert!(secure(tls, host, dial().await).await.is_err_and(|e| e.starts_with("TLS failed")));
        }
    }
}
