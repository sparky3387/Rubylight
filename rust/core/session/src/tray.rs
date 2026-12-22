//! What the notification-area icon says about the running app. An app
//! starting, pausing, resuming or stopping moves the icon and tooltip
//! only; it shows no notification.

use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

/// The icon's state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Icon {
    #[default]
    Idle,
    Streaming,
    Paused,
}
/// The running app and whether a client streams it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub app: Option<String>,
    pub streaming: bool,
    /// A session of any role is live (a stream, a remote monitor or an
    /// input-only session): the icon shows streaming even though no app
    /// runs and there is no pause to report.
    pub active: bool,
}
/// A notification: title and text.
pub type Notice = (&'static str, String);
/// Follows the running app. An app counts as streaming from its launch
/// until its stream ends, so the client connecting after the launch is no
/// pause and no resume.
#[derive(Clone, Debug, Default)]
pub struct Tracker {
    status: Status,
    paused: bool,
}
impl Tracker {
    pub fn icon(&self) -> Icon {
        if self.paused && self.status.app.is_some() {
            Icon::Paused
        } else if self.status.app.is_some() || self.status.active {
            Icon::Streaming
        } else {
            Icon::Idle
        }
    }
    pub fn app(&self) -> Option<&str> {
        self.status.app.as_deref()
    }
    /// The tooltip line, while an app runs.
    pub fn summary(&self) -> Option<String> {
        let app = self.status.app.as_ref()?;
        Some(if self.paused {
            format!("{app} is paused")
        } else {
            format!("Streaming {app}")
        })
    }
    /// Take the current status. Returns None when nothing changed, else
    /// Some(None): the change moves the icon and tooltip, and shows no
    /// notification. A launch, pause, resume or stop is the user's own
    /// doing on their client; the tray icon already says it.
    pub fn update(&mut self, current: Status) -> Option<Option<Notice>> {
        if current == self.status {
            return None;
        }
        let previous = std::mem::replace(&mut self.status, current);
        let current = &self.status;
        match (&previous.app, &current.app) {
            (_, Some(app)) if previous.app.as_ref() != Some(app) => {
                self.paused = false;
            }
            (Some(_), None) => {
                self.paused = false;
            }
            (Some(_), Some(_)) if previous.streaming && !current.streaming => {
                self.paused = true;
            }
            (Some(_), Some(_)) if self.paused && current.streaming => {
                self.paused = false;
            }
            _ => {}
        }
        Some(None)
    }
}

// The icon's badge is drawn by the Windows tray (`rust/windows/io/src/tray/status.rs`).

/// What clicking the tray's notification does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoticeAction {
    EnterPin,
    GuestJoin,
    QuitApp,
}
/// How the tray puts up a notice it just posted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Post {
    Show,
    /// Take down what is up first: a click on it would do this notice's action.
    ClearThenShow,
    /// Not now, see [`Notices`].
    Held,
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuedNotice {
    pub title: String,
    pub text: String,
    pub action: Option<NoticeAction>,
    /// The pairing request it asks about, which may end while it waits.
    pub request: Option<String>,
}
/// More than this many notices waiting means something is wrong: the oldest plain one goes.
const MOST_HELD: usize = 16;
/// How long a launch error keeps others waiting if Windows never says it went,
/// as it may not under Do Not Disturb. Well below a pairing request's 300 s.
const QUIT_HOLDS_FOR: Duration = Duration::from_secs(30);
/// A click this soon after a launch error's post was on the notification before it,
/// already on its way when the launch error came: nobody reads and clicks this fast.
const QUIT_CLICKABLE_AFTER: Duration = Duration::from_millis(500);
/// A timeout this soon after a post is for the notification that post replaced:
/// none of ours is up for less, and the message can't say which one it was.
const REPLACED_WITHIN: Duration = Duration::from_secs(2);
/// The tray has one notification slot and a click doesn't say which notification
/// it was on, so a click can only be matched to the last one posted. A notice that
/// quits the app therefore holds the slot: while it can be clicked, others wait,
/// and it never goes up over another one, whose click would then quit the app. A
/// request it takes down waits with them. Only a fresh click on a recent launch error
/// quits: an older notification left in the notification center can still be clicked,
/// and the tray's menu quits at any time.
#[derive(Debug, Default)]
pub struct Notices {
    action: Option<NoticeAction>,
    /// The requests put up, oldest first, until one is clicked or goes away.
    up: Vec<QueuedNotice>,
    held: VecDeque<QueuedNotice>,
    posted: Option<Instant>,
}
impl Notices {
    pub const fn new() -> Self {
        Self {
            action: None,
            up: Vec::new(),
            held: VecDeque::new(),
            posted: None,
        }
    }
    pub fn post(&mut self, notice: &QueuedNotice, now: Instant) -> Post {
        if notice.action == Some(NoticeAction::QuitApp) {
            for up in std::mem::take(&mut self.up) {
                self.hold(up);
            }
            self.action = notice.action;
            self.posted = Some(now);
            return Post::ClearThenShow;
        }
        if self.action == Some(NoticeAction::QuitApp) {
            self.hold(notice.clone());
            return Post::Held;
        }
        self.action = notice.action;
        if notice.action.is_some() {
            self.up.retain(|up| up.request != notice.request);
            // Nothing clears these under Do Not Disturb, and devices choose how often they ask.
            if self.up.len() >= MOST_HELD {
                self.up.remove(0);
            }
            self.up.push(notice.clone());
        }
        self.posted = Some(now);
        Post::Show
    }
    fn hold(&mut self, notice: QueuedNotice) {
        if notice.request.is_some() {
            self.held.retain(|held| held.request != notice.request);
        }
        if self.held.len() >= MOST_HELD {
            let oldest_plain = self.held.iter().position(|held| held.action.is_none());
            // A plain notice never costs a request its place.
            if oldest_plain.is_none() && notice.action.is_none() {
                tracing::warn!(dropped = ?notice, "too many tray notifications waiting");
                return;
            }
            let dropped = self.held.remove(oldest_plain.unwrap_or(0));
            tracing::warn!(?dropped, "too many tray notifications waiting");
        }
        self.held.push_back(notice);
    }
    /// What goes up now, requests last so that a click on what stays up opens the PIN.
    fn release(&mut self) -> Vec<QueuedNotice> {
        let mut released: Vec<_> = self.held.drain(..).collect();
        released.sort_by_key(|notice| notice.action.is_some());
        released
    }
    fn quit_older_than(&self, age: Duration, now: Instant) -> bool {
        self.action == Some(NoticeAction::QuitApp)
            && self.posted.is_some_and(|posted| now - posted >= age)
    }
    /// The notification was clicked: what to do, and what may go up now. A click
    /// too soon after a launch error leaves it and what waits for it as they are.
    pub fn clicked(&mut self, now: Instant) -> (Option<NoticeAction>, Vec<QueuedNotice>) {
        if self.action == Some(NoticeAction::QuitApp)
            && !self.quit_older_than(QUIT_CLICKABLE_AFTER, now)
        {
            tracing::info!("a click this soon after a launch error was on an older notification");
            return (None, Vec::new());
        }
        if self.quit_older_than(QUIT_HOLDS_FOR, now) {
            self.action = None;
        }
        self.up.clear();
        (self.action.take(), self.release())
    }
    /// It went away unclicked: what may go up now.
    pub fn timed_out(&mut self, now: Instant) -> Vec<QueuedNotice> {
        if self
            .posted
            .is_some_and(|posted| now - posted < REPLACED_WITHIN)
        {
            return Vec::new();
        }
        self.action = None;
        self.up.clear();
        self.release()
    }
    /// Another app runs or none does, so a click can't mean the one that quit.
    /// Only that goes: a device still waits for its PIN.
    pub fn app_changed(&mut self) -> Vec<QueuedNotice> {
        if self.action != Some(NoticeAction::QuitApp) {
            return Vec::new();
        }
        self.action = None;
        self.release()
    }
    /// Windows refused the notification, so no click will come for it.
    pub fn not_shown(&mut self) -> Vec<QueuedNotice> {
        self.action = None;
        self.up.clear();
        self.release()
    }
    /// A pairing request ended: nothing may ask about it later.
    pub fn request_ended(&mut self, request: &str) {
        let ended = |notice: &QueuedNotice| notice.request.as_deref() == Some(request);
        self.held.retain(|held| !ended(held));
        self.up.retain(|up| !ended(up));
    }
    /// A launch error that nobody answered gives way to what waits for it. With
    /// nothing waiting its click still stops quitting: under Do Not Disturb no timeout
    /// says it went, and a click on anything older would quit the app.
    pub fn tick(&mut self, now: Instant) -> Vec<QueuedNotice> {
        if !self.quit_older_than(QUIT_HOLDS_FOR, now) {
            return Vec::new();
        }
        self.action = None;
        self.release()
    }
    /// When [`Notices::tick`] next has something to do: the hold of a launch error ends.
    pub fn due(&self) -> Option<Instant> {
        let posted = self.posted?;
        (self.action == Some(NoticeAction::QuitApp)).then(|| posted + QUIT_HOLDS_FOR)
    }
}

#[cfg(test)]
mod tests;
