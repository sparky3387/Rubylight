//! Continue here: the running game's stream moves to the device that asks for it.
//!
//! `POST /session/continue-here` ends the other devices' plain streams through the same path as
//! their own Disconnect, so the game keeps running, and the caller then starts its stream with
//! the normal resume. Only this explicit press ever displaces a stream; a client's recovery never
//! does. The running game's owner becomes the caller right away, so the displaced device's
//! `/serverinfo` reports no game of its own and even an older client's recovery stops.
//!
//! What stays: Nucleus Co-op and background streams, Input-only and Remote Monitor sessions, the
//! caller's own streams. A stream guests watch is refused, not ended.
//!
//! The displaced device's virtual display stays until the new stream runs, so the monitors do not
//! change twice and a failed start leaves that device able to come back. Once the new stream runs
//! it goes without waiting out the grace period, and Windows moves the game's windows to the
//! display that remains.
//!
//! A press whose stream never comes ends after [`CLAIM_KEPT`], or at once when its launch is
//! refused: the game goes back to its previous owner, still running, nothing says it moved any
//! more, and close-on-disconnect waits for [`Back`] before it counts that device as gone.
use crate::session_control::locked;
use crate::state::{Host, Shared};
use butterpollo_session::{
    native::{Holder, SessionSnapshot},
    session_state::Refusal,
    state::Client,
};
use rubylight_native_api::session::{MovedTo, State};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// How long a displaced device can read where its stream went.
const MOVED_KEPT: Duration = Duration::from_secs(120);
/// How long the pressing device has to reach the host's launch. A second press waits this out,
/// and an unused press gives the game back to its previous owner after it. A launch that is
/// pending holds the press longer, up to the launch's own limit (`session::CLAIM_LIMIT`).
const CLAIM_KEPT: Duration = Duration::from_secs(15);
/// How long a device has to come back after a failed press, whatever the disconnect grace says:
/// that one is about displays, 3 s by default and hours or forever with its revert turned off. A
/// person has to read that the game came back and answer before close-on-disconnect applies.
const BACK_KEPT: Duration = Duration::from_secs(60);

/// Why a press changed nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refused {
    Session(Refusal),
    /// Guests watch the stream it would end.
    GuestsWatching,
    /// The caller's own launch of this game would be refused, with this reason.
    Launch(String),
}
impl From<Refusal> for Refused {
    fn from(refusal: Refusal) -> Self {
        Self::Session(refusal)
    }
}

struct Note {
    device: String,
    /// The game that moved: when it is gone, nothing moved any more.
    generation: String,
    since_unix_ms: u64,
    at: Instant,
}

/// A press whose stream has not started yet.
#[derive(Clone)]
struct Claim {
    to: String,
    name: String,
    previous_owner: String,
    /// Where the game was: the launch that follows a press records its own display at once.
    previous_display: Option<String>,
    /// It started a stream of its own since the press: see [`Late::owner_returned`].
    owner_returned: bool,
    generation: String,
    until: Instant,
    displaced: BTreeSet<String>,
}

/// A press that failed: its previous owner may still come back to this game.
struct Back {
    generation: String,
    until: Instant,
}

/// A press that ended before its stream came. If it still comes, the displays it displaced go
/// as they would have on time.
#[derive(Clone)]
struct Late {
    to: String,
    name: String,
    previous_owner: String,
    /// It streamed or started launching since: the game is not taken from it any more, also if
    /// its stream is down for a moment when the late one comes.
    owner_returned: bool,
    generation: String,
    displaced: BTreeSet<String>,
    at: Instant,
}

#[derive(Default)]
struct Inner {
    notes: BTreeMap<String, Note>,
    claim: Option<Claim>,
    /// Displaced devices whose kept display goes now that the new stream runs.
    release: BTreeSet<String>,
    back: Option<Back>,
    late: Option<Late>,
}
impl Inner {
    fn forget_notes(&mut self, displaced: &BTreeSet<String>) {
        for device in displaced {
            self.notes.remove(device);
        }
    }
}

/// What the host remembers of moved streams.
#[derive(Default)]
pub struct Moves(Mutex<Inner>);
impl Moves {
    /// Where `device`'s stream went, while that is still news.
    pub fn note_for(&self, device: &str) -> Option<MovedTo> {
        let mut inner = locked(&self.0);
        inner.notes.retain(|_, note| note.at.elapsed() < MOVED_KEPT);
        inner.notes.get(device).map(|note| MovedTo {
            device: note.device.clone(),
            since_unix_ms: note.since_unix_ms,
        })
    }
    /// `device` starts a stream of its own, or asks for the game: its old move is over.
    pub fn forget(&self, device: &str) {
        let mut inner = locked(&self.0);
        inner.notes.remove(device);
        inner.release.remove(device);
        if let Some(late) = &mut inner.late {
            late.displaced.remove(device);
            late.owner_returned |= late.previous_owner == device;
        }
        if let Some(claim) = &mut inner.claim {
            claim.displaced.remove(device);
            claim.owner_returned |= claim.previous_owner == device;
        }
    }
    /// `device`'s launch was refused and it has no stream or launch: it did not come back after
    /// all, so a press's stream that comes still takes the game.
    fn owner_stayed_away(&self, device: &str) {
        let mut inner = locked(&self.0);
        if let Some(late) = inner
            .late
            .as_mut()
            .filter(|late| late.previous_owner == device)
        {
            late.owner_returned = false;
        }
        if let Some(claim) = inner
            .claim
            .as_mut()
            .filter(|claim| claim.previous_owner == device)
        {
            claim.owner_returned = false;
        }
    }
    fn begin(&self, claim: Claim) {
        let mut inner = locked(&self.0);
        let since_unix_ms = unix_ms();
        for device in &claim.displaced {
            inner.notes.insert(
                device.clone(),
                Note {
                    device: claim.name.clone(),
                    generation: claim.generation.clone(),
                    since_unix_ms,
                    at: Instant::now(),
                },
            );
            inner.release.remove(device);
        }
        inner.back = None;
        inner.late = None;
        inner.claim = Some(claim);
    }
    /// An explicit End session: the device that left does not come back, so the window of a
    /// failed press no longer holds close-on-disconnect back.
    pub fn end_back_window(&self) {
        locked(&self.0).back = None;
    }
    /// The displays to release for moved streams.
    pub fn displays_to_release(&self) -> BTreeSet<String> {
        locked(&self.0).release.clone()
    }
    /// The displays a live press keeps through their grace: they go once its stream runs.
    pub fn displays_held(&self) -> BTreeSet<String> {
        locked(&self.0)
            .claim
            .as_ref()
            .map(|claim| claim.displaced.clone())
            .unwrap_or_default()
    }
    /// These displays are being released.
    pub fn released(&self, devices: &[String]) {
        let mut inner = locked(&self.0);
        for device in devices {
            inner.release.remove(device);
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn expire_claim(&self) {
        if let Some(claim) = &mut locked(&self.0).claim {
            claim.until = Instant::now();
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn expire_back(&self) {
        if let Some(back) = &mut locked(&self.0).back {
            back.until = Instant::now();
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn back_left(&self) -> Option<Duration> {
        locked(&self.0)
            .back
            .as_ref()
            .map(|back| back.until.saturating_duration_since(Instant::now()))
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn expire_notes(&self) {
        for note in locked(&self.0).notes.values_mut() {
            note.at = Instant::now() - MOVED_KEPT;
        }
    }
    #[cfg(any(test, feature = "test-support"))]
    pub fn expire_late(&self) {
        if let Some(late) = &mut locked(&self.0).late {
            late.at = Instant::now() - MOVED_KEPT;
        }
    }
}

fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_millis() as u64)
}

/// A stream launch by the device that pressed: refused, it ends the press at once.
pub struct Attempt<'a> {
    host: &'a Host,
    device: String,
    open: bool,
}
impl<'a> Attempt<'a> {
    /// `stream` is false for a launch that would not start the device's stream of the game.
    pub fn new(host: &'a Host, device: &str, stream: bool) -> Self {
        Self {
            host,
            device: device.to_owned(),
            open: stream,
        }
    }
    pub(crate) fn succeeded(mut self) {
        self.open = false;
    }
}
impl Drop for Attempt<'_> {
    fn drop(&mut self) {
        if self.open {
            self.host.launch_failed(&self.device);
        }
    }
}

impl Host {
    /// A device's name, as it was paired.
    pub(crate) fn device_name(&self, uuid: &str) -> Option<String> {
        self.paired
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clients
            .iter()
            .find(|client| client.uuid == butterpollo_session::state::device_uuid(uuid))
            .map(|client| client.name.clone())
    }
    /// Where `device`'s stream went, for its own `/session`. Nothing else asks once the game has
    /// ended, so this read ends the press of a game that is gone and drops what a move said of it.
    pub fn moved_note(&self, device: &str) -> Option<MovedTo> {
        self.live_claim();
        let generation = locked(&self.current_app)
            .as_ref()
            .map(|app| app.generation.clone());
        locked(&self.moves.0)
            .notes
            .retain(|_, note| Some(&note.generation) == generation.as_ref());
        self.moves.note_for(device)
    }
    /// Whether the running game is `device`'s: what `/serverinfo` reports to it alone.
    pub fn owns_game(&self, device: &str) -> bool {
        locked(&self.current_app)
            .as_ref()
            .is_some_and(|app| !app.background && app.owner == device)
    }
    /// Whether a failed press took `device`'s stream or display and the game is someone else's: it
    /// was told the game moved, and it did not. Over when the press's stream comes after all, or
    /// the device starts a stream of its own.
    pub fn press_failed(&self, device: &str) -> bool {
        if self.owns_game(device) {
            return false;
        }
        let generation = locked(&self.current_app)
            .as_ref()
            .map(|app| app.generation.clone());
        locked(&self.moves.0).late.as_ref().is_some_and(|late| {
            Some(&late.generation) == generation.as_ref()
                && late.at.elapsed() < MOVED_KEPT
                && late.displaced.contains(device)
        })
    }
    /// The press waiting for its stream. One whose game is gone is over: nothing moved.
    fn live_claim(&self) -> Option<Claim> {
        let generation = locked(&self.current_app)
            .as_ref()
            .map(|app| app.generation.clone());
        let mut inner = locked(&self.moves.0);
        if inner
            .claim
            .as_ref()
            .is_some_and(|claim| Some(&claim.generation) != generation.as_ref())
            && let Some(claim) = inner.claim.take()
        {
            tracing::info!(to = %claim.name, "the game the stream was moving with is gone");
            inner.forget_notes(&claim.displaced);
        }
        inner.claim.clone()
    }
    /// Whether a press waits for its stream.
    pub fn claim_live(&self) -> bool {
        self.live_claim().is_some()
    }
    /// Whether `device` pressed Continue here and its stream has not started yet.
    pub fn claimed_by(&self, device: &str) -> bool {
        self.live_claim().is_some_and(|claim| {
            butterpollo_session::state::device_uuid(&claim.to)
                == butterpollo_session::state::device_uuid(device)
        })
    }
    /// Whether another device than `device` pressed and its stream has not started yet.
    pub(crate) fn claimed_by_other(&self, device: &str) -> bool {
        self.live_claim().is_some_and(|claim| {
            butterpollo_session::state::device_uuid(&claim.to)
                != butterpollo_session::state::device_uuid(device)
        })
    }
    /// Whether the game must outlive having no stream (`streaming` says if it has one): a press
    /// waits for its stream, or the device a failed press took it from may still come back.
    pub fn game_awaited(&self, streaming: bool) -> bool {
        let claimed = self.claim_live();
        let generation = locked(&self.current_app)
            .as_ref()
            .map(|app| app.generation.clone());
        let mut inner = locked(&self.moves.0);
        inner.back = inner.back.take().filter(|back| {
            !streaming
                && Some(&back.generation) == generation.as_ref()
                && Instant::now() < back.until
        });
        claimed || inner.back.is_some()
    }
    /// The device another one can continue the game from: the one pressing Continue here until
    /// its stream runs, else the session's owner while it holds a plain stream or suspended, else
    /// the first plain stream, else this PC when the game was launched from the console. A Nucleus
    /// Co-op or background game has none.
    pub(crate) fn session_holder(&self, snapshot: &SessionSnapshot) -> Option<Holder> {
        let app_owner = locked(&self.current_app)
            .as_ref()
            .filter(|app| !app.background)
            .map(|app| app.owner.clone())?;
        if let Some(claim) = self.live_claim() {
            return Some(Holder {
                uuid: claim.to,
                device: claim.name,
            });
        }
        let streams = {
            let sessions = locked(&self.sessions);
            let mut streams = sessions.plain_streams();
            streams.append(&mut sessions.plain_launches());
            streams
        };
        let without_stream = matches!(
            snapshot.state,
            State::Suspended | State::Preparing | State::Launching
        );
        if let Some(uuid) = snapshot
            .owner
            .clone()
            .filter(|owner| without_stream || streams.contains_key(owner))
            .or_else(|| streams.keys().next().cloned())
        {
            let device = streams
                .get(&uuid)
                .cloned()
                .or_else(|| self.device_name(&uuid))?;
            return Some(Holder { uuid, device });
        }
        app_owner.is_empty().then(|| Holder {
            uuid: String::new(),
            device: crate::network::host_name(&self.config_snapshot()),
        })
    }
    /// The press: see the module's comment. Changes nothing when refused.
    pub fn continue_here(self: &Shared, caller: &Client) -> Result<(), Refused> {
        let _transition = self.transition()?;
        let device = caller.uuid.as_str();
        self.settle_move();
        // Two devices pressing at once: the first one wins until its stream runs. The winner
        // pressing again changes nothing: it must not become its own previous owner.
        match self.live_claim() {
            Some(claim) if claim.to == device => return Ok(()),
            Some(_) => return Err(Refusal::Busy.into()),
            None => {}
        }
        let (state, machine_owner) = self
            .with_session(|machine, _, _| (machine.state(), machine.owner().map(str::to_owned)));
        let another_launches = matches!(state, State::Preparing | State::Launching)
            && machine_owner.as_deref() != Some(device);
        if state == State::Stopping || another_launches {
            return Err(Refusal::Busy.into());
        }
        // Background games and co-op instances are separate from the host's running app.
        let (previous_owner, previous_display, generation, game, app_id) =
            locked(&self.current_app)
                .as_ref()
                .filter(|app| !app.background)
                .map(|app| {
                    (
                        app.owner.clone(),
                        app.display.clone(),
                        app.generation.clone(),
                        app.name.clone(),
                        app.id,
                    )
                })
                .ok_or(Refusal::NoSession)?;
        // The resume that follows would be refused with the other device's stream already gone.
        crate::nvhttp::check_background_mode(self, caller, app_id)
            .map_err(|error| Refused::Launch(format!("{error:#}")))?;
        let guests = self.webrtc_service().is_some_and(|svc| {
            svc.guests_status()
                .get("guests")
                .and_then(|v| v.as_array())
                .is_some_and(|a| !a.is_empty())
        });
        let retained: Vec<String> = locked(&self.app_display).keys().cloned().collect();
        // Who loses something to this press, and so reads where it went: a device with a plain
        // stream or a kept display. The machine's owner may be a co-op or background stream, and
        // the game's owner may have left long ago. No launch can add a stream while this holds
        // the launch lock.
        let mut displaced: BTreeSet<String> = {
            let sessions = locked(&self.sessions);
            if guests && sessions.plain_webrtc_of_other(device) {
                return Err(Refused::GuestsWatching);
            }
            let mut streams = sessions.plain_streams();
            streams.append(&mut sessions.plain_launches());
            streams.into_keys().collect()
        };
        displaced.extend(retained);
        displaced.remove("");
        displaced.remove(device);
        self.moves.forget(device);
        if displaced.is_empty() && previous_owner == device {
            return Ok(());
        }
        let names: Vec<String> = displaced
            .iter()
            .map(|uuid| self.device_name(uuid).unwrap_or_else(|| uuid.clone()))
            .collect();
        tracing::info!(
            from = %names.join(", "),
            to = %caller.name,
            %game,
            "the game's stream moves to the device that asked for it"
        );
        // The note first: a device that loses its stream finds out why, however soon it asks.
        self.moves.begin(Claim {
            to: device.to_owned(),
            name: caller.name.clone(),
            previous_owner,
            previous_display,
            owner_returned: false,
            generation,
            until: Instant::now() + CLAIM_KEPT,
            displaced,
        });
        if let Some(app) = locked(&self.current_app).as_mut() {
            app.owner = device.to_owned();
        }
        let _ = self.device_guests.guest_live(self, 0);
        self.device_guests.wake_sweeper();
        let canceled = locked(&self.sessions).stop_plain_streams_of_others(device);
        drop(canceled);
        self.with_session(|machine, facts, now| machine.disconnected(facts, now));
        Ok(())
    }
    /// Follow a press to its end: the new stream runs, or it never came and the game goes back to
    /// its previous owner. Runs under the launch lock.
    pub fn settle_move(&self) {
        let Some(claim) = self.live_claim() else {
            self.settle_late_arrival();
            return;
        };
        let (arrived, launching) = {
            let sessions = locked(&self.sessions);
            (
                sessions.plain_streams().contains_key(&claim.to),
                sessions.plain_launches().contains_key(&claim.to),
            )
        };
        if arrived {
            self.release_displaced(&claim.displaced);
            locked(&self.moves.0).claim = None;
            self.settings_follow(&claim.to, &claim.name);
            return;
        }
        if launching || Instant::now() < claim.until {
            return;
        }
        tracing::warn!(to = %claim.name, "the device that asked for the game never started its stream");
        self.give_back(claim);
    }
    /// The device that pressed had its launch refused: nothing will come of the press. Runs under
    /// the launch lock.
    pub fn launch_failed(&self, device: &str) {
        // An earlier launch of its own can still connect, or already did.
        let on_its_way = {
            let sessions = locked(&self.sessions);
            sessions.plain_streams().contains_key(device)
                || sessions.plain_launches().contains_key(device)
        };
        if !on_its_way {
            self.moves.owner_stayed_away(device);
        }
        let Some(claim) = self.live_claim().filter(|claim| claim.to == device) else {
            return;
        };
        if !on_its_way {
            tracing::warn!(to = %claim.name, "the launch of the device that asked for the game failed");
            self.give_back(claim);
        }
    }
    /// The stream that was pressed for runs, also a late one: these kept displays go now.
    fn release_displaced(&self, displaced: &BTreeSet<String>) {
        let retained = locked(&self.app_display);
        let mut inner = locked(&self.moves.0);
        let kept = displaced
            .iter()
            .filter(|device| retained.contains_key(*device))
            .cloned();
        inner.release.extend(kept);
    }
    /// The stream of the device the game moved to runs: its settings files are saved for it
    /// from now on ([`crate::game_settings::hand_over`]), the files read and written after the
    /// app's lock.
    fn settings_follow(&self, device: &str, name: &str) {
        // Only the game that moved: one started since by another launch has a swap of its own.
        let handle = locked(&self.current_app)
            .as_ref()
            .filter(|app| app.owner == device)
            .and_then(crate::process::RunningApp::settings_handle);
        if let Some(handle) = handle {
            crate::game_settings::hand_over(&handle, device, name);
        }
    }
    /// A press is over without its stream: the game is its previous owner's again, nothing says
    /// it moved, and that device has [`BACK_KEPT`] to come back. The stream may still arrive, a
    /// little late.
    fn give_back(&self, claim: Claim) {
        if let Some(app) = locked(&self.current_app)
            .as_mut()
            .filter(|app| app.generation == claim.generation && app.owner == claim.to)
        {
            app.owner = claim.previous_owner.clone();
            app.display = claim.previous_display.clone();
        }
        self.device_guests.wake_sweeper();
        let now = Instant::now();
        let mut inner = locked(&self.moves.0);
        inner.claim = None;
        inner.forget_notes(&claim.displaced);
        inner.back = Some(Back {
            generation: claim.generation.clone(),
            until: now + BACK_KEPT,
        });
        inner.late = Some(Late {
            to: claim.to,
            name: claim.name,
            previous_owner: claim.previous_owner,
            owner_returned: claim.owner_returned,
            generation: claim.generation,
            displaced: claim.displaced,
            at: now,
        });
    }
    /// The stream of a press that ended without it comes after all: the displays that press
    /// would have released go, instead of waiting out a grace that can last hours, and the game
    /// is that device's, so its own recovery finds it, and the previous owner reads where it went.
    /// Not once the previous owner came back: this stream then runs beside that one, since a game
    /// only moves from a device that returned when someone presses Continue here.
    fn settle_late_arrival(&self) {
        let generation = locked(&self.current_app)
            .as_ref()
            .map(|app| app.generation.clone());
        let Some(mut late) = ({
            let mut inner = locked(&self.moves.0);
            inner.late = inner.late.take().filter(|late| {
                Some(&late.generation) == generation.as_ref() && late.at.elapsed() < MOVED_KEPT
            });
            inner.late.clone()
        }) else {
            return;
        };
        let arrived = {
            let sessions = locked(&self.sessions);
            late.owner_returned |= sessions.plain_streams().contains_key(&late.previous_owner)
                || sessions.plain_launches().contains_key(&late.previous_owner);
            sessions.plain_streams().contains_key(&late.to)
        };
        if !arrived {
            if late.owner_returned
                && let Some(kept) = locked(&self.moves.0).late.as_mut()
            {
                kept.owner_returned = true;
            }
            return;
        }
        locked(&self.moves.0).late = None;
        self.release_displaced(&late.displaced);
        // The device that pressed was the previous owner too: its arrival counted above, so it
        // gets no note to itself.
        if late.owner_returned {
            return;
        }
        let stream = locked(&self.app_display)
            .get(&late.to)
            .map(|(lease, _)| lease.clone());
        if let Some(app) = locked(&self.current_app)
            .as_mut()
            .filter(|app| app.owner == late.previous_owner)
        {
            app.owner = late.to.clone();
            app.display = crate::display_session::display_of_new_owner(
                app.display.as_deref(),
                stream.as_deref(),
            );
        } else {
            return;
        }
        self.device_guests.wake_sweeper();
        self.settings_follow(&late.to, &late.name);
        locked(&self.moves.0).notes.insert(
            late.previous_owner,
            Note {
                device: late.name,
                generation: late.generation,
                since_unix_ms: unix_ms(),
                at: Instant::now(),
            },
        );
    }
}
