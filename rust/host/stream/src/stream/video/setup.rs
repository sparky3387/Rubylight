//! A session thread's setup phases, in the order `spawn_session` runs them: the client's
//! last-seen time, the session's configuration (or a whole input-only session), the
//! display, the capture with the encoder configured from its first frame, and the start
//! of the media: client commands, audio, FEC and pacing settings, the video timeline and
//! the WebRTC or PyroWave sender.
use super::*;

/// The session's configuration and the stream thread's timer. Fields are declared in
/// reverse order of creation: a struct drops its fields in declaration order, so an early
/// return drops them as it dropped the locals of the single function they came from.
pub(super) struct Configured {
    pub(super) timer: butterpollo_win_graphics::timing::Timer,
    pub(super) c: Config,
    pub(super) config_version: u64,
}

/// The display the stream shows. Fields in reverse order of creation, as in [`Configured`].
pub(super) struct StreamDisplay {
    pub(super) output: String,
    pub(super) prepared: Arc<crate::display_session::Ready>,
}

/// The open capture and the encoder's focus. Fields in reverse order of creation, as in
/// [`Configured`].
pub(super) struct Captured<'a> {
    pub(super) gpu_adapter: String,
    pub(super) focus_verify: Option<u32>,
    pub(super) focus: crate::stream_focus::Focus,
    pub(super) enhancer: crate::nvidia_enhance::Enhancer,
    pub(super) capture_wake: Arc<capture::Consumer>,
    pub(super) latest: &'a mut Arc<Source>,
}

/// The video timeline the session loop continues. Fields in reverse order of creation, as
/// in [`Configured`].
pub(super) struct Started {
    pub(super) present_stamper: Option<butterpollo_win_graphics::present_timing::Stamper>,
    pub(super) start: Instant,
    pub(super) claims: std::cell::RefCell<butterpollo_media_policy::performance::Claims>,
    pub(super) next_wire_frame: std::cell::Cell<u64>,
    pub(super) packetizer: VideoPacketizer,
    pub(super) automatic_pacing: bool,
}

// The moved code still borrows `m`, `h`, `s` and the other values it now receives by
// reference, as it did when it owned them.
#[allow(clippy::needless_borrow)]
impl SessionThread<'_> {
    /// The paired client's last-seen time, saved on a thread of its own.
    #[rustfmt::skip]
    pub(super) fn record_last_seen(&self) {
        let SessionThread { h, s, .. } = *self;
        let paired_h = h.clone();
        let client_uuid = butterpollo_session::state::device_uuid(&s.launch.client.uuid).to_owned();
        let last_seen = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if let Err(error) = thread::Builder::new().name("client last seen".into()).spawn(move || {
            let mut paired = paired_h.paired.write().unwrap();
            let Some(client) = paired
                .clients
                .iter_mut()
                .find(|c| c.uuid == client_uuid)
            else {
                return;
            };
            let last_seen = last_seen.max(client.extra.get("last_seen").and_then(serde_json::Value::as_u64).unwrap_or(0));
            client.extra.insert(
                "last_seen".into(),
                serde_json::json!(last_seen),
            );
            // Written after the lock: every authenticated request reads the paired state.
            let snapshot = paired.snapshot();
            drop(paired);
            if let Err(error) = snapshot.save(&paired_h.paired_path) {
                tracing::warn!(%error,"client last-seen persistence failed");
            }
        }) {
            tracing::warn!(%error, "client last-seen worker failed");
        }
    }

    /// A microphone-only session: no display, input, device commands or streaming tweaks
    /// (priority, timer, Mouse Keys, Wi-Fi media mode). The microphone plays on its own
    /// receiver while the session lasts, even on a locked desktop.
    pub(super) fn wait_mic_only(&self) {
        let SessionThread { h, s, .. } = *self;
        while !s.stopping() && !h.stop.load(Ordering::Acquire) {
            thread::sleep(Duration::from_millis(10));
        }
    }

    /// The session's configuration and timer. `None` once an input-only session, which has
    /// no video, has ended.
    #[rustfmt::skip]
    pub(super) fn configure(&self, workers: &mut Workers) -> Result<Option<Configured>> {
        let SessionThread { h, s, .. } = *self;
        let config_version = h.config_version.load(Ordering::Acquire);
        let c = effective_config(&h, &s.launch)?;
        if s.config.hdr
            && s.launch.role != Role::InputOnly
            && let Some(calibrated) =
                crate::stream::config::effective_hdr_calibration(&s.launch, &c)
        {
            // Seed the session's target display peak from the client's calibrated volume so
            // HDR10+/dynamic metadata uses the calibrated display volume from frame 1.
            s.record_display_caps(&calibrated.to_display_caps().encode());
        }
        let timer = butterpollo_win_graphics::timing::Timer::new()?;
        let output = crate::stream::config::effective_output_name(&s.launch, &c);
        if s.launch.role == Role::InputOnly {
            let monitors = butterpollo_win_io::input::on_input_desktop(
                butterpollo_win_display::display::monitors,
            )?;
            let monitor = monitors
                .iter()
                .find(|m| m.matches(output))
                .or_else(|| monitors.iter().find(|m| m.primary))
                .context("input display unavailable")?;
            *s.output.write().unwrap() = monitor.display_name.clone();
            workers.client_commands = Some(crate::process::ClientCommands::start(&h, &s)?);
            let mut dummy_video = (s.launch.transport
                != butterpollo_session::session::Transport::WebRtc)
                .then(|| {
                    crate::stream::input_only_video::InputOnlyVideo::new(
                        s.config.codec,
                        s.config.ten_bit(),
                        s.config.packet_size,
                        s.config.min_fec,
                        (s.config.encryption & 2 != 0).then_some(s.launch.key),
                        Instant::now(),
                    )
                })
                .flatten();
            while !s.stopping() && !h.stop.load(Ordering::Acquire) {
                if let Some(video) = dummy_video.as_mut() {
                    let peer = self.m.peers.lock().unwrap().get(&s.launch.id, false);
                    let idr_requested = peer.is_some() && s.idr.swap(false, Ordering::AcqRel);
                    match video.poll(Instant::now(), peer, idr_requested) {
                        Ok(Some((dest, packets))) => {
                            let mut sent_packets = 0u64;
                            let mut sent_bytes = 0u64;
                            for packet in &packets {
                                if let Err(error) = self.m.video.send_to(packet, dest) {
                                    tracing::debug!(%error, %dest, "input-only black keyframe send failed");
                                    break;
                                }
                                sent_packets += 1;
                                sent_bytes += packet.len() as u64;
                            }
                            if sent_packets > 0 {
                                s.stats.frames.fetch_add(1, Ordering::Relaxed);
                                s.stats.packets.fetch_add(sent_packets, Ordering::Relaxed);
                                s.stats.bytes.fetch_add(sent_bytes, Ordering::Relaxed);
                            }
                        }
                        Ok(None) => {}
                        Err(error) => {
                            tracing::debug!(%error, "input-only black keyframe packetization failed");
                        }
                    }
                }
                thread::sleep(Duration::from_millis(10));
            }
            return Ok(None);
        }
        if s.config.video_qos || s.config.audio_qos {
            crate::stream::qos::warm_up();
        }
        Ok(Some(Configured { timer, c, config_version }))
    }

    /// The display to stream: the launch's, retimed or prepared again for the negotiated
    /// mode, and kept for the device's reconnect.
    #[rustfmt::skip]
    pub(super) fn prepare_display(
        &self,
        c: &Config,
        stream_preparation: &mut Option<crate::display_session::StreamPreparation>,
    ) -> Result<StreamDisplay> {
        let SessionThread { h, s, .. } = *self;
        let initial = s
            .launch
            .preparation
            .lock()
            .unwrap()
            .take();
        // A stream request at another rate than the launch keeps an
        // owned virtual display and raises its refresh where needed.
        // A co-op player's window follows the stream's size instead.
        let initial = match initial {
            Some(p) if s.launch.nucleus.is_none() && !p.prepared().display.matches(&s.config, c) => Some(
                crate::display_session::retime(p.into_prepared(), &h, &s.launch, &s.config, &c)?,
            ),
            Some(p) => Some(Ok(p.into_prepared())),
            None => None,
        };
        let stream_preparation = stream_preparation.insert(match initial {
            Some(Ok(prepared)) => prepared,
            previous => {
                if previous.is_some() {
                    tracing::info!(client = %s.launch.client.name, width = s.config.width, height = s.config.height, fps_millihz = s.config.fps_millihz(), hdr = s.config.hdr, "negotiated mode differs from launch; preparing display again");
                }
                drop(previous);
                let previous = h.app_display.lock().unwrap().remove(&s.launch.client.uuid);
                drop(previous);
                match s.launch.nucleus {
                    Some(_) => crate::nucleus::prepare(&h, &s.launch, &s.config, &c, crate::nucleus::WINDOW_WAIT)?,
                    None => crate::display_session::prepare_stream(
                        &h, &s.launch, &s.config, &c,
                    )?,
                }
            }
        });
        let prepared = stream_preparation.display.clone();
        if s.launch.nucleus.is_none() {
            crate::display_session::record_game_display(&h, &s.launch, &prepared);
        }
        // A game window is no display to keep for the device.
        if s.launch.role == Role::Stream
            && s.launch.nucleus.is_none()
            && prepared.kept_for_reconnect()
        {
            let previous = {
                let mut displays = h.app_display.lock().unwrap();
                (!s.stopping())
                    .then(|| displays.insert(s.launch.client.uuid.clone(), (prepared.clone(), None)))
                    .flatten()
            };
            drop(previous);
        }
        *s.launch.limiter_policy.lock().unwrap() = Some(prepared.framegen());
        stream_preparation.report_limiter(&s.launch.warnings, &c);
        if let Some(scope) = Media::switch_scope(&h, &s, c, &prepared) {
            *s.switch_scope.write().unwrap() = Some(scope.clone());
            let shared = {
                let mut overrides = h.monitor_overrides.lock().unwrap();
                overrides.retain(|_, state| state.strong_count() > 0);
                if let Some(existing) = overrides.get(&scope).and_then(Weak::upgrade) {
                    existing
                } else {
                    let fresh = Arc::new(crate::display_session::MonitorOverride::default());
                    overrides.insert(scope, Arc::downgrade(&fresh));
                    fresh
                }
            };
            let is_owner = Media::is_monitor_switch_owner(&h, &s, &prepared);
            let owner_gen = prepared.bind_monitor_override(shared, is_owner && !s.stopping());
            let registered = if let Some(owner_gen) = owner_gen {
                let mut targets = h.monitor_targets.lock().unwrap();
                targets.retain(|_, target| target.strong_count() > 0);
                if !s.stopping() {
                    s.monitor_switch_generation
                        .store(owner_gen, Ordering::Release);
                    targets.insert(s.launch.id.clone(), Arc::downgrade(&prepared));
                    true
                } else {
                    false
                }
            } else {
                false
            };
            if !registered {
                s.monitor_switch_generation.store(0, Ordering::Release);
            }
            s.monitor_switch_eligible
                .store(registered, Ordering::Release);
        } else {
            *s.switch_scope.write().unwrap() = None;
            s.monitor_switch_generation.store(0, Ordering::Release);
            s.monitor_switch_eligible.store(false, Ordering::Release);
        }
        let output = prepared.output();
        *s.output.write().unwrap() = output.clone();
        Ok(StreamDisplay { output, prepared })
    }

    /// The app's window in place of the display (`capture_window = window`), looked for before
    /// the first capture so the capture and the encoder open on it rather than on the display
    /// and again on the window a moment later. A co-op player's stream is its window already.
    pub(super) fn start_app_window(
        &self,
        c: &Config,
        prepared: &Arc<crate::display_session::Ready>,
    ) -> Option<app_window::AppWindow> {
        let SessionThread { h, s, .. } = *self;
        let settings = butterpollo_media_policy::app_window::settings(c)?;
        if s.launch.role != Role::Stream || s.launch.nucleus.is_some() {
            return None;
        }
        app_window::AppWindow::start(h.clone(), s.clone(), prepared.clone(), settings, app_window::FIRST_WAIT)
            .inspect_err(|error| {
                tracing::warn!(%error, "the app's window cannot be followed; the stream shows the display");
                s.launch.warnings.set("capture_app_window", "The app's window cannot be followed, so the stream shows the display. Reconnect to try again.");
            })
            .ok()
    }

    /// Opens the capture, waits for its first frame and configures the encoder and its focus
    /// from it. `None` when the stream stopped first.
    #[rustfmt::skip]
    pub(super) fn start_capture<'a>(
        &self,
        c: &Config,
        timer: &butterpollo_win_graphics::timing::Timer,
        prepared: &Arc<crate::display_session::Ready>,
        latest: &'a mut Option<Arc<Source>>,
        mut encoder: &mut Option<Encoder>,
    ) -> Result<Option<Captured<'a>>> {
        let SessionThread { m, h, s } = *self;
        let first_wait = Instant::now();
        let (latest, capture_wake) = m.open_session_capture(&h, &s, &c, &prepared, latest)?;
        let first = {
            let waiting_since = Instant::now();
            let deadline = waiting_since + Duration::from_secs(10);
            let mut next_diagnostics = waiting_since + Duration::from_secs(1);
            let mut wakes = 0;
            prepared.log_display_diagnostics("first frame wait");
            loop {
                // No frame, encoder or filter is owned during startup.
                latest.release_generation(&capture_wake);
                if let Some(image) = latest.current()? { break image; }
                if s.stopping() || h.stop.load(Ordering::Acquire) {
                    return Ok(None);
                }
                let now = Instant::now();
                if now >= next_diagnostics {
                    next_diagnostics = now + Duration::from_secs(1);
                    prepared.log_display_diagnostics("first frame wait");
                    // An off console display, as on a locked PC (#117), gives no
                    // frame: Windows stops composing a physical display and
                    // leaves a virtual one's IddCx path without a swap chain.
                    // Wake it as a client's first mouse move does, on the lock
                    // screen's desktop when locked, a few times while it powers up.
                    if butterpollo_media_policy::cold_launch::wake_now(now.duration_since(waiting_since), wakes, prepared.display_swap_chain()) {
                        wakes += 1;
                        if let Err(error) = butterpollo_win_io::wake::wake_console("first frame wait") {
                            tracing::warn!(error = %format!("{error:#}"), "could not wake the console display while waiting for the first frame");
                        }
                    }
                }
                if now >= deadline {
                    prepared.drain_display_log();
                    anyhow::bail!("capture produced no GPU frame on {} using {} within 10 seconds; check that the selected display is powered on, or select a virtual display for headless streaming", prepared.output(), prepared.capture());
                }
                if let Some(image) = latest.wait_for_frame(&timer, &capture_wake, (Instant::now() + Duration::from_millis(50)).min(deadline))? { break image; }
            }
        };
        tracing::info!(ms = first_wait.elapsed().as_millis() as u64, "first frame timing");
        require_hdr_source(&s, || first.gpu.display_in_hdr(), false)?;
        let mut effective = s.effective_config();
        let rtx_hdr_active = crate::nvidia_enhance::generated_peak(&c, effective.hdr, first.pixel)
            .is_some()
            && butterpollo_media_policy::encoder_gpu::is_nvidia(first.gpu.vendor);
        if m.fallback_hdr_if_sdr(&s, &mut effective, &first, rtx_hdr_active) {
            prepared.note_hdr_fallback();
        }
        s.source_checked.store(true, Ordering::Release);
        let gpu_adapter = first.gpu.display.adapter.clone();
        // Apply initial RTX HDR / RTX Video enhancement before creating the encoder so
        // one-time NGX model/shader init happens during startup rather than stalling
        // frame 1 in Phase::Picture and rebuilding the brand-new encoder.
        let mut enhancer = crate::nvidia_enhance::Enhancer::default();
        let (first_for_encoder, _) = enhancer.apply(&s, &c, 0, first.clone());
        m.configure_encoder(&s, &c, &first_for_encoder, &prepared, &mut encoder, enhancer.hdr_peak(&c))
            .map_err(|error| error.context(EncoderFailure("the encoder could not be created")))?;
        drop(first_for_encoder);
        drop(first);
        let focus = crate::stream_focus::Focus::start(
            &c,
            butterpollo_media_policy::encoder_focus::Context {
                codec: s.config.codec,
                ten_bit: s.config.ten_bit(),
                pyrowave: s.config.codec == 3,
                packed_444: s.config.chroma_packing != 0,
                d3d12: true,
                preanalysis: butterpollo_media_policy::encoder_policy::amf_preanalysis(&c, s.config.ten_bit()),
                support: h.focus_support(s.config.codec, s.config.ten_bit()),
            },
            &s.encoder_focus,
            &s.encoder_focus_state,
            &s.launch.warnings,
        );
        // One frame a second gets QP feedback for `qp_delta`.
        let focus_verify =
            crate::stream::config::encoder_focus_verify(&c).then(|| s.config.fps.max(1));
        Ok(Some(Captured { gpu_adapter, focus_verify, focus, enhancer, capture_wake, latest }))
    }

    /// Starts the client commands and audio, applies the FEC, bitrate and pacing settings,
    /// and starts the video timeline, the timing record and the WebRTC or PyroWave sender.
    #[rustfmt::skip]
    pub(super) fn start_media(
        &self,
        c: &Config,
        prepared: &Arc<crate::display_session::Ready>,
        workers: &mut Workers,
    ) -> Result<Started> {
        let SessionThread { m, h, s } = *self;
        workers.client_commands = Some(crate::process::ClientCommands::start(&h, &s)?);
        // Stream DVR arms before the audio thread so it hears the Opus layout.
        let _ = crate::stream::dvr::start(&h, &s, c);
        workers.audio = Some(m.spawn_audio(&h, &s)?);
        configure_video_fec(&s, &c)?;
        s.configure_host_adaptive_fec(c.link_rate_adaptation());
        let max_kbps = max_bitrate_kbps(&s, &c);
        s.configure_link_rate(c.link_rate_adaptation(), max_kbps);
        let ceiling = butterpollo_media_policy::stream_policy::explain_bitrate(&s.config, &c, max_kbps);
        tracing::info!(
            configured_bitrate_kbps = s.config.configured_bitrate_kbps,
            encoder_kbps = ceiling.encoder_kbps,
            fec_percent = s.config.launch_fec,
            fec_reserved_kbps = ceiling.fec_reserved_kbps,
            audio_channels = s.config.audio_channels,
            audio_reserved_kbps = ceiling.audio_reserved_kbps,
            overhead_reserved_kbps = ceiling.overhead_reserved_kbps,
            max_bitrate_kbps = ceiling.host_max_bitrate_kbps,
            link_ceiling_kbps = ceiling.link_ceiling_kbps,
            ceiling_source = ceiling.ceiling_source,
            "stream bitrate budget and link ceiling"
        );
        {
            let (enabled, shadow) = congestion_mode(&c);
            s.configure_congestion(enabled, max_kbps, shadow);
        }
        // Packet adaptation is opt-in, or automatic for a client that
        // reports a wireless route. Explicit pacing and host bitrate
        // adaptation keep their own policies.
        let keyframe_loss_pacing = crate::video_send::recovery::configure(&s, &c);
        workers.keyframe_loss_memory = Some(h.configure_keyframe_loss(&s, keyframe_loss_pacing));
        let automatic_pacing = s.automatic_pacing_enabled();
        let encrypted = s.config.encryption & 2 != 0;
        let packetizer = VideoPacketizer {
            sequence: 0,
            iv_counter: 0,
            frame: 1,
            // Capped here, at construction, so every send path (the sender
            // thread's and the inline one) sizes tunnelled packets to fit
            // the punched path; the sender thread caps again, harmlessly.
            packet_size: crate::video_send::tunnel_capped_packet_size(
                s.config.packet_size,
                encrypted,
                s.launch.peer,
            ),
            fec_percent: crate::stream::config::fec_percentage(c)
                .clamp(0, if s.config.codec == 3 { 255 } else { 80 }) as usize,
            min_fec: s.config.min_fec,
            key: if encrypted { Some(s.launch.key) } else { None },
        };
        // The shared video socket never refuses fragmentation: a flag set for
        // one jumbo stream would govern every stream on this socket, and a
        // stock client behind a 1280-byte tunnel would lose every packet.
        // Jumbo paths are checked by the route MTU offer and by the PyroWave
        // UDP probe, which refuses fragmentation on its own socket.
        let next_wire_frame = std::cell::Cell::new(u64::from(packetizer.frame));
        // New pictures claimed and not yet sent, for the stage timings.
        let claims = std::cell::RefCell::new(butterpollo_media_policy::performance::Claims::default());
        let start = Instant::now();
        let start_qpc_ms = butterpollo_win_graphics::timing::qpc_ms();
        *s.media_epoch.write().unwrap() = Some(start);
        // Present times come from ETW only if the stamper really has a tracker.
        let mut present_stamper = (prepared.capture() == "wgc").then(butterpollo_win_graphics::present_timing::Stamper::default);
        let tracks_presents = present_stamper.as_ref().is_some_and(|stamper| stamper.tracks_presents());
        // The opt-in host-side record: off, and no thread or file, unless the
        // environment names a directory.
        *s.timing_record.write().unwrap() = crate::timing_record::attach(
            crate::timing_record::directory().as_deref(),
            &s.launch.id,
            butterpollo_media_policy::timing_record::Meta {
                codec: butterpollo_media_policy::timing_record::codec_name(s.config.codec),
                capture: prepared.capture().to_string(),
                present_source: butterpollo_media_policy::timing_record::present_source(tracks_presents),
                media_epoch_qpc_ms: start_qpc_ms,
            },
        );
        workers.webrtc_sender = if s.launch.transport == butterpollo_session::session::Transport::WebRtc {
            Some(
                h.webrtc_links
                    .take(&s.launch.id)
                    .context("the WebRTC media link is missing for this session")?
                    .into_video_sink(),
            )
        } else { None };
        workers.pyrowave_sender = if s.config.codec == 3 { Some(crate::pyrowave_send::Sender::new(m.video.clone(),s.clone(),c.clone(),h.clone(),start,present_stamper.take())?) } else { None };
        Ok(Started { present_stamper, start, claims, next_wire_frame, packetizer, automatic_pacing })
    }
}
