//! Pure, zero-allocation state machine, single-owner gate, 8-sector stick/D-pad geometry,
//! and 2-second cancelable disconnect confirmation countdown for Nightjar's "Hold Start"
//! radial quick wheel, shared by Desktop and Android.
//!
//! Inspired by Moonlight V+'s Start-hold wheel and owner gate (qiin2333/moonlight-vplus, GPL-3.0).

/// Hold duration required to open the radial quick wheel when enabled.
pub const HOLD_DELAY_MS: u64 = 400;
/// Cancelable confirmation countdown before executing Disconnect.
pub const DISCONNECT_COUNTDOWN_MS: u64 = 2_000;
/// Stick radial magnitude required to highlight a sector from neutral.
pub const STICK_ACTIVATE_RADIUS: f32 = 0.42;
/// Stick radial magnitude below which an active selection returns to neutral (cancel).
pub const STICK_CANCEL_RADIUS: f32 = 0.28;
/// Analog D-pad / hat axis threshold required to select a direction.
pub const DPAD_THRESHOLD: f32 = 0.5;
/// Total number of sectors on the radial quick wheel.
pub const SECTOR_COUNT: usize = 8;

/// Identifier of a connected controller (SDL instance ID, Android `InputDevice` ID, etc.).
pub type ControllerId = u32;

const DPAD_UP: u8 = 1 << 0;
const DPAD_DOWN: u8 = 1 << 1;
const DPAD_LEFT: u8 = 1 << 2;
const DPAD_RIGHT: u8 = 1 << 3;

/// The 8 clockwise radial quick-wheel sectors starting at North (0 deg).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Sector {
    /// North (0 deg): open the Console Control Center / stream menu.
    ControlCenter = 0,
    /// North-East (45 deg): toggle controller mouse emulation.
    ControllerMouse = 1,
    /// East (90 deg): toggle the virtual PC keyboard.
    VirtualKeyboard = 2,
    /// South-East (135 deg): cycle or toggle the performance stats overlay.
    StatsOverlay = 3,
    /// South (180 deg): capture a local screenshot.
    Screenshot = 4,
    /// South-West (225 deg): save an instant-replay DVR clip.
    SaveClip = 5,
    /// West (270 deg): toggle microphone mute.
    MicMute = 6,
    /// North-West (315 deg): begin the cancelable 2-second disconnect countdown.
    Disconnect = 7,
}

impl Sector {
    /// All 8 sectors in clockwise order starting at North (index 0..8).
    pub const ALL: [Sector; SECTOR_COUNT] = [
        Sector::ControlCenter,
        Sector::ControllerMouse,
        Sector::VirtualKeyboard,
        Sector::StatsOverlay,
        Sector::Screenshot,
        Sector::SaveClip,
        Sector::MicMute,
        Sector::Disconnect,
    ];

    /// 0-based clockwise index (`0..SECTOR_COUNT`).
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Maps a 0-based sector index (`0..SECTOR_COUNT`) back to a [`Sector`].
    pub const fn from_index(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::ControlCenter),
            1 => Some(Self::ControllerMouse),
            2 => Some(Self::VirtualKeyboard),
            3 => Some(Self::StatsOverlay),
            4 => Some(Self::Screenshot),
            5 => Some(Self::SaveClip),
            6 => Some(Self::MicMute),
            7 => Some(Self::Disconnect),
            _ => None,
        }
    }

    /// Center angle of this sector in degrees clockwise from North (`0.0..360.0`).
    pub const fn angle_deg(self) -> f32 {
        (self as u8 as f32) * 45.0
    }

    /// Whether committing this sector opens the cancelable 2-second confirmation countdown
    /// instead of firing immediately.
    pub const fn requires_countdown(self) -> bool {
        matches!(self, Self::Disconnect)
    }

    /// Stable snake_case identifier for labels, telemetry, and UI wiring.
    pub const fn key(self) -> &'static str {
        match self {
            Self::ControlCenter => "control_center",
            Self::ControllerMouse => "controller_mouse",
            Self::VirtualKeyboard => "virtual_keyboard",
            Self::StatsOverlay => "stats_overlay",
            Self::Screenshot => "screenshot",
            Self::SaveClip => "save_clip",
            Self::MicMute => "mic_mute",
            Self::Disconnect => "disconnect",
        }
    }
}

/// Lifecycle phase of the Hold-Start radial wheel state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Phase {
    #[default]
    Idle,
    HoldPending,
    WheelOpen,
    DisconnectCountdown,
    SwallowUntilUp,
}

/// Action the caller must take when a Start button goes down.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StartDownAction {
    /// Feature disabled or another controller owns a pending hold: forward Start normally.
    Pass,
    /// Hold timer started: withhold Start from the host and open after [`HOLD_DELAY_MS`].
    HoldStart,
    /// Already pending, open, or swallowing: do not forward Start to the host.
    Swallow,
    /// Start press canceled an active disconnect countdown: swallow until Start release and hide UI.
    CancelCountdown,
}

/// Action the caller must take when a Start button is released (or a sector is directly picked).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StartUpAction {
    /// Start was not held back by the wheel: forward release normally.
    Pass,
    /// Released before [`HOLD_DELAY_MS`]: emit a short Start tap (down + up) to the host.
    Tap,
    /// Released on a valid immediate sector: hide wheel and execute the sector action.
    Commit(Sector),
    /// Released on [`Sector::Disconnect`]: transition to the 2-second cancelable countdown UI.
    StartDisconnectCountdown,
    /// Released at neutral (or canceled): close wheel cleanly without running an action.
    Cancel,
    /// Consumed silently (e.g. after dismiss or countdown cancel while Start remained held).
    Swallow,
}

/// Action produced by frame/timer polling (`RadialWheelState::poll`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PollAction {
    /// No timer transitioned.
    None,
    /// Hold timer expired while enabled: release held host inputs and show the radial wheel.
    OpenWheel,
    /// 2-second disconnect countdown elapsed without cancellation: disconnect the stream.
    DisconnectReady,
}

/// Pure, zero-allocation (`Copy`) state machine for the Hold-Start 8-sector radial quick wheel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RadialWheelState {
    phase: Phase,
    owner: Option<ControllerId>,
    selected_sector: Option<Sector>,
    hold_deadline_ms: u64,
    disconnect_deadline_ms: u64,
    dpad_mask: u8,
}

impl RadialWheelState {
    /// Creates an idle radial quick-wheel state machine.
    pub const fn new() -> Self {
        Self {
            phase: Phase::Idle,
            owner: None,
            selected_sector: None,
            hold_deadline_ms: 0,
            disconnect_deadline_ms: 0,
            dpad_mask: 0,
        }
    }

    pub const fn phase(&self) -> Phase {
        self.phase
    }

    pub const fn is_wheel_open(&self) -> bool {
        matches!(self.phase, Phase::WheelOpen)
    }

    pub const fn is_disconnect_countdown_active(&self) -> bool {
        matches!(self.phase, Phase::DisconnectCountdown)
    }

    pub const fn is_overlay_visible(&self) -> bool {
        matches!(self.phase, Phase::WheelOpen | Phase::DisconnectCountdown)
    }

    pub const fn owner(&self) -> Option<ControllerId> {
        self.owner
    }

    pub const fn is_owner(&self, candidate: ControllerId) -> bool {
        matches!(self.owner, Some(id) if id == candidate)
    }

    pub const fn selected_sector(&self) -> Option<Sector> {
        self.selected_sector
    }

    /// Remaining milliseconds before a pending hold opens the wheel (`0` unless `HoldPending`).
    pub const fn hold_remaining_ms(&self, now_ms: u64) -> u64 {
        if !matches!(self.phase, Phase::HoldPending) {
            return 0;
        }
        let remaining = self.hold_deadline_ms.saturating_sub(now_ms);
        if remaining > HOLD_DELAY_MS {
            HOLD_DELAY_MS
        } else {
            remaining
        }
    }

    /// Handles a Start button press for `candidate` at monotonic timestamp `now_ms`.
    /// When `enabled` is `false`, Start always passes straight through with zero delay
    /// (unless `candidate` is still being swallowed after a dismiss or countdown cancel).
    pub fn on_start_down(
        &mut self,
        enabled: bool,
        candidate: ControllerId,
        repeat: bool,
        now_ms: u64,
    ) -> StartDownAction {
        if self.phase == Phase::DisconnectCountdown {
            if !repeat {
                self.cancel_disconnect_countdown();
                self.phase = Phase::SwallowUntilUp;
                self.owner = Some(candidate);
                return StartDownAction::CancelCountdown;
            }
            return StartDownAction::Swallow;
        }
        if !enabled {
            if self.phase == Phase::SwallowUntilUp && self.owner == Some(candidate) {
                return StartDownAction::Swallow;
            }
            return StartDownAction::Pass;
        }
        if self.phase == Phase::Idle {
            if repeat {
                return StartDownAction::Pass;
            }
            self.owner = Some(candidate);
            self.phase = Phase::HoldPending;
            self.selected_sector = None;
            self.hold_deadline_ms = now_ms.saturating_add(HOLD_DELAY_MS);
            self.dpad_mask = 0;
            return StartDownAction::HoldStart;
        }
        if self.owner == Some(candidate) {
            return StartDownAction::Swallow;
        }
        // Another controller owns the wheel; swallow while open so no input leaks to the game.
        if self.phase == Phase::WheelOpen {
            StartDownAction::Swallow
        } else {
            StartDownAction::Pass
        }
    }

    /// Polls pending timers at monotonic timestamp `now_ms`.
    ///
    /// - During `HoldPending`: opens the wheel once `now_ms >= hold_deadline_ms` if `enabled`,
    ///   or dismisses cleanly to `SwallowUntilUp` if `enabled` turned false while holding.
    /// - During `DisconnectCountdown`: returns [`PollAction::DisconnectReady`] once
    ///   `now_ms >= disconnect_deadline_ms` and transitions back to [`Phase::Idle`].
    pub fn poll(&mut self, enabled: bool, now_ms: u64) -> PollAction {
        match self.phase {
            Phase::HoldPending => {
                if !enabled {
                    self.dismiss(true);
                    return PollAction::None;
                }
                if now_ms >= self.hold_deadline_ms {
                    self.phase = Phase::WheelOpen;
                    self.selected_sector = None;
                    self.hold_deadline_ms = 0;
                    self.dpad_mask = 0;
                    return PollAction::OpenWheel;
                }
                PollAction::None
            }
            Phase::DisconnectCountdown => {
                if self.poll_disconnect_countdown(now_ms) {
                    PollAction::DisconnectReady
                } else {
                    PollAction::None
                }
            }
            _ => PollAction::None,
        }
    }

    /// Explicit timer callback for event-driven hosts (e.g. Android `Handler.postDelayed`)
    /// invoked when [`HOLD_DELAY_MS`] elapses for `candidate`.
    ///
    /// Returns `true` if the state transitioned from [`Phase::HoldPending`] to [`Phase::WheelOpen`].
    pub fn on_hold_expired(&mut self, candidate: ControllerId) -> bool {
        if self.phase == Phase::HoldPending && self.owner == Some(candidate) {
            self.phase = Phase::WheelOpen;
            self.selected_sector = None;
            self.hold_deadline_ms = 0;
            self.dpad_mask = 0;
            return true;
        }
        false
    }

    /// Another button was pressed on `candidate` while Start was waiting for its hold timer
    /// (for example `Start + Select + LB + RB` Control Center chord). Releases ownership so
    /// the caller immediately replays Start down ahead of that button.
    pub fn on_chord(&mut self, candidate: ControllerId) -> bool {
        if self.phase == Phase::HoldPending && self.owner == Some(candidate) {
            self.phase = Phase::Idle;
            self.owner = None;
            self.selected_sector = None;
            self.hold_deadline_ms = 0;
            self.dpad_mask = 0;
            return true;
        }
        false
    }

    /// Handles a Start button release for `candidate` at monotonic timestamp `now_ms`.
    pub fn on_start_up(&mut self, candidate: ControllerId, now_ms: u64) -> StartUpAction {
        if self.owner != Some(candidate) {
            return if self.phase == Phase::WheelOpen {
                StartUpAction::Swallow
            } else {
                StartUpAction::Pass
            };
        }
        self.dpad_mask = 0;
        self.hold_deadline_ms = 0;
        match self.phase {
            Phase::HoldPending => {
                self.phase = Phase::Idle;
                self.owner = None;
                self.selected_sector = None;
                StartUpAction::Tap
            }
            Phase::WheelOpen => {
                let committed = self.selected_sector;
                self.phase = Phase::Idle;
                self.owner = None;
                self.selected_sector = None;
                match committed {
                    Some(sector) if sector.requires_countdown() => {
                        self.start_disconnect_countdown(now_ms);
                        StartUpAction::StartDisconnectCountdown
                    }
                    Some(sector) => StartUpAction::Commit(sector),
                    None => StartUpAction::Cancel,
                }
            }
            Phase::SwallowUntilUp => {
                self.phase = Phase::Idle;
                self.owner = None;
                self.selected_sector = None;
                StartUpAction::Swallow
            }
            Phase::Idle | Phase::DisconnectCountdown => StartUpAction::Pass,
        }
    }

    /// Updates the highlighted sector from raw joystick axes (`x` right positive, `y` down
    /// positive) while the wheel is open. Ignored while a digital D-pad key is held.
    ///
    /// Returns `true` if the highlighted sector changed.
    pub fn update_stick(&mut self, x: f32, y: f32) -> bool {
        if self.phase != Phase::WheelOpen || self.dpad_mask != 0 {
            return false;
        }
        let next = sector_for_stick(x, y, self.selected_sector);
        if next != self.selected_sector {
            self.selected_sector = next;
            return true;
        }
        false
    }

    /// Updates the highlighted sector from analog hat axes (`hat_x` right positive,
    /// `hat_y` down positive) while the wheel is open.
    ///
    /// Returns `true` if the highlighted sector changed.
    pub fn update_hat(&mut self, hat_x: f32, hat_y: f32) -> bool {
        if self.phase != Phase::WheelOpen {
            return false;
        }
        let next = sector_for_dpad(hat_x, hat_y);
        if next != self.selected_sector {
            self.selected_sector = next;
            return true;
        }
        false
    }

    /// Updates the highlighted sector from digital D-pad key presses while the wheel is open.
    /// Opposite directions held simultaneously cancel each other out.
    ///
    /// Returns `true` if the highlighted sector changed.
    pub fn update_dpad_key(
        &mut self,
        up: bool,
        down: bool,
        left: bool,
        right: bool,
        pressed: bool,
    ) -> bool {
        if self.phase != Phase::WheelOpen {
            return false;
        }
        let bit = (if up { DPAD_UP } else { 0 })
            | (if down { DPAD_DOWN } else { 0 })
            | (if left { DPAD_LEFT } else { 0 })
            | (if right { DPAD_RIGHT } else { 0 });
        if bit == 0 {
            return false;
        }
        if pressed {
            self.dpad_mask |= bit;
        } else {
            self.dpad_mask &= !bit;
        }
        let hx = if (self.dpad_mask & DPAD_RIGHT) != 0 {
            1.0
        } else {
            0.0
        } - if (self.dpad_mask & DPAD_LEFT) != 0 {
            1.0
        } else {
            0.0
        };
        let hy = if (self.dpad_mask & DPAD_DOWN) != 0 {
            1.0
        } else {
            0.0
        } - if (self.dpad_mask & DPAD_UP) != 0 {
            1.0
        } else {
            0.0
        };
        let next = sector_for_dpad(hx, hy);
        if next != self.selected_sector {
            self.selected_sector = next;
            return true;
        }
        false
    }

    /// Sets the highlighted sector directly (e.g. from mouse/touch hover) while the wheel is open.
    pub fn set_selected_sector(&mut self, sector: Option<Sector>) -> bool {
        if self.phase != Phase::WheelOpen {
            return false;
        }
        if sector != self.selected_sector {
            self.selected_sector = sector;
            return true;
        }
        false
    }

    /// Directly commits `sector` (e.g. from touch tap or mouse click) while the wheel is open.
    /// If Start is still held by a controller, transitions to `SwallowUntilUp` for immediate
    /// sectors or begins the 2-second countdown for [`Sector::Disconnect`].
    pub fn select_sector_directly(&mut self, sector: Sector, now_ms: u64) -> StartUpAction {
        if self.phase != Phase::WheelOpen {
            return StartUpAction::Pass;
        }
        if sector.requires_countdown() {
            self.start_disconnect_countdown(now_ms);
            StartUpAction::StartDisconnectCountdown
        } else {
            self.dismiss(true);
            StartUpAction::Commit(sector)
        }
    }

    /// Handles a cancel button press (B / Back / Escape) while the wheel or disconnect
    /// countdown is visible. Returns `true` if the overlay consumed the press.
    pub fn on_cancel_button(&mut self) -> bool {
        match self.phase {
            Phase::DisconnectCountdown => self.cancel_disconnect_countdown(),
            Phase::WheelOpen => {
                self.dismiss(true);
                true
            }
            _ => false,
        }
    }

    /// Begins the 2-second cancelable disconnect confirmation countdown.
    pub fn start_disconnect_countdown(&mut self, now_ms: u64) {
        self.phase = Phase::DisconnectCountdown;
        self.owner = None;
        self.selected_sector = Some(Sector::Disconnect);
        self.hold_deadline_ms = 0;
        self.dpad_mask = 0;
        self.disconnect_deadline_ms = now_ms.saturating_add(DISCONNECT_COUNTDOWN_MS);
    }

    /// Remaining milliseconds in the disconnect countdown, clamped to `[0, DISCONNECT_COUNTDOWN_MS]`.
    pub const fn disconnect_remaining_ms(&self, now_ms: u64) -> u64 {
        if !matches!(self.phase, Phase::DisconnectCountdown) {
            return 0;
        }
        let remaining = self.disconnect_deadline_ms.saturating_sub(now_ms);
        if remaining > DISCONNECT_COUNTDOWN_MS {
            DISCONNECT_COUNTDOWN_MS
        } else {
            remaining
        }
    }

    /// Elapsed progress fraction in `[0.0, 1.0]` for the disconnect countdown ring.
    pub fn disconnect_progress(&self, now_ms: u64) -> f32 {
        if !matches!(self.phase, Phase::DisconnectCountdown) {
            return 0.0;
        }
        let remaining = self.disconnect_remaining_ms(now_ms);
        (1.0 - (remaining as f32 / DISCONNECT_COUNTDOWN_MS as f32)).clamp(0.0, 1.0)
    }

    /// Checks whether the disconnect countdown has elapsed and transitions back to [`Phase::Idle`].
    pub fn poll_disconnect_countdown(&mut self, now_ms: u64) -> bool {
        if self.phase == Phase::DisconnectCountdown && now_ms >= self.disconnect_deadline_ms {
            self.phase = Phase::Idle;
            self.owner = None;
            self.selected_sector = None;
            self.disconnect_deadline_ms = 0;
            return true;
        }
        false
    }

    /// Cancels an active disconnect countdown cleanly.
    pub fn cancel_disconnect_countdown(&mut self) -> bool {
        if self.phase != Phase::DisconnectCountdown {
            return false;
        }
        self.phase = Phase::Idle;
        self.owner = None;
        self.selected_sector = None;
        self.disconnect_deadline_ms = 0;
        true
    }

    /// Dismisses the wheel or cancels any pending hold/countdown (e.g. on pause, focus loss,
    /// disconnect, or menu open). When `keep_swallowing_if_held` is `true` and Start was
    /// currently held, transitions to [`Phase::SwallowUntilUp`] so releasing Start later never leaks.
    pub fn dismiss(&mut self, keep_swallowing_if_held: bool) -> bool {
        let was_active = self.phase != Phase::Idle;
        if keep_swallowing_if_held
            && matches!(self.phase, Phase::HoldPending | Phase::WheelOpen)
            && self.owner.is_some()
        {
            self.phase = Phase::SwallowUntilUp;
        } else {
            self.phase = Phase::Idle;
            self.owner = None;
        }
        self.selected_sector = None;
        self.hold_deadline_ms = 0;
        self.dpad_mask = 0;
        self.disconnect_deadline_ms = 0;
        was_active
    }
}

/// Computes the 8-sector selection for a stick vector (`x` right positive, `y` down positive)
/// with inner hysteresis against `current`. Returns `None` inside the deadzone or on non-finite input.
pub fn sector_for_stick(x: f32, y: f32, current: Option<Sector>) -> Option<Sector> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    let mag = x.hypot(y);
    let threshold = if current.is_none() {
        STICK_ACTIVATE_RADIUS
    } else {
        STICK_CANCEL_RADIUS
    };
    if mag < threshold {
        return None;
    }
    Some(sector_from_vector(x, y))
}

/// Computes the 8-sector selection for D-pad/hat axes (`hat_x` right positive, `hat_y` down
/// positive). Returns `None` when centered or non-finite.
pub fn sector_for_dpad(hat_x: f32, hat_y: f32) -> Option<Sector> {
    if !hat_x.is_finite() || !hat_y.is_finite() {
        return None;
    }
    if hat_x.abs() < DPAD_THRESHOLD && hat_y.abs() < DPAD_THRESHOLD {
        return None;
    }
    Some(sector_from_vector(hat_x, hat_y))
}

/// Maps any non-zero vector (`x` right positive, `y` down positive) to one of the 8 clockwise
/// sectors starting at North (`x = 0, y = -1`, 0 deg).
pub fn sector_from_vector(x: f32, y: f32) -> Sector {
    // Angle clockwise from North (0, -1): atan2(x, -y) gives 0 at N, +90 at E, +/-180 at S, -90 at W.
    let mut angle_deg = f64::from(x).atan2(-f64::from(y)).to_degrees();
    if angle_deg < 0.0 {
        angle_deg += 360.0;
    }
    let idx = (((angle_deg + 22.5) / 45.0).floor() as usize) % SECTOR_COUNT;
    Sector::from_index(idx).unwrap_or(Sector::ControlCenter)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sectors_are_complete_ordered_and_copy_zero_alloc() {
        assert_eq!(Sector::ALL.len(), SECTOR_COUNT);
        for (i, sector) in Sector::ALL.iter().copied().enumerate() {
            assert_eq!(sector.index(), i);
            assert_eq!(Sector::from_index(i), Some(sector));
            assert_eq!(sector.angle_deg(), (i as f32) * 45.0);
            assert!(!sector.key().is_empty());
            assert_eq!(sector.requires_countdown(), sector == Sector::Disconnect);
        }
        assert_eq!(Sector::from_index(SECTOR_COUNT), None);

        // Compile-time check that the full state machine is `Copy` (zero heap allocations).
        let state = RadialWheelState::new();
        let copy = state;
        assert_eq!(state, copy);
    }

    #[test]
    fn disabled_passes_start_straight_through_with_zero_delay() {
        let mut wheel = RadialWheelState::new();
        assert_eq!(
            wheel.on_start_down(false, 1, false, 100),
            StartDownAction::Pass
        );
        assert_eq!(wheel.phase(), Phase::Idle);
        assert_eq!(wheel.on_start_up(1, 150), StartUpAction::Pass);
    }

    #[test]
    fn short_tap_passes_start_through_as_tap() {
        let mut wheel = RadialWheelState::new();
        assert_eq!(
            wheel.on_start_down(true, 7, false, 1_000),
            StartDownAction::HoldStart
        );
        assert_eq!(wheel.phase(), Phase::HoldPending);
        assert!(wheel.is_owner(7));
        assert_eq!(wheel.hold_remaining_ms(1_150), 250);
        assert_eq!(wheel.poll(true, 1_399), PollAction::None);

        // Release before 400 ms emits Tap and resets cleanly.
        assert_eq!(wheel.on_start_up(7, 1_399), StartUpAction::Tap);
        assert_eq!(wheel.phase(), Phase::Idle);
        assert_eq!(wheel.owner(), None);
    }

    #[test]
    fn chord_cancels_pending_hold_so_host_receives_chord() {
        let mut wheel = RadialWheelState::new();
        assert_eq!(
            wheel.on_start_down(true, 1, false, 500),
            StartDownAction::HoldStart
        );
        // Unrelated controller cannot cancel controller 1's hold.
        assert!(!wheel.on_chord(2));
        assert_eq!(wheel.phase(), Phase::HoldPending);

        // Owner presses Select/LB/RB chord -> hold cancels immediately.
        assert!(wheel.on_chord(1));
        assert_eq!(wheel.phase(), Phase::Idle);
        assert_eq!(wheel.owner(), None);
        // Subsequent Start release passes through normally to match replayed Start down.
        assert_eq!(wheel.on_start_up(1, 550), StartUpAction::Pass);
        assert_eq!(wheel.poll(true, 1_000), PollAction::None);
    }

    #[test]
    fn hold_opens_wheel_selects_all_8_sectors_and_commits_on_release() {
        let vectors = [
            (0.0_f32, -1.0_f32, Sector::ControlCenter),
            (0.8, -0.8, Sector::ControllerMouse),
            (1.0, 0.0, Sector::VirtualKeyboard),
            (0.8, 0.8, Sector::StatsOverlay),
            (0.0, 1.0, Sector::Screenshot),
            (-0.8, 0.8, Sector::SaveClip),
            (-1.0, 0.0, Sector::MicMute),
            (-0.8, -0.8, Sector::Disconnect),
        ];

        for (x, y, expected) in vectors {
            let mut wheel = RadialWheelState::new();
            assert_eq!(
                wheel.on_start_down(true, 3, false, 100),
                StartDownAction::HoldStart
            );
            assert_eq!(wheel.poll(true, 500), PollAction::OpenWheel);
            assert!(wheel.is_wheel_open());
            assert!(wheel.is_overlay_visible());

            assert!(wheel.update_stick(x, y));
            assert_eq!(wheel.selected_sector(), Some(expected));

            let up = wheel.on_start_up(3, 600);
            if expected == Sector::Disconnect {
                assert_eq!(up, StartUpAction::StartDisconnectCountdown);
                assert!(wheel.is_disconnect_countdown_active());
                assert!(wheel.is_overlay_visible());
            } else {
                assert_eq!(up, StartUpAction::Commit(expected));
                assert_eq!(wheel.phase(), Phase::Idle);
                assert!(!wheel.is_overlay_visible());
            }
        }
    }

    #[test]
    fn neutral_release_cancels_without_committing() {
        let mut wheel = RadialWheelState::new();
        wheel.on_start_down(true, 1, false, 0);
        assert!(wheel.on_hold_expired(1));
        assert!(wheel.update_stick(0.9, 0.0));
        assert_eq!(wheel.selected_sector(), Some(Sector::VirtualKeyboard));
        // Return inside cancel radius -> returns to neutral.
        assert!(wheel.update_stick(0.1, 0.0));
        assert_eq!(wheel.selected_sector(), None);
        assert_eq!(wheel.on_start_up(1, 500), StartUpAction::Cancel);
        assert_eq!(wheel.phase(), Phase::Idle);
    }

    #[test]
    fn stick_deadzone_hysteresis_and_non_finite_values() {
        // From neutral, must reach STICK_ACTIVATE_RADIUS (0.42).
        assert_eq!(sector_for_stick(0.0, -0.41, None), None);
        assert_eq!(
            sector_for_stick(0.0, -0.43, None),
            Some(Sector::ControlCenter)
        );

        // Once active, stays selected between STICK_CANCEL_RADIUS (0.28) and 0.42.
        assert_eq!(
            sector_for_stick(0.0, -0.35, Some(Sector::ControlCenter)),
            Some(Sector::ControlCenter)
        );
        assert_eq!(
            sector_for_stick(0.35, 0.0, Some(Sector::ControlCenter)),
            Some(Sector::VirtualKeyboard)
        );

        // Drops back to neutral below 0.28.
        assert_eq!(
            sector_for_stick(0.0, -0.27, Some(Sector::ControlCenter)),
            None
        );

        // Non-finite stick/hat inputs never select a sector.
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(sector_for_stick(bad, 0.0, None), None);
            assert_eq!(sector_for_stick(0.0, bad, Some(Sector::SaveClip)), None);
            assert_eq!(sector_for_dpad(bad, 0.0), None);
            assert_eq!(sector_for_dpad(0.0, bad), None);
        }
    }

    #[test]
    fn dpad_and_hat_selection_take_priority_over_stick_drift() {
        let mut wheel = RadialWheelState::new();
        wheel.on_start_down(true, 1, false, 0);
        assert!(wheel.on_hold_expired(1));

        // Digital D-pad diagonal Down+Left -> SaveClip (SW).
        assert!(wheel.update_dpad_key(false, true, false, false, true));
        assert_eq!(wheel.selected_sector(), Some(Sector::Screenshot));
        assert!(wheel.update_dpad_key(false, false, true, false, true));
        assert_eq!(wheel.selected_sector(), Some(Sector::SaveClip));

        // Stick input while digital D-pad is held is ignored so stick drift cannot hijack selection.
        assert!(!wheel.update_stick(1.0, 0.0));
        assert_eq!(wheel.selected_sector(), Some(Sector::SaveClip));

        // Opposite directions cancel to neutral.
        assert!(wheel.update_dpad_key(true, false, false, true, true));
        assert_eq!(wheel.selected_sector(), None);

        // Releasing all D-pad keys lets hat and stick control selection again.
        wheel.update_dpad_key(true, true, true, true, false);
        assert!(wheel.update_hat(-1.0, -1.0));
        assert_eq!(wheel.selected_sector(), Some(Sector::Disconnect));
        assert!(wheel.update_hat(0.0, 0.0));
        assert_eq!(wheel.selected_sector(), None);
        assert!(wheel.update_stick(0.0, -0.9));
        assert_eq!(wheel.selected_sector(), Some(Sector::ControlCenter));
    }

    #[test]
    fn disconnect_countdown_completes_after_two_seconds_and_is_cancelable() {
        let mut wheel = RadialWheelState::new();
        wheel.on_start_down(true, 1, false, 100);
        assert_eq!(wheel.poll(true, 500), PollAction::OpenWheel);
        assert!(wheel.update_stick(-0.9, -0.9));
        assert_eq!(
            wheel.on_start_up(1, 1_000),
            StartUpAction::StartDisconnectCountdown
        );

        assert_eq!(wheel.disconnect_remaining_ms(1_000), 2_000);
        assert!((wheel.disconnect_progress(1_000) - 0.0).abs() < 1e-6);
        assert_eq!(wheel.disconnect_remaining_ms(2_000), 1_000);
        assert!((wheel.disconnect_progress(2_000) - 0.5).abs() < 1e-6);
        assert_eq!(wheel.poll(true, 2_999), PollAction::None);

        // Completes at exactly 2000 ms elapsed.
        assert_eq!(wheel.poll(true, 3_000), PollAction::DisconnectReady);
        assert_eq!(wheel.phase(), Phase::Idle);
        assert_eq!(wheel.disconnect_remaining_ms(3_000), 0);

        // Cancel via Start press during countdown swallows Start until release.
        wheel.start_disconnect_countdown(5_000);
        assert_eq!(
            wheel.on_start_down(true, 2, false, 5_500),
            StartDownAction::CancelCountdown
        );
        assert_eq!(wheel.phase(), Phase::SwallowUntilUp);
        assert_eq!(
            wheel.on_start_down(true, 2, true, 5_600),
            StartDownAction::Swallow
        );
        assert_eq!(wheel.on_start_up(2, 5_700), StartUpAction::Swallow);
        assert_eq!(wheel.phase(), Phase::Idle);

        // Cancel via B/Back button during countdown.
        wheel.start_disconnect_countdown(7_000);
        assert!(wheel.on_cancel_button());
        assert_eq!(wheel.phase(), Phase::Idle);
        assert!(!wheel.on_cancel_button());
    }

    #[test]
    fn multi_controller_ownership_and_dismiss_swallow_until_up() {
        let mut wheel = RadialWheelState::new();
        assert_eq!(
            wheel.on_start_down(true, 1, false, 100),
            StartDownAction::HoldStart
        );
        // While controller 1 is HoldPending, controller 2 passes Start through.
        assert_eq!(
            wheel.on_start_down(true, 2, false, 150),
            StartDownAction::Pass
        );
        assert_eq!(wheel.on_start_up(2, 180), StartUpAction::Pass);

        // Once wheel is open, controller 2 is also swallowed so game gets zero stray Start input.
        assert_eq!(wheel.poll(true, 500), PollAction::OpenWheel);
        assert_eq!(
            wheel.on_start_down(true, 2, false, 550),
            StartDownAction::Swallow
        );
        assert_eq!(wheel.on_start_up(2, 560), StartUpAction::Swallow);

        // B/Back dismisses the wheel and swallows controller 1's eventual Start release.
        assert!(wheel.on_cancel_button());
        assert_eq!(wheel.phase(), Phase::SwallowUntilUp);
        // Even if disabled before release, controller 1's swallow completes cleanly without leaking.
        assert_eq!(
            wheel.on_start_down(false, 1, true, 600),
            StartDownAction::Swallow
        );
        assert_eq!(wheel.on_start_up(1, 650), StartUpAction::Swallow);
        assert_eq!(wheel.phase(), Phase::Idle);
    }

    #[test]
    fn direct_selection_and_saturating_timestamps() {
        let mut wheel = RadialWheelState::new();
        wheel.on_start_down(true, 1, false, 0);
        assert!(wheel.on_hold_expired(1));
        assert_eq!(
            wheel.select_sector_directly(Sector::Screenshot, 500),
            StartUpAction::Commit(Sector::Screenshot)
        );
        assert_eq!(wheel.phase(), Phase::SwallowUntilUp);
        assert_eq!(wheel.on_start_up(1, 550), StartUpAction::Swallow);

        // Direct selection of Disconnect enters 2-second countdown.
        wheel.on_start_down(true, 1, false, 1_000);
        assert!(wheel.on_hold_expired(1));
        assert_eq!(
            wheel.select_sector_directly(Sector::Disconnect, 1_500),
            StartUpAction::StartDisconnectCountdown
        );
        assert!(wheel.is_disconnect_countdown_active());

        // Saturating timestamp arithmetic never panics near u64::MAX.
        wheel.start_disconnect_countdown(u64::MAX - 10);
        assert!(wheel.disconnect_remaining_ms(u64::MAX - 10) <= DISCONNECT_COUNTDOWN_MS);
        assert_eq!(wheel.poll(true, u64::MAX), PollAction::DisconnectReady);
    }
}
