//! Encoder output: QueryOutput, the units and frames it returns, what each
//! one tells the backlog, the references and recovery, and frames AMF never
//! returned.
use super::*;

pub(super) fn output_is_idr(picture_type: Option<i64>, requested_idr: bool) -> bool {
    // A driver may not expose the output-type property. Use the request attached
    // to this output's PTS; the global input counter can already be several
    // frames ahead, or continue an earlier encoder's frame numbering.
    picture_type.map_or(requested_idr, |kind| kind == 0)
}
/// Gate for dropping output units after a `RepairHeaders` rewrite fails until
/// a *subsequent* requested keyframe begins at its first unit. Recording the
/// last dropped PTS ensures remaining slices of a failed multi-slice IDR
/// (which still carry `idr && requested_idr == true` while the submission
/// stays in `in_flight`) cannot prematurely clear the drop state and emit a
/// headless IDR missing VPS/SPS/PPS and slice 0.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum RepairDrop {
    #[default]
    Off,
    Dropping {
        last_dropped_pts: i64,
    },
}
impl RepairDrop {
    pub(super) fn fail(&mut self, pts: i64) {
        *self = Self::Dropping {
            last_dropped_pts: pts,
        };
    }
    /// Returns true when the unit for `pts` may pass through; clears the gate
    /// only on a requested keyframe belonging to a frame whose earlier slices
    /// were not dropped.
    pub(super) fn allow(&mut self, pts: i64, requested_keyframe: bool) -> bool {
        match *self {
            Self::Off => true,
            Self::Dropping { last_dropped_pts } => {
                if requested_keyframe && pts != last_dropped_pts {
                    *self = Self::Off;
                    true
                } else {
                    *self = Self::Dropping {
                        last_dropped_pts: pts,
                    };
                    false
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn retire_unreturned_state(
    stale_pts: i64,
    units: &mut units::Sequencer,
    frame_bytes: &mut usize,
    references: &mut butterpollo_media_policy::ltr::References,
    warnings: &dyn WarningSink,
    probe: bool,
    recover: &mut bool,
) {
    if units.forget(stale_pts) {
        *frame_bytes = 0;
    }
    references.disable();
    match unreturned_notice(probe, Some(stale_pts)) {
        Unreturned::Warning(message) => {
            tracing::warn!(
                pts = stale_pts,
                "AMF returned no output for a frame within two seconds; dropping it and requesting a keyframe"
            );
            warnings.event(
                "encoder_dropped",
                &message,
                butterpollo_media_policy::EVENT_PERIOD,
            );
        }
        Unreturned::Probe(message) => tracing::info!("{message}"),
    }
    *recover = true;
}

/// Matches an output buffer's `pts` against `in_flight`.
///
/// AMF runs with `BPicturesPattern = 0` (strict submission order), so a match at
/// `position > 0` means entries `0..position` were skipped by the driver and will
/// never arrive: each is popped from the front and passed to `retire` before
/// reading or removing the matched frame now at index `0`.
///
/// Returns `(submitted, finished, newest)` where `newest` is true iff the
/// completed submission had no later frames still in `in_flight` behind it.
fn match_in_flight(
    in_flight: &mut std::collections::VecDeque<Submission>,
    pts: i64,
    last: bool,
    mut retire: impl FnMut(Submission),
) -> (Option<Submitted>, Option<Submission>, bool) {
    let Some(position) = in_flight.iter().position(|s| s.pts == pts) else {
        return (None, None, false);
    };
    for _ in 0..position {
        if let Some(stale) = in_flight.pop_front() {
            retire(stale);
        }
    }
    let s = &in_flight[0];
    let submitted = Submitted {
        started: s.started,
        accepted: s.accepted,
        presentation: s.presentation,
        idr: s.idr,
        after_invalidation: s.after_invalidation,
        ltr_marked: s.ltr_marked,
        frame_cap_bytes: s.frame_cap_bytes,
        frame_cap_target: s.frame_cap_target,
        reencoded: s.reencoded,
        skipped: s.skipped,
    };
    let finished = last.then(|| in_flight.pop_front()).flatten();
    // Nothing submitted after it references the frame yet.
    let newest = finished.is_some() && in_flight.is_empty();
    (Some(submitted), finished, newest)
}

impl Encoder {
    fn expire_unreturned(&mut self) {
        // A submission the driver never answers would otherwise keep every
        // later query waiting for its timeout.
        let now = Instant::now();
        while self.in_flight.front().is_some_and(|s| s.unreturned(now)) {
            if let Some(stale) = self.in_flight.pop_front() {
                retire_unreturned_state(
                    stale.pts,
                    &mut self.units,
                    &mut self.frame_bytes,
                    &mut self.references,
                    self.warnings.as_ref(),
                    self.probe,
                    &mut self.recover,
                );
            }
        }
    }
    /// Finished output.
    pub fn poll(&mut self) -> Result<Vec<Encoded>> {
        self.poll_now()
    }
    /// The last poll consumed a slice of a joined frame or resubmitted a
    /// scene cut as an IDR. Both need another output event before a complete
    /// frame can be sent. A poll of an empty queue clears this flag.
    pub(crate) fn output_held(&self) -> bool {
        self.unit_held
    }
    /// An event set while the output thread has output queued, to end the
    /// caller's wait for output; `None` while nothing is in flight.
    pub fn output_event(&self) -> Option<&crate::timing::Signal> {
        self.output_thread
            .as_ref()
            .filter(|_| !self.in_flight.is_empty())
            .map(|thread| thread.event())
    }
    /// QueryOutput blocks on the stream thread only without an output thread.
    pub fn poll_blocks(&self) -> bool {
        self.output_thread.is_none()
    }
    /// A query now, for waits that need capacity back. With `amd_output_thread`
    /// drains every output already queued in one call without blocking.
    pub(super) fn poll_now(&mut self) -> Result<Vec<Encoded>> {
        let mut output = Vec::new();
        loop {
            self.unit_held = false;
            let before = output.len();
            let more = self.poll_once(&mut output)?;
            if self.in_flight.is_empty() {
                // The stream thread polls only while frames are in flight, so
                // the poll that took the last one stops the output thread too;
                // it would otherwise query until the next submission.
                if let Some(thread) = &self.output_thread {
                    thread.want(false);
                }
                return Ok(output);
            }
            let drain = if self.output_thread.is_some() {
                more
            } else {
                // A unit of a joined frame leaves nothing to hand on: ask again at
                // once for the frame's next unit instead of after the caller's wait.
                self.unit_held && output.len() == before
            };
            if !drain {
                return Ok(output);
            }
        }
    }
    /// After a poll that returned nothing, waits up to one query timeout for the output
    /// thread's next frame; without the thread that poll already waited in the driver.
    pub(super) fn wait_after_empty_poll(&self) {
        if let Some(thread) = &self.output_thread {
            thread.wait(QUERY_TIMEOUT);
        }
    }
    fn poll_once(&mut self, output: &mut Vec<Encoded>) -> Result<bool> {
        if let Some(input) = &mut self.compute {
            input.converter.release_completed();
        }
        // SAFETY: Self retains the component/runtime; encoder QueryOutput returns an
        // owned AMFBuffer through its AMFData base. Null and size checks bound its host
        // bytes, copied before Release; the picture union is read only with an INT64 tag.
        unsafe {
            // With a query timeout, asking when nothing is in flight would only
            // wait for it. One finished frame is handed to the sender at once:
            // asking for the next one still in flight would hold it for the
            // timeout. Callers poll again while frames are pending.
            if self.in_flight.is_empty() {
                if let Some(thread) = &self.output_thread {
                    thread.want(false);
                    thread.check_idle()?;
                }
                return Ok(false);
            }
            let (queued, more) = match &self.output_thread {
                // Its queue answers at once; empty, it reads as a query that
                // found nothing.
                Some(thread) => thread.next_output_with_more(),
                None => {
                    let mut data = ptr::null_mut();
                    let code = timed("AMF QueryOutput", || {
                        ((*(*self.component).pVtbl).QueryOutput.unwrap())(self.component, &mut data)
                    });
                    (output_thread::QueuedOutput::Raw(code, data as usize), false)
                }
            };
            // The hardware's completion: the output thread's push, or this
            // thread's own query when it extracts nothing.
            let ready_at = match &queued {
                output_thread::QueuedOutput::Extracted(ex) => ex.ready_at,
                output_thread::QueuedOutput::Raw(..) => Instant::now(),
            };
            let (pts, kind, picture_type, mut extracted_bytes, raw_buffer) = match queued {
                output_thread::QueuedOutput::Extracted(ex) => {
                    self.last_query = Some(AMF_RESULT_AMF_OK);
                    (
                        ex.pts,
                        ex.kind,
                        ex.picture_type,
                        Some(ex.bytes),
                        ptr::null_mut(),
                    )
                }
                output_thread::QueuedOutput::Raw(code, data_addr) => {
                    let data = data_addr as *mut AMFData;
                    let release_data = |ptr: *mut AMFData| {
                        if !ptr.is_null()
                            && !(*ptr).pVtbl.is_null()
                            && let Some(release) = (*(*ptr).pVtbl).Release
                        {
                            release(ptr);
                        }
                    };
                    self.last_query = Some(code);
                    if code == AMF_RESULT_AMF_REPEAT
                        || code == AMF_RESULT_AMF_EOF
                        || code == AMF_RESULT_AMF_NEED_MORE_INPUT
                    {
                        // Release any unexpected buffer returned alongside an
                        // empty-output status so the driver never leaks a slot.
                        release_data(data);
                        // A late caller does not mean the GPU stopped producing.
                        // Query first, preserving ready pictures and their timestamps;
                        // only an empty query can retire an unanswered submission.
                        self.expire_unreturned();
                        return Ok(more);
                    }
                    if let Err(error) = check(code) {
                        release_data(data);
                        return Err(error);
                    }
                    if data.is_null() {
                        self.expire_unreturned();
                        return Ok(more);
                    }
                    let buffer = data as *mut AMFBuffer;
                    // Checked acquisition before the data/buffer slots
                    // below are called.
                    if let Err(error) = validate_data(data, "AMF encoder output")
                        .and_then(|()| validate_buffer(buffer, "AMF encoder output"))
                    {
                        release_data(data);
                        return Err(error);
                    }
                    let pts = ((*(*data).pVtbl).GetPts.unwrap())(data);
                    if self.unit_log.is_some() && self.log_unit(buffer, pts) {
                        return Ok(more);
                    }
                    let kind = if self.slice_blocks > 0 {
                        output_thread::read_buffer_kind(self.codec, buffer)
                    } else {
                        None
                    };
                    let v = &*(*buffer).pVtbl;
                    let mut picture: AMFVariantStruct = std::mem::zeroed();
                    let prop = match self.codec {
                        0 => "OutputDataType",
                        1 => "HevcOutputDataType",
                        _ => "Av1OutputFrameType",
                    };
                    let _ =
                        (v.GetProperty.unwrap())(buffer, static_wide(prop).as_ptr(), &mut picture);
                    if self.in_flight.iter().any(|s| s.pts == pts) {
                        self.focus_feedback(buffer, pts, kind != Some(1));
                    }
                    let picture_type = if picture.type_ == AMF_VARIANT_TYPE_AMF_VARIANT_INT64 {
                        Some(picture.__bindgen_anon_1.int64Value)
                    } else {
                        None
                    };
                    (pts, kind, picture_type, None, buffer)
                }
            };
            let release_raw = |raw_buffer: *mut AMFBuffer| {
                if !raw_buffer.is_null()
                    && !(*raw_buffer).pVtbl.is_null()
                    && let Some(release) = (*(*raw_buffer).pVtbl).Release
                {
                    release(raw_buffer);
                }
            };
            // In slice output mode a frame stays in flight until its last unit.
            let last = kind != Some(1);
            let (submission, finished, newest) = match_in_flight(
                &mut self.in_flight,
                pts,
                last,
                |stale| {
                    tracing::warn!(
                        dropped_pts = stale.pts,
                        returned_pts = pts,
                        "AMF skipped an earlier in-flight frame; retiring it and requesting a keyframe"
                    );
                    retire_unreturned_state(
                        stale.pts,
                        &mut self.units,
                        &mut self.frame_bytes,
                        &mut self.references,
                        self.warnings.as_ref(),
                        self.probe,
                        &mut self.recover,
                    );
                },
            );
            let Some(submission) = submission else {
                tracing::warn!(
                    pts,
                    in_flight = self.in_flight.len(),
                    "dropping unmatched or already-retired AMF output buffer"
                );
                release_raw(raw_buffer);
                if let Some(bytes) = extracted_bytes.take() {
                    crate::frame_pool::give(bytes);
                }
                return Ok(more);
            };
            let latency = Some(submission.started.elapsed());
            let presentation = Some(submission.presentation);
            let timing = Some((
                submission.accepted,
                submission.accepted.duration_since(submission.started),
            ));
            let requested_idr = submission.idr;
            let frame_cap_bytes = submission.frame_cap_bytes;
            let frame_cap_target = submission.frame_cap_target;
            let reencoded = submission.reencoded;
            let after_invalidation = submission.after_invalidation;
            let ltr_marked = submission.ltr_marked;
            let skipped = submission.skipped;
            let (raw_slice_ptr, size) = if let Some(ref bytes) = extracted_bytes {
                (bytes.as_ptr(), bytes.len())
            } else {
                let v = &*(*raw_buffer).pVtbl;
                let size = (v.GetSize.unwrap())(raw_buffer);
                let raw = (v.GetNative.unwrap())(raw_buffer) as *const u8;
                if size > 64 * 1024 * 1024 || raw.is_null() {
                    release_raw(raw_buffer);
                    bail!("invalid AMF output buffer");
                }
                (raw, size)
            };
            let idr = output_is_idr(picture_type, requested_idr);
            if idr && !requested_idr {
                // A keyframe the encoder chose (a pre-analysis scene change
                // or the GOP) settles the rate control as a requested one.
                self.focus.keyframe_out();
            }
            if let Some(cut) = finished.as_ref().filter(|cut| {
                reencodes_cut(
                    idr || cut.idr || cut.reencoded,
                    size as u64,
                    cut.cut_limit,
                    newest && !self.preparing && self.slice_blocks == 0,
                )
            }) {
                match self.reencode_as_idr(cut) {
                    Ok(()) => {
                        release_raw(raw_buffer);
                        if let Some(bytes) = extracted_bytes.take() {
                            crate::frame_pool::give(bytes);
                        }
                        // poll() asks again at once, for the keyframe.
                        self.unit_held = true;
                        return Ok(more);
                    }
                    Err(error) => {
                        self.reencode_failures += 1;
                        tracing::error!(error = %format!("{error:#}"), pts, bytes = size, failures = self.reencode_failures, "AMF could not encode an oversize scene cut again as a keyframe; sending the inter frame, which loses its FEC. Report this with the host log.");
                        self.warnings.event("encoder_reencode", "AMF could not encode an oversize scene cut again as a keyframe; the frame goes without full FEC and may freeze the picture briefly. Report this with the host log.", butterpollo_media_policy::EVENT_PERIOD);
                    }
                }
            }
            let Some(sent) = self.repaired(
                pts,
                std::slice::from_raw_parts(raw_slice_ptr, size),
                skipped,
                idr && requested_idr,
            ) else {
                release_raw(raw_buffer);
                if let Some(bytes) = extracted_bytes.take() {
                    crate::frame_pool::give(bytes);
                }
                if self.slice_blocks > 0 {
                    self.units.forget(pts);
                }
                self.frame_bytes = 0;
                if last {
                    self.frame_completed(timing, false);
                }
                return Ok(more);
            };
            if self.slice_blocks > 0 && self.units.open_pts().is_some_and(|open| open != pts) {
                self.frame_bytes = 0;
            }
            self.frame_bytes += sent.len();
            if last {
                let frame_bytes = std::mem::take(&mut self.frame_bytes);
                if idr && over_cap_target(frame_bytes as u64, frame_cap_target) {
                    self.keyframes_over_cap += 1;
                }
                // The written cap is what the driver held at submission.
                if idr
                    && self.frame_cap.automatic()
                    && self.slice_blocks == 0
                    && let (Some(target), Some(written)) = (frame_cap_target, frame_cap_bytes)
                    && let Some((lowered, now)) =
                        self.keyframe_cap
                            .observe(frame_bytes as u64, target, written)
                {
                    tracing::warn!(
                        codec = self.codec,
                        lowered_overshoot = (lowered * 100.).round() / 100.,
                        overshoot = (now * 100.).round() / 100.,
                        keyframe_bytes = frame_bytes,
                        cap_bytes = written,
                        target_bytes = target,
                        "AMF keyframes did not shrink under a lower frame cap; the driver ignores it for keyframes, so the cap returns to its target for this encoder"
                    );
                }
                self.references.encoded(idr, frame_bytes);
            }
            // Move the already-extracted pooled buffer directly when header repair
            // left the bytes untouched, avoiding a second copy on the session thread
            // in both slice delivery and whole-frame mode.
            let sent = match (sent, extracted_bytes.take()) {
                (std::borrow::Cow::Borrowed(_), Some(owned)) => std::borrow::Cow::Owned(owned),
                (std::borrow::Cow::Owned(rewritten), Some(unused)) => {
                    crate::frame_pool::give(unused);
                    std::borrow::Cow::Owned(rewritten)
                }
                (sent, None) => sent,
            };
            if self.slice_blocks > 0 {
                let streamable = !self.slices_joined
                    && !idr
                    && !after_invalidation
                    && frame_cap_bytes.is_some_and(|cap| cap > 0);
                let headroom = self
                    .dynamic
                    .as_deref()
                    .map_or(0, dynamic::Dynamic::headroom);
                let pushed = self
                    .units
                    .push_with_headroom(pts, kind, sent, headroom, || units::Meta {
                        streamed: streamable,
                        idr,
                    });
                release_raw(raw_buffer);
                // Whether a frame is a keyframe is read from its first slice.
                // If a later one says otherwise, that assumption is wrong for
                // this driver: say so, once, rather than stream a keyframe.
                if idr != pushed.meta.idr && !self.unit_idr_reported {
                    self.unit_idr_reported = true;
                    tracing::error!(
                        pts,
                        first_slice_idr = pushed.meta.idr,
                        this_slice_idr = idr,
                        "AMF reported a different picture type on a later slice of one frame; slice delivery decides a frame's type from its first slice. Report this with the host log."
                    );
                }
                if let Some(lost) = pushed.abandoned {
                    self.lost_frame(lost);
                }
                let (unit, bytes) = match pushed.step {
                    units::Step::Hold => {
                        self.unit_held = true;
                        return Ok(more);
                    }
                    units::Step::Unit(unit, bytes) => (unit, bytes),
                    units::Step::Whole(bytes) => (Unit::Whole, bytes),
                };
                // Dynamic metadata goes before the first slice or tile, the
                // Dolby Vision RPU after the last (AV1: before the first),
                // spliced into the unit's own buffer (allocated with headroom
                // or moved directly from header repair).
                let (bytes, frame_cap_bytes) = dynamic::output(
                    self.dynamic.as_deref_mut(),
                    unit,
                    bytes,
                    frame_cap_bytes,
                    pushed.meta.idr,
                );
                let whole = unit == Unit::Whole;
                // A joined or frame-mode keyframe is recovered as a whole.
                let bytes =
                    if whole && self.codec == 0 && pushed.meta.idr && self.references.enabled() {
                        let mut recovered = crate::frame_pool::take(bytes.len());
                        butterpollo_media_policy::bitstream::h264_reference_recovery_into(
                            &bytes,
                            &mut recovered,
                        );
                        crate::frame_pool::give(bytes);
                        recovered
                    } else {
                        bytes
                    };
                if last {
                    self.frame_completed(timing, !bytes.is_empty());
                }
                output.push(Encoded {
                    framing: None,
                    bytes,
                    unit,
                    idr: whole && pushed.meta.idr,
                    after_invalidation: whole && after_invalidation,
                    ltr_marked,
                    frame_cap_bytes,
                    reencoded: whole && reencoded,
                    frame_cap_target,
                    latency,
                    ready_at: Some(ready_at),
                    presentation,
                });
                return Ok(more);
            }
            let (bytes, frame_cap_bytes) = if self.codec == 0 && idr && self.references.enabled() {
                let mut recovered = crate::frame_pool::take(sent.len());
                butterpollo_media_policy::bitstream::h264_reference_recovery_into(
                    &sent,
                    &mut recovered,
                );
                if let std::borrow::Cow::Owned(rewritten) = sent {
                    crate::frame_pool::give(rewritten);
                }
                (recovered, frame_cap_bytes)
            } else {
                dynamic::output_cow(
                    self.dynamic.as_deref_mut(),
                    Unit::Whole,
                    sent,
                    frame_cap_bytes,
                    idr,
                )
            };
            release_raw(raw_buffer);
            self.frame_completed(timing, !bytes.is_empty());
            output.push(Encoded {
                framing: None,
                bytes,
                unit: Unit::Whole,
                idr,
                after_invalidation,
                ltr_marked,
                frame_cap_bytes,
                reencoded,
                frame_cap_target,
                latency,
                ready_at: Some(ready_at),
                presentation,
            });
            Ok(more)
        }
    }
    /// [`dynamic::sample`]: a failed statistics pass costs the stream its
    /// dynamic metadata, never a frame.
    pub(super) fn sample_dynamic(&mut self) {
        dynamic::sample(
            &mut self.dynamic,
            stats(
                self.compute.as_deref_mut(),
                self.graphics_stats.as_deref_mut(),
            ),
            &self.warnings,
        );
        if !self
            .dynamic
            .as_deref()
            .is_some_and(dynamic::Dynamic::is_measuring)
        {
            self.graphics_stats = None;
        }
    }
    /// The `OutputBufferType` of a buffer QueryOutput returned: 0 frame, 1 slice
    /// or tile, 2 last slice or tile. None when the driver does not say.
    ///
    /// # Safety
    /// `buffer` is a live AMF buffer.
    unsafe fn buffer_kind(codec: u8, buffer: *mut AMFBuffer) -> Option<i64> {
        // SAFETY: Caller guarantees `buffer` is a live AMFBuffer.
        unsafe { output_thread::read_buffer_kind(codec, buffer) }
    }
    /// The backlog learns from every frame AMF finishes.
    fn frame_completed(&mut self, timing: Option<(Instant, Duration)>, produced: bool) {
        if let Some((accepted, preparation)) = timing.filter(|_| produced) {
            let previous = self.backlog.limit();
            let now = Instant::now();
            self.backlog
                .completed(now, now.duration_since(accepted), preparation);
            if self.backlog.limit() != previous {
                tracing::debug!(
                    previous,
                    limit = self.backlog.limit(),
                    "AMF application backlog learned"
                );
            }
        }
    }
    /// AMF's bytes as the client must get them ([`RepairHeaders`]), or
    /// `None` to drop them: after a rewrite fails, every output until the
    /// requested keyframe, which brings AMF's own headers back.
    ///
    /// [`RepairHeaders`]: butterpollo_media_policy::bitstream::RepairHeaders
    fn repaired<'a>(
        &mut self,
        pts: i64,
        bytes: &'a [u8],
        skipped: u64,
        requested_keyframe: bool,
    ) -> Option<std::borrow::Cow<'a, [u8]>> {
        #[cfg(test)]
        if let Some(unrewritten) = self.unrewritten.as_mut() {
            unrewritten.extend_from_slice(bytes);
        }
        if !self.repair_dropping.allow(pts, requested_keyframe) {
            return None;
        }
        let headroom = self
            .dynamic
            .as_deref()
            .map_or(0, dynamic::Dynamic::headroom);
        let result = match self.repair_headers.as_mut() {
            // HEVC's POC widening plans before taking a pooled buffer, so
            // unchanged units (e.g. already-wide streams, standalone IDR/PPS
            // NALs, or dependent slices) avoid acquiring and copying a buffer.
            Some(butterpollo_media_policy::bitstream::RepairHeaders::Hevc(order)) => {
                match order.plan_rewrite(bytes) {
                    Ok(false) => Ok(std::borrow::Cow::Borrowed(bytes)),
                    Ok(true) => {
                        let mut pooled = crate::frame_pool::take(
                            bytes.len().saturating_add(64).saturating_add(headroom),
                        );
                        match order.apply_planned_into(bytes, &mut pooled) {
                            Ok(()) => Ok(std::borrow::Cow::Owned(pooled)),
                            Err(error) => {
                                crate::frame_pool::give(pooled);
                                Err(error)
                            }
                        }
                    }
                    Err(error) => Err(error),
                }
            }
            // H.264's frame_num renumbering plans before taking a pooled buffer,
            // so unchanged frames (e.g. ordinary P-frames with skipped == 0)
            // avoid acquiring and immediately freeing one.
            Some(butterpollo_media_policy::bitstream::RepairHeaders::H264(numbers)) => {
                match numbers.plan_rewrite(bytes, skipped) {
                    Ok(false) => Ok(std::borrow::Cow::Borrowed(bytes)),
                    Ok(true) => {
                        let mut pooled = crate::frame_pool::take(
                            bytes.len().saturating_add(64).saturating_add(headroom),
                        );
                        match numbers.apply_planned_into(bytes, &mut pooled) {
                            Ok(()) => Ok(std::borrow::Cow::Owned(pooled)),
                            Err(error) => {
                                crate::frame_pool::give(pooled);
                                Err(error)
                            }
                        }
                    }
                    Err(error) => Err(error),
                }
            }
            None => Ok(std::borrow::Cow::Borrowed(bytes)),
        };
        match result {
            Ok(bytes) => Some(bytes),
            Err(error) => {
                tracing::error!(%error, codec = self.codec, "AMF output has headers the long-term reference repair cannot rewrite; dropping frames until a keyframe, then recovering with keyframes for the rest of the session. Report this with the host log.");
                self.repair_headers = None;
                self.references.disable();
                self.recover = true;
                self.repair_dropping.fail(pts);
                None
            }
        }
    }
    /// Slice output of a frame that never got its last unit: the sender may
    /// have started it, so the next frame is a keyframe.
    fn lost_frame(&mut self, pts: i64) {
        tracing::warn!(
            pts,
            "AMF returned a frame in slices and never finished it; requesting a keyframe"
        );
        self.warnings.event("encoder_dropped", "AMF returned a frame in slices and never finished it; requesting a keyframe. You may see a pause; lower game GPU load or update the AMD driver if this repeats.", butterpollo_media_policy::EVENT_PERIOD);
        self.recover = true;
    }
    /// Blocks a P-frame is sent in, as its slices leave the encoder; 0 when
    /// `video_slice_delivery` is off.
    pub fn slice_delivery(&self) -> u8 {
        if self.slices_joined {
            0
        } else {
            self.slice_blocks
        }
    }
    /// Return every later frame whole, even P-frames, from the next one on.
    /// The encoder stays in slice output mode. A frame whose first unit has
    /// left is finished as it began.
    pub fn join_slices(&mut self) {
        self.slices_joined = true;
    }
    /// Record one output unit for the probe. True for a slice or tile that is
    /// not the last of its frame: the frame stays in flight.
    ///
    /// # Safety
    /// `buffer` is the AMF buffer QueryOutput just returned; this releases it
    /// when it returns true.
    unsafe fn log_unit(&mut self, buffer: *mut AMFBuffer, pts: i64) -> bool {
        let at = Instant::now();
        // SAFETY: The caller passes the live buffer; the property storage is
        // initialized and only an INT64 tag is read.
        unsafe {
            let v = &*(*buffer).pVtbl;
            let kind = Self::buffer_kind(self.codec, buffer);
            let submission = self.in_flight.iter().find(|s| s.pts == pts);
            let unit = OutputUnit {
                pts,
                kind,
                bytes: (v.GetSize.unwrap())(buffer),
                at,
                started: submission.map(|s| s.started),
                accepted: submission.map(|s| s.accepted),
            };
            if let Some(log) = self.unit_log.as_mut() {
                log.push(unit);
            }
            let partial = kind == Some(1);
            if partial {
                (v.Release.unwrap())(buffer);
            }
            partial
        }
    }
}
/// How a frame AMF did not return within two seconds is reported.
#[derive(Debug, PartialEq)]
pub(super) enum Unreturned {
    /// A stream's: shown to the client and in the console.
    Warning(String),
    /// The capability probe's: only logged. The first frame of an encoder the
    /// driver has just started (the service probes at boot or right after an
    /// install, and an iGPU shares memory with the desktop) can be slow; the
    /// probe still judges the codec by what it returns afterwards, and nobody
    /// watches it.
    Probe(String),
}
pub(super) fn unreturned_notice(probe: bool, pts: Option<i64>) -> Unreturned {
    if probe {
        Unreturned::Probe(format!(
            "AMF returned no output for the probe's frame {pts:?} within two seconds; the driver was probably still starting up. The probe goes on with a keyframe and counts the codec by what it returns."
        ))
    } else {
        Unreturned::Warning(
            "AMF returned no output for a frame within two seconds; dropping it and requesting a keyframe. You may see a pause; lower game GPU load or update the AMD driver if this repeats.".to_owned()
        )
    }
}

#[cfg(test)]
mod output_tests {
    use super::*;

    #[test]
    fn repair_drop_keeps_dropping_remaining_slices_of_a_failed_idr() {
        let mut drop_gate = RepairDrop::default();
        assert!(drop_gate.allow(10, true));
        // Slice 0 of requested IDR (pts 10) fails header repair (e.g. unsupported SPS).
        drop_gate.fail(10);
        // Slices 1..3 of the SAME IDR (pts 10) still carry `requested_keyframe == true`
        // while the submission stays in `in_flight`; they must stay dropped so we never
        // emit a headless IDR missing VPS/SPS/PPS and slice 0.
        assert!(!drop_gate.allow(10, true));
        assert!(!drop_gate.allow(10, true));
        assert!(!drop_gate.allow(10, true));
        // Subsequent P-frame slices (pts 11) stay dropped too.
        assert!(!drop_gate.allow(11, false));
        assert!(!drop_gate.allow(11, false));
        // If slice 0 of pts 12 was dropped (non-keyframe), later slices of pts 12 stay dropped.
        assert!(!drop_gate.allow(12, false));
        assert!(!drop_gate.allow(12, true));
        // A fresh subsequent requested IDR (pts 13) starting at slice 0 clears the gate.
        assert!(drop_gate.allow(13, true));
        assert_eq!(drop_gate, RepairDrop::Off);
        // Remaining slices of pts 13 pass through normally.
        assert!(drop_gate.allow(13, true));
        assert!(drop_gate.allow(14, false));
    }

    fn test_submission(pts: i64, idr: bool) -> Submission {
        let now = Instant::now();
        Submission {
            pts,
            started: now,
            accepted: now,
            presentation: now,
            idr,
            after_invalidation: false,
            ltr_marked: false,
            frame_cap_bytes: Some(100_000),
            frame_cap_target: Some(100_000),
            skipped: 0,
            cut_limit: None,
            reencoded: false,
            _capture: None,
            _converted: None,
            _converted12: None,
        }
    }

    #[test]
    fn skipped_earlier_in_flight_frames_are_retired_immediately_on_newer_pts() {
        let mut in_flight = std::collections::VecDeque::from([
            test_submission(10, false),
            test_submission(11, false),
            test_submission(12, true),
            test_submission(13, false),
        ]);
        let mut units = units::Sequencer::default();
        // Open an unfinished slice belonging to dropped pts 10 so `units.forget`
        // must clear it and reset `frame_bytes`.
        let _ = units.push_with_headroom(
            10,
            Some(1),
            std::borrow::Cow::Borrowed(&[1, 2, 3, 4]),
            0,
            || units::Meta {
                streamed: false,
                idr: false,
            },
        );
        let mut frame_bytes = 4usize;
        let mut references = butterpollo_media_policy::ltr::References::new(
            2,
            butterpollo_media_policy::ltr::Counter::Explicit,
        );
        assert!(references.enabled());
        let warnings = butterpollo_media_policy::RecordedWarnings::default();
        let mut recover = false;
        let mut retired_pts = Vec::new();

        // AMF skips pts 10 and 11 and returns whole frame pts 12 (position = 2).
        let (submitted, finished, newest) = match_in_flight(&mut in_flight, 12, true, |stale| {
            retired_pts.push(stale.pts);
            retire_unreturned_state(
                stale.pts,
                &mut units,
                &mut frame_bytes,
                &mut references,
                &warnings,
                false,
                &mut recover,
            );
        });

        assert_eq!(retired_pts, vec![10, 11]);
        assert_eq!(frame_bytes, 0, "forgetting open pts 10 resets frame_bytes");
        assert!(units.open_pts().is_none());
        assert!(
            !references.enabled(),
            "dropping an earlier frame disables LTR references"
        );
        assert!(recover, "dropping an earlier frame requests a keyframe");
        assert!(
            warnings
                .snapshot()
                .iter()
                .any(|w| w.code == "encoder_dropped"),
            "stream warning must be recorded for dropped frames"
        );
        assert!(submitted.is_some_and(|s| s.idr));
        assert_eq!(finished.as_ref().map(|s| s.pts), Some(12));
        assert!(!newest, "pts 13 is still in flight behind pts 12");
        assert_eq!(
            in_flight.iter().map(|s| s.pts).collect::<Vec<_>>(),
            vec![13],
            "pts 10 and 11 must not stay stranded at in_flight[0]"
        );

        // Next output matches pts 13 at index 0: no further retirements, newest is true.
        retired_pts.clear();
        let (submitted, finished, newest) = match_in_flight(&mut in_flight, 13, true, |stale| {
            retired_pts.push(stale.pts);
        });
        assert!(retired_pts.is_empty());
        assert!(submitted.is_some());
        assert_eq!(finished.as_ref().map(|s| s.pts), Some(13));
        assert!(newest);
        assert!(in_flight.is_empty());
    }

    #[test]
    fn skipped_frame_retirement_in_slice_mode_keeps_matched_frame_at_front_until_last_unit() {
        let mut in_flight = std::collections::VecDeque::from([
            test_submission(20, false),
            test_submission(21, false),
        ]);
        let mut retired = Vec::new();

        // First slice of pts 21 (`last == false`) retires dropped pts 20 immediately
        // and leaves pts 21 at index 0.
        let (submitted, finished, newest) = match_in_flight(&mut in_flight, 21, false, |stale| {
            retired.push(stale.pts);
        });
        assert_eq!(retired, vec![20]);
        assert!(submitted.is_some());
        assert!(finished.is_none());
        assert!(!newest);
        assert_eq!(
            in_flight.iter().map(|s| s.pts).collect::<Vec<_>>(),
            vec![21]
        );

        // Last slice of pts 21 (`last == true`) pops index 0 with no extra retirements.
        retired.clear();
        let (submitted, finished, newest) = match_in_flight(&mut in_flight, 21, true, |stale| {
            retired.push(stale.pts);
        });
        assert!(retired.is_empty());
        assert!(submitted.is_some());
        assert_eq!(finished.as_ref().map(|s| s.pts), Some(21));
        assert!(newest);
        assert!(in_flight.is_empty());

        // Unknown PTS leaves queue untouched.
        let (submitted, finished, newest) = match_in_flight(&mut in_flight, 99, true, |stale| {
            retired.push(stale.pts);
        });
        assert!(retired.is_empty());
        assert!(submitted.is_none());
        assert!(finished.is_none());
        assert!(!newest);
    }
}
