//! The host-drawn couch menu's host wiring (`docs/couch-menu-design.md`
//! section 3.3): the filter on each control peer, the menu worker that draws
//! pages and runs actions, the video loop's overlay and `POST
//! /session/couch-menu`.
//!
//! The menu is GameStream only: the WebRTC transport has no control peer
//! here, so its sessions never open it.
//!
//! While the menu is closed the video loop does one atomic load per frame and
//! the control loop one branch per batch; nothing else runs.
pub(crate) mod items;

use crate::{
    locale as i18n,
    session_actions::{self, Failure},
    state::{Session, Shared},
};
use butterpollo_config::config::Config;
use butterpollo_input_policy::{
    couch_menu::{self as menu, Filter, Frame, Layout, Nav, chord::OpenWith},
    input::Input,
};
use butterpollo_media_policy::stream_preset;
use butterpollo_session::{
    couch_menu_model::{
        self, Action, Availability, Menu, Setting, Snapshot, Strings, Target, model::RadeonPage,
        render,
    },
    native::VIEW,
    session::Role,
    session_state::Refusal,
    state::Client,
};
use butterpollo_win_graphics::overlay::Overlay;
use butterpollo_win_io::input::Injector;
use rubylight_native_api::{
    error::ErrorCode, radeon::Value as ApiValue, session::State as ApiSessionState,
};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Condvar, Mutex, Weak, atomic::Ordering},
    time::{Duration, Instant},
};

/// How often an open menu redraws its status line.
const REFRESH: Duration = Duration::from_secs(1);
/// How long the menu may sit open without navigation before it closes
/// itself: long enough never to surprise, short enough not to burn a
/// stream's picture forever.
const IDLE_CLOSE: Duration = Duration::from_secs(120);
/// Navigation queued for the menu worker while it runs an action.
const NAV_QUEUE: usize = 32;

/// Why `role`'s session cannot show the menu, or `None` when it can.
pub(crate) fn refusal(role: Role, size: [u32; 2]) -> Option<String> {
    if role == Role::InputOnly {
        return Some("couch menu: an input-only session has no picture to draw it on".into());
    }
    Layout::for_stream(size[0], size[1])
        .err()
        .map(|small| small.to_string())
}

/// One control peer's menu filter, made for the peer's session.
#[derive(Default)]
pub struct PeerMenu {
    /// The session followed, by its menu state.
    shared: Option<Arc<menu::Shared>>,
    /// `None` when the session cannot have the menu or it is off.
    filter: Option<Filter>,
    /// The trigger configuration `filter` was constructed with.
    open_with: Option<OpenWith>,
    size: [u32; 2],
    /// The configuration revision the filter and refusal were read at.
    config_version: Option<u64>,
}

impl PeerMenu {
    /// Follows `s`, reading `config` only when the session is new. Returns
    /// true when it made a filter, so the caller registers its control wake.
    /// Callers with a configuration revision use [`PeerMenu::follow_at`], so
    /// a saved configuration is re-read mid-stream instead of at the next one.
    pub fn follow(&mut self, s: &Session, config: impl FnOnce() -> anyhow::Result<Config>) -> bool {
        self.follow_at(s, u64::MAX, config)
    }
    /// Like [`PeerMenu::follow`], but re-reads `config` whenever `version`
    /// (the host's configuration revision) differs from the one the filter
    /// and the stored refusal were read at: turning the menu or its triggers
    /// on or off in the console then applies to this stream, as a locale
    /// change already does in the worker.
    pub fn follow_at(
        &mut self,
        s: &Session,
        version: u64,
        config: impl FnOnce() -> anyhow::Result<Config>,
    ) -> bool {
        let mode = s.stream_mode();
        let size = [mode.width, mode.height];
        if self
            .shared
            .as_ref()
            .is_some_and(|shared| Arc::ptr_eq(shared, &s.couch_menu))
        {
            if size != self.size
                && let Some(filter) = &mut self.filter
            {
                self.size = size;
                filter.resize(size[0], size[1]);
                // A resize that makes the stream too small refuses the menu
                // here, without a config re-read: refuse alone does not
                // close an open menu, so close it on the spot.
                let reason = refusal(s.launch.role, size);
                let refused = reason.is_some();
                s.couch_menu.refuse(reason);
                if refused {
                    s.couch_menu.close();
                }
            }
            if self.config_version == Some(version) {
                return false;
            }
            self.config_version = Some(version);
            return self.read(s, config);
        }
        *self = Self {
            shared: Some(s.couch_menu.clone()),
            size,
            config_version: Some(version),
            ..Self::default()
        };
        self.read(s, config)
    }
    /// Reads what the stream allows now and makes (or drops) the filter to
    /// match, storing the refusal `request` follows. Returns true when it
    /// made a filter, so the caller registers its control wake.
    fn read(&mut self, s: &Session, config: impl FnOnce() -> anyhow::Result<Config>) -> bool {
        let mode = s.stream_mode();
        let size = [mode.width, mode.height];
        self.size = size;
        // Every way to open the menu turned off is the off state too: an
        // already-open menu would otherwise stay drawn (the worker draws
        // whatever the triggers now say) until its idle close.
        let mut nowhere_to_open = false;
        let mut made_filter = false;
        let reason = if s.launch.role == Role::InputOnly {
            self.filter = None;
            self.open_with = None;
            refusal(s.launch.role, size)
        } else {
            match config() {
                Err(error) => {
                    self.filter = None;
                    self.open_with = None;
                    tracing::warn!(error = %format!("{error:#}"), "couch menu: configuration unavailable; the menu is off for this stream");
                    Some("couch menu: the configuration did not load".into())
                }
                Ok(c) if !c.couch_menu() => {
                    self.filter = None;
                    self.open_with = None;
                    Some("couch menu: off for this stream (couch_menu)".into())
                }
                Ok(c) => {
                    let open_with = OpenWith::from_config(&c);
                    nowhere_to_open =
                        !open_with.controller && !open_with.keyboard && !open_with.touch;
                    // Preserve an existing filter when its triggers did not change
                    // so unrelated host config saves never wipe held/masked inputs
                    // or reset an open menu back to its main page.
                    if self.filter.is_none() || self.open_with != Some(open_with) {
                        self.filter = Some(Filter::new(
                            s.couch_menu.clone(),
                            open_with,
                            size[0],
                            size[1],
                        ));
                        self.open_with = Some(open_with);
                        made_filter = true;
                    } else if let Some(filter) = &mut self.filter {
                        filter.resize(size[0], size[1]);
                    }
                    refusal(s.launch.role, size)
                }
            }
        };
        let refused = reason.is_some();
        s.couch_menu.refuse(reason);
        // A second peer of the session can see another configuration.
        if refused || nowhere_to_open {
            s.couch_menu.close();
        }
        made_filter
    }
    /// When the filter wants an empty batch: a hold completing.
    pub(crate) fn next_due(&self) -> Option<Instant> {
        self.filter.as_ref()?.next_due()
    }
}

/// What the game side of a batch needs; the injector, or a fake in tests.
pub(crate) trait Game {
    fn release_all(&mut self);
    fn apply_all(&mut self, events: &[Input]) -> Vec<anyhow::Error>;
    fn pointer(&mut self) -> Option<(f32, f32)>;
}

impl Game for Injector {
    fn release_all(&mut self) {
        Injector::release_all(self);
    }
    fn apply_all(&mut self, events: &[Input]) -> Vec<anyhow::Error> {
        Injector::apply_all(self, events)
    }
    fn pointer(&mut self) -> Option<(f32, f32)> {
        self.pointer_in_stream()
    }
}

/// What one batch left for the control loop.
#[derive(Debug, Default)]
pub(crate) struct Batch {
    /// For the menu worker.
    pub nav: Vec<Nav>,
    /// A chord asked for a menu this session refuses: warn.
    pub refused: Option<String>,
    /// The menu's first open on this peer: its hint footer flashes.
    pub first_open: bool,
    /// A focus move or an accept (which may arm a confirm): the control
    /// loop asks the session for one haptic tick.
    pub tick: bool,
    /// From the injector.
    pub errors: Vec<anyhow::Error>,
}

/// Runs one batch through the peer's filter, then gives the game what it
/// kept. Kept events (the ones before an opening chord) are applied before
/// releasing everything the game holds, so keys pressed earlier in the same
/// batch as the chord are released too instead of staying stuck while the
/// menu is open. The injector is always called, even with no events, because
/// it flushes there.
pub(crate) fn apply_batch(
    menu: &mut PeerMenu,
    mut game: Option<&mut impl Game>,
    events: &mut Vec<Input>,
    now: Instant,
) -> Batch {
    let mut batch = Batch::default();
    let mut release_game = false;
    if let Some(filter) = &mut menu.filter {
        let out = filter.apply(now, events, || game.as_deref_mut()?.pointer());
        release_game = out.release_game;
        batch.nav = out.nav;
        batch.refused = out.refused;
        batch.first_open = out.first_open;
        batch.tick = batch.nav.iter().any(|nav| {
            matches!(
                nav,
                Nav::Up
                    | Nav::Down
                    | Nav::Left
                    | Nav::Right
                    | Nav::Accept
                    | Nav::PageUp
                    | Nav::PageDown
                    | Nav::Home
                    | Nav::End
            )
        });
    }
    if let Some(game) = game {
        batch.errors = game.apply_all(events);
        if release_game {
            game.release_all();
        }
    }
    batch
}

#[derive(Default)]
struct NavInbox {
    queue: VecDeque<Nav>,
    sender_dropped: bool,
    worker_exited: bool,
}

/// Bounded navigation mailbox between the control loop and one menu worker.
/// Coalesces consecutive pointer hovers and always preserves `Nav::Opened` and
/// `Nav::Closed` in chronological order even if the queue fills while a
/// blocking action runs.
#[derive(Default)]
struct NavChannel {
    inbox: Mutex<NavInbox>,
    wake: Condvar,
}

enum RecvNav {
    Item(Nav),
    Timeout,
    Disconnected,
}

struct NavSender(Arc<NavChannel>);

impl NavSender {
    /// Returns `false` if the worker has already exited and must be respawned.
    fn send(&self, navs: &[Nav]) -> bool {
        let mut inbox = self
            .0
            .inbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inbox.worker_exited {
            return false;
        }
        for &next in navs {
            if matches!(next, Nav::Hover { .. })
                && matches!(inbox.queue.back(), Some(Nav::Hover { .. }))
            {
                *inbox.queue.back_mut().unwrap() = next;
                continue;
            }
            let is_lifecycle = matches!(next, Nav::Opened | Nav::Closed);
            if inbox.queue.len() >= NAV_QUEUE {
                if !is_lifecycle {
                    continue;
                }
                if let Some(pos) = inbox
                    .queue
                    .iter()
                    .position(|queued| !matches!(queued, Nav::Opened | Nav::Closed))
                {
                    inbox.queue.remove(pos);
                } else {
                    inbox.queue.pop_front();
                }
            }
            inbox.queue.push_back(next);
        }
        self.0.wake.notify_one();
        true
    }
}

impl Drop for NavSender {
    fn drop(&mut self) {
        let mut inbox = self
            .0
            .inbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inbox.sender_dropped = true;
        self.0.wake.notify_one();
    }
}

struct NavReceiver(Arc<NavChannel>);

impl NavReceiver {
    fn try_recv(&self) -> Option<Nav> {
        self.0
            .inbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .queue
            .pop_front()
    }

    /// Drains stale navigation pressed while a blocking action ran, returning
    /// the last `Nav::Opened` or `Nav::Closed` transition (if any) so menu and
    /// frame state always resynchronize.
    fn drain_preserving_lifecycle(&self) -> Option<Nav> {
        let mut inbox = self
            .0
            .inbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut last_lifecycle = None;
        while let Some(queued) = inbox.queue.pop_front() {
            if matches!(queued, Nav::Opened | Nav::Closed) {
                last_lifecycle = Some(queued);
            }
        }
        last_lifecycle
    }

    fn recv(&self) -> Option<Nav> {
        let mut inbox = self
            .0
            .inbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if let Some(next) = inbox.queue.pop_front() {
                return Some(next);
            }
            if inbox.sender_dropped {
                return None;
            }
            inbox = self
                .0
                .wake
                .wait(inbox)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn recv_timeout(&self, timeout: Duration) -> RecvNav {
        let deadline = Instant::now() + timeout;
        let mut inbox = self
            .0
            .inbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if let Some(next) = inbox.queue.pop_front() {
                return RecvNav::Item(next);
            }
            if inbox.sender_dropped {
                return RecvNav::Disconnected;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return RecvNav::Timeout;
            }
            let (next_inbox, result) = self
                .0
                .wake
                .wait_timeout(inbox, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inbox = next_inbox;
            if result.timed_out() && inbox.queue.is_empty() && !inbox.sender_dropped {
                return RecvNav::Timeout;
            }
        }
    }

    fn mark_worker_exited(&self) {
        let mut inbox = self
            .0
            .inbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inbox.worker_exited = true;
    }
}

struct Worker {
    shared: Arc<menu::Shared>,
    nav: NavSender,
}

/// The menu workers of the control loop's sessions, by launch id: one per
/// session, so a second peer of the same session shares it.
#[derive(Default)]
pub(crate) struct Workers(HashMap<String, Worker>);

impl Workers {
    /// Sends `nav` to `s`'s worker, starting one when there is none or it
    /// ended.
    pub(crate) fn send(&mut self, h: &Shared, s: &Arc<Session>, nav: Vec<Nav>) {
        if nav.is_empty() {
            return;
        }
        let id = &s.launch.id;
        if let Some(worker) = self.0.get(id)
            && Arc::ptr_eq(&worker.shared, &s.couch_menu)
            && worker.nav.send(&nav)
        {
            return;
        }
        self.0.remove(id);
        let Some(worker) = spawn(h, s, &nav) else {
            return;
        };
        self.0.insert(id.clone(), worker);
    }
    /// Drops the workers of sessions `keep` refuses; each ends on its own.
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&str) -> bool) {
        self.0.retain(|id, _| keep(id));
    }
}

fn spawn(h: &Shared, s: &Arc<Session>, initial: &[Nav]) -> Option<Worker> {
    let channel = Arc::new(NavChannel::default());
    let sender = NavSender(channel.clone());
    let receiver = NavReceiver(channel);
    let _ = sender.send(initial);
    let locale = h.config.read().unwrap().get("locale", "en").to_owned();
    let (host, session, shared) = (h.clone(), Arc::downgrade(s), s.couch_menu.clone());
    match std::thread::Builder::new()
        .name("couch-menu".into())
        .spawn(move || run(&host, &session, &shared, &receiver, &locale))
    {
        Ok(_) => Some(Worker {
            shared: s.couch_menu.clone(),
            nav: sender,
        }),
        Err(error) => {
            tracing::error!(%error, "couch menu: the worker did not start; closing the menu");
            s.couch_menu.close();
            None
        }
    }
}

/// The menu's own strings and the labels of the registered rows, in the
/// host's language.
fn strings(locale: &str, registry: &[&dyn items::Item]) -> Result<Strings, String> {
    let strings = Strings::from_lookup(|path| i18n::catalogue(locale, path))?;
    for item in registry {
        // One bad label must not refuse the whole menu: snapshot falls
        // back to the item's key as its label.
        let path = couch_menu_model::items::label_path(item.key());
        match i18n::catalogue(locale, &path) {
            None => {
                tracing::warn!(path, "couch menu: item label is missing; using its key");
            }
            Some(label) => {
                if let Some(c) = menu::font::uncovered(&label) {
                    tracing::warn!(path, char = ?c, "couch menu: item label outside Latin-1; using its key");
                }
            }
        }
    }
    Ok(strings)
}

/// Free text (a command name, the status line) as the atlas can draw it:
/// punctuation mapped to ASCII, anything else uncovered becomes `?`
/// rather than silently drawing as one.
fn ascii_name(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\u{2014}' | '\u{2013}' | '\u{2022}' => out.push('-'),
            '\u{2026}' => out.push_str("..."),
            '\u{20ac}' => out.push_str("EUR"),
            '\u{2018}' | '\u{2019}' | '\u{201a}' | '\u{201b}' => out.push('\''),
            '\u{201c}' | '\u{201d}' | '\u{201e}' => out.push('"'),
            _ if menu::font::Font::has(c) => out.push(c),
            _ => out.push('?'),
        }
    }
    out
}

/// Ensures the shared overlay closes and drops its frame whenever the menu
/// worker exits (disconnect, session stop, startup refusal, or panic).
struct WorkerExitGuard<'a> {
    shared: &'a menu::Shared,
    navs: &'a NavReceiver,
}

impl Drop for WorkerExitGuard<'_> {
    fn drop(&mut self) {
        self.navs.mark_worker_exited();
        self.shared.close();
    }
}

/// The menu worker: waits while the menu is closed, draws pages while it is
/// open and runs the actions, which can block for seconds. It ends when the
/// control loop drops its sender or the session stops.
fn run(
    h: &Shared,
    session: &Weak<Session>,
    shared: &menu::Shared,
    navs: &NavReceiver,
    locale: &str,
) {
    let _exit_guard = WorkerExitGuard { shared, navs };
    let mut menu = match strings(locale, items::ITEMS) {
        Ok(strings) => Menu::new(strings),
        Err(reason) => {
            tracing::error!("{reason}; the couch menu is off for this stream");
            shared.refuse(Some(reason));
            shared.close();
            return;
        }
    };
    let mut shown: Option<Frame> = None;
    let mut digest: Option<u64> = None;
    let mut published_state: Option<u64> = None;
    let mut cache = SnapshotCache::default();
    let mut locale = locale.to_owned();
    let mut locale_version = h.config_version.load(Ordering::Acquire);
    let mut refresh_at = Instant::now();
    let mut last_activity = Instant::now();
    // Consume an initial queued event (typically Nav::Opened) if already sent;
    // otherwise draw an already-open menu before waiting.
    let mut nav = navs.try_recv();
    loop {
        let Some(s) = session.upgrade() else { return };
        if s.stopping() {
            shared.close();
            return;
        }
        let now = Instant::now();
        // A locale change applies from the next draw, not the next stream.
        let version = h.config_version.load(Ordering::Acquire);
        if version != locale_version {
            locale_version = version;
            let wanted = h.config.read().unwrap().get("locale", "en").to_owned();
            if wanted != locale
                && let Ok(strings) = strings(&wanted, items::ITEMS)
            {
                menu.set_strings(strings);
                locale = wanted;
                digest = None;
            }
        }
        // One page per iteration, for both the navigation and the draw.
        let open_at_top = menu::Shared::is_open(shared.load());
        let mut page = if open_at_top {
            Page::new(h, &s, shared, &locale, &mut cache)
        } else {
            None
        };
        match nav {
            Some(Nav::Opened) => {
                menu.reset_open();
                shown = None;
                digest = None;
                published_state = None;
                last_activity = now;
            }
            Some(Nav::Closed) => {
                menu.reset();
                shown = None;
                digest = None;
                published_state = None;
                last_activity = now;
            }
            Some(nav) if open_at_top => {
                last_activity = now;
                if let Some(current_page) = &page
                    && let Some(action) =
                        menu.nav(nav, now, &current_page.snap, &current_page.layout)
                {
                    if action == Action::Close {
                        shared.close();
                        menu.reset();
                        shown = None;
                        digest = None;
                        published_state = None;
                        page = None;
                    } else {
                        // "Working..." while the action runs.
                        current_page.draw(
                            &menu,
                            shared,
                            &mut shown,
                            &mut digest,
                            &mut published_state,
                        );
                        let result = act(h, &s, &action, menu.strings());
                        if let Err(failure) = &result {
                            tracing::warn!(?action, code = ?failure.code(), "couch menu: {}", failure.message());
                        }
                        menu.finish(result.map_err(|failure| failure.message().to_owned()));
                        // Navigation pressed while the action ran is stale:
                        // drop it, but preserve close/open lifecycle events so
                        // menu focus and frame state never get stuck stale.
                        match navs.drain_preserving_lifecycle() {
                            Some(Nav::Opened) => {
                                menu.reset_open();
                                shown = None;
                                digest = None;
                                published_state = None;
                            }
                            Some(Nav::Closed) => {
                                menu.reset();
                                shown = None;
                                digest = None;
                                published_state = None;
                            }
                            _ => {}
                        }
                        last_activity = Instant::now();
                        // Rebuild the page from live post-action state so toggled
                        // items (Night mode, Headphone surround, Privacy curtain,
                        // Stream preset, Radeon settings) reflect immediately.
                        page = if menu::Shared::is_open(shared.load()) {
                            Page::new(h, &s, shared, &locale, &mut cache)
                        } else {
                            None
                        };
                    }
                }
            }
            Some(_) => {
                last_activity = now;
            }
            None => {
                menu.tick(now);
            }
        }
        let open = menu::Shared::is_open(shared.load());
        let now = Instant::now();
        if open && now.duration_since(last_activity) >= IDLE_CLOSE {
            tracing::info!("couch menu: idle open; closing");
            shared.close();
            menu.reset();
            shown = None;
            digest = None;
            published_state = None;
        } else if open {
            if let Some(page) = &page {
                page.draw(&menu, shared, &mut shown, &mut digest, &mut published_state);
            }
            refresh_at = now + REFRESH;
        } else if shown.is_some() || published_state.is_some() {
            menu.reset();
            shown = None;
            digest = None;
            published_state = None;
        }
        drop(s);
        nav = if open {
            let due = menu
                .next_due()
                .map_or(refresh_at, |due| due.min(refresh_at));
            match navs.recv_timeout(due.saturating_duration_since(Instant::now())) {
                RecvNav::Item(nav) => Some(nav),
                RecvNav::Timeout => None,
                RecvNav::Disconnected => return,
            }
        } else {
            match navs.recv() {
                Some(nav) => Some(nav),
                None => return,
            }
        };
    }
}

/// The PC command list, re-read only when the configuration revision, the
/// device, or the running app generation changes, instead of cloning the
/// config and re-parsing the commands for every page.
#[derive(Default)]
struct SnapshotCache {
    key: Option<(u64, String, Option<String>)>,
    commands: Vec<String>,
}

/// Effective stream settings using the live paired client record so a
/// mid-stream device override (such as `stream_preset` or
/// `couch_menu_text_scale`) shows on the next draw instead of staying stuck on
/// the launch-time client snapshot.
fn live_effective_config(h: &Shared, s: &Session) -> Option<Config> {
    let effective = match client(h, s, "") {
        Ok(live) => {
            let mut launch = s.launch.clone();
            launch.client = live;
            crate::stream::effective_config(h, &launch)
        }
        Err(_) => crate::stream::effective_config(h, &s.launch),
    };
    effective.ok()
}

/// What a page is drawn from.
struct Page {
    snap: Snapshot,
    layout: Layout,
}

impl Page {
    /// `None` when the stream became too small: the menu is closed and
    /// refused then.
    fn new(
        h: &Shared,
        s: &Session,
        shared: &menu::Shared,
        locale: &str,
        cache: &mut SnapshotCache,
    ) -> Option<Self> {
        let mode = s.stream_mode();
        // The stream's settings as it resolves them now (host, device, app):
        // the preset row and the text-size scale read from here, so a saved
        // change shows from the next draw.
        let effective = live_effective_config(h, s);
        let scale = effective.as_ref().and_then(text_scale);
        match Layout::for_stream_with_scale(mode.width, mode.height, scale) {
            Ok(layout) => Some(Self {
                snap: snapshot(h, s, items::ITEMS, locale, cache, effective.as_ref()),
                layout,
            }),
            Err(small) => {
                tracing::warn!("{small}; closing the couch menu");
                shared.refuse(Some(small.to_string()));
                shared.close();
                None
            }
        }
    }
    fn draw(
        &self,
        menu: &Menu,
        shared: &menu::Shared,
        shown: &mut Option<Frame>,
        digest: &mut Option<u64>,
        published_state: &mut Option<u64>,
    ) {
        // An unchanged page is not rendered again unless the shared state moved
        // (e.g. closed and reopened externally, clearing the published frame).
        let current_state = shared.load();
        let now_digest = menu.lines_digest(&self.snap, &self.layout);
        if *digest == Some(now_digest) && shown.is_some() && *published_state == Some(current_state)
        {
            return;
        }
        let frame = render(menu, &self.snap, &self.layout);
        if (shown.as_ref() != Some(&frame) || *published_state != Some(current_state))
            && shared.publish(frame.clone())
        {
            *shown = Some(frame);
            *published_state = Some(shared.load());
        }
        *digest = Some(now_digest);
    }
}

/// The session's device as the console has it now, as the screen the session streams to: a
/// second screen's menu ends or disconnects its own stream, not the first screen's.
fn client(h: &Shared, s: &Session, not_paired: &str) -> Result<Client, Failure> {
    h.paired
        .read()
        .unwrap()
        .clients
        .iter()
        .find(|client| {
            client.enabled
                && client.uuid == butterpollo_session::state::device_uuid(&s.launch.client.uuid)
        })
        .cloned()
        .map(|client| {
            if client.uuid == s.launch.client.uuid {
                client
            } else {
                client.second_screen()
            }
        })
        .ok_or_else(|| Failure::new(ErrorCode::NotPaired, not_paired))
}

/// Runs a row's action with the same functions as the native API, checking
/// the device's permissions right before.
fn act(h: &Shared, s: &Session, action: &Action, strings: &Strings) -> Result<(), Failure> {
    let session_action = |action| {
        session_actions::session_action(h, &client(h, s, &strings.fail_not_paired)?, action)
    };
    match action {
        Action::Close => Ok(()),
        Action::Disconnect => session_action(session_actions::Action::Disconnect),
        Action::EndSession => session_action(session_actions::Action::End),
        Action::CloseGame => session_action(session_actions::Action::CloseGame),
        Action::Change {
            target: Target::Item,
            change,
        } => {
            let client = client(h, s, &strings.fail_not_paired)?;
            let item = items::find(items::ITEMS, &change.id)
                .ok_or_else(|| Failure::new(ErrorCode::InvalidRequest, &strings.fail_no_row))?;
            if item.needs_host_control() {
                session_actions::require_host_control(&client)?;
            }
            item.set(h, s, &client, change.value.clone())
        }
        Action::RunCommand { index, name } => {
            // The PC commands permission, as for the device's own stream menu.
            if !client(h, s, &strings.fail_not_paired)?.allows(1 << 20) {
                return Err(Failure::new(
                    ErrorCode::PermissionRequired,
                    &strings.fail_command_permission,
                ));
            }
            // Match against the atlas-transliterated display name so commands
            // containing punctuation or non-Latin-1 characters (e.g. `—`, `…`)
            // still resolve to their exact raw name for `pc_command`.
            let raw_name = {
                let config = h.config.read().unwrap().clone();
                crate::process::pc_command_names(h, &config)
                    .get(*index)
                    .filter(|raw| ascii_name(raw) == *name)
                    .cloned()
            };
            let run = raw_name
                .as_deref()
                .and_then(|raw| crate::process::pc_command(h, *index, Some(raw)))
                .ok_or_else(|| {
                    Failure::new(ErrorCode::InvalidRequest, &strings.fail_command_changed)
                })?;
            run.start().map_err(|error| {
                tracing::warn!(%error, command = %name, "couch menu PC command failed");
                Failure::new(ErrorCode::Internal, &strings.fail_command_start)
            })
        }
        Action::Change {
            target: Target::Radeon { gpu },
            change,
        } => {
            // The same gate as the native API's write: View, Host control,
            // and the owner of a streaming or suspended session.
            let client = radeon_gate(h, s, strings)?;
            let device = butterpollo_session::state::device_uuid(&client.uuid).to_owned();
            let (view, _) = crate::radeon_session::current_view(h);
            let Some(listed) = view.gpus.iter().find(|listed| listed.id == *gpu) else {
                return Err(
                    if view.state
                        == rubylight_native_api::radeon::ControlState::TemporarilyUnavailable
                    {
                        Failure::new(
                            ErrorCode::TemporarilyUnavailable,
                            view.message.clone().unwrap_or_else(|| {
                                "The graphics driver is not available. Try again in a moment."
                                    .into()
                            }),
                        )
                        .retry_after(5000)
                    } else {
                        Failure::new(ErrorCode::NotFound, "This host has no GPU with that id.")
                    },
                );
            };
            if !listed
                .settings
                .iter()
                .any(|setting| setting.id == change.id)
            {
                return Err(Failure::new(
                    ErrorCode::NotFound,
                    "This GPU has no such driver setting.",
                )
                .for_setting(&change.id));
            }
            if h.radeon.worker().is_none() {
                return Err(Failure::new(
                    ErrorCode::NotFound,
                    "This host has no driver settings controls.",
                ));
            }
            let value = match change.value.clone() {
                ApiValue::Bool(on) => butterpollo_win_graphics::radeon::model::Value::Bool(on),
                ApiValue::Integer(number) => {
                    butterpollo_win_graphics::radeon::model::Value::Int(number)
                }
                ApiValue::Choice(text) => {
                    butterpollo_win_graphics::radeon::model::Value::Choice(text)
                }
            };
            let result = h.radeon.apply(
                &device,
                *gpu,
                vec![butterpollo_win_graphics::radeon::Change {
                    id: change.id.clone(),
                    value,
                }],
            );
            // The session may have ended while the driver wrote: bring the
            // restore up to date, as the native API does after its write.
            h.session_tick();
            h.radeon.forget();
            match result {
                Ok(_) => Ok(()),
                Err(error) => Err(radeon_write_failure(&error)),
            }
        }
        Action::Change {
            target: Target::Preset,
            change,
        } => {
            // The device's own stream preset, as the device editor saves it:
            // the same validation, saved the same way, Host control first.
            let client = client(h, s, &strings.fail_not_paired)?;
            session_actions::require_host_control(&client)?;
            if change.id != stream_preset::SETTING {
                return Err(Failure::new(
                    ErrorCode::InvalidRequest,
                    &strings.fail_no_row,
                ));
            }
            let ApiValue::Choice(preset) = &change.value else {
                return Err(Failure::new(
                    ErrorCode::InvalidValue,
                    "stream_preset must be lowest_latency, balanced or reference",
                ));
            };
            let device = butterpollo_session::state::device_uuid(&client.uuid).to_owned();
            let mut paired = h.paired.write().unwrap();
            let mut next = paired.clone();
            butterpollo_session::device_overrides::set_device_stream_preset(
                &mut next, &device, preset,
            )
            .map_err(|error| Failure::new(ErrorCode::InvalidValue, format!("{error:#}")))?;
            next.save(&h.paired_path)
                .map_err(|error| Failure::internal("save the device preset", error))?;
            *paired = next;
            Ok(())
        }
        Action::RestoreRadeon { .. } => {
            let client = radeon_gate(h, s, strings)?;
            if h.radeon.worker().is_none() {
                return Err(Failure::new(
                    ErrorCode::NotFound,
                    "This host has no driver settings controls.",
                ));
            }
            let device = butterpollo_session::state::device_uuid(&client.uuid).to_owned();
            let result = h.radeon.restore_now(&device);
            h.radeon.forget();
            match result {
                Ok(report) if report.is_clean() => Ok(()),
                Ok(report) => {
                    let ids: Vec<&str> =
                        report.failed().map(|outcome| outcome.id.as_str()).collect();
                    Err(Failure::new(
                        ErrorCode::TemporarilyUnavailable,
                        format!(
                            "These settings could not be put back yet: {}. The host keeps them journaled and tries again.",
                            ids.join(", ")
                        ),
                    )
                    .retry_after(60_000))
                }
                Err(error) => {
                    tracing::error!(error = %format!("{error:#}"), "couch menu: the Radeon settings could not be restored");
                    Err(Failure::new(
                        ErrorCode::TemporarilyUnavailable,
                        format!("The Radeon settings could not be put back yet: {error:#}"),
                    )
                    .retry_after(60_000)
                    .with_detail(format!("{error:#}")))
                }
            }
        }
    }
}

/// The native API's Radeon write gate, for this menu's session: View and
/// Host control (reading needs View or Launch, writing needs View), and the
/// owner of a streaming or suspended session (`owner_check` there).
fn radeon_gate(h: &Shared, s: &Session, strings: &Strings) -> Result<Client, Failure> {
    let client = client(h, s, &strings.fail_not_paired)?;
    session_actions::require(&client, VIEW, "View streams")?;
    session_actions::require_host_control(&client)?;
    let snapshot = h.session_snapshot();
    match snapshot.state {
        ApiSessionState::Idle => Err(Refusal::NoSession.into()),
        _ if snapshot.owner.as_deref()
            != Some(butterpollo_session::state::device_uuid(&client.uuid)) =>
        {
            Err(Refusal::NotOwner.into())
        }
        ApiSessionState::Streaming | ApiSessionState::Suspended => Ok(client),
        _ => Err(Refusal::Busy.into()),
    }
}

/// A driver write's failure as the menu shows it, as the native API answers it.
fn radeon_write_failure(error: &butterpollo_win_graphics::radeon::WriteError) -> Failure {
    use butterpollo_win_graphics::radeon::ErrorKind;
    let failure = match error.kind {
        ErrorKind::InvalidValue => Failure::new(ErrorCode::InvalidValue, &error.message),
        ErrorKind::NotWritable => Failure::new(ErrorCode::NotWritable, &error.message),
        ErrorKind::DriverRejected => {
            Failure::new(ErrorCode::DriverRejected, &error.message).with_detail(error.to_string())
        }
        ErrorKind::Unavailable => Failure::new(ErrorCode::TemporarilyUnavailable, &error.message)
            .retry_after(5000)
            .with_detail(error.to_string()),
        ErrorKind::Journal => {
            tracing::error!(error = %error, "couch menu: the driver settings journal could not be written; nothing was changed");
            Failure::new(
                ErrorCode::Internal,
                format!(
                    "The host could not write its driver settings journal, so nothing was changed: {}",
                    error.message
                ),
            )
            .with_detail(error.to_string())
        }
    };
    match &error.id {
        Some(id) => failure.for_setting(id),
        None => failure,
    }
}

fn codec(codec: u32) -> &'static str {
    match codec {
        0 => "H.264",
        1 => "HEVC",
        2 => "AV1",
        3 => "PyroWave",
        _ => "video",
    }
}

/// The panel's text scale from the `couch_menu_text_scale` setting:
/// Automatic (None: the layout table's choice by stream size), or a forced
/// step of the table's 1..3 the layout still steps down from when the
/// stream cannot fit it. An unreadable name is Automatic, as a hand-edited
/// value the save validation refused is read leniently everywhere else.
fn text_scale(config: &Config) -> Option<u32> {
    match config.get("couch_menu_text_scale", "auto") {
        "small" => Some(1),
        "normal" => Some(2),
        "large" => Some(3),
        _ => None,
    }
}

/// The main page's status line and the registered rows that apply.
///
/// The Radeon page is the cached panel view (`current_view`), labels and
/// all, shown only to a device that may read it (View or Launch, as the
/// native API's read) and only while the driver lists a GPU: while it
/// recovers or is unavailable there is no page to show. The preset row is
/// the stream's effective preset; its write saves the device's own preset
/// for the next stream.
fn snapshot(
    h: &Shared,
    s: &Session,
    registry: &[&dyn items::Item],
    locale: &str,
    cache: &mut SnapshotCache,
    effective: Option<&Config>,
) -> Snapshot {
    let device = client(h, s, "").ok();
    let host_control = device
        .as_ref()
        .is_some_and(butterpollo_session::native::host_control);
    // The same list, in the same order, the device's own stream menu shows,
    // cached by configuration revision so a page costs no config clone
    // and no re-parse of the commands.
    let commands = match &device {
        Some(client) if client.allows(1 << 20) => {
            let app_generation = h
                .current_app
                .lock()
                .unwrap()
                .as_ref()
                .map(|app| app.generation.clone());
            let key = (
                h.config_version.load(Ordering::Acquire),
                client.uuid.clone(),
                app_generation,
            );
            if cache.key.as_ref() != Some(&key) {
                let config = h.config.read().unwrap().clone();
                cache.commands = crate::process::pc_command_names(h, &config)
                    .into_iter()
                    .map(|name| ascii_name(&name))
                    .collect();
                cache.key = Some(key);
            }
            cache.commands.clone()
        }
        _ => Vec::new(),
    };
    let items = registry
        .iter()
        .filter_map(|item| {
            let availability = item.available(h, s, device.as_ref());
            (availability != Availability::Hidden).then(|| Setting {
                id: item.key().to_owned(),
                label: i18n::catalogue(locale, &couch_menu_model::items::label_path(item.key()))
                    .unwrap_or_else(|| item.key().to_owned()),
                control: item.value(h, s, locale),
                availability,
                applies: item.applies(h, s),
                needs_host_control: item.needs_host_control(),
            })
        })
        .collect();
    let radeon = device
        .as_ref()
        .filter(|device| session_actions::require_view_or_launch(device).is_ok())
        .and_then(|_| {
            let (view, _) = crate::radeon_session::current_view(h);
            radeon_page(h, s, &view)
        });
    Snapshot {
        status: ascii_name(&format!(
            "{} {} {} Mb/s",
            s.stream_mode(),
            codec(s.config.codec.into()),
            s.bitrate.load(Ordering::Relaxed) / 1000
        )),
        host_control,
        radeon,
        preset: effective.and_then(preset_setting),
        items,
        commands,
    }
}

/// The Radeon page from the cached panel view, or `None` while no GPU is
/// listed (recovering, unsupported, driver busy). Settings keep the
/// driver's labels from the view; one the view has no label for shows its
/// id. The active `radeon_profile` of the stream's app is named.
fn radeon_page(h: &Shared, s: &Session, view: &crate::radeon_session::View) -> Option<RadeonPage> {
    let gpu = view.gpus.first()?;
    let settings = gpu
        .settings
        .iter()
        .map(|setting| {
            let label = view
                .labels
                .get(&setting.id)
                .cloned()
                .unwrap_or_else(|| setting.id.clone());
            Setting::from_radeon(setting, ascii_name(&label))
        })
        .collect();
    Some(RadeonPage {
        gpu: gpu.id,
        name: ascii_name(&gpu.name),
        profile: radeon_profile_name(h, s),
        settings,
    })
}

/// The `radeon_profile` the stream's app carries, by its label, if one
/// applies at the stream's frame rate.
fn radeon_profile_name(h: &Shared, s: &Session) -> Option<String> {
    let mode = s.stream_mode();
    let rounded = mode.fps_millihz.saturating_add(500) / 1000;
    let fps = (rounded > 0).then_some(rounded);
    crate::stream::launch_app(h, &s.launch)
        .and_then(|app| {
            butterpollo_media_policy::radeon_profile::selected(&app.extra, fps)
                .ok()
                .flatten()
        })
        .map(|selected| ascii_name(&selected.profile.label))
}

/// The stream preset row: the preset the stream's settings resolve to now,
/// over the table's choices. Its label is the one text the catalogue has
/// no key for yet.
fn preset_setting(config: &Config) -> Option<Setting> {
    let table = stream_preset::table();
    let selected = stream_preset::selected(config);
    let index = table
        .presets
        .iter()
        .position(|preset| preset.id == selected.id)?;
    Some(Setting {
        id: stream_preset::SETTING.to_owned(),
        label: "Stream preset".into(),
        control: couch_menu_model::Control::Choice {
            index,
            options: table
                .presets
                .iter()
                .map(|preset| rubylight_native_api::radeon::Choice {
                    value: preset.id.clone(),
                    label: preset.label.clone(),
                })
                .collect(),
        },
        availability: Availability::Ready,
        applies: couch_menu_model::Applies::NextStream,
        needs_host_control: true,
    })
}

/// The video loop's view of the menu: the overlay it gives the encoder.
#[derive(Default)]
pub(crate) struct VideoOverlay {
    state: u64,
    /// The encode size `overlay` was checked against.
    target: [u32; 2],
    /// The published panel while the menu is open.
    frame: Option<Arc<Frame>>,
    overlay: Option<Overlay>,
    /// The overlay changed: give it to the encoder and encode a new frame,
    /// not a repeat.
    pub dirty: bool,
}

impl VideoOverlay {
    /// One atomic load while nothing changed. The worker draws at the
    /// session's mode, which can differ from the `target` encode size (a mode
    /// the client just asked for, or one the encoder refused): a panel laid
    /// out for another size waits for a redraw. One laid out for this size
    /// that does not fit closes the menu.
    pub(crate) fn poll(&mut self, shared: &menu::Shared, target: [u32; 2]) {
        let state = shared.load();
        if state == self.state && target == self.target {
            return;
        }
        if state != self.state {
            self.state = state;
            self.frame = menu::Shared::is_open(state)
                .then(|| shared.frame())
                .flatten();
        }
        self.target = target;
        let overlay = self.frame.as_deref().and_then(|frame| {
            let overlay = Overlay::new(
                menu::Shared::revision(state),
                frame.origin,
                frame.size,
                frame.scale,
                frame.rgba.clone(),
            );
            match overlay.validate(target) {
                Ok(()) => Some(overlay),
                Err(error) if frame.target != target => {
                    tracing::debug!(error = %format!("{error:#}"), drawn = ?frame.target, "couch menu: the panel waits for a redraw at the stream's size");
                    None
                }
                Err(error) => {
                    tracing::error!(error = %format!("{error:#}"), "couch menu: the panel does not fit the stream; closing the menu");
                    shared.close();
                    None
                }
            }
        });
        if overlay != self.overlay {
            self.overlay = overlay;
            self.dirty = true;
        }
    }
    /// The overlay for an encoder of `target` size. After a rebuild to a new
    /// size the old panel may not fit; it is dropped until the worker draws
    /// one for the new size, or the stream goes back to the old one.
    pub(crate) fn for_encoder(&mut self, target: [u32; 2]) -> Option<Overlay> {
        if let Some(overlay) = &self.overlay
            && let Err(error) = overlay.validate(target)
        {
            tracing::warn!(error = %format!("{error:#}"), "couch menu: the panel waits for a redraw at the new size");
            self.overlay = None;
            // The next poll checks the panel again, whatever size it sees.
            self.target = [0, 0];
        }
        self.overlay.clone()
    }
    pub(crate) fn has_overlay(&self) -> bool {
        self.overlay.is_some()
    }
}

/// `POST /session/couch-menu`: opens or closes the menu in the caller's
/// stream. Returns whether it is open now.
pub fn request(h: &Shared, client: &Client, open: bool) -> Result<bool, Failure> {
    let s = own_stream(h, client)?;
    if !open {
        s.couch_menu.close();
        return Ok(false);
    }
    // The control peer stored what the stream allows as it started (off,
    // read-back, input-only, too small); until it connects the menu is
    // refused, so an open always has a filter and a worker behind it.
    s.couch_menu
        .open()
        .map_err(|reason| Failure::new(ErrorCode::TemporarilyUnavailable, reason))?;
    Ok(menu::Shared::is_open(s.couch_menu.load()))
}

/// The caller's live stream, a Stream before a monitor or input session: what the couch menu
/// acts on.
fn own_stream(h: &Shared, client: &Client) -> Result<Arc<Session>, Refusal> {
    let sessions = h.sessions.lock().unwrap();
    let mut live = sessions
        .active
        .values()
        .filter(|s| !s.stopping())
        .peekable();
    if live.peek().is_none() {
        return Err(Refusal::NoSession);
    }
    let mut own: Vec<_> = live
        .filter(|s| s.launch.client.uuid == client.uuid)
        .collect();
    own.sort_by_key(|s| match s.launch.role {
        Role::Stream => 0u8,
        Role::RemoteMonitor => 1,
        Role::InputOnly => 2,
    });
    own.first().map(|s| Arc::clone(s)).ok_or(Refusal::NotOwner)
}

#[cfg(test)]
mod tests;
