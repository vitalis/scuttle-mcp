//! Local filtering proxy for browser rendering.

use std::{
    convert::Infallible,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use http_body_util::{BodyExt, Full, combinators::BoxBody};
use hyper::{
    HeaderMap, Method, Request, Response, StatusCode, Version,
    body::{Bytes, Incoming},
    client::conn::http1 as client,
    ext::ReasonPhrase,
    header::{self, HeaderName, HeaderValue},
    server::conn::http1 as server,
    service::service_fn,
    upgrade::OnUpgrade,
};
use hyper_util::rt::{TokioIo, TokioTimer};

use reqwest::Url;
use tokio::{
    net::{TcpListener, TcpStream},
    sync::Semaphore,
    task::{JoinHandle, JoinSet},
};

use crate::network::{
    Guard, PRIVATE_ADDRESS, Pools, Refusal, Slots, pools, refused_ip, resolve_public,
};

const MAX_REQUEST_HEADER_BYTES: usize = 64 * 1024;
/// Above Chromium's own limit, so the proxy is not the stricter side.
const MAX_RESPONSE_HEADER_BYTES: usize = 512 * 1024;
const MAX_HEADERS: usize = 1000;
const MAX_ADDRESSES: usize = 8;
const ACCEPT_RETRY: Duration = Duration::from_millis(100);
/// The delay before also trying the next address (RFC 8305 suggests 250 ms).
const STAGGER: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reach {
    /// Public addresses only.
    Public,
    /// This machine only.
    Loopback,
}

impl Reach {
    /// What a tool call for `url` may reach. Only a render that asks for this machine
    /// by name gets loopback reach; `None` refuses one because local rendering is off.
    pub fn for_call(url: &Url, render_js: bool, local_render: bool) -> Option<Self> {
        let local = render_js && url.host_str().is_some_and(is_loopback_name);
        match (local, local_render) {
            (false, _) => Some(Reach::Public),
            (true, true) => Some(Reach::Loopback),
            (true, false) => None,
        }
    }

    /// Returns the addresses a request may connect to, never an empty list.
    async fn addresses(
        self,
        guard: &Guard,
        host: &str,
        port: u16,
        slots: &Slots,
    ) -> Result<Vec<SocketAddr>, Refusal> {
        match self {
            Reach::Loopback => {
                let ips = loopback_addresses(guard, host);
                if ips.is_empty() {
                    return Err(Refusal::Private);
                }
                Ok(ips.into_iter().map(|ip| (ip, port).into()).collect())
            }
            Reach::Public => {
                let host = host.trim_matches(['[', ']']);
                // An address needs no lookup, so it never waits for one.
                if let Ok(ip) = host.parse::<IpAddr>() {
                    if refused_ip(ip, guard) {
                        return Err(Refusal::Private);
                    }
                    return Ok(vec![SocketAddr::new(ip, port)]);
                }
                let found = resolve_public(guard.clone(), host.to_owned(), port, slots).await?;
                if found.is_empty() {
                    return Err(Refusal::Lookup(std::io::ErrorKind::NotFound.into()));
                }
                Ok(found)
            }
        }
    }
}

/// The addresses a loopback name stands for. DNS is never consulted for this machine.
/// Empty for any other host, and if the block list has any one of the addresses.
pub fn loopback_addresses(guard: &Guard, host: &str) -> Vec<IpAddr> {
    if !is_loopback_name(host) {
        return Vec::new();
    }
    let v4 = IpAddr::from(Ipv4Addr::LOCALHOST);
    let v6 = IpAddr::from(Ipv6Addr::LOCALHOST);
    let ips = match host {
        "127.0.0.1" => vec![v4],
        "::1" | "[::1]" => vec![v6],
        _ => vec![v4, v6],
    };
    if ips.iter().any(|ip| guard.blocked(*ip)) {
        return Vec::new();
    }
    ips
}

fn is_loopback_name(host: &str) -> bool {
    ["localhost", "127.0.0.1", "::1", "[::1]"]
        .iter()
        .any(|name| host.eq_ignore_ascii_case(name))
}

/// A running proxy. Dropping it stops the listener and all connections.
pub struct Proxy {
    pub address: SocketAddr,
    task: JoinHandle<()>,
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// Bounds on what one render's proxy will do.
#[derive(Clone, Copy)]
pub struct Limits {
    /// Connections served at once; each can hold two file descriptors.
    pub connections: usize,
    /// How long a client has to send its request header.
    pub header: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Limits {
            connections: 64,
            header: Duration::from_secs(10),
        }
    }
}

/// The source of browser connections. Tests substitute it to make accepting fail.
pub trait Accept: Send + 'static {
    fn accept(&mut self) -> impl Future<Output = std::io::Result<TcpStream>> + Send;
}

impl Accept for TcpListener {
    async fn accept(&mut self) -> std::io::Result<TcpStream> {
        TcpListener::accept(self).await.map(|(stream, _)| stream)
    }
}

pub async fn start(reach: Reach, guard: Guard) -> Result<Proxy, String> {
    let limits = Limits::default();
    start_with(reach, guard, limits, pools(), |listener| listener).await
}

async fn start_with<A: Accept>(
    reach: Reach,
    guard: Guard,
    limits: Limits,
    pools: &Pools,
    wrap: impl FnOnce(TcpListener) -> A,
) -> Result<Proxy, String> {
    let failed = |_| "Could not start the browser filtering proxy".to_string();
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
        .await
        .map_err(failed)?;
    let address = listener.local_addr().map_err(failed)?;
    let mut listener = wrap(listener);
    // Made once, so that all of this proxy's connections share them.
    let lookups = pools.render();
    let task = tokio::spawn(async move {
        let mut connections = JoinSet::new();
        let slots = Arc::new(Semaphore::new(limits.connections));
        // Waiting for a slot first leaves excess connections in the listen backlog,
        // where they use none of this process's file descriptors.
        while let Ok(slot) = slots.clone().acquire_owned().await {
            match listener.accept().await {
                Ok(stream) => {
                    let guard = guard.clone();
                    let lookups = lookups.clone();
                    connections.spawn(async move {
                        serve(stream, reach, guard, lookups, limits.header).await;
                        drop(slot);
                    });
                }
                // Often temporary, such as no free file descriptor. Stopping here
                // would also end every open connection.
                Err(_) => tokio::time::sleep(ACCEPT_RETRY).await,
            }
            while connections.try_join_next().is_some() {}
        }
    });
    Ok(Proxy { address, task })
}

/// Chromium switches that send its traffic through the proxy.
pub fn browser_args(address: SocketAddr) -> Vec<String> {
    vec![
        format!("--proxy-server=http://{address}"),
        // Chromium bypasses proxies for loopback and link-local unless told not to.
        "--proxy-bypass-list=<-loopback>".into(),
        // QUIC and WebRTC use UDP, which would not pass through the proxy.
        "--disable-quic".into(),
        "--force-webrtc-ip-handling-policy=disable_non_proxied_udp".into(),
        "--webrtc-ip-handling-policy=disable_non_proxied_udp".into(),
        // The proxy resolves the names in requests, but WebRTC still looks up a host
        // that a page names, which can carry data out in the name. This is meant to fail
        // every lookup in the browser (tested with `localhost`), except the proxy's own.
        "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1".into(),
    ]
}

type Reply = Response<BoxBody<Bytes, hyper::Error>>;

/// State for one connection from the browser.
struct Exchange {
    reach: Reach,
    guard: Guard,
    lookups: Slots,
    /// A `CONNECT` request whose tunnel starts once its reply has been sent.
    tunnel: Mutex<Option<(OnUpgrade, TcpStream)>>,
    /// Drives upstream connections, which stop when this exchange is dropped.
    upstreams: Mutex<JoinSet<()>>,
}

/// Serves one request from the browser. Keep-alive is off, so the next request needs a
/// new connection and is checked again. `hyper` does all HTTP parsing and framing.
async fn serve(
    client: TcpStream,
    reach: Reach,
    guard: Guard,
    lookups: Slots,
    header_timeout: Duration,
) {
    let exchange = Arc::new(Exchange {
        reach,
        guard,
        lookups,
        tunnel: Mutex::new(None),
        upstreams: Mutex::new(JoinSet::new()),
    });
    let state = exchange.clone();
    let service = service_fn(move |request| {
        let state = state.clone();
        async move { Ok::<_, Infallible>(state.respond(request).await) }
    });
    // A failed exchange just closes the connection; the browser reports it.
    let _ = server::Builder::new()
        .keep_alive(false)
        .timer(TokioTimer::new())
        .header_read_timeout(header_timeout)
        .auto_date_header(false)
        .max_buf_size(MAX_REQUEST_HEADER_BYTES)
        .max_headers(MAX_HEADERS)
        .serve_connection(TokioIo::new(client), service)
        .with_upgrades()
        .await;
    let tunnel = lock(&exchange.tunnel).take();
    if let Some((upgrade, mut upstream)) = tunnel
        && let Ok(upgraded) = upgrade.await
    {
        let _ = tokio::io::copy_bidirectional(&mut TokioIo::new(upgraded), &mut upstream).await;
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Exchange {
    async fn respond(&self, mut request: Request<Incoming>) -> Reply {
        let tunnel = request.method() == Method::CONNECT;
        // `Url` normalizes the host, so unusual spellings of an address are checked.
        let target = if tunnel {
            Url::parse(&format!("https://{}/", request.uri()))
        } else {
            Url::parse(&request.uri().to_string())
        };
        let Some(url) = target.ok().filter(|url| tunnel || url.scheme() == "http") else {
            return refusal(StatusCode::BAD_REQUEST, "Bad request");
        };
        let (Some(host), Some(port)) = (url.host_str(), url.port_or_known_default()) else {
            return refusal(StatusCode::BAD_REQUEST, "Bad request");
        };
        let found = self.reach.addresses(&self.guard, host, port, &self.lookups);
        let addresses = match found.await {
            Ok(addresses) => addresses,
            Err(Refusal::Private) => return refusal(StatusCode::FORBIDDEN, PRIVATE_ADDRESS),
            Err(Refusal::Lookup(_)) => {
                return refusal(StatusCode::BAD_GATEWAY, "Could not fetch the page");
            }
        };
        // Connect only to the addresses just checked.
        let connect = connect_any(&self.guard.network, &addresses);
        let Ok(Ok(upstream)) = tokio::time::timeout(Duration::from_secs(10), connect).await else {
            return refusal(StatusCode::BAD_GATEWAY, "Could not connect");
        };
        if tunnel {
            *lock(&self.tunnel) = Some((hyper::upgrade::on(&mut request), upstream));
            let mut reply = Response::new(body(""));
            reply
                .extensions_mut()
                .insert(ReasonPhrase::from_static(b"Connection Established"));
            return reply;
        }
        let authority = match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        self.forward(request, &authority, upstream)
            .await
            .unwrap_or_else(|| refusal(StatusCode::BAD_GATEWAY, "Bad response"))
    }

    /// Sends a plain HTTP request upstream and returns the response.
    async fn forward(
        &self,
        request: Request<Incoming>,
        authority: &str,
        upstream: TcpStream,
    ) -> Option<Reply> {
        let (mut head, incoming) = request.into_parts();
        head.uri = head
            .uri
            .path_and_query()
            .map_or("/", |path| path.as_str())
            .parse()
            .ok()?;
        remove_hop_headers(&mut head.headers);
        // Without `Expect`, the body is sent without waiting for the server.
        head.headers.remove(header::EXPECT);
        head.headers
            .insert(header::HOST, HeaderValue::from_str(authority).ok()?);
        head.headers
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
        // As lenient as a browser about response headers.
        let (mut sender, connection) = client::Builder::new()
            .allow_spaces_after_header_name_in_responses(true)
            .allow_obsolete_multiline_headers_in_responses(true)
            .ignore_invalid_headers_in_responses(true)
            .max_headers(MAX_HEADERS)
            .max_buf_size(MAX_RESPONSE_HEADER_BYTES)
            .handshake(TokioIo::new(upstream))
            .await
            .ok()?;
        lock(&self.upstreams).spawn(async move {
            let _ = connection.await;
        });
        let response = sender
            .send_request(Request::from_parts(head, incoming))
            .await
            .ok()?;
        let (mut head, incoming) = response.into_parts();
        remove_hop_headers(&mut head.headers);
        head.version = Version::HTTP_11;
        head.headers
            .insert(header::CONNECTION, HeaderValue::from_static("close"));
        Some(Response::from_parts(head, incoming.boxed()))
    }
}

/// Removes the headers that apply to a single connection (RFC 9110, section 7.6.1).
/// `Transfer-Encoding` is left for `hyper`, which re-frames each body.
fn remove_hop_headers(headers: &mut HeaderMap) {
    let named: Vec<_> = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .filter(|name| name != header::TRANSFER_ENCODING && name != header::CONTENT_LENGTH)
        .collect();
    for name in named {
        headers.remove(name);
    }
    for name in [
        "connection",
        "proxy-connection",
        "keep-alive",
        "upgrade",
        "te",
        "trailer",
        "proxy-authorization",
        "proxy-authenticate",
    ] {
        headers.remove(name);
    }
}

fn body(text: &'static str) -> BoxBody<Bytes, hyper::Error> {
    Full::new(Bytes::from_static(text.as_bytes()))
        .map_err(|never| match never {})
        .boxed()
}

fn refusal(status: StatusCode, message: &'static str) -> Reply {
    let mut reply = Response::new(body(message));
    *reply.status_mut() = status;
    reply
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static("text/plain"));
    reply
}

/// Connects to whichever address answers first, starting one every `STAGGER` so an
/// unanswering address does not hold up the others.
async fn connect_any(
    network: &Arc<dyn crate::network::Network>,
    addresses: &[SocketAddr],
) -> std::io::Result<TcpStream> {
    // A hostile answer can list very many addresses, each costing a socket.
    let mut waiting = addresses[..addresses.len().min(MAX_ADDRESSES)]
        .iter()
        .copied();
    let mut attempts = JoinSet::new();
    let mut failure = std::io::Error::from(std::io::ErrorKind::AddrNotAvailable);
    loop {
        if let Some(address) = waiting.next() {
            attempts.spawn(network.dial(address));
        }
        let finished = if waiting.len() > 0 {
            match tokio::time::timeout(STAGGER, attempts.join_next()).await {
                Ok(finished) => finished,
                Err(_) => continue,
            }
        } else {
            attempts.join_next().await
        };
        match finished {
            Some(Ok(Ok(stream))) => return Ok(stream),
            Some(Ok(Err(error))) => failure = error,
            Some(Err(error)) => failure = std::io::Error::other(error),
            None if waiting.len() == 0 => return Err(failure),
            None => {}
        }
    }
}

#[cfg(test)]
mod tests;
