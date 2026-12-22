//! Dedicated game worker only. WASAPI captures the approved process tree,
//! never a device mix. A child render endpoint by itself says nothing about
//! sound escaping to the console, so require a separate live route check.

use super::{BoundWindow, WindowOffers, WorkerIdentity};
use anyhow::{Result, ensure};
use butterpollo_session::{
    audio_scope::Identity,
    workstation::game::audio::{Format, Packet},
};
use butterpollo_win_io::{
    audio::{Loopback, Opus, ProcessActivation},
    audio_route::workstation::ChildPlaybackPin,
    workstation::controllers::ControllerWatch,
};
use std::{
    cell::Cell,
    rc::Rc,
    time::{Duration, Instant},
};

use zeroize::Zeroizing;

pub(super) struct Route {
    game: u32,
    controllers: ControllerWatch,
    endpoint: ChildPlaybackPin,
    private: Box<dyn Fn() -> bool>,
    lost: Cell<bool>,
}

impl WindowOffers {
    /// Local provider entry point. The provider must pin a private sink and
    /// check it continuously, including while detached. The installed Work
    /// helper uses Default and has no access to this route through IPC.
    pub fn for_background_game(
        worker: &WorkerIdentity,
        game: u32,
        private: impl Fn() -> bool + 'static,
    ) -> Result<Self> {
        ensure!(game != 0 && private(), "private game output unavailable");
        let route = Route {
            game,
            controllers: ControllerWatch::acquire()
                .map_err(|_| anyhow::anyhow!("controller access could not be verified"))?,
            endpoint: ChildPlaybackPin::acquire(worker)?,
            private: Box::new(private),
            lost: Cell::new(false),
        };
        route.check(game.into())?;
        Ok(Self {
            game: Some(Rc::new(route)),
            ..Self::default()
        })
    }
}

impl Route {
    /// Only at launch and capture boundaries. The provider must separately
    /// maintain private routing throughout play and while detached.
    pub(super) fn check_devices(&self, id: u64) -> Result<()> {
        self.check(id)?;
        if self.controllers.recheck().is_err() {
            self.lost.set(true);
            anyhow::bail!("controller access could not be verified");
        }
        Ok(())
    }

    pub(super) fn check(&self, id: u64) -> Result<()> {
        ensure!(id == u64::from(self.game), "different game");
        ensure!(!self.lost.replace(true), "game route retired");
        ensure!(self.controllers.unchanged(), "input devices changed");
        self.endpoint.recheck()?;
        ensure!((self.private)(), "private game output lost");
        ensure!(self.controllers.unchanged(), "input devices changed");
        self.lost.set(false);
        Ok(())
    }
}

pub(super) struct Playback {
    stream: Option<Stream>,
    route: Rc<Route>,
}

struct Stream {
    process: Identity,
    capture: Capture,
    encoder: Opus,
    format: Format,
    samples: Zeroizing<Vec<f32>>,
}

enum Capture {
    Opening(ProcessActivation),
    Running(Box<Loopback>, Instant),
}

impl Playback {
    pub(super) fn new(route: Rc<Route>) -> Result<Self> {
        route.check_devices(route.game.into())?;
        Ok(Self {
            stream: None,
            route,
        })
    }

    pub(super) fn recheck(&self) -> Result<()> {
        self.route.check(self.route.game.into())
    }

    pub(super) fn poll(&mut self, target: &BoundWindow, format: Format) -> Result<Option<Packet>> {
        self.recheck()?;
        target.recheck()?;
        if self.stream.is_none() {
            let process = target.audio_process()?;
            let directory = crate::stream::audio_encoder::ffmpeg_directory()?;
            let layout = format
                .layout()
                .map_err(|_| anyhow::anyhow!("invalid game audio format"))?;
            let encoder = Opus::new_layout_duration(&directory, &layout, format.packet_ms())?;
            self.recheck()?;
            target.recheck()?;
            self.stream = Some(Stream {
                process: process.identity,
                capture: Capture::Opening(ProcessActivation::new(process)?),
                encoder,
                format,
                samples: Zeroizing::new(Vec::with_capacity(format.frames() * 2)),
            });
        }
        let stream = self.stream.as_mut().expect("opened game stream");
        ensure!(stream.format == format, "game audio format changed");
        let packet = stream.read()?;
        target.recheck()?;
        self.recheck()?;
        Ok(packet)
    }
}

impl Stream {
    fn read(&mut self) -> Result<Option<Packet>> {
        if let Capture::Opening(activation) = &self.capture {
            let started = Instant::now();
            let Some(capture) = activation.poll(2)? else {
                return Ok(None);
            };
            self.capture = Capture::Running(Box::new(capture), started);
        }
        let Capture::Running(capture, oldest) = &mut self.capture else {
            anyhow::bail!("game audio unavailable")
        };
        ensure!(
            capture.process_identity() == Some(self.process),
            "game audio source changed"
        );
        let before = Instant::now();
        let ready = capture.read_into(self.format.frames(), &mut self.samples)?;
        if capture.take_trimmed() != 0 {
            self.samples.fill(0.);
            anyhow::bail!("game audio overrun");
        }
        // The oldest sample may be left over from an earlier read. Never
        // refresh its timestamp just because encoding has started now.
        let captured = *oldest;
        if capture.take_discarded() == 0 {
            *oldest = before;
        } else if ready {
            // A steady WASAPI stream may keep a partial packet buffered
            // indefinitely. Advance only by the frames we consumed.
            *oldest =
                (*oldest + Duration::from_millis(u64::from(self.format.packet_ms()))).min(before);
        }
        if !ready {
            return Ok(None);
        }
        if self.samples.len() != self.format.frames() * 2
            || !self.samples.iter().all(|v| v.is_finite())
        {
            self.samples.fill(0.);
            anyhow::bail!("invalid game samples");
        }
        let encoded = self.encoder.encode(&self.samples);
        self.samples.fill(0.);
        self.format
            .packet(captured, encoded?)
            .map(Some)
            .map_err(|_| anyhow::anyhow!("invalid or late game audio"))
    }
}
