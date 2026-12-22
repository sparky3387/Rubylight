//! iOS keeps the PC's focus separate from the user's choice to show the keyboard.

use super::*;
use crate::stream::mouse_mode::PointerMap;
use nightjar_policy::touch_modes::{TouchMode, VideoViewport};
use rubylight_protocol::text_input::{FieldRect, is_newer};

/// How soon after a tap a field has the focus because of that tap. A program that
/// starts takes longer until its own field has it, as a browser's address bar.
const ASKED: Duration = Duration::from_millis(500);

/// How long a field that had the focus before a tap must keep it after the tap to have
/// been its target. The PC says nothing new about such a field, and a tap elsewhere lowers it.
const SETTLED: Duration = Duration::from_millis(350);

/// Limits for a pen or mouse click. Fingers use the shared touch engine.
const TAP: (Duration, f32) = (Duration::from_millis(400), 0.02);

#[derive(Default)]
pub(super) struct IosFocus {
    serial: Option<u32>,
    pub(super) host: Option<Props>,
    search: bool,
    rect: Option<FieldRect>,
    /// A tap inside the current editor, retained while typing even after ASKED expires.
    caret: Option<f32>,
    finger: Option<Target>,
    press: Option<Press>,
    tap: Option<(Instant, Target)>,
}

#[derive(PartialEq)]
enum Source {
    Pen(SDL_PenID),
    Mouse(SDL_MouseID),
    RelativeMouse(SDL_MouseID, (u16, u64)),
}

struct Press {
    source: Source,
    start: (f32, f32),
    since: Instant,
    target: Target,
}

#[derive(Clone, Copy)]
enum Target {
    Picture(f32, f32),
    Letterbox,
    // A trackpad finger says nothing about the position of the PC pointer.
    Relative,
}

impl Target {
    fn hits(self, rect: FieldRect) -> bool {
        match self {
            Self::Picture(x, y) => {
                let unit = f32::from(FieldRect::MAX);
                (f32::from(rect.left)..=f32::from(rect.right)).contains(&(x * unit))
                    && (f32::from(rect.top)..=f32::from(rect.bottom)).contains(&(y * unit))
            }
            Self::Relative => true,
            Self::Letterbox => false,
        }
    }
}

impl TextField {
    pub fn notice_ios(&mut self, notice: &TextInputNotice, duo: bool, rects: bool) {
        if self
            .ios
            .serial
            .is_some_and(|last| !is_newer(notice.serial, last))
        {
            return;
        }
        self.ios.serial = Some(notice.serial);
        if notice.kind == NoticeKind::Lower {
            // Keep Duo's Start search workaround only for a search that was actually open.
            if duo && self.ios.search && self.focused.is_some() {
                // A Lower can beat finger-up. Keep the geometry during the hold
                // for both outside dismissal and a stable picture.
                self.lowered = self.focused.map(|p| (p, Instant::now()));
            } else {
                self.lowered = None;
                self.ios.rect = None;
                self.ios.caret = None;
            }
            self.focused = None;
            self.ios.host = None;
            self.ios.search = false;
            self.away = false;
            return;
        }

        let rect = notice.rect.filter(|r| rects && r.is_valid());
        if self.ios.rect != rect || notice.kind == NoticeKind::Raise {
            self.ios.caret = None;
        }
        self.ios.host = Some(props(notice));
        self.ios.search = notice.input_type == InputType::Search;
        self.ios.rect = rect;
        let following = self.focused.is_some() || (self.ios.search && self.held(false).is_some());
        self.lowered = None;
        if following {
            self.focused = self.ios.host;
        } else if let Some((_, target)) = self.ios.tap.filter(|(at, _)| at.elapsed() < ASKED) {
            self.ask_for(target);
        } else if !duo && !rects && !(self.away && notice.kind == NoticeKind::Update) {
            // Older iPhones and hosts without rectangles retain their original notice policy.
            self.focused = self.ios.host;
            self.away = false;
        }
    }

    fn ask_for(&mut self, target: Target) {
        if matches!(target, Target::Letterbox)
            || self.ios.rect.is_some_and(|rect| !target.hits(rect))
        {
            // No Lower is guaranteed (e.g. closing a window). Keep this tap for an
            // incoming Update that may identify a different field under the finger.
            let tap = self.ios.tap;
            self.put_away();
            self.ios.tap = tap;
        } else if let Some(host) = self.ios.host {
            self.ios.tap = None;
            self.focused = Some(host);
            self.away = false;
            self.ios.caret = match target {
                Target::Picture(_, y) => Some(y),
                _ => None,
            };
        }
    }

    /// The start point uses the very same (already unflipped) viewport as host input.
    /// The touch engine decides on release whether this contact was a tap.
    pub fn finger_down(&mut self, point: (f32, f32), vp: VideoViewport, mode: TouchMode) {
        let (x, y) = point;
        self.cancel_tap();
        self.ios.finger = Some(match mode {
            TouchMode::Off => return,
            TouchMode::Direct | TouchMode::MultiTouch => {
                if x < vp.x || x > vp.x + vp.w || y < vp.y || y > vp.y + vp.h {
                    Target::Letterbox
                } else {
                    let (u, v) = vp.to_video_norm(x, y);
                    Target::Picture(u, v)
                }
            }
            _ => Target::Relative,
        });
    }

    pub fn finger_up(&mut self, single_tap: bool) {
        if let Some(target) = self.ios.finger.take().filter(|_| single_tap) {
            self.tapped(target);
        }
    }

    /// Captured movement has no absolute target. Either the SDL filter or
    /// the event loop may have sent a drag between the two button events.
    pub fn relative_mouse(&mut self, kind: SDL_EventType, id: SDL_MouseID, moves: (u16, u64)) {
        let source = Source::RelativeMouse(id, moves);
        if kind == SDL_EVENT_MOUSE_BUTTON_UP
            && self.ios.press.as_ref().is_some_and(|p| {
                matches!(p.source, Source::RelativeMouse(held, _) if held == id)
                    && p.source != source
            })
        {
            self.ios.press = None;
            return;
        }
        self.contact(kind, source, (0.0, 0.0), || Target::Relative);
    }

    pub(in crate::stream) fn mouse(
        &mut self,
        kind: SDL_EventType,
        id: SDL_MouseID,
        x: f32,
        y: f32,
        map: &PointerMap,
    ) {
        let point = (x / map.window.0.max(1.0), y / map.window.1.max(1.0));
        self.contact(kind, Source::Mouse(id), point, || {
            let Some((x, y)) = map.local(x, y) else {
                return Target::Letterbox;
            };
            let unit = f32::from(u16::MAX);
            Target::Picture(f32::from(x) / unit, f32::from(y) / unit)
        });
    }

    /// Already unflipped, in the same render pixels as the native pen packet.
    pub fn pen(
        &mut self,
        kind: SDL_EventType,
        id: SDL_PenID,
        (x, y): (f32, f32),
        rect: SDL_FRect,
        area: (i32, i32),
    ) {
        let point = (x / area.0.max(1) as f32, y / area.1.max(1) as f32);
        self.contact(kind, Source::Pen(id), point, || {
            crate::stream::touch::position(x, y, rect, false)
                .map_or(Target::Letterbox, |(x, y)| Target::Picture(x, y))
        });
    }

    fn contact(
        &mut self,
        kind: SDL_EventType,
        source: Source,
        point: (f32, f32),
        target: impl FnOnce() -> Target,
    ) {
        if matches!(kind, SDL_EVENT_PEN_DOWN | SDL_EVENT_MOUSE_BUTTON_DOWN) {
            self.ios.tap = None;
            self.ios.finger = None;
            if self.ios.press.take().is_none() {
                self.ios.press = Some(Press {
                    source,
                    start: point,
                    since: Instant::now(),
                    target: target(),
                });
            }
            return;
        }
        let Some(press) = self.ios.press.as_ref().filter(|p| p.source == source) else {
            return;
        };
        if kind == SDL_EVENT_PEN_PROXIMITY_OUT
            || press.since.elapsed() >= TAP.0
            || (point.0 - press.start.0)
                .abs()
                .max((point.1 - press.start.1).abs())
                >= TAP.1
        {
            self.ios.press = None;
        } else if matches!(kind, SDL_EVENT_PEN_UP | SDL_EVENT_MOUSE_BUTTON_UP) {
            let target = press.target;
            self.ios.press = None;
            self.tapped(target);
        }
    }

    fn tapped(&mut self, target: Target) {
        self.ios.tap = Some((Instant::now(), target));
        if self.ios.rect.is_some() && !matches!(target, Target::Relative) {
            self.ask_for(target);
        }
    }

    /// Without a location, give the PC time to lower an already focused field.
    fn settle(&mut self) {
        let Some((at, target)) = self.ios.tap else {
            return;
        };
        let age = at.elapsed();
        if age >= ASKED {
            self.ios.tap = None;
        } else if self.focused.is_none()
            && self.ios.host.is_some()
            && age >= SETTLED
            && (self.ios.rect.is_none() || matches!(target, Target::Relative))
        {
            self.ask_for(target);
        }
    }

    pub fn cancel_tap(&mut self) {
        self.ios.finger = None;
        self.ios.press = None;
        self.ios.tap = None;
    }

    pub(super) fn dismiss_ios(&mut self) {
        self.cancel_tap();
        self.ios.caret = None;
        if self.ios.host.is_none() {
            self.ios.rect = None;
        }
    }

    pub(super) fn sync_ios(&mut self, active: bool, shown: bool, hardware: bool) {
        if self.lowered.is_some() && self.held(false).is_none() {
            self.lowered = None;
            self.ios.rect = None;
            self.ios.caret = None;
        }
        // Return stops input. iPad's hide button only clears SDL_ScreenKeyboardShown
        // at keyboardDidHide, so leave ownership intact for apply to stop the session.
        // Our own secure-keyboard switch has already cleared started.
        if self.active() && (!active || !shown) {
            if !active {
                self.started = None;
            }
            self.put_away();
        } else if hardware && self.ios.host.is_some() {
            self.put_away();
        } else {
            self.settle();
        }
    }

    pub fn pan_target(&self, height: f32) -> Option<KeyboardPan> {
        (self.active() && (self.is_focused() || self.held(false).is_some()) && height > 0.0)
            .then_some(KeyboardPan {
                height,
                rect: self.ios.rect,
                caret: self.ios.caret,
            })
    }
}

/// A docked keyboard's height in points, and the target in unrotated stream coordinates.
#[derive(Clone, Copy, PartialEq)]
pub(crate) struct KeyboardPan {
    height: f32,
    rect: Option<FieldRect>,
    caret: Option<f32>,
}

impl KeyboardPan {
    /// Translate the final picture in render pixels, leaving the user's zoom and pan untouched.
    pub(crate) fn apply(
        self,
        dst: &mut SDL_FRect,
        height: i32,
        density: f32,
        safe_top: f32,
        flip: bool,
    ) {
        let visible = height as f32 - self.height * density;
        let top_limit = safe_top * density;
        if visible <= top_limit || dst.h <= 0.0 {
            return;
        }
        let y = |v: f32| dst.y + dst.h * if flip { 1.0 - v } else { v };
        let offset = |bottom: f32| (bottom + 8.0 * density - visible).max(0.0);
        let shift = if let Some(rect) = self.rect {
            let a = y(f32::from(rect.top) / f32::from(FieldRect::MAX));
            let b = y(rect.bottom_fraction());
            let shift = offset(a.max(b));
            let room = (a.min(b) - top_limit).max(0.0);
            if shift > room
                && let Some(tap) = self.caret
            {
                // In a tall editor the bottom edge can be far below the insertion point.
                offset(y(tap))
            } else {
                shift.min(room)
            }
        } else {
            self.caret.map_or(0.0, |tap| offset(y(tap)))
        };
        dst.y -= shift;
    }
}

#[cfg(test)]
mod tests;
