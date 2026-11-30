use super::*;
use std::{
    io::{Read, Write},
    net::{TcpListener, UdpSocket},
    path::Path,
    process::{Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::Duration,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use crate::network::{
    Pools,
    tests::{Gated, PATIENCE, PUBLIC},
};
use crate::tests::guard_with;

/// A guard with an empty block list.
fn open(network: Arc<dyn crate::network::Network>) -> Guard {
    guard_with(network, "")
}

/// An HTTP server on loopback that records each request it receives.
fn recorder() -> (u16, Arc<Mutex<Vec<String>>>) {
    recorder_on("127.0.0.1")
}

fn recorder_on(host: &str) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind((host, 0)).unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0; 4096];
            while !request.windows(4).any(|at| at == b"\r\n\r\n") {
                match stream.read(&mut chunk) {
                    Ok(read @ 1..) => request.extend_from_slice(&chunk[..read]),
                    _ => break,
                }
            }
            log.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&request).into_owned());
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 6\r\nConnection: close\r\n\r\nsecret");
        }
    });
    (port, seen)
}

async fn exchange(proxy: &Proxy, request: &str) -> String {
    let mut stream = tokio::net::TcpStream::connect(proxy.address).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut response)).await;
    String::from_utf8_lossy(&response).into_owned()
}

#[test]
fn only_a_switched_on_direct_local_render_gets_loopback_reach() {
    let reach = |url: &str, render_js, local_render| {
        Reach::for_call(&Url::parse(url).unwrap(), render_js, local_render)
    };
    for url in [
        "http://localhost:3000/",
        "http://LOCALHOST/",
        "https://127.0.0.1/x",
        "http://127.1/",
        "http://[::1]:8080/",
        "http://[0:0:0:0:0:0:0:1]/",
    ] {
        assert_eq!(reach(url, true, true), Some(Reach::Loopback), "{url}");
        // Refused outright rather than rendered with some other reach.
        assert_eq!(reach(url, true, false), None, "{url}");
        // A direct fetch never gets more than public reach.
        for local_render in [false, true] {
            assert_eq!(reach(url, false, local_render), Some(Reach::Public));
        }
    }
    for url in [
        "https://example.com/",
        "http://localhost./",
        "http://localhost.example.com/",
        "http://app.localhost/",
        "http://127.0.0.2/",
        "http://192.168.1.1/",
        "http://[::ffff:127.0.0.1]/",
    ] {
        for (render_js, local_render) in
            [(false, false), (false, true), (true, false), (true, true)]
        {
            assert_eq!(
                reach(url, render_js, local_render),
                Some(Reach::Public),
                "{url}"
            );
        }
    }
}

#[tokio::test]
async fn public_reach_refuses_local_and_private_targets() {
    let (port, seen) = recorder();
    let proxy = start(Reach::Public, open(crate::network::system()))
        .await
        .unwrap();
    for request in [
        format!("GET http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: x\r\n\r\n"),
        format!("GET http://localhost:{port}/ HTTP/1.1\r\nHost: x\r\n\r\n"),
        format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\n\r\n"),
        format!("CONNECT [::1]:{port} HTTP/1.1\r\n\r\n"),
        "CONNECT 169.254.169.254:80 HTTP/1.1\r\n\r\n".to_owned(),
    ] {
        let response = exchange(&proxy, &request).await;
        assert!(
            response.starts_with("HTTP/1.1 403"),
            "{request}: {response}"
        );
        assert!(response.ends_with(PRIVATE_ADDRESS), "{request}: {response}");
    }
    assert!(seen.lock().unwrap().is_empty());
}

/// A public-reach proxy with its own pools.
async fn pooled(guard: Guard, pools: &Pools) -> Proxy {
    start_with(Reach::Public, guard, Limits::default(), pools, |l| l)
        .await
        .unwrap()
}

/// Sends `request` and leaves the connection open.
async fn send(proxy: &Proxy, request: &str) -> tokio::net::TcpStream {
    let mut stream = tokio::net::TcpStream::connect(proxy.address).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    stream
}

async fn ask_for_slow_names(proxy: &Proxy, from: &str, count: usize) -> Vec<tokio::net::TcpStream> {
    let mut open = Vec::new();
    for number in 0..count {
        let request = format!("CONNECT slow-{from}-{number}.test:443 HTTP/1.1\r\n\r\n");
        open.push(send(proxy, &request).await);
    }
    open
}

#[tokio::test]
async fn a_literal_through_the_public_proxy_takes_no_lookup_slot() {
    let (port, _) = recorder();
    let (network, _release) = Gated::new(port);
    let pools = Pools::new();
    let proxy = pooled(guard_with(network.clone(), "8.8.8.8"), &pools).await;
    // Two renders' worth of unanswered names hold every render slot.
    let others = [
        pooled(open(network.clone()), &pools).await,
        pooled(open(network.clone()), &pools).await,
    ];
    let mut waiting = Vec::new();
    for (other, from) in others.iter().zip(["a", "b"]) {
        waiting.extend(ask_for_slow_names(other, from, 8).await);
    }
    network.wait_for_starts(8).await;
    let begun = network.started().len();

    let mut tunnel = send(&proxy, &format!("CONNECT {PUBLIC}:443 HTTP/1.1\r\n\r\n")).await;
    let reply = tokio::time::timeout(PATIENCE, read_tunnel_reply(&mut tunnel)).await;
    let reply = String::from_utf8_lossy(&reply.expect("the literal waited")).into_owned();
    assert!(reply.starts_with("HTTP/1.1 200 "), "{reply}");
    // The upstream serves one connection at a time.
    drop(tunnel);
    let request = "GET http://[2001:4860:4860::8888]:8000/ HTTP/1.1\r\n\r\n";
    let response = exchange(&proxy, request).await;
    assert!(response.ends_with("secret"), "{response:?}");
    let dialed = network.dialed.lock().unwrap().clone();
    let checked = [(PUBLIC, 443), ("2001:4860:4860::8888", 8000)];
    assert_eq!(
        dialed,
        checked.map(|(at, port)| SocketAddr::new(ip(at), port))
    );
    // Listed literals, in each form that reaches the listed host.
    for target in ["8.8.8.8", "[::ffff:8.8.8.8]", "[64:ff9b::808:808]"] {
        let response = exchange(&proxy, &format!("CONNECT {target}:443 HTTP/1.1\r\n\r\n")).await;
        assert!(
            response.starts_with("HTTP/1.1 403"),
            "{target}: {response:?}"
        );
        assert!(
            response.ends_with(PRIVATE_ADDRESS),
            "{target}: {response:?}"
        );
    }
    assert_eq!(network.started().len(), begun, "{:?}", network.started());
}

#[tokio::test]
async fn one_proxy_holds_at_most_four_lookups() {
    let (network, _release) = Gated::new(0);
    let pools = Pools::new();
    let first = pooled(open(network.clone()), &pools).await;
    // Six connections, while the pool has room for all of them.
    let _six = ask_for_slow_names(&first, "a", 6).await;
    pools.wait_for_requests(6).await;
    assert_eq!(pools.free_render_slots(), 4);
    // Another proxy has a quota of its own, and gets the other four slots.
    let second = pooled(open(network.clone()), &pools).await;
    let _four = ask_for_slow_names(&second, "b", 4).await;
    pools.wait_for_requests(10).await;
    assert_eq!(pools.free_render_slots(), 0);
    network.wait_for_starts(8).await;
    let started = network.started();
    let from_second = started.iter().filter(|name| name.starts_with("slow-b-"));
    assert_eq!(from_second.count(), 4, "{started:?}");
}

/// Uses the server's own pools. Alone in its process, as `cargo nextest` runs it, a
/// slot missing from the render pool can only be this proxy's.
#[tokio::test]
async fn a_started_proxy_uses_the_servers_render_pool() {
    let (network, _release) = Gated::new(0);
    let proxy = start(Reach::Public, open(network.clone())).await.unwrap();
    let _one = ask_for_slow_names(&proxy, "a", 1).await;
    network.wait_for_starts(1).await;
    assert!(crate::network::pools().free_render_slots() < 8);
}

/// Each spelling is judged as before, without a lookup: private, link-local, mapped,
/// NAT64, listed, on this machine's network, or with its interfaces unreadable.
#[tokio::test]
async fn literals_are_refused_without_a_lookup() {
    let (network, _release) = Gated::new(0);
    let pools = Pools::new();
    let proxy = pooled(guard_with(network.clone(), "1.1.1.1"), &pools).await;
    for target in [
        "127.0.0.1",
        "127.1",
        "2130706433",
        "0x7f.0.0.1",
        "10.0.0.1",
        "169.254.169.254",
        "[::1]",
        "[0:0:0:0:0:0:0:1]",
        "[fe80::1]",
        "[fd00::1]",
        "[::ffff:127.0.0.1]",
        "[::ffff:192.168.1.1]",
        "[64:ff9b::7f00:1]",
        "[64:ff9b::a9fe:a9fe]",
        "1.1.1.1",
        "[::ffff:1.1.1.1]",
        "[64:ff9b::101:101]",
    ] {
        for request in [
            format!("CONNECT {target}:443 HTTP/1.1\r\n\r\n"),
            format!("GET http://{target}/ HTTP/1.1\r\n\r\n"),
        ] {
            let response = exchange(&proxy, &request).await;
            assert!(
                response.starts_with("HTTP/1.1 403"),
                "{request}: {response:?}"
            );
            assert!(
                response.ends_with(PRIVATE_ADDRESS),
                "{request}: {response:?}"
            );
        }
    }
    assert_eq!(network.started(), Vec::<String>::new());
    assert!(network.dialed.lock().unwrap().is_empty());
    for network in [on_global_network("8.8.8.8"), without_interfaces()] {
        let proxy = pooled(open(network), &pools).await;
        let response = exchange(&proxy, "CONNECT 93.184.10.9:443 HTTP/1.1\r\n\r\n").await;
        assert!(response.starts_with("HTTP/1.1 403"), "{response:?}");
        assert!(response.ends_with(PRIVATE_ADDRESS), "{response:?}");
    }
}

#[tokio::test]
async fn loopback_reach_refuses_every_other_target() {
    let network = DialingNetwork::new(&[FIRST], None, 1);
    let proxy = start(Reach::Loopback, open(network.clone())).await.unwrap();
    for target in [
        "8.8.8.8:443",
        "192.168.1.1:80",
        "169.254.169.254:80",
        "example.com:443",
        "127.0.0.2:80",
    ] {
        let response = exchange(&proxy, &format!("CONNECT {target} HTTP/1.1\r\n\r\n")).await;
        assert!(response.starts_with("HTTP/1.1 403"), "{target}: {response}");
        assert!(response.ends_with(PRIVATE_ADDRESS), "{target}: {response}");
    }
    assert!(network.dialed.lock().unwrap().is_empty());
}

#[tokio::test]
async fn forwards_plain_http_as_a_single_origin_request() {
    let (port, seen) = recorder();
    let proxy = start(Reach::Loopback, open(crate::network::system()))
        .await
        .unwrap();
    let response = exchange(
        &proxy,
        &format!("GET http://localhost:{port}/a?b=1 HTTP/1.1\r\nHost: localhost:{port}\r\nProxy-Connection: keep-alive\r\nConnection: keep-alive\r\n\r\n"),
    )
    .await;
    assert!(response.ends_with("secret"), "{response}");
    let forwarded = seen.lock().unwrap()[0].to_ascii_lowercase();
    assert!(
        forwarded.starts_with("get /a?b=1 http/1.1\r\n"),
        "{forwarded}"
    );
    assert!(
        forwarded.contains("\r\nconnection: close\r\n"),
        "{forwarded}"
    );
    assert!(!forwarded.contains("keep-alive"), "{forwarded}");
}

#[tokio::test]
async fn tunnels_connect_requests() {
    let (port, _) = recorder();
    let proxy = start(Reach::Loopback, open(crate::network::system()))
        .await
        .unwrap();
    let mut stream = tokio::net::TcpStream::connect(proxy.address).await.unwrap();
    stream
        .write_all(format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\n\r\n").as_bytes())
        .await
        .unwrap();
    let established = read_tunnel_reply(&mut stream).await;
    assert!(established.starts_with(b"HTTP/1.1 200"));
    stream.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    assert!(response.ends_with(b"secret"));
}

#[tokio::test]
async fn rejects_malformed_and_oversized_requests() {
    let proxy = start(Reach::Public, open(crate::network::system()))
        .await
        .unwrap();
    for request in [
        "nonsense\r\n\r\n".to_owned(),
        "GET /relative HTTP/1.1\r\n\r\n".to_owned(),
    ] {
        assert!(exchange(&proxy, &request).await.starts_with("HTTP/1.1 400"));
    }
}

#[tokio::test]
async fn drops_oversized_headers_without_waiting_for_more() {
    let proxy = start(Reach::Public, open(crate::network::system()))
        .await
        .unwrap();
    let mut stream = tokio::net::TcpStream::connect(proxy.address).await.unwrap();
    // The header never ends, so only the size limit can close this connection.
    let header = format!(
        "GET http://example.com/ HTTP/1.1\r\nX: {}",
        "a".repeat(70_000)
    );
    let _ = stream.write_all(header.as_bytes()).await;
    let mut sink = Vec::new();
    let closed = tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut sink));
    assert!(closed.await.is_ok(), "the connection stayed open");
}

#[tokio::test]
async fn public_reach_allows_public_addresses() {
    for host in ["8.8.8.8", "[2606:4700:4700::1111]"] {
        assert_eq!(
            Reach::Public
                .addresses(
                    &open(crate::network::system()),
                    host,
                    443,
                    &Pools::new().render()
                )
                .await
                .unwrap()
                .len(),
            1,
            "{host}"
        );
    }
}

#[test]
fn browser_args_route_all_traffic_to_the_proxy() {
    let args = browser_args("127.0.0.1:9".parse().unwrap());
    // QUIC has no local behavioural probe, so its switch is asserted here.
    for expected in [
        "--proxy-server=http://127.0.0.1:9",
        "--proxy-bypass-list=<-loopback>",
        "--disable-quic",
        "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
        "--webrtc-ip-handling-policy=disable_non_proxied_udp",
        "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1",
    ] {
        assert!(args.iter().any(|arg| arg == expected), "{expected}");
    }
}

#[tokio::test]
async fn dropping_the_proxy_closes_its_listener_and_tunnels() {
    let (port, _) = recorder();
    let proxy = start(Reach::Loopback, open(crate::network::system()))
        .await
        .unwrap();
    let address = proxy.address;
    let mut tunnel = tokio::net::TcpStream::connect(address).await.unwrap();
    tunnel
        .write_all(format!("CONNECT 127.0.0.1:{port} HTTP/1.1\r\n\r\n").as_bytes())
        .await
        .unwrap();
    read_tunnel_reply(&mut tunnel).await;
    drop(proxy);
    let mut sink = Vec::new();
    let closed = tokio::time::timeout(Duration::from_secs(3), tunnel.read_to_end(&mut sink));
    assert!(closed.await.is_ok(), "the tunnel stayed open");
    // The freed port can be reused by another test, so check who answers, if anyone.
    if let Ok(mut stream) = tokio::net::TcpStream::connect(address).await {
        let _ = stream.write_all(b"nonsense\r\n\r\n").await;
        let mut reply = Vec::new();
        let read = stream.read_to_end(&mut reply);
        let _ = tokio::time::timeout(Duration::from_secs(2), read).await;
        assert!(
            !reply.starts_with(b"HTTP/1.1 400"),
            "the proxy still answers"
        );
    }
}

/// The routes the probe tries against one of this machine's addresses.
const TCP_ROUTES: [&str; 6] = ["fetch", "image", "iframe", "websocket", "turn", "ice-tcp"];
const UDP_ROUTES: [&str; 2] = ["webrtc", "webtransport"];

/// What a local page may reach: this machine by its loopback names, over TCP only.
/// The IPv4 frame names it in a mapped form, which is not one of them.
const LOCAL_PAGE_ROUTES: [&str; 11] = [
    "loopback fetch",
    "loopback image",
    "loopback websocket",
    "loopback turn",
    "loopback ice-tcp",
    "ipv6-loopback fetch",
    "ipv6-loopback image",
    "ipv6-loopback iframe",
    "ipv6-loopback websocket",
    "ipv6-loopback turn",
    "ipv6-loopback ice-tcp",
];

/// Maps one made-up name to a public address that is dialed on this machine instead.
/// Everything else behaves like the real system.
struct CanaryNetwork {
    canary: u16,
}

impl crate::network::Network for CanaryNetwork {
    fn lookup(&self, host: &str) -> std::io::Result<Vec<IpAddr>> {
        if host == "canary.test" {
            return Ok(vec![ip(FIRST)]);
        }
        crate::network::SystemNetwork.lookup(host)
    }

    fn interfaces(&self) -> Option<Vec<(IpAddr, IpAddr)>> {
        crate::network::SystemNetwork.interfaces()
    }

    fn dial(&self, address: SocketAddr) -> crate::network::Dial {
        if address.ip() == ip(FIRST) {
            return Box::pin(tokio::net::TcpStream::connect(("127.0.0.1", self.canary)));
        }
        Box::pin(tokio::net::TcpStream::connect(address))
    }
}

/// Serves `page`, and answers `/slow` only after a delay, so that a page asking for it
/// stays open while its scripts' connections and lookups happen. Records each path.
fn slow_site(page: String) -> (u16, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let (log, page) = (log.clone(), page.clone());
            thread::spawn(move || {
                let mut request = [0; 8192];
                let read = stream.read(&mut request).unwrap_or(0);
                let request = String::from_utf8_lossy(&request[..read]);
                let path = request.split_whitespace().nth(1).unwrap_or("").to_owned();
                let slow = path.ends_with("/slow");
                log.lock().unwrap().push(path);
                if slow {
                    thread::sleep(Duration::from_secs(2));
                }
                let body = if slow { "" } else { &page };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    (port, seen)
}

/// Listeners for every route to one address. Any connection or datagram counts,
/// whatever it carries.
struct Targets {
    name: &'static str,
    address: IpAddr,
    tcp: Vec<(u16, Arc<AtomicUsize>)>,
    udp: Vec<UdpSocket>,
}

impl Targets {
    fn on(name: &'static str, address: IpAddr) -> Self {
        let tcp = TCP_ROUTES.map(|_| {
            let listener = TcpListener::bind((address, 0)).unwrap();
            let port = listener.local_addr().unwrap().port();
            let connections = Arc::new(AtomicUsize::new(0));
            let count = connections.clone();
            thread::spawn(move || {
                let mut open = Vec::new();
                for mut stream in listener.incoming().flatten() {
                    count.fetch_add(1, Ordering::SeqCst);
                    let _ = stream.write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                    open.push(stream);
                }
            });
            (port, connections)
        });
        let udp = UDP_ROUTES.map(|_| {
            let socket = UdpSocket::bind((address, 0)).unwrap();
            socket.set_nonblocking(true).unwrap();
            socket
        });
        Targets {
            name,
            address,
            tcp: tcp.into(),
            udp: udp.into(),
        }
    }

    /// A script that tries each route to these listeners.
    fn script(&self) -> String {
        let tcp: Vec<_> = self.tcp.iter().map(|(port, _)| *port).collect();
        let udp: Vec<_> = self
            .udp
            .iter()
            .map(|socket| socket.local_addr().unwrap().port())
            .collect();
        let (fetch, image, frame, socket, turn, ice) =
            (tcp[0], tcp[1], tcp[2], tcp[3], tcp[4], tcp[5]);
        let (rtc, transport) = (udp[0], udp[1]);
        // `host` is the address as a URL writes it, and `bare` as a candidate does. On
        // IPv4 the frame uses the mapped spelling, and the IPv4 loopback image uses the
        // name `localhost`. IPv6 uses the plain address for both.
        let bare = self.address.to_string();
        let (host, framed) = match self.address {
            IpAddr::V4(_) => (bare.clone(), format!("[::ffff:{bare}]")),
            IpAddr::V6(_) => (format!("[{bare}]"), format!("[{bare}]")),
        };
        let named = if self.address == IpAddr::from(Ipv4Addr::LOCALHOST) {
            "localhost"
        } else {
            &host
        };
        format!(
            "fetch('http://{host}:{fetch}/',{{mode:'no-cors'}}).catch(()=>0);\
             new Image().src='http://{named}:{image}/';\
             {{let f=document.createElement('iframe');f.src='http://{framed}:{frame}/';document.body.append(f);}}\
             try{{new WebSocket('ws://{host}:{socket}/')}}catch(e){{}}\
             gather('stun:{host}:{rtc}');\
             gather('turn:{host}:{turn}?transport=tcp');\
             candidate('tcp','{bare}',{ice},' tcptype passive');\
             try{{new WebTransport('https://{host}:{transport}/').ready.catch(()=>0)}}catch(e){{}}"
        )
    }

    fn reached(&self) -> Vec<String> {
        let tcp = TCP_ROUTES
            .iter()
            .zip(&self.tcp)
            .filter(|(_, (_, connections))| connections.load(Ordering::SeqCst) > 0)
            .map(|(route, _)| route);
        let udp = UDP_ROUTES
            .iter()
            .zip(&self.udp)
            .filter(|(_, socket)| socket.recv_from(&mut [0; 2048]).is_ok())
            .map(|(route, _)| route);
        tcp.chain(udp)
            .map(|route| format!("{} {route}", self.name))
            .collect()
    }
}

/// WebRTC helpers for probing pages: `gather` uses an ICE server, and `candidate`
/// hands a connection an address that the other side claims to be at. WebRTC drops a
/// candidate with a port below 1024, other than a few such as 80 and 443.
const RTC_HELPERS: &str = "\
    const gather=async(urls)=>{const p=new RTCPeerConnection({iceServers:[{urls,username:'u',credential:'p'}]});\
    p.createDataChannel('x');await p.setLocalDescription(await p.createOffer())};\
    const pair=(async()=>{const a=new RTCPeerConnection(),b=new RTCPeerConnection();a.createDataChannel('x');\
    await a.setLocalDescription(await a.createOffer());await b.setRemoteDescription(a.localDescription);\
    await b.setLocalDescription(await b.createAnswer());await a.setRemoteDescription(b.localDescription);return a})();\
    const candidate=async(protocol,host,port,extra)=>(await pair).addIceCandidate(\
    {candidate:`candidate:${port} 1 ${protocol} 2122260223 ${host} ${port} typ host${extra}`,sdpMid:'0',sdpMLineIndex:0});";

/// The addresses of this machine that the probes listen on: IPv4 loopback always, and
/// IPv6 loopback and an interface address where the machine has them.
fn probed_addresses() -> Vec<(&'static str, IpAddr)> {
    let mut addresses = vec![("loopback", IpAddr::from(Ipv4Addr::LOCALHOST))];
    if TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).is_ok() {
        addresses.push(("ipv6-loopback", Ipv6Addr::LOCALHOST.into()));
    } else {
        eprintln!("no IPv6 loopback here: it is not probed");
    }
    match interface_address() {
        Some(address) => addresses.push(("interface", address.into())),
        None => eprintln!("no interface address here: it is not probed"),
    }
    addresses
}

/// This machine's first IPv4 interface address that is neither loopback nor
/// link-local, if it has one.
fn interface_address() -> Option<Ipv4Addr> {
    crate::network::system()
        .interfaces()?
        .into_iter()
        .find_map(|(address, _)| match address {
            IpAddr::V4(v4) if !v4.is_loopback() && !v4.is_link_local() => {
                TcpListener::bind((v4, 0)).ok().map(|_| v4)
            }
            _ => None,
        })
}

/// The same choice the server makes, so CI's pinned browser is the one tested.
fn headless_browser() -> String {
    std::env::var("SCUTTLE_MCP_BROWSER")
        .ok()
        .or_else(crate::find_browser)
        .expect("these tests need headless Chromium")
}

async fn load(url: &str, args: &[String]) -> String {
    load_with(&headless_browser(), url, args).await
}

async fn load_with(browser: &str, url: &str, args: &[String]) -> String {
    let server = crate::tests::built_server();
    let mut arguments = crate::BROWSER_FLAGS.to_vec();
    arguments.extend(args.iter().map(String::as_str));
    let render =
        crate::worker::run_devtools(&server, browser, &arguments, url, crate::BROWSER_TIME, ());
    match render.await.unwrap() {
        crate::cdp::Outcome::Page { html, .. } => html,
        outcome => panic!("{url}: {outcome:?}"),
    }
}

/// Loads the probing page, through a proxy with `reach` or with none, and returns the
/// routes that reached their listener.
async fn probe(reach: Option<Reach>) -> Vec<String> {
    let targets: Vec<_> = probed_addresses()
        .into_iter()
        .map(|(name, address)| Targets::on(name, address))
        .collect();
    let (holder, held) = slow_site(String::new());
    // The page stays open until `/slow` answers. It is a public name where only those
    // can be reached.
    let slow = if reach == Some(Reach::Public) {
        "http://canary.test:8000/slow".to_owned()
    } else {
        format!("http://127.0.0.1:{holder}/slow")
    };
    let scripts: String = targets.iter().map(Targets::script).collect();
    // A file page is a secure context, which WebTransport requires.
    let dir = tempfile::tempdir().unwrap();
    let page = dir.path().join("probe.html");
    std::fs::write(
        &page,
        format!("<body><script>{RTC_HELPERS}{scripts}</script><img src='{slow}'></body>"),
    )
    .unwrap();
    let network = Arc::new(CanaryNetwork { canary: holder });
    let proxy = start(reach.unwrap_or(Reach::Public), open(network))
        .await
        .unwrap();
    let args = match reach {
        Some(_) => browser_args(proxy.address),
        None => vec![NO_PROXY.into()],
    };
    load(&format!("file://{}", page.display()), &args).await;
    thread::sleep(Duration::from_millis(500));
    assert!(
        !held.lock().unwrap().is_empty(),
        "{reach:?}: the page's own request never arrived"
    );
    targets.iter().flat_map(Targets::reached).collect()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs headless Chromium"]
async fn browser_probe_reaches_this_machine_without_the_proxy() {
    let mut missing: Vec<String> = probed_addresses()
        .into_iter()
        .flat_map(|(name, _)| {
            TCP_ROUTES
                .iter()
                .chain(&UDP_ROUTES)
                .map(move |route| format!("{name} {route}"))
        })
        .collect();
    // Under load Chromium can print the page before WebRTC sends, so routes are
    // collected over several loads.
    for _ in 0..5 {
        let reached = probe(None).await;
        missing.retain(|route| !reached.contains(route));
        if missing.is_empty() {
            break;
        }
    }
    assert!(missing.is_empty(), "the probe never used {missing:?}");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs headless Chromium"]
async fn browser_cannot_reach_this_machine_through_public_reach() {
    for _ in 0..3 {
        assert_eq!(probe(Some(Reach::Public)).await, Vec::<String>::new());
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs headless Chromium"]
async fn browser_reaches_only_loopback_tcp_through_loopback_reach() {
    let probed = probed_addresses();
    let mut missing: Vec<&str> = LOCAL_PAGE_ROUTES
        .into_iter()
        .filter(|route| {
            probed
                .iter()
                .any(|(name, _)| route.starts_with(&format!("{name} ")))
        })
        .collect();
    for _ in 0..3 {
        let reached = probe(Some(Reach::Loopback)).await;
        for route in &reached {
            assert!(LOCAL_PAGE_ROUTES.contains(&route.as_str()), "{reached:?}");
        }
        missing.retain(|route| !reached.iter().any(|seen| seen == route));
    }
    assert!(missing.is_empty(), "the proxy never carried {missing:?}");
}

const RESOLVER_SWITCH: &str = "--host-resolver-rules=";
/// Keeps the machine's own proxy settings out of a run that is meant to have no proxy.
const NO_PROXY: &str = "--no-proxy-server";

/// A stand-in for the browser that runs it and keeps what it writes to stderr, which
/// the server discards.
fn logging_browser(dir: &Path, log: &Path) -> String {
    let script = dir.join("browser");
    let quoted = |value: &str| format!("'{}'", value.replace('\'', "'\\''"));
    let text = format!(
        "#!/bin/sh\nexec {} \"$@\" 2>{}\n",
        quoted(&headless_browser()),
        quoted(log.to_str().unwrap())
    );
    // A child writes the file, so this process never has it open for writing. A process
    // that another test spawned meanwhile would inherit that, and Linux then refuses to
    // run the file ("text file busy").
    let mut writer = Command::new("/bin/sh")
        .args(["-c", "cat >\"$1\" && chmod 755 \"$1\"", "sh"])
        .arg(&script)
        .stdin(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = writer.stdin.take().unwrap();
    input.write_all(text.as_bytes()).unwrap();
    drop(input);
    assert!(writer.wait().unwrap().success());
    script.to_str().unwrap().to_owned()
}

/// One way a page can make WebRTC look up a host, and what its log says about it.
struct Lookup {
    name: &'static str,
    /// Calls an `RTC_HELPERS` function with the host `localhost`.
    script: &'static str,
    /// The UDP policy stops this lookup before it starts, so the resolver rule can
    /// only be tried without the policy.
    needs_udp: bool,
    /// Logged whenever the lookup is tried.
    tried: &'static str,
    /// Logged only once the name has resolved, where WebRTC says so.
    resolved: Option<&'static str>,
    /// Logged only when the lookup fails.
    failed: &'static str,
}

const CANDIDATE_TRIED: &str = "Asynchronously resolving ICE candidate hostname localhost";
const CANDIDATE_RESOLVED: &str = "Resolved ICE candidate hostname localhost";
const CANDIDATE_FAILED: &str = "Failed to resolve ICE candidate hostname localhost";
const TURN_TRIED: &str = "Starting TURN host lookup for localhost:";
const ADDRESS_FAILED: &str = "Failed to resolve address for localhost.";

const LOOKUPS: [Lookup; 6] = [
    Lookup {
        name: "UDP candidate",
        script: "candidate('udp','localhost',9999,'')",
        needs_udp: false,
        tried: CANDIDATE_TRIED,
        resolved: Some(CANDIDATE_RESOLVED),
        failed: CANDIDATE_FAILED,
    },
    Lookup {
        name: "TCP candidate",
        script: "candidate('tcp','localhost',9999,' tcptype passive')",
        needs_udp: false,
        tried: CANDIDATE_TRIED,
        resolved: Some(CANDIDATE_RESOLVED),
        failed: CANDIDATE_FAILED,
    },
    Lookup {
        name: "TURN over TCP",
        script: "gather('turn:localhost:9999?transport=tcp')",
        needs_udp: false,
        tried: TURN_TRIED,
        resolved: Some("Trying to connect to TURN server via tcp @ localhost:"),
        failed: ADDRESS_FAILED,
    },
    Lookup {
        name: "TURN over TLS",
        script: "gather('turns:localhost:9999?transport=tcp')",
        needs_udp: false,
        tried: TURN_TRIED,
        resolved: Some("Trying to connect to TURN server via tls @ localhost:"),
        failed: ADDRESS_FAILED,
    },
    Lookup {
        name: "STUN",
        script: "gather('stun:localhost:9999')",
        needs_udp: true,
        tried: "Starting STUN host lookup for localhost:",
        resolved: None,
        failed: "stun host lookup received error",
    },
    Lookup {
        name: "TURN over UDP",
        script: "gather('turn:localhost:9999?transport=udp')",
        needs_udp: true,
        tried: TURN_TRIED,
        resolved: Some("Trying to connect to TURN server via udp @ localhost:"),
        failed: "TURN host lookup received error",
    },
];

/// Runs `script` on a local page behind the proxy with `args`, and returns what the
/// browser logged about WebRTC.
async fn webrtc_log(script: &str, keep: impl Fn(&str) -> bool) -> String {
    let page = format!("<body><script>{RTC_HELPERS}{script};</script><img src='/slow'></body>");
    let (site, _) = slow_site(page);
    let proxy = start(Reach::Loopback, open(crate::network::system()))
        .await
        .unwrap();
    let mut args = browser_args(proxy.address);
    args.retain(|arg| keep(arg));
    args.extend([
        "--enable-logging=stderr".into(),
        "--vmodule=*/webrtc/*=3,*/p2p/*=3".into(),
    ]);
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("browser.log");
    let browser = logging_browser(dir.path(), &log);
    load_with(&browser, &format!("http://127.0.0.1:{site}/"), &args).await;
    String::from_utf8_lossy(&std::fs::read(log).unwrap()).into_owned()
}

/// The loads for one `lookup`, one after another.
async fn check_webrtc_lookup(lookup: &Lookup) {
    // The control, without the resolver switch, shows the lookup succeeding.
    for blocked in [false, true] {
        let log = webrtc_log(lookup.script, |arg| {
            (blocked || !arg.starts_with(RESOLVER_SWITCH))
                && !(lookup.needs_udp && arg.contains("ip-handling-policy"))
        })
        .await;
        let case = format!("{}, blocked={blocked}", lookup.name);
        assert!(log.contains(lookup.tried), "{case}: no lookup was tried");
        if let Some(resolved) = lookup.resolved {
            assert_eq!(log.contains(resolved), !blocked, "{case}");
        }
        assert_eq!(log.contains(lookup.failed), blocked, "{case}");
    }
    if lookup.needs_udp {
        // With every production flag the UDP policy leaves nothing to look up.
        let log = webrtc_log(lookup.script, |_| true).await;
        assert!(!log.contains(lookup.tried), "{}: tried", lookup.name);
    }
}

/// Chromium looks up some names itself even behind a proxy: WebRTC does for a host
/// named by a page. Its net log does not record these lookups, so this reads WebRTC's
/// own log. `localhost` is a name that resolves without any DNS server, so this shows
/// the rule failing a lookup, not what would have gone to one.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs headless Chromium"]
async fn the_browser_cannot_resolve_a_name_for_webrtc() {
    // Each load mostly waits, so three lookups share the time. No more than that, to
    // keep three browsers at the most.
    let [udp, tcp, turn_tcp, turn_tls, stun, turn_udp] = &LOOKUPS;
    tokio::join!(
        check_webrtc_lookup(udp),
        check_webrtc_lookup(tcp),
        check_webrtc_lookup(turn_tcp),
    );
    tokio::join!(
        check_webrtc_lookup(turn_tls),
        check_webrtc_lookup(stun),
        check_webrtc_lookup(turn_udp),
    );
}

/// A page naming made-up hosts. Chromium starts a request for each of
/// `REQUESTED_NAMES`. For the rest (`dns-prefetch`, `preconnect`, speculation rules and
/// a link nobody clicks), no run of this headless shell, protected or not, put the name
/// in its net log, so the test below says nothing about them.
const CANARY_PAGE: &str = "<head>\
    <link rel=dns-prefetch href='//dns-prefetch.canary.invalid'>\
    <link rel=preconnect href='http://preconnect.canary.invalid'>\
    <link rel=prefetch href='http://prefetch.canary.invalid/x'>\
    <link rel=preload as=fetch href='http://preload.canary.invalid/x'>\
    <link rel=modulepreload href='http://modulepreload.canary.invalid/x'>\
    <script type=speculationrules>{\"prefetch\":[{\"source\":\"list\",\"urls\":[\"http://speculation.canary.invalid/\"],\"eagerness\":\"immediate\"}]}</script>\
    </head><body><a href='http://link.canary.invalid/'>link</a>\
    <img src='http://image.canary.invalid/'>\
    <script>fetch('http://fetch.canary.invalid/').catch(()=>0);\
    new WebSocket('ws://websocket.canary.invalid/');\
    try{new WebTransport('https://webtransport.canary.invalid/').ready.catch(()=>0)}catch(e){}\
    </script><img src='/slow'></body>";

const REQUESTED_NAMES: [&str; 7] = [
    "fetch",
    "image",
    "websocket",
    "prefetch",
    "preload",
    "modulepreload",
    "webtransport",
];

/// The parameters of each event of the types `names` in a Chromium net log.
fn net_log_events(log: &serde_json::Value, names: &[&str]) -> Vec<String> {
    let types: Vec<u64> = names
        .iter()
        .map(|name| {
            log["constants"]["logEventTypes"][name]
                .as_u64()
                .unwrap_or_else(|| panic!("the net log no longer has {name} events"))
        })
        .collect();
    log["events"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|event| {
            event["type"]
                .as_u64()
                .is_some_and(|kind| types.contains(&kind))
        })
        .map(|event| event["params"].to_string())
        .collect()
}

/// Loads `url` in the headless shell by itself, which then exits and so finishes its
/// net log. A render ends its browser by killing it, which would cut the log short.
async fn dump(url: &str, args: &[String]) {
    let browser = headless_browser();
    assert!(browser.ends_with("headless-shell") || browser.ends_with("headless_shell"));
    let profile = tempfile::tempdir().unwrap();
    let mut command = tokio::process::Command::new(browser);
    command
        .arg(format!("--user-data-dir={}", profile.path().display()))
        .args(crate::BROWSER_FLAGS)
        .args(["--virtual-time-budget=10000", "--dump-dom"])
        .args(args)
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    let ran = tokio::time::timeout(crate::BROWSER_TIME, command.status()).await;
    assert!(ran.expect("the browser did not end").unwrap().success());
}

/// For request names only, each of the proxy and the resolver rule is enough by itself
/// to leave no resolver job in the net log. Each is tried without the other, because
/// with both, losing either one would go unnoticed. A net log holds only what Chromium
/// reports to it, which leaves out WebRTC's lookups; those have their own test.
///
/// The control has neither, so Chromium really asks the system resolver for these
/// names, and a DNS server may see them. `.invalid` names never exist.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs headless Chromium"]
async fn the_proxy_and_the_resolver_rule_each_stop_resolver_jobs_for_requests() {
    for variant in ["control", "proxy only", "rule only"] {
        let (site, seen) = slow_site(CANARY_PAGE.into());
        let proxy = start(Reach::Loopback, open(crate::network::system()))
            .await
            .unwrap();
        let mut args = browser_args(proxy.address);
        match variant {
            "proxy only" => args.retain(|arg| !arg.starts_with(RESOLVER_SWITCH)),
            "rule only" => {
                args.retain(|arg| arg.starts_with(RESOLVER_SWITCH));
                args.push(NO_PROXY.into());
            }
            _ => args = vec![NO_PROXY.into()],
        }
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("net.json");
        args.push(format!("--log-net-log={}", log.display()));
        dump(&format!("http://127.0.0.1:{site}/"), &args).await;
        assert!(seen.lock().unwrap().iter().any(|path| path == "/slow"));
        let log = serde_json::from_slice(&std::fs::read(log).unwrap()).unwrap();
        let requests = net_log_events(
            &log,
            &[
                "URL_REQUEST_START_JOB",
                "QUIC_SESSION_WEBTRANSPORT_CLIENT_ALIVE",
            ],
        );
        let jobs = net_log_events(&log, &["HOST_RESOLVER_MANAGER_JOB"]);
        let mentions = |events: &[String], name: &str| {
            let host = format!("//{name}.canary.invalid");
            let bare = format!("\"{name}.canary.invalid");
            events
                .iter()
                .any(|event| event.contains(&host) || event.contains(&bare))
        };
        for name in REQUESTED_NAMES {
            assert!(
                mentions(&requests, name),
                "{variant}: {name} was never requested"
            );
            if variant == "control" {
                assert!(
                    mentions(&jobs, name),
                    "control: no job for {name}: {jobs:?}"
                );
            }
        }
        if variant != "control" {
            assert!(jobs.is_empty(), "{variant}: {jobs:?}");
        }
    }
}

/// A network with fixed answers, so DNS and interface handling can be tested.
struct FakeNetwork {
    answer: Vec<IpAddr>,
    interfaces: Option<Vec<(IpAddr, IpAddr)>>,
}

impl crate::network::Network for FakeNetwork {
    fn lookup(&self, _: &str) -> std::io::Result<Vec<IpAddr>> {
        Ok(self.answer.clone())
    }

    fn interfaces(&self) -> Option<Vec<(IpAddr, IpAddr)>> {
        self.interfaces.clone()
    }
}

fn ip(value: &str) -> IpAddr {
    value.parse().unwrap()
}

/// A machine whose interface holds a global address.
fn on_global_network(answer: &str) -> Arc<dyn crate::network::Network> {
    Arc::new(FakeNetwork {
        answer: vec![ip(answer)],
        interfaces: Some(vec![(ip("93.184.10.5"), ip("255.255.255.0"))]),
    })
}

fn without_interfaces() -> Arc<dyn crate::network::Network> {
    Arc::new(FakeNetwork {
        answer: vec![ip("8.8.8.8")],
        interfaces: None,
    })
}

#[tokio::test]
async fn proxy_refuses_names_that_resolve_to_this_network() {
    for network in [on_global_network("93.184.10.9"), without_interfaces()] {
        let proxy = start(Reach::Public, open(network)).await.unwrap();
        let response = exchange(&proxy, "CONNECT name.test:443 HTTP/1.1\r\n\r\n").await;
        assert!(response.starts_with("HTTP/1.1 403"), "{response}");
        assert!(response.ends_with(PRIVATE_ADDRESS), "{response}");
    }
}

/// A resolver that fails, with an error or by finding no records.
struct Unresolving(Option<std::io::ErrorKind>);

impl crate::network::Network for Unresolving {
    fn lookup(&self, _: &str) -> std::io::Result<Vec<IpAddr>> {
        self.0
            .map_or_else(|| Ok(Vec::new()), |kind| Err(kind.into()))
    }

    fn interfaces(&self) -> Option<Vec<(IpAddr, IpAddr)>> {
        Some(Vec::new())
    }

    fn dial(&self, address: SocketAddr) -> crate::network::Dial {
        panic!("dialed {address} without an address from the lookup")
    }
}

/// A lookup that timed out reaches the proxy as a lookup error of this kind.
#[tokio::test]
async fn a_failed_lookup_is_not_reported_as_a_blocked_address() {
    use std::io::ErrorKind;
    for failure in [Some(ErrorKind::Other), Some(ErrorKind::TimedOut), None] {
        let proxy = start(Reach::Public, open(Arc::new(Unresolving(failure))))
            .await
            .unwrap();
        for request in [
            "GET http://name.test/ HTTP/1.1\r\n\r\n",
            "CONNECT name.test:443 HTTP/1.1\r\n\r\n",
        ] {
            let response = exchange(&proxy, request).await;
            let case = format!("{failure:?} {request:?}: {response:?}");
            assert!(response.starts_with("HTTP/1.1 502 "), "{case}");
            assert!(response.ends_with("Could not fetch the page"), "{case}");
        }
    }
}

/// Public addresses that are never really contacted: dialing is replaced.
const FIRST: &str = "1.1.1.1";
const SECOND: &str = "8.8.8.8";

/// Resolves every name to `answer`. Dialing `silent` never completes; any other address
/// connects to `upstream` on this machine. Every dialed address is recorded.
struct DialingNetwork {
    answer: Vec<IpAddr>,
    silent: Option<IpAddr>,
    all_silent: bool,
    upstream: u16,
    dialed: Mutex<Vec<SocketAddr>>,
}

impl DialingNetwork {
    fn new(answer: &[&str], silent: Option<&str>, upstream: u16) -> Arc<Self> {
        Arc::new(DialingNetwork {
            answer: answer.iter().map(|value| ip(value)).collect(),
            silent: silent.map(ip),
            all_silent: false,
            upstream,
            dialed: Mutex::new(Vec::new()),
        })
    }
}

impl crate::network::Network for DialingNetwork {
    fn lookup(&self, host: &str) -> std::io::Result<Vec<IpAddr>> {
        // As with the system resolver, an address resolves to itself.
        Ok(host
            .parse()
            .map_or_else(|_| self.answer.clone(), |ip| vec![ip]))
    }

    fn interfaces(&self) -> Option<Vec<(IpAddr, IpAddr)>> {
        Some(Vec::new())
    }

    fn dial(&self, address: SocketAddr) -> crate::network::Dial {
        self.dialed.lock().unwrap().push(address);
        if self.all_silent || Some(address.ip()) == self.silent {
            return Box::pin(std::future::pending());
        }
        Box::pin(tokio::net::TcpStream::connect(("127.0.0.1", self.upstream)))
    }
}

/// Sends one plain request for a name through a public-reach proxy.
async fn request_a_name(network: Arc<DialingNetwork>) -> String {
    let proxy = start(Reach::Public, open(network)).await.unwrap();
    exchange(&proxy, "GET http://name.test:8000/ HTTP/1.1\r\n\r\n").await
}

#[tokio::test]
async fn proxy_connects_to_the_checked_address_not_the_name() {
    let (port, _) = recorder();
    let network = DialingNetwork::new(&[FIRST], None, port);
    let response = request_a_name(network.clone()).await;
    assert!(response.ends_with("secret"), "{response}");
    let dialed = network.dialed.lock().unwrap().clone();
    assert_eq!(dialed, [SocketAddr::new(ip(FIRST), 8000)]);
}

#[tokio::test]
async fn proxy_does_not_let_a_silent_address_delay_the_next_one() {
    let (port, _) = recorder();
    let network = DialingNetwork::new(&[FIRST, SECOND], Some(FIRST), port);
    let request = request_a_name(network.clone());
    let response = tokio::time::timeout(Duration::from_secs(3), request).await;
    assert!(response.unwrap().ends_with("secret"));
    let dialed = network.dialed.lock().unwrap().clone();
    assert_eq!(
        dialed,
        [FIRST, SECOND].map(|value| SocketAddr::new(ip(value), 8000))
    );
}

#[tokio::test]
async fn a_request_to_the_default_port_names_only_the_host_upstream() {
    let (port, received) = scripted_upstream(KEEP_OPEN_OK.to_vec(), false);
    let network = DialingNetwork::new(&[FIRST], None, port);
    let proxy = start(Reach::Public, open(network.clone())).await.unwrap();
    let request = "GET http://name.test/page HTTP/1.1\r\nHost: other.test\r\n\r\n";
    let response = response_through(&proxy, request, "ok").await;
    assert!(response.ends_with("ok"), "{response}");
    let upstream = text(&received).to_ascii_lowercase();
    assert!(upstream.contains("\r\nhost: name.test\r\n"), "{upstream}");
    let dialed = network.dialed.lock().unwrap().clone();
    assert_eq!(dialed, [SocketAddr::new(ip(FIRST), 80)]);
}

#[tokio::test]
async fn an_upstream_that_cannot_be_reached_or_understood_is_a_bad_gateway() {
    // Nothing can listen on port 0, so the first connection is refused.
    let refused = request_a_name(DialingNetwork::new(&[FIRST], None, 0)).await;
    let (port, _) = scripted_upstream(b"not HTTP at all\r\n\r\n".to_vec(), true);
    let garbled = request_a_name(DialingNetwork::new(&[FIRST], None, port)).await;
    for (response, reason) in [(refused, "Could not connect"), (garbled, "Bad response")] {
        assert!(response.starts_with("HTTP/1.1 502 "), "{response:?}");
        assert!(response.ends_with(reason), "{response:?}");
    }
}

async fn read_tunnel_reply(stream: &mut tokio::net::TcpStream) -> Vec<u8> {
    let mut reply = Vec::new();
    while !reply.ends_with(b"\r\n\r\n") {
        reply.push(stream.read_u8().await.unwrap());
    }
    reply
}

/// A loopback server for one connection. It records everything received, replies with
/// `reply` once the request header has arrived, then keeps reading unless `close` is set.
fn scripted_upstream(reply: Vec<u8>, close: bool) -> (u16, Arc<Mutex<Vec<u8>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let received = Arc::new(Mutex::new(Vec::new()));
    let log = received.clone();
    thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut replied = false;
        let mut chunk = [0; 4096];
        while let Ok(read @ 1..) = stream.read(&mut chunk) {
            log.lock().unwrap().extend_from_slice(&chunk[..read]);
            if !replied && log.lock().unwrap().windows(4).any(|at| at == b"\r\n\r\n") {
                replied = true;
                let _ = stream.write_all(&reply);
                if close {
                    let _ = stream.shutdown(std::net::Shutdown::Write);
                    thread::sleep(Duration::from_millis(500));
                    return;
                }
            }
        }
    });
    (port, received)
}

const KEEP_OPEN_OK: &[u8] =
    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: keep-alive\r\n\r\nok";

async fn loopback_proxy() -> Proxy {
    start(Reach::Loopback, open(crate::network::system()))
        .await
        .unwrap()
}

fn text(received: &Arc<Mutex<Vec<u8>>>) -> String {
    String::from_utf8_lossy(&received.lock().unwrap()).into_owned()
}

/// Sends `parts` with pauses between them and returns what the upstream received.
async fn forwarded(parts: &[String], received: &Arc<Mutex<Vec<u8>>>, proxy: &Proxy) -> String {
    let mut stream = tokio::net::TcpStream::connect(proxy.address).await.unwrap();
    for part in parts {
        let _ = stream.write_all(part.as_bytes()).await;
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
    text(received)
}

#[tokio::test]
async fn only_the_first_request_on_a_connection_is_forwarded() {
    // The next request arrives either with the first one or afterwards.
    for together in [true, false] {
        let (port, received) = scripted_upstream(KEEP_OPEN_OK.to_vec(), false);
        let proxy = loopback_proxy().await;
        let first = format!(
            "POST http://localhost:{port}/one HTTP/1.1\r\nHost: x\r\nContent-Length: 4\r\n\r\nbody"
        );
        let second = format!("GET http://localhost:{port}/two HTTP/1.1\r\nHost: x\r\n\r\n");
        let parts = if together {
            vec![format!("{first}{second}")]
        } else {
            vec![first, second]
        };
        let sent = forwarded(&parts, &received, &proxy).await;
        assert!(sent.starts_with("POST /one "), "{sent:?}");
        assert!(sent.ends_with("body"), "together={together}: {sent:?}");
    }
}

#[tokio::test]
async fn chunked_uploads_are_forwarded_without_what_follows_them() {
    let (port, received) = scripted_upstream(KEEP_OPEN_OK.to_vec(), false);
    let proxy = loopback_proxy().await;
    let request = format!(
        "POST http://localhost:{port}/up HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\nGET /two HTTP/1.1\r\n\r\n"
    );
    let sent = forwarded(&[request], &received, &proxy).await;
    assert!(sent.contains("hello"), "{sent:?}");
    assert!(sent.ends_with("0\r\n\r\n"), "{sent:?}");
}

#[tokio::test]
async fn connection_headers_stop_at_the_proxy_and_host_matches_the_target() {
    let (port, received) = scripted_upstream(KEEP_OPEN_OK.to_vec(), false);
    let proxy = loopback_proxy().await;
    let request = format!(
        "GET http://localhost:{port}/ HTTP/1.1\r\nHost: other.example\r\nConnection: x-hop\r\nX-Hop: 1\r\nProxy-Authorization: secret\r\nUpgrade: h2c\r\nX-Kept: 2\r\n\r\n"
    );
    let sent = forwarded(&[request], &received, &proxy)
        .await
        .to_ascii_lowercase();
    assert!(
        sent.contains(&format!("\r\nhost: localhost:{port}\r\n")),
        "{sent:?}"
    );
    assert!(sent.contains("\r\nx-kept: 2\r\n"), "{sent:?}");
    for removed in ["other.example", "x-hop", "proxy-authorization", "upgrade"] {
        assert!(!sent.contains(removed), "{removed}: {sent:?}");
    }
}

#[tokio::test]
async fn conflicting_body_lengths_are_refused() {
    let (port, received) = scripted_upstream(KEEP_OPEN_OK.to_vec(), false);
    let proxy = loopback_proxy().await;
    let request = format!(
        "POST http://localhost:{port}/ HTTP/1.1\r\nHost: x\r\nContent-Length: 4\r\nContent-Length: 40\r\n\r\nbody"
    );
    let response = exchange(&proxy, &request).await;
    assert!(response.starts_with("HTTP/1.1 400"), "{response:?}");
    assert!(text(&received).is_empty());
}

/// Reads one response until `end` appears.
async fn response_through(proxy: &Proxy, request: &str, end: &str) -> String {
    let mut stream = tokio::net::TcpStream::connect(proxy.address).await.unwrap();
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    let mut chunk = [0; 8192];
    while !String::from_utf8_lossy(&response).contains(end) {
        let read = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut chunk));
        match read.await {
            Ok(Ok(read @ 1..)) => response.extend_from_slice(&chunk[..read]),
            _ => break,
        }
    }
    String::from_utf8_lossy(&response).into_owned()
}

async fn get_through(reply: Vec<u8>, end: &str) -> String {
    let (port, _) = scripted_upstream(reply, false);
    let proxy = loopback_proxy().await;
    let request = format!("GET http://localhost:{port}/ HTTP/1.1\r\nHost: x\r\n\r\n");
    response_through(&proxy, &request, end).await
}

#[tokio::test]
async fn responses_tell_the_browser_to_close() {
    let response = get_through(KEEP_OPEN_OK.to_vec(), "\r\n\r\nok")
        .await
        .to_ascii_lowercase();
    assert!(
        response.contains("\r\nconnection: close\r\n"),
        "{response:?}"
    );
    assert!(!response.contains("keep-alive"), "{response:?}");
}

// Browsers accept the responses below, so the proxy must pass them through intact.

#[tokio::test]
async fn responses_with_bare_line_feeds_arrive_intact() {
    let reply = b"HTTP/1.1 200 OK\nContent-Length: 14\n\nline1\r\n\r\nline2".to_vec();
    let response = get_through(reply, "line2").await;
    assert!(response.starts_with("HTTP/1.1 200"), "{response:?}");
    assert!(response.ends_with("\nline1\r\n\r\nline2"), "{response:?}");
}

#[tokio::test]
async fn large_and_numerous_response_headers_are_passed_through() {
    let mut reply = b"HTTP/1.1 200 OK\r\n".to_vec();
    for index in 0..300 {
        reply.extend(format!("X-Many-{index}: {}\r\n", "v".repeat(500)).as_bytes());
    }
    reply.extend(b"Content-Length: 2\r\n\r\nok");
    let response = get_through(reply, "\r\n\r\nok").await;
    assert!(response.ends_with("\r\n\r\nok"), "{:.100}", response);
    assert!(response.to_ascii_lowercase().contains("x-many-299:"));
}

#[tokio::test]
async fn interim_and_unusual_responses_are_handled() {
    let reply = b"HTTP/1.1 100 Continue\r\n\r\nHTTP/1.1 200 OK\r\nX-Latin: caf\xe9\r\nContent-Length: 2\r\n\r\nok".to_vec();
    let response = get_through(reply, "\r\n\r\nok").await;
    assert!(response.ends_with("\r\n\r\nok"), "{response:?}");
    assert!(response.contains("200 OK"), "{response:?}");
}

#[tokio::test]
async fn an_early_reply_to_an_upload_reaches_the_browser() {
    for close in [true, false] {
        let reply = b"HTTP/1.1 413 Payload Too Large\r\nContent-Length: 5\r\n\r\nlarge".to_vec();
        let (port, _) = scripted_upstream(reply, close);
        let proxy = loopback_proxy().await;
        // Only part of the declared body is ever sent.
        let request = format!(
            "POST http://localhost:{port}/ HTTP/1.1\r\nHost: x\r\nContent-Length: 1000000\r\n\r\n{}",
            "u".repeat(10_000)
        );
        let response = response_through(&proxy, &request, "\r\n\r\nlarge").await;
        assert!(
            response.starts_with("HTTP/1.1 413"),
            "close={close}: {response:?}"
        );
        assert!(response.ends_with("large"), "close={close}: {response:?}");
    }
}

#[tokio::test]
async fn forwarded_requests_never_carry_both_framings_or_expect() {
    let (port, received) = scripted_upstream(KEEP_OPEN_OK.to_vec(), false);
    let proxy = loopback_proxy().await;
    let request = format!(
        "POST http://localhost:{port}/ HTTP/1.1\r\nHost: x\r\nExpect: 100-continue\r\nContent-Length: 50\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n0\r\n\r\n"
    );
    let sent = forwarded(&[request], &received, &proxy)
        .await
        .to_ascii_lowercase();
    assert!(sent.starts_with("post / http/1.1\r\n"), "{sent:?}");
    assert!(sent.contains("hello"), "{sent:?}");
    assert!(!sent.contains("expect"), "{sent:?}");
    assert!(
        !(sent.contains("content-length") && sent.contains("transfer-encoding")),
        "{sent:?}"
    );
}

/// Fails the first accepts, as running out of file descriptors would.
struct FailingAccept {
    listener: tokio::net::TcpListener,
    failures: usize,
}

impl Accept for FailingAccept {
    async fn accept(&mut self) -> std::io::Result<tokio::net::TcpStream> {
        if self.failures > 0 {
            self.failures -= 1;
            return Err(std::io::Error::other("too many open files"));
        }
        Accept::accept(&mut self.listener).await
    }
}

const REFUSED: &str = "CONNECT 192.168.1.1:80 HTTP/1.1\r\n\r\n";

#[tokio::test]
async fn the_proxy_keeps_serving_after_accept_errors() {
    let proxy = start_with(
        Reach::Public,
        open(crate::network::system()),
        Limits::default(),
        &Pools::new(),
        |listener| FailingAccept {
            listener,
            failures: 3,
        },
    )
    .await
    .unwrap();
    let response = exchange(&proxy, REFUSED).await;
    assert!(response.starts_with("HTTP/1.1 403"), "{response:?}");
}

async fn limited(limits: Limits) -> Proxy {
    let guard = open(crate::network::system());
    let pools = Pools::new();
    start_with(Reach::Public, guard, limits, &pools, |l| l)
        .await
        .unwrap()
}

#[tokio::test]
async fn connections_beyond_the_cap_wait_for_a_free_one() {
    let proxy = limited(Limits {
        connections: 2,
        header: Duration::from_secs(30),
        ..Limits::default()
    })
    .await;
    let mut idle = Vec::new();
    for _ in 0..2 {
        idle.push(tokio::net::TcpStream::connect(proxy.address).await.unwrap());
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut waiting = tokio::net::TcpStream::connect(proxy.address).await.unwrap();
    waiting.write_all(REFUSED.as_bytes()).await.unwrap();
    let mut first = [0; 12];
    let early = tokio::time::timeout(Duration::from_millis(500), waiting.read_exact(&mut first));
    assert!(early.await.is_err(), "served beyond the cap");
    idle.pop();
    let later = tokio::time::timeout(Duration::from_secs(3), waiting.read_exact(&mut first));
    later.await.unwrap().unwrap();
    assert_eq!(&first, b"HTTP/1.1 403");
}

#[tokio::test]
async fn an_unfinished_request_header_times_out() {
    let proxy = limited(Limits {
        header: Duration::from_millis(300),
        ..Limits::default()
    })
    .await;
    let mut stream = tokio::net::TcpStream::connect(proxy.address).await.unwrap();
    stream
        .write_all(b"GET http://a.test/ HTTP/1.1\r\n")
        .await
        .unwrap();
    let mut sink = Vec::new();
    let closed = tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut sink));
    assert!(closed.await.is_ok(), "the connection stayed open");
}

#[tokio::test]
async fn only_a_few_of_many_addresses_are_dialed() {
    let answer: Vec<String> = (1..=40).map(|n| format!("8.8.4.{n}")).collect();
    let answer: Vec<&str> = answer.iter().map(String::as_str).collect();
    let mut network = DialingNetwork::new(&answer, None, 0);
    Arc::get_mut(&mut network).unwrap().all_silent = true;
    let proxy = start(Reach::Public, open(network.clone())).await.unwrap();
    let mut stream = tokio::net::TcpStream::connect(proxy.address).await.unwrap();
    stream
        .write_all(b"GET http://name.test/ HTTP/1.1\r\n\r\n")
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(network.dialed.lock().unwrap().len(), 8);
}

/// An upstream that accepts every connection and records all that each one sends.
fn recording_upstream() -> (u16, Arc<Mutex<Vec<u8>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let received = Arc::new(Mutex::new(Vec::new()));
    let log = received.clone();
    thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let log = log.clone();
            thread::spawn(move || {
                let mut replied = false;
                let mut chunk = [0; 4096];
                while let Ok(read @ 1..) = stream.read(&mut chunk) {
                    log.lock().unwrap().extend_from_slice(&chunk[..read]);
                    if !replied {
                        replied = true;
                        let _ = stream.write_all(KEEP_OPEN_OK);
                    }
                }
            });
        }
    });
    (port, received)
}

#[tokio::test]
async fn a_second_request_never_reaches_upstream_on_any_connection() {
    let (port, received) = recording_upstream();
    let proxy = loopback_proxy().await;
    let request =
        |path: &str| format!("GET http://localhost:{port}/{path} HTTP/1.1\r\nHost: x\r\n\r\n");
    let mut stream = tokio::net::TcpStream::connect(proxy.address).await.unwrap();
    stream.write_all(request("one").as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(300)).await;
    let _ = stream.write_all(request("two").as_bytes()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let sent = text(&received);
    assert!(sent.contains("GET /one "), "{sent:?}");
    assert!(!sent.contains("/two"), "{sent:?}");
}

#[tokio::test]
async fn a_refusal_also_ends_the_connection() {
    let proxy = loopback_proxy().await;
    let refused = "GET http://192.168.1.1/ HTTP/1.1\r\nHost: x\r\n\r\n";
    let mut stream = tokio::net::TcpStream::connect(proxy.address).await.unwrap();
    stream.write_all(refused.as_bytes()).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let _ = stream.write_all(refused.as_bytes()).await;
    let mut response = Vec::new();
    let closed = tokio::time::timeout(Duration::from_secs(3), stream.read_to_end(&mut response));
    assert!(closed.await.is_ok(), "the connection stayed open");
    let response = String::from_utf8_lossy(&response);
    assert_eq!(response.matches("HTTP/1.1 ").count(), 1, "{response:?}");
}

#[tokio::test]
async fn public_reach_never_dials_a_listed_address() {
    // A literal and a name, plain and tunnelled, then other spellings of the address.
    let requests = [
        "GET http://8.8.8.8:8000/ HTTP/1.1",
        "GET http://name.test:8000/ HTTP/1.1",
        "GET http://134744072:8000/ HTTP/1.1",
        "CONNECT 8.8.8.8:8000 HTTP/1.1",
        "CONNECT name.test:8000 HTTP/1.1",
        "CONNECT [::ffff:8.8.8.8]:8000 HTTP/1.1",
        "CONNECT [64:ff9b::808:808]:8000 HTTP/1.1",
    ];
    for request in requests {
        // Unlisted first: the same request is dialed and arrives.
        for (block, allowed) in [("", true), ("8.8.8.0/24", false)] {
            let (port, seen) = recorder();
            let network = DialingNetwork::new(&[SECOND], None, port);
            let guard = guard_with(network.clone(), block);
            let proxy = start(Reach::Public, guard).await.unwrap();
            let mut stream = tokio::net::TcpStream::connect(proxy.address).await.unwrap();
            let sent = format!("{request}\r\n\r\n");
            stream.write_all(sent.as_bytes()).await.unwrap();
            let reply = read_tunnel_reply(&mut stream).await;
            let reply = String::from_utf8_lossy(&reply);
            let dialed = network.dialed.lock().unwrap().len();
            if allowed {
                assert!(reply.starts_with("HTTP/1.1 200"), "{request}: {reply}");
                assert_eq!(dialed, 1, "{request}");
                if request.starts_with("CONNECT") {
                    stream.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
                }
                let mut body = Vec::new();
                stream.read_to_end(&mut body).await.unwrap();
                assert!(body.ends_with(b"secret"), "{request}");
                assert_eq!(seen.lock().unwrap().len(), 1, "{request}");
            } else {
                assert!(reply.starts_with("HTTP/1.1 403"), "{request}: {reply}");
                assert_eq!(dialed, 0, "{request}");
                assert!(seen.lock().unwrap().is_empty(), "{request}");
            }
        }
    }
}

#[tokio::test]
async fn the_block_list_also_binds_loopback_reach() {
    let (v4, v4_seen) = recorder();
    let (v6, v6_seen) = recorder_on("::1");
    // Each target, and whether each list lets it through.
    let lists = ["", "127.0.0.0/8", "::1", "::ffff:127.0.0.1"];
    let targets = [
        ("127.0.0.1", v4, &v4_seen, [true, false, true, false]),
        // One listed address refuses the name, though the other would answer.
        ("localhost", v4, &v4_seen, [true, false, false, false]),
        ("[::1]", v6, &v6_seen, [true, true, false, true]),
    ];
    for (host, port, seen, expected) in targets {
        for (block, allowed) in lists.into_iter().zip(expected) {
            let guard = guard_with(crate::network::system(), block);
            let proxy = start(Reach::Loopback, guard).await.unwrap();
            for tunnel in [false, true] {
                seen.lock().unwrap().clear();
                let request = if tunnel {
                    format!("CONNECT {host}:{port} HTTP/1.1\r\n\r\n")
                } else {
                    format!("GET http://{host}:{port}/ HTTP/1.1\r\n\r\n")
                };
                let mut stream = tokio::net::TcpStream::connect(proxy.address).await.unwrap();
                stream.write_all(request.as_bytes()).await.unwrap();
                let reply = read_tunnel_reply(&mut stream).await;
                let reply = String::from_utf8_lossy(&reply);
                let case = format!("{block:?} {request:?}: {reply}");
                if allowed {
                    assert!(reply.starts_with("HTTP/1.1 200"), "{case}");
                    if tunnel {
                        stream.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
                    }
                    let mut body = Vec::new();
                    stream.read_to_end(&mut body).await.unwrap();
                    assert!(body.ends_with(b"secret"), "{case}");
                    assert_eq!(seen.lock().unwrap().len(), 1, "{case}");
                } else {
                    assert!(reply.starts_with("HTTP/1.1 403"), "{case}");
                    // A dial would have reached the listener before this reply.
                    assert!(seen.lock().unwrap().is_empty(), "{case}");
                }
            }
        }
    }
}

/// The head of a reply, in lower case, and its body.
fn head_and_body(response: &str) -> (String, &str) {
    let (head, body) = response.split_once("\r\n\r\n").expect(response);
    (format!("{}\r\n", head.to_ascii_lowercase()), body)
}

/// A proxy with public reach whose names resolve to `FIRST`, which `upstream` answers.
async fn public_proxy_to(upstream: u16, limits: Limits) -> Proxy {
    let network = DialingNetwork::new(&[FIRST], None, upstream);
    start_with(Reach::Public, open(network), limits, &Pools::new(), |l| l)
        .await
        .unwrap()
}

#[tokio::test]
async fn every_reply_the_proxy_makes_itself_is_marked_and_cannot_move_on() {
    // Nothing can listen on port 0, so that connection is refused.
    let unreachable = public_proxy_to(0, Limits::default()).await;
    let (port, _) = scripted_upstream(b"not HTTP at all\r\n\r\n".to_vec(), true);
    let garbled = public_proxy_to(port, Limits::default()).await;
    let failing = pooled(
        open(Arc::new(Unresolving(Some(std::io::ErrorKind::NotFound)))),
        &Pools::new(),
    )
    .await;
    let spent = limited(Limits {
        requests: 0,
        ..Limits::default()
    })
    .await;
    let plain = "GET http://name.test/ HTTP/1.1\r\n\r\n";
    let private = "GET http://192.168.1.1/ HTTP/1.1\r\n\r\n";
    for (proxy, request, status, kind, text) in [
        (&failing, private, 403, "PRIVATE_ADDRESS", PRIVATE_ADDRESS),
        (&failing, REFUSED, 403, "PRIVATE_ADDRESS", PRIVATE_ADDRESS),
        (
            &failing,
            "GET /local HTTP/1.1\r\n\r\n",
            400,
            "Bad request",
            "Bad request",
        ),
        (
            &failing,
            "GET https://name.test/ HTTP/1.1\r\n\r\n",
            400,
            "Bad request",
            "Bad request",
        ),
        (
            &failing,
            plain,
            502,
            "Could not fetch the page",
            "Could not fetch the page",
        ),
        (
            &unreachable,
            plain,
            502,
            "Could not connect",
            "Could not connect",
        ),
        (&garbled, plain, 502, "Bad response", "Bad response"),
        (&spent, plain, 429, "Request limit", "Request limit"),
    ] {
        let response = exchange(proxy, request).await;
        // As sent: the DevTools client matches the name and value exactly.
        let sent = format!("\r\nscuttle-refused: {kind}\r\n");
        assert!(response.contains(&sent), "{request:?}: {response:?}");
        let (head, body) = head_and_body(&response);
        let case = format!("{request:?}: {response:?}");
        assert!(head.starts_with(&format!("http/1.1 {status} ")), "{case}");
        let mark = format!("\r\nscuttle-refused: {}\r\n", kind.to_ascii_lowercase());
        assert!(head.contains(&mark), "{case}");
        assert!(head.contains("\r\ncache-control: no-store\r\n"), "{case}");
        assert!(head.contains("\r\ncontent-type: text/plain\r\n"), "{case}");
        assert!(!head.contains("refresh"), "{case}");
        assert_eq!(body, text, "{case}");
    }
}

#[test]
fn a_mark_names_one_refusal_and_nothing_else_does() {
    for refused in [
        Refused::PrivateAddress,
        Refused::BadRequest,
        Refused::CannotFetch,
        Refused::CannotConnect,
        Refused::BadResponse,
        Refused::RequestLimit,
    ] {
        assert_eq!(Refused::from_name(refused.name()), Some(refused));
    }
    for other in [
        "",
        "private_address",
        "Request limit ",
        "anything a page wrote",
    ] {
        assert_eq!(Refused::from_name(other), None, "{other:?}");
    }
}

#[tokio::test]
async fn an_upstream_cannot_mark_its_own_reply() {
    let reply = b"HTTP/1.1 403 Forbidden\r\nScuttle-Refused: PRIVATE_ADDRESS\r\nSCUTTLE-REFUSED : Request limit\r\nscuttle-refused: Bad request\r\nCache-Control: max-age=9\r\nX-Kept: 1\r\nContent-Length: 2\r\n\r\nok".to_vec();
    let response = get_through(reply, "\r\n\r\nok").await;
    let (head, body) = head_and_body(&response);
    assert!(!head.contains("scuttle"), "{response:?}");
    // The reply is the upstream's own, so its other headers stay.
    assert!(
        head.contains("\r\ncache-control: max-age=9\r\n"),
        "{response:?}"
    );
    assert!(head.contains("\r\nx-kept: 1\r\n"), "{response:?}");
    assert_eq!(body, "ok");
}

#[tokio::test]
async fn an_established_tunnel_is_not_marked() {
    let (port, _) = recorder();
    let proxy = loopback_proxy().await;
    let mut tunnel = send(
        &proxy,
        &format!("CONNECT localhost:{port} HTTP/1.1\r\n\r\n"),
    )
    .await;
    let reply = read_tunnel_reply(&mut tunnel).await;
    let reply = String::from_utf8_lossy(&reply).to_ascii_lowercase();
    assert!(reply.starts_with("http/1.1 200 "), "{reply:?}");
    assert!(!reply.contains("scuttle"), "{reply:?}");
    let url = Url::parse(&format!("https://localhost:{port}/")).unwrap();
    assert_eq!(proxy.refusals.tunnel(&url), None);
}

/// Each `CONNECT` authority as headless shell 1255 wrote it, with the URL that the
/// browser then reported as unreachable (recorded in the design's prototypes).
const SPELLINGS: [(&str, &str); 14] = [
    ("public.test:443", "https://public.test/x"),
    ("public.test:443", "https://public.test:443/x"),
    ("public.test:8443", "https://public.test:8443/x"),
    ("public.test.:443", "https://public.test./x"),
    (
        "xn--bcher-kva.example:443",
        "https://xn--bcher-kva.example/x",
    ),
    ("xn--fa-hia.example:443", "https://xn--fa-hia.example/x"),
    ("[::1]:443", "https://[::1]/x"),
    ("[::1]:8443", "https://[::1]:8443/x"),
    ("[::ffff:a00:1]:443", "https://[::ffff:a00:1]/x"),
    ("127.0.0.1:443", "https://127.0.0.1/x"),
    ("127.0.0.1:444", "https://127.0.0.1:444/x"),
    ("under_score.example:443", "https://under_score.example/x"),
    // The browser keeps credentials in the URL; only host and port are looked up.
    ("public.test:443", "https://user:pw@public.test/x"),
    ("public.test:443", "https://public.test/x?q=1#f"),
];

#[tokio::test]
async fn a_refused_tunnel_is_found_by_the_url_the_browser_reports() {
    for (authority, reported) in SPELLINGS {
        let network = Arc::new(Unresolving(Some(std::io::ErrorKind::NotFound)));
        let proxy = pooled(open(network), &Pools::new()).await;
        let url = Url::parse(reported).unwrap();
        assert_eq!(proxy.refusals.tunnel(&url), None, "{reported}");
        let response = exchange(&proxy, &format!("CONNECT {authority} HTTP/1.1\r\n\r\n")).await;
        // Known by the time the browser has the reply.
        let found = proxy.refusals.tunnel(&url);
        let expected = if response.starts_with("HTTP/1.1 403 ") {
            Refused::PrivateAddress
        } else {
            Refused::CannotFetch
        };
        assert_eq!(
            found,
            Some(expected),
            "{authority} {reported}: {response:?}"
        );
        for other in ["https://public.test:1/", "https://another.test/"] {
            assert_eq!(proxy.refusals.tunnel(&Url::parse(other).unwrap()), None);
        }
    }
}

#[tokio::test]
async fn plain_requests_are_not_recorded_as_tunnels() {
    let proxy = limited(Limits::default()).await;
    let request = "GET http://192.168.1.1:443/ HTTP/1.1\r\n\r\n";
    assert!(exchange(&proxy, request).await.starts_with("HTTP/1.1 403 "));
    let url = Url::parse("https://192.168.1.1/").unwrap();
    assert_eq!(proxy.refusals.tunnel(&url), None);
}

#[test]
fn the_record_keeps_64_authorities_and_the_latest_refusal_of_each() {
    let refusals = Refusals::default();
    let url = |number: usize| Url::parse(&format!("https://host-{number}.test/")).unwrap();
    for number in 0..65 {
        refusals.note(Refused::CannotConnect, Some(&url(number)));
    }
    assert_eq!(refusals.tunnel(&url(0)), Some(Refused::CannotConnect));
    assert_eq!(refusals.tunnel(&url(63)), Some(Refused::CannotConnect));
    // One too many: its kind is unknown.
    assert_eq!(refusals.tunnel(&url(64)), None);
    // A recorded authority still takes its latest refusal.
    refusals.note(Refused::PrivateAddress, Some(&url(5)));
    assert_eq!(refusals.tunnel(&url(5)), Some(Refused::PrivateAddress));
}

#[tokio::test]
async fn only_policy_refusals_count_as_blocked_requests() {
    let (port, _) = recording_upstream();
    let proxy = public_proxy_to(port, Limits::default()).await;
    let reply = response_through(&proxy, "GET http://name.test/ HTTP/1.1\r\n\r\n", "ok").await;
    assert!(reply.ends_with("ok"), "{reply:?}");
    assert_eq!(proxy.refusals.blocked_requests(), 0);
    exchange(&proxy, REFUSED).await;
    exchange(&proxy, "GET /local HTTP/1.1\r\n\r\n").await;
    assert_eq!(proxy.refusals.blocked_requests(), 2);
    // The network failing is not the proxy's policy.
    let unreachable = public_proxy_to(0, Limits::default()).await;
    exchange(&unreachable, "CONNECT name.test:443 HTTP/1.1\r\n\r\n").await;
    let (port, _) = scripted_upstream(b"not HTTP at all\r\n\r\n".to_vec(), true);
    let garbled = public_proxy_to(port, Limits::default()).await;
    exchange(&garbled, "GET http://name.test/ HTTP/1.1\r\n\r\n").await;
    let failing = pooled(open(Arc::new(Unresolving(None))), &Pools::new()).await;
    exchange(&failing, "CONNECT name.test:443 HTTP/1.1\r\n\r\n").await;
    for proxy in [unreachable, garbled, failing] {
        assert_eq!(proxy.refusals.blocked_requests(), 0);
    }
}

#[tokio::test]
async fn requests_beyond_the_cap_are_refused_without_being_looked_up_or_dialed() {
    let (port, received) = recording_upstream();
    let network = DialingNetwork::new(&[FIRST], None, port);
    let limits = Limits {
        requests: 2,
        ..Limits::default()
    };
    let pools = Pools::new();
    let proxy = start_with(Reach::Public, open(network.clone()), limits, &pools, |l| l)
        .await
        .unwrap();
    // A forwarded request and a refused one both count.
    let reply = response_through(&proxy, "GET http://name.test/one HTTP/1.1\r\n\r\n", "ok").await;
    assert!(reply.ends_with("ok"), "{reply:?}");
    assert!(exchange(&proxy, REFUSED).await.starts_with("HTTP/1.1 403 "));
    for request in [
        "GET http://name.test/three HTTP/1.1\r\n\r\n",
        "CONNECT name.test:443 HTTP/1.1\r\n\r\n",
        REFUSED,
    ] {
        let response = exchange(&proxy, request).await;
        assert!(response.starts_with("HTTP/1.1 429 "), "{response:?}");
        assert!(response.ends_with("\r\n\r\nRequest limit"), "{response:?}");
    }
    assert_eq!(network.dialed.lock().unwrap().len(), 1);
    assert!(!text(&received).contains("/three"));
    assert_eq!(proxy.refusals.blocked_requests(), 4);
    let url = Url::parse("https://name.test/").unwrap();
    assert_eq!(proxy.refusals.tunnel(&url), Some(Refused::RequestLimit));
    // The cap is one render's: another proxy starts afresh.
    let next = limited(limits).await;
    assert!(exchange(&next, REFUSED).await.starts_with("HTTP/1.1 403 "));
}

/// The cap that applies to every render, counted without any traffic.
#[test]
fn production_renders_are_capped_at_a_thousand_requests() {
    assert_eq!(MAX_REQUESTS, 1000);
    assert_eq!(Limits::default().requests, MAX_REQUESTS);
    let refusals = Refusals::default();
    assert!((0..1000).all(|_| refusals.admit(MAX_REQUESTS)));
    assert!(!refusals.admit(MAX_REQUESTS));
    assert!(!refusals.admit(MAX_REQUESTS));
}
