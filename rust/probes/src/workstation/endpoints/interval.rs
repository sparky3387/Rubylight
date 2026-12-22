//! Console-side evidence for a silent render after child-session startup.
//! Neither this second subscription nor the two reply boundaries replace
//! the full connection watch. Nothing here opens or routes a stream.

use super::super::{console_audio::Activity, link::SpeakerReplies};
use super::{AudioStage, ConsoleAudio};
use anyhow::{Context, Result, ensure};
use butterpollo_win_io::audio_route::workstation::SilenceWindow;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

pub(super) struct Measurement {
    strict: SilenceWindow,
    published: Instant,
    baseline: Option<(u32, Activity)>,
    observed: Option<(u32, u32)>,
}

impl ConsoleAudio {
    /// Two fresh logons delivered a property notification about twelve
    /// seconds into setup, even without worker playback. Do not start a
    /// worker on a timer alone. Reacquire the exact inventory, check it
    /// across another two seconds, then keep both watches through teardown.
    pub fn prepare_silent_interval(
        &mut self,
        mut verify: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        let mut observe = |audio: &mut Self, duration| -> Result<()> {
            let started = Instant::now();
            let mut next = started;
            while started.elapsed() < duration {
                verify()?;
                audio.check_events()?;
                if Instant::now() >= next {
                    audio.recheck()?;
                    next = Instant::now() + Duration::from_millis(500);
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            audio.recheck()
        };
        ensure!(self.interval.is_none(), "speaker interval already started");
        observe(self, Duration::from_secs(13))?;
        let strict = SilenceWindow::open(
            self.sessions
                .pin
                .as_ref()
                .context(AudioStage("device_identity"))?,
        )?;
        observe(self, Duration::from_secs(2))?;
        strict.recheck(
            self.sessions
                .pin
                .as_ref()
                .context(AudioStage("device_identity"))?,
        )?;
        verify()?;
        self.interval = Some(Measurement {
            strict,
            published: Instant::now(),
            baseline: None,
            observed: None,
        });
        Ok(())
    }

    /// Called after polling the pipe. A sample taken before the first
    /// reply belongs to setup. A later one cannot extend a closed interval.
    pub fn mark_speaker_replies(&mut self, replies: SpeakerReplies) {
        let (Some(window), Some(trace)) = (&mut self.interval, &self.sessions.trace) else {
            return;
        };
        if window.observed.is_some() || replies.first.is_none() {
            return;
        }
        if replies.second.is_none() {
            window
                .baseline
                .get_or_insert_with(|| (self.samples, trace.activity()));
        } else if let Some((before, active)) = window.baseline.take() {
            window.observed = Some((
                self.samples.saturating_sub(before),
                trace.active_since(active),
            ));
        }
    }

    pub fn finish_silent_interval(
        &mut self,
        replies: SpeakerReplies,
        disconnect: Instant,
        cleanup: Instant,
    ) -> Option<Value> {
        let window = self.interval.take()?;
        let (samples, active) = window.observed?;
        let (origin, opened, observed) = window.strict.finish(self.sessions.pin.as_ref()?).ok()?;
        let ms = |at: Instant| u64::try_from(at.checked_duration_since(origin)?.as_millis()).ok();
        Some(json!({
            "version":1, "independent_watch":true,
            "opened_ms":ms(opened)?, "published_ms":ms(window.published)?,
            "first_confirmation_ms":ms(replies.first?)?,
            "second_confirmation_ms":ms(replies.second?)?,
            "disconnect_ms":ms(disconnect)?, "cleanup_ms":ms(cleanup)?,
            "observed_ms":ms(observed)?, "samples":samples, "active_samples":active
        }))
    }
}
