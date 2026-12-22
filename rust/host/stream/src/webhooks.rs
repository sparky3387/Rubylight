//! Sends the events of the `webhooks` setting ([`butterpollo_session::webhook`]).
//!
//! Nothing here runs on a stream's path: an event is serialized once and put
//! on its hook's bounded queue with `try_send`, so a full queue drops the
//! delivery (logged, and shown in the console) instead of waiting. Each hook
//! has its own task, so a slow receiver holds up only its own deliveries,
//! which arrive in order. A delivery is tried [`Policy::attempts`] times, each
//! within [`Policy::timeout`], waiting [`Policy::backoff`] doubled between
//! tries. Each try is stamped with its own time and signed again, keeping the
//! delivery id a receiver de-duplicates by, so a delivery that waited behind a
//! dead receiver still falls in its replay window; one raised longer than
//! [`Policy::max_age`] ([`webhook::REPLAY_WINDOW_MS`]) ago is dropped instead.
//! A failure is logged with the hook's origin only, since a URL's path or
//! query may hold a token, and the secret is never logged.
use crate::state::Host;
use butterpollo_session::webhook::{self, Delivery, DeliveryHost, Webhook};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tokio::sync::mpsc;

fn ipv4_local_or_special(ip: std::net::Ipv4Addr) -> bool {
    ip.octets()[0] == 0
        || ip.is_loopback()
        || ip.is_link_local()
        || ip.is_unspecified()
        || ip.is_broadcast()
        || ip.is_multicast()
}

/// Whether `ip` is this PC, link-local, special-use, broadcast, or multicast: services there
/// (the host's own API, a router's or a cloud's metadata page) may trust whoever can reach
/// them, so no hook may send there. LAN unicast addresses stay allowed.
pub fn on_this_pc_or_link(ip: std::net::IpAddr) -> bool {
    match ip {
        std::net::IpAddr::V4(ip) => ipv4_local_or_special(ip),
        std::net::IpAddr::V6(ip) => {
            if let Some(v4) = ip.to_ipv4_mapped() {
                return ipv4_local_or_special(v4);
            }
            if ip.is_loopback()
                || ip.is_unicast_link_local()
                || ip.is_unspecified()
                || ip.is_multicast()
            {
                return true;
            }
            let s = ip.segments();
            // IPv4-compatible `::/96`, SIIT `::ffff:0:0/96`, NAT64 well-known `64:ff9b::/96`,
            // and NAT64 local `64:ff9b:1::/48` can carry an embedded IPv4 address in bits 96..128.
            if s[..6] == [0, 0, 0, 0, 0, 0]
                || s[..6] == [0, 0, 0, 0, 0xffff, 0]
                || s[..6] == [0x0064, 0xff9b, 0, 0, 0, 0]
                || s[..3] == [0x0064, 0xff9b, 1]
            {
                let embedded = std::net::Ipv4Addr::from(((s[6] as u32) << 16) | (s[7] as u32));
                if ipv4_local_or_special(embedded) {
                    return true;
                }
            }
            // 6to4 `2002::/16` embeds an IPv4 address in bits 16..48.
            if s[0] == 0x2002 {
                let embedded = std::net::Ipv4Addr::from(((s[1] as u32) << 16) | (s[2] as u32));
                if ipv4_local_or_special(embedded) {
                    return true;
                }
            }
            false
        }
    }
}

/// Resolves a hook's host name at connect time and drops the addresses
/// [`on_this_pc_or_link`] refuses. The console checks only the saved text,
/// and a name can point (or later rebind) to 127.0.0.1 or 169.254.169.254.
struct Resolver;
impl reqwest::dns::Resolve for Resolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        Box::pin(async move {
            let name = name.as_str().to_owned();
            let resolved: Vec<_> = tokio::net::lookup_host((name.as_str(), 0)).await?.collect();
            let allowed = allowed_addresses(resolved);
            if allowed.is_empty() {
                return Err(format!(
                    "{name} resolves only to this PC or link-local addresses, which webhooks may not reach"
                )
                .into());
            }
            Ok(Box::new(allowed.into_iter()) as reqwest::dns::Addrs)
        })
    }
}
fn allowed_addresses(
    resolved: impl IntoIterator<Item = std::net::SocketAddr>,
) -> Vec<std::net::SocketAddr> {
    resolved
        .into_iter()
        .filter(|address| !on_this_pc_or_link(address.ip()))
        .collect()
}

/// Deliveries waiting per hook before new ones are dropped.
pub const QUEUE: usize = 32;
/// Hooks the console may add.
pub const MAX_HOOKS: usize = 16;

#[derive(Clone, Copy, Debug)]
pub struct Policy {
    /// For one attempt, connecting included.
    pub timeout: Duration,
    pub attempts: u32,
    /// The wait after the first failed attempt, doubled after each next one.
    pub backoff: Duration,
    /// How long after its event a delivery may still be tried; an older one
    /// is dropped, as a receiver would refuse it as a replay.
    pub max_age: Duration,
}

impl Policy {
    /// At most 4 tries over about 27 s, each stamped anew; a delivery still
    /// queued [`webhook::REPLAY_WINDOW_MS`] after its event is dropped.
    pub const DEFAULT: Self = Self {
        timeout: Duration::from_secs(5),
        attempts: 4,
        backoff: Duration::from_secs(1),
        max_age: Duration::from_millis(webhook::REPLAY_WINDOW_MS),
    };
}

/// A hook's last delivery, for the console.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Status {
    pub event: String,
    pub delivery: String,
    pub time_unix_ms: u64,
    pub ok: bool,
    /// The receiver's last HTTP status, if it answered.
    pub http_status: Option<u16>,
    pub error: Option<String>,
    pub attempts: u32,
}

/// One delivery to one hook. Its body is written at each try, with that
/// try's time.
#[derive(Clone)]
struct Job {
    hook: Webhook,
    event: String,
    delivery: String,
    /// When the event happened, for the console.
    time_unix_ms: u64,
    /// When the event happened, for [`Policy::max_age`].
    raised: Instant,
    host_name: Arc<str>,
    host_id: Arc<str>,
    data: Arc<Value>,
}

impl Job {
    fn new(hook: &Webhook, host: DeliveryHost<'_>, event: &str, data: Value) -> Self {
        Self {
            hook: hook.clone(),
            event: event.to_owned(),
            delivery: uuid::Uuid::new_v4().to_string(),
            time_unix_ms: now_ms(),
            raised: Instant::now(),
            host_name: host.name.into(),
            host_id: host.unique_id.into(),
            data: Arc::new(data),
        }
    }

    /// The body, stamped `time_unix_ms`.
    fn body(&self, time_unix_ms: u64) -> serde_json::Result<Vec<u8>> {
        serde_json::to_vec(&Delivery {
            event: &self.event,
            delivery: &self.delivery,
            time_unix_ms,
            host: DeliveryHost {
                name: &self.host_name,
                unique_id: &self.host_id,
            },
            data: self.data.as_ref().clone(),
        })
    }
}

/// How long an idle per-hook worker task stays parked before exiting and freeing its slot.
const WORKER_IDLE_TIMEOUT: Duration = Duration::from_secs(60);

/// A hook's queue, and the flag [`Webhooks::forget`] sets to drop what is
/// still in it.
struct Queue {
    sender: mpsc::Sender<Job>,
    forgotten: Arc<AtomicBool>,
}

#[derive(Default)]
struct QueueState {
    queues: HashMap<String, Queue>,
    /// Monotonic counter bumped on every [`Webhooks::forget`].
    forget_seq: u64,
    /// Last `forget_seq` per URL, so a delivery racing a concurrent delete/move is dropped.
    forgotten_at: HashMap<String, u64>,
}

#[derive(Clone, PartialEq, Eq)]
struct HooksCacheKey {
    raw: String,
    secrets_epoch: u64,
    secrets_stamp: Option<(u64, u128)>,
}

struct CachedHooks {
    key: HooksCacheKey,
    hooks: Vec<Webhook>,
}

fn secrets_stamp(directory: &std::path::Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(webhook::secrets_path(directory)).ok()?;
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some((meta.len(), modified))
}

pub struct Webhooks {
    client: reqwest::Client,
    policy: Policy,
    /// The runtime of the thread that made this, for events raised on
    /// threads outside it.
    runtime: Option<tokio::runtime::Handle>,
    /// Each hook's queue, by URL, plus forget generations for racing emit/test calls.
    queues: Arc<Mutex<QueueState>>,
    status: Arc<Mutex<HashMap<String, Status>>>,
    hooks_cache: Mutex<Option<CachedHooks>>,
    /// Unit tests bind local receivers on 127.0.0.1; production always blocks loopback and
    /// link-local targets, and SSRF tests opt in here.
    #[cfg(any(test, feature = "test-support"))]
    block_local: Arc<AtomicBool>,
}

impl Webhooks {
    pub fn new(policy: Policy) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .no_proxy()
            // A redirect could send the signed body somewhere else.
            .redirect(reqwest::redirect::Policy::none())
            .dns_resolver(Arc::new(Resolver))
            .connect_timeout(policy.timeout)
            .timeout(policy.timeout)
            .user_agent(concat!("Rubylight-Webhooks/", env!("CARGO_PKG_VERSION")))
            .build()?;
        Ok(Self {
            client,
            policy,
            runtime: tokio::runtime::Handle::try_current().ok(),
            queues: Arc::default(),
            status: Arc::default(),
            hooks_cache: Mutex::default(),
            #[cfg(any(test, feature = "test-support"))]
            block_local: Arc::new(AtomicBool::new(false)),
        })
    }

    fn forget_seq(&self) -> u64 {
        self.queues.lock().unwrap().forget_seq
    }

    fn forgotten_since(&self, url: &str, snapshot_seq: u64) -> bool {
        self.queues
            .lock()
            .unwrap()
            .forgotten_at
            .get(url)
            .is_some_and(|&at| at > snapshot_seq)
    }

    fn hooks_for_with(
        &self,
        raw: &str,
        directory: &std::path::Path,
        load: impl FnOnce(&str, &std::path::Path) -> Vec<Webhook>,
    ) -> Vec<Webhook> {
        let key = HooksCacheKey {
            raw: raw.to_owned(),
            secrets_epoch: webhook::secrets_epoch(),
            secrets_stamp: secrets_stamp(directory),
        };
        {
            let guard = self.hooks_cache.lock().unwrap();
            if let Some(cached) = guard.as_ref()
                && cached.key == key
            {
                return cached.hooks.clone();
            }
        }
        let hooks = load(raw, directory);
        if webhook::secrets_epoch() == key.secrets_epoch
            && secrets_stamp(directory) == key.secrets_stamp
        {
            *self.hooks_cache.lock().unwrap() = Some(CachedHooks {
                key,
                hooks: hooks.clone(),
            });
        }
        hooks
    }

    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn block_local(&self) {
        self.block_local.store(true, Ordering::Release);
    }

    /// Queues `event` for each of `hooks` that subscribes to it and returns
    /// how many took it. Never waits.
    pub fn emit(
        &self,
        hooks: &[Webhook],
        host: DeliveryHost<'_>,
        event: &str,
        data: Value,
    ) -> usize {
        self.emit_with_seq(hooks, host, event, data, None)
    }

    fn emit_with_seq(
        &self,
        hooks: &[Webhook],
        host: DeliveryHost<'_>,
        event: &str,
        data: Value,
        snapshot_seq: Option<u64>,
    ) -> usize {
        let hooks: Vec<_> = hooks
            .iter()
            .filter(|hook| hook.events.iter().any(|e| e == event))
            .collect();
        if hooks.is_empty() {
            return 0;
        }
        // One delivery id and event time for every hook.
        let first = Job::new(hooks[0], host, event, data);
        let (delivery, time_unix_ms) = (first.delivery.clone(), first.time_unix_ms);
        let mut queued = 0;
        for hook in hooks {
            let job = Job {
                hook: hook.clone(),
                ..first.clone()
            };
            match self.enqueue(job, snapshot_seq) {
                Ok(true) => queued += 1,
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(
                        hook = %origin(&hook.url),
                        event,
                        %delivery,
                        error,
                        "webhook delivery dropped"
                    );
                    self.record(
                        &hook.url,
                        Status {
                            event: event.to_owned(),
                            delivery: delivery.clone(),
                            time_unix_ms,
                            ok: false,
                            http_status: None,
                            error: Some(error.to_owned()),
                            attempts: 0,
                        },
                    );
                }
            }
        }
        queued
    }

    fn enqueue(&self, job: Job, snapshot_seq: Option<u64>) -> Result<bool, &'static str> {
        let mut state = self.queues.lock().unwrap();
        if let Some(seq) = snapshot_seq
            && state
                .forgotten_at
                .get(&job.hook.url)
                .is_some_and(|&at| at > seq)
        {
            return Ok(false);
        }
        let job = match state.queues.get(&job.hook.url) {
            Some(queue) => match queue.sender.try_send(job) {
                Ok(()) => return Ok(true),
                Err(mpsc::error::TrySendError::Full(_)) => return Err("the hook's queue is full"),
                // Its task ended: start another.
                Err(mpsc::error::TrySendError::Closed(job)) => job,
            },
            None => job,
        };
        let runtime = tokio::runtime::Handle::try_current()
            .ok()
            .or_else(|| self.runtime.clone())
            .ok_or("no runtime runs webhook deliveries")?;
        let (sender, mut receiver) = mpsc::channel::<Job>(QUEUE);
        let client = self.client.clone();
        let policy = self.policy;
        let status = self.status.clone();
        let queues_ref = self.queues.clone();
        let url_for_task = job.hook.url.clone();
        let forgotten = Arc::new(AtomicBool::new(false));
        let dropped = forgotten.clone();
        #[cfg(any(test, feature = "test-support"))]
        let block_local = self.block_local.clone();
        runtime.spawn(async move {
            loop {
                let job = match tokio::time::timeout(WORKER_IDLE_TIMEOUT, receiver.recv()).await {
                    Ok(Some(job)) => job,
                    Ok(None) => break,
                    Err(_) => {
                        let mut state = queues_ref.lock().unwrap();
                        if let Ok(job) = receiver.try_recv() {
                            drop(state);
                            job
                        } else {
                            if state
                                .queues
                                .get(&url_for_task)
                                .is_some_and(|q| Arc::ptr_eq(&q.forgotten, &dropped))
                            {
                                state.queues.remove(&url_for_task);
                            }
                            break;
                        }
                    }
                };
                #[cfg(not(any(test, feature = "test-support")))]
                let block = true;
                #[cfg(any(test, feature = "test-support"))]
                let block = block_local.load(Ordering::Acquire);
                let Some(result) = deliver(&client, policy, &job, &dropped, block).await else {
                    // Ending drops the rest of the queue too.
                    tracing::info!(
                        hook = %origin(&job.hook.url),
                        "the webhook was deleted or moved: its queued deliveries were dropped"
                    );
                    break;
                };
                finish(&status, &job, result, &dropped);
            }
        });
        let url = job.hook.url.clone();
        sender
            .try_send(job)
            .map_err(|_| "the hook's queue is full")?;
        state.queues.insert(url, Queue { sender, forgotten });
        Ok(true)
    }

    /// Sends [`webhook::TEST_EVENT`] to `hook` once, now, and returns how it went.
    pub async fn test(&self, hook: &Webhook, host: DeliveryHost<'_>) -> Status {
        let snapshot_seq = self.forget_seq();
        let job = Job::new(hook, host, webhook::TEST_EVENT, serde_json::json!({}));
        let once = Policy {
            attempts: 1,
            ..self.policy
        };
        let kept = AtomicBool::new(false);
        #[cfg(not(any(test, feature = "test-support")))]
        let block = true;
        #[cfg(any(test, feature = "test-support"))]
        let block = self.block_local.load(Ordering::Acquire);
        let result = deliver(&self.client, once, &job, &kept, block)
            .await
            .expect("a test delivery's hook is never forgotten");
        if self.forgotten_since(&hook.url, snapshot_seq) {
            kept.store(true, Ordering::SeqCst);
        }
        finish(&self.status, &job, result, &kept)
    }

    /// The last delivery to `url`.
    pub fn status(&self, url: &str) -> Option<Status> {
        self.status.lock().unwrap().get(url).cloned()
    }

    /// Drops `url`'s queued deliveries, ends its task (before the next try of
    /// one it is sending) and forgets its status: the hook was deleted or
    /// moved, so they would go where it no longer points.
    pub fn forget(&self, url: &str) {
        let mut state = self.queues.lock().unwrap();
        state.forget_seq = state.forget_seq.wrapping_add(1);
        let seq = state.forget_seq;
        if state.forgotten_at.len() >= 256 {
            let cutoff = seq.saturating_sub(128);
            state.forgotten_at.retain(|_, at| *at > cutoff);
        }
        state.forgotten_at.insert(url.to_owned(), seq);
        if let Some(queue) = state.queues.remove(url) {
            // Before the status goes: a delivery that finishes meanwhile records nothing.
            queue.forgotten.store(true, Ordering::SeqCst);
        }
        drop(state);
        self.status.lock().unwrap().remove(url);
    }

    fn record(&self, url: &str, status: Status) {
        self.status.lock().unwrap().insert(url.to_owned(), status);
    }
}

/// How one delivery ended: the attempts it took, the last HTTP status, and
/// the error if it failed.
struct Outcome {
    attempts: u32,
    http_status: Option<u16>,
    error: Option<String>,
}

fn check_delivery_url(url: &str, block_local: bool) -> Result<(), String> {
    if !block_local {
        return Ok(());
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return Ok(());
    };
    let blocked = match parsed.host() {
        Some(url::Host::Domain(name)) => {
            let name = name.trim_end_matches('.').to_ascii_lowercase();
            name == "localhost" || name.ends_with(".localhost")
        }
        Some(url::Host::Ipv4(ip)) => on_this_pc_or_link(ip.into()),
        Some(url::Host::Ipv6(ip)) => on_this_pc_or_link(ip.into()),
        None => false,
    };
    if blocked {
        return Err(format!(
            "{} points to this PC or a link-local address, which webhooks may not reach",
            origin(url)
        ));
    }
    Ok(())
}

/// Tries `job` as `policy` says; None when its hook was `forgotten`
/// ([`Webhooks::forget`]) before a try.
async fn deliver(
    client: &reqwest::Client,
    policy: Policy,
    job: &Job,
    forgotten: &AtomicBool,
    block_local: bool,
) -> Option<Outcome> {
    let mut outcome = Outcome {
        attempts: 0,
        http_status: None,
        error: None,
    };
    if let Err(error) = check_delivery_url(&job.hook.url, block_local) {
        outcome.error = Some(error);
        return Some(outcome);
    }
    let mut wait = policy.backoff;
    for attempt in 1..=policy.attempts.max(1) {
        if attempt > 1 {
            tokio::time::sleep(wait).await;
            wait = wait.saturating_mul(2);
        }
        if forgotten.load(Ordering::SeqCst) {
            return None;
        }
        // A receiver following docs/webhooks.md would refuse it as a replay.
        if job.raised.elapsed() > policy.max_age {
            outcome.http_status = None;
            outcome.error = Some(format!(
                "dropped after waiting longer than the {} s replay window",
                policy.max_age.as_secs()
            ));
            break;
        }
        // Each try has its own time and signature, and the same delivery id.
        let time_unix_ms = now_ms();
        let body = match job.body(time_unix_ms) {
            Ok(body) => body,
            Err(error) => {
                outcome.error = Some(format!("the body could not be written: {error}"));
                break;
            }
        };
        let signature = format!(
            "{}{}",
            webhook::SIGNATURE_PREFIX,
            webhook::sign(&job.hook.secret, &body)
        );
        outcome.attempts = attempt;
        let sent = client
            .post(&job.hook.url)
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .header(webhook::HEADER_EVENT, &job.event)
            .header(webhook::HEADER_DELIVERY, &job.delivery)
            .header(webhook::HEADER_TIMESTAMP, time_unix_ms.to_string())
            .header(webhook::HEADER_SIGNATURE, &signature)
            .body(body)
            .timeout(policy.timeout)
            .send()
            .await;
        let retry = match sent {
            Ok(response) => {
                let status = response.status();
                outcome.http_status = Some(status.as_u16());
                if status.is_success() {
                    outcome.error = None;
                    return Some(outcome);
                }
                outcome.error = Some(format!("the receiver answered HTTP {}", status.as_u16()));
                // Another try won't fix a refused signature or a missing page.
                status.is_server_error()
                    || status == reqwest::StatusCode::REQUEST_TIMEOUT
                    || status == reqwest::StatusCode::TOO_MANY_REQUESTS
            }
            Err(error) => {
                outcome.http_status = None;
                outcome.error = Some(if error.is_timeout() {
                    format!("no answer within {} ms", policy.timeout.as_millis())
                } else {
                    // Without the URL, which may hold a token.
                    format!("{:#}", anyhow::Error::from(error.without_url()))
                });
                true
            }
        };
        if !retry {
            break;
        }
    }
    Some(outcome)
}

/// Logs and records how `job` went; not recorded once its hook is
/// `forgotten`, whose status is gone.
fn finish(
    status: &Mutex<HashMap<String, Status>>,
    job: &Job,
    outcome: Outcome,
    forgotten: &AtomicBool,
) -> Status {
    let ok = outcome.error.is_none();
    if !ok {
        tracing::warn!(
            hook = %origin(&job.hook.url),
            event = %job.event,
            delivery = %job.delivery,
            attempts = outcome.attempts,
            http_status = outcome.http_status,
            error = outcome.error.as_deref().unwrap_or(""),
            "webhook delivery failed"
        );
    }
    let next = Status {
        event: job.event.clone(),
        delivery: job.delivery.clone(),
        time_unix_ms: job.time_unix_ms,
        ok,
        http_status: outcome.http_status,
        error: outcome.error,
        attempts: outcome.attempts,
    };
    let mut status = status.lock().unwrap();
    // Read under the lock forget() takes after setting it.
    if !forgotten.load(Ordering::SeqCst) {
        status.insert(job.hook.url.clone(), next.clone());
    }
    next
}

/// A device in an event's `data`.
pub fn device(uuid: &str, name: &str) -> Value {
    serde_json::json!({"uuid": uuid, "name": name})
}

/// `scheme://host:port` of `url`, for logs.
pub fn origin(url: &str) -> String {
    url::Url::parse(url)
        .map(|url| url.origin().ascii_serialization())
        .unwrap_or_else(|_| "<invalid URL>".into())
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

impl Host {
    /// `app.started` for an app just installed as the running one, unless it
    /// is a placeholder waiting for a sign-in, which raises it once it starts.
    pub fn app_started_webhook(&self, started: Option<(u32, String, String)>) {
        if let Some((id, name, owner)) = started {
            self.webhook(
                "app.started",
                serde_json::json!({"app": {"id": id, "name": name}, "device": self.webhook_device(&owner)}),
            );
        }
    }

    /// `session.started` or `session.ended` for a stream session.
    pub fn session_webhook(&self, event: &str, s: &crate::state::Session) {
        let launch = &s.launch;
        let mut data = serde_json::json!({
            "session": launch.id,
            "device": device(&launch.client.uuid, &launch.client.name),
            "app_id": launch.app_id,
            "role": match launch.role {
                butterpollo_session::session::Role::Stream => "stream",
                butterpollo_session::session::Role::RemoteMonitor => "remote_monitor",
                butterpollo_session::session::Role::InputOnly => "input_only",
            },
            "transport": match launch.transport {
                butterpollo_session::session::Transport::GameStream => "moonlight",
                butterpollo_session::session::Transport::WebRtc => "webrtc",
            },
        });
        if event == "session.ended" {
            data["failed"] = s.failed().into();
        }
        self.webhook(event, data);
    }

    /// A paired device as events name it, or null for none (the console).
    pub fn webhook_device(&self, uuid: &str) -> Value {
        if uuid.is_empty() {
            return Value::Null;
        }
        let name = self
            .paired
            .read()
            .unwrap()
            .clients
            .iter()
            .find(|c| c.uuid == butterpollo_session::state::device_uuid(uuid))
            .map(|c| c.name.clone())
            .unwrap_or_default();
        device(uuid, &name)
    }

    /// Raises `event` for the hooks that subscribe to it. Cheap when none do;
    /// never call it while holding `paired` or `config`.
    pub fn webhook(&self, event: &str, data: Value) {
        self.webhook_with(event, data, webhook::load_from_profile_raw);
    }

    fn webhook_with(
        &self,
        event: &str,
        data: Value,
        load: impl FnOnce(&str, &std::path::Path) -> Vec<Webhook>,
    ) {
        debug_assert!(webhook::EVENTS.contains(&event), "{event}");
        let snapshot_seq = self.webhooks.forget_seq();
        let (raw, name) = {
            let config = self.config.read().unwrap();
            let raw = config.get("webhooks", "[]");
            if raw.trim() == "[]" {
                return;
            }
            (raw.to_owned(), crate::network::host_name(&config))
        };
        let hooks = self.webhooks.hooks_for_with(&raw, &self.directory, load);
        if hooks.is_empty() {
            return;
        }
        let unique_id = self.paired.read().unwrap().unique_id.clone();
        self.webhooks.emit_with_seq(
            &hooks,
            DeliveryHost {
                name: &name,
                unique_id: &unique_id,
            },
            event,
            data,
            Some(snapshot_seq),
        );
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[cfg(test)]
pub(crate) mod tests;

#[cfg(test)]
mod hsc18_tests {
    use super::*;
    use crate::state::test_support::Fixture;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn host_webhook_drops_config_lock_before_loading_and_caches_until_secret_rotation() {
        let f = Fixture::new();
        let raw = serde_json::json!([{
            "url": "https://example.test/hook",
            "events": ["app.started"],
        }])
        .to_string();
        f.host
            .config
            .write()
            .unwrap()
            .values
            .insert("webhooks".into(), raw);
        let secrets_path = webhook::secrets_path(&f.host.directory);
        webhook::save_secrets(
            &secrets_path,
            &std::collections::BTreeMap::from([(
                "https://example.test/hook".into(),
                "secret-a".into(),
            )]),
        )
        .unwrap();

        let loads = &AtomicUsize::new(0);
        let host = &f.host;
        let load = |raw: &str, dir: &std::path::Path| {
            loads.fetch_add(1, Ordering::Relaxed);
            assert!(
                host.config.try_write().is_ok(),
                "self.config lock must be dropped before loading webhook secrets from disk"
            );
            webhook::load_from_profile_raw(raw, dir)
        };

        f.host.webhook_with("app.started", Value::Null, load);
        f.host.webhook_with("app.started", Value::Null, load);
        assert_eq!(
            loads.load(Ordering::Relaxed),
            1,
            "cache hit must avoid extra disk reads"
        );

        // Rotating to a secret of identical byte length still invalidates the cache.
        webhook::save_secrets(
            &secrets_path,
            &std::collections::BTreeMap::from([(
                "https://example.test/hook".into(),
                "secret-b".into(),
            )]),
        )
        .unwrap();
        f.host.webhook_with("app.started", Value::Null, load);
        assert_eq!(loads.load(Ordering::Relaxed), 2);
    }
}
