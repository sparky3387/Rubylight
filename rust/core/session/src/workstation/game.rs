//! An isolated background game can use the Work worker's app launcher and
//! capture pipeline. A game request grants no Work attachment or workspace.
//! Only a host adapter with an independently authorized, exclusive session
//! may open the locally approved game. No path or command comes from a peer.

pub mod audio;
pub mod controllers;

use super::{
    Attachment,
    child::{ChildProvider, ChildWorker},
    presentation::{
        Receiver,
        bridge::{AccessUnit, ApprovalScope},
        feed::{Feed, TickState, WindowSource},
    },
    provider::{Coordinator, CoordinatorError, ProviderError, WorkstationProvider},
    supervisor::{Application, LaunchReply, LaunchRequest, SupervisedDesktop, VideoLauncher},
};
use crate::{
    nucleus::mode::Mode,
    session::{Role, Session, Transport},
    state::{LAUNCH_APPS, SECOND_SCREEN_SUFFIX, VIEW_STREAMS},
};
use butterpollo_media_policy::{clock_sync, packet::VideoPacketizer, pyrowave};
use std::{
    sync::{Arc, atomic::Ordering},
    time::Instant,
};
use zeroize::Zeroize;

type Host<L, W> = Coordinator<ChildProvider<SupervisedDesktop<L>, W>>;

/// The host resolves the library entry and the authenticated device first.
/// The numeric ID must also exist in the worker's pinned approval list.
pub struct Game {
    device: String,
    id: u32,
}

impl Game {
    pub fn select(mode: Mode, device: &str, id: u32) -> Option<Self> {
        (mode == Mode::Workstation && id != 0 && !device.trim().is_empty()).then(|| Self {
            device: device.into(),
            id,
        })
    }

    pub fn id(&self) -> u32 {
        self.id
    }

    fn check<P: WorkstationProvider>(
        &self,
        host: &Coordinator<P>,
        owner: &Attachment,
    ) -> Result<(), CoordinatorError> {
        if owner.device != self.device || !host.exclusive_game_owner(owner) {
            return Err(CoordinatorError::NotOwned);
        }
        Ok(())
    }

    /// Invoke only on a fresh game launch. A resume never starts a second
    /// instance. Keep the independent game authorization live across prepare
    /// and the worker's final check before allowing execution.
    pub fn launch<L: VideoLauncher, W: ChildWorker>(
        &self,
        host: &mut Host<L, W>,
        owner: &Attachment,
        allowed: impl Fn() -> bool,
    ) -> Result<(), CoordinatorError> {
        self.check(host, owner)?;
        let request = LaunchRequest::Prepare {
            application_id: self.id.into(),
            scope: ApprovalScope::new(owner.id, owner.presentation),
        };
        let LaunchReply::Prepared { ticket } = host.application_launch(owner, request, &allowed)?
        else {
            return Err(CoordinatorError::NotAuthenticated);
        };
        match host.application_launch(owner, LaunchRequest::Start { ticket }, allowed)? {
            LaunchReply::Started { .. } => Ok(()),
            _ => Err(CoordinatorError::NotAuthenticated),
        }
    }

    /// Initial presentation and reconnect select only the running game.
    /// No monitor, sibling window, input, clipboard or file channel is exposed.
    /// The caller applies the normal tunnel MTU cap and supplies a fresh
    /// negotiated session for each connection, including a resume.
    pub fn open<L: VideoLauncher, W: ChildWorker, F: Fn() -> bool + Send + Sync + 'static, P, A>(
        &self,
        host: &mut Host<L, W>,
        owner: &Attachment,
        session: &Arc<Session<P, A>>,
        packet_size: usize,
        allowed: F,
    ) -> Result<
        GameWindow<impl WindowSource<Encoded = AccessUnit> + use<L, W, F, P, A>, P, A>,
        CoordinatorError,
    > {
        self.check(host, owner)?;
        let launch = &session.launch;
        let client = &launch.client;
        if launch.transport != Transport::GameStream
            || launch.role != Role::Stream
            || launch.background != Some(true)
            || launch.nucleus.is_some()
            || launch.host_audio
            || launch.guest().is_some()
            || launch.is_guest_room()
            || launch.mic_only()
            || launch.app_id != self.id
            || client.uuid != self.device
            || client.is_webrtc()
            || client.uuid.ends_with(SECOND_SCREEN_SUFFIX)
            || !(client.allows(LAUNCH_APPS) || client.allows(VIEW_STREAMS))
            || session.stopping()
            || session.roams() != 0
            || !allowed()
        {
            return Err(CoordinatorError::NotAuthenticated);
        }
        let mut config = session.config.clone();
        if config.encryption & 2 == 0
            || !config.whole_frames
            || packet_size > config.packet_size
            || config.validate().is_err()
        {
            return Err(unavailable());
        }
        config.packet_size = packet_size;
        config.validate().map_err(|_| unavailable())?;
        if session.game_video_claimed.swap(true, Ordering::AcqRel) {
            return Err(CoordinatorError::NotOwned);
        }
        let app = Application {
            id: self.id.into(),
            reopen: None,
        };
        let selection = host.select_running_window(owner, app)?;
        let mut feed = host.open_window(owner, selection)?;
        feed.check_game_format(&config)
            .map_err(CoordinatorError::Provider)?;
        feed.bind_saved_application(app, allowed)
            .map_err(CoordinatorError::Provider)?;
        let receiver = feed.subscribe(host, owner)?;
        Ok(GameWindow {
            feed,
            receiver,
            audio: None,
            owner: owner.clone(),
            session: session.clone(),
            packetizer: VideoPacketizer {
                sequence: 0,
                iv_counter: 0,
                frame: 1,
                packet_size,
                fec_percent: 0,
                min_fec: config.min_fec,
                key: None,
            },
        })
    }
}

fn unavailable() -> CoordinatorError {
    CoordinatorError::Provider(ProviderError::Unavailable)
}

/// One background game, one ordinary GameStream video session. The socket
/// owner receives only encrypted packets after the worker and grant rechecks.
pub struct GameWindow<S: WindowSource, P = (), A = ()> {
    feed: Feed<S>,
    receiver: Receiver,
    audio: Option<audio::Sender>,
    owner: Attachment,
    session: Arc<Session<P, A>>,
    packetizer: VideoPacketizer,
}

impl<S: WindowSource<Encoded = AccessUnit>, P, A> GameWindow<S, P, A> {
    pub fn next_due(&self) -> Result<Instant, CoordinatorError> {
        self.feed.next_tick()
    }

    pub fn poll<H: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<H>,
        now: Instant,
        send: impl FnOnce(&[Vec<u8>]) -> bool,
    ) -> Result<bool, CoordinatorError> {
        let result = self.poll_live(host, now, send);
        self.finish_poll(result)
    }

    fn finish_poll(
        &mut self,
        result: Result<bool, CoordinatorError>,
    ) -> Result<bool, CoordinatorError> {
        let result = if self.session.stopping() || self.session.roams() != 0 {
            Err(CoordinatorError::NotOwned)
        } else {
            result
        };
        if result.is_err() {
            // Loss of the worker or its routes also stops the stream's
            // other tasks. Roaming only retires this sender on the old path.
            if matches!(
                result,
                Err(CoordinatorError::Provider(_) | CoordinatorError::Isolation(_))
            ) {
                self.session.stop();
            }
            self.audio = None;
            self.feed.retire();
        }
        result
    }

    fn poll_live<H: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<H>,
        now: Instant,
        send: impl FnOnce(&[Vec<u8>]) -> bool,
    ) -> Result<bool, CoordinatorError> {
        let session = &self.session;
        if session.stopping() || session.roams() != 0 || !host.exclusive_game_owner(&self.owner) {
            return Err(CoordinatorError::NotOwned);
        }
        if session.idr.swap(false, Ordering::AcqRel) {
            self.feed.request_keyframe();
        }
        if self.feed.tick(host, now, Default::default())?.state != TickState::Picture {
            return Ok(false);
        }
        let (unit, captured) = self
            .feed
            .game_picture()
            .map_err(CoordinatorError::Provider)?;
        let n = &session.config;
        let sender = &mut self.packetizer;
        let size = unit.bytes.len();
        sender.fec_percent = session.video_fec_percent(unit.idr, size);
        if sender.frame == u32::MAX
            || (!n.fec_gf16
                && size
                    > sender.fec_whole_payload_limit_for_header(pyrowave::frame_header_bytes(
                        n.capture_timing,
                    )))
        {
            return Err(unavailable());
        }
        let stamp = captured.saturating_duration_since(session.started);
        let timestamp = (stamp.as_micros() * 90 / 1000) as u32;
        let start = n
            .capture_timing
            .then(|| clock_sync::capture_timestamp_us(Some(session.started), captured));
        let options = session.frame_options(false, now).with_capture_start(start);
        sender.key = Some(session.launch.key);
        let batch = sender.encode_scheme_with_options(
            n.fec_scheme(),
            &unit.bytes,
            unit.idr,
            false,
            timestamp,
            0,
            options,
        );
        sender.key.zeroize();
        let packets = batch.map_err(|_| unavailable())?;
        self.feed.deliver(host, &mut self.receiver, |_, _, _| {
            !session.stopping() && session.roams() == 0 && send(&packets)
        })
    }
}
