//! Window-addressed input inside the supervised child. A focus transition
//! never redirects a release to the new foreground window.

use super::*;
use butterpollo_input_policy::hid_keymap::{HidKey, from_scancode};
use butterpollo_session::workstation::{
    presentation::feed::input::{
        Endpoint, Event, PEN_BUTTON_BARREL, PEN_BUTTON_ERASER, PEN_BUTTON_TIP, PEN_FLAG_IN_RANGE,
        PEN_FLAG_INVERTED as WIRE_PEN_FLAG_INVERTED,
    },
    provider::ProviderError,
};
use windows::Win32::{
    Foundation::{LPARAM, POINT, WPARAM},
    Graphics::Gdi::ScreenToClient,
    UI::{
        Controls::{
            CreateSyntheticPointerDevice, DestroySyntheticPointerDevice, HSYNTHETICPOINTERDEVICE,
            POINTER_FEEDBACK_NONE, POINTER_TYPE_INFO, POINTER_TYPE_INFO_0,
        },
        Input::{
            KeyboardAndMouse::{MAPVK_VSC_TO_VK_EX, MapVirtualKeyW},
            Pointer::{
                InjectSyntheticPointerInput, POINTER_FLAG_DOWN, POINTER_FLAG_INCONTACT,
                POINTER_FLAG_INRANGE, POINTER_FLAG_UP, POINTER_FLAG_UPDATE, POINTER_FLAGS,
                POINTER_INFO, POINTER_PEN_INFO,
            },
        },
        WindowsAndMessaging::*,
    },
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Control {
    Key(u16),
    Button(u16),
}
struct Held {
    control: Control,
    target: ObservedWindow,
    up: Message,
}
#[derive(Clone, Copy)]
struct Message(u32, usize, isize);

/// State tracked for one isolated child-session `PT_PEN` synthetic pointer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PenState {
    in_range: bool,
    in_contact: bool,
    #[cfg_attr(not(test), allow(dead_code))]
    last_virtual: (i32, i32),
}

/// Verified child window/control hit and coordinates saved for an active
/// synthetic pen pointer so release frames are never injected into a moved or
/// replaced target.
#[derive(Clone, PartialEq, Eq)]
struct PenTarget {
    x: u32,
    y: u32,
    hit: ObservedWindow,
}

#[derive(Debug, PartialEq, Eq)]
enum PenReleaseOutcome {
    InjectedLift,
    SkippedStaleTarget,
    Idle,
}

fn virtual_screen_origin() -> (i32, i32) {
    // SAFETY: GetSystemMetrics takes only scalar metric constants and returns
    // the virtual screen's top-left origin in physical pixels.
    unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
        )
    }
}

/// Convert physical screen coordinates into coordinates relative to the virtual
/// screen origin (`SM_XVIRTUALSCREEN`, `SM_YVIRTUALSCREEN`) as required by
/// `InjectSyntheticPointerInput`.
fn to_virtual_screen_point(
    screen_x: i32,
    screen_y: i32,
    origin_x: i32,
    origin_y: i32,
) -> Result<POINT> {
    let x = screen_x
        .checked_sub(origin_x)
        .context("virtual screen x coordinate overflowed")?;
    let y = screen_y
        .checked_sub(origin_y)
        .context("virtual screen y coordinate overflowed")?;
    Ok(POINT { x, y })
}

impl PenState {
    fn is_active(&self) -> bool {
        self.in_range || self.in_contact
    }

    /// Build the exact Win32 `POINTER_PEN_INFO` frames and resulting next state
    /// for one validated `Event::Pen` sample at verified child screen coordinates
    /// relative to `(origin_x, origin_y)`.
    #[allow(clippy::too_many_arguments)]
    fn plan(
        self,
        screen_x: i32,
        screen_y: i32,
        origin_x: i32,
        origin_y: i32,
        pressure: u16,
        tilt_x: i8,
        tilt_y: i8,
        buttons: u8,
        flags: u8,
    ) -> Result<(Vec<(POINTER_PEN_INFO, PenState)>, PenState)> {
        let location = to_virtual_screen_point(screen_x, screen_y, origin_x, origin_y)?;
        Ok(self.plan_virtual(location, pressure, tilt_x, tilt_y, buttons, flags))
    }

    #[allow(clippy::too_many_arguments)]
    fn plan_virtual(
        self,
        location: POINT,
        pressure: u16,
        tilt_x: i8,
        tilt_y: i8,
        buttons: u8,
        flags: u8,
    ) -> (Vec<(POINTER_PEN_INFO, PenState)>, PenState) {
        // Derive pen contact strictly from PEN_BUTTON_TIP. Eraser hover or
        // nonzero hover pressure must stay hover-in-range without contact.
        let next_contact = (buttons & PEN_BUTTON_TIP) != 0;
        let next_in_range = (flags & PEN_FLAG_IN_RANGE) != 0 || next_contact;
        let mut pen_flags = PEN_FLAG_NONE;
        if buttons & PEN_BUTTON_BARREL != 0 {
            pen_flags |= PEN_FLAG_BARREL;
        }
        if flags & WIRE_PEN_FLAG_INVERTED != 0 {
            pen_flags |= PEN_FLAG_INVERTED;
        }
        if next_contact && (buttons & PEN_BUTTON_ERASER != 0 || flags & WIRE_PEN_FLAG_INVERTED != 0)
        {
            pen_flags |= PEN_FLAG_ERASER;
        }
        let mut pen_mask = PEN_MASK_TILT_X | PEN_MASK_TILT_Y;
        let win_pressure = if next_contact {
            pen_mask |= PEN_MASK_PRESSURE;
            u32::from(pressure)
        } else {
            0
        };
        let frame = |pointer_flags: POINTER_FLAGS,
                     pf: u32,
                     pm: u32,
                     pr: u32,
                     tx: i32,
                     ty: i32|
         -> POINTER_PEN_INFO {
            POINTER_PEN_INFO {
                pointerInfo: POINTER_INFO {
                    pointerType: PT_PEN,
                    pointerId: 1,
                    pointerFlags: pointer_flags,
                    ptPixelLocation: location,
                    ..Default::default()
                },
                penFlags: pf,
                penMask: pm,
                pressure: pr,
                tiltX: tx,
                tiltY: ty,
                ..Default::default()
            }
        };

        let mut steps = Vec::new();
        let final_state = match (self.in_contact, next_contact, self.in_range, next_in_range) {
            // Transition into contact (either from idle or from hover).
            (false, true, _, _) => {
                let st = PenState {
                    in_range: true,
                    in_contact: true,
                    last_virtual: (location.x, location.y),
                };
                steps.push((
                    frame(
                        POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                        pen_flags,
                        pen_mask,
                        win_pressure,
                        i32::from(tilt_x),
                        i32::from(tilt_y),
                    ),
                    st,
                ));
                st
            }
            // Continuing drag in contact.
            (true, true, _, _) => {
                let st = PenState {
                    in_range: true,
                    in_contact: true,
                    last_virtual: (location.x, location.y),
                };
                steps.push((
                    frame(
                        POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT,
                        pen_flags,
                        pen_mask,
                        win_pressure,
                        i32::from(tilt_x),
                        i32::from(tilt_y),
                    ),
                    st,
                ));
                st
            }
            // Lift contact while remaining in hover range.
            (true, false, _, true) => {
                let st = PenState {
                    in_range: true,
                    in_contact: false,
                    last_virtual: (location.x, location.y),
                };
                steps.push((
                    frame(
                        POINTER_FLAG_UP | POINTER_FLAG_INRANGE,
                        pen_flags,
                        pen_mask,
                        0,
                        i32::from(tilt_x),
                        i32::from(tilt_y),
                    ),
                    st,
                ));
                st
            }
            // Lift contact and leave range cleanly (UP in range -> UPDATE out of range).
            (true, false, _, false) => {
                let hover = PenState {
                    in_range: true,
                    in_contact: false,
                    last_virtual: (location.x, location.y),
                };
                steps.push((
                    frame(
                        POINTER_FLAG_UP | POINTER_FLAG_INRANGE,
                        PEN_FLAG_NONE,
                        PEN_MASK_NONE,
                        0,
                        0,
                        0,
                    ),
                    hover,
                ));
                let idle = PenState {
                    in_range: false,
                    in_contact: false,
                    last_virtual: (location.x, location.y),
                };
                steps.push((
                    frame(POINTER_FLAG_UPDATE, PEN_FLAG_NONE, PEN_MASK_NONE, 0, 0, 0),
                    idle,
                ));
                idle
            }
            // Hover enter or hover move.
            (false, false, _, true) => {
                let st = PenState {
                    in_range: true,
                    in_contact: false,
                    last_virtual: (location.x, location.y),
                };
                steps.push((
                    frame(
                        POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE,
                        pen_flags,
                        pen_mask,
                        0,
                        i32::from(tilt_x),
                        i32::from(tilt_y),
                    ),
                    st,
                ));
                st
            }
            // Leave hover range.
            (false, false, true, false) => {
                let idle = PenState {
                    in_range: false,
                    in_contact: false,
                    last_virtual: (location.x, location.y),
                };
                steps.push((
                    frame(POINTER_FLAG_UPDATE, PEN_FLAG_NONE, PEN_MASK_NONE, 0, 0, 0),
                    idle,
                ));
                idle
            }
            // Already out of range and not in contact: nothing to inject.
            (false, false, false, false) => self,
        };
        (steps, final_state)
    }

    /// Clean lift frames at a freshly revalidated virtual-screen point so no
    /// stuck pen contact or hover state is left in the child session.
    fn release_frames_at(self, location: POINT) -> Vec<(POINTER_PEN_INFO, PenState)> {
        if !self.is_active() {
            return Vec::new();
        }
        self.plan_virtual(location, 0, 0, 0, 0, 0).0
    }

    #[cfg(test)]
    fn release_frames(self) -> Vec<(POINTER_PEN_INFO, PenState)> {
        let (x, y) = self.last_virtual;
        self.release_frames_at(POINT { x, y })
    }
}

/// Revalidate the pinned window and saved hit target before injecting any
/// synthetic pen lift/out-of-range frames. If revalidation fails, skip
/// injection so no pointer event can leak to a stale or moved target, and
/// unconditionally destroy the synthetic pointer device so Windows cleanly
/// terminates the pointer.
fn release_pen_with<C, E>(
    ctx: &mut C,
    state: PenState,
    has_device: bool,
    revalidate: impl FnOnce(&C) -> std::result::Result<POINT, E>,
    inject: impl FnOnce(&mut C, Vec<(POINTER_PEN_INFO, PenState)>) -> Result<()>,
    destroy: impl FnOnce(&mut C),
) -> Result<PenReleaseOutcome> {
    let outcome = if !state.is_active() {
        Ok(PenReleaseOutcome::Idle)
    } else {
        match revalidate(ctx) {
            Ok(location) => {
                let steps = state.release_frames_at(location);
                inject(ctx, steps).map(|()| PenReleaseOutcome::InjectedLift)
            }
            Err(_) => Ok(PenReleaseOutcome::SkippedStaleTarget),
        }
    };
    if has_device || state.is_active() {
        destroy(ctx);
    }
    outcome
}

/// Shares the capture's process and worker pins. Keyboard and mouse use
/// window-addressed Win32 messages; native stylus uses one lazily-created
/// child-session `PT_PEN` synthetic pointer device destroyed on release/drop.
pub struct WindowInput {
    window: BoundWindow,
    held: Vec<Held>,
    desktop_origin: Option<(i32, i32)>,
    // Raw `HSYNTHETICPOINTERDEVICE` stored as `usize` because `WindowInput`
    // implements `Endpoint: Send` while strictly enforcing single-thread access.
    pen_device: Option<usize>,
    pen_state: PenState,
    pen_target: Option<PenTarget>,
    retired: bool,
    thread: std::thread::ThreadId,
}

impl BoundWindow {
    /// Only a new controller input binding may request activation. A
    /// background video subscription must never move keyboard focus.
    pub fn activate_for_control(&self) -> Result<()> {
        self.worker.require_supervised_child()?;
        self.recheck_worker(&self.worker)?;
        self.require_main_window()?;
        let root = hwnd_of(self.handle());
        // SAFETY: this exact root belongs to the pinned child process
        // and input desktop. Windows can deny foreground transfer.
        unsafe {
            if GetForegroundWindow() != root {
                ensure!(
                    SetForegroundWindow(root).as_bool(),
                    "Windows denied child focus"
                );
            }
        }
        self.recheck_worker(&self.worker)?;
        self.check_keyboard_target()
    }

    pub fn private_input(&self) -> Result<WindowInput> {
        self.recheck()?;
        self.worker.require_supervised_child()?;
        Ok(WindowInput {
            window: self.clone_pinned_window()?,
            held: vec![],
            desktop_origin: None,
            pen_device: None,
            pen_state: PenState::default(),
            pen_target: None,
            retired: false,
            thread: std::thread::current().id(),
        })
    }
    pub fn request_close(&self) -> Result<()> {
        self.worker.require_supervised_child()?;
        self.recheck_worker(&self.worker)?;
        self.require_main_window()?;
        // SAFETY: the freshly validated root is the only recipient. WM_CLOSE
        // allows the application to refuse or ask about unsaved changes.
        unsafe { PostMessageW(Some(hwnd_of(self.handle())), WM_CLOSE, WPARAM(0), LPARAM(0))? };
        Ok(())
    }
}

fn key(code: u16, down: bool, repeat: bool) -> Result<Message> {
    let usage = HidKey::Keyboard(u8::try_from(code)?);
    let (scan, extended) = [false, true]
        .into_iter()
        .find_map(|ext| {
            (1..=0x7f)
                .find(|&n| from_scancode(n, ext) == Some(usage))
                .map(|n| (n, ext))
        })
        .context("unsupported key")?;
    // SAFETY: a numeric translation only, on the child worker.
    let vk = unsafe {
        MapVirtualKeyW(
            u32::from(scan) | if extended { 0xe000 } else { 0 },
            MAPVK_VSC_TO_VK_EX,
        )
    };
    ensure!((1..=255).contains(&vk));
    let bits = 1
        | (u32::from(scan) << 16)
        | (u32::from(extended) << 24)
        | (u32::from(repeat || !down) << 30)
        | (u32::from(!down) << 31);
    Ok(Message(
        if down { WM_KEYDOWN } else { WM_KEYUP },
        vk as usize,
        bits as isize,
    ))
}

fn packed(x: i32, y: i32) -> Result<isize> {
    Ok((i16::try_from(x)? as u16 as u32 | ((i16::try_from(y)? as u16 as u32) << 16)) as isize)
}
fn button(code: u16, down: bool, point: isize, mask: usize) -> Result<Message> {
    let (press, release, extra) = match code {
        1 => (WM_LBUTTONDOWN, WM_LBUTTONUP, 0),
        2 => (WM_MBUTTONDOWN, WM_MBUTTONUP, 0),
        3 => (WM_RBUTTONDOWN, WM_RBUTTONUP, 0),
        4 | 5 => (WM_XBUTTONDOWN, WM_XBUTTONUP, usize::from(code - 3) << 16),
        _ => anyhow::bail!("unsupported button"),
    };
    Ok(Message(
        if down { press } else { release },
        mask | extra,
        point,
    ))
}
fn mask(button: u16) -> usize {
    match button {
        1 => 1,
        2 => 16,
        3 => 2,
        4 => 32,
        5 => 64,
        _ => 0,
    }
}

impl WindowInput {
    /// Coordinates for the full desktop are relative to its monitor.
    pub fn for_monitor(mut self, origin: (i32, i32)) -> Self {
        self.desktop_origin = Some(origin);
        self
    }

    fn refresh_desktop(&mut self) -> Result<()> {
        if self.desktop_origin.is_some() && self.held.is_empty() && !self.pen_state.is_active() {
            ensure!(!self.retired && self.thread == std::thread::current().id());
            // SAFETY: read-only query of the current foreground HWND.
            if unsafe { GetForegroundWindow() } == hwnd_of(self.window.handle())
                && self.window.check_keyboard_target().is_ok()
            {
                return Ok(());
            }
            self.window = self.window.worker.desktop_foreground()?;
        }
        Ok(())
    }

    fn check(&self) -> Result<()> {
        ensure!(!self.retired && self.thread == std::thread::current().id());
        self.window.recheck()?;
        self.window.worker.require_supervised_child()
    }
    fn post(&self, target: &ObservedWindow, message: Message) -> Result<()> {
        self.check()?;
        ensure!(
            target.pid == self.window.pid()
                && target.root == self.window.handle()
                && target.thread_id == self.window.evidence.thread_id
                && observe_window_metadata(target.handle)? == *target
        );
        // SAFETY: only scalar messages to the saved process, GUI thread and
        // control. Never dispatch to NULL, broadcast, or a new focus owner.
        unsafe {
            PostMessageW(
                Some(hwnd_of(target.handle)),
                message.0,
                WPARAM(message.1),
                LPARAM(message.2),
            )?
        };
        Ok(())
    }
    fn held_mask(&self) -> usize {
        self.held.iter().fold(0, |bits, held| {
            bits | match held.control {
                Control::Button(n) => mask(n),
                Control::Key(0xe0 | 0xe4) => 8,
                Control::Key(0xe1 | 0xe5) => 4,
                _ => 0,
            }
        })
    }
    fn apply(
        &mut self,
        control: Control,
        down: bool,
        target: ObservedWindow,
        pressed: Message,
        up: Message,
    ) -> Result<()> {
        let found = self.held.iter().position(|h| h.control == control);
        if let Some(i) = found {
            ensure!(self.held[i].target == target && (!down || matches!(control, Control::Key(_))));
        } else {
            ensure!(down)
        }
        self.post(&target, if down { pressed } else { up })?;
        if let Some(i) = found {
            if !down {
                self.held.remove(i);
            }
        } else {
            self.held.push(Held {
                control,
                target,
                up,
            });
        }
        Ok(())
    }
    fn checked_pointer(&self, x: u32, y: u32) -> Result<PointerObservation> {
        let (x, y) = if let Some((left, top)) = self.desktop_origin {
            let (cx, cy) = self.window.client_origin();
            (
                (i64::from(x) + i64::from(left) - i64::from(cx)).try_into()?,
                (i64::from(y) + i64::from(top) - i64::from(cy)).try_into()?,
            )
        } else {
            (x, y)
        };
        let p = self.window.observe_checked_pointer(x, y)?;
        ensure!(p.hit.is_some(), "pointer missed");
        Ok(p)
    }

    fn point(&self, x: u32, y: u32) -> Result<(ObservedWindow, isize, isize)> {
        let p = self.checked_pointer(x, y)?;
        let hit = p.hit.context("pointer missed")?;
        let mut pt = POINT {
            x: p.screen_x,
            y: p.screen_y,
        };
        // SAFETY: this is a live local point and the exact verified hit.
        ensure!(unsafe { ScreenToClient(hwnd_of(hit.handle), &mut pt) }.as_bool());
        Ok((hit, packed(pt.x, pt.y)?, packed(p.screen_x, p.screen_y)?))
    }

    fn inject_pen_steps(&mut self, steps: Vec<(POINTER_PEN_INFO, PenState)>) -> Result<()> {
        if steps.is_empty() {
            return Ok(());
        }
        ensure!(self.thread == std::thread::current().id());
        let raw = match self.pen_device {
            Some(raw) => raw,
            None => {
                // SAFETY: called on the child worker thread; the returned
                // handle is stored and destroyed in release()/Drop.
                let device = unsafe {
                    CreateSyntheticPointerDevice(PT_PEN, 1, POINTER_FEEDBACK_NONE)
                        .context("native PT_PEN device unavailable")?
                };
                let raw = device.0 as usize;
                self.pen_device = Some(raw);
                raw
            }
        };
        let device = HSYNTHETICPOINTERDEVICE(raw as *mut _);
        for (pen, next_state) in steps {
            let frame = [POINTER_TYPE_INFO {
                r#type: PT_PEN,
                Anonymous: POINTER_TYPE_INFO_0 { penInfo: pen },
            }];
            // SAFETY: `device` is owned by this thread-pinned `WindowInput` and
            // `frame` is initialized as a single `PT_PEN` entry.
            unsafe {
                InjectSyntheticPointerInput(device, &frame)
                    .context("native PT_PEN injection failed")?;
            }
            self.pen_state = next_state;
        }
        Ok(())
    }

    fn destroy_pen_device(&mut self) {
        if let Some(raw) = self.pen_device.take() {
            // SAFETY: this `WindowInput` uniquely owns the detached handle.
            unsafe {
                DestroySyntheticPointerDevice(HSYNTHETICPOINTERDEVICE(raw as *mut _));
            }
        }
        self.pen_state = PenState::default();
        self.pen_target = None;
    }

    fn revalidate_pen_release_target(&self) -> Result<POINT> {
        self.check()?;
        let saved = self.pen_target.as_ref().context("missing pen target")?;
        let fresh = self.checked_pointer(saved.x, saved.y)?;
        let hit = fresh.hit.context("pointer missed")?;
        ensure!(
            hit == saved.hit
                && hit.pid == self.window.pid()
                && hit.root == self.window.handle()
                && hit.thread_id == self.window.evidence.thread_id
                && observe_window_metadata(hit.handle)? == saved.hit,
            "pen release target changed"
        );
        let (origin_x, origin_y) = virtual_screen_origin();
        to_virtual_screen_point(fresh.screen_x, fresh.screen_y, origin_x, origin_y)
    }

    fn release_pen_device(&mut self) -> Result<PenReleaseOutcome> {
        ensure!(self.thread == std::thread::current().id());
        let state = self.pen_state;
        let has_device = self.pen_device.is_some();
        release_pen_with(
            self,
            state,
            has_device,
            |input| input.revalidate_pen_release_target(),
            |input, steps| input.inject_pen_steps(steps),
            |input| input.destroy_pen_device(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn pen(
        &mut self,
        x: u32,
        y: u32,
        pressure: u16,
        tilt_x: i8,
        tilt_y: i8,
        buttons: u8,
        flags: u8,
    ) -> Result<()> {
        self.check()?;
        let p = self.checked_pointer(x, y)?;
        let hit = p.hit.context("pointer missed")?;
        let (origin_x, origin_y) = virtual_screen_origin();
        let (steps, _) = self.pen_state.plan(
            p.screen_x, p.screen_y, origin_x, origin_y, pressure, tilt_x, tilt_y, buttons, flags,
        )?;
        if steps.is_empty() {
            return Ok(());
        }
        self.check()?;
        self.pen_target = Some(PenTarget { x, y, hit });
        let result = self.inject_pen_steps(steps);
        if result.is_err() || !self.pen_state.is_active() {
            self.destroy_pen_device();
        }
        result
    }
    pub fn wheel(&mut self, x: u32, y: u32, delta: i16, horizontal: bool) -> Result<()> {
        self.refresh_desktop()?;
        self.check()?;
        ensure!(delta != 0);
        let (target, _, point) = self.point(x, y)?;
        self.post(
            &target,
            Message(
                if horizontal {
                    WM_MOUSEHWHEEL
                } else {
                    WM_MOUSEWHEEL
                },
                self.held_mask() | ((delta as u16 as usize) << 16),
                point,
            ),
        )
    }
    pub fn send(&mut self, event: Event) -> Result<()> {
        if !matches!(event, Event::Release) {
            self.refresh_desktop()?;
        }
        self.check()?;
        event
            .validate()
            .map_err(|_| anyhow::anyhow!("invalid input"))?;
        match event {
            Event::Key { code, down } => {
                let control = Control::Key(code);
                let repeat = self.held.iter().any(|h| h.control == control);
                let target = self
                    .window
                    .observe_checked_focus()?
                    .focus
                    .context("missing focus")?;
                self.apply(
                    control,
                    down,
                    target,
                    key(code, true, repeat)?,
                    key(code, false, true)?,
                )
            }
            Event::Move { x, y } => {
                let (target, point, _) = self.point(x, y)?;
                self.post(&target, Message(WM_MOUSEMOVE, self.held_mask(), point))
            }
            Event::Button {
                x,
                y,
                button: code,
                down,
            } => {
                let (target, point, _) = self.point(x, y)?;
                let held = self.held_mask();
                self.apply(
                    Control::Button(code),
                    down,
                    target,
                    button(code, true, point, held | mask(code))?,
                    button(code, false, point, held & !mask(code))?,
                )
            }
            Event::Wheel { x, y, dx, dy } => {
                if dy != 0 {
                    self.wheel(x, y, dy, false)?;
                }
                if dx != 0 {
                    self.wheel(x, y, dx, true)?;
                }
                Ok(())
            }
            Event::Pen {
                x,
                y,
                pressure,
                tilt_x,
                tilt_y,
                buttons,
                flags,
            } => self.pen(x, y, pressure, tilt_x, tilt_y, buttons, flags),
            Event::Release => self.release(),
        }
    }
    pub fn current(&self) -> bool {
        if self.held.is_empty() && !self.pen_state.is_active() {
            return true;
        }
        self.window.observe_checked_focus().is_ok_and(|f| {
            self.held.iter().all(|h| match h.control {
                Control::Key(_) => f.focus.as_ref() == Some(&h.target),
                Control::Button(_) => f.capture.as_ref().is_none_or(|c| c == &h.target),
            })
        })
    }
    pub fn release(&mut self) -> Result<()> {
        let pen_result = if self.pen_device.is_some() || self.pen_state.is_active() {
            self.release_pen_device().map(|_| ())
        } else {
            self.pen_state = PenState::default();
            self.pen_target = None;
            Ok(())
        };
        let held_result = release_all(std::mem::take(&mut self.held), |target, up| {
            self.post(target, up)
        });
        self.retired = true;
        pen_result.and(held_result)
    }
}
/// Loss of focus alone is safe. Loss of the original window, process, or
/// child identity forbids even a release to a replacement target.
fn release_all(
    mut held: Vec<Held>,
    mut post: impl FnMut(&ObservedWindow, Message) -> Result<()>,
) -> Result<()> {
    let mut result = Ok(());
    while let Some(h) = held.pop() {
        if let Err(e) = post(&h.target, h.up) {
            result = Err(e)
        }
    }
    result
}

impl Drop for WindowInput {
    fn drop(&mut self) {
        let _ = self.release();
    }
}
impl Endpoint for WindowInput {
    fn recheck_input(&mut self) -> Result<bool, ProviderError> {
        Ok(self.refresh_desktop().is_ok() && self.check().is_ok() && self.current())
    }
    fn deliver(&mut self, event: Event) -> Result<bool, ProviderError> {
        if self.send(event).is_ok() {
            return Ok(true);
        }
        self.release().map_err(|_| ProviderError::Unavailable)?;
        Ok(false)
    }
    fn release_pen(&mut self) -> Result<bool, ProviderError> {
        match self.release_pen_device() {
            Ok(PenReleaseOutcome::InjectedLift | PenReleaseOutcome::Idle) => Ok(true),
            Ok(PenReleaseOutcome::SkippedStaleTarget) => Ok(self.check().is_ok()),
            Err(_) => Err(ProviderError::Unavailable),
        }
    }
    fn close(mut self: Box<Self>) -> Result<(), ProviderError> {
        self.release().map_err(|_| ProviderError::Unavailable)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::Input::Pointer::POINTER_FLAG_NONE;
    #[test]
    fn release_attempts_every_original_recipient_even_after_focus_changes() {
        let target = ObservedWindow {
            handle: 21,
            root: 20,
            pid: 8,
            thread_id: 17,
            enabled: true,
            visible: true,
            iconic: false,
            style: 0,
            ex_style: 0,
            cloaked: 0,
        };
        let items = vec![
            Held {
                control: Control::Key(4),
                target: target.clone(),
                up: key(4, false, true).unwrap(),
            },
            Held {
                control: Control::Button(1),
                target: ObservedWindow {
                    handle: 22,
                    ..target.clone()
                },
                up: button(1, false, 0, 0).unwrap(),
            },
        ];
        let mut attempts = vec![];
        let result = release_all(items, |pin, msg| {
            attempts.push((pin.handle, msg.0));
            ensure!(pin == &target, "window changed");
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(attempts, [(22, WM_LBUTTONUP), (21, WM_KEYUP)]);
    }
    #[test]
    fn child_messages_preserve_signed_coordinates_and_button_release() {
        assert_eq!(packed(-1, -2).unwrap() as u32, 0xfffe_ffff);
        assert!(packed(32768, 0).is_err());
        assert_eq!(button(4, false, 0, 0).unwrap().0, WM_XBUTTONUP);
        assert_eq!(button(5, false, 0, 0).unwrap().1, 2 << 16);
        assert!(button(6, true, 0, 0).is_err());
        assert_eq!(key(4, false, true).unwrap().2 as u32, 0xc01e0001);
        assert!(key(256, true, false).is_err());
    }

    #[test]
    fn pen_state_machine_transitions_hover_down_drag_barrel_eraser_up_exit_and_release_lift() {
        // Idle receiving out-of-range produces no frames.
        let state = PenState::default();
        let (steps, state) = state.plan(100, 200, 0, 0, 0, 0, 0, 0, 0).unwrap();
        assert!(steps.is_empty());
        assert!(!state.is_active());

        // 1. Hover enter with tilt.
        let (steps, state) = state
            .plan(120, 240, 0, 0, 0, 15, -20, 0, PEN_FLAG_IN_RANGE)
            .unwrap();
        assert_eq!(steps.len(), 1);
        let hover = steps[0].0;
        assert_eq!(hover.pointerInfo.pointerType, PT_PEN);
        assert_eq!(hover.pointerInfo.pointerId, 1);
        assert_eq!(hover.pointerInfo.ptPixelLocation.x, 120);
        assert_eq!(hover.pointerInfo.ptPixelLocation.y, 240);
        assert_eq!(
            hover.pointerInfo.pointerFlags,
            POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE
        );
        assert_eq!(hover.penFlags, PEN_FLAG_NONE);
        assert_eq!(hover.penMask, PEN_MASK_TILT_X | PEN_MASK_TILT_Y);
        assert_eq!(hover.pressure, 0);
        assert_eq!((hover.tiltX, hover.tiltY), (15, -20));
        assert!(state.in_range && !state.in_contact);

        // 2. Tip down with pressure + tilt.
        let (steps, state) = state
            .plan(
                125,
                245,
                0,
                0,
                512,
                10,
                -12,
                PEN_BUTTON_TIP,
                PEN_FLAG_IN_RANGE,
            )
            .unwrap();
        assert_eq!(steps.len(), 1);
        let down = steps[0].0;
        assert_eq!(
            down.pointerInfo.pointerFlags,
            POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
        );
        assert_eq!(down.penFlags, PEN_FLAG_NONE);
        assert_eq!(
            down.penMask,
            PEN_MASK_PRESSURE | PEN_MASK_TILT_X | PEN_MASK_TILT_Y
        );
        assert_eq!(down.pressure, 512);
        assert_eq!((down.tiltX, down.tiltY), (10, -12));
        assert!(state.in_range && state.in_contact);

        // 3. Drag with barrel button held.
        let (steps, state) = state
            .plan(
                140,
                260,
                0,
                0,
                900,
                -5,
                30,
                PEN_BUTTON_TIP | PEN_BUTTON_BARREL,
                PEN_FLAG_IN_RANGE,
            )
            .unwrap();
        assert_eq!(steps.len(), 1);
        let drag = steps[0].0;
        assert_eq!(
            drag.pointerInfo.pointerFlags,
            POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
        );
        assert_eq!(drag.penFlags, PEN_FLAG_BARREL);
        assert_eq!(drag.pressure, 900);
        assert_eq!((drag.tiltX, drag.tiltY), (-5, 30));

        // 4. Lift to hover (still in range, inverted eraser end).
        let (steps, state) = state
            .plan(
                142,
                262,
                0,
                0,
                0,
                0,
                0,
                0,
                PEN_FLAG_IN_RANGE | WIRE_PEN_FLAG_INVERTED,
            )
            .unwrap();
        assert_eq!(steps.len(), 1);
        let up = steps[0].0;
        assert_eq!(
            up.pointerInfo.pointerFlags,
            POINTER_FLAG_UP | POINTER_FLAG_INRANGE
        );
        assert_eq!(up.penFlags, PEN_FLAG_INVERTED);
        assert_eq!(up.pressure, 0);
        assert!(state.in_range && !state.in_contact);

        // 5. Eraser down (inverted + eraser button + tip contact).
        let (steps, state) = state
            .plan(
                145,
                265,
                0,
                0,
                700,
                4,
                8,
                PEN_BUTTON_TIP | PEN_BUTTON_ERASER,
                PEN_FLAG_IN_RANGE | WIRE_PEN_FLAG_INVERTED,
            )
            .unwrap();
        assert_eq!(steps.len(), 1);
        let erase = steps[0].0;
        assert_eq!(
            erase.pointerInfo.pointerFlags,
            POINTER_FLAG_DOWN | POINTER_FLAG_INRANGE | POINTER_FLAG_INCONTACT
        );
        assert_eq!(erase.penFlags, PEN_FLAG_INVERTED | PEN_FLAG_ERASER);
        assert_eq!(erase.pressure, 700);
        assert!(state.in_contact);

        // 6. Release lift while in contact emits UP in range -> UPDATE out of range.
        let lift = state.release_frames();
        assert_eq!(lift.len(), 2);
        assert_eq!(
            lift[0].0.pointerInfo.pointerFlags,
            POINTER_FLAG_UP | POINTER_FLAG_INRANGE
        );
        assert_eq!(lift[0].0.pointerInfo.ptPixelLocation.x, 145);
        assert_eq!(lift[0].0.pointerInfo.ptPixelLocation.y, 265);
        assert_eq!(lift[1].0.pointerInfo.pointerFlags, POINTER_FLAG_UPDATE);
        assert!(!lift[1].1.is_active());

        // 7. Hover exit (in range -> out of range) emits single out-of-range UPDATE.
        let (_, hovering) = PenState::default()
            .plan(50, 60, 0, 0, 0, 0, 0, 0, PEN_FLAG_IN_RANGE)
            .unwrap();
        let (exit, idle) = hovering.plan(50, 60, 0, 0, 0, 0, 0, 0, 0).unwrap();
        assert_eq!(exit.len(), 1);
        assert_eq!(exit[0].0.pointerInfo.pointerFlags, POINTER_FLAG_UPDATE);
        assert!(!idle.is_active());

        // Release while hovering emits single out-of-range UPDATE; release while idle emits none.
        let hover_lift = hovering.release_frames();
        assert_eq!(hover_lift.len(), 1);
        assert_eq!(
            hover_lift[0].0.pointerInfo.pointerFlags,
            POINTER_FLAG_UPDATE
        );
        assert!(idle.release_frames().is_empty());
    }

    #[test]
    fn eraser_hover_and_hover_pressure_never_generate_pen_contact() {
        // Eraser button held while hovering (no PEN_BUTTON_TIP), even with nonzero hover pressure.
        let (steps, state) = PenState::default()
            .plan(
                320,
                180,
                0,
                0,
                256,
                5,
                -5,
                PEN_BUTTON_ERASER,
                PEN_FLAG_IN_RANGE | WIRE_PEN_FLAG_INVERTED,
            )
            .unwrap();
        assert_eq!(steps.len(), 1);
        let hover = steps[0].0;
        assert_eq!(
            hover.pointerInfo.pointerFlags,
            POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE
        );
        assert_eq!(
            hover.pointerInfo.pointerFlags & POINTER_FLAG_INCONTACT,
            POINTER_FLAG_NONE
        );
        assert_eq!(
            hover.pointerInfo.pointerFlags & POINTER_FLAG_DOWN,
            POINTER_FLAG_NONE
        );
        assert_eq!(hover.penFlags, PEN_FLAG_INVERTED);
        assert_eq!(hover.penMask, PEN_MASK_TILT_X | PEN_MASK_TILT_Y);
        assert_eq!(hover.pressure, 0);
        assert!(state.in_range && !state.in_contact);

        // Nonzero hover pressure without PEN_BUTTON_TIP also stays hover-only.
        let (steps, state) = state
            .plan(330, 190, 0, 0, 512, 0, 0, 0, PEN_FLAG_IN_RANGE)
            .unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(
            steps[0].0.pointerInfo.pointerFlags,
            POINTER_FLAG_UPDATE | POINTER_FLAG_INRANGE
        );
        assert_eq!(steps[0].0.pressure, 0);
        assert!(state.in_range && !state.in_contact);

        // Out-of-range eraser button without PEN_BUTTON_TIP and without IN_RANGE exits hover cleanly.
        let (steps, idle) = state
            .plan(330, 190, 0, 0, 512, 0, 0, PEN_BUTTON_ERASER, 0)
            .unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].0.pointerInfo.pointerFlags, POINTER_FLAG_UPDATE);
        assert!(!idle.is_active());
    }

    #[test]
    fn virtual_screen_origin_conversion_handles_negative_and_positive_origins() {
        // Secondary monitor to the left/above primary -> negative virtual screen origin.
        let pt = to_virtual_screen_point(-1800, -900, -1920, -1080).unwrap();
        assert_eq!((pt.x, pt.y), (120, 180));

        // Primary monitor point when virtual screen starts at (-1920, -1080).
        let pt = to_virtual_screen_point(100, 200, -1920, -1080).unwrap();
        assert_eq!((pt.x, pt.y), (2020, 1280));

        // Positive origin offset.
        let pt = to_virtual_screen_point(500, 400, 100, 50).unwrap();
        assert_eq!((pt.x, pt.y), (400, 350));

        // Overflow fails closed.
        assert!(to_virtual_screen_point(i32::MAX, 0, -1, 0).is_err());
        assert!(to_virtual_screen_point(0, i32::MIN, 0, 1).is_err());

        // Plan embeds virtual-screen-relative coordinates in POINTER_INFO.ptPixelLocation.
        let (steps, state) = PenState::default()
            .plan(
                -1500,
                -200,
                -1920,
                -1080,
                600,
                0,
                0,
                PEN_BUTTON_TIP,
                PEN_FLAG_IN_RANGE,
            )
            .unwrap();
        assert_eq!(steps[0].0.pointerInfo.ptPixelLocation.x, 420);
        assert_eq!(steps[0].0.pointerInfo.ptPixelLocation.y, 880);
        assert_eq!(state.last_virtual, (420, 880));
    }

    #[test]
    fn pen_release_skips_injection_on_target_change_and_unconditionally_destroys_device() {
        let (_, active_contact) = PenState::default()
            .plan(120, 240, 0, 0, 512, 0, 0, PEN_BUTTON_TIP, PEN_FLAG_IN_RANGE)
            .unwrap();

        struct FakeCtx {
            injected: Vec<POINTER_PEN_INFO>,
            destroyed: usize,
        }

        // 1. Valid target revalidation injects lift frames at fresh virtual coordinates and destroys device.
        let mut ctx = FakeCtx {
            injected: Vec::new(),
            destroyed: 0,
        };
        let outcome = release_pen_with(
            &mut ctx,
            active_contact,
            true,
            |_| Ok::<_, ()>(POINT { x: 2040, y: 1320 }),
            |c, steps| {
                c.injected.extend(steps.into_iter().map(|(info, _)| info));
                Ok(())
            },
            |c| c.destroyed += 1,
        )
        .unwrap();
        assert_eq!(outcome, PenReleaseOutcome::InjectedLift);
        assert_eq!(ctx.injected.len(), 2);
        assert_eq!(ctx.injected[0].pointerInfo.ptPixelLocation.x, 2040);
        assert_eq!(ctx.injected[0].pointerInfo.ptPixelLocation.y, 1320);
        assert_eq!(ctx.destroyed, 1);

        // 2. Target moved / focus changed -> ZERO frames injected, device unconditionally destroyed!
        let mut stale = FakeCtx {
            injected: Vec::new(),
            destroyed: 0,
        };
        let outcome = release_pen_with(
            &mut stale,
            active_contact,
            true,
            |_| Err("window moved or focus changed"),
            |c, steps| {
                c.injected.extend(steps.into_iter().map(|(info, _)| info));
                Ok(())
            },
            |c| c.destroyed += 1,
        )
        .unwrap();
        assert_eq!(outcome, PenReleaseOutcome::SkippedStaleTarget);
        assert!(
            stale.injected.is_empty(),
            "stale target must never receive synthetic lift packets"
        );
        assert_eq!(
            stale.destroyed, 1,
            "synthetic pointer device must be destroyed unconditionally"
        );

        // 3. Injection failure after valid revalidation still destroys device unconditionally.
        let mut failed = FakeCtx {
            injected: Vec::new(),
            destroyed: 0,
        };
        let result = release_pen_with(
            &mut failed,
            active_contact,
            true,
            |_| Ok::<_, ()>(POINT { x: 100, y: 200 }),
            |_, _| anyhow::bail!("inject failed"),
            |c| c.destroyed += 1,
        );
        assert!(result.is_err());
        assert_eq!(failed.destroyed, 1);

        // 4. Idle state with leftover device injects nothing and still destroys device.
        let mut idle_dev = FakeCtx {
            injected: Vec::new(),
            destroyed: 0,
        };
        let outcome = release_pen_with(
            &mut idle_dev,
            PenState::default(),
            true,
            |_| Ok::<_, ()>(POINT { x: 0, y: 0 }),
            |c, steps| {
                c.injected.extend(steps.into_iter().map(|(info, _)| info));
                Ok(())
            },
            |c| c.destroyed += 1,
        )
        .unwrap();
        assert_eq!(outcome, PenReleaseOutcome::Idle);
        assert!(idle_dev.injected.is_empty());
        assert_eq!(idle_dev.destroyed, 1);
    }
}
