//! Nightjar's own HDR description of the window: [`HdrDescription::prepare`] reads the compositor's
//! preferred description and makes the matching one before the PQ renderer, whose swapchain is
//! then made pass-through; [`HdrDescription::attach`] gives it to the surface before the first
//! present, and [`install`] keeps it while that renderer lives. Every renderer
//! made for the window drops it first ([`uninstall`]), before its swapchain could bring Mesa's.

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use sdl3_sys::everything::*;

use super::cm::INTENT_PERCEPTUAL;
use super::{
    Brightness, DescriptionInfo, GAMMA22_PRESENT_ENV, HdrLabel, Label, PQ_DEFAULT_REFERENCE_NITS,
    Seen, brightness, content_peak, describe_label, env_on, hdr_label, set_label,
};
use crate::stream::wl_presentation::wayland::Proxy;

mod protocol;
use protocol::{
    CM_DESTROY, CM_GET_SURFACE, CM_IF, CM_LISTENER, CM_SURFACE_IF, ChangedData, CmData, Conn,
    DMABUF_DESTROY, DMABUF_FEEDBACK_DESTROY, DMABUF_FEEDBACK_IF, DMABUF_FEEDBACK_LISTENER,
    DMABUF_GET_SURFACE_FEEDBACK, DMABUF_IF, DMABUF_LISTENER, DmabufData, FEEDBACK_DESTROY,
    FEEDBACK_GET_PREFERRED, IMAGE_DESTROY, IMAGE_GET_INFORMATION, IMAGE_IF, IMAGE_LISTENER,
    INFO_IF, INFO_LISTENER, ImageData, InfoData, Object, SURFACE_DESTROY,
    SURFACE_SET_IMAGE_DESCRIPTION, color_feedback, create_pq, manager,
};

/// Nightjar's description of a pass-through HDR10 swapchain's surface (see the module above).
pub struct HdrDescription {
    window: usize,
    surface_object: *mut Proxy,
    image: Option<Object<ImageData>>,
    feedback: Option<Object<ChangedData>>,
    manager: Option<Object<CmData>>,
    label: Option<HdrLabel>,
    preferred: DescriptionInfo,
    /// What the label was made for: the brightness, the gamma 2.2 switch and the content's peak.
    made_for: Option<(Brightness, bool, Option<u32>)>,
    refreshed: Instant,
    pumps: u32,
    /// A refresh whose answers the compositor has yet to send; the present goes on meanwhile.
    inflight: Option<Inflight>,
    conn: Conn,
}

/// A refresh under way: the compositor's answers arrive between frames, one step at a time
/// (`HdrDescription::advance`), so no round trip ever holds the present thread.
struct Inflight {
    started: Instant,
    /// What the new description is made for: the state at the start.
    made_for: (Brightness, bool, Option<u32>),
    step: Step,
}

enum Step {
    /// The compositor's preferred description was asked for; waiting for its ready.
    Preferred(Object<ImageData>),
    /// Its information was asked for; waiting for the done.
    Info {
        image: Object<ImageData>,
        info: Object<InfoData>,
    },
    /// Ours was created from `info`'s luminances; waiting for its ready.
    Created {
        image: Object<ImageData>,
        label: HdrLabel,
        info: DescriptionInfo,
    },
}

/// A refresh the compositor leaves unanswered this long is given up.
const REFRESH_TIMEOUT: Duration = Duration::from_secs(1);
/// Round trips the set-up waits for a refresh's answers at most (the steps need one each).
const SETUP_ROUND_TRIPS: usize = 12;

// SAFETY: libwayland's proxies may be used from any thread; the description is used from one
// at a time (behind INSTALLED's lock).
unsafe impl Send for HdrDescription {}

/// How often the compositor's preferred description is read again after it said it changed
/// (KWin says so on every step of a brightness animation).
const REFRESH_EVERY: Duration = Duration::from_millis(500);

/// What the description is made for now: the coming stream's brightness, the gamma 2.2 switch
/// and the host's content peak.
fn wanted() -> (Brightness, bool, Option<u32>) {
    (brightness(), env_on(GAMMA22_PRESENT_ENV), content_peak())
}

impl HdrDescription {
    /// Reads the compositor's preferred description for `window` and makes the matching one,
    /// ready to [`attach`](Self::attach); or why not.
    pub fn prepare(window: *mut SDL_Window) -> Result<Self, String> {
        let conn = Conn::open(window)?;
        let mut description = HdrDescription {
            window: window as usize,
            surface_object: null_mut(),
            image: None,
            feedback: None,
            manager: None,
            label: None,
            preferred: DescriptionInfo::default(),
            made_for: None,
            refreshed: Instant::now(),
            pumps: 0,
            inflight: None,
            conn,
        };
        // SAFETY: objects of our connection; a failure drops what was made (Drop).
        unsafe {
            description.manager = Some(manager(&description.conn)?);
            description.feedback = Some(color_feedback(
                &description.conn,
                description.manager.as_ref().unwrap(),
            )?);
            description.refresh_now()?;
        }
        Ok(description)
    }

    /// The first refresh, before the stream draws: waits for the compositor's answers.
    unsafe fn refresh_now(&mut self) -> Result<bool, String> {
        // SAFETY: objects of our connection.
        unsafe { self.begin() }?;
        for _ in 0..SETUP_ROUND_TRIPS {
            // SAFETY: as above.
            if let Some(done) = unsafe { self.advance() } {
                return done;
            }
            if !self.conn.roundtrip() {
                self.give_up();
                return Err("the Wayland round trip failed".into());
            }
        }
        Err(self.give_up())
    }

    /// Asks for the compositor's preferred description: the first step of a refresh, which
    /// `advance` carries on as the answers arrive.
    unsafe fn begin(&mut self) -> Result<(), String> {
        let Some(feedback) = &self.feedback else {
            return Err("no colour manager".into());
        };
        // SAFETY: a live feedback object; get_preferred's "n".
        let proxy = unsafe {
            (self.conn.api.marshal_flags)(
                feedback.proxy,
                FEEDBACK_GET_PREFERRED,
                &IMAGE_IF.0,
                self.conn.version(feedback.proxy),
                0,
                null_mut::<c_void>(),
            )
        };
        let image = unsafe { Object::new(&self.conn, proxy, &IMAGE_LISTENER) }
            .ok_or("no image description")?;
        self.inflight = Some(Inflight {
            started: Instant::now(),
            made_for: wanted(),
            step: Step::Preferred(image),
        });
        self.conn.flush();
        Ok(())
    }

    /// Gives up the refresh under way: its objects go, and the reason is returned.
    fn give_up(&mut self) -> String {
        let Some(Inflight { step, .. }) = self.inflight.take() else {
            return "no refresh under way".into();
        };
        match step {
            Step::Preferred(image) => {
                self.conn.destroy(image.proxy, IMAGE_DESTROY);
                "the compositor did not answer for the image description".into()
            }
            Step::Info { image, info } => {
                // SAFETY: the info proxy of ours, destroyed once (its done ends it).
                unsafe { (self.conn.api.destroy)(info.proxy) };
                self.conn.destroy(image.proxy, IMAGE_DESTROY);
                "the compositor did not describe its preferred description".into()
            }
            Step::Created { image, .. } => {
                self.conn.destroy(image.proxy, IMAGE_DESTROY);
                "the compositor did not answer for the image description".into()
            }
        }
    }

    /// Takes the refresh under way one step on with what the compositor has answered so far;
    /// never waits. None while it is still under way, else how it ended: whether the
    /// description changed. A refresh that failed leaves the state it was made for in
    /// `made_for` (not again for it: the next output change tries again).
    unsafe fn advance(&mut self) -> Option<Result<bool, String>> {
        let inflight = self.inflight.as_ref()?;
        let made_for = inflight.made_for;
        if inflight.started.elapsed() > REFRESH_TIMEOUT {
            self.made_for = Some(made_for);
            return Some(Err(self.give_up()));
        }
        let Inflight { started, step, .. } = self.inflight.take()?;
        let wait = |step| {
            Some(Inflight {
                started,
                made_for,
                step,
            })
        };
        let fail = |this: &mut Self, why: String| {
            this.made_for = Some(made_for);
            Some(Err(why))
        };
        match step {
            Step::Preferred(image) => match unsafe { (*image.data()).state.clone() } {
                None => {
                    self.inflight = wait(Step::Preferred(image));
                    None
                }
                Some(Err(why)) => {
                    self.conn.destroy(image.proxy, IMAGE_DESTROY);
                    fail(self, why)
                }
                Some(Ok(())) => {
                    // SAFETY: a ready description; get_information's "n".
                    let proxy = unsafe {
                        (self.conn.api.marshal_flags)(
                            image.proxy,
                            IMAGE_GET_INFORMATION,
                            &INFO_IF.0,
                            self.conn.version(image.proxy),
                            0,
                            null_mut::<c_void>(),
                        )
                    };
                    let Some(info) =
                        (unsafe { Object::<InfoData>::new(&self.conn, proxy, &INFO_LISTENER) })
                    else {
                        self.conn.destroy(image.proxy, IMAGE_DESTROY);
                        return fail(self, "no description information".into());
                    };
                    self.conn.flush();
                    self.inflight = wait(Step::Info { image, info });
                    None
                }
            },
            Step::Info { image, info } => {
                // SAFETY: `info.data()` stays heap-pinned until `info` drops after proxy teardown,
                // read between queue dispatches.
                if !unsafe { (*info.data()).done } {
                    self.inflight = wait(Step::Info { image, info });
                    return None;
                }
                // The info object ends with its done event; the client only frees its proxy.
                // SAFETY: our proxy, destroyed once.
                unsafe { (self.conn.api.destroy)(info.proxy) };
                // SAFETY: `info.data()` stays valid until `info` drops at the end of this arm.
                let described = unsafe { (*info.data()).info };
                let Some(manager) = &self.manager else {
                    self.conn.destroy(image.proxy, IMAGE_DESTROY);
                    return fail(self, "no colour manager".into());
                };
                let (brightness, gamma22, content_peak) = made_for;
                // SAFETY: `manager.data()` stays heap-pinned until `manager` drops, read between dispatches.
                let support = unsafe { &(*manager.data()).support };
                let label = match hdr_label(support, &described, brightness, gamma22, content_peak)
                {
                    Ok(label) => label,
                    Err(why) => {
                        self.conn.destroy(image.proxy, IMAGE_DESTROY);
                        return fail(self, why);
                    }
                };
                match label {
                    HdrLabel::Preferred | HdrLabel::Blending { .. } => {
                        Some(self.apply(image, label, described, made_for))
                    }
                    HdrLabel::Parametric(params) | HdrLabel::Desktop(params) => {
                        self.conn.destroy(image.proxy, IMAGE_DESTROY);
                        if self.label == Some(label) && self.image.is_some() {
                            self.preferred = described;
                            self.made_for = Some(made_for);
                            return Some(Ok(false));
                        }
                        // SAFETY: a live manager whose features `hdr_label` checked.
                        match unsafe { create_pq(&self.conn, manager, params) } {
                            Ok(created) => {
                                self.conn.flush();
                                self.inflight = wait(Step::Created {
                                    image: created,
                                    label,
                                    info: described,
                                });
                                None
                            }
                            Err(why) => fail(self, why),
                        }
                    }
                }
            }
            Step::Created { image, label, info } => {
                match unsafe { (*image.data()).state.clone() } {
                    None => {
                        self.inflight = wait(Step::Created { image, label, info });
                        None
                    }
                    Some(Err(why)) => {
                        self.conn.destroy(image.proxy, IMAGE_DESTROY);
                        fail(self, why)
                    }
                    Some(Ok(())) => Some(self.apply(image, label, info, made_for)),
                }
            }
        }
    }

    /// Makes the ready description `image` ours, set on the surface when attached, with the
    /// present's encoding to match. Whether it changed (it did).
    fn apply(
        &mut self,
        image: Object<ImageData>,
        label: HdrLabel,
        info: DescriptionInfo,
        made_for: (Brightness, bool, Option<u32>),
    ) -> Result<bool, String> {
        if !self.surface_object.is_null() {
            // The present's encoding and the description change together, from the next frame.
            self.encode(label);
            // SAFETY: our colour surface and a ready description; "ou".
            unsafe {
                (self.conn.api.marshal_flags)(
                    self.surface_object,
                    SURFACE_SET_IMAGE_DESCRIPTION,
                    null(),
                    self.conn.version(self.surface_object),
                    0,
                    image.proxy,
                    INTENT_PERCEPTUAL,
                )
            };
            self.conn.flush();
        }
        if let Some(old) = self.image.replace(image) {
            self.conn.destroy(old.proxy, IMAGE_DESTROY);
        }
        self.label = Some(label);
        self.preferred = info;
        self.made_for = Some(made_for);
        if !self.surface_object.is_null() {
            set_label(Some(self.log_label()));
        }
        Ok(true)
    }

    /// Hands the window's renderer the encoding `label` asks of its present.
    fn encode(&self, label: HdrLabel) {
        // SAFETY: SDL's window lookup; the renderer's properties take any thread.
        let renderer = unsafe { SDL_GetRenderer(self.window as *mut SDL_Window) };
        crate::sdl::set_present_encoding(renderer, label.encoding());
    }

    /// Gives the surface the description, from its next commit (the swapchain's first
    /// present), and the window's renderer the encoding to match. Only on a pass-through
    /// swapchain: Mesa then has no colour surface on it.
    pub fn attach(&mut self) {
        let (Some(manager), Some(image), Some(label)) = (&self.manager, &self.image, self.label)
        else {
            return;
        };
        if !self.surface_object.is_null() {
            return;
        }
        self.encode(label);
        // SAFETY: a live manager, SDL's surface and a ready description.
        unsafe {
            let version = self.conn.version(manager.proxy);
            self.surface_object = (self.conn.api.marshal_flags)(
                manager.proxy,
                CM_GET_SURFACE,
                &CM_SURFACE_IF.0,
                version,
                0,
                null_mut::<c_void>(),
                self.conn.surface,
            );
            if !self.surface_object.is_null() {
                (self.conn.api.marshal_flags)(
                    self.surface_object,
                    SURFACE_SET_IMAGE_DESCRIPTION,
                    null(),
                    version,
                    0,
                    image.proxy,
                    INTENT_PERCEPTUAL,
                );
            }
        }
        self.conn.flush();
    }

    /// Follows the compositor's preferred description (another output, its brightness) and the
    /// stream's brightness; a line for the log when ours changed or could not.
    fn pump(&mut self) -> Option<String> {
        self.pumps = self.pumps.wrapping_add(1);
        // While a refresh waits for the compositor its answers are looked for on every call
        // (a read that finds nothing is cheap); otherwise only on every 8th.
        if self.inflight.is_none() && !self.pumps.is_multiple_of(8) {
            return None;
        }
        self.conn.pump();
        if self.inflight.is_some() {
            // SAFETY: objects of our connection.
            let ended = unsafe { self.advance() }?;
            return self.report(ended);
        }
        let feedback = self.feedback.as_ref()?;
        let changed = feedback.data();
        // SAFETY: `changed` stays heap-pinned until `feedback` drops, read between dispatches.
        let output_changed =
            unsafe { (*changed).changed } && self.refreshed.elapsed() >= REFRESH_EVERY;
        if !output_changed && self.made_for == Some(wanted()) {
            return None;
        }
        // SAFETY: as above.
        unsafe { (*changed).changed = false };
        self.refreshed = Instant::now();
        // SAFETY: objects of our connection.
        match unsafe { self.begin() } {
            Ok(()) => None,
            Err(why) => {
                // Not again for this state: the next output change tries again.
                self.made_for = Some(wanted());
                self.report(Err(why))
            }
        }
    }

    /// The log line for a refresh that ended.
    fn report(&self, ended: Result<bool, String>) -> Option<String> {
        match ended {
            Ok(true) => Some(format!(
                "HDR description follows the output: {}",
                self.describe()
            )),
            Ok(false) => None,
            Err(why) => Some(format!("HDR description stays {} ({why})", self.describe())),
        }
    }

    pub fn describe(&self) -> String {
        self.label.map_or_else(
            || "none".into(),
            |label| describe_label(label, &self.preferred),
        )
    }

    /// The description for the end-of-stream line.
    pub fn log_label(&self) -> Label {
        Label::Ours {
            text: self.describe(),
            blending: matches!(self.label, Some(HdrLabel::Blending { .. })),
            reference: self
                .label
                .map_or(PQ_DEFAULT_REFERENCE_NITS as u32, |label| {
                    label.reference(&self.preferred)
                }),
        }
    }

    /// The reference white the description declares, in nits.
    fn reference(&self) -> Option<f32> {
        self.label
            .map(|label| label.reference(&self.preferred) as f32)
    }
}

impl Drop for HdrDescription {
    fn drop(&mut self) {
        // Destroying the colour surface unsets the description from the surface's next commit.
        self.conn.destroy(self.surface_object, SURFACE_DESTROY);
        self.give_up();
        if let Some(image) = self.image.take() {
            self.conn.destroy(image.proxy, IMAGE_DESTROY);
        }
        if let Some(feedback) = self.feedback.take() {
            self.conn.destroy(feedback.proxy, FEEDBACK_DESTROY);
        }
        if let Some(manager) = self.manager.take() {
            self.conn.destroy(manager.proxy, CM_DESTROY);
        }
        // `conn` flushes and goes after this.
    }
}

static INSTALLED: Mutex<Option<HdrDescription>> = Mutex::new(None);

/// Keeps `description` while its renderer lives.
pub fn install(description: HdrDescription) {
    *INSTALLED.lock().unwrap_or_else(|e| e.into_inner()) = Some(description);
}

/// Drops the description of `window`, if it has one: before any renderer is made for it.
pub fn uninstall(window: *mut SDL_Window) -> bool {
    let mut installed = INSTALLED.lock().unwrap_or_else(|e| e.into_inner());
    if installed
        .as_ref()
        .is_some_and(|description| description.window == window as usize)
    {
        *installed = None;
        true
    } else {
        false
    }
}

/// The reference white Nightjar's description of `window` declares (nits), Some(None) without
/// one. Never waits for the drawing thread: None while it holds the description.
pub fn installed_reference(window: *mut SDL_Window) -> Option<Option<f32>> {
    let installed = INSTALLED.try_lock().ok()?;
    Some(
        installed
            .as_ref()
            .filter(|description| description.window == window as usize)
            .and_then(HdrDescription::reference),
    )
}

/// Lets the installed description follow the output, from whichever thread draws (never
/// waiting for the other).
pub fn pump_installed() {
    let Ok(mut installed) = INSTALLED.try_lock() else {
        return;
    };
    if let Some(line) = installed.as_mut().and_then(HdrDescription::pump) {
        eprintln!("nightjar: {line}");
    }
}

/// Asynchronous discovery state for [`Probe`], mirroring [`HdrDescription`]'s step machine
/// so Frame 1 never blocks on synchronous `wl_display_roundtrip_queue` calls.
enum ProbeSetup {
    Registry,
    ColorManager(Object<CmData>),
    Preferred {
        manager: Object<CmData>,
        feedback: Object<ChangedData>,
        image: Object<ImageData>,
    },
    PreferredInfo {
        manager: Object<CmData>,
        feedback: Object<ChangedData>,
        image: Object<ImageData>,
        info: Object<InfoData>,
    },
    Ready,
}

/// The stream's look at the compositor: its globals, the preferred description, and the
/// surface's dmabuf feedback over the stream.
pub struct Probe {
    seen: Seen,
    dmabuf: *mut Proxy,
    feedback: Option<Object<DmabufData>>,
    polls: u32,
    setup: ProbeSetup,
    conn: Conn,
}

// SAFETY: as for HdrDescription; used from the presenting thread.
unsafe impl Send for Probe {}

impl Probe {
    /// Starts non-blocking scanout & colour capability discovery on `window` without waiting
    /// for compositor replies on the first frame.
    pub fn begin(window: *mut SDL_Window) -> Result<Self, String> {
        Ok(Self::from_conn(Conn::begin(window)?))
    }

    fn from_conn(conn: Conn) -> Self {
        Probe {
            seen: Seen {
                preferred: Err("the compositor has not answered yet".into()),
                ..Seen::default()
            },
            dmabuf: null_mut(),
            feedback: None,
            polls: 0,
            setup: ProbeSetup::Registry,
            conn,
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn open(window: *mut SDL_Window) -> Result<Self, String> {
        let mut probe = Self::begin(window)?;
        while probe.setting_up() {
            if !probe.conn.roundtrip() {
                probe.abort_setup();
                break;
            }
            probe.advance();
        }
        if probe.seen.globals.dmabuf >= 4 && probe.feedback.is_some() {
            probe.conn.roundtrip();
        }
        probe.sync();
        Ok(probe)
    }

    fn setting_up(&self) -> bool {
        !matches!(self.setup, ProbeSetup::Ready)
    }

    fn cleanup_color_objects(
        &self,
        info: Option<Object<InfoData>>,
        image: Option<Object<ImageData>>,
        feedback: Option<Object<ChangedData>>,
        manager: Option<Object<CmData>>,
    ) {
        if let Some(info) = info {
            // SAFETY: live proxy owned by `self.conn`.
            unsafe { (self.conn.api.destroy)(info.proxy) };
        }
        if let Some(image) = image {
            self.conn.destroy(image.proxy, IMAGE_DESTROY);
        }
        if let Some(feedback) = feedback {
            self.conn.destroy(feedback.proxy, FEEDBACK_DESTROY);
        }
        if let Some(manager) = manager {
            self.conn.destroy(manager.proxy, CM_DESTROY);
        }
    }

    fn abort_setup(&mut self) {
        match std::mem::replace(&mut self.setup, ProbeSetup::Ready) {
            ProbeSetup::Registry | ProbeSetup::Ready => {}
            ProbeSetup::ColorManager(manager) => {
                self.cleanup_color_objects(None, None, None, Some(manager));
            }
            ProbeSetup::Preferred {
                manager,
                feedback,
                image,
            } => {
                self.cleanup_color_objects(None, Some(image), Some(feedback), Some(manager));
            }
            ProbeSetup::PreferredInfo {
                manager,
                feedback,
                image,
                info,
            } => {
                self.cleanup_color_objects(Some(info), Some(image), Some(feedback), Some(manager));
            }
        }
    }

    fn advance(&mut self) {
        let step = std::mem::replace(&mut self.setup, ProbeSetup::Ready);
        self.setup = match step {
            ProbeSetup::Registry => {
                if !self.conn.registry_ready() {
                    ProbeSetup::Registry
                } else {
                    for (_, interface, version) in self.conn.globals() {
                        self.seen.globals.note(interface, *version);
                    }
                    // SAFETY: objects belong to `self.conn`, destroyed in `Drop` or cleanup.
                    unsafe {
                        if self.seen.globals.dmabuf >= 4
                            && let Some(dmabuf) = self.conn.bind(&DMABUF_IF.0, 4)
                        {
                            self.dmabuf = dmabuf;
                            self.conn.listen(dmabuf, &DMABUF_LISTENER, null_mut());
                            let proxy = (self.conn.api.marshal_flags)(
                                dmabuf,
                                DMABUF_GET_SURFACE_FEEDBACK,
                                &DMABUF_FEEDBACK_IF.0,
                                4,
                                0,
                                null_mut::<c_void>(),
                                self.conn.surface,
                            );
                            debug_assert!(self.feedback.is_none());
                            self.feedback =
                                Object::new(&self.conn, proxy, &DMABUF_FEEDBACK_LISTENER);
                        }
                        if self.seen.globals.color_manager == 0 {
                            self.seen.preferred =
                                Err("the compositor offers no wp_color_manager_v1".into());
                            self.conn.flush();
                            ProbeSetup::Ready
                        } else if let Some(proxy) = self.conn.bind(&CM_IF.0, 1)
                            && let Some(manager) =
                                Object::<CmData>::new(&self.conn, proxy, &CM_LISTENER)
                        {
                            self.conn.flush();
                            ProbeSetup::ColorManager(manager)
                        } else {
                            self.seen.preferred =
                                Err("wp_color_manager_v1 could not be bound".into());
                            self.conn.flush();
                            ProbeSetup::Ready
                        }
                    }
                }
            }
            ProbeSetup::ColorManager(manager) => {
                // SAFETY: `manager.data()` stays heap-pinned until `manager` drops, read between dispatches.
                if !unsafe { (*manager.data()).done } {
                    ProbeSetup::ColorManager(manager)
                } else {
                    // SAFETY: `manager` and `self.conn` are live on our private queue.
                    match unsafe { color_feedback(&self.conn, &manager) } {
                        Ok(feedback) => unsafe {
                            let proxy = (self.conn.api.marshal_flags)(
                                feedback.proxy,
                                FEEDBACK_GET_PREFERRED,
                                &IMAGE_IF.0,
                                self.conn.version(feedback.proxy),
                                0,
                                null_mut::<c_void>(),
                            );
                            if let Some(image) =
                                Object::<ImageData>::new(&self.conn, proxy, &IMAGE_LISTENER)
                            {
                                self.conn.flush();
                                ProbeSetup::Preferred {
                                    manager,
                                    feedback,
                                    image,
                                }
                            } else {
                                self.seen.preferred = Err("no image description".into());
                                self.cleanup_color_objects(
                                    None,
                                    None,
                                    Some(feedback),
                                    Some(manager),
                                );
                                ProbeSetup::Ready
                            }
                        },
                        Err(why) => {
                            self.seen.preferred = Err(why);
                            self.cleanup_color_objects(None, None, None, Some(manager));
                            ProbeSetup::Ready
                        }
                    }
                }
            }
            ProbeSetup::Preferred {
                manager,
                feedback,
                image,
            } => {
                // SAFETY: `image.data()` stays heap-pinned until `image` drops, read between dispatches.
                match unsafe { (*image.data()).state.clone() } {
                    None => ProbeSetup::Preferred {
                        manager,
                        feedback,
                        image,
                    },
                    Some(Err(why)) => {
                        self.seen.preferred = Err(why);
                        self.cleanup_color_objects(
                            None,
                            Some(image),
                            Some(feedback),
                            Some(manager),
                        );
                        ProbeSetup::Ready
                    }
                    Some(Ok(())) => unsafe {
                        let proxy = (self.conn.api.marshal_flags)(
                            image.proxy,
                            IMAGE_GET_INFORMATION,
                            &INFO_IF.0,
                            self.conn.version(image.proxy),
                            0,
                            null_mut::<c_void>(),
                        );
                        if let Some(info) =
                            Object::<InfoData>::new(&self.conn, proxy, &INFO_LISTENER)
                        {
                            self.conn.flush();
                            ProbeSetup::PreferredInfo {
                                manager,
                                feedback,
                                image,
                                info,
                            }
                        } else {
                            self.seen.preferred = Err("no description information".into());
                            self.cleanup_color_objects(
                                None,
                                Some(image),
                                Some(feedback),
                                Some(manager),
                            );
                            ProbeSetup::Ready
                        }
                    },
                }
            }
            ProbeSetup::PreferredInfo {
                manager,
                feedback,
                image,
                info,
            } => {
                // SAFETY: `info.data()` stays heap-pinned until `info` drops, read between dispatches.
                if !unsafe { (*info.data()).done } {
                    ProbeSetup::PreferredInfo {
                        manager,
                        feedback,
                        image,
                        info,
                    }
                } else {
                    // SAFETY: as above; `info` is cleaned up immediately after reading `info`.
                    self.seen.preferred = Ok(unsafe { (*info.data()).info });
                    self.cleanup_color_objects(
                        Some(info),
                        Some(image),
                        Some(feedback),
                        Some(manager),
                    );
                    ProbeSetup::Ready
                }
            }
            ProbeSetup::Ready => ProbeSetup::Ready,
        };
    }

    fn sync(&mut self) {
        if let Some(feedback) = &self.feedback {
            let data = feedback.data();
            // SAFETY: `data` stays heap-pinned until `feedback` drops after proxy teardown,
            // and no queue dispatch runs concurrently with `sync()`.
            unsafe {
                if (*data).dirty {
                    (*data).dirty = false;
                    self.seen.dmabuf = (*data).log.clone();
                }
            }
        }
    }

    /// Reads what arrived without blocking; runs every 16th call once setup completes and clones
    /// dmabuf logs only when new `feedback_done` events arrived.
    pub fn poll(&mut self) {
        self.polls = self.polls.wrapping_add(1);
        if self.setting_up() || self.polls.is_multiple_of(16) {
            self.conn.pump();
            if self.setting_up() {
                self.advance();
            }
            self.sync();
        }
    }

    /// What was seen, up to now.
    pub fn seen(&mut self) -> &Seen {
        self.conn.pump();
        if self.setting_up() {
            self.advance();
        }
        self.sync();
        &self.seen
    }
}

impl Drop for Probe {
    fn drop(&mut self) {
        self.abort_setup();
        if let Some(feedback) = self.feedback.take() {
            self.conn.destroy(feedback.proxy, DMABUF_FEEDBACK_DESTROY);
        }
        self.conn.destroy(self.dmabuf, DMABUF_DESTROY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stream::wl_presentation::wayland::{
        Feedback, Interface, MarshalFlags, Queue, Shared,
    };
    use protocol::{CmListener, DmabufFeedbackListener, ImageListener, InfoListener};
    use std::ffi::{c_char, c_int};

    #[test]
    fn probe_async_setup_and_dmabuf_sync_survive_moves_across_frames() {
        use std::collections::HashMap;
        use std::sync::Mutex;
        use std::sync::atomic::AtomicUsize;

        #[derive(Clone, Copy)]
        struct ListenerPtrs(*const c_void, *mut c_void);
        // SAFETY: `StubWorld` is guarded by a mutex and used only by this single-thread test.
        unsafe impl Send for ListenerPtrs {}

        #[derive(Default)]
        struct StubWorld {
            next_id: usize,
            listeners: HashMap<usize, ListenerPtrs>,
            destroyed_proxies: Vec<usize>,
            queue_destroys: usize,
            destroyed_before_queue: usize,
        }

        static WORLD: Mutex<Option<StubWorld>> = Mutex::new(None);
        static REGISTRY_IF: Shared<Interface> = Shared(Interface {
            name: c"wl_registry".as_ptr(),
            version: 1,
            method_count: 0,
            methods: null(),
            event_count: 0,
            events: null(),
        });
        static DUMMY_DISPLAY: AtomicUsize = AtomicUsize::new(0xD200);
        static DUMMY_SURFACE: AtomicUsize = AtomicUsize::new(0x5200);

        fn with_world<R>(f: impl FnOnce(&mut StubWorld) -> R) -> R {
            let mut guard = WORLD.lock().unwrap_or_else(|e| e.into_inner());
            f(guard.get_or_insert_with(StubWorld::default))
        }

        unsafe extern "C" fn stub_create_queue(_: *mut c_void) -> *mut Queue {
            std::ptr::without_provenance_mut(0x2200)
        }
        unsafe extern "C" fn stub_queue_destroy(queue: *mut Queue) {
            assert_eq!(queue as usize, 0x2200);
            with_world(|w| {
                w.queue_destroys += 1;
                w.destroyed_before_queue = w.destroyed_proxies.len();
            });
        }
        unsafe extern "C" fn stub_create_wrapper(_: *mut c_void) -> *mut c_void {
            std::ptr::without_provenance_mut(0x3200)
        }
        unsafe extern "C" fn stub_get_version(_: *mut Proxy) -> u32 {
            4
        }
        unsafe extern "C" fn stub_marshal(
            proxy: *mut Proxy,
            _opcode: u32,
            _interface: *const Interface,
            _version: u32,
            flags: u32,
        ) -> *mut Proxy {
            if flags & crate::stream::wl_presentation::wayland::MARSHAL_FLAG_DESTROY != 0 {
                with_world(|w| w.destroyed_proxies.push(proxy as usize));
                return null_mut();
            }
            with_world(|w| {
                w.next_id += 1;
                std::ptr::without_provenance_mut(w.next_id)
            })
        }
        unsafe extern "C" fn stub_add_listener(
            proxy: *mut Proxy,
            listener: *const c_void,
            data: *mut c_void,
        ) -> c_int {
            with_world(|w| {
                w.listeners
                    .insert(proxy as usize, ListenerPtrs(listener, data));
            });
            0
        }
        unsafe extern "C" fn stub_destroy(proxy: *mut Proxy) {
            with_world(|w| w.destroyed_proxies.push(proxy as usize));
        }

        *WORLD.lock().unwrap_or_else(|e| e.into_inner()) = Some(StubWorld::default());
        let mut api = Feedback::test_stub_api();
        api.create_queue = stub_create_queue;
        api.queue_destroy = stub_queue_destroy;
        api.create_wrapper = stub_create_wrapper;
        api.get_version = stub_get_version;
        api.marshal_flags = unsafe {
            std::mem::transmute::<
                unsafe extern "C" fn(*mut Proxy, u32, *const Interface, u32, u32) -> *mut Proxy,
                MarshalFlags,
            >(stub_marshal)
        };
        api.add_listener = stub_add_listener;
        api.destroy = stub_destroy;
        api.registry_interface = &raw const REGISTRY_IF.0;

        let display = (&raw const DUMMY_DISPLAY).cast_mut().cast();
        let surface = (&raw const DUMMY_SURFACE).cast_mut().cast();
        let conn = Conn::begin_with_api(api, display, surface).expect("Conn::begin_with_api");
        let mut probe = Vec::from([Probe::from_conn(conn)])
            .pop()
            .expect("moved Probe");

        #[repr(C)]
        struct RegFns {
            global: unsafe extern "C" fn(*mut c_void, *mut Proxy, u32, *const c_char, u32),
            _remove: usize,
        }

        // Proxy #1 = registry, #2 = registry sync.
        let reg_ptrs = with_world(|w| w.listeners[&1]);
        let global_fn = unsafe { (*reg_ptrs.0.cast::<RegFns>()).global };
        unsafe {
            global_fn(
                reg_ptrs.1,
                std::ptr::without_provenance_mut(1),
                1,
                c"zwp_linux_dmabuf_v1".as_ptr(),
                4,
            );
            global_fn(
                reg_ptrs.1,
                std::ptr::without_provenance_mut(1),
                2,
                c"wp_color_manager_v1".as_ptr(),
                1,
            );
        }
        let sync_ptrs = with_world(|w| w.listeners[&2]);
        let sync_fn = unsafe {
            *sync_ptrs
                .0
                .cast::<unsafe extern "C" fn(*mut c_void, *mut Proxy, u32)>()
        };
        unsafe {
            sync_fn(sync_ptrs.1, std::ptr::without_provenance_mut(2), 1);
        }

        // Step 1: Registry -> binds dmabuf (#3), dmabuf feedback (#4), color manager (#5).
        probe.poll();
        let mut slot = Some(probe);
        let mut probe = slot.take().expect("moved Probe after Registry");

        let cm_ptrs = with_world(|w| w.listeners[&5]);
        let cm_table = unsafe { &*cm_ptrs.0.cast::<CmListener>() };
        unsafe {
            (cm_table.done)(cm_ptrs.1, std::ptr::without_provenance_mut(5));
        }

        // Step 2: ColorManager -> binds feedback (#6), preferred image (#7).
        probe.poll();
        let mut probe = Vec::from([probe])
            .pop()
            .expect("moved Probe after ColorManager");

        let img_ptrs = with_world(|w| w.listeners[&7]);
        let img_table = unsafe { &*img_ptrs.0.cast::<ImageListener>() };
        unsafe {
            (img_table.ready)(img_ptrs.1, std::ptr::without_provenance_mut(7), 1);
        }

        // Step 3: Preferred -> creates info (#8).
        probe.poll();
        let mut slot = Some(probe);
        let mut probe = slot.take().expect("moved Probe after Preferred");

        let info_ptrs = with_world(|w| w.listeners[&8]);
        let info_table = unsafe { &*info_ptrs.0.cast::<InfoListener>() };
        unsafe {
            (info_table.done)(info_ptrs.1, std::ptr::without_provenance_mut(8));
        }

        // Step 4: PreferredInfo -> Ready, plus dmabuf feedback across frames.
        let seen = probe.seen();
        assert!(seen.preferred.is_ok());

        let fb_ptrs = with_world(|w| w.listeners[&4]);
        let fb_table = unsafe { &*fb_ptrs.0.cast::<DmabufFeedbackListener>() };
        unsafe {
            (fb_table.done)(fb_ptrs.1, std::ptr::without_provenance_mut(4));
        }
        assert_eq!(probe.seen().dmabuf.feedbacks, 1);

        // Second dmabuf callback after `sync()` cleared `dirty` and cloned `log`.
        unsafe {
            (fb_table.done)(fb_ptrs.1, std::ptr::without_provenance_mut(4));
        }
        assert_eq!(probe.seen().dmabuf.feedbacks, 2);

        drop(probe);
        with_world(|w| {
            assert_eq!(w.queue_destroys, 1);
            assert_eq!(w.destroyed_before_queue, w.destroyed_proxies.len());
            for id in 1usize..=8usize {
                assert!(
                    w.destroyed_proxies.contains(&id),
                    "proxy {id} was not destroyed"
                );
            }
        });
    }
}
