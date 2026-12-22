//! The route to the client, looked up on a thread of its own. The lookup
//! (GetBestInterfaceEx, GetIfEntry2Ex, more on a virtual adapter, and the
//! interface's MTU) took the encode thread before an AMF submit and the paced
//! sender between frames; they now read the watcher's latest answer.
use butterpollo_win_io::net::Link;
use std::{
    net::{IpAddr, SocketAddr},
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

/// How often the route is looked up again, as the stream threads did.
const INTERVAL: Duration = Duration::from_secs(2);
/// A lookup slower than this is reported: the route it answers is stale.
const SLOW_LOOKUP: Duration = Duration::from_secs(2);
/// Client addresses followed at once: while a client roams, the paced sender
/// still sends the old address's frames as the encoder meets the new one.
const ROUTES: usize = 2;

/// A looked-up link and, when asked for, the MTU of this PC's interface on it.
type Lookup = (Link, Option<u32>);
/// The route lookup; the bool asks for the interface MTU too, which only the
/// watcher does, so a stream thread's first route costs no extra syscall.
type Query = dyn Fn(SocketAddr, bool) -> Lookup + Send + Sync;

/// How the stream reaches the client, for the send policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RouteScope {
    /// On this PC's LAN, routed directly.
    Lan,
    /// Off this PC's network without a tunnel (a forwarded-port client).
    Wan,
    /// Through an internet play tunnel, whose outer path is the WAN.
    Tunnelled,
}

impl RouteScope {
    /// The scope of `peer`. A tunnel reaches the host's services from a loopback
    /// address (or, in shared-address mode, an address that looks local), so it is
    /// asked before the address alone can say where the stream really goes.
    pub(crate) fn of(peer: IpAddr) -> Self {
        if crate::network::tunnelled_ip(peer) {
            Self::Tunnelled
        } else if crate::network::local_network(peer) {
            Self::Lan
        } else {
            Self::Wan
        }
    }

    /// Whether the traffic leaves this PC for the internet.
    pub(crate) fn is_wan(self) -> bool {
        !matches!(self, Self::Lan)
    }

    /// Whether an internet play tunnel carries it.
    pub(crate) fn tunnelled(self) -> bool {
        matches!(self, Self::Tunnelled)
    }
}

/// The outer path of a tunnelled peer: the address whose OS route carries the tunnel,
/// and the revision of the rendezvous snapshot it came from. Production asks internet
/// play's read-mostly route snapshot ([`crate::internet_play`]), never
/// `HostService::status()`; tests stand in.
trait Outer: Send + Sync {
    fn endpoint(&self, inner: IpAddr) -> Option<SocketAddr>;
    fn revision(&self) -> u64;
}

/// Internet play's live tunnel snapshot.
struct HostOuter;

impl Outer for HostOuter {
    fn endpoint(&self, inner: IpAddr) -> Option<SocketAddr> {
        crate::internet_play::peer_outer_endpoint(inner)
    }

    fn revision(&self) -> u64 {
        crate::internet_play::outer_route_revision()
    }
}

/// Shares one outer snapshot between the watch and the test that moves it through
/// connect, roam and disconnect.
impl<T: Outer + ?Sized> Outer for Arc<T> {
    fn endpoint(&self, inner: IpAddr) -> Option<SocketAddr> {
        (**self).endpoint(inner)
    }

    fn revision(&self) -> u64 {
        (**self).revision()
    }
}

/// One per stream, shared by its encode loop and video senders.
pub struct LinkWatch {
    inner: Arc<Inner>,
}

struct Inner {
    state: Mutex<State>,
    changed: Condvar,
    query: Box<Query>,
    outer: Box<dyn Outer>,
    interval: Duration,
    /// The longest lookup since the timings log last read it, in microseconds.
    slowest: AtomicU64,
}

#[derive(Clone, Copy)]
struct Route {
    /// The address the stream sends to: the client itself, or a tunnel's inner loopback.
    peer: SocketAddr,
    scope: RouteScope,
    /// For a tunnelled peer, the connected tunnel's outer address: the route that
    /// carries its packets is this PC's path to the internet, not to its own loopback.
    outer: Option<SocketAddr>,
    link: Link,
    /// The MTU of this PC's interface on the route; None when unknown.
    mtu: Option<u32>,
    /// When the lookup was made.
    at: Instant,
    /// When a stream thread last asked for it.
    used: Instant,
    /// The outer path changed (the tunnel connected, roamed or went away) after this
    /// lookup: the cached link and MTU are of a path the stream has left.
    dirty: bool,
}

impl Route {
    /// The address whose OS route the lookup asks about: the outer path of a tunnel.
    fn query(&self) -> SocketAddr {
        self.outer.unwrap_or(self.peer)
    }
}

/// What a lookup resolved under the state lock: the outer-route revision and
/// endpoint whose OS route carries the peer. Used to reject an answer that a
/// concurrent tunnel roam made obsolete while the OS lookup ran.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Target {
    revision: u64,
    scope: RouteScope,
    outer: Option<SocketAddr>,
    query: SocketAddr,
}

#[derive(Default)]
struct State {
    /// The latest lookups, for the client addresses the stream sent to last.
    routes: Vec<Route>,
    watching: bool,
    /// The watcher thread could not start; told once.
    spawn_failed: bool,
    /// A stale route was reported; reset by a fresh lookup.
    stale_warned: bool,
    stopped: bool,
    /// The outer-route revision the cached tunnel addresses were resolved at.
    revision: u64,
}

impl State {
    /// Re-resolves the cached tunnel routes when the rendezvous's outer routes advanced:
    /// a tunnel connected, roamed to another outer address or family, or went away behind
    /// an unchanged inner address. Returns the current revision.
    fn sync(&mut self, outer: &dyn Outer) -> u64 {
        let revision = outer.revision();
        if self.revision == revision {
            return revision;
        }
        self.revision = revision;
        for route in &mut self.routes {
            route.scope = RouteScope::of(route.peer.ip());
            let resolved = if route.scope.tunnelled() {
                outer.endpoint(route.peer.ip())
            } else {
                None
            };
            if resolved != route.outer {
                route.outer = resolved;
                route.dirty = true;
            }
        }
        revision
    }

    /// A lookup made for `peer`; one for an address (or an outer path) the stream has
    /// left is stale and dropped.
    #[cfg(test)]
    fn publish(
        &mut self,
        peer: SocketAddr,
        query: SocketAddr,
        link: Link,
        mtu: Option<u32>,
        at: Instant,
    ) -> bool {
        self.publish_revision(peer, query, self.revision, link, mtu, at)
    }

    /// [`Self::publish`] for a watcher job that captured `revision` and `query`:
    /// only a job still at the current revision and target may publish or clear
    /// the route's `dirty` flag.
    fn publish_revision(
        &mut self,
        peer: SocketAddr,
        query: SocketAddr,
        revision: u64,
        link: Link,
        mtu: Option<u32>,
        at: Instant,
    ) -> bool {
        if revision != self.revision {
            return false;
        }
        let Some(route) = self.routes.iter_mut().find(|r| r.peer.ip() == peer.ip()) else {
            return false;
        };
        // A tunnel's route is keyed on its outer path while connected, so a lookup that
        // answered the path it has since left is stale; otherwise the client's address
        // keys it. A replaced route's current target also differs from the job's.
        if query != route.query() {
            return false;
        }
        route.link = link;
        route.mtu = mtu;
        route.at = at;
        route.dirty = false;
        self.stale_warned = false;
        true
    }

    /// A route a stream thread looked up itself, replacing the one used least
    /// recently once [`ROUTES`] are followed.
    fn insert(
        &mut self,
        peer: SocketAddr,
        target: Target,
        dirty: bool,
        lookup: Lookup,
        now: Instant,
    ) {
        self.routes.retain(|r| r.peer.ip() != peer.ip());
        if self.routes.len() >= ROUTES
            && let Some(oldest) = (0..self.routes.len()).min_by_key(|&i| self.routes[i].used)
        {
            self.routes.remove(oldest);
        }
        self.routes.push(Route {
            peer,
            scope: target.scope,
            outer: target.outer,
            link: lookup.0,
            mtu: lookup.1,
            at: now,
            used: now,
            dirty,
        });
    }

    /// Marks the cached route for `peer` dirty if its live scope or outer
    /// endpoint diverged (for example after a shared-address tunnel registration
    /// is removed without advancing the rendezvous revision).
    fn validate_target(&mut self, peer: SocketAddr, target: Target) {
        if let Some(route) = self.routes.iter_mut().find(|r| r.peer.ip() == peer.ip())
            && (route.scope != target.scope || route.outer != target.outer)
        {
            route.scope = target.scope;
            route.outer = target.outer;
            route.dirty = true;
        }
    }

    /// The published route to `peer`, while it is still current: the
    /// watcher keeps it so, or without one, the interval bounds its age.
    fn current(&mut self, peer: SocketAddr, interval: Duration, now: Instant) -> Option<Lookup> {
        let watching = self.watching;
        let route = self.routes.iter_mut().find(|r| r.peer.ip() == peer.ip())?;
        if route.dirty {
            return None;
        }
        let age = now.saturating_duration_since(route.at);
        if !watching && age >= interval {
            return None;
        }
        route.used = now;
        route.peer = peer;
        let route = (route.link, route.mtu);
        if watching
            && age >= interval + SLOW_LOOKUP
            && !std::mem::replace(&mut self.stale_warned, true)
        {
            tracing::warn!(
                age_ms = age.as_millis() as u64,
                "the route to the client was not looked up again in time; pacing keeps the last known link"
            );
        }
        Some(route)
    }
}

impl Default for LinkWatch {
    fn default() -> Self {
        Self::with_outer(
            |peer, with_mtu| {
                (
                    butterpollo_win_io::net::routed_link(peer),
                    if with_mtu {
                        butterpollo_win_io::net::routed_mtu(peer)
                    } else {
                        None
                    },
                )
            },
            Box::new(HostOuter),
            INTERVAL,
        )
    }
}

impl LinkWatch {
    fn with_outer(
        query: impl Fn(SocketAddr, bool) -> Lookup + Send + Sync + 'static,
        outer: Box<dyn Outer>,
        interval: Duration,
    ) -> Self {
        Self {
            inner: Arc::new(Inner {
                state: Mutex::default(),
                changed: Condvar::new(),
                query: Box::new(query),
                outer,
                interval,
                slowest: AtomicU64::new(0),
            }),
        }
    }

    /// The route to `peer`. A new client address is looked up here, once:
    /// its first frame needs the route, as before. The watcher follows it
    /// from then on.
    pub(crate) fn get(&self, peer: SocketAddr) -> Link {
        const LOOKUP_ATTEMPTS: usize = 3;
        let mut last_link = Link::default();
        for _ in 0..LOOKUP_ATTEMPTS {
            let target = {
                let mut state = self.inner.state.lock().unwrap();
                let target = self.inner.target(&mut state, peer);
                state.validate_target(peer, target);
                if let Some((link, _)) = state.current(peer, self.inner.interval, Instant::now()) {
                    return link;
                }
                target
            };
            let (link, _) = self.inner.lookup(target.query, false);
            last_link = link;
            let mut state = self.inner.state.lock().unwrap();
            let current = self.inner.target(&mut state, peer);
            state.validate_target(peer, current);
            // A tunnel that changed while this lookup ran leaves the route dirty, so the
            // next frame resolves and routes the outer path that now carries the stream.
            // Never insert the stale answer under the new revision: it would keep the old
            // outer target and a later watcher pass could clear its dirty flag.
            if current.revision == target.revision
                && current.scope == target.scope
                && current.outer == target.outer
            {
                // The MTU is no part of this synchronous lookup; the watcher fills it.
                state.insert(peer, current, false, (link, None), Instant::now());
                self.spawn_watcher(&mut state);
                return link;
            }
            // Another thread may have published the new target while this lookup ran.
            if let Some((link, _)) = state.current(peer, self.inner.interval, Instant::now()) {
                return link;
            }
        }
        // Continuous churn spent the bounded retries: leave a dirty route for the new
        // target so the watcher re-resolves it rather than restoring the stale answer.
        let mut state = self.inner.state.lock().unwrap();
        let current = self.inner.target(&mut state, peer);
        state.validate_target(peer, current);
        if let Some((link, _)) = state.current(peer, self.inner.interval, Instant::now()) {
            self.spawn_watcher(&mut state);
            return link;
        }
        state.insert(peer, current, true, (last_link, None), Instant::now());
        self.spawn_watcher(&mut state);
        last_link
    }

    fn spawn_watcher(&self, state: &mut State) {
        if state.watching || state.spawn_failed || state.stopped {
            return;
        }
        let inner = self.inner.clone();
        // Detached: a lookup stuck in the network stack must not hold up
        // the stream's teardown; the thread ends after that lookup.
        match thread::Builder::new()
            .name("link-watch".into())
            .spawn(move || inner.watch())
        {
            Ok(_) => state.watching = true,
            Err(error) => {
                // Without the thread, this lookup runs here every interval.
                state.spawn_failed = true;
                tracing::warn!(%error, "the route watcher did not start; the stream threads look the route up themselves");
            }
        }
    }

    /// The MTU cached with the route to `peer`, as this PC's interface on it
    /// reported it. A stream thread reads this instead of asking the network
    /// stack; None while the address has not been routed, has no answer, or the
    /// tunnel moved the route to another outer path.
    pub(crate) fn mtu(&self, peer: SocketAddr) -> Option<u32> {
        let mut state = self.inner.state.lock().unwrap();
        let target = self.inner.target(&mut state, peer);
        state.validate_target(peer, target);
        state
            .routes
            .iter()
            .find(|r| r.peer.ip() == peer.ip() && !r.dirty)
            .and_then(|r| r.mtu)
    }

    /// The longest lookup since the last call, for the timings log.
    pub(crate) fn take_slowest(&self) -> Duration {
        Duration::from_micros(self.inner.slowest.swap(0, Ordering::Relaxed))
    }
}

impl Inner {
    /// Resolves the lookup target for `peer` with the state lock held. Direct
    /// (non-tunnelled) peers never query internet play's outer snapshot, so the
    /// ordinary LAN send path stays off the rendezvous service lock.
    fn target(&self, state: &mut State, peer: SocketAddr) -> Target {
        let scope = RouteScope::of(peer.ip());
        if !scope.tunnelled() {
            return Target {
                revision: state.revision,
                scope,
                outer: None,
                query: peer,
            };
        }
        let revision = state.sync(&*self.outer);
        let outer = self.outer.endpoint(peer.ip());
        Target {
            revision,
            scope,
            outer,
            query: outer.unwrap_or(peer),
        }
    }

    fn lookup(&self, peer: SocketAddr, with_mtu: bool) -> Lookup {
        let started = Instant::now();
        let route = (self.query)(peer, with_mtu);
        let took = started.elapsed();
        self.slowest.fetch_max(
            took.as_micros().min(u128::from(u64::MAX)) as u64,
            Ordering::Relaxed,
        );
        if took >= SLOW_LOOKUP {
            tracing::warn!(
                took_ms = took.as_millis() as u64,
                "looking up the route to the client took long; the network stack was slow to answer"
            );
        }
        route
    }

    fn watch(&self) {
        let mut state = self.state.lock().unwrap();
        loop {
            state = self
                .changed
                .wait_timeout_while(state, self.interval, |state| !state.stopped)
                .unwrap()
                .0;
            if state.stopped {
                return;
            }
            // Direct LAN routes need no rendezvous snapshot: never take the
            // service lock for a stream with no tunnelled routes.
            let has_tunnel = state.routes.iter().any(|route| route.scope.tunnelled());
            let revision = if has_tunnel {
                state.sync(&*self.outer)
            } else {
                state.revision
            };
            let jobs: Vec<(SocketAddr, SocketAddr, u64)> = state
                .routes
                .iter()
                .map(|route| (route.peer, route.query(), revision))
                .collect();
            drop(state);
            let links: Vec<(SocketAddr, SocketAddr, u64, Lookup, Instant)> = jobs
                .into_iter()
                .map(|(peer, query, revision)| {
                    (
                        peer,
                        query,
                        revision,
                        self.lookup(query, true),
                        Instant::now(),
                    )
                })
                .collect();
            state = self.state.lock().unwrap();
            let has_tunnel = state.routes.iter().any(|route| route.scope.tunnelled());
            if has_tunnel {
                state.sync(&*self.outer);
            }
            for (peer, query, revision, (link, mtu), at) in links {
                state.publish_revision(peer, query, revision, link, mtu, at);
            }
        }
    }
}

impl Drop for LinkWatch {
    fn drop(&mut self) {
        self.inner.state.lock().unwrap().stopped = true;
        self.inner.changed.notify_all();
    }
}

/// The time a frame's remaining checks took on the encode thread.
#[derive(Default)]
pub(crate) struct CheckTimes {
    total: Duration,
    max: Duration,
    frames: u32,
}

impl CheckTimes {
    pub(crate) fn record(&mut self, took: Duration) {
        self.total += took;
        self.max = self.max.max(took);
        self.frames += 1;
    }

    /// Mean/max ms since the last call.
    pub(crate) fn take(&mut self) -> String {
        let taken = std::mem::take(self);
        let ms = |d: Duration| d.as_secs_f64() * 1000.;
        format!(
            "{:.3}/{:.3}",
            ms(taken.total) / f64::from(taken.frames.max(1)),
            ms(taken.max)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn check_times_report_mean_and_max_once() {
        let mut checks = CheckTimes::default();
        assert_eq!(checks.take(), "0.000/0.000");
        checks.record(Duration::from_micros(100));
        checks.record(Duration::from_micros(300));
        assert_eq!(checks.take(), "0.200/0.300");
        assert_eq!(checks.take(), "0.000/0.000");
    }

    /// A stream with no internet play tunnel: every peer is routed at its own address.
    struct NoOuter;

    impl Outer for NoOuter {
        fn endpoint(&self, _inner: IpAddr) -> Option<SocketAddr> {
            None
        }

        fn revision(&self) -> u64 {
            0
        }
    }

    /// A stand-in rendezvous snapshot: one tunnel whose outer endpoint and revision
    /// the test moves through connect, roam and disconnect.
    #[derive(Default)]
    struct FakeOuter {
        inner: Mutex<Option<IpAddr>>,
        outer: Mutex<Option<SocketAddr>>,
        revision: AtomicU64,
    }

    impl FakeOuter {
        fn set(&self, inner: IpAddr, outer: Option<&str>) {
            *self.inner.lock().unwrap() = Some(inner.to_canonical());
            *self.outer.lock().unwrap() = outer.map(|outer| outer.parse().unwrap());
            self.revision.fetch_add(1, Ordering::AcqRel);
        }
    }

    impl Outer for FakeOuter {
        fn endpoint(&self, inner: IpAddr) -> Option<SocketAddr> {
            if *self.inner.lock().unwrap() != Some(inner.to_canonical()) {
                return None;
            }
            *self.outer.lock().unwrap()
        }

        fn revision(&self) -> u64 {
            self.revision.load(Ordering::Acquire)
        }
    }

    struct Fake {
        lookups: AtomicUsize,
        mtu_lookups: AtomicUsize,
        bps: AtomicU64,
        mtu: AtomicU64,
        /// Every address a lookup asked the network stack about.
        queried: Mutex<Vec<SocketAddr>>,
    }

    impl Fake {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                lookups: AtomicUsize::new(0),
                mtu_lookups: AtomicUsize::new(0),
                bps: AtomicU64::new(1_000_000_000),
                mtu: AtomicU64::new(9000),
                queried: Mutex::new(Vec::new()),
            })
        }
    }

    fn query(fake: &Arc<Fake>) -> impl Fn(SocketAddr, bool) -> Lookup + Send + Sync + 'static {
        let query = fake.clone();
        move |peer: SocketAddr, with_mtu: bool| {
            query.lookups.fetch_add(1, Ordering::SeqCst);
            query.queried.lock().unwrap().push(peer);
            let mtu = with_mtu.then(|| {
                query.mtu_lookups.fetch_add(1, Ordering::SeqCst);
                query.mtu.load(Ordering::SeqCst) as u32
            });
            (
                Link {
                    bps: query.bps.load(Ordering::SeqCst),
                    wireless: false,
                    interface: u64::from(peer.port()),
                },
                mtu,
            )
        }
    }

    fn watch(interval: Duration) -> (LinkWatch, Arc<Fake>) {
        let fake = Fake::new();
        let watch = LinkWatch::with_outer(query(&fake), Box::new(NoOuter), interval);
        (watch, fake)
    }

    fn tunnel_watch(interval: Duration) -> (LinkWatch, Arc<Fake>, Arc<FakeOuter>) {
        let fake = Fake::new();
        let outer = Arc::new(FakeOuter::default());
        let watch = LinkWatch::with_outer(query(&fake), Box::new(outer.clone()), interval);
        (watch, fake, outer)
    }

    fn peer(address: &str) -> SocketAddr {
        address.parse().unwrap()
    }

    fn eventually(mut done: impl FnMut() -> bool) -> bool {
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            if done() {
                return true;
            }
            thread::sleep(Duration::from_millis(5));
        }
        false
    }

    #[test]
    fn hot_path_reads_the_published_route_without_a_lookup() {
        let (watch, fake) = watch(Duration::from_secs(3600));
        let client = peer("192.168.4.20:47998");
        assert_eq!(watch.get(client).bps, 1_000_000_000);
        assert_eq!(fake.lookups.load(Ordering::SeqCst), 1);
        fake.bps.store(100_000_000, Ordering::SeqCst);
        for _ in 0..1000 {
            assert_eq!(watch.get(client).bps, 1_000_000_000);
        }
        // Another port on the same address takes the same route.
        watch.get(peer("192.168.4.20:50000"));
        assert_eq!(fake.lookups.load(Ordering::SeqCst), 1);
    }

    /// A synchronous route lookup does not ask for the MTU, so the encode and
    /// sender threads pay no extra syscall; the watcher adds it later.
    #[test]
    fn a_synchronous_route_leaves_its_mtu_to_the_watcher() {
        let (watch, fake) = watch(Duration::from_secs(3600));
        let client = peer("192.168.4.20:47998");
        assert_eq!(watch.mtu(client), None);
        watch.get(client);
        for _ in 0..1000 {
            assert_eq!(watch.mtu(client), None);
        }
        assert_eq!(fake.lookups.load(Ordering::SeqCst), 1);
        assert_eq!(fake.mtu_lookups.load(Ordering::SeqCst), 0);
    }

    #[test]
    fn the_watcher_publishes_a_changed_link() {
        let (watch, fake) = watch(Duration::from_millis(10));
        let client = peer("192.168.4.20:47998");
        watch.get(client);
        assert!(eventually(|| watch.mtu(client) == Some(9000)));
        fake.bps.store(100_000_000, Ordering::SeqCst);
        assert!(eventually(|| watch.get(client).bps == 100_000_000));
        fake.mtu.store(1500, Ordering::SeqCst);
        assert!(eventually(|| watch.mtu(client) == Some(1500)));
        assert!(fake.lookups.load(Ordering::SeqCst) >= 2);
        assert!(fake.mtu_lookups.load(Ordering::SeqCst) >= 2);
    }

    #[test]
    fn a_roamed_client_is_routed_at_once() {
        let (watch, fake) = watch(Duration::from_secs(3600));
        watch.get(peer("192.168.4.20:47998"));
        fake.bps.store(300_000_000, Ordering::SeqCst);
        let roamed = peer("[2001:db8::7]:47998");
        assert_eq!(watch.get(roamed).bps, 300_000_000);
        assert_eq!(fake.lookups.load(Ordering::SeqCst), 2);
    }

    /// A tunnelled peer's OS route is the path to the tunnel's outer address, not the
    /// loopback the host's services see; the loopback is never looked up.
    #[test]
    fn a_tunnelled_peer_routes_its_outer_endpoint() {
        let (watch, fake, outer) = tunnel_watch(Duration::from_secs(3600));
        let inner = peer("127.77.10.20:47998");
        assert_eq!(RouteScope::of(inner.ip()), RouteScope::Tunnelled);
        outer.set(inner.ip(), Some("198.51.100.2:50000"));
        assert_eq!(watch.get(inner).bps, 1_000_000_000);
        assert_eq!(
            *fake.queried.lock().unwrap(),
            vec![peer("198.51.100.2:50000")]
        );
        for _ in 0..1000 {
            watch.get(inner);
        }
        assert_eq!(fake.lookups.load(Ordering::SeqCst), 1);
    }

    /// A synchronous lookup for outer endpoint A that returns after the tunnel
    /// roamed to B must not overwrite the new route or leave it dirty for A.
    #[test]
    fn a_concurrent_roam_during_a_sync_lookup_keeps_the_new_outer_route() {
        #[derive(Default)]
        struct Gate {
            blocked: bool,
            released: bool,
            queried: Vec<SocketAddr>,
        }

        let barrier = Arc::new((Mutex::new(Gate::default()), Condvar::new()));
        let inner = peer("127.77.10.20:47998");
        let old_outer = peer("198.51.100.2:50000");
        let new_outer = peer("[2001:db8::1]:50000");
        let outer = Arc::new(FakeOuter::default());
        outer.set(inner.ip(), Some(&old_outer.to_string()));
        let query_barrier = barrier.clone();
        let watch = LinkWatch::with_outer(
            move |address, _| {
                let mut gate = query_barrier.0.lock().unwrap();
                gate.queried.push(address);
                if address == old_outer && !gate.blocked {
                    gate.blocked = true;
                    query_barrier.1.notify_all();
                    while !gate.released {
                        gate = query_barrier.1.wait(gate).unwrap();
                    }
                }
                drop(gate);
                (
                    Link {
                        bps: if address == old_outer { 111 } else { 222 },
                        wireless: false,
                        interface: 0,
                    },
                    None,
                )
            },
            Box::new(outer.clone()),
            Duration::from_secs(3600),
        );
        let (old_lookup, new_lookup) = std::thread::scope(|scope| {
            let pending = scope.spawn(|| watch.get(inner));
            {
                let mut gate = barrier.0.lock().unwrap();
                while !gate.blocked {
                    gate = barrier.1.wait(gate).unwrap();
                }
            }
            // The tunnel roams while the lookup for A is still in flight.
            outer.set(inner.ip(), Some(&new_outer.to_string()));
            let fresh = watch.get(inner);
            assert_eq!(fresh.bps, 222, "the new path routes at once");
            {
                let mut gate = barrier.0.lock().unwrap();
                gate.released = true;
                barrier.1.notify_all();
            }
            let old = pending.join().unwrap();
            (old, fresh)
        });
        assert_eq!(old_lookup.bps, 222, "the stale A lookup must not win");
        assert_eq!(new_lookup.bps, 222);
        {
            let state = watch.inner.state.lock().unwrap();
            let route = state
                .routes
                .iter()
                .find(|r| r.peer.ip() == inner.ip())
                .unwrap();
            assert_eq!(route.outer, Some(new_outer));
            assert!(!route.dirty);
            assert_eq!(route.link.bps, 222);
        }
        let queried = barrier.0.lock().unwrap().queried.clone();
        assert_eq!(
            queried.iter().filter(|&&query| query == old_outer).count(),
            1
        );
        assert_eq!(
            queried.iter().filter(|&&query| query == new_outer).count(),
            1,
            "the retry returned the clean cached new route"
        );
    }

    /// A watcher answer captured before a roam cannot publish or clear the
    /// dirty route of the new outer target.
    #[test]
    fn a_stale_watcher_job_does_not_publish_or_clear_dirty() {
        let outer = FakeOuter::default();
        let inner = peer("127.77.10.20:47998");
        let old = peer("198.51.100.2:50000");
        let new = peer("[2001:db8::1]:50000");
        let now = Instant::now();
        outer.set(inner.ip(), Some(&old.to_string()));
        let mut state = State::default();
        let old_revision = state.sync(&outer);
        state.insert(
            inner,
            Target {
                revision: old_revision,
                scope: RouteScope::Tunnelled,
                outer: Some(old),
                query: old,
            },
            false,
            (Link::default(), Some(9000)),
            now,
        );
        outer.set(inner.ip(), Some(&new.to_string()));
        let new_revision = state.sync(&outer);
        assert_ne!(old_revision, new_revision);
        assert!(state.routes[0].dirty);
        // A job from the old revision, or a current job for the old target, is rejected.
        assert!(!state.publish_revision(
            inner,
            old,
            old_revision,
            Link {
                bps: 2,
                ..Default::default()
            },
            Some(1400),
            now,
        ));
        assert!(state.routes[0].dirty);
        assert!(!state.publish_revision(
            inner,
            old,
            new_revision,
            Link {
                bps: 2,
                ..Default::default()
            },
            Some(1400),
            now,
        ));
        assert!(state.routes[0].dirty);
        assert_eq!(state.routes[0].outer, Some(new));
        let link = Link {
            bps: 2,
            ..Default::default()
        };
        assert!(state.publish_revision(inner, new, new_revision, link, Some(1400), now));
        assert!(!state.routes[0].dirty);
        assert_eq!(
            state.current(inner, INTERVAL, now),
            Some((link, Some(1400)))
        );
    }

    /// Ordinary LAN lookups and MTU reads never touch the outer snapshot.
    #[test]
    fn a_lan_lookup_never_touches_the_outer_snapshot() {
        struct PanicOuter;

        impl Outer for PanicOuter {
            fn endpoint(&self, _inner: IpAddr) -> Option<SocketAddr> {
                panic!("a LAN lookup must not ask internet play's outer endpoint")
            }

            fn revision(&self) -> u64 {
                panic!("a LAN lookup must not ask internet play's outer revision")
            }
        }

        let fake = Fake::new();
        let watch = LinkWatch::with_outer(
            query(&fake),
            Box::new(PanicOuter),
            Duration::from_secs(3600),
        );
        let client = peer("192.0.2.20:47998");
        assert_eq!(watch.get(client).bps, 1_000_000_000);
        assert_eq!(watch.mtu(client), None);
        assert_eq!(fake.lookups.load(Ordering::SeqCst), 1);
    }

    /// A tunnel that roams to another outer path, or to another family, invalidates its
    /// cached route at once even when the inner loopback address is unchanged.
    #[test]
    fn a_tunnel_roam_routes_the_new_outer_path_at_once() {
        let (watch, fake, outer) = tunnel_watch(Duration::from_secs(3600));
        let inner = peer("127.77.10.20:47998");
        outer.set(inner.ip(), Some("198.51.100.2:50000"));
        watch.get(inner);
        fake.bps.store(300_000_000, Ordering::SeqCst);
        let roamed = peer("[2001:db8::1]:50000");
        outer.set(inner.ip(), Some("[2001:db8::1]:50000"));
        assert_eq!(watch.get(inner).bps, 300_000_000);
        assert_eq!(fake.queried.lock().unwrap().last(), Some(&roamed));
        // The same revision keeps the cache, as for any other address.
        let lookups = fake.lookups.load(Ordering::SeqCst);
        for _ in 0..100 {
            watch.get(inner);
        }
        assert_eq!(fake.lookups.load(Ordering::SeqCst), lookups);
    }

    /// A tunnel that went away behind the same inner IP no longer routes its old outer
    /// path: the peer's own address is routed again until a tunnel carries it.
    #[test]
    fn a_tunnel_disconnect_routes_the_inner_address_again() {
        let (watch, fake, outer) = tunnel_watch(Duration::from_secs(3600));
        let inner = peer("127.77.10.20:47998");
        outer.set(inner.ip(), Some("198.51.100.2:50000"));
        assert_eq!(watch.get(inner).bps, 1_000_000_000);
        fake.bps.store(0, Ordering::SeqCst);
        outer.set(inner.ip(), None);
        assert_eq!(watch.get(inner).bps, 0);
        assert_eq!(fake.queried.lock().unwrap().last(), Some(&inner));
    }

    /// The MTU of an outer path says nothing about the next one: a roam drops it until
    /// the watcher measures the new path.
    #[test]
    fn a_tunnel_roam_drops_the_mtu_of_the_old_outer_path() {
        let (watch, _fake, outer) = tunnel_watch(Duration::from_secs(3600));
        let inner = peer("127.77.10.20:47998");
        outer.set(inner.ip(), Some("198.51.100.2:50000"));
        watch.get(inner);
        {
            let mut state = watch.inner.state.lock().unwrap();
            assert!(state.publish(
                inner,
                peer("198.51.100.2:50000"),
                Link::default(),
                Some(1400),
                Instant::now(),
            ));
        }
        assert_eq!(watch.mtu(inner), Some(1400));
        outer.set(inner.ip(), Some("[2001:db8::1]:50000"));
        assert_eq!(watch.mtu(inner), None);
    }

    /// A shared-address peer whose tunnel registration was removed drops its cached
    /// outer route and MTU even without an outer-route revision bump.
    #[test]
    fn shared_address_tunnel_removal_invalidates_cached_outer_route_and_mtu() {
        let (watch, fake, outer) = tunnel_watch(Duration::from_secs(3600));
        let shared = peer("198.51.100.77:47998");
        let outer_ep = peer("203.0.113.9:50000");
        let reg = rubylight_traverse::peers::register(shared, "shared-route-test");
        outer.set(shared.ip(), Some(&outer_ep.to_string()));
        assert_eq!(watch.get(shared).bps, 1_000_000_000);
        assert_eq!(fake.queried.lock().unwrap().last(), Some(&outer_ep));
        {
            let mut state = watch.inner.state.lock().unwrap();
            assert!(state.publish(
                shared,
                outer_ep,
                Link {
                    bps: 1_000_000_000,
                    ..Default::default()
                },
                Some(1400),
                Instant::now(),
            ));
        }
        assert_eq!(watch.mtu(shared), Some(1400));
        drop(reg);
        // Without advancing outer.revision(), registration removal changes scope back
        // to non-tunnelled; cached outer MTU and link must be invalidated immediately.
        assert_eq!(watch.mtu(shared), None);
        fake.bps.store(2_500_000_000, Ordering::SeqCst);
        assert_eq!(watch.get(shared).bps, 2_500_000_000);
        assert_eq!(fake.queried.lock().unwrap().last(), Some(&shared));
    }

    #[test]
    fn a_lookup_for_an_address_the_stream_left_is_dropped() {
        let mut state = State::default();
        let old = peer("192.168.4.20:47998");
        let new = peer("192.168.4.21:47998");
        let newer = peer("192.168.4.22:47998");
        let now = Instant::now();
        let now1 = now + Duration::from_millis(1);
        let now2 = now + Duration::from_millis(2);
        let lan = |p| Target {
            revision: 0,
            scope: RouteScope::Lan,
            outer: None,
            query: p,
        };
        state.insert(old, lan(old), false, (Link::default(), None), now);
        state.insert(new, lan(new), false, (Link::default(), None), now1);
        // A third address replaces the one used least recently.
        state.insert(newer, lan(newer), false, (Link::default(), None), now2);
        assert!(!state.publish(old, old, Link::default(), None, now));
        assert_eq!(state.current(old, INTERVAL, now), None);
        let link = Link {
            bps: 1,
            ..Default::default()
        };
        assert!(state.publish(new, new, link, Some(9000), now));
        assert_eq!(state.current(new, INTERVAL, now), Some((link, Some(9000))));
    }

    /// A lookup that answered the outer path a tunnel has since left must not be
    /// published as the route to the peer.
    #[test]
    fn a_lookup_for_an_outer_path_the_tunnel_left_is_dropped() {
        let mut state = State::default();
        let inner = peer("127.77.10.20:47998");
        let now = Instant::now();
        let outer_ep = peer("198.51.100.2:50000");
        state.insert(
            inner,
            Target {
                revision: 0,
                scope: RouteScope::Tunnelled,
                outer: Some(outer_ep),
                query: outer_ep,
            },
            false,
            (Link::default(), None),
            now,
        );
        let link = Link {
            bps: 1,
            ..Default::default()
        };
        assert!(!state.publish(inner, peer("[2001:db8::1]:50000"), link, Some(1400), now));
        assert!(!state.publish(inner, inner, link, Some(1400), now));
        assert!(state.publish(inner, peer("198.51.100.2:50000"), link, Some(1400), now));
        assert_eq!(
            state.current(inner, INTERVAL, now),
            Some((link, Some(1400)))
        );
    }

    #[test]
    fn a_roaming_client_s_old_and_new_address_both_stay_routed() {
        let (watch, fake) = watch(Duration::from_secs(3600));
        let old = peer("192.168.4.20:47998");
        let new = peer("10.0.0.7:47998");
        watch.get(old);
        watch.get(new);
        assert_eq!(fake.lookups.load(Ordering::SeqCst), 2);
        // The paced sender's old-address frames and the encoder's new address alternate.
        for _ in 0..100 {
            watch.get(old);
            watch.get(new);
        }
        assert_eq!(fake.lookups.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn without_a_watcher_the_route_ages_out_after_the_interval() {
        let mut state = State::default();
        let client = peer("192.168.4.20:47998");
        let now = Instant::now();
        state.insert(
            client,
            Target {
                revision: 0,
                scope: RouteScope::Lan,
                outer: None,
                query: client,
            },
            false,
            (Link::default(), None),
            now,
        );
        assert!(
            state
                .current(client, INTERVAL, now + INTERVAL / 2)
                .is_some()
        );
        assert!(state.current(client, INTERVAL, now + INTERVAL).is_none());
        state.watching = true;
        assert!(
            state
                .current(client, INTERVAL, now + INTERVAL * 10)
                .is_some()
        );
    }

    #[test]
    fn a_stale_route_is_reported_once_until_a_lookup_answers() {
        let mut state = State::default();
        let client = peer("192.168.4.20:47998");
        let now = Instant::now();
        state.insert(
            client,
            Target {
                revision: 0,
                scope: RouteScope::Lan,
                outer: None,
                query: client,
            },
            false,
            (Link::default(), None),
            now,
        );
        state.watching = true;
        assert!(state.current(client, INTERVAL, now + INTERVAL).is_some());
        assert!(!state.stale_warned);
        let stale = now + INTERVAL + SLOW_LOOKUP;
        assert!(state.current(client, INTERVAL, stale).is_some());
        assert!(state.stale_warned);
        assert!(state.publish(client, client, Link::default(), None, stale));
        assert!(!state.stale_warned);
    }

    #[test]
    fn dropping_the_watch_stops_its_thread() {
        let (watch, fake) = watch(Duration::from_millis(5));
        watch.get(peer("192.168.4.20:47998"));
        assert!(eventually(|| fake.lookups.load(Ordering::SeqCst) >= 2));
        drop(watch);
        // A lookup already under way may still finish.
        thread::sleep(Duration::from_millis(20));
        let after = fake.lookups.load(Ordering::SeqCst);
        thread::sleep(Duration::from_millis(50));
        assert_eq!(fake.lookups.load(Ordering::SeqCst), after);
    }

    #[test]
    fn a_hung_lookup_does_not_hold_up_teardown() {
        let release = Arc::new((Mutex::new(false), Condvar::new()));
        let gate = release.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = calls.clone();
        let watch = LinkWatch::with_outer(
            move |_, _| {
                if counted.fetch_add(1, Ordering::SeqCst) > 0 {
                    let (lock, changed) = &*gate;
                    let _held = changed
                        .wait_while(lock.lock().unwrap(), |released| !*released)
                        .unwrap();
                }
                (Link::default(), None)
            },
            Box::new(NoOuter),
            Duration::from_millis(5),
        );
        watch.get(peer("192.168.4.20:47998"));
        assert!(eventually(|| calls.load(Ordering::SeqCst) >= 2));
        let started = Instant::now();
        drop(watch);
        assert!(started.elapsed() < Duration::from_secs(1));
        let (lock, changed) = &*release;
        *lock.lock().unwrap() = true;
        changed.notify_all();
    }

    #[test]
    fn the_slowest_lookup_is_reported_once() {
        let watch = LinkWatch::with_outer(
            |_, _| {
                thread::sleep(Duration::from_millis(3));
                (Link::default(), None)
            },
            Box::new(NoOuter),
            Duration::from_secs(3600),
        );
        watch.get(peer("192.168.4.20:47998"));
        assert!(watch.take_slowest() >= Duration::from_millis(3));
        assert_eq!(watch.take_slowest(), Duration::ZERO);
    }
}
