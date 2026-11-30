//! Which addresses caller-supplied URLs may reach.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs},
    pin::Pin,
    sync::{Arc, LazyLock},
    time::Duration,
};

use ipnet::IpNet;
use tokio::{
    net::TcpStream,
    sync::{AcquireError, OwnedSemaphorePermit, Semaphore},
};

use reqwest::{
    Url,
    dns::{Addrs, Name, Resolve, Resolving},
};

pub const PRIVATE_ADDRESS: &str = "Blocked a local, private or block-listed address. \
    SCUTTLE_MCP_LOCAL_RENDER=1 lets render_js read pages on this machine.";

/// What the machine knows about names and its own network. Tests substitute it.
pub trait Network: Send + Sync + 'static {
    fn lookup(&self, host: &str) -> std::io::Result<Vec<IpAddr>>;
    /// `None` means the interfaces could not be read, so callers must block.
    fn interfaces(&self) -> Option<Vec<Interface>>;

    /// Opens a connection to an address that has already been checked.
    fn dial(&self, address: SocketAddr) -> Dial {
        Box::pin(TcpStream::connect(address))
    }
}

pub type Dial = Pin<Box<dyn Future<Output = std::io::Result<TcpStream>> + Send>>;

pub struct SystemNetwork;

impl Network for SystemNetwork {
    fn lookup(&self, host: &str) -> std::io::Result<Vec<IpAddr>> {
        Ok((host, 0)
            .to_socket_addrs()?
            .map(|found| found.ip())
            .collect())
    }

    fn interfaces(&self) -> Option<Vec<Interface>> {
        local_interfaces()
    }
}

pub fn system() -> Arc<dyn Network> {
    Arc::new(SystemNetwork)
}

/// What every caller-supplied address is judged against.
#[derive(Clone)]
pub struct Guard {
    pub network: Arc<dyn Network>,
    /// Addresses the user has refused, over and above the built-in rules.
    pub block: Arc<[IpNet]>,
}

impl Guard {
    /// Whether `ip` is listed in any form that reaches the same host: as written, as
    /// the IPv4 address it is mapped from, or as the one a well-known NAT64 gateway
    /// reaches for it. Other IPv4-carrying prefixes are left to the public-address rules,
    /// which do not catch every tunnel form, such as an ISATAP interface ID.
    pub fn blocked(&self, ip: IpAddr) -> bool {
        let canonical = ip.to_canonical();
        [Some(ip), Some(canonical), nat64_target(canonical)]
            .into_iter()
            .flatten()
            .any(|form| self.block.iter().any(|range| range.contains(&form)))
    }
}

/// The IPv4 address that a NAT64 gateway reaches for `64:ff9b::/96` (RFC 6052).
fn nat64_target(ip: IpAddr) -> Option<IpAddr> {
    let IpAddr::V6(ip) = ip else { return None };
    let [0x64, 0xff9b, 0, 0, 0, 0, high, low] = ip.segments() else {
        return None;
    };
    Some(Ipv4Addr::from((u32::from(high) << 16) | u32::from(low)).into())
}

pub fn is_public(ip: IpAddr) -> bool {
    if let Some(target) = nat64_target(ip) {
        return is_public(target);
    }
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, c, _] = ip.octets();
            !matches!(
                (a, b, c),
                (0 | 10 | 127 | 224..=255, _, _)
                    | (100, 64..=127, _)
                    | (169, 254, _)
                    | (172, 16..=31, _)
                    | (192, 0, 0 | 2)
                    | (192, 88, 99)
                    | (192, 168, _)
                    | (198, 18..=19, _)
                    | (198, 51, 100)
                    | (203, 0, 113)
            )
        }
        IpAddr::V6(ip) => {
            if let Some(mapped) = ip.to_ipv4_mapped() {
                return is_public(mapped.into());
            }
            let [a, b, ..] = ip.segments();
            // Only global unicast, minus IETF, documentation and 6to4 ranges.
            (a & 0xe000) == 0x2000
                && !(a == 0x2001 && (b < 0x0200 || b == 0x0db8))
                && a != 0x2002
                && !(a == 0x3fff && b < 0x1000)
        }
    }
}

/// An address on one of this machine's interfaces, with its netmask.
pub type Interface = (IpAddr, IpAddr);

/// Whether `ip` and `local` share the prefix given by `mask`. A missing or implausibly
/// wide mask matches only the interface address itself.
fn on_link(ip: IpAddr, (local, mask): Interface) -> bool {
    fn matches(ip: u128, local: u128, mask: u128, minimum: u32) -> bool {
        ip == local || (mask.count_ones() >= minimum && ip & mask == local & mask)
    }
    match (ip, local, mask) {
        (IpAddr::V4(ip), IpAddr::V4(local), IpAddr::V4(mask)) => matches(
            ip.to_bits().into(),
            local.to_bits().into(),
            mask.to_bits().into(),
            8,
        ),
        (IpAddr::V6(ip), IpAddr::V6(local), IpAddr::V6(mask)) => {
            matches(ip.to_bits(), local.to_bits(), mask.to_bits(), 16)
        }
        _ => false,
    }
}

/// A global address can still be this machine or a neighbour on its network.
pub fn is_reachable_target(ip: IpAddr, interfaces: &[Interface]) -> bool {
    let ip = ip.to_canonical();
    let translated = nat64_target(ip).unwrap_or(ip);
    is_public(ip)
        && !interfaces
            .iter()
            .any(|interface| on_link(ip, *interface) || on_link(translated, *interface))
}

/// Reads the current interfaces. `None` means callers must block.
fn local_interfaces() -> Option<Vec<Interface>> {
    let found = if_addrs::get_if_addrs().ok()?;
    Some(
        found
            .into_iter()
            .map(|interface| match interface.addr {
                if_addrs::IfAddr::V4(v4) => (v4.ip.into(), v4.netmask.into()),
                if_addrs::IfAddr::V6(v6) => (v6.ip.into(), v6.netmask.into()),
            })
            .collect(),
    )
}

/// Returns a DNS answer only if every record may be connected to. A name with any
/// local record belongs to this network, so its other records are refused too.
pub fn vet_answer(answer: Vec<SocketAddr>, interfaces: &[Interface]) -> Vec<SocketAddr> {
    let allowed = answer
        .iter()
        .all(|address| is_reachable_target(address.ip(), interfaces));
    if allowed { answer } else { Vec::new() }
}

/// Why a name cannot be connected to.
#[derive(Debug)]
pub enum Refusal {
    Private,
    Lookup(std::io::Error),
}

/// Resolves `host` and returns its addresses only if all may be connected to. Callers
/// must connect to these addresses, so a later DNS change cannot bypass the check.
pub async fn resolve_public(
    guard: Guard,
    host: String,
    port: u16,
    slots: &Slots,
) -> Result<Vec<SocketAddr>, Refusal> {
    resolve_within(guard, host, port, slots, LOOKUP_TIMEOUT).await
}

/// Lookups block a thread and cannot be stopped, so their number is bounded: this many
/// for direct fetches, and as many again for all renders together. reqwest's hickory
/// resolver is not used: it falls back to Google's DNS if it can't read the system's
/// settings, and it may not resolve every name that the system does.
const DIRECT_LOOKUPS: usize = 8;
const RENDER_LOOKUPS: usize = 8;
/// The most that one render's proxy runs at once, so that two renders fit.
const LOOKUPS_PER_RENDER: usize = 4;
const LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

/// The slots that lookups run in. Renders cannot use those of direct fetches.
pub struct Pools {
    direct: Arc<Semaphore>,
    render: Arc<Semaphore>,
    /// How often slots have been asked for, so that a test knows a request is queued.
    #[cfg(test)]
    requests: Arc<tokio::sync::watch::Sender<usize>>,
}

impl Pools {
    pub fn new() -> Self {
        Pools {
            direct: Arc::new(Semaphore::new(DIRECT_LOOKUPS)),
            render: Arc::new(Semaphore::new(RENDER_LOOKUPS)),
            #[cfg(test)]
            requests: Arc::default(),
        }
    }

    pub fn direct(&self) -> Slots {
        Slots {
            quota: None,
            pool: self.direct.clone(),
            #[cfg(test)]
            requests: self.requests.clone(),
        }
    }

    /// Slots for one render, with a quota of its own that its clones share.
    pub fn render(&self) -> Slots {
        Slots {
            quota: Some(Arc::new(Semaphore::new(LOOKUPS_PER_RENDER))),
            pool: self.render.clone(),
            #[cfg(test)]
            requests: self.requests.clone(),
        }
    }
}

/// The server's own pools.
pub fn pools() -> &'static Pools {
    static POOLS: LazyLock<Pools> = LazyLock::new(Pools::new);
    &POOLS
}

/// Where one caller's lookups run.
#[derive(Clone)]
pub struct Slots {
    quota: Option<Arc<Semaphore>>,
    pool: Arc<Semaphore>,
    #[cfg(test)]
    requests: Arc<tokio::sync::watch::Sender<usize>>,
}

impl Slots {
    /// Waits for a place in the quota, if there is one, and then in the pool, so that a
    /// render waiting for its own lookups takes nothing from other renders.
    async fn acquire(&self) -> Result<[Option<OwnedSemaphorePermit>; 2], AcquireError> {
        // Nothing is awaited between this and joining the first queue.
        #[cfg(test)]
        self.requests.send_modify(|count| *count += 1);
        let quota = match &self.quota {
            Some(quota) => Some(quota.clone().acquire_owned().await?),
            None => None,
        };
        Ok([quota, Some(self.pool.clone().acquire_owned().await?)])
    }
}

async fn resolve_within(
    guard: Guard,
    host: String,
    port: u16,
    slots: &Slots,
    limit: Duration,
) -> Result<Vec<SocketAddr>, Refusal> {
    let timed_out = || Refusal::Lookup(std::io::ErrorKind::TimedOut.into());
    let lookup = async {
        let held = slots.acquire().await.map_err(|_| timed_out())?;
        tokio::task::spawn_blocking(move || {
            // Held until the thread finishes, even if the caller has stopped waiting.
            let _held = held;
            let network = &guard.network;
            let answer: Vec<_> = network
                .lookup(&host)
                .map_err(Refusal::Lookup)?
                .into_iter()
                .map(|ip| SocketAddr::new(ip, port))
                .collect();
            // One listed record refuses the name, as one local record does.
            if answer.iter().any(|address| guard.blocked(address.ip())) {
                return Err(Refusal::Private);
            }
            let found_any = !answer.is_empty();
            let interfaces = network.interfaces().ok_or(Refusal::Private)?;
            let public = vet_answer(answer, &interfaces);
            if public.is_empty() && found_any {
                return Err(Refusal::Private);
            }
            Ok(public)
        })
        .await
        .map_err(|error| Refusal::Lookup(std::io::Error::other(error)))?
    };
    tokio::time::timeout(limit, lookup)
        .await
        .map_err(|_| timed_out())?
}

/// Rejects IP-literal hosts, which never reach the DNS resolver.
pub fn is_refused_literal(url: &Url, guard: &Guard) -> bool {
    url.host_str()
        .and_then(|host| host.trim_matches(['[', ']']).parse::<IpAddr>().ok())
        .is_some_and(|ip| refused_ip(ip, guard))
}

/// Whether an address that was given as such, not looked up, may not be connected to.
/// It is judged as a name with this one address would be.
pub fn refused_ip(ip: IpAddr, guard: &Guard) -> bool {
    guard.blocked(ip)
        || guard
            .network
            .interfaces()
            .is_none_or(|local| !is_reachable_target(ip, &local))
}

/// Filters the addresses the HTTP client connects to.
pub struct PublicResolver(pub Guard);

impl Resolve for PublicResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let guard = self.0.clone();
        Box::pin(async move {
            match resolve_public(guard, name.as_str().to_owned(), 0, &pools().direct()).await {
                Ok(addresses) => Ok(Box::new(addresses.into_iter()) as Addrs),
                Err(Refusal::Private) => Err(PRIVATE_ADDRESS.into()),
                Err(Refusal::Lookup(error)) => Err(error.into()),
            }
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::{
        Condvar, Mutex,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::{sync::watch, task::JoinSet};

    /// A resolver that takes `delay` to answer and counts the lookups it has begun.
    struct Slow {
        delay: Duration,
        started: AtomicUsize,
    }

    impl Network for Slow {
        fn lookup(&self, _: &str) -> std::io::Result<Vec<IpAddr>> {
            self.started.fetch_add(1, Ordering::SeqCst);
            std::thread::sleep(self.delay);
            Ok(vec!["8.8.8.8".parse().unwrap()])
        }

        fn interfaces(&self) -> Option<Vec<Interface>> {
            Some(Vec::new())
        }
    }

    fn unlisted(network: Arc<Slow>) -> Guard {
        Guard {
            network,
            block: Arc::new([]),
        }
    }

    fn slow(milliseconds: u64) -> Arc<Slow> {
        Arc::new(Slow {
            delay: Duration::from_millis(milliseconds),
            started: AtomicUsize::new(0),
        })
    }

    impl Pools {
        /// Waits until slots have been asked for `count` times. On a single-threaded
        /// runtime, each of those requests then has its slots or is queued for them.
        pub(crate) async fn wait_for_requests(&self, count: usize) {
            let mut requests = self.requests.subscribe();
            let reached = requests.wait_for(|asked| *asked >= count);
            let waited = tokio::time::timeout(PATIENCE, reached).await;
            assert!(waited.is_ok(), "fewer than {count} requests for slots");
        }

        pub(crate) fn free_render_slots(&self) -> usize {
            self.render.available_permits()
        }
    }

    fn only(count: usize) -> Slots {
        Slots {
            quota: None,
            pool: Arc::new(Semaphore::new(count)),
            requests: Arc::default(),
        }
    }

    #[tokio::test]
    async fn a_slow_lookup_is_given_up_on() {
        let slots = only(1);
        let started = std::time::Instant::now();
        let limit = Duration::from_millis(200);
        let result = resolve_within(unlisted(slow(1500)), "a.test".into(), 80, &slots, limit).await;
        assert!(matches!(result, Err(Refusal::Lookup(_))), "{result:?}");
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test]
    async fn an_abandoned_lookup_keeps_its_slot_until_its_thread_ends() {
        let network = slow(800);
        let slots = only(1);
        let limit = Duration::from_millis(100);
        for name in ["a.test", "b.test", "c.test"] {
            let guard = unlisted(network.clone());
            let result = resolve_within(guard, name.into(), 80, &slots, limit).await;
            assert!(result.is_err());
        }
        // Later lookups must not start while the first still occupies the only slot.
        assert_eq!(network.started.load(Ordering::SeqCst), 1);
    }

    /// Fails a test that would otherwise hang. No test depends on how long a step takes
    /// within it, and it is shorter than the server's own lookup limit.
    pub(crate) const PATIENCE: Duration = Duration::from_secs(5);
    /// A lookup limit that no test reaches.
    const NEVER: Duration = Duration::from_secs(600);
    pub(crate) const PUBLIC: &str = "93.184.216.34";

    /// A resolver in which a name starting `slow` is not answered until released.
    pub(crate) struct Gated {
        /// The names whose lookups have begun.
        started: watch::Sender<Vec<String>>,
        released: (Mutex<bool>, Condvar),
        pub(crate) dialed: Mutex<Vec<SocketAddr>>,
        /// A loopback port that every dial reaches.
        upstream: u16,
    }

    impl Gated {
        /// The second value releases every lookup when dropped, also if a test fails,
        /// as the runtime does not stop while a lookup thread is blocked.
        pub(crate) fn new(upstream: u16) -> (Arc<Self>, Release) {
            let network = Arc::new(Gated {
                started: watch::Sender::new(Vec::new()),
                released: (Mutex::new(false), Condvar::new()),
                dialed: Mutex::new(Vec::new()),
                upstream,
            });
            (network.clone(), Release(network))
        }

        pub(crate) fn started(&self) -> Vec<String> {
            self.started.borrow().clone()
        }

        pub(crate) async fn wait_for_starts(&self, count: usize) {
            let mut started = self.started.subscribe();
            let reached = started.wait_for(|names| names.len() >= count);
            let waited = tokio::time::timeout(PATIENCE, reached).await;
            assert!(waited.is_ok(), "{count} not started: {:?}", self.started());
        }
    }

    pub(crate) struct Release(Arc<Gated>);

    impl Drop for Release {
        fn drop(&mut self) {
            let (released, changed) = &self.0.released;
            *released.lock().unwrap() = true;
            changed.notify_all();
        }
    }

    impl Network for Gated {
        fn lookup(&self, host: &str) -> std::io::Result<Vec<IpAddr>> {
            self.started
                .send_modify(|names| names.push(host.to_owned()));
            if host.starts_with("slow") {
                let (released, changed) = &self.released;
                let held = released.lock().unwrap();
                drop(changed.wait_while(held, |released| !*released).unwrap());
            }
            let address = host.parse().unwrap_or_else(|_| PUBLIC.parse().unwrap());
            Ok(vec![address])
        }

        fn interfaces(&self) -> Option<Vec<Interface>> {
            Some(Vec::new())
        }

        fn dial(&self, address: SocketAddr) -> Dial {
            self.dialed.lock().unwrap().push(address);
            Box::pin(TcpStream::connect(("127.0.0.1", self.upstream)))
        }
    }

    fn guard(network: &Arc<Gated>) -> Guard {
        Guard {
            network: network.clone(),
            block: Arc::new([]),
        }
    }

    async fn resolve(
        network: &Arc<Gated>,
        name: &str,
        slots: &Slots,
        limit: Duration,
    ) -> Result<Vec<SocketAddr>, Refusal> {
        resolve_within(guard(network), name.into(), 80, slots, limit).await
    }

    /// Asks for `count` slow names at once, and returns after each request has had its
    /// turn to take its slots. The requests stay waiting until the set is dropped.
    async fn ask(network: &Arc<Gated>, slots: &Slots, count: usize) -> JoinSet<()> {
        let mut requests = JoinSet::new();
        for number in 0..count {
            let (network, slots) = (network.clone(), slots.clone());
            requests.spawn(async move {
                let name = format!("slow-{number}.test");
                let _ = resolve(&network, &name, &slots, NEVER).await;
            });
        }
        // On this single-threaded runtime, every spawned task runs before this does.
        tokio::task::yield_now().await;
        requests
    }

    async fn answers_at_once(network: &Arc<Gated>, slots: &Slots) {
        let lookup = resolve(network, "free.test", slots, NEVER);
        let answer = tokio::time::timeout(PATIENCE, lookup).await;
        assert!(matches!(answer, Ok(Ok(_))), "{answer:?}");
    }

    /// Uses the server's own pool. Alone in its process, as `cargo nextest` runs it, a
    /// slot missing from that pool can only be this lookup's.
    #[tokio::test]
    async fn direct_fetches_use_the_servers_direct_pool() {
        let (network, _release) = Gated::new(0);
        let resolver = PublicResolver(guard(&network));
        let _lookup = tokio::spawn(resolver.resolve("slow.test".parse().unwrap()));
        network.wait_for_starts(1).await;
        assert!(pools().direct.available_permits() < DIRECT_LOOKUPS);
    }

    #[tokio::test]
    async fn render_lookups_cannot_take_direct_slots() {
        let (network, _release) = Gated::new(0);
        let pools = Pools::new();
        // More renders than run at once, as ended renders leave lookups behind.
        let mut waiting = Vec::new();
        for _ in 0..4 {
            waiting.push(ask(&network, &pools.render(), 8).await);
        }
        answers_at_once(&network, &pools.direct()).await;
    }

    #[tokio::test]
    async fn one_render_holds_at_most_four_lookups() {
        let (network, _release) = Gated::new(0);
        let pools = Pools::new();
        let render = pools.render();
        // Each connection of a proxy has a clone of its slots.
        let _first = ask(&network, &render.clone(), 10).await;
        network.wait_for_starts(4).await;
        let other = pools.render();
        let _second = ask(&network, &other, 3).await;
        network.wait_for_starts(7).await;
        answers_at_once(&network, &other).await;
        assert_eq!(network.started().len(), 8, "{:?}", network.started());
    }

    #[tokio::test]
    async fn a_render_still_counts_the_lookups_it_gave_up_on() {
        let (network, _release) = Gated::new(0);
        let render = Pools::new().render();
        let limit = Duration::from_millis(100);
        for number in 0..6 {
            let result = resolve(&network, &format!("slow-{number}.test"), &render, limit).await;
            assert!(matches!(result, Err(Refusal::Lookup(_))), "{result:?}");
        }
        network.wait_for_starts(4).await;
        let mut waiting = ask(&network, &render, 1).await;
        assert!(waiting.try_join_next().is_none());
        assert_eq!(
            render.pool.available_permits(),
            RENDER_LOOKUPS - LOOKUPS_PER_RENDER
        );
    }

    #[tokio::test]
    async fn abandoned_lookups_still_count() {
        let (network, release) = Gated::new(0);
        let pools = Pools::new();
        let limit = Duration::from_millis(100);
        let ended = [pools.render(), pools.render()];
        for render in &ended {
            for number in 0..4 {
                let result = resolve(&network, &format!("slow-{number}.test"), render, limit).await;
                assert!(matches!(result, Err(Refusal::Lookup(_))), "{result:?}");
            }
        }
        drop(ended);
        network.wait_for_starts(8).await;
        // A later render gets none of the slots that the ended ones still hold.
        let later = pools.render();
        let result = resolve(&network, "free.test", &later, limit).await;
        assert!(matches!(result, Err(Refusal::Lookup(_))), "{result:?}");
        assert_eq!(network.started().len(), 8, "{:?}", network.started());
        // Direct lookups have 8 of their own, and no more.
        let _direct = ask(&network, &pools.direct(), 10).await;
        network.wait_for_starts(16).await;
        for slots in [pools.direct(), pools.render()] {
            let result = resolve(&network, "free.test", &slots, limit).await;
            assert!(matches!(result, Err(Refusal::Lookup(_))), "{result:?}");
        }
        assert_eq!(network.started().len(), 16, "{:?}", network.started());
        // The slots come back when the threads end.
        drop(release);
        answers_at_once(&network, &pools.render()).await;
        answers_at_once(&network, &pools.direct()).await;
    }
}
