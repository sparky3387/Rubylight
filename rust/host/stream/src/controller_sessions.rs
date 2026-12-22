//! Retain controller identities across a client's transports. No input crosses client identities.
use crate::state::{Launch, Shared};
use anyhow::{Result, bail};
use butterpollo_config::config::Config;
use butterpollo_input_policy::{
    input::Input,
    input_policy::{Policy, gamepad_profile},
};
use butterpollo_session::session::Warning;
use butterpollo_win_io::input::GamepadThread;
use std::{
    collections::{BTreeMap, BTreeSet},
    net::UdpSocket,
    sync::{Arc, Mutex, PoisonError, Weak},
    time::{Duration, Instant},
};

const GRACE: Duration = Duration::from_secs(120);
const UNPLUG_WAIT: Duration = Duration::from_secs(2);
struct Entry {
    pads: Arc<GamepadThread>,
    profile: u16,
    policy: Policy,
    idle: Instant,
}
/// The controllers by client and role, and the released ones whose thread
/// was stuck in the driver: kept apart, never handed to a client, until a
/// later release finds them ended.
#[derive(Default)]
pub struct Pool(
    Mutex<BTreeMap<String, Entry>>,
    Mutex<Vec<Arc<GamepadThread>>>,
    Mutex<Option<Weak<UdpSocket>>>,
);
/// The pool's key for `launch`'s controllers: its client and role.
pub fn key(launch: &Launch) -> String {
    format!("{}:{:?}", launch.client.uuid, launch.role)
}
/// `launch`'s controllers with its settings `config` ([`Pool::acquire`]), told whether its app
/// starts through Steam ([`crate::stream::launched_through_steam`]). Every path that gives a
/// launch or a stream its controllers takes them here, so none leaves the answer out.
pub fn acquire_for(h: &Shared, launch: &Launch, config: &Config) -> Result<Arc<GamepadThread>> {
    acquire_for_checked(h, launch, config).map(|(pads, _)| pads)
}

fn acquire_for_checked(
    h: &Shared,
    launch: &Launch,
    config: &Config,
) -> Result<(Arc<GamepadThread>, bool)> {
    let steam_app = crate::stream::launched_through_steam(h, launch);
    let mut kept: BTreeSet<String> = {
        let sessions = h.sessions.lock().unwrap();
        let running = sessions.active.values().filter(|s| !s.stopping());
        sessions
            .pending
            .values()
            .chain(running.map(|s| &s.launch))
            .map(key)
            .collect()
    };
    // Spare the running game owner's parked stream pad while the owner reconnects, so a guest
    // connecting meanwhile never evicts player 1 (#164 / H3).
    if let Some(app) = h.current_app.lock().unwrap().as_ref()
        && !app.owner.is_empty()
    {
        kept.insert(format!(
            "{}:{:?}",
            app.owner,
            butterpollo_session::session::Role::Stream
        ));
    }
    h.controller_sessions
        .acquire_keeping_checked(launch, config, steam_app, &kept)
}
impl Pool {
    /// Registers the control worker's wake socket so preparing or acquiring a
    /// controller wakes an idle parked control loop to run expiry sweeps.
    pub(crate) fn set_wake(&self, wake: Weak<UdpSocket>) {
        *self.2.lock().unwrap_or_else(PoisonError::into_inner) = Some(wake);
    }
    fn wake_control(&self) {
        let wake = self
            .2
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .as_ref()
            .and_then(Weak::upgrade);
        if let Some(socket) = wake {
            let _ = socket.send(&[1]);
        }
    }
    fn reap_stopped(&self) {
        self.1.lock().unwrap().retain(|pads| {
            if pads.is_stopped() {
                let _ = pads.stop_within(Duration::ZERO);
                false
            } else {
                true
            }
        });
    }
    fn stop_removed(&self, removed: Vec<Arc<GamepadThread>>) {
        self.reap_stopped();
        if removed.is_empty() {
            return;
        }
        for pads in &removed {
            pads.request_stop();
        }
        let deadline = Instant::now() + UNPLUG_WAIT;
        let mut still = Vec::new();
        for pads in removed {
            let left = deadline.saturating_duration_since(Instant::now());
            if pads.stop_within(left).is_err() {
                still.push(pads);
            }
        }
        if !still.is_empty() {
            self.1.lock().unwrap().extend(still);
        }
    }
    /// `launch`'s controllers with its settings `config`; `steam_app`: whether its app starts
    /// through Steam ([`crate::stream::launched_through_steam`]). Parked ones are handed back
    /// while their hardware backend and profile stay compatible.
    pub fn acquire(
        &self,
        launch: &Launch,
        config: &Config,
        steam_app: bool,
    ) -> Result<Arc<GamepadThread>> {
        self.acquire_keeping(launch, config, steam_app, &BTreeSet::new())
    }
    /// [`Self::acquire`], sparing parked controllers whose keys are in `kept`
    /// (such as another device's pending launch or the running game's owner).
    pub fn acquire_keeping(
        &self,
        launch: &Launch,
        config: &Config,
        steam_app: bool,
        kept: &BTreeSet<String>,
    ) -> Result<Arc<GamepadThread>> {
        self.acquire_keeping_checked(launch, config, steam_app, kept)
            .map(|(pads, _)| pads)
    }

    fn acquire_keeping_checked(
        &self,
        launch: &Launch,
        config: &Config,
        steam_app: bool,
        kept: &BTreeSet<String>,
    ) -> Result<(Arc<GamepadThread>, bool)> {
        let key = key(launch);
        let profile = gamepad_profile(config.get("gamepad", "auto"));
        let mut policy = Policy::resolve(config)?;
        policy.steam_app = steam_app;
        let mut removed = Vec::new();
        let reused = {
            let mut entries = self.0.lock().unwrap();
            // Parked controllers wait for their own client's reconnect. Another
            // client's stay plugged beside this client's while a game runs, and
            // can hold the game's first player slot. Pending launches also keep theirs.
            entries.retain(|other, entry| {
                if *other == key || Arc::strong_count(&entry.pads) > 1 || kept.contains(other) {
                    return true;
                }
                entry.pads.request_stop();
                removed.push(entry.pads.clone());
                false
            });
            if let Some(entry) = entries.get_mut(&key) {
                if Arc::strong_count(&entry.pads) > 1 {
                    drop(entries);
                    self.stop_removed(removed);
                    bail!("previous controller transport is closing");
                }
                if entry.profile == profile && entry.policy.same_pad_hardware(&policy) {
                    entry.policy = policy.clone();
                    entry.idle = Instant::now();
                    Some(entry.pads.clone())
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(pads) = reused {
            pads.set_warnings(launch.warnings.clone());
            pads.set_policy(policy);
            self.stop_removed(removed);
            self.wake_control();
            return Ok((pads, false));
        }
        {
            let mut entries = self.0.lock().unwrap();
            if let Some(old) = entries.remove(&key) {
                if Arc::strong_count(&old.pads) > 1 {
                    entries.insert(key, old);
                    drop(entries);
                    self.stop_removed(removed);
                    bail!("previous controller transport is closing");
                }
                old.pads.request_stop();
                removed.push(old.pads);
            }
            if entries.len() >= 16 {
                drop(entries);
                self.stop_removed(removed);
                bail!("all controller sessions are in use");
            }
        }
        // Finish unplugging replaced or evicted pads before opening new virtual slots (#164).
        self.stop_removed(removed);
        let pads = Arc::new(GamepadThread::new(
            profile,
            policy.clone(),
            launch.warnings.clone(),
        )?);
        let mut entries = self.0.lock().unwrap();
        if entries.contains_key(&key) {
            drop(entries);
            self.stop_removed(vec![pads]);
            bail!("previous controller transport is closing");
        }
        if entries.len() >= 16 {
            drop(entries);
            self.stop_removed(vec![pads]);
            bail!("all controller sessions are in use");
        }
        entries.insert(
            key,
            Entry {
                pads: pads.clone(),
                profile,
                policy,
                idle: Instant::now(),
            },
        );
        drop(entries);
        self.wake_control();
        Ok((pads, true))
    }
    /// Unplugs the pads of the controllers under `key`: a parked session is stopped and
    /// removed; one a stream holds gets a state with no controller active, which unplugs every
    /// pad it has (a guest made view-only mid-stream), and plugs them in again with its next
    /// controller input. False when there is no such session.
    pub fn unplug(&self, key: &str) -> bool {
        enum Action {
            Missing,
            Clear(Arc<GamepadThread>),
            Remove(Arc<GamepadThread>),
        }
        let action = {
            let mut entries = self.0.lock().unwrap();
            let Some(entry) = entries.get(key) else {
                return false;
            };
            if Arc::strong_count(&entry.pads) > 1 {
                Action::Clear(entry.pads.clone())
            } else {
                entries
                    .remove(key)
                    .map_or(Action::Missing, |entry| Action::Remove(entry.pads))
            }
        };
        match action {
            Action::Missing => false,
            Action::Clear(pads) => {
                pads.send(Input::Controller {
                    id: 0,
                    active: 0,
                    buttons: 0,
                    left_trigger: 0,
                    right_trigger: 0,
                    sticks: [0; 4],
                });
                true
            }
            Action::Remove(pads) => {
                self.stop_removed(vec![pads]);
                true
            }
        }
    }
    /// Unconditionally removes `key` from the pool and stops its `GamepadThread`, even if a
    /// closing stream still holds an `Arc` to it (kicked/revoked/expired guests, unpaired or
    /// disabled devices). Prevents terminated sessions from leaking in the pool while a game runs.
    pub fn evict(&self, key: &str) -> bool {
        let removed = self.0.lock().unwrap().remove(key).map(|entry| entry.pads);
        match removed {
            Some(pads) => {
                self.stop_removed(vec![pads]);
                true
            }
            None => false,
        }
    }
    /// Unplugs and evicts every controller session belonging to `client_uuid` across all roles.
    pub fn unplug_device(&self, client_uuid: &str) {
        let prefix = format!("{client_uuid}:");
        let keys: Vec<String> = self
            .0
            .lock()
            .unwrap()
            .keys()
            .filter(|k| k.starts_with(&prefix))
            .cloned()
            .collect();
        for key in keys {
            self.evict(&key);
        }
    }
    /// Unplugs and evicts every controller session in the pool (called on unpair-all).
    pub fn unplug_all(&self) {
        let keys: Vec<String> = self.0.lock().unwrap().keys().cloned().collect();
        for key in keys {
            self.evict(&key);
        }
    }
    /// Whether a stream still holds any controller session; parked ones
    /// waiting for a reconnect do not count.
    pub fn in_use(&self) -> bool {
        self.0
            .lock()
            .unwrap()
            .values()
            .any(|entry| Arc::strong_count(&entry.pads) > 1)
    }
    /// Whether the pool holds any live, parked, or draining controller session.
    /// Used by the ENet control loop so parked virtual controllers keep the
    /// grace-period sweep armed instead of sleeping indefinitely.
    pub fn has_entries(&self) -> bool {
        !self.0.lock().unwrap().is_empty() || !self.1.lock().unwrap().is_empty()
    }
    /// The policy `key`'s controllers were made with.
    #[cfg(any(test, feature = "test-support"))]
    pub fn policy(&self, key: &str) -> Option<Policy> {
        self.0
            .lock()
            .unwrap()
            .get(key)
            .map(|entry| entry.policy.clone())
    }
    /// Whether [`Self::release_parked`] has anything to unplug: a parked
    /// controller session no stream holds and no key in `kept`, or one whose
    /// release got stuck.
    pub fn parked(&self, kept: &BTreeSet<String>) -> bool {
        self.reap_stopped();
        !self.1.lock().unwrap().is_empty()
            || self
                .0
                .lock()
                .unwrap()
                .iter()
                .any(|(key, entry)| Self::released(key, entry, kept))
    }
    fn released(key: &str, entry: &Entry, kept: &BTreeSet<String>) -> bool {
        Arc::strong_count(&entry.pads) == 1 && !kept.contains(key)
    }
    /// Unplug the parked controllers no stream holds, all at once within
    /// `timeout`, and return how many pads they had plugged in: a new
    /// Nucleus Co-op session does this before it plugs its players' pads,
    /// so a stream that ended no longer holds the first XInput slot (#56),
    /// and waits for XInput to show them gone (`pads::released`). Their
    /// clients get new ones when they reconnect. The ones under a key in
    /// `kept` stay: a pending launch's, prepared before its stream takes
    /// them.
    pub fn release_parked(&self, timeout: Duration, kept: &BTreeSet<String>) -> Result<u32> {
        let parked: Vec<Arc<GamepadThread>> = {
            let mut entries = self.0.lock().unwrap();
            let keys: Vec<String> = entries
                .iter()
                .filter(|(key, entry)| Self::released(key, entry, kept))
                .map(|(key, _)| key.clone())
                .collect();
            keys.iter()
                .filter_map(|key| entries.remove(key))
                .map(|entry| entry.pads)
                .collect()
        };
        let stuck = std::mem::take(&mut *self.1.lock().unwrap());
        let released = parked.len();
        let all: Vec<Arc<GamepadThread>> = stuck.into_iter().chain(parked).collect();
        let plugged = all.iter().map(|pads| pads.plugged_pads()).sum();
        for pads in &all {
            pads.request_stop();
        }
        let deadline = Instant::now() + timeout;
        let mut failed = None;
        let mut still = Vec::new();
        for pads in all {
            let left = deadline.saturating_duration_since(Instant::now());
            if let Err(error) = pads.stop_within(left) {
                failed.get_or_insert(error);
                still.push(pads);
            }
        }
        if !still.is_empty() {
            self.1.lock().unwrap().extend(still);
        }
        if let Some(error) = failed {
            return Err(error.context("a stream's parked controllers are still plugged in"));
        }
        if released > 0 {
            tracing::info!(
                streams = released,
                pads = plugged,
                "parked controllers released for the co-op helper"
            );
        }
        Ok(plugged)
    }
    pub fn expire(&self, app_running: bool) {
        self.reap_stopped();
        let mut expired = Vec::new();
        self.0.lock().unwrap().retain(|_, entry| {
            if Arc::strong_count(&entry.pads) > 1 {
                entry.idle = Instant::now();
            } else if !app_running && entry.idle.elapsed() >= GRACE {
                entry.pads.request_stop();
                expired.push(entry.pads.clone());
                return false;
            }
            true
        });
        if !expired.is_empty() {
            self.1.lock().unwrap().extend(expired);
        }
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        for entry in self.0.get_mut().unwrap().values() {
            drop(entry.pads.stop());
        }
    }
}

/// Client supplies only neutral arrivals, over its paired HTTPS launch request.
fn arrivals(value: &str) -> Result<Vec<Input>> {
    if value.len() > 1024 {
        bail!("controller preparation is too large");
    }
    if value.is_empty() {
        return Ok(vec![]);
    }
    let mut seen = 0u16;
    value
        .split(',')
        .map(|entry| {
            let fields = entry
                .split(':')
                .map(str::parse::<u32>)
                .collect::<std::result::Result<Vec<_>, _>>()?;
            if fields.len() != 4
                || fields[0] >= 16
                || !(1..=4).contains(&fields[1])
                || fields[2] > u16::MAX.into()
                || seen & (1 << fields[0]) != 0
            {
                bail!("invalid controller preparation");
            }
            seen |= 1 << fields[0];
            Ok(Input::Arrival {
                id: fields[0] as u8,
                kind: fields[1] as u8,
                capabilities: fields[2] as u16,
                buttons: fields[3],
            })
        })
        .collect()
}
/// The profiles prepared for this launch, including a reused session. Only a
/// newly created session needs unplugging if the launch fails before [`Self::keep`].
pub struct PreparedControllers {
    rollback: Option<(Shared, String)>,
    pub(crate) vhf_xbox: u32,
}

impl PreparedControllers {
    fn new(h: &Shared, launch: &Launch, created: bool) -> Self {
        Self {
            rollback: created.then(|| (h.clone(), key(launch))),
            vhf_xbox: 0,
        }
    }

    /// Commits the prepared controllers to the pending launch so dropping the guard keeps them.
    pub fn keep(mut self) {
        self.rollback = None;
    }
}

impl Drop for PreparedControllers {
    fn drop(&mut self) {
        if let Some((host, key)) = self.rollback.take() {
            host.controller_sessions.unplug(&key);
        }
    }
}

/// Builds an `rlControllers`-format specification from stock Moonlight's `gcmap` /
/// `remoteControllersBitmap` (and optional `psmap`) launch query parameters so
/// controllers reported as already attached can be pre-plugged before app startup.
pub fn stock_bitmap_spec(args: &std::collections::HashMap<String, String>) -> Option<String> {
    // Reject negative values (e.g. `gcmap=-1`) so a signed sentinel never explodes into 16 pads.
    let parse_mask = |key: &str| args.get(key).and_then(|v| v.parse::<u16>().ok());
    let mask = parse_mask("gcmap")
        .filter(|&m| m != 0)
        .or_else(|| parse_mask("remoteControllersBitmap"))
        .unwrap_or(0);
    if mask == 0 {
        return None;
    }
    let ps_mask = parse_mask("psmap").unwrap_or(0) & mask;
    let mut parts = Vec::new();
    for slot in 0..16u8 {
        if mask & (1 << slot) == 0 {
            continue;
        }
        // `1` = Xbox (`LI_CTYPE_XBOX`), `2` = PlayStation (`LI_CTYPE_PS`).
        let kind = if ps_mask & (1 << slot) != 0 { 2 } else { 1 };
        parts.push(format!("{slot}:{kind}:0:0"));
    }
    (!parts.is_empty()).then(|| parts.join(","))
}

/// Best-effort controller pre-attachment for stock Moonlight `gcmap` / `remoteControllersBitmap`.
/// Skips loopback test fixtures and dynamic host profiles (`auto`/`vhf`/`vigem`) when `psmap` is
/// absent (avoiding Xbox -> DualSense/Switch replug churn), and uses a short timeout so launches
/// without a virtual gamepad driver never stall for 12 s.
pub fn prepare_best_effort(
    h: &Shared,
    launch: &Launch,
    value: &str,
    has_psmap: bool,
) -> Result<Option<PreparedControllers>> {
    #[cfg(any(test, feature = "test-support"))]
    if h.reconnect_fixture().is_some() {
        return Ok(None);
    }
    let config = crate::stream::effective_config(h, launch)?;
    if !has_psmap
        && matches!(
            config.get("gamepad", "auto"),
            "auto" | "vhf" | "vigem" | "disabled"
        )
    {
        return Ok(None);
    }
    prepare_with_timeout(h, launch, value, Duration::from_millis(1200))
}

pub fn prepare(h: &Shared, launch: &Launch, value: &str) -> Result<Option<PreparedControllers>> {
    prepare_with_timeout(h, launch, value, Duration::from_secs(12))
}

fn prepare_with_timeout(
    h: &Shared,
    launch: &Launch,
    value: &str,
    timeout: Duration,
) -> Result<Option<PreparedControllers>> {
    let events = arrivals(value)?;
    if events.is_empty() {
        return Ok(None);
    }
    if events.iter().any(|e| {
        !launch
            .client
            .allows(butterpollo_input_policy::input::required_permission(e))
    }) {
        bail!("controller permission is required");
    }
    let config = crate::stream::effective_config(h, launch)?;
    if !Policy::resolve(&config)?.controller {
        bail!("controllers are disabled on the host");
    }
    let (pads, created) = acquire_for_checked(h, launch, &config)?;
    let mut prepared = PreparedControllers::new(h, launch, created);
    pads.activate();
    let mut mask = 0;
    for event in events {
        if let Input::Arrival { id, .. } = &event {
            mask |= 1 << id;
        }
        pads.send(event);
    }
    let ready = pads.wait_ready(mask, timeout);
    if ready {
        prepared.vhf_xbox = pads.prepared_vhf_xbox(mask);
    }
    pads.park();
    // Release our strong reference before returning an error so dropping `prepared` removes and stops
    // a newly created session instead of seeing `strong_count > 1`.
    drop(pads);
    if !ready {
        bail!("{}", not_ready(&launch.warnings.snapshot()));
    }
    Ok(Some(prepared))
}
/// What a launch says when its controllers did not appear in time. A missing
/// driver or USB/IP client has raised its own warning by then, and that
/// warning says what to install: a reconnect alone would only fail the same
/// way again (#80). The driver that could not be opened comes first, then the
/// one that keeps refusing the host's handle (#138), the DualSense that needs
/// USB/IP, and whatever else refused the controller.
fn not_ready(warnings: &[Warning]) -> String {
    let reason = [
        "input_gamepad",
        "input_gamepad_driver",
        "input_dualsense",
        "input_gamepad_injection",
    ]
    .iter()
    .find_map(|code| warnings.iter().find(|warning| warning.code == *code));
    match reason {
        Some(warning) => format!("Controller setup has not finished: {}", warning.message),
        None => "Controller setup has not finished. Reconnect to retry before launching the game."
            .into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use butterpollo_session::session::Role;

    #[test]
    fn another_clients_parked_controllers_are_released_when_a_client_connects() {
        let f = crate::state::test_support::Fixture::new();
        let paired = f.client(0);
        let launch = |uuid: &str, role| {
            let mut client = paired.clone();
            client.uuid = uuid.into();
            f.launch(client, role)
        };
        let (phone, tv, laptop) = (
            launch("phone", Role::Stream),
            launch("tv", Role::Stream),
            launch("laptop", Role::Stream),
        );
        let config = Config::default();
        let pool = Pool::default();
        let keys = |pool: &Pool| pool.0.lock().unwrap().keys().cloned().collect::<Vec<_>>();
        // The phone's stream ends while its game keeps running: its controllers park.
        let parked = pool.acquire(&phone, &config, false).unwrap();
        drop(parked);
        // The TV's controllers are still in use when the laptop connects.
        let tv_pads = pool.acquire(&tv, &config, false).unwrap();
        assert_eq!(keys(&pool), ["tv:Stream"]);
        let laptop_pads = pool.acquire(&laptop, &config, false).unwrap();
        assert_eq!(keys(&pool), ["laptop:Stream", "tv:Stream"]);
        // A client reconnecting still gets its own parked controllers back.
        let retained = Arc::as_ptr(&laptop_pads);
        drop(laptop_pads);
        let again = pool.acquire(&laptop, &config, false).unwrap();
        assert_eq!(Arc::as_ptr(&again), retained);
        assert_eq!(keys(&pool), ["laptop:Stream", "tv:Stream"]);
        drop((tv_pads, again));
    }

    /// A launch's controllers know whether its app starts through Steam: the default
    /// library's Steam Big Picture entry and a game the Steam import added do; the Desktop, an
    /// app that starts its own .exe and a Nucleus Co-op launch of the Steam game do not. The
    /// answer reaches the pool through [`acquire_for`], and the client's parked controllers are
    /// not handed to a launch with the other answer.
    #[test]
    fn controllers_know_whether_the_launch_starts_through_steam() {
        use butterpollo_session::{session::Seat, state::App, steam};
        let f = crate::state::test_support::Fixture::new();
        let game = steam::Game {
            appid: 570,
            name: "Dota 2".into(),
            app_type: "game".into(),
            installed: true,
            ..Default::default()
        };
        let mut imported = Vec::new();
        let settings = steam::Settings::from_config(&Config::default());
        assert!(steam::reconcile(
            &mut imported,
            &[&game],
            &settings,
            &Default::default(),
            &[]
        ));
        let own = serde_json::json!({"name": "Own game", "cmd": "C:\\Games\\Own\\game.exe"});
        f.host.apps.write().unwrap().extend(
            imported
                .into_iter()
                .chain([own])
                .map(|app| serde_json::from_value::<App>(app).unwrap()),
        );
        let launch_of = |name: &str| {
            let mut launch = f.launch(f.client(0), Role::Stream);
            launch.app_id = f
                .host
                .apps
                .read()
                .unwrap()
                .iter()
                .find(|app| app.name == name)
                .unwrap_or_else(|| panic!("the library has {name}"))
                .id();
            launch
        };
        let through_steam =
            |launch: &Launch| crate::stream::launched_through_steam(&f.host, launch);
        let desktop = launch_of("Desktop");
        let big_picture = launch_of("Steam Big Picture");
        assert!(through_steam(&big_picture));
        assert!(through_steam(&launch_of("Dota 2")));
        assert!(!through_steam(&desktop));
        assert!(!through_steam(&launch_of("Own game")));
        let mut coop = launch_of("Dota 2");
        coop.nucleus = Some(Seat {
            session: 1,
            slot: 0,
        });
        assert!(
            !through_steam(&coop),
            "The co-op helper starts the game itself"
        );
        let config = Config::default();
        let steam_app = |launch: &Launch| {
            let policy = f.host.controller_sessions.policy(&key(launch));
            policy.expect("the launch has controllers").steam_app
        };
        let first = acquire_for(&f.host, &big_picture, &config).unwrap();
        let first_ptr = Arc::as_ptr(&first);
        drop(first);
        assert!(steam_app(&big_picture));
        let second = acquire_for(&f.host, &desktop, &config).unwrap();
        assert_eq!(
            Arc::as_ptr(&second),
            first_ptr,
            "retained controllers update steam_app in place without tearing down the pad thread"
        );
        drop(second);
        assert!(!steam_app(&desktop), "policy updated in place");
    }

    /// #164 / H3: a running game's owner keeps its parked player-1 pad while reconnecting even
    /// if a guest device connects meanwhile, whereas a profile change unplugs the old pad before
    /// opening the replacement.
    #[test]
    fn running_app_owner_keeps_parked_controllers_when_guest_connects() {
        let f = crate::state::test_support::Fixture::new();
        let paired = f.client(0);
        let launch = |uuid: &str| {
            let mut client = paired.clone();
            client.uuid = uuid.into();
            f.launch(client, Role::Stream)
        };
        let owner = launch("owner");
        let guest = launch("guest");
        let mut config = Config::default();
        let owner_pads = acquire_for(&f.host, &owner, &config).unwrap();
        let owner_ptr = Arc::as_ptr(&owner_pads);
        drop(owner_pads);

        // Simulate a running game owned by "owner".
        let app: butterpollo_session::state::App =
            serde_json::from_value(serde_json::json!({"name": "Test"})).unwrap();
        *f.host.current_app.lock().unwrap() = Some(
            crate::process::RunningApp::with_environment(
                &app,
                BTreeMap::from([("SUNSHINE_CLIENT_UUID".into(), "owner".into())]),
            )
            .unwrap(),
        );
        let guest_pads = acquire_for(&f.host, &guest, &config).unwrap();
        let owner_reconnected = acquire_for(&f.host, &owner, &config).unwrap();
        assert_eq!(Arc::as_ptr(&owner_reconnected), owner_ptr);
        drop((guest_pads, owner_reconnected));

        // Changing a non-hardware policy setting (e.g. rumble forwarding) reuses the pad thread,
        // while changing `gamepad` profile stops the old thread before opening the new one.
        config
            .values
            .insert("forward_rumble".into(), "false".into());
        let same_thread = acquire_for(&f.host, &owner, &config).unwrap();
        assert_eq!(Arc::as_ptr(&same_thread), owner_ptr);
        // Hold a Weak handle so we prove the old pad thread was dropped even if the OS allocator
        // reuses its heap address for the replacement Arc.
        let old_thread = Arc::downgrade(&same_thread);
        drop(same_thread);

        config.values.insert("gamepad".into(), "vhf_xbox".into());
        let new_thread = acquire_for(&f.host, &owner, &config).unwrap();
        assert!(
            old_thread.upgrade().is_none(),
            "changing gamepad profile must drop the parked pad thread before opening a replacement"
        );
        drop(new_thread);
    }

    /// #56: a desktop stream's parked controller held XInput slot 0, and the
    /// background game that started next read it instead of the player's.
    #[test]
    fn parked_controllers_are_released_for_a_nucleus_launch_and_held_ones_stay() {
        let f = crate::state::test_support::Fixture::new();
        let paired = f.client(0);
        let launch = |uuid: &str| {
            let mut client = paired.clone();
            client.uuid = uuid.into();
            f.launch(client, Role::Stream)
        };
        let config = Config::default();
        let pool = Pool::default();
        let keys = |pool: &Pool| pool.0.lock().unwrap().keys().cloned().collect::<Vec<_>>();
        let none = BTreeSet::new();
        // The TV streams on; the phone's desktop stream ended and parked its
        // controller.
        let tv = pool.acquire(&launch("tv"), &config, false).unwrap();
        drop(pool.acquire(&launch("phone"), &config, false).unwrap());
        assert_eq!(keys(&pool), ["phone:Stream", "tv:Stream"]);
        assert!(pool.parked(&none));
        // No driver in the test: their threads never plugged a pad.
        assert_eq!(
            pool.release_parked(Duration::from_secs(5), &none).unwrap(),
            0
        );
        assert_eq!(keys(&pool), ["tv:Stream"]);
        assert!(pool.in_use());
        // The TV's held controller is nothing to release.
        assert!(!pool.parked(&none));
        // A pending launch's prepared controllers wait for its stream; they
        // stay. The TV's go once its stream ended.
        let laptop = launch("laptop");
        drop(pool.acquire(&laptop, &config, false).unwrap());
        let pending = BTreeSet::from([key(&laptop)]);
        assert!(!pool.parked(&pending));
        drop(tv);
        assert!(pool.parked(&pending));
        pool.release_parked(Duration::from_secs(5), &pending)
            .unwrap();
        assert_eq!(keys(&pool), ["laptop:Stream"]);
        // Acquiring controllers for another client spares `laptop:Stream` while pending.
        let tablet = launch("tablet");
        let _tablet = pool
            .acquire_keeping(&tablet, &config, false, &pending)
            .unwrap();
        assert_eq!(keys(&pool), ["laptop:Stream", "tablet:Stream"]);
        assert!(!pool.parked(&pending));
        drop(_tablet);
        pool.release_parked(Duration::from_secs(5), &none).unwrap();
        assert!(keys(&pool).is_empty());
    }

    #[test]
    fn a_launch_without_controllers_names_the_missing_driver_instead_of_a_reconnect() {
        use butterpollo_session::session::{EVENT_PERIOD, Warnings};
        let warnings = Warnings::default();
        assert_eq!(
            not_ready(&warnings.snapshot()),
            "Controller setup has not finished. Reconnect to retry before launching the game."
        );
        // A warning about something else is no reason controllers are missing.
        warnings.set("input_steam_deck", "the Deck arrives as a virtual pad");
        assert!(not_ready(&warnings.snapshot()).contains("Reconnect to retry"));
        // The forced DualSense without usbip-win2 raises both of these.
        warnings.event("input_gamepad_injection", "input failed", EVENT_PERIOD);
        warnings.set("input_dualsense", "Install usbip-win2 on the host");
        assert_eq!(
            not_ready(&warnings.snapshot()),
            "Controller setup has not finished: Install usbip-win2 on the host"
        );
        warnings.set("input_gamepad", "run setup again");
        assert_eq!(
            not_ready(&warnings.snapshot()),
            "Controller setup has not finished: run setup again"
        );
        warnings.clear("input_gamepad");
        warnings.set("input_gamepad_driver", "the driver keeps refusing");
        assert_eq!(
            not_ready(&warnings.snapshot()),
            "Controller setup has not finished: the driver keeps refusing"
        );
        warnings.clear("input_gamepad_driver");
        warnings.clear("input_dualsense");
        assert_eq!(
            not_ready(&warnings.snapshot()),
            "Controller setup has not finished: input failed"
        );
    }
    #[test]
    fn preparation_accepts_only_bounded_unique_neutral_arrivals() {
        assert_eq!(arrivals("0:2:33023:65535,1:4:256:1").unwrap().len(), 2);
        for bad in [
            "0:2:1:1,0:2:1:1",
            "16:2:1:0",
            "0:9:1:0",
            "0:2:65536:0",
            "0:2:0",
            "0:2:0:0:0",
            "-1:2:0:0",
        ] {
            assert!(arrivals(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn prepared_controllers_guard_unplugs_on_drop_and_unplug_device_clears_all_roles() {
        let f = crate::state::test_support::Fixture::new();
        let paired = f.client(0);
        let make = |uuid: &str, role| {
            let mut client = paired.clone();
            client.uuid = uuid.into();
            f.launch(client, role)
        };
        let phone_stream = make("phone", Role::Stream);
        let phone_input = make("phone", Role::InputOnly);
        let tv_stream = make("tv", Role::Stream);
        let config = Config::default();

        // A freshly created controller session is removed if its PreparedControllers guard drops.
        let (pads, created) = acquire_for_checked(&f.host, &phone_stream, &config).unwrap();
        assert!(created);
        let guard = PreparedControllers::new(&f.host, &phone_stream, created);
        drop(pads);
        drop(guard);
        assert!(
            !f.host
                .controller_sessions
                .0
                .lock()
                .unwrap()
                .contains_key(&key(&phone_stream))
        );

        // Calling `.keep()` retains the parked session; `unplug_device` clears all roles for that
        // device without touching another device's parked session.
        let (pads, created) = acquire_for_checked(&f.host, &phone_stream, &config).unwrap();
        assert!(created);
        let guard = PreparedControllers::new(&f.host, &phone_stream, created);
        guard.keep();
        drop(pads);
        // Re-acquiring the same key reports `created = false`.
        let (reused, created_again) = acquire_for_checked(&f.host, &phone_stream, &config).unwrap();
        assert!(!created_again);
        drop(reused);
        drop(PreparedControllers::new(
            &f.host,
            &phone_stream,
            created_again,
        ));
        // A failed launch must leave the previous owner's parked session intact.
        let (reused, created_again) = acquire_for_checked(&f.host, &phone_stream, &config).unwrap();
        assert!(!created_again);
        let input_pads = acquire_for(&f.host, &phone_input, &config).unwrap();
        let tv_pads = acquire_for(&f.host, &tv_stream, &config).unwrap();
        drop((reused, input_pads, tv_pads));

        f.host.controller_sessions.unplug_device("phone");
        let remaining: Vec<String> = f
            .host
            .controller_sessions
            .0
            .lock()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(remaining, vec!["tv:Stream".to_owned()]);

        f.host.controller_sessions.unplug_all();
        assert!(f.host.controller_sessions.0.lock().unwrap().is_empty());
    }

    #[test]
    fn acquire_wakes_registered_control_socket_for_abandoned_launch_expiry() {
        let f = crate::state::test_support::Fixture::new();
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender.connect(receiver.local_addr().unwrap()).unwrap();
        receiver.connect(sender.local_addr().unwrap()).unwrap();
        sender.set_nonblocking(true).unwrap();
        receiver.set_nonblocking(true).unwrap();
        let sender = Arc::new(sender);
        f.host.controller_sessions.set_wake(Arc::downgrade(&sender));

        let launch = f.launch(f.client(0x0020_0000), Role::Stream);
        let config = Config::default();
        let pads = acquire_for(&f.host, &launch, &config).unwrap();
        assert_eq!(
            receiver.recv(&mut [0u8; 4]).unwrap(),
            1,
            "initial acquire must wake a parked control worker"
        );
        drop(pads);

        // Reusing a parked entry also wakes the control worker.
        let reused = acquire_for(&f.host, &launch, &config).unwrap();
        assert_eq!(
            receiver.recv(&mut [0u8; 4]).unwrap(),
            1,
            "reusing a parked controller must wake a parked control worker"
        );
        drop(reused);
        f.host.controller_sessions.unplug_all();
    }

    #[test]
    fn stock_bitmap_spec_maps_gcmap_remote_controllers_bitmap_and_psmap() {
        let mut args = std::collections::HashMap::new();
        assert_eq!(stock_bitmap_spec(&args), None);

        args.insert("gcmap".into(), "0".into());
        assert_eq!(stock_bitmap_spec(&args), None);

        // Negative values must be rejected rather than sign-extended into 16 pads.
        args.insert("gcmap".into(), "-1".into());
        assert_eq!(stock_bitmap_spec(&args), None);

        // Single Xbox controller via gcmap.
        args.insert("gcmap".into(), "1".into());
        let spec = stock_bitmap_spec(&args).unwrap();
        let events = arrivals(&spec).unwrap();
        assert_eq!(events.len(), 1);
        assert!(matches!(events[0], Input::Arrival { id: 0, kind: 1, .. }));

        // Fallback to remoteControllersBitmap when gcmap=0, with psmap bit 1 marking PlayStation.
        args.insert("gcmap".into(), "0".into());
        args.insert("remoteControllersBitmap".into(), "3".into());
        args.insert("psmap".into(), "2".into());
        let spec = stock_bitmap_spec(&args).unwrap();
        let events = arrivals(&spec).unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0], Input::Arrival { id: 0, kind: 1, .. }));
        assert!(matches!(events[1], Input::Arrival { id: 1, kind: 2, .. }));
    }

    mod properties {
        use super::*;
        use proptest::prelude::*;
        use std::collections::BTreeMap;

        proptest! {
            /// What a client announces before launch arrives as written, once per controller.
            #[test]
            fn announced_controllers_round_trip(
                pads in proptest::collection::btree_map(0u8..16, (1u8..=4, any::<u16>(), any::<u32>()), 0..16)
            ) {
                let value = pads
                    .iter()
                    .map(|(id, (kind, caps, buttons))| format!("{id}:{kind}:{caps}:{buttons}"))
                    .collect::<Vec<_>>()
                    .join(",");
                let arrived: BTreeMap<_, _> = arrivals(&value)
                    .unwrap()
                    .into_iter()
                    .map(|event| match event {
                        Input::Arrival { id, kind, capabilities, buttons } => (id, (kind, capabilities, buttons)),
                        other => panic!("{other:?}"),
                    })
                    .collect();
                prop_assert_eq!(arrived, pads);
                if !value.is_empty() {
                    prop_assert!(arrivals(&format!("{value},{value}")).is_err(), "a controller twice");
                }
            }

            /// Anything else is refused or a valid list.
            #[test]
            fn any_preparation_is_valid_or_refused(value in r"([0-9:,+-]|\PC){0,40}") {
                if let Ok(events) = arrivals(&value) {
                    let mut seen = 0u32;
                    for event in events {
                        let Input::Arrival { id, kind, .. } = event else { panic!("{event:?}") };
                        prop_assert!(id < 16 && (1..=4).contains(&kind));
                        prop_assert!(seen & (1 << id) == 0);
                        seen |= 1 << id;
                    }
                }
            }
        }
    }
}
