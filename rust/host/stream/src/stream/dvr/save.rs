//! Writing Stream DVR's files: a replay clip on a `dvr-write` thread of its own at below-normal
//! priority (the replay buffer's frames are shared, so the worker keeps taking the stream while
//! it runs), and a recording streamed fragment by fragment on a dedicated `dvr-rec-write` thread
//! so slow disk I/O or quota scans never stall `dvr-mux`. Making room (a full folder scan) and
//! the writability check happen on these writer threads, never on `dvr-mux`.
//!
//! Every file is written as `<id>.mp4.tmp`, synced, given its sidecar and renamed to
//! `<id>.mp4` (`crate::dvr_store`); a failed write deletes its `.tmp`. A replay clip writes a
//! draft sidecar before it muxes, like a recording does, so a stop mid-write salvages it under
//! its game and time instead of as an unknown epoch-0 clip.
use super::{Reply, Shared as DvrShared};
use crate::dvr_store;
use crate::state::Shared as HostShared;
use butterpollo_media_policy::dvr::{
    AudioPacket, ParamSets, StreamInfo, VideoCodec, VideoFrame,
    fmp4::{ClipInfo, Fragment, write_clip},
    quota,
    recorder::{RecPushFragment, Recorder},
    ring::Clip,
};
use rubylight_native_api::dvr::{ClipKind, ClipSummary};
use rubylight_protocol::stream_dvr::Reason;
use std::fs::File;
use std::io::{self, BufWriter, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const BUFFER: usize = 1 << 20;
/// Bounded fragment queue between `dvr-mux` and `dvr-rec-write` (~16 s of 2 s fragments).
const RECORDING_QUEUE_CAPACITY: usize = 8;
/// Windows' "There is not enough space on the disk".
const ERROR_DISK_FULL: i32 = 112;
const ERROR_HANDLE_DISK_FULL: i32 = 39;

/// The summary of a written clip.
pub(super) fn summary(id: &str, title: &str, kind: ClipKind, info: &ClipInfo) -> ClipSummary {
    ClipSummary {
        id: id.to_owned(),
        app_title: title.to_owned(),
        created_unix_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64),
        duration_ms: info.duration_ms,
        width: info.width,
        height: info.height,
        fps: (f64::from(info.fps) * 100.0).round() / 100.0,
        codec: codec_name(info.codec).into(),
        hdr: info.hdr,
        container: "mp4".into(),
        size_bytes: info.bytes,
        kind,
        recovered: false,
    }
}

/// The codec as clip summaries name it.
pub(super) fn codec_name(codec: VideoCodec) -> &'static str {
    match codec {
        VideoCodec::H264 => "h264",
        VideoCodec::Hevc => "hevc",
        VideoCodec::Av1 => "av1",
    }
}

/// The reason a write failed with `error`.
fn io_reason(error: &io::Error) -> Reason {
    match error.raw_os_error() {
        Some(ERROR_DISK_FULL | ERROR_HANDLE_DISK_FULL) => Reason::DiskFull,
        _ => Reason::IoError,
    }
}

/// The bytes `clip`'s frames and packets take, as the quota plan sees them before the muxer
/// adds its containers.
pub(super) fn clip_bytes(clip: &Clip) -> u64 {
    clip.video.iter().map(|f| f.data.len() as u64).sum::<u64>()
        + clip.audio.iter().map(|p| p.data.len() as u64).sum::<u64>()
}

/// A replay clip being written.
pub(super) struct ReplayJob {
    handle: JoinHandle<Result<ClipSummary, Reason>>,
    reply: Reply,
    /// `clip`'s bytes, so another writer's quota plan can count this job while it runs.
    bytes: u64,
}

impl ReplayJob {
    /// Starts writing `clip` as `id` in `dir`, making room on the writer thread. `in_flight`
    /// holds synthetic open entries for bytes already being written elsewhere (a running
    /// recording). Returns `reply` on spawn failure so the caller can answer it instead of
    /// dropping it.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn spawn(
        h: HostShared,
        dir: PathBuf,
        id: String,
        title: String,
        clip: Clip,
        limit: u64,
        in_flight: Vec<quota::StoredClip>,
        reply: Reply,
    ) -> Result<Self, (Reply, io::Error)> {
        let bytes = clip_bytes(&clip);
        match std::thread::Builder::new()
            .name("dvr-write".into())
            .spawn(move || {
                butterpollo_win_io::background_write::lower_current_thread();
                write_replay_planned(&h, &dir, &id, &title, &clip, limit, &in_flight)
            }) {
            Ok(handle) => Ok(Self {
                handle,
                reply,
                bytes,
            }),
            Err(error) => Err((reply, error)),
        }
    }

    pub(super) fn is_finished(&self) -> bool {
        self.handle.is_finished()
    }

    /// This job's estimated bytes, for other writers' quota plans.
    pub(super) fn estimated_bytes(&self) -> u64 {
        self.bytes
    }

    /// The written clip: waits unbounded with no deadline, or until `deadline` and then gives
    /// the reply back with `None` (the writer thread keeps writing, detached, and its clip is
    /// left for the next recovery to resolve).
    pub(super) fn join_at(
        self,
        deadline: Option<Instant>,
    ) -> (Reply, Option<Result<ClipSummary, Reason>>) {
        let Self {
            handle,
            reply,
            bytes: _,
        } = self;
        let result = match deadline {
            None => Some(handle.join().unwrap_or(Err(Reason::Unknown))),
            Some(at) => {
                while !handle.is_finished() && Instant::now() < at {
                    std::thread::sleep(Duration::from_millis(5));
                }
                handle
                    .is_finished()
                    .then(|| handle.join().unwrap_or(Err(Reason::Unknown)))
            }
        };
        (reply, result)
    }
}

/// Writes `clip` to `dir` as `id`; see the module documentation.
pub(super) fn write_replay(
    dir: &Path,
    id: &str,
    title: &str,
    clip: &Clip,
) -> Result<ClipSummary, Reason> {
    if dvr_store::refused(dir) {
        return Err(Reason::IoError);
    }
    let started = Instant::now();
    let temp = dvr_store::temp_path(dir, id);
    // The draft a crash salvage reads the game and time from (see the module documentation).
    let draft = ClipSummary {
        id: id.to_owned(),
        app_title: title.to_owned(),
        created_unix_ms: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_millis() as u64),
        codec: codec_name(clip.info.codec).into(),
        hdr: clip.info.hdr.is_some(),
        container: "mp4".into(),
        kind: ClipKind::Replay,
        ..Default::default()
    };
    let written = (|| -> Result<ClipInfo, Reason> {
        // A new profile has no clips folder until something makes it; the first save does.
        std::fs::create_dir_all(dir).map_err(|e| io_reason(&e))?;
        if let Err(error) = dvr_store::write_draft(dir, &draft) {
            tracing::warn!(%error, "stream dvr: the clip's draft sidecar was not written");
        }
        let file = File::create(&temp).map_err(|e| io_reason(&e))?;
        let mut out = BufWriter::with_capacity(BUFFER, file);
        let info = write_clip(&mut out, clip).map_err(|error| {
            tracing::warn!(%error, "stream dvr: the clip could not be muxed");
            Reason::IoError
        })?;
        let file = out.into_inner().map_err(|e| io_reason(e.error()))?;
        file.sync_all().map_err(|e| io_reason(&e))?;
        Ok(info)
    })();
    let result = written.and_then(|info| {
        let summary = summary(id, title, ClipKind::Replay, &info);
        dvr_store::write_sidecar(dir, &summary)
            .and_then(|()| std::fs::rename(&temp, dvr_store::video_path(dir, id)))
            .map_err(|e| io_reason(&e))?;
        Ok(summary)
    });
    match &result {
        Ok(summary) => tracing::info!(
            clip = id,
            duration_ms = summary.duration_ms,
            bytes = summary.size_bytes,
            write_ms = started.elapsed().as_millis() as u64,
            "stream dvr: clip saved"
        ),
        Err(reason) => {
            let _ = std::fs::remove_file(&temp);
            let _ = std::fs::remove_file(dvr_store::draft_path(dir, id));
            tracing::warn!(
                clip = id,
                reason = reason.as_str(),
                "stream dvr: clip not saved"
            );
        }
    }
    result
}

/// [`write_replay`] planned on the writer thread: the folder is made writable-checked and
/// room for the clip is made there (a full folder scan), counting `in_flight` bytes that are
/// being written elsewhere, so `dvr-mux` never stalls on either.
fn write_replay_planned(
    h: &HostShared,
    dir: &Path,
    id: &str,
    title: &str,
    clip: &Clip,
    limit: u64,
    in_flight: &[quota::StoredClip],
) -> Result<ClipSummary, Reason> {
    if !dvr_store::writable(dir) {
        return Err(Reason::IoError);
    }
    let bytes = clip_bytes(clip);
    h.dvr
        .make_room_with_in_flight(dir, bytes, bytes, limit, &[], in_flight)
        .map_err(|refusal| match refusal {
            quota::Refusal::DiskFull => Reason::DiskFull,
            _ => Reason::QuotaExceeded,
        })?;
    write_replay(dir, id, title, clip)
}

/// What a recording asks of the worker after a picture.
pub(super) enum RecordingStep {
    Continue,
    /// The stream's format changed at this keyframe: finish this part and start the next with
    /// it.
    Restart(VideoFrame),
    /// Pictures wait for the next keyframe: ask the encoder for one.
    AwaitKeyframe,
}

/// How finishing a recording ended: `summary` is the file that was saved (the salvaged
/// complete fragments when `error` is also set), `error` says the save was not clean.
pub(super) struct RecordingFinish {
    pub(super) summary: Option<ClipSummary>,
    pub(super) error: Option<Reason>,
}

/// Message sent from `dvr-mux` to the dedicated `dvr-rec-write` thread.
enum WriteMsg {
    Fragment {
        fragment: Fragment,
        checkpoint: ClipInfo,
        limit: u64,
    },
    Finish {
        tail: Option<Fragment>,
        checkpoint: ClipInfo,
        mehd_at: u64,
    },
}

/// Shared status between `Recording` (`dvr-mux`) and its background `dvr-rec-write` thread.
#[derive(Default)]
struct WriterShared {
    has_error: AtomicBool,
    error: Mutex<Option<Reason>>,
    abort: AtomicBool,
}

impl WriterShared {
    fn set_error(&self, reason: Reason) {
        let mut guard = self.error.lock().unwrap_or_else(PoisonError::into_inner);
        if guard.is_none() {
            *guard = Some(reason);
        }
        self.has_error.store(true, Ordering::Release);
    }

    fn error(&self) -> Option<Reason> {
        if !self.has_error.load(Ordering::Acquire) {
            return None;
        }
        *self.error.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A recording being written on a background `dvr-rec-write` thread.
pub(super) struct Recording {
    pub(super) id: String,
    part: u32,
    base: String,
    recorder: Recorder,
    pub(super) since: Instant,
    tx: SyncSender<WriteMsg>,
    handle: JoinHandle<Result<ClipSummary, Reason>>,
    shared: Arc<WriterShared>,
}

impl Recording {
    /// Opens part `part` of recording `base` with `first`, a keyframe, and spawns its
    /// background disk-writer thread.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn start(
        h: HostShared,
        dvr: Arc<DvrShared>,
        dir: &Path,
        base: &str,
        part: u32,
        title: &str,
        info: &StreamInfo,
        first: VideoFrame,
        fallback: Option<&ParamSets>,
        since: Instant,
    ) -> Result<Self, Reason> {
        let id = if part <= 1 {
            base.to_owned()
        } else {
            format!("{base}-part{part}")
        };
        if !quota::valid_clip_id(&id) || dvr_store::refused(dir) {
            return Err(Reason::IoError);
        }
        let (recorder, init) =
            Recorder::start_with_params(info, first, fallback).map_err(|error| {
                tracing::warn!(%error, "stream dvr: the recording could not start");
                Reason::IoError
            })?;
        let temp = dvr_store::temp_path(dir, &id);
        let opened = (|| -> io::Result<BufWriter<File>> {
            std::fs::create_dir_all(dir)?;
            let mut out = BufWriter::with_capacity(BUFFER, File::create(&temp)?);
            out.write_all(&init)?;
            out.flush()?;
            Ok(out)
        })();
        let out = opened.map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            io_reason(&e)
        })?;
        let draft = ClipSummary {
            id: id.clone(),
            app_title: title.to_owned(),
            created_unix_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_millis() as u64),
            codec: codec_name(info.codec).into(),
            hdr: info.hdr.is_some(),
            container: "mp4".into(),
            kind: ClipKind::Manual,
            ..Default::default()
        };
        if let Err(error) = dvr_store::write_draft(dir, &draft) {
            // Without it, a crash leaves this recording to be salvaged as a replay clip.
            tracing::warn!(%error, "stream dvr: the recording's draft sidecar was not written");
        }
        let (tx, rx) = sync_channel(RECORDING_QUEUE_CAPACITY);
        let shared = Arc::new(WriterShared::default());
        let writer_dir = dir.to_owned();
        let writer_id = id.clone();
        let writer_title = title.to_owned();
        let init_info = recorder.init_info();
        let mehd_at = recorder.mehd_at();
        let writer_shared = shared.clone();
        let handle = std::thread::Builder::new()
            .name("dvr-rec-write".into())
            .spawn(move || {
                run_recording_writer(
                    h,
                    dvr,
                    writer_dir,
                    writer_id,
                    writer_title,
                    out,
                    init_info,
                    mehd_at,
                    rx,
                    writer_shared,
                )
            })
            .map_err(|error| {
                tracing::warn!(%error, "stream dvr: the recording writer did not start");
                let _ = std::fs::remove_file(&temp);
                let _ = std::fs::remove_file(dvr_store::draft_path(dir, &id));
                Reason::IoError
            })?;
        tracing::info!(clip = %id, "stream dvr: recording started");
        Ok(Self {
            id,
            part: part.max(1),
            base: base.to_owned(),
            recorder,
            since,
            tx,
            handle,
            shared,
        })
    }

    pub(super) fn codec(&self) -> VideoCodec {
        self.recorder.info().codec
    }

    pub(super) fn params(&self) -> &ParamSets {
        self.recorder.params()
    }

    /// Bytes committed to the recording so far (init segment + all queued/written fragments).
    pub(super) fn written(&self) -> u64 {
        self.recorder.bytes()
    }

    /// Encoded video and audio bytes currently buffered in RAM awaiting the next fragment flush.
    pub(super) fn buffered_bytes(&self) -> u64 {
        self.recorder.buffered_bytes()
    }

    /// Any asynchronous error reported by the background `dvr-rec-write` thread.
    pub(super) fn error(&self) -> Option<Reason> {
        self.shared.error()
    }

    /// The next part's number, for [`Self::start`] after a [`RecordingStep::Restart`].
    pub(super) fn next_part(&self) -> (String, u32) {
        (self.base.clone(), self.part + 1)
    }

    /// Takes a picture; a full fragment is handed off to `dvr-rec-write` without blocking
    /// `dvr-mux`.
    pub(super) fn video(
        &mut self,
        limit: u64,
        info: &StreamInfo,
        frame: &VideoFrame,
    ) -> Result<RecordingStep, Reason> {
        if let Some(reason) = self.error() {
            return Err(reason);
        }
        match self.recorder.push_video_fragment(info, frame.clone()) {
            RecPushFragment::Buffered => Ok(RecordingStep::Continue),
            RecPushFragment::Restart(frame) => Ok(RecordingStep::Restart(frame)),
            RecPushFragment::AwaitingKeyframe => Ok(RecordingStep::AwaitKeyframe),
            RecPushFragment::Fragment {
                fragment,
                checkpoint,
            } => match self.tx.try_send(WriteMsg::Fragment {
                fragment,
                checkpoint,
                limit,
            }) {
                Ok(()) => Ok(RecordingStep::Continue),
                Err(TrySendError::Full(_)) => {
                    tracing::warn!(
                        clip = %self.id,
                        "stream dvr: recording disk writer fell behind; stopping recording"
                    );
                    self.shared.abort.store(true, Ordering::Release);
                    Err(self.error().unwrap_or(Reason::IoError))
                }
                Err(TrySendError::Disconnected(_)) => Err(self.error().unwrap_or(Reason::IoError)),
            },
        }
    }

    pub(super) fn audio(&mut self, packet: AudioPacket) {
        self.recorder.push_audio(packet);
    }

    /// A tapped copy was lost: pictures wait for the next keyframe.
    pub(super) fn discontinuity(&mut self) {
        self.recorder.discontinuity();
    }

    /// Finishes the file and joins the writer thread without a deadline.
    pub(super) fn finish(self) -> RecordingFinish {
        self.finish_at(None)
    }

    /// [`Self::finish`] waiting at most until `deadline` for the writer thread: a writer
    /// still busy then keeps writing detached (its `.tmp` is left for the next recovery) and
    /// the finish reports an error with no summary instead of blocking its caller forever.
    pub(super) fn finish_at(self, deadline: Option<Instant>) -> RecordingFinish {
        let Self {
            recorder,
            tx,
            handle,
            shared,
            id,
            ..
        } = self;
        if shared.abort.load(Ordering::Acquire) || shared.has_error.load(Ordering::Acquire) {
            // An earlier fragment failed or the queue overflowed: do not enqueue a tail, and
            // signal abort so the writer finalizes at `last_good` without blocking on `tx`.
            shared.abort.store(true, Ordering::Release);
            drop(tx);
        } else {
            let finished = recorder.finish_fragment();
            let message = WriteMsg::Finish {
                tail: finished.tail,
                checkpoint: finished.info,
                mehd_at: finished.mehd_at,
            };
            let sent = match deadline {
                None => tx.send(message).is_ok(),
                Some(at) => {
                    // `SyncSender` has no stable timed send: poll `try_send`
                    // (as `video` above does) until the deadline, so a writer
                    // stuck on disk still cannot hold the finish forever.
                    let mut pending = message;
                    loop {
                        match tx.try_send(pending) {
                            Ok(()) => break true,
                            Err(TrySendError::Disconnected(_)) => break false,
                            Err(TrySendError::Full(returned)) => {
                                pending = returned;
                                let remaining = at.saturating_duration_since(Instant::now());
                                if remaining.is_zero() {
                                    break false;
                                }
                                std::thread::sleep(remaining.min(Duration::from_millis(5)));
                            }
                        }
                    }
                }
            };
            drop(tx);
            if !sent {
                shared.abort.store(true, Ordering::Release);
                tracing::warn!(clip = %id, "stream dvr: the recording writer did not take the finish");
            }
        }
        let joined = match deadline {
            None => Some(handle.join().unwrap_or(Err(Reason::Unknown))),
            Some(at) => {
                while !handle.is_finished() && Instant::now() < at {
                    std::thread::sleep(Duration::from_millis(5));
                }
                if handle.is_finished() {
                    Some(handle.join().unwrap_or(Err(Reason::Unknown)))
                } else {
                    // Dropping the handle detaches the thread; it finalizes (or is recovered)
                    // on its own, so no summary can be reported here.
                    tracing::warn!(clip = %id, "stream dvr: the recording writer is still finishing past the deadline; its clip is left for recovery");
                    None
                }
            }
        };
        // A writer that cut the file back to its last good fragment still returns the salvaged
        // summary; the shared error/abort is what says it was not a clean save, and the caller
        // must answer Failed with that summary rather than Saved.
        let shared_error = shared.error().or_else(|| {
            shared
                .abort
                .load(Ordering::Acquire)
                .then_some(Reason::IoError)
        });
        match joined {
            Some(Ok(summary)) => RecordingFinish {
                summary: Some(summary),
                error: shared_error,
            },
            Some(Err(reason)) => RecordingFinish {
                summary: None,
                error: Some(shared_error.unwrap_or(reason)),
            },
            None => RecordingFinish {
                summary: None,
                error: Some(shared_error.unwrap_or(Reason::IoError)),
            },
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_recording_writer(
    h: HostShared,
    dvr: Arc<DvrShared>,
    dir: PathBuf,
    id: String,
    title: String,
    mut out: BufWriter<File>,
    mut last_good: ClipInfo,
    mehd_at: u64,
    rx: Receiver<WriteMsg>,
    shared: Arc<WriterShared>,
) -> Result<ClipSummary, Reason> {
    butterpollo_win_io::background_write::lower_current_thread();
    let mut failed: Option<Reason> = None;
    let mut finish_msg: Option<(Option<Fragment>, ClipInfo, u64)> = None;
    while let Ok(msg) = rx.recv() {
        match msg {
            WriteMsg::Fragment {
                fragment,
                checkpoint,
                limit,
            } => {
                if failed.is_some() || shared.abort.load(Ordering::Acquire) {
                    continue;
                }
                let fragment_bytes = fragment.byte_len();
                // `incoming` already counts this recording's own bytes; a replay clip being
                // written beside it is the in-flight bytes the plan must also count.
                let replay_bytes = dvr.live().replay_in_flight_bytes;
                let in_flight: Vec<quota::StoredClip> = (replay_bytes > 0)
                    .then(|| quota::StoredClip {
                        id: format!("{id}-replay-in-flight"),
                        bytes: replay_bytes,
                        created_unix_ms: 0,
                        kind: quota::ClipKind::Manual,
                        open: true,
                    })
                    .into_iter()
                    .collect();
                if let Err(refusal) = h.dvr.make_room_with_in_flight(
                    &dir,
                    last_good.bytes + fragment_bytes,
                    fragment_bytes,
                    limit,
                    std::slice::from_ref(&id),
                    &in_flight,
                ) {
                    let reason = match refusal {
                        quota::Refusal::DiskFull => Reason::DiskFull,
                        _ => Reason::QuotaExceeded,
                    };
                    failed = Some(reason);
                    shared.set_error(reason);
                    continue;
                }
                match fragment.write_to(&mut out).and_then(|_| out.flush()) {
                    Ok(()) => {
                        last_good = checkpoint;
                    }
                    Err(error) => {
                        let reason = io_reason(&error);
                        failed = Some(reason);
                        shared.set_error(reason);
                    }
                }
            }
            WriteMsg::Finish {
                tail,
                checkpoint,
                mehd_at,
            } => {
                finish_msg = Some((tail, checkpoint, mehd_at));
                break;
            }
        }
    }
    let aborted = shared.abort.load(Ordering::Acquire);
    if finish_msg.is_none() && !aborted && failed.is_none() {
        // Dropped without `finish()` (e.g., panic unwind): leave `.tmp` for startup salvage.
        return Err(Reason::Unknown);
    }
    let temp = dvr_store::temp_path(&dir, &id);
    let broken = failed.is_some() || aborted;
    let result = (|| -> Result<ClipSummary, Reason> {
        let (final_info, final_mehd_at, mut file) = if broken {
            // Whatever of the failed fragment is still buffered is dropped, not written.
            let (file, _unwritten) = out.into_parts();
            if last_good.duration_ms == 0 {
                // Not one fragment was written: there is no clip to keep.
                drop(file);
                let _ = std::fs::remove_file(&temp);
                let _ = std::fs::remove_file(dvr_store::draft_path(&dir, &id));
                return Err(failed.unwrap_or(Reason::IoError));
            }
            file.set_len(last_good.bytes).map_err(|e| io_reason(&e))?;
            (last_good, mehd_at, file)
        } else {
            let (tail, checkpoint, patch_at) = finish_msg.unwrap();
            if let Some(tail) = tail {
                tail.write_to(&mut out).map_err(|e| io_reason(&e))?;
            }
            let file = out.into_inner().map_err(|e| io_reason(e.error()))?;
            (checkpoint, patch_at, file)
        };
        file.seek(SeekFrom::Start(final_mehd_at))
            .and_then(|_| file.write_all(&final_info.duration_ms.to_be_bytes()))
            .and_then(|()| file.sync_all())
            .map_err(|e| io_reason(&e))?;
        let mut summary = summary(&id, &title, ClipKind::Manual, &final_info);
        summary.size_bytes = file.metadata().map_err(|e| io_reason(&e))?.len();
        drop(file);
        dvr_store::write_sidecar(&dir, &summary)
            .and_then(|()| std::fs::rename(&temp, dvr_store::video_path(&dir, &id)))
            .map_err(|e| io_reason(&e))?;
        Ok(summary)
    })();
    match &result {
        Ok(summary) => {
            tracing::info!(
                clip = %id,
                duration_ms = summary.duration_ms,
                bytes = summary.size_bytes,
                "stream dvr: recording saved"
            );
        }
        Err(reason) => {
            // The complete fragments stay in the .tmp file: the next start salvages them.
            tracing::warn!(
                clip = %id,
                reason = reason.as_str(),
                "stream dvr: recording not finished"
            );
        }
    }
    result
}
