//! A co-op player's stream: its slot, its input and feedback, its game window
//! and audio, and the watch that ends it with its session.
use super::*;

/// A co-op launch's slot, shared by every copy of the launch
/// (`Launch::held`): the last copy dropped gives it back with
/// [`Registry::leave`]. That is an expired, replaced or failed launch at
/// once, a started one with its stream's session.
pub struct Held {
    host: Weak<Host>,
    seat: Seat,
    launch: String,
}
impl Held {
    pub fn new(host: &Shared, seat: Seat, launch: &str) -> Self {
        Self {
            host: Arc::downgrade(host),
            seat,
            launch: launch.into(),
        }
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        if let Some(h) = self.host.upgrade() {
            h.nucleus.leave(self.seat, &self.launch);
        }
    }
}

/// End the streams of co-op session `session`, only `device`'s when given:
/// pending launches are removed, running streams stop. The removed launches
/// are dropped after the sessions lock, so their slots are given back
/// outside it.
pub fn end_streams(h: &Host, session: u32, device: Option<&str>) {
    let canceled: Vec<_> = {
        let mut sessions = h.sessions.lock().unwrap();
        let matches = |launch: &Launch| {
            launch.nucleus.is_some_and(|seat| seat.session == session)
                && device.is_none_or(|device| launch.client.uuid == device)
        };
        let ids: Vec<String> = sessions
            .pending
            .values()
            .filter(|launch| matches(launch))
            .chain(
                sessions
                    .active
                    .values()
                    .map(|s| &s.launch)
                    .filter(|launch| matches(launch)),
            )
            .map(|launch| launch.id.clone())
            .collect();
        ids.iter()
            .flat_map(|id| sessions.request_stop(Some(id)))
            .collect()
    };
    if !canceled.is_empty() {
        tracing::info!(
            session,
            launches = canceled.len(),
            "Co-op helper: pending launches canceled"
        );
    }
    drop(canceled);
}

/// What a player's stream says when its session ended.
fn ended_text(session: &coop::Session, end: &End) -> String {
    let (title, what) = (
        &session.title,
        match session.kind {
            Kind::Coop => "co-op session",
            Kind::Background => "background stream",
        },
    );
    match end {
        End::Ended => format!("The {title} {what} was ended on the PC"),
        end => format!("The {title} {what} ended: {end}"),
    }
}

/// A co-op player's input and feedback. Its first controller drives its
/// slot's pad and nothing else: no event reaches the PC's desktop or a pad
/// of its own.
pub struct Player {
    pub instance: Arc<dyn Instance>,
    pub seat: Seat,
    pub device: String,
    /// The rumble setting of the player's stream.
    pub rumble: bool,
    /// The kinds of dropped input the player was told about.
    pub told: Vec<Dropped>,
}
impl Player {
    /// The player `launch` streams; None for any other launch, or once its
    /// session is gone.
    pub fn of(h: &Host, launch: &Launch, config: &Config) -> Option<Self> {
        let seat = launch.nucleus?;
        Some(Self {
            instance: h.nucleus.instance(seat.session)?,
            seat,
            device: launch.client.uuid.clone(),
            rumble: Policy::resolve(config).is_ok_and(|policy| policy.forward_rumble),
            told: Vec::new(),
        })
    }
    /// Drive the slot's pad with `event`. What the pad cannot take is
    /// dropped, and the stream says so once per kind.
    pub fn input(&mut self, event: Input, warnings: &Warnings) {
        let Err(dropped) = self.instance.input(&self.device, event) else {
            return;
        };
        let Some(limit) = dropped.limit() else {
            return;
        };
        if !self.told.contains(&dropped) {
            self.told.push(dropped);
            tracing::info!(
                session = self.seat.session,
                slot = self.seat.slot,
                "Co-op helper: {limit}"
            );
            warnings.set(dropped_code(dropped), limit);
        }
    }
    /// Release any held controller inputs on the player's pad slot.
    pub fn release_all(&self) {
        let _ = self.instance.input(&self.device, neutral_controller());
    }
    /// The slot's rumble and other feedback, for the player's controller 0.
    pub fn feedback(&self, h: &Host) -> Vec<PadReport> {
        h.nucleus.feedback(self.seat)
    }
    /// Whether feedback of `kind` goes to the device: rumble only where
    /// the stream's settings forward it.
    pub fn feedback_allowed(&self, kind: u16) -> bool {
        !matches!(kind, 0x010b | 0x5500 | 0x5503 | 0x5601) || self.rumble
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        self.release_all();
    }
}
pub(super) fn neutral_controller() -> Input {
    Input::Controller {
        id: 0,
        active: 0,
        buttons: 0,
        left_trigger: 0,
        right_trigger: 0,
        sticks: [0; 4],
    }
}
fn dropped_code(dropped: Dropped) -> &'static str {
    match dropped {
        Dropped::KeyboardMouse => "coop_keyboard_mouse",
        _ => "coop_second_controller",
    }
}

/// Ends a co-op player's stream once its session ends: a crash, a failed
/// start, the console's End or every player gone. It runs beside the
/// stream, never on it, and only for co-op launches.
pub struct Watch {
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Watch {
    /// None for a launch that is not a co-op player's.
    pub fn start(h: &Shared, s: &Arc<crate::state::Session>) -> Result<Option<Self>> {
        use std::sync::atomic::{AtomicBool, Ordering};
        let Some(seat) = s.launch.nucleus else {
            return Ok(None);
        };
        let stop = Arc::new(AtomicBool::new(false));
        let thread = std::thread::Builder::new().name("nucleus stream".into()).spawn({
            let (h, s, stop) = (h.clone(), s.clone(), stop.clone());
            move || {
                while !stop.load(Ordering::Acquire) && !s.stopping() {
                    let end = match h.nucleus.instance(seat.session) {
                        Some(instance) => instance
                            .end()
                            .map(|end| (instance.session(|s| ended_text(s, &end)), end)),
                        None => Some(("The co-op session is gone".into(), End::Ended)),
                    };
                    if let Some((text, end)) = end {
                        tracing::warn!(session = seat.session, slot = seat.slot, client = %s.launch.client.name, "Co-op helper: {text}");
                        s.launch.warnings.set("coop_ended", &text);
                        match end {
                            End::Crashed(_) | End::Failed(_) => s.fail(text),
                            End::Ended | End::Empty => s.stop(),
                        }
                        return;
                    }
                    std::thread::park_timeout(WATCH);
                }
            }
        })?;
        Ok(Some(Self {
            stop,
            thread: Some(thread),
        }))
    }
}
/// How long a dropped watch waits for its thread before abandoning it.
const WATCH_JOIN_BUDGET: Duration = Duration::from_secs(2);

impl Drop for Watch {
    fn drop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            // Bounded join, as the supervisor's workers: a watch stuck past the
            // budget is abandoned (and detached) rather than hanging its dropper.
            let started = Instant::now();
            while !thread.is_finished() && started.elapsed() < WATCH_JOIN_BUDGET {
                std::thread::sleep(Duration::from_millis(10));
            }
            if thread.is_finished() {
                if thread.join().is_err() {
                    tracing::error!("the co-op stream watch panicked");
                }
            } else {
                tracing::warn!(
                    "the co-op stream watch did not end within {:?}; it is left running",
                    WATCH_JOIN_BUDGET
                );
            }
        }
    }
}

/// The stream of a co-op launch: its player's game window at the stream's
/// size, once Nucleus Co-op shows it within `wait`. No display is prepared,
/// changed or kept. The capture follows a window Nucleus replaces; a window
/// that is gone is said loudly and never shown as another window or a
/// display.
pub fn prepare(
    h: &Shared,
    launch: &Launch,
    stream: &butterpollo_media_policy::rtsp::Negotiated,
    config: &Config,
    wait: Duration,
) -> Result<crate::display_session::StreamPreparation> {
    let seat = launch.nucleus.context("the launch has no co-op slot")?;
    let instance = h
        .nucleus
        .instance(seat.session)
        .ok_or_else(|| Refusal::unavailable("The co-op session ended: launch it again"))?;
    instance.resize(seat.slot, stream.display_size())?;
    // The display only picks the GPU the window is captured on.
    let display = butterpollo_win_graphics::capture::primary_display()
        .context("no display is on the desktop to capture the game window on")?;
    let first = match first_window_while(instance.as_ref(), seat.slot, &display, wait, || {
        if h.stop.load(std::sync::atomic::Ordering::Acquire) {
            return Some("The host is stopping".to_owned());
        }
        let live = {
            let sessions = h.sessions.lock().unwrap();
            sessions.pending.contains_key(&launch.id)
                || sessions
                    .active
                    .get(&launch.id)
                    .is_some_and(|s| !s.stopping())
        };
        if !live {
            return Some("The launch was canceled".to_owned());
        }
        let seated = instance.session(|s| {
            s.slots
                .get(seat.slot)
                .and_then(|slot| slot.seat.as_ref())
                .is_some_and(|seated| seated.device == launch.client.uuid)
        });
        if !seated {
            return Some("This device no longer holds its co-op slot".to_owned());
        }
        None
    }) {
        Ok(first) => first,
        Err(WindowWaitError::Canceled(reason)) => {
            return Err(Refusal::unavailable(reason).into());
        }
        Err(WindowWaitError::Failed(error)) => {
            return Err(
                match end_without_window(&h.nucleus, seat, instance.as_ref(), wait) {
                    Some(ended) => Refusal::unavailable(format!("{error:#}. {ended}")).into(),
                    None => error,
                },
            );
        }
    };
    tracing::info!(session = seat.session, slot = seat.slot, target = %first, "Co-op helper: streaming the player's game window");
    warn_audio(
        butterpollo_win_display::display::windows_build(),
        &launch.warnings,
    );
    crate::display_session::Ready::window(
        h,
        stream,
        config,
        first,
        Box::new(move || instance.capture_target(seat.slot, &display)),
        launch.warnings.clone(),
    )
}

/// The game audio a co-op player hears: its own slot's instance.
pub fn audio(h: &Host, seat: Seat) -> Result<AudioProcess> {
    h.nucleus
        .instance(seat.session)
        .context("the co-op session ended")?
        .audio(seat.slot)
}

/// The player's window follows the stream's new size.
pub fn resize(h: &Host, seat: Seat, size: (u32, u32)) -> Result<()> {
    h.nucleus
        .instance(seat.session)
        .context("the co-op session ended")?
        .resize(seat.slot, size)
}

/// Below the build with process loopback capture, the stream says it has
/// no audio of the player's own game.
pub fn warn_audio(build: Option<u32>, warnings: &Warnings) {
    if let Some(limit) = butterpollo_win_io::nucleus::session::audio_limit(build) {
        warnings.set("coop_audio", limit);
    }
}

/// The setting [`isolate`] marks a co-op player's stream with.
pub const PLAYER: &str = "nucleus_player";
/// A co-op player shares the PC with its user: the stream drives no
/// keyboard or mouse of the desktop, captures only its game's audio, moves
/// no window into focus and leaves the clipboard alone ([`player`]).
pub fn isolate(config: &mut Config) {
    config.values.insert(PLAYER.into(), "true".into());
    for (key, value) in butterpollo_session::background::FORCED {
        config.values.insert(key.into(), value.into());
    }
}
pub fn player(config: &Config) -> bool {
    config.boolean(PLAYER, false)
}

/// A running background stream whose game window did not come back within
/// `wait` ends: its game still runs without a window to stream (minimised,
/// or lost by the game), and the session would refuse every other
/// background launch until the game exits by itself (#56). Its device then
/// starts it again. One still starting goes on, and Nucleus Co-op's own
/// start timeout says why it fails. A co-op session goes on for the other
/// players. Returns what the launch answers then.
pub fn end_without_window(
    registry: &Registry,
    seat: Seat,
    instance: &dyn Instance,
    wait: Duration,
) -> Option<String> {
    let running = instance.session(|s| s.phase == Phase::Running && s.kind == Kind::Background);
    if !running {
        return None;
    }
    let end = End::Crashed(format!(
        "Player {}'s game window did not come back within {} s, so Rubylight closed the game; start the stream again",
        seat.slot + 1,
        wait.as_secs()
    ));
    let text = instance.session(|s| ended_text(s, &end));
    registry.end_with(seat.session, end);
    Some(text)
}

enum WindowWaitError {
    Canceled(String),
    Failed(anyhow::Error),
}

/// Slot `slot`'s first capture target, waiting up to `wait` for its window.
#[cfg(any(test, feature = "test-support"))]
pub fn first_window(
    instance: &dyn Instance,
    slot: usize,
    display: &str,
    wait: Duration,
) -> Result<String> {
    match first_window_while(instance, slot, display, wait, || None) {
        Ok(target) => Ok(target),
        Err(WindowWaitError::Canceled(reason)) => Err(Refusal::unavailable(reason).into()),
        Err(WindowWaitError::Failed(error)) => Err(error),
    }
}

fn first_window_while(
    instance: &dyn Instance,
    slot: usize,
    display: &str,
    wait: Duration,
    mut cancel_reason: impl FnMut() -> Option<String>,
) -> std::result::Result<String, WindowWaitError> {
    let deadline = Instant::now() + wait;
    loop {
        if let Some(end) = instance.end() {
            let text = instance.session(|s| ended_text(s, &end));
            return Err(WindowWaitError::Failed(Refusal::unavailable(text).into()));
        }
        if let Some(reason) = cancel_reason() {
            return Err(WindowWaitError::Canceled(reason));
        }
        match instance.capture_target(slot, display) {
            Ok(target) => return Ok(target),
            Err(error) if Instant::now() >= deadline => {
                return Err(WindowWaitError::Failed(
                    Refusal::unavailable(format!(
                        "{error:#}: the co-op helper showed no window for Player {} within {} s",
                        slot + 1,
                        wait.as_secs()
                    ))
                    .into(),
                ));
            }
            Err(_) => std::thread::sleep(WATCH),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn player_release_all_and_drop_send_neutral_controller_state() {
        let pc = Arc::new(fake::Pc::installed());
        let registry = Registry::new(pc.clone());
        let apps = vec![App {
            name: "Portal 2".into(),
            cmd: format!("\"{}\" -novid", fake::EXE),
            working_dir: String::new(),
            prep: Vec::new(),
            computed_id: None,
            aliases: Vec::new(),
            extra: BTreeMap::new(),
        }];
        let coop = registry.entries(&apps, "").remove(0);
        let client: Client = serde_json::from_value(serde_json::json!({
            "name": "Device A",
            "cert": "",
            "uuid": "A",
            "perm": butterpollo_session::state::PLAY_DEVICE_PERMISSION,
        }))
        .unwrap();
        let seat = registry
            .admit(Admission {
                launch: "a",
                client: &client,
                game: Game::Coop(&coop),
                size: (1920, 1080),
                config: &Config::default(),
                warnings: Default::default(),
                release_parked: &|| Ok(()),
                instances: None,
            })
            .unwrap();
        let mut player = Player {
            instance: registry.instance(seat.session).unwrap(),
            seat,
            device: "A".into(),
            rumble: true,
            told: Vec::new(),
        };
        let warnings = Warnings::default();
        player.input(
            Input::Controller {
                id: 0,
                active: 1,
                buttons: 0x1000,
                left_trigger: 200,
                right_trigger: 255,
                sticks: [10000, -10000, 5000, -5000],
            },
            &warnings,
        );
        player.release_all();
        drop(player);

        let inputs = pc.last().inputs.lock().unwrap().clone();
        assert_eq!(inputs.len(), 3);
        for &idx in &[1usize, 2usize] {
            assert_eq!(inputs[idx].0, seat.slot);
            assert!(matches!(
                inputs[idx].1,
                Input::Controller {
                    buttons: 0,
                    left_trigger: 0,
                    right_trigger: 0,
                    sticks: [0, 0, 0, 0],
                    ..
                }
            ));
        }
    }

    #[test]
    fn first_window_while_aborts_promptly_when_canceled_without_waiting_full_timeout() {
        let pc = Arc::new(fake::Pc::installed());
        let registry = Registry::new(pc.clone());
        let apps = vec![App {
            name: "Portal 2".into(),
            cmd: format!("\"{}\" -novid", fake::EXE),
            working_dir: String::new(),
            prep: Vec::new(),
            computed_id: None,
            aliases: Vec::new(),
            extra: BTreeMap::new(),
        }];
        let coop = registry.entries(&apps, "").remove(0);
        let client: Client = serde_json::from_value(serde_json::json!({
            "name": "Device A",
            "cert": "",
            "uuid": "A",
            "perm": butterpollo_session::state::PLAY_DEVICE_PERMISSION,
        }))
        .unwrap();
        let seat = registry
            .admit(Admission {
                launch: "a",
                client: &client,
                game: Game::Coop(&coop),
                size: (1920, 1080),
                config: &Config::default(),
                warnings: Default::default(),
                release_parked: &|| Ok(()),
                instances: None,
            })
            .unwrap();
        let instance = registry.instance(seat.session).unwrap();
        let started = Instant::now();
        let mut ticks = 0u32;
        let result = first_window_while(
            instance.as_ref(),
            seat.slot,
            "DISPLAY1",
            Duration::from_secs(30),
            || {
                ticks += 1;
                (ticks >= 2).then(|| "The launch was canceled".to_owned())
            },
        );
        assert!(matches!(
            result,
            Err(WindowWaitError::Canceled(ref reason)) if reason == "The launch was canceled"
        ));
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "must exit promptly on cancellation instead of waiting full timeout"
        );
    }
}
