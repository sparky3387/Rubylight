//! The `dvr-mux` worker of one stream, at below-normal priority: it takes the tapped pictures
//! and Opus packets into the replay buffer (whole GOPs, bounded by `dvr_ring_seconds` and
//! `dvr_max_ram_mb`), asks the encoder for a keyframe every [`cadence::GOP_SECS`] seconds while
//! armed, writes a recording as it goes, starts replay clips on their own thread, answers
//! requests and tells the stream's device its state.
//!
//! It ends with its stream, when `dvr_enabled` is turned off, or when the session is gone, and
//! then finishes a recording and waits for a clip being written.
use super::save::{Recording, RecordingStep, ReplayJob};
use super::{Answer, Command, Reply, Shared};
use crate::state::{Session, Shared as HostShared};
use butterpollo_media_policy::dvr::{
    AudioPacket, HdrInfo, OpusConfig, ParamSets, StreamInfo, VideoCodec, VideoFrame,
    cadence::{self, KeyframeCadence},
    quota,
    ring::{Limits, Pushed, Ring},
    slices::{Reassembler, UnitKind},
};
use butterpollo_session::session::dvr_tap::{TapItem, TapUnit};
use rubylight_native_api::dvr::ClipKind;
use rubylight_protocol::stream_dvr::{
    ClipResult, HostState, Message, Outcome, Reason, State, clamp_clip_secs,
};
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};

/// How long the worker waits for a copy before it looks at requests and timers.
const TICK: Duration = Duration::from_millis(50);
/// How often a device that speaks 0x554A hears the state while nothing changes.
const STATE_EVERY: Duration = Duration::from_secs(5);
/// How often the worker reads `dvr_enabled`.
const CONFIG_EVERY: Duration = Duration::from_secs(1);
/// How long a failed write shows as the error state.
const ERROR_HOLD: Duration = Duration::from_secs(30);
/// The shortest gap between two keyframes the worker asks for.
const KEYFRAME_RETRY: Duration = Duration::from_secs(1);
/// Copies taken at once before requests are looked at again.
const BURST: usize = 64;

pub(super) struct Worker {
    h: HostShared,
    session: Weak<Session>,
    shared: Arc<Shared>,
    origin: Instant,
    info: StreamInfo,
    ring: Ring,
    slices: Reassembler,
    recycled: Vec<Vec<u8>>,
    cadence: KeyframeCadence,
    /// The first Opus packet's sample position and time; later packets follow its clock.
    audio_anchor: Option<(u64, u64)>,
    channels: u32,
    expected_video_seq: u64,
    video_drops_seen: u64,
    tail_drops_handled: u64,
    drops_seen: u64,
    recording: Option<Recording>,
    /// A recording asked for, which opens at the next keyframe: its id and when it was asked.
    pending_recording: Option<(String, Instant)>,
    job: Option<ReplayJob>,
    error: Option<(Reason, Instant)>,
    sent: Option<(State, Reason)>,
    sent_at: Instant,
    config_at: Instant,
    keyframe_asked: Option<Instant>,
    /// The saved clips' bytes, read after every write.
    quota_on_disk: u64,
}

impl Worker {
    pub(super) fn new(
        h: HostShared,
        session: Weak<Session>,
        shared: Arc<Shared>,
        limits: Limits,
    ) -> Self {
        let s = session.upgrade();
        let codec = s
            .as_ref()
            .and_then(|s| VideoCodec::from_negotiated(s.config.codec))
            .unwrap_or(VideoCodec::H264);
        // Armed after the audio thread opened its encoder: its layout so far.
        let audio = s.and_then(|s| s.dvr.last_opus_layout()).map(
            |(channels, streams, coupled, mapping)| OpusConfig {
                channels,
                streams,
                coupled,
                mapping,
            },
        );
        let channels = audio.as_ref().map_or(2, |a| u32::from(a.channels.max(1)));
        let now = Instant::now();
        Self {
            h,
            session,
            shared,
            // Capture times can be a little older than the worker.
            origin: now.checked_sub(Duration::from_secs(60)).unwrap_or(now),
            info: StreamInfo {
                codec,
                hdr: None,
                audio,
            },
            ring: Ring::new(limits),
            slices: Reassembler::default(),
            recycled: Vec::new(),
            cadence: KeyframeCadence::new(cadence::gop(cadence::GOP_SECS)),
            audio_anchor: None,
            channels,
            expected_video_seq: 0,
            video_drops_seen: 0,
            tail_drops_handled: 0,
            drops_seen: 0,
            recording: None,
            pending_recording: None,
            job: None,
            error: None,
            sent: None,
            sent_at: now,
            config_at: now,
            keyframe_asked: None,
            quota_on_disk: 0,
        }
    }

    pub(super) fn run(mut self, receiver: Receiver<TapItem>) {
        butterpollo_win_io::background_write::lower_current_thread();
        self.refresh_quota();
        loop {
            let drops_before = self.session.upgrade().map_or(0, |s| s.dvr.video_drops());
            let drained = match receiver.recv_timeout(TICK) {
                Ok(item) => {
                    self.take(item);
                    let mut taken = 0usize;
                    for item in receiver.try_iter().take(BURST) {
                        self.take(item);
                        taken += 1;
                    }
                    taken < BURST
                }
                Err(RecvTimeoutError::Timeout) => true,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            if self.shared.stopping() || self.session.upgrade().is_none_or(|s| s.stopping()) {
                break;
            }
            self.check_drops(drained, drops_before);
            for command in self.shared.take_commands() {
                self.command(command);
            }
            self.poll_job(false);
            if !self.tick(Instant::now()) {
                break;
            }
        }
        self.finish();
    }

    fn pts(&self, at: Instant) -> u64 {
        at.saturating_duration_since(self.origin).as_micros() as u64
    }

    fn take(&mut self, item: TapItem) {
        match item {
            TapItem::Video {
                seq,
                bytes,
                unit,
                idr,
                at,
                hdr,
            } => {
                if seq != self.expected_video_seq {
                    if let Some(gap) = seq.checked_sub(self.expected_video_seq) {
                        self.video_drops_seen = self.video_drops_seen.saturating_add(gap);
                    }
                    self.expected_video_seq = seq.wrapping_add(1);
                    self.slices.reset_recycling(&mut self.recycled);
                    self.drain_recycled();
                    self.discontinuity(Instant::now());
                } else {
                    self.expected_video_seq = seq.wrapping_add(1);
                }
                let kind = match unit {
                    TapUnit::Whole => UnitKind::Whole,
                    TapUnit::Slice(index) => UnitKind::Slice { index },
                    TapUnit::Last(index) => UnitKind::Last { index },
                };
                let pts_us = self.pts(at);
                let frame =
                    self.slices
                        .push_recycling(kind, idr, pts_us, bytes, &mut self.recycled);
                self.drain_recycled();
                if self.slices.take_discontinuity() {
                    self.discontinuity(Instant::now());
                }
                if let Some(frame) = frame {
                    self.video(frame, hdr);
                }
            }
            TapItem::Audio {
                bytes,
                at,
                position,
                interleaved,
            } => {
                let pts_us = self.audio_pts(at, position);
                let packet = AudioPacket {
                    pts_us,
                    samples: interleaved / self.channels.max(1),
                    data: Arc::new(bytes),
                };
                if let Some(recording) = &mut self.recording {
                    recording.audio(packet.clone());
                }
                self.ring.push_audio(packet);
            }
            TapItem::OpusLayout {
                channels,
                streams,
                coupled,
                mapping,
            } => {
                self.channels = u32::from(channels.max(1));
                self.info.audio = Some(OpusConfig {
                    channels,
                    streams,
                    coupled,
                    mapping,
                });
            }
        }
    }

    /// An Opus packet's time: the first packet's capture time, then its sample clock, taken
    /// again when the clock jumps (a new audio device starts over).
    fn audio_pts(&mut self, at: Instant, position: u64) -> u64 {
        let measured = self.pts(at);
        if let Some((anchor_position, anchor_pts)) = self.audio_anchor
            && position >= anchor_position
        {
            let derived = anchor_pts + (position - anchor_position) * 1_000_000 / 48_000;
            if derived.abs_diff(measured) < 200_000 {
                return derived;
            }
        }
        self.audio_anchor = Some((position, measured));
        measured
    }

    fn video(&mut self, frame: VideoFrame, hdr: bool) {
        let now = Instant::now();
        if hdr != self.info.hdr.is_some() {
            self.info.hdr = hdr.then(|| HdrInfo {
                metadata: self.session.upgrade().and_then(|s| {
                    *s.hdr_metadata
                        .read()
                        .unwrap_or_else(PoisonError::into_inner)
                }),
            });
        }
        // A recording that opens here starts with this keyframe (reusing the ring's parameter
        // sets when the keyframe omits them, or waiting for one that carries headers).
        let mut opened = false;
        if frame.idr {
            self.cadence.observe_idr(now);
            if self.pending_recording.is_some() {
                let fallback = self.ring.params_for(self.info.codec);
                let has_params = ParamSets::from_frame(self.info.codec, &frame.data)
                    .is_complete(self.info.codec)
                    || fallback.is_some();
                if has_params {
                    let (id, asked) = self.pending_recording.take().unwrap();
                    match Recording::start(
                        self.h.clone(),
                        self.shared.clone(),
                        &self.shared.clips_dir,
                        &id,
                        1,
                        &self.shared.app_title,
                        &self.info,
                        frame.clone(),
                        fallback,
                        asked,
                    ) {
                        Ok(recording) => {
                            *self
                                .shared
                                .recording_id
                                .lock()
                                .unwrap_or_else(PoisonError::into_inner) =
                                Some(recording.id.clone());
                            self.recording = Some(recording);
                            opened = true;
                        }
                        Err(reason) => self.fail(reason),
                    }
                } else {
                    self.ask_keyframe(now);
                }
            }
        }
        if let Some(recording) = self.recording.as_mut().filter(|_| !opened) {
            match recording.video(self.shared.quota_limit(), &self.info, &frame) {
                Ok(RecordingStep::Continue) => {}
                Ok(RecordingStep::AwaitKeyframe) => self.keyframe_due(now),
                Ok(RecordingStep::Restart(first)) => self.next_part(first),
                Err(reason) => {
                    tracing::warn!(reason = reason.as_str(), "stream dvr: recording stopped");
                    self.auto_stop_recording(reason);
                }
            }
        }
        if let Pushed::AwaitingKeyframe =
            self.ring
                .push_video_recycling(&self.info, frame, &mut self.recycled)
        {
            self.keyframe_due(now);
        }
        self.drain_recycled();
    }

    fn drain_recycled(&mut self) {
        for buf in self.recycled.drain(..) {
            butterpollo_win_graphics::frame_pool::give(buf);
        }
    }

    /// The stream's format changed mid-recording: this part is finished and the next starts.
    fn next_part(&mut self, first: VideoFrame) {
        let Some(recording) = self.recording.take() else {
            return;
        };
        let (base, part) = recording.next_part();
        let since = recording.since;
        let fallback = (recording.codec() == self.info.codec)
            .then(|| recording.params().clone())
            .or_else(|| self.ring.params_for(self.info.codec).cloned());
        if let Some(reason) = recording.finish().error {
            self.fail(reason);
        }
        self.refresh_quota();
        match Recording::start(
            self.h.clone(),
            self.shared.clone(),
            &self.shared.clips_dir,
            &base,
            part,
            &self.shared.app_title,
            &self.info,
            first,
            fallback.as_ref(),
            since,
        ) {
            Ok(recording) => {
                *self
                    .shared
                    .recording_id
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = Some(recording.id.clone());
                self.recording = Some(recording);
            }
            Err(reason) => {
                *self
                    .shared
                    .recording_id
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner) = None;
                self.fail(reason);
                if self.shared.client_speaks.load(Ordering::Acquire) {
                    self.post_clip(0, Outcome::Failed, reason, None);
                }
            }
        }
    }

    /// Copies were lost: the buffer and a recording wait for the next keyframe, which comes on
    /// the GOP cadence. A worker that keeps falling behind (a game that takes every core) so never
    /// puts more keyframes on the player's stream than the cadence promises.
    fn discontinuity(&mut self, now: Instant) {
        self.ring.discontinuity();
        if let Some(recording) = &mut self.recording {
            recording.discontinuity();
        }
        self.keyframe_due(now);
    }

    /// A keyframe the buffer waits for, asked for only once the last one is a GOP old; `tick`
    /// asks for it then if no frame comes meanwhile. A save or a recording asked for by the
    /// player asks at once ([`Self::ask_keyframe`]).
    fn keyframe_due(&mut self, now: Instant) {
        if self.cadence.due(now) {
            self.ask_keyframe(now);
        }
    }

    fn check_drops(&mut self, channel_drained: bool, drops_before: u64) {
        let Some(s) = self.session.upgrade() else {
            return;
        };
        let drops = s.dvr.drops();
        if drops > self.drops_seen {
            if self.drops_seen == 0 {
                tracing::warn!(
                    "stream dvr: the worker fell behind and dropped copies; clips resume at the next keyframe"
                );
            }
            self.drops_seen = drops;
            self.shared.tap_drops.store(drops, Ordering::Relaxed);
        }
        // In-band `seq` gaps in `take` already trigger `discontinuity()` at the exact dropped
        // video unit boundary. Only when `drops_before` (read before draining) still exceeds
        // both in-band gaps observed so far and previously handled tail drops — and the channel
        // is now drained — was a video unit dropped at the tail with no later item yet.
        if channel_drained
            && drops_before > self.video_drops_seen
            && drops_before > self.tail_drops_handled
        {
            let now = Instant::now();
            self.tail_drops_handled = drops_before;
            self.slices.reset_recycling(&mut self.recycled);
            self.drain_recycled();
            self.discontinuity(now);
        } else if s.dvr.video_drops() > self.video_drops_seen {
            self.keyframe_due(Instant::now());
        }
    }

    fn ask_keyframe(&mut self, now: Instant) {
        if self
            .keyframe_asked
            .is_some_and(|at| now.duration_since(at) < KEYFRAME_RETRY)
        {
            return;
        }
        self.keyframe_asked = Some(now);
        if let Some(s) = self.session.upgrade() {
            s.request_dvr_keyframe();
        }
    }

    fn fail(&mut self, reason: Reason) {
        self.error = Some((reason, Instant::now()));
    }

    fn command(&mut self, command: Command) {
        match command {
            Command::Query { request_id } => {
                self.shared.client_speaks.store(true, Ordering::Release);
                self.post_state(request_id);
            }
            Command::SaveClip { secs, reply } => self.save_clip(secs, reply),
            Command::StartRecord { reply } => {
                let result = self.start_recording();
                match (reply, result) {
                    (Reply::Control(request_id), Ok(())) => self.post_state(request_id),
                    (Reply::Control(request_id), Err(reason)) => {
                        self.post_clip(request_id, Outcome::Refused, reason, None)
                    }
                    (Reply::Api(answer), result) => {
                        let _ = answer
                            .try_send(result.map_or_else(Answer::Refused, |()| Answer::Started));
                    }
                }
            }
            Command::StopRecord { reply } => self.stop_recording(Some(reply)),
        }
    }

    fn save_clip(&mut self, secs: u16, reply: Reply) {
        let result = (|| {
            if self.job.is_some() {
                return Err(Reason::Busy);
            }
            if !self.ring.has_keyframe() {
                self.ask_keyframe(Instant::now());
                return Err(Reason::NoKeyframeYet);
            }
            let secs = clamp_clip_secs(secs, self.shared.capacity_secs());
            let clip = self
                .ring
                .snapshot(u64::from(secs) * 1_000_000)
                .map_err(|_| Reason::NoKeyframeYet)?;
            // No writable check or room-making here: both scan the folder, so they run on the
            // clip's writer thread (see `ReplayJob::spawn`), counting the recording's
            // in-flight bytes that the on-disk listing cannot see.
            Ok(clip)
        })();
        let clip = match result {
            Ok(clip) => clip,
            Err(reason) => {
                if matches!(
                    reason,
                    Reason::DiskFull | Reason::QuotaExceeded | Reason::IoError
                ) {
                    self.fail(reason);
                }
                return self.answer(reply, Err((Outcome::Refused, reason, None)));
            }
        };
        let id = crate::dvr_store::new_id(ClipKind::Replay, SystemTime::now());
        let in_flight: Vec<quota::StoredClip> = self
            .recording
            .as_ref()
            .map(|r| quota::StoredClip {
                id: r.id.clone(),
                bytes: r.written().saturating_add(r.buffered_bytes()),
                created_unix_ms: 0,
                kind: quota::ClipKind::Manual,
                open: true,
            })
            .into_iter()
            .collect();
        match ReplayJob::spawn(
            self.h.clone(),
            self.shared.clips_dir.clone(),
            id,
            self.shared.app_title.clone(),
            clip,
            self.shared.quota_limit(),
            in_flight,
            reply,
        ) {
            Ok(job) => self.job = Some(job),
            Err((reply, error)) => self.spawn_failed(reply, &error),
        }
    }

    fn spawn_failed(&mut self, reply: Reply, error: &std::io::Error) {
        tracing::warn!(%error, "stream dvr: the clip writer did not start");
        self.fail(Reason::IoError);
        self.answer(reply, Err((Outcome::Failed, Reason::IoError, None)));
    }

    fn poll_job(&mut self, wait: bool) {
        self.poll_job_until(wait, None);
    }

    /// Takes a finished clip job's answer; with `wait`, joins it, waiting at most until
    /// `deadline` when one is given (a writer past it is answered Busy and left detached).
    fn poll_job_until(&mut self, wait: bool, deadline: Option<Instant>) {
        if !self
            .job
            .as_ref()
            .is_some_and(|job| wait || job.is_finished())
        {
            return;
        }
        let Some(job) = self.job.take() else {
            return;
        };
        let (reply, joined) = job.join_at(if wait { deadline } else { None });
        self.refresh_quota();
        let result = match joined {
            Some(Ok(clip)) => {
                self.error = None;
                Ok(clip)
            }
            Some(Err(reason)) => {
                self.fail(reason);
                // A refusal from the writer thread's room-making is a refusal, not a failed
                // write; the device hears the distinction.
                let outcome = if matches!(reason, Reason::QuotaExceeded | Reason::DiskFull) {
                    Outcome::Refused
                } else {
                    Outcome::Failed
                };
                Err((outcome, reason, None))
            }
            None => {
                tracing::warn!(
                    "stream dvr: a clip writer was still writing past the deadline; its clip is left for recovery"
                );
                self.fail(Reason::Busy);
                Err((Outcome::Failed, Reason::Busy, None))
            }
        };
        self.answer(reply, result);
    }

    fn start_recording(&mut self) -> Result<(), Reason> {
        if self.recording.is_some() || self.pending_recording.is_some() {
            return Ok(());
        }
        if !crate::dvr_store::writable(&self.shared.clips_dir) {
            return Err(Reason::IoError);
        }
        // A replay clip being written beside the new recording counts against the quota too.
        let in_flight: Vec<quota::StoredClip> = self
            .job
            .as_ref()
            .filter(|job| job.estimated_bytes() > 0)
            .map(|job| quota::StoredClip {
                id: "replay-in-flight".into(),
                bytes: job.estimated_bytes(),
                created_unix_ms: 0,
                kind: quota::ClipKind::Manual,
                open: true,
            })
            .into_iter()
            .collect();
        self.h
            .dvr
            .make_room_with_in_flight(
                &self.shared.clips_dir,
                0,
                0,
                self.shared.quota_limit(),
                &[],
                &in_flight,
            )
            .map_err(|refusal| match refusal {
                quota::Refusal::DiskFull => Reason::DiskFull,
                _ => Reason::QuotaExceeded,
            })?;
        let id = crate::dvr_store::new_id(ClipKind::Manual, SystemTime::now());
        self.pending_recording = Some((id, Instant::now()));
        self.ask_keyframe(Instant::now());
        Ok(())
    }

    fn stop_recording(&mut self, reply: Option<Reply>) {
        self.stop_recording_at(reply, None);
    }

    /// Stops the recording, waiting at most until `deadline` for its writer thread when one is
    /// given. A recording whose writer reported an error or was aborted is answered Failed
    /// with the salvaged summary attached (the device hears both), never Saved.
    fn stop_recording_at(&mut self, reply: Option<Reply>, deadline: Option<Instant>) {
        let pending = self.pending_recording.take().is_some();
        let result = match self.recording.take() {
            Some(recording) => {
                let finished = recording.finish_at(deadline);
                match (finished.summary, finished.error) {
                    (Some(summary), None) => Ok(summary),
                    (summary, Some(reason)) => Err((Outcome::Failed, reason, summary)),
                    (None, None) => Err((Outcome::Failed, Reason::Unknown, None)),
                }
            }
            None => Err((
                Outcome::Refused,
                if pending {
                    Reason::NoKeyframeYet
                } else {
                    Reason::None
                },
                None,
            )),
        };
        *self
            .shared
            .recording_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        self.refresh_quota();
        if let Err((Outcome::Failed, reason, _)) = &result {
            self.fail(*reason);
        }
        if let Some(reply) = reply {
            self.answer(reply, result);
        }
    }

    fn auto_stop_recording(&mut self, reason: Reason) {
        self.pending_recording = None;
        let saved = self
            .recording
            .take()
            .and_then(|recording| recording.finish().summary);
        *self
            .shared
            .recording_id
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = None;
        self.refresh_quota();
        self.fail(reason);
        if self.shared.client_speaks.load(Ordering::Acquire) {
            self.post_clip(0, Outcome::Failed, reason, saved.as_ref());
        }
    }

    fn answer(
        &mut self,
        reply: Reply,
        result: Result<
            rubylight_native_api::dvr::ClipSummary,
            (
                Outcome,
                Reason,
                Option<rubylight_native_api::dvr::ClipSummary>,
            ),
        >,
    ) {
        match reply {
            Reply::Api(answer) => {
                let _ = answer.try_send(match result {
                    Ok(clip) => Answer::Saved(clip),
                    Err((Outcome::Refused, reason, _)) => Answer::Refused(reason),
                    Err((_, reason, _)) => Answer::Failed(reason),
                });
            }
            Reply::Control(request_id) => match result {
                Ok(clip) => self.post_clip(request_id, Outcome::Saved, Reason::None, Some(&clip)),
                Err((outcome, reason, clip)) => {
                    self.post_clip(request_id, outcome, reason, clip.as_ref())
                }
            },
        }
    }

    /// A running recording outranks a clip being written and a held error, so the device keeps
    /// its Stop; a refused clip is answered to its request.
    fn state(&self) -> (State, Reason) {
        if self.recording.is_some() || self.pending_recording.is_some() {
            return (State::Recording, Reason::None);
        }
        if let Some((reason, at)) = self.error
            && at.elapsed() < ERROR_HOLD
        {
            return (State::Error, reason);
        }
        if self.job.is_some() {
            (State::Saving, Reason::None)
        } else {
            (State::Armed, Reason::None)
        }
    }

    fn host_state(&self, request_id: u32) -> HostState {
        let live = self.shared.live();
        HostState {
            request_id,
            state: live.state,
            reason: live.reason,
            ring_buffered_secs: live.buffered_secs,
            ring_capacity_secs: self.shared.capacity_secs(),
            recording_elapsed_secs: live
                .recording_since
                .map_or(0, |since| since.elapsed().as_secs() as u32),
            quota_used_bytes: live.quota_used_bytes,
            quota_limit_bytes: self.shared.quota_limit(),
        }
    }

    fn post(&self, message: Message) {
        if let (Some(s), Some(frame)) = (self.session.upgrade(), message.encode()) {
            s.dvr.post(frame);
        }
    }

    fn post_state(&mut self, request_id: u32) {
        self.update_live();
        self.post(Message::State(self.host_state(request_id)));
        self.sent = Some(self.state());
        self.sent_at = Instant::now();
    }

    fn post_clip(
        &mut self,
        request_id: u32,
        outcome: Outcome,
        reason: Reason,
        clip: Option<&rubylight_native_api::dvr::ClipSummary>,
    ) {
        self.post(Message::Clip(ClipResult {
            request_id,
            outcome,
            reason,
            duration_secs: clip.map_or(0, |c| {
                (c.duration_ms / 1000).min(u64::from(u16::MAX)) as u16
            }),
            file_bytes: clip.map_or(0, |c| c.size_bytes),
            clip_id: clip.map(|c| c.id.clone()).unwrap_or_default(),
        }));
    }

    fn refresh_quota(&mut self) {
        // The fast scan sums file lengths without parsing every sidecar.
        self.quota_on_disk = crate::dvr_store::used_bytes_fast(&self.shared.clips_dir);
    }

    fn update_live(&mut self) {
        let (state, reason) = self.state();
        let replay_in_flight_bytes = self.job.as_ref().map_or(0, ReplayJob::estimated_bytes);
        let quota_used_bytes = self
            .quota_on_disk
            .saturating_add(replay_in_flight_bytes)
            .saturating_add(
                self.recording
                    .as_ref()
                    .map_or(0, |r| r.written().saturating_add(r.buffered_bytes())),
            );
        let buffered_secs = (self.ring.buffered_us() / 1_000_000).min(u64::from(u16::MAX)) as u16;
        let recording_since = self
            .recording
            .as_ref()
            .map(|r| r.since)
            .or(self.pending_recording.as_ref().map(|(_, at)| *at));
        self.shared.set_live(|live| {
            live.state = state;
            live.reason = reason;
            live.buffered_secs = buffered_secs;
            live.recording_since = recording_since;
            live.quota_used_bytes = quota_used_bytes;
            live.replay_in_flight_bytes = replay_in_flight_bytes;
        });
    }

    /// Enforces the DVR quota against bytes buffered in an open recording even when video is
    /// static and no fragment has flushed recently.
    fn enforce_buffered_quota(&mut self) {
        let Some(recording) = &self.recording else {
            return;
        };
        let buffered = recording.buffered_bytes();
        let projected = recording.written().saturating_add(buffered);
        if buffered == 0
            || self.quota_on_disk.saturating_add(projected) <= self.shared.quota_limit()
        {
            return;
        }
        // `incoming` already counts this recording; a replay clip being written beside it is
        // the in-flight bytes the plan must also count.
        let in_flight: Vec<quota::StoredClip> = self
            .job
            .as_ref()
            .filter(|job| job.estimated_bytes() > 0)
            .map(|job| quota::StoredClip {
                id: "replay-in-flight".into(),
                bytes: job.estimated_bytes(),
                created_unix_ms: 0,
                kind: quota::ClipKind::Manual,
                open: true,
            })
            .into_iter()
            .collect();
        match self.h.dvr.make_room_with_in_flight(
            &self.shared.clips_dir,
            projected,
            buffered,
            self.shared.quota_limit(),
            std::slice::from_ref(&recording.id),
            &in_flight,
        ) {
            Ok(_) => self.refresh_quota(),
            Err(refusal) => {
                let reason = match refusal {
                    quota::Refusal::DiskFull => Reason::DiskFull,
                    _ => Reason::QuotaExceeded,
                };
                tracing::warn!(
                    reason = reason.as_str(),
                    buffered_bytes = buffered,
                    "stream dvr: recording stopped because buffered bytes exceeded quota"
                );
                self.auto_stop_recording(reason);
            }
        }
    }

    /// Timers: the keyframe cadence, the state for the device, the setting. `false` ends the
    /// worker.
    fn tick(&mut self, now: Instant) -> bool {
        if self.cadence.due(now) {
            self.ask_keyframe(now);
        }
        if now.duration_since(self.config_at) >= CONFIG_EVERY {
            self.config_at = now;
            // Ring length, memory ceiling and quota apply live; the clips folder cannot move
            // under this worker and stays the arm-time one until the next stream (status says
            // so in its settings note).
            let (capacity_secs, quota_limit, limits) = {
                let config = self.h.config.read().unwrap_or_else(PoisonError::into_inner);
                if !config.dvr_enabled() {
                    tracing::info!("stream dvr: turned off during the stream");
                    return false;
                }
                let capacity_secs = config.dvr_ring_seconds();
                (
                    capacity_secs,
                    crate::dvr_store::quota_bytes(&config),
                    Limits {
                        max_us: u64::from(capacity_secs) * 1_000_000,
                        max_bytes: config.dvr_max_ram_mb() as usize * 1024 * 1024,
                    },
                )
            };
            if self.ring.limits() != limits {
                self.ring.set_limits_recycling(limits, &mut self.recycled);
                self.drain_recycled();
            }
            self.shared.set_live_limits(capacity_secs, quota_limit);
        }
        if let Some(reason) = self.recording.as_ref().and_then(Recording::error) {
            tracing::warn!(reason = reason.as_str(), "stream dvr: recording stopped");
            self.auto_stop_recording(reason);
        }
        self.enforce_buffered_quota();
        self.update_live();
        if self.shared.client_speaks.load(Ordering::Acquire)
            && (self.sent != Some(self.state()) || now.duration_since(self.sent_at) >= STATE_EVERY)
        {
            self.post_state(0);
        }
        true
    }

    fn finish(mut self) {
        // Bounded by the same budget the stream end waits: a writer thread stuck on disk must
        // not keep this worker (and with it the replay buffer's registration) alive forever.
        let deadline = Instant::now() + super::END_WAIT;
        // Nothing waits on a worker that no longer reads: what is queued is answered now, a
        // stop with the finished recording.
        let mut stop = None;
        for command in self.shared.close() {
            match command {
                Command::StopRecord { reply } if stop.is_none() => stop = Some(reply),
                Command::Query { request_id } => self.post_finished_state(request_id),
                Command::SaveClip { reply, .. }
                | Command::StartRecord { reply }
                | Command::StopRecord { reply } => {
                    self.answer(reply, Err((Outcome::Refused, Reason::NotStreaming, None)))
                }
            }
        }
        // The recording first: it is the file a slow clip write must not keep from finishing.
        self.stop_recording_at(stop, Some(deadline));
        self.poll_job_until(true, Some(deadline));
        self.shared.set_live(|live| {
            live.state = State::Off;
            live.reason = Reason::NotStreaming;
            live.recording_since = None;
        });
        if let Some(s) = self.session.upgrade() {
            s.dvr.disarm();
        }
        self.h.dvr.unregister(&self.shared.session_id, &self.shared);
        tracing::info!(tap_drops = self.drops_seen, "stream dvr ended");
        super::arm_owner(&self.h);
    }

    /// The state a query gets from a worker that is finishing: off, nothing streaming.
    fn post_finished_state(&mut self, request_id: u32) {
        self.post(Message::State(HostState {
            request_id,
            state: State::Off,
            reason: Reason::NotStreaming,
            ring_buffered_secs: 0,
            ring_capacity_secs: self.shared.capacity_secs(),
            recording_elapsed_secs: 0,
            quota_used_bytes: self.quota_on_disk,
            quota_limit_bytes: self.shared.quota_limit(),
        }));
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.slices.reset_recycling(&mut self.recycled);
        self.ring.clear_recycling(&mut self.recycled);
        self.drain_recycled();
    }
}

#[cfg(test)]
mod tests;
