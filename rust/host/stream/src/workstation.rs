//! Application video for an approved process in the limited child worker.
//! The worker resolves a saved reference to one verified top-level window.
//! Only worker-local approvals may be claimed over the private media pipe.

pub mod approval;
mod game_audio;
pub mod games;
pub mod listener;
pub mod recovery;
pub mod runtime;
pub mod services;
pub mod worker;
pub use runtime::WorkstationRuntime;
pub(crate) mod local;

use anyhow::{Result, ensure};
use butterpollo_config::config::Config;
use butterpollo_media_policy::{rtsp::Negotiated, workstation::app_video::AppVideo};
use butterpollo_session::workstation::{
    game::audio,
    presentation::{
        bridge::{Applications, ApprovalScope, Selection},
        feed::{
            InputTarget, Output, StreamFormat, TargetObservation, TargetPin, WindowSource,
            video::{Topology, WindowFormat},
        },
    },
    provider::ProviderError,
    supervisor::{Application, LaunchBackend, MAX_APPLICATIONS},
};
use butterpollo_win_graphics::{
    capture::{ExactWindow, GpuImage},
    encoder::{Encoded, Encoder, Unit},
};
use butterpollo_win_io::workstation::{
    identity::{
        ApprovedExecutable, BoundProcess, BoundWindow, ChildDisplayPin, PreparedApplication,
        WorkerIdentity,
    },
    supervisor::{PlaybackSource, WindowFactory},
};
use std::{cell::Cell, collections::BTreeMap, rc::Rc, sync::Arc, time::Instant};

/// The installed helper starts empty. Only a trusted local launcher may
/// register a pinned instance and its negotiated encoder configuration.
struct Running {
    process: BoundProcess,
    negotiated: Negotiated,
    config: Config,
}

struct LocalApp {
    executable: ApprovedExecutable,
    withdrawn: Cell<bool>,
    negotiated: Negotiated,
    config: Config,
}

pub struct Reservation {
    approval: Rc<LocalApp>,
    application: Application,
    generation: u64,
    instance: PreparedApplication,
}

struct SurfaceSlot {
    app: u64,
    window: BoundWindow,
    registry: Applications<(), (CapturePin, Negotiated, Config)>,
}

#[derive(Default)]
pub struct WindowOffers {
    running: Applications<Running, (CapturePin, Negotiated, Config)>,
    desktop: Applications<(), (CapturePin, Negotiated, Config)>,
    extra: BTreeMap<u64, SurfaceSlot>,
    approved: BTreeMap<u64, Rc<LocalApp>>,
    game: Option<Rc<game_audio::Route>>,
    local: services::child::Local,
}

fn validate_format(negotiated: &Negotiated) -> Result<()> {
    negotiated.validate()?;
    ensure!(
        negotiated.whole_frames && negotiated.codec <= 2,
        "workstation windows need whole H.264, HEVC or AV1 pictures"
    );
    Ok(())
}

impl WindowOffers {
    /// Only a dedicated game worker performs this check. Recheck before
    /// preparing, resuming the suspended game and selecting it on reconnect.
    /// No device is assigned or redirected by this observation.
    fn check_game_before_launch(&self, app: u64) -> Result<(), ProviderError> {
        if let Some(game) = &self.game {
            game.check_devices(app)
                .map_err(|_| ProviderError::Unavailable)?;
        }
        Ok(())
    }

    fn prune_exited(&mut self) {
        self.running
            .prune_exited(|running| matches!(running.process.exited(), Ok(true)));
        // A revoked executable can still be running. Hold its file identity
        // until exit so it cannot be approved again under a second ID.
        self.approved
            .retain(|id, app| !app.withdrawn.get() || self.running.target(*id).is_some());
    }

    /// Local provisioning only. No path, command, argument or working
    /// directory can be supplied by a paired device or saved workspace.
    pub fn approve_desktop_app(
        &mut self,
        application_id: u64,
        executable: ApprovedExecutable,
        negotiated: Negotiated,
        config: Config,
    ) -> Result<()> {
        validate_format(&negotiated)?;
        if let Some(game) = &self.game {
            game.check(application_id)?;
        }
        self.prune_exited();
        ensure!(
            application_id != 0
                && self.approved.len() < MAX_APPLICATIONS
                && !self.approved.contains_key(&application_id)
                && self
                    .approved
                    .values()
                    .all(|other| !other.executable.same_file(&executable))
                && self.running.target(application_id).is_none(),
            "application approval unavailable"
        );
        self.approved.insert(
            application_id,
            Rc::new(LocalApp {
                executable,
                withdrawn: Cell::new(false),
                negotiated,
                config,
            }),
        );
        Ok(())
    }

    pub fn register(
        &mut self,
        worker: &WorkerIdentity,
        generation: u64,
        application: Application,
        process: BoundProcess,
        negotiated: Negotiated,
        config: Config,
    ) -> Result<()> {
        if let Some(game) = &self.game {
            game.check(application.id)?;
            ensure!(
                self.approved.contains_key(&application.id) && application.reopen.is_none(),
                "game approval unavailable"
            );
        }
        if let Some(approval) = self.approved.get(&application.id) {
            ensure!(!approval.withdrawn.get(), "application approval withdrawn");
            approval.executable.verify_instance(&process)?;
        }
        worker.recheck_process(&process)?;
        validate_format(&negotiated)?;
        self.running
            .register(
                generation,
                application,
                process.pid(),
                Running {
                    process,
                    negotiated,
                    config,
                },
            )
            .map_err(|_| anyhow::anyhow!("window approval unavailable"))
    }

    pub fn remove(&mut self, application_id: u64) {
        if let Some(approval) = self.approved.get(&application_id) {
            approval.withdrawn.set(true);
        }
        self.running.withdraw(application_id);
        self.extra.retain(|_, s| s.app != application_id);
        self.prune_exited();
    }
}

impl LaunchBackend<WorkerIdentity> for WindowOffers {
    type Prepared = Reservation;

    fn prepare(
        &mut self,
        worker: &WorkerIdentity,
        generation: u64,
        application: Application,
    ) -> Result<Reservation, ProviderError> {
        self.check_game_before_launch(application.id)?;
        if self.local.terminal == Some(application.id) {
            return Err(ProviderError::Unavailable);
        }
        self.prune_exited();
        let approval = self
            .approved
            .get(&application.id)
            .filter(|app| !app.withdrawn.get() && generation != 0 && application.reopen.is_none())
            .ok_or(ProviderError::Unavailable)?
            .clone();
        if self.running.target(application.id).is_some() {
            return Err(ProviderError::Unavailable);
        }
        let instance = worker
            .prepare_application(&approval.executable)
            .map_err(|_| ProviderError::Unavailable)?;
        Ok(Reservation {
            approval,
            application,
            generation,
            instance,
        })
    }

    fn start(
        &mut self,
        worker: &WorkerIdentity,
        reservation: Reservation,
        until: Instant,
    ) -> Result<(), ProviderError> {
        let Reservation {
            approval,
            application,
            generation,
            instance,
        } = reservation;
        if !self
            .approved
            .get(&application.id)
            .is_some_and(|now| !now.withdrawn.get() && Rc::ptr_eq(now, &approval))
        {
            return Err(ProviderError::Unavailable);
        }
        // Reserve the PID and app slot while the thread is suspended. Only
        // this worker loop can service a selection after the start returns.
        self.register(
            worker,
            generation,
            application,
            instance.process().clone(),
            approval.negotiated.clone(),
            approval.config.clone(),
        )
        .map_err(|_| ProviderError::Unavailable)?;
        let started = self.check_game_before_launch(application.id).is_ok() && {
            if self.local.terminal == Some(application.id) {
                self.local.shell = instance.start_terminal(until).ok();
                self.local.shell.is_some()
            } else {
                instance.start(until).is_ok()
            }
        };
        if !started {
            self.running.withdraw(application.id);
            return Err(ProviderError::Unavailable);
        }
        Ok(())
    }
}

impl WindowFactory for WindowOffers {
    type Source = WindowVideo;
    fn configure_video(&mut self, video: AppVideo) -> Result<()> {
        self.local.video = Some(video.expand()?);
        Ok(())
    }
    fn approve(&mut self, id: u64, image: ApprovedExecutable, video: AppVideo) -> Result<()> {
        let (negotiated, config) = video.expand()?;
        self.approve_desktop_app(id, image, negotiated, config)?;
        self.local.first.get_or_insert(id);
        Ok(())
    }

    fn withdraw(&mut self, id: u64) {
        self.remove(id);
    }

    fn prove_capture(&self, w: &WorkerIdentity, hwnd: usize, size: (u32, u32)) -> Result<()> {
        self.prove(w, hwnd, size)
    }
    fn first(
        &mut self,
        w: &WorkerIdentity,
        generation: u64,
        allowed: &dyn Fn() -> bool,
    ) -> Result<()> {
        self.first_picture(w, generation, allowed)
    }
    fn inventory(
        &mut self,
        w: &WorkerIdentity,
    ) -> Result<Vec<butterpollo_win_io::workstation::supervisor::service::Process>> {
        self.processes(w)
    }
    fn dispatch(
        &mut self,
        w: &WorkerIdentity,
        op: butterpollo_win_io::workstation::supervisor::service::Operation,
        allowed: &dyn Fn() -> bool,
    ) -> Result<butterpollo_win_io::workstation::supervisor::service::Answer> {
        self.work_command(w, op, allowed)
    }
    fn release(&mut self, media: bool) -> Result<()> {
        self.stop_routes(media)
    }
    fn check_input(&mut self) -> Result<()> {
        self.check_held()
    }
    fn playback_sources(&mut self, worker: &WorkerIdentity) -> Result<Vec<PlaybackSource>> {
        self.verified_playback_sources(worker)
    }
    fn clear(&mut self) {
        self.local = Default::default();
        self.running.clear();
        self.desktop.clear();
        self.extra.clear();
        self.approved.clear();
    }

    fn select(
        &mut self,
        worker: &WorkerIdentity,
        generation: u64,
        scope: ApprovalScope,
        application: Application,
    ) -> Result<Selection, ProviderError> {
        self.check_game_before_launch(application.id)?;
        let id = application.id;
        if self.desktop.target(id).is_some() {
            return self.desktop.select(generation, scope, application, |_| {
                let (n, c) = self.local.video.clone().ok_or(ProviderError::Unavailable)?;
                let target =
                    CapturePin::monitor(id, worker).map_err(|_| ProviderError::Unavailable)?;
                Ok((target, n, c))
            });
        }
        if let Some(slot) = self.extra.get_mut(&id) {
            let target = self
                .running
                .target(slot.app)
                .ok_or(ProviderError::Unavailable)?;
            let invalid = |_: anyhow::Error| ProviderError::Unavailable;
            slot.window.recheck_worker(worker).map_err(invalid)?;
            if slot.registry.target(id).is_none() {
                slot.registry
                    .register(generation, application, target.process.pid(), ())?;
            }
            return slot.registry.select(generation, scope, application, |_| {
                let pin = worker
                    .bind_window(&target.process, slot.window.handle())
                    .map_err(invalid)?;
                slot.window.recheck_worker(worker).map_err(invalid)?;
                Ok((
                    CapturePin::Window(id, Box::new(pin)),
                    target.negotiated.clone(),
                    target.config.clone(),
                ))
            });
        }
        let terminal = self.local.terminal == Some(id);
        self.running
            .select(generation, scope, application, |target| {
                let pin = if terminal {
                    worker.terminal_window(
                        &target.process,
                        self.local
                            .shell
                            .as_ref()
                            .ok_or(ProviderError::Unavailable)?,
                    )
                } else if self.game.is_some() {
                    worker.application_window(&target.process)
                } else {
                    let handle = *self.local.main.get(&id).ok_or(ProviderError::Unavailable)?;
                    worker
                        .application_windows(&target.process)
                        .and_then(|windows| {
                            windows
                                .into_iter()
                                .find(|w| w.handle() == handle)
                                .ok_or_else(|| anyhow::anyhow!("window retired"))
                        })
                }
                .map_err(|_| ProviderError::Unavailable)?;
                Ok((
                    CapturePin::Window(id, Box::new(pin)),
                    target.negotiated.clone(),
                    target.config.clone(),
                ))
            })
    }

    fn claim(
        &mut self,
        worker: &WorkerIdentity,
        selection: Selection,
    ) -> Result<WindowVideo, ProviderError> {
        let (lease, (pin, negotiated, config)) = self
            .running
            .claim(selection)
            .or_else(|_| self.desktop.claim(selection))
            .or_else(|_| {
                self.extra
                    .values_mut()
                    .find_map(|s| s.registry.claim(selection).ok())
                    .ok_or(ProviderError::Unavailable)
            })?;
        if self.game.is_some()
            && let CapturePin::Window(_, w) = &pin
        {
            w.recheck_application(worker)
                .map_err(|_| ProviderError::Unavailable)?;
        }
        pin.check_worker(worker)
            .map_err(|_| ProviderError::Unavailable)?;
        // Selection and capture are separate worker requests. Recheck after
        // consuming the offer so failure also retires the delayed selection.
        let sound = self
            .game
            .as_ref()
            .map(|route| game_audio::Playback::new(route.clone()))
            .transpose()
            .map_err(|_| ProviderError::Unavailable)?;
        let target = Rc::new(pin);
        let pin = target.clone();
        let capture = target
            .capture(&negotiated, &config, move || {
                lease
                    .recheck()
                    .map_err(|_| anyhow::anyhow!("application approval expired"))?;
                pin.check()
            })
            .map_err(|_| ProviderError::Unavailable)?;
        self.local.selected.retain(|_, p| p.strong_count() != 0);
        self.local
            .selected
            .insert(target.id(), Rc::downgrade(&target));
        Ok(WindowVideo {
            sound,
            displays: None,
            target,
            encoder: None,
            negotiated,
            config,
            capture,
        })
    }
}

enum CapturePin {
    Window(u64, Box<BoundWindow>),
    Monitor(u64, Box<(WorkerIdentity, ChildDisplayPin)>),
}
impl CapturePin {
    fn monitor(id: u64, worker: &WorkerIdentity) -> Result<Self> {
        let pin = ChildDisplayPin::desktop(worker)?;
        pin.monitor(worker)?;
        Ok(Self::Monitor(id, Box::new((worker.clone(), pin))))
    }
    fn id(&self) -> u64 {
        match self {
            Self::Window(id, _) | Self::Monitor(id, _) => *id,
        }
    }
    fn check(&self) -> Result<()> {
        match self {
            Self::Window(_, w) => w.recheck(),
            Self::Monitor(_, d) => d.1.check_desktop(&d.0),
        }
    }
    fn check_worker(&self, worker: &WorkerIdentity) -> Result<()> {
        match self {
            Self::Window(_, w) => w.recheck_worker(worker),
            Self::Monitor(_, d) => d.1.check_desktop(worker),
        }
    }
    fn format(&self, n: &Negotiated) -> Result<WindowFormat, ProviderError> {
        match self {
            Self::Window(_, w) => {
                WindowFormat::from_negotiated(n, w.client_origin(), w.size(), w.dpi())
            }
            Self::Monitor(_, d) => {
                let (_, _, dpi) = d.1.monitor(&d.0).map_err(|_| ProviderError::Unavailable)?;
                let m = d.1.topology().displays()[0];
                WindowFormat::from_negotiated(n, (m.x, m.y), (m.width, m.height), dpi)
            }
        }
    }
    fn capture<'a>(
        &self,
        n: &Negotiated,
        c: &Config,
        verify: impl Fn() -> Result<()> + 'a,
    ) -> Result<ExactWindow<'a>> {
        match self {
            Self::Window(_, w) => {
                ExactWindow::open(w.handle(), w.pid(), w.size(), n.hdr, c, verify)
            }
            Self::Monitor(_, d) => {
                let (device, handle, _) = d.1.monitor(&d.0)?;
                let m = d.1.topology().displays()[0];
                ExactWindow::open_child_monitor(
                    device,
                    handle,
                    (m.width, m.height),
                    n.hdr,
                    c,
                    verify,
                )
            }
        }
    }
    fn focus<T>(&self, f: impl FnOnce(&BoundWindow, Option<(i32, i32)>) -> Result<T>) -> Result<T> {
        self.check()?;
        match self {
            Self::Window(_, w) => f(w, None),
            Self::Monitor(_, d) => {
                let m = d.1.topology().displays()[0];
                f(&d.0.desktop_foreground()?, Some((m.x, m.y)))
            }
        }
    }
    fn private_input(&self) -> Result<butterpollo_win_io::workstation::identity::WindowInput> {
        self.focus(|w, origin| {
            if origin.is_none() {
                w.activate_for_control()?;
            }
            let input = w.private_input()?;
            Ok(if let Some(p) = origin {
                input.for_monitor(p)
            } else {
                input
            })
        })
    }
    fn focus_pin(&self, target: InputTarget) -> Result<TargetPin> {
        self.focus(|w, origin| {
            let (cx, cy) = w.client_origin();
            let (left, top) = origin.unwrap_or((cx, cy));
            let point = move |x: u32, y: u32| -> Result<(u32, u32)> {
                Ok((
                    (i64::from(x) + i64::from(left) - i64::from(cx)).try_into()?,
                    (i64::from(y) + i64::from(top) - i64::from(cy)).try_into()?,
                ))
            };
            let pin = match target {
                InputTarget::Keyboard {} => w.pin_keyboard_target()?,
                InputTarget::Pointer { x, y } => {
                    let (x, y) = point(x, y)?;
                    w.pin_pointer_target(x, y)?
                }
            };
            Ok(Box::new(move |next| match next {
                None => pin.recheck().is_ok(),
                Some(InputTarget::Pointer { x, y }) => {
                    point(x, y).is_ok_and(|(x, y)| pin.recheck_pointer(x, y).is_ok())
                }
                Some(InputTarget::Keyboard {}) => {
                    matches!(target, InputTarget::Keyboard {}) && pin.recheck().is_ok()
                }
            }) as TargetPin)
        })
    }
}

/// One encoder and its exact WGC item, held on the worker thread.
pub struct WindowVideo {
    sound: Option<game_audio::Playback>,
    // Drop the hardware session before the capture's thread-local COM guard.
    encoder: Option<Encoder>,
    target: Rc<CapturePin>,
    displays: Option<ChildDisplayPin>,
    negotiated: Negotiated,
    config: Config,
    capture: ExactWindow<'static>,
}

fn completion(
    encoder: &mut Encoder,
    mut units: Vec<Encoded>,
) -> Result<Output<Vec<u8>>, ProviderError> {
    if encoder.take_dropped() || encoder.device_removed().is_some() {
        return Err(ProviderError::Unavailable);
    }
    // A picture belongs to exactly one capture ticket. Never guess which
    // submission an extra, fragmented or delayed access unit came from.
    match (encoder.pending(), units.len()) {
        (true, 0) => Ok(Output::Pending),
        (false, 1) => {
            let mut data = units.pop().ok_or(ProviderError::Unavailable)?;
            if !matches!(data.unit, Unit::Whole) || data.framing.is_some() || data.bytes.is_empty()
            {
                return Err(ProviderError::Unavailable);
            }
            Ok(Output::Whole {
                independent: data.idr,
                data: std::mem::take(&mut data.bytes),
            })
        }
        _ => Err(ProviderError::Unavailable),
    }
}

impl WindowSource for WindowVideo {
    type Image = Arc<GpuImage>;
    type Encoded = Vec<u8>;

    fn stream_format(&self) -> Result<StreamFormat, ProviderError> {
        self.target
            .check()
            .map_err(|_| ProviderError::Unavailable)?;
        let window = self.target.format(&self.negotiated)?;
        StreamFormat::new(
            self.negotiated.fps_millihz(),
            self.negotiated.bitrate_kbps,
            self.negotiated.yuv444 || self.negotiated.chroma_packing != 0,
        )?
        .with_window(window)
    }

    fn workspace_displays(&mut self) -> Result<Topology, ProviderError> {
        let target = match &*self.target {
            CapturePin::Monitor(_, _) => {
                // The worker request already brackets this observation with
                // full source checks; only return the pinned monitor topology.
                let CapturePin::Monitor(_, d) = &*self.target else {
                    return Err(ProviderError::Unavailable);
                };
                return Ok(d.1.topology().clone());
            }
            CapturePin::Window(_, w) => w,
        };
        let pin = match &mut self.displays {
            Some(pin) => {
                pin.recheck(target)
                    .map_err(|_| ProviderError::Unavailable)?;
                pin
            }
            None => self
                .displays
                .insert(ChildDisplayPin::acquire(target).map_err(|_| ProviderError::Unavailable)?),
        };
        Ok(pin.topology().clone())
    }

    fn recheck(&mut self) -> Result<(), ProviderError> {
        if let Some(sound) = &self.sound {
            sound.recheck().map_err(|_| ProviderError::Unavailable)?;
        }
        self.capture
            .recheck()
            .map_err(|_| ProviderError::Unavailable)
    }

    fn game_audio(
        &mut self,
        format: audio::Format,
    ) -> Result<Option<audio::Packet>, ProviderError> {
        let CapturePin::Window(_, target) = &*self.target else {
            return Err(ProviderError::Unavailable);
        };
        self.sound
            .as_mut()
            .ok_or(ProviderError::Unavailable)?
            .poll(target, format)
            .map_err(|_| ProviderError::Unavailable)
    }

    fn open_input(
        &mut self,
    ) -> Result<
        Option<Box<dyn butterpollo_session::workstation::presentation::feed::input::Endpoint>>,
        ProviderError,
    > {
        if self.sound.is_some() {
            return Ok(None);
        }
        self.recheck()?;
        let endpoint = self
            .target
            .private_input()
            .map_err(|_| ProviderError::Unavailable)?;
        self.recheck()?;
        Ok(Some(Box::new(endpoint)))
    }

    fn observe_target(&mut self, target: InputTarget) -> Result<TargetObservation, ProviderError> {
        // The WGC item and the foreground check share the very same binding.
        // Losing focus alone must not end a background video feed.
        Ok(if self.target.focus_pin(target).is_ok() {
            TargetObservation::Matched
        } else {
            TargetObservation::Unconfirmed
        })
    }

    fn pin_target(&mut self, target: InputTarget) -> Result<Option<TargetPin>, ProviderError> {
        let pin = self.target.focus_pin(target);
        self.recheck()?;
        Ok(pin.ok())
    }

    fn capture_lead(&self) -> std::time::Duration {
        ExactWindow::MAX_CAPTURE_LEAD
    }

    fn refresh_capture(&mut self) -> Result<(), ProviderError> {
        self.capture
            .refresh()
            .map_err(|_| ProviderError::Unavailable)
    }

    fn acquire(&mut self) -> Result<Option<(Instant, Self::Image)>, ProviderError> {
        let Some(image) = self
            .capture
            .next_gpu(0)
            .map_err(|_| ProviderError::Unavailable)?
        else {
            return Ok(None);
        };
        Ok(Some((image.captured, image)))
    }

    fn encode(
        &mut self,
        image: Self::Image,
        key: bool,
        bitrate_kbps: u32,
    ) -> Result<Output<Vec<u8>>, ProviderError> {
        if !(1..=self.negotiated.bitrate_kbps).contains(&bitrate_kbps) {
            return Err(ProviderError::failed(
                "window bitrate exceeds the stream budget",
            ));
        }
        if self.encoder.is_none() {
            self.encoder = Some(
                Encoder::new_gpu_options(&self.negotiated, &image, &self.config).map_err(|_| {
                    ProviderError::failed("window hardware encoder could not start")
                })?,
            );
            // Cold encoder creation can wait before the binding is replaced.
            // Recheck after that wait; warm encodes already hold the worker's
            // full pre/post request checks around this operation.
            self.recheck()?;
        }
        let encoder = self.encoder.as_mut().ok_or(ProviderError::Unavailable)?;
        let units = encoder
            .encode_gpu(&image, key, bitrate_kbps)
            .map_err(|_| ProviderError::failed("window hardware encoding failed"))?;
        completion(encoder, units)
    }

    fn poll(&mut self) -> Result<Output<Vec<u8>>, ProviderError> {
        let encoder = self.encoder.as_mut().ok_or(ProviderError::Unavailable)?;
        let units = encoder.poll().map_err(|_| ProviderError::Unavailable)?;
        completion(encoder, units)
    }
}
