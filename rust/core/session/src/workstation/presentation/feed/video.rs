//! One private video subscription per attachment. The coordinator holds the
//! sender keys so replacing a layout or revoking a member retires every track,
//! including windows no longer present in the new layout.

use super::super::bridge::AccessUnit;
use super::{
    Attachment, Coordinator, Feed, ProviderError, Receiver, Role, StreamFormat, WindowSource,
    WorkstationProvider, input,
};
use crate::workstation::{AttachmentId, Workstation};
use butterpollo_media_policy::{packet::VideoPacketizer, rtsp::Negotiated};
use rand::{RngCore as _, rngs::OsRng};
pub use rubylight_native_api::workspace::{Display, Orientation, Topology};
pub use rubylight_wire::work_video::{Error, Invitation, Request, Track};
use rubylight_wire::{
    work_bind,
    work_video::{Application, MAX_TRACKS, PACKET_SIZE, Stream},
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use zeroize::{Zeroize, Zeroizing};

/// Geometry and encoder parameters observed on the pinned worker. These
/// travel in the single Describe reply, never in an application selection.
#[derive(Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowFormat {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub scale_pct: u16,
    pub video_width: u32,
    pub video_height: u32,
    pub format: u32,
    pub colorspace: u8,
    pub hdr: bool,
    pub packing: u8,
    pub full_range: bool,
}

impl WindowFormat {
    pub fn from_negotiated(
        n: &Negotiated,
        (x, y): (i32, i32),
        (width, height): (u32, u32),
        dpi: u32,
    ) -> Result<Self, ProviderError> {
        n.validate().map_err(|_| ProviderError::Unavailable)?;
        // This receiver describes stock SDR and HDR10. Do not silently drop
        // dynamic metadata, alternate transfer functions or codec modes.
        if !n.whole_frames
            || !matches!(n.hdr_format, 0 | rubylight_protocol::hdr::PQ)
            || (!n.hdr && n.hdr_format != 0)
            || (n.hdr && n.sdr_10bit)
            || (n.yuv444 && n.chroma_packing != 0)
        {
            return Err(ProviderError::Unavailable);
        }
        let format = match (n.codec, n.ten_bit(), n.yuv444) {
            (0, false, false) => 1,
            (0, false, true) => 4,
            (1, false, false) => 0x100,
            (1, true, false) => 0x200,
            (1, false, true) => 0x400,
            (1, true, true) => 0x800,
            (2, false, false) => 0x1000,
            (2, true, false) => 0x2000,
            _ => return Err(ProviderError::Unavailable),
        };
        let desc = Self {
            x,
            y,
            width,
            height,
            scale_pct: u16::try_from((u64::from(dpi) * 100 + 48) / 96)
                .map_err(|_| ProviderError::Unavailable)?,
            video_width: n.width,
            video_height: n.height,
            format,
            colorspace: n.color_matrix(),
            hdr: n.hdr,
            packing: n.chroma_packing,
            full_range: n.full_range(),
        };
        desc.validate()?;
        Ok(desc)
    }
    fn track(self, (window, incarnation): (u64, u64), base: u64) -> Track {
        Track {
            window,
            incarnation,
            base,
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
            scale_pct: self.scale_pct,
            video_width: self.video_width,
            video_height: self.video_height,
            format: self.format,
            colorspace: self.colorspace,
            hdr: self.hdr,
            packing: self.packing,
            full_range: self.full_range,
        }
    }
    fn validate(self) -> Result<(), ProviderError> {
        self.track((1, 1), 0)
            .validate()
            .map_err(|_| ProviderError::Unavailable)
    }
}

impl StreamFormat {
    pub fn with_window(mut self, window: WindowFormat) -> Result<Self, ProviderError> {
        window.validate()?;
        if self.window.is_some()
            || self.full_chroma()
                != (window.packing != 0 || matches!(window.format, 4 | 0x400 | 0x800))
        {
            return Err(ProviderError::Unavailable);
        }
        self.window = Some(window);
        Ok(self)
    }
    pub fn window(self) -> Option<WindowFormat> {
        self.window
    }
}

struct Route {
    member: Attachment,
    connection: Option<Weak<()>>,
    revision: u64,
    streams: Vec<Stream>,
    // Empty for ordinary subscriptions, which allow independent windows.
    workspace_sources: Vec<(u64, Weak<AtomicBool>)>,
    // Only paired viewers may renew these exact pins on their original TLS
    // connection. Weak references never keep an old capture alive.
    viewer_sources: Vec<Weak<AtomicBool>>,
}

impl Route {
    fn invalidate_layout(&mut self) {
        self.streams.clear();
        self.workspace_sources.clear();
        self.viewer_sources.clear();
    }

    /// An independent window may have closed after the publisher left.
    /// A keyframe renewal must include all remaining original pins in
    /// order, and cannot add or substitute a new source.
    fn matches_viewer_sources<S: WindowSource>(&self, feeds: &[&mut Feed<S>]) -> bool {
        self.streams.len() == self.viewer_sources.len()
            && self
                .viewer_sources
                .iter()
                .filter(|pin| {
                    pin.upgrade()
                        .is_some_and(|live| live.load(Ordering::Acquire))
                })
                .map(Weak::as_ptr)
                .eq(feeds.iter().map(|feed| Arc::as_ptr(&feed.surface.active)))
    }
}

/// Saved placements describe a single arrangement. A retired worker makes
/// every key in the group stale, even if a sibling already encoded a picture.
/// Preserve the revision floor until a newer subscription replaces it.
pub(super) fn retire_incomplete<P: WorkstationProvider>(
    host: &mut Coordinator<P>,
    member: AttachmentId,
) {
    if let Some(route) = host.video.0.get_mut(&member)
        && route.workspace_sources.iter().any(|(_, source)| {
            source
                .upgrade()
                .is_none_or(|active| !active.load(Ordering::Acquire))
        })
    {
        route.invalidate_layout();
        // This path already rejects the frame. An unconfirmed release
        // additionally blocks the provider and all of its remaining routes.
        let _ = host.release_window_input();
    }
}

#[derive(Default)]
pub(in crate::workstation) struct Routes(BTreeMap<AttachmentId, Route>);

impl Routes {
    pub(in crate::workstation) fn viewer_on(&self, id: &Weak<()>) -> Option<&Attachment> {
        self.0
            .values()
            .find(|route| {
                route.member.role == Role::Viewer
                    && route
                        .connection
                        .as_ref()
                        .is_some_and(|active| active.ptr_eq(id))
            })
            .map(|route| &route.member)
    }

    pub(in crate::workstation) fn lost_viewer(&self) -> Option<Weak<()>> {
        self.0.values().find_map(|route| {
            route
                .connection
                .as_ref()
                .filter(|id| route.member.role == Role::Viewer && id.strong_count() == 0)
                .cloned()
        })
    }

    /// Only the owner can have a saved layout. Retire its complete set of
    /// keys synchronously, even if nobody polls the withdrawn feed again.
    pub(in crate::workstation) fn withdraw_application(&mut self, application: u64) -> bool {
        let mut retired = false;
        for route in self.0.values_mut() {
            if route
                .workspace_sources
                .iter()
                .any(|(id, _)| *id == application)
            {
                route.invalidate_layout();
                retired = true;
            }
        }
        retired
    }

    pub(in crate::workstation) fn has_track(&self, member: &Attachment, track: (u64, u64)) -> bool {
        self.0.get(&member.id).is_some_and(|route| {
            route.member == *member
                && route
                    .connection
                    .as_ref()
                    .is_none_or(|conn| conn.strong_count() > 0)
                && route
                    .streams
                    .iter()
                    .any(|s| (s.track.window, s.track.incarnation) == track)
        })
    }

    pub(in crate::workstation) fn reconcile(&mut self, live: Option<&Workstation>) {
        self.0
            .retain(|_, r| live.is_some_and(|ws| ws.validate_attachment(&r.member).is_ok()));
    }
}

/// Maximum number of reusable outer packet batch shells retained per [`Sender`].
const MAX_POOLED_BATCHES: usize = 4;
/// Maximum number of reusable encrypted datagram buffers retained per [`Sender`].
const MAX_POOLED_PACKETS: usize = 1024;
/// Upper bound on pooled outer batch capacity so an anomalous spike is not pinned forever.
const MAX_POOLED_BATCH_CAPACITY: usize = 2048;
/// Upper bound on pooled single-packet buffer capacity.
const MAX_POOLED_PACKET_CAPACITY: usize = 4096;

#[derive(Default)]
struct SparePool {
    batches: Vec<Vec<Vec<u8>>>,
    packets: Vec<Vec<u8>>,
}

impl SparePool {
    fn take_batch(&mut self, min_packets: usize) -> Vec<Vec<u8>> {
        let mut batch = self.batches.pop().unwrap_or_default();
        batch.clear();
        batch.reserve(min_packets);
        batch
    }

    fn take_packets_into(&mut self, dst: &mut Vec<Vec<u8>>, target: usize) {
        while dst.len() < target {
            let Some(buf) = self.packets.pop() else {
                break;
            };
            dst.push(buf);
        }
    }

    fn reclaim_packets(&mut self, packets: impl Iterator<Item = Vec<u8>>) {
        for mut packet in packets {
            let cap = packet.capacity();
            if self.packets.len() < MAX_POOLED_PACKETS
                && cap > 0
                && cap <= MAX_POOLED_PACKET_CAPACITY
            {
                packet.clear();
                self.packets.push(packet);
            }
        }
    }

    fn reclaim_batch(&mut self, mut batch: Vec<Vec<u8>>) {
        self.reclaim_packets(batch.drain(..));
        let cap = batch.capacity();
        if self.batches.len() < MAX_POOLED_BATCHES && cap > 0 && cap <= MAX_POOLED_BATCH_CAPACITY {
            self.batches.push(batch);
        }
    }
}

/// Owned batch of sealed video packets leased from a [`Sender`]'s bounded
/// packet pool.
///
/// Moving a [`PacketLease`] out of [`Feed::deliver_video_leased_unlocked`] lets
/// transport code write every packet strictly outside the coordinator lock with
/// zero packet copies. Dropping the lease returns both the outer `Vec` and its
/// inner `Vec<u8>` buffers to the originating bounded pool (or frees them if
/// the sender has already been dropped or the pool is at capacity).
pub struct PacketLease {
    packets: Vec<Vec<u8>>,
    pool: Weak<Mutex<SparePool>>,
}

impl PacketLease {
    pub fn as_slice(&self) -> &[Vec<u8>] {
        &self.packets
    }

    pub fn len(&self) -> usize {
        self.packets.len()
    }

    pub fn is_empty(&self) -> bool {
        self.packets.is_empty()
    }
}

impl From<Vec<Vec<u8>>> for PacketLease {
    fn from(packets: Vec<Vec<u8>>) -> Self {
        Self {
            packets,
            pool: Weak::new(),
        }
    }
}

impl std::ops::Deref for PacketLease {
    type Target = [Vec<u8>];

    fn deref(&self) -> &Self::Target {
        &self.packets
    }
}

impl AsRef<[Vec<u8>]> for PacketLease {
    fn as_ref(&self) -> &[Vec<u8>] {
        &self.packets
    }
}

impl std::fmt::Debug for PacketLease {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PacketLease")
            .field("packets", &self.packets.len())
            .finish()
    }
}

impl Drop for PacketLease {
    fn drop(&mut self) {
        let packets = std::mem::take(&mut self.packets);
        if packets.is_empty() && packets.capacity() == 0 {
            return;
        }
        if let Some(pool) = self.pool.upgrade() {
            let mut guard = pool.lock().unwrap_or_else(PoisonError::into_inner);
            guard.reclaim_batch(packets);
        }
    }
}

struct ScratchReclaim<'a> {
    scratch: &'a mut Vec<Vec<u8>>,
    spare: &'a Arc<Mutex<SparePool>>,
}

impl Drop for ScratchReclaim<'_> {
    fn drop(&mut self) {
        if !self.scratch.is_empty() {
            let mut guard = self.spare.lock().unwrap_or_else(PoisonError::into_inner);
            guard.reclaim_packets(self.scratch.drain(..));
        }
    }
}

/// Reusable packet buffers owned by a [`Sender`] so steady-state Workstation
/// video delivery allocates neither the outer `Vec` nor per-datagram `Vec<u8>`s
/// and hands out zero-copy [`PacketLease`]s for out-of-lock socket writes.
#[derive(Default)]
struct PacketPool {
    /// Working single-block buffer filled by `VideoPacketizer::conventional_blocks`.
    scratch: Vec<Vec<u8>>,
    /// Bounded pool of spare outer batches and inner packet buffers returned
    /// when leased [`PacketLease`]s drop.
    spare: Arc<Mutex<SparePool>>,
}

impl PacketPool {
    /// Seals `payload` into a leased [`PacketLease`], matching
    /// `VideoPacketizer::encode(payload, idr, timestamp, 0)` byte-for-byte.
    fn seal(
        &mut self,
        packetizer: &mut VideoPacketizer,
        payload: &[u8],
        idr: bool,
        timestamp: u32,
    ) -> Result<PacketLease, Error> {
        let (total, mut next) = packetizer
            .conventional_blocks(payload, idr, false, timestamp, 0)
            .map_err(|_| Error::Unavailable)?;
        let batch = {
            let mut guard = self.spare.lock().unwrap_or_else(PoisonError::into_inner);
            let batch = guard.take_batch(total);
            guard.take_packets_into(&mut self.scratch, total);
            batch
        };
        let mut lease = PacketLease {
            packets: batch,
            pool: Arc::downgrade(&self.spare),
        };
        let reclaim = ScratchReclaim {
            scratch: &mut self.scratch,
            spare: &self.spare,
        };
        loop {
            let filled = next(reclaim.scratch).map_err(|_| Error::Unavailable)?;
            if filled == 0 {
                break;
            }
            lease.packets.extend(reclaim.scratch.drain(..filled));
        }
        Ok(lease)
    }
}

/// A packet cursor without independent key material. Resolving a track
/// requires both the original feed and the current coordinator subscription.
pub struct Sender {
    receiver: Receiver,
    index: usize,
    packetizer: VideoPacketizer,
    pool: PacketPool,
}

impl Sender {
    pub fn window_key(&self) -> (u64, u64) {
        self.receiver.window_key()
    }

    fn stream<'a, P: WorkstationProvider>(
        &self,
        host: &'a mut Coordinator<P>,
    ) -> Result<&'a Stream, Error> {
        stream_for_route(
            host,
            self.receiver.attachment.id,
            &self.receiver.attachment,
            self.index,
            self.window_key(),
        )
        .map(|(_, stream)| stream)
    }

    pub fn bind_input<P, S>(
        &mut self,
        host: &mut Coordinator<P>,
        feed: &mut Feed<S>,
        request: input::Request,
    ) -> Result<(input::Link, input::Invitation), input::Error>
    where
        P: WorkstationProvider,
        S: WindowSource<Encoded = AccessUnit>,
    {
        self.stream(host).map_err(|_| input::Error::Stale)?;
        feed.bind_input(host, &mut self.receiver, request)
    }

    /// The caller resolves the track from the authenticated stream. A wire
    /// request cannot choose a different receiver even in the same workspace.
    pub fn bind_input_tls<P, S>(
        &mut self,
        host: &mut Coordinator<P>,
        feed: &mut Feed<S>,
        tls: &mut work_bind::Server,
        record: &[u8],
        send: impl FnOnce(&work_bind::Response) -> bool,
    ) -> Result<input::Link, input::Error>
    where
        P: WorkstationProvider,
        S: WindowSource<Encoded = AccessUnit>,
    {
        self.stream(host).map_err(|_| input::Error::Stale)?;
        feed.bind_input_tls(host, &mut self.receiver, tls, record, send)
    }

    pub(in crate::workstation) fn bind_input_verified<P, S>(
        &mut self,
        host: &mut Coordinator<P>,
        feed: &mut Feed<S>,
        connection_id: Weak<()>,
        binding: work_bind::Verified<'_>,
        send: impl FnOnce(&work_bind::Response) -> bool,
    ) -> Result<input::Link, input::Error>
    where
        P: WorkstationProvider,
        S: WindowSource<Encoded = AccessUnit>,
    {
        self.stream(host).map_err(|_| input::Error::Stale)?;
        feed.bind_input_verified(host, &mut self.receiver, connection_id, binding, send)
    }

    pub fn dispatch_input<P, S>(
        &self,
        host: &mut Coordinator<P>,
        feed: &mut Feed<S>,
        link: input::Link,
        packet: &[u8],
    ) -> Result<input::Outcome, input::Error>
    where
        P: WorkstationProvider,
        S: WindowSource<Encoded = AccessUnit>,
    {
        self.stream(host).map_err(|_| input::Error::Stale)?;
        feed.dispatch_input(host, &self.receiver, link, packet)
    }
}

/// The host supplies the exact approved feeds in layout order. A caller
/// cannot request a window handle, pick a codec or supply a stream key.
pub fn subscribe<P, S>(
    host: &mut Coordinator<P>,
    member: &Attachment,
    request: Request,
    feeds: &mut [&mut Feed<S>],
) -> Result<(Vec<Sender>, Invitation), Error>
where
    P: WorkstationProvider,
    S: WindowSource<Encoded = AccessUnit>,
{
    subscribe_local(host, member, request, feeds, false)
}

/// Request the saved application identities together with the window tracks.
/// Only the controller that opened these feeds may receive the references.
/// Regular subscriptions, including all viewers, never carry them.
pub fn subscribe_workspace<P, S>(
    host: &mut Coordinator<P>,
    member: &Attachment,
    request: Request,
    feeds: &mut [&mut Feed<S>],
) -> Result<(Vec<Sender>, Invitation), Error>
where
    P: WorkstationProvider,
    S: WindowSource<Encoded = AccessUnit>,
{
    subscribe_local(host, member, request, feeds, true)
}

fn subscribe_local<P, S>(
    host: &mut Coordinator<P>,
    member: &Attachment,
    request: Request,
    feeds: &mut [&mut Feed<S>],
    workspace: bool,
) -> Result<(Vec<Sender>, Invitation), Error>
where
    P: WorkstationProvider,
    S: WindowSource<Encoded = AccessUnit>,
{
    subscribe_inner(
        host,
        member,
        request,
        feeds,
        workspace,
        None,
        |id, tracks, apps, topology| {
            let mut secret = Zeroizing::new([0; 32]);
            OsRng
                .try_fill_bytes(secret.as_mut())
                .map_err(|_| Error::Unavailable)?;
            let token = member.workspace_token();
            match topology {
                Some(displays) => Invitation::issue_with_topology(
                    &mut secret,
                    id,
                    &token,
                    member.generation,
                    request,
                    tracks,
                    apps,
                    displays,
                ),
                None => {
                    Invitation::issue(&mut secret, id, &token, member.generation, request, tracks)
                }
            }
        },
    )
}

/// Accept a video request on a paired attachment. Only host-selected feeds
/// are eligible. On a failed reply retire every key without rolling back
/// the revision floor or reviving the predecessor’s input path.
pub fn subscribe_tls<P, S>(
    host: &mut Coordinator<P>,
    member: &Attachment,
    tls: &mut work_bind::Server,
    record: &[u8],
    feeds: &mut [&mut Feed<S>],
    send: impl FnOnce(&[u8]) -> bool,
) -> Result<Vec<Sender>, Error>
where
    P: WorkstationProvider,
    S: WindowSource<Encoded = AccessUnit>,
{
    subscribe_tls_unlocked(host, member, tls, record, feeds, send)
}

/// Accept a video request while releasing the coordinator mutex across
/// blocking `WindowSource` checks (`workspace_displays`, `recheck`) and the
/// socket reply write (`send`). Revalidates grants, isolation, attachments,
/// and route revision monotonicity on every lock reentry.
pub fn subscribe_tls_unlocked<P, S, L>(
    mut lock: L,
    member: &Attachment,
    tls: &mut work_bind::Server,
    record: &[u8],
    feeds: &mut [&mut Feed<S>],
    send: impl FnOnce(&[u8]) -> bool,
) -> Result<Vec<Sender>, Error>
where
    P: WorkstationProvider,
    S: WindowSource<Encoded = AccessUnit>,
    L: super::CoordinatorLock<P>,
{
    let id = tls.connection_id();
    let binding = tls.receive(&member.workspace_token(), member.generation, record)?;
    let work_bind::Request::Video { request, workspace } = binding.request() else {
        return Err(Error::Invalid);
    };
    if request.viewer != (member.role == Role::Viewer) {
        return Err(Error::Denied);
    }
    let (senders, _) = subscribe_inner_unlocked(
        &mut lock,
        member,
        request,
        feeds,
        workspace,
        Some(id),
        |stream, tracks, apps, displays| {
            binding
                .video(stream, tracks, apps, displays)
                .map_err(Into::into)
        },
        |reply| send(reply),
    )?;
    Ok(senders)
}

fn check_subscription_route<P: WorkstationProvider>(
    host: &Coordinator<P>,
    member: AttachmentId,
    revision: u64,
    connection: Option<&Weak<()>>,
) -> Result<(), Error> {
    if let Some(current) = host.video.0.get(&member) {
        if current.revision >= revision {
            return Err(Error::Stale);
        }
        if let Some(active) = &current.connection
            && !connection.is_some_and(|id| id.ptr_eq(active))
        {
            return Err(Error::Conflict);
        }
    }
    Ok(())
}

fn subscribe_inner<P, S, T>(
    mut host: &mut Coordinator<P>,
    member: &Attachment,
    request: Request,
    feeds: &mut [&mut Feed<S>],
    workspace: bool,
    connection: Option<Weak<()>>,
    issue: impl FnOnce(
        [u8; 16],
        &[Track],
        &[Application],
        Option<&Topology>,
    ) -> Result<(Vec<Stream>, T), Error>,
) -> Result<(Vec<Sender>, T), Error>
where
    P: WorkstationProvider,
    S: WindowSource<Encoded = AccessUnit>,
{
    subscribe_inner_unlocked(
        &mut host,
        member,
        request,
        feeds,
        workspace,
        connection,
        issue,
        |_| true,
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn subscribe_inner_unlocked<P, S, L, T>(
    lock: &mut L,
    member: &Attachment,
    request: Request,
    feeds: &mut [&mut Feed<S>],
    workspace: bool,
    connection: Option<Weak<()>>,
    issue: impl FnOnce(
        [u8; 16],
        &[Track],
        &[Application],
        Option<&Topology>,
    ) -> Result<(Vec<Stream>, T), Error>,
    send: impl FnOnce(&T) -> bool,
) -> Result<(Vec<Sender>, T), Error>
where
    P: WorkstationProvider,
    S: WindowSource<Encoded = AccessUnit>,
    L: super::CoordinatorLock<P>,
{
    request.validate()?;
    if request.viewer != (member.role == Role::Viewer) || (workspace && request.viewer) {
        return Err(Error::Denied);
    }
    if feeds.is_empty() || feeds.len() > MAX_TRACKS {
        return Err(Error::Invalid);
    }
    let mut apps = Vec::new();
    for (i, feed) in feeds.iter().enumerate() {
        if workspace {
            let app = feed.saved_application.ok_or(Error::Denied)?;
            if &feed.surface.publisher != member {
                return Err(Error::Denied);
            }
            if feeds[..i]
                .iter()
                .any(|other| other.saved_application.is_some_and(|a| a.id == app.id))
            {
                return Err(Error::Conflict);
            }
            apps.push(rubylight_wire::work_video::Application {
                id: app.id,
                reopen: app.reopen,
            });
        }
        if feeds[..i]
            .iter()
            .any(|other| Arc::ptr_eq(&feed.surface.active, &other.surface.active))
        {
            return Err(Error::Conflict);
        }
    }
    let mut formats = Vec::with_capacity(feeds.len());
    for feed in feeds.iter() {
        let format = feed
            .pacing
            .as_ref()
            .and_then(|p| p.format.window())
            .ok_or(Error::Unavailable)?;
        formats.push(format);
    }

    let (tracks, senders) = {
        let mut host = lock.lock().map_err(|_| Error::Unavailable)?;
        if member.role == Role::Control
            && let Some(id) = connection.clone()
        {
            host.pin_controller(member, id)?;
        }
        check_subscription_route(&host, member.id, request.revision, connection.as_ref())?;
        let renewing_viewer = member.role == Role::Viewer
            && host.video.0.get(&member.id).is_some_and(|route| {
                route.member == *member
                    && route.connection.as_ref().is_some_and(|pinned| {
                        pinned.strong_count() > 0
                            && connection.as_ref().is_some_and(|id| pinned.ptr_eq(id))
                    })
                    && route.matches_viewer_sources(feeds)
            });
        let mut tracks = Vec::with_capacity(feeds.len());
        let mut senders = Vec::with_capacity(feeds.len());
        for (index, (feed, format)) in feeds.iter_mut().zip(&formats).enumerate() {
            let receiver = feed
                .subscribe_inner(&mut host, member, renewing_viewer)
                .map_err(|_| Error::Denied)?;
            tracks.push(format.track(receiver.window_key(), receiver.floor));
            senders.push(Sender {
                receiver,
                index,
                packetizer: VideoPacketizer {
                    sequence: 0,
                    iv_counter: 0,
                    frame: 1,
                    packet_size: PACKET_SIZE,
                    fec_percent: 0,
                    min_fec: 0,
                    key: None,
                },
                pool: PacketPool::default(),
            });
        }
        (tracks, senders)
    };

    // Observe workspace displays, generate keys, seal the reply, and recheck
    // each window source without holding the coordinator mutex.
    let mut topology: Option<Topology> = None;
    if workspace {
        for (feed, format) in feeds.iter_mut().zip(&formats) {
            let Ok(observed) = feed
                .source
                .as_mut()
                .ok_or(Error::Stale)?
                .workspace_displays()
            else {
                feed.retire_locked(lock);
                return Err(Error::Unavailable);
            };
            if topology.as_ref().is_some_and(|first| first != &observed) {
                return Err(Error::Conflict);
            }
            observed
                .placement_display(
                    format.x,
                    format.y,
                    format.width,
                    format.height,
                    format.scale_pct,
                )
                .ok_or(Error::Unavailable)?;
            topology.get_or_insert(observed);
        }
    }
    let mut id = [0; 16];
    OsRng
        .try_fill_bytes(&mut id)
        .map_err(|_| Error::Unavailable)?;
    let (streams, invitation) = issue(id, &tracks, &apps, topology.as_ref())?;
    for feed in feeds.iter_mut() {
        if feed.source.as_mut().ok_or(Error::Stale)?.recheck().is_err() {
            feed.retire_locked(lock);
            return Err(Error::Unavailable);
        }
    }

    {
        let mut host = lock.lock().map_err(|_| Error::Unavailable)?;
        check_subscription_route(&host, member.id, request.revision, connection.as_ref())?;
        for feed in feeds.iter_mut() {
            feed.check_approval(&mut host).map_err(|_| Error::Denied)?;
        }
        host.recheck_isolation().map_err(|_| Error::Unavailable)?;
        host.check_live_grant().map_err(|_| Error::Denied)?;
        host.workstation()
            .ok_or(Error::Stale)?
            .validate_attachment(member)
            .map_err(|_| Error::Denied)?;
        if member.role == Role::Control && host.window_input.is_some() {
            host.release_window_input()
                .map_err(|_| Error::Unavailable)?;
            // The worker call may have waited while the owner was revoked.
            host.recheck_isolation().map_err(|_| Error::Unavailable)?;
            host.check_live_grant().map_err(|_| Error::Denied)?;
            host.workstation()
                .ok_or(Error::Stale)?
                .validate_attachment(member)
                .map_err(|_| Error::Denied)?;
            check_subscription_route(&host, member.id, request.revision, connection.as_ref())?;
        }
        host.video.0.insert(
            member.id,
            Route {
                member: member.clone(),
                connection,
                revision: request.revision,
                streams,
                viewer_sources: if member.role == Role::Viewer {
                    feeds
                        .iter()
                        .map(|feed| Arc::downgrade(&feed.surface.active))
                        .collect()
                } else {
                    Vec::new()
                },
                workspace_sources: feeds
                    .iter()
                    .zip(&apps)
                    .map(|(feed, app)| (app.id, Arc::downgrade(&feed.surface.active)))
                    .collect(),
            },
        );
    }

    // Write the sealed reply without holding the coordinator mutex; on failure,
    // retire this route's keys while preserving the revision floor.
    if !send(&invitation) {
        if let Ok(mut host) = lock.lock()
            && let Some(route) = host.video.0.get_mut(&member.id)
            && route.revision == request.revision
        {
            route.invalidate_layout();
        }
        return Err(Error::Unavailable);
    }
    Ok((senders, invitation))
}

impl<S: WindowSource<Encoded = AccessUnit>> Feed<S> {
    /// The app window supplies its own bounds and display scale. The encoder
    /// output must agree with the session announced to the gaming client.
    pub(in crate::workstation) fn check_game_format(
        &self,
        n: &Negotiated,
    ) -> Result<(), ProviderError> {
        let format = self
            .pacing
            .as_ref()
            .ok_or(ProviderError::Unavailable)?
            .format;
        let window = format.window().ok_or(ProviderError::Unavailable)?;
        let mut expected = WindowFormat::from_negotiated(
            n,
            (window.x, window.y),
            (window.width, window.height),
            96,
        )?;
        expected.scale_pct = window.scale_pct;
        if window != expected
            || format.rate_millihz() != n.fps_millihz()
            || format.bitrate_kbps() != n.bitrate_kbps
        {
            return Err(ProviderError::Unavailable);
        }
        Ok(())
    }

    /// Keep the encoded bytes inside the feed until the final delivery check.
    pub(in crate::workstation) fn game_picture(
        &self,
    ) -> Result<(&AccessUnit, std::time::Instant), ProviderError> {
        let picture = self.ready.as_ref().ok_or(ProviderError::Unavailable)?;
        if picture.payload.idr != picture.independent || picture.payload.bytes.is_empty() {
            return Err(ProviderError::Unavailable);
        }
        Ok((&picture.payload, self.after))
    }

    /// Seal before the last grant, worker, presentation and approval checks.
    /// Only enqueue the batch through this member's revocable transport. A
    /// rejected batch breaks the input run and requires a fresh keyframe.
    pub fn deliver_video<P: WorkstationProvider>(
        &mut self,
        host: &mut Coordinator<P>,
        sender: &mut Sender,
        timestamp: u32,
        emit: impl FnOnce(&Attachment, (u64, u64), &[Vec<u8>]) -> bool,
    ) -> Result<bool, Error> {
        self.deliver_video_unlocked(host, sender, timestamp, emit)
    }

    /// Seal and deliver packets while releasing the coordinator lock across
    /// packetization and the blocking `WindowSource::recheck()` call, then
    /// revalidating the exact route, key, and attachment authority on reentry.
    pub fn deliver_video_unlocked<P: WorkstationProvider, L: super::CoordinatorLock<P>>(
        &mut self,
        lock: L,
        sender: &mut Sender,
        timestamp: u32,
        emit: impl FnOnce(&Attachment, (u64, u64), &[Vec<u8>]) -> bool,
    ) -> Result<bool, Error> {
        // Hold the lease until `deliver_video_leased_unlocked` releases the
        // coordinator lock so pool reclamation never locks `SparePool` under it.
        let mut reclaim_after_lock = None;
        let result =
            self.deliver_video_leased_unlocked(lock, sender, timestamp, |member, key, lease| {
                let sent = emit(member, key, lease.as_slice());
                reclaim_after_lock = Some(lease);
                sent
            });
        drop(reclaim_after_lock);
        result
    }

    /// Seal and hand ownership of a pooled [`PacketLease`] to `emit` without
    /// copying packet bytes, releasing the coordinator lock across packetization
    /// and `WindowSource::recheck()` and revalidating the exact route, key, and
    /// attachment authority on reentry. Callers may move the [`PacketLease`] out
    /// of `emit` and write packets to the socket strictly outside the
    /// coordinator lock; dropping the lease automatically returns its buffers to
    /// the sender's bounded pool on success, rejection, cancellation, or error.
    pub fn deliver_video_leased_unlocked<P: WorkstationProvider, L: super::CoordinatorLock<P>>(
        &mut self,
        mut lock: L,
        sender: &mut Sender,
        timestamp: u32,
        emit: impl FnOnce(&Attachment, (u64, u64), PacketLease) -> bool,
    ) -> Result<bool, Error> {
        let key = sender.window_key();
        let attachment_id = sender.receiver.attachment.id;
        let attachment_role = sender.receiver.attachment.role;
        let attachment_path = sender.receiver.attachment.path;
        let attachment_presentation = sender.receiver.attachment.presentation;
        let attachment_generation = sender.receiver.attachment.generation;
        let attachment_input_generation = sender.receiver.attachment.input_generation;
        let index = sender.index;
        let (route_revision, stream_base, stream_key, lease) = {
            let picture = self.ready.as_ref().ok_or(Error::Stale)?;
            let seq = picture.capture.sequence;
            if !Weak::ptr_eq(&sender.receiver.source, &picture.capture.source)
                || seq <= sender.receiver.floor
            {
                return Err(Error::Stale);
            }
            let (route_revision, number, stream_base, stream_key) = {
                let mut host = lock.lock().map_err(|_| Error::Unavailable)?;
                let (revision, stream) = stream_for_route(
                    &mut host,
                    attachment_id,
                    &sender.receiver.attachment,
                    index,
                    key,
                )?;
                let number = seq
                    .checked_sub(stream.track.base)
                    .filter(|n| (1..=0x7fff_ffff).contains(n))
                    .ok_or(Error::Stale)?;
                (
                    revision,
                    number,
                    stream.track.base,
                    Zeroizing::new(*stream.key),
                )
            };
            let unit = &picture.payload;
            let size = unit.bytes.len();
            if unit.idr != picture.independent
                || size == 0
                || size > sender.packetizer.fec_whole_payload_limit()
            {
                sender.receiver.input = None;
                sender.receiver.needs_keyframe = true;
                self.request_keyframe();
                return Err(Error::Invalid);
            }
            sender.packetizer.frame = number as u32;
            sender.packetizer.key = Some(*stream_key);
            let sealed = sender
                .pool
                .seal(&mut sender.packetizer, &unit.bytes, unit.idr, timestamp);
            sender.packetizer.key.zeroize();
            let lease = sealed?;
            (route_revision, stream_base, stream_key, lease)
        };
        let mut lease = Some(lease);
        let result = self
            .deliver_unlocked_with(
                &mut lock,
                &mut sender.receiver,
                |host| {
                    // Revalidate the exact route without cloning `Attachment` (`device: String`):
                    // full equality (`&r.member == &sender.receiver.attachment`) was verified above
                    // and `route.revision` increases strictly on every route replacement.
                    host.reap_connections().map_err(|_| super::stale())?;
                    retire_incomplete(host, attachment_id);
                    let route = host
                        .video
                        .0
                        .get(&attachment_id)
                        .filter(|r| {
                            r.revision == route_revision
                                && r.member.id == attachment_id
                                && r.member.role == attachment_role
                                && r.member.path == attachment_path
                                && r.member.presentation == attachment_presentation
                                && r.member.generation == attachment_generation
                                && r.member.input_generation == attachment_input_generation
                                && r.member.viewer_current()
                        })
                        .ok_or_else(super::stale)?;
                    let stream = route
                        .streams
                        .get(index)
                        .filter(|s| (s.track.window, s.track.incarnation) == key)
                        .ok_or_else(super::stale)?;
                    if stream.track.base != stream_base || *stream.key != *stream_key {
                        return Err(super::stale());
                    }
                    Ok(())
                },
                |member, _, _| {
                    let packets = lease.take().expect("single delivery callback");
                    emit(member, key, packets)
                },
            )
            .map_err(|_| Error::Denied);
        // Any undelivered lease (non-IDR skip or failed validation) drops here,
        // strictly after `deliver_unlocked_with` has released `CoordinatorLock`.
        drop(lease);
        result
    }
}

fn stream_for_route<'a, P: WorkstationProvider>(
    host: &'a mut Coordinator<P>,
    attachment_id: AttachmentId,
    expected_member: &Attachment,
    index: usize,
    window_key: (u64, u64),
) -> Result<(u64, &'a Stream), Error> {
    host.reap_connections().map_err(|_| Error::Stale)?;
    retire_incomplete(host, attachment_id);
    let route = host
        .video
        .0
        .get(&attachment_id)
        .filter(|r| &r.member == expected_member)
        .ok_or(Error::Stale)?;
    let stream = route
        .streams
        .get(index)
        .filter(|s| (s.track.window, s.track.incarnation) == window_key)
        .ok_or(Error::Stale)?;
    Ok((route.revision, stream))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn window(n: &Negotiated) -> Result<WindowFormat, ProviderError> {
        WindowFormat::from_negotiated(n, (-1920, 44), (1250, 730), 144)
    }
    #[test]
    fn only_valid_negotiated_formats_are_forwarded_to_nightjar() {
        for (codec, ten, native, expected) in [
            (0, false, false, 1),
            (0, false, true, 4),
            (1, false, false, 0x100),
            (1, true, false, 0x200),
            (1, false, true, 0x400),
            (1, true, true, 0x800),
            (2, false, false, 0x1000),
            (2, true, false, 0x2000),
        ] {
            let n = Negotiated {
                whole_frames: true,
                codec,
                sdr_10bit: ten,
                yuv444: native,
                ..Default::default()
            };
            let w = window(&n).unwrap();
            assert_eq!(w.format, expected);
            assert_eq!(
                (w.x, w.y, w.width, w.height, w.scale_pct),
                (-1920, 44, 1250, 730, 150)
            );
            assert_eq!((w.video_width, w.video_height), (n.width, n.height));
            let stream = StreamFormat::new(60_000, 6000, native)
                .unwrap()
                .with_window(w)
                .unwrap();
            assert!(stream.window() == Some(w));
            assert!(stream.with_window(w).is_err());
            assert!(
                StreamFormat::new(60_000, 6000, !native)
                    .unwrap()
                    .with_window(w)
                    .is_err()
            );
        }
    }

    #[test]
    fn inconsistent_worker_formats_and_unsupported_transfers_are_refused() {
        let n = Negotiated {
            whole_frames: true,
            codec: 1,
            hdr: true,
            chroma_packing: 1,
            ..Default::default()
        };
        let w = window(&n).unwrap();
        assert_eq!(
            (w.format, w.packing, w.colorspace, w.hdr),
            (0x200, 1, 2, true)
        );
        let format = StreamFormat::new(60_000, 6000, true).unwrap();
        assert!(format.with_window(w).is_ok());
        for malformed in [
            WindowFormat { width: 0, ..w },
            WindowFormat { x: i32::MAX, ..w },
            WindowFormat { colorspace: 0, ..w },
            WindowFormat { format: 0x800, ..w },
        ] {
            assert!(format.with_window(malformed).is_err());
        }
        for bad in [
            Negotiated {
                codec: 0,
                ..n.clone()
            },
            Negotiated {
                hdr_format: 2,
                ..n.clone()
            },
            Negotiated {
                whole_frames: false,
                ..n.clone()
            },
            Negotiated {
                sdr_10bit: true,
                ..n.clone()
            },
        ] {
            assert!(window(&bad).is_err());
        }
        assert!(WindowFormat::from_negotiated(&n, (0, 0), (20, 20), u32::MAX).is_err());
    }

    #[test]
    fn packet_pool_reuses_buffers_and_matches_encode_wire_bytes() {
        let key = [0x42u8; 16];
        let mut pool = PacketPool::default();
        let mut pooled_pkt = VideoPacketizer {
            sequence: 10,
            iv_counter: 5,
            frame: 1,
            packet_size: PACKET_SIZE,
            fec_percent: 20,
            min_fec: 2,
            key: Some(key),
        };
        let mut ref_pkt = pooled_pkt.clone();

        // Multi-block payload (> 1 block at PACKET_SIZE) and single-block payload.
        let big: Vec<u8> = (0..400_000usize).map(|i| (i * 31) as u8).collect();
        let small: Vec<u8> = (0..4_000usize).map(|i| (i * 17) as u8).collect();

        let expected1 = ref_pkt.encode(&big, true, 1000, 0).unwrap();
        let lease1 = pool.seal(&mut pooled_pkt, &big, true, 1000).unwrap();
        assert_eq!(lease1.as_slice(), expected1.as_slice());
        let outer_ptr = lease1.packets.as_ptr();
        let outer_cap = lease1.packets.capacity();
        let inner_ptrs1: Vec<(*const u8, usize)> = lease1
            .as_slice()
            .iter()
            .map(|v| (v.as_ptr(), v.capacity()))
            .collect();
        drop(lease1);
        {
            let spare = pool.spare.lock().unwrap();
            assert_eq!(spare.batches.len(), 1);
            assert_eq!(spare.packets.len(), inner_ptrs1.len());
        }

        // Consecutive identical-sized frame must reuse both outer Vec and all inner Vec<u8>s.
        pooled_pkt.frame = 2;
        ref_pkt.frame = 2;
        let expected2 = ref_pkt.encode(&big, false, 2000, 0).unwrap();
        let lease2 = pool.seal(&mut pooled_pkt, &big, false, 2000).unwrap();
        assert_eq!(lease2.as_slice(), expected2.as_slice());
        assert_eq!(lease2.packets.as_ptr(), outer_ptr);
        assert_eq!(lease2.packets.capacity(), outer_cap);
        let actual_ptrs2: Vec<(*const u8, usize)> = lease2
            .as_slice()
            .iter()
            .map(|v| (v.as_ptr(), v.capacity()))
            .collect();
        assert_eq!(actual_ptrs2.len(), inner_ptrs1.len());
        let set1: std::collections::BTreeSet<_> = inner_ptrs1.into_iter().collect();
        for p in actual_ptrs2 {
            assert!(
                set1.contains(&p),
                "expected inner buffer allocation to be reused"
            );
        }
        drop(lease2);

        // Smaller single-block frame still reuses existing pool allocations with exact wire bytes.
        pooled_pkt.frame = 3;
        ref_pkt.frame = 3;
        let expected3 = ref_pkt.encode(&small, false, 3000, 0).unwrap();
        let lease3 = pool.seal(&mut pooled_pkt, &small, false, 3000).unwrap();
        assert_eq!(lease3.as_slice(), expected3.as_slice());
        assert_eq!(lease3.packets.as_ptr(), outer_ptr);
        for v in lease3.as_slice() {
            assert!(set1.contains(&(v.as_ptr(), v.capacity())));
        }
        drop(lease3);
    }

    mod lease_tests {
        use super::*;
        use crate::workstation::{
            AccessPath, LockPolicy, Permissions, PresentationId, SessionIdentity,
            presentation::{
                Surface,
                feed::{Output, WindowSource},
            },
            provider::{AttachRequest, DeviceSession, StartRequest},
            test_provider::FakeProvider,
        };
        use std::{
            collections::{BTreeSet, VecDeque},
            sync::{Barrier, mpsc},
            time::{Duration, Instant},
        };

        struct ScriptedSource {
            format: StreamFormat,
            frames: VecDeque<(Instant, AccessUnit)>,
            fail_recheck: Arc<AtomicBool>,
        }

        impl WindowSource for ScriptedSource {
            type Image = AccessUnit;
            type Encoded = AccessUnit;

            fn stream_format(&self) -> Result<StreamFormat, ProviderError> {
                Ok(self.format)
            }

            fn recheck(&mut self) -> Result<(), ProviderError> {
                if self.fail_recheck.load(Ordering::Acquire) {
                    Err(ProviderError::Unavailable)
                } else {
                    Ok(())
                }
            }

            fn acquire(&mut self) -> Result<Option<(Instant, Self::Image)>, ProviderError> {
                Ok(self.frames.pop_front())
            }

            fn encode(
                &mut self,
                image: Self::Image,
                _: bool,
                _: u32,
            ) -> Result<Output<Self::Encoded>, ProviderError> {
                let independent = image.idr;
                Ok(Output::Whole {
                    data: image,
                    independent,
                })
            }

            fn poll(&mut self) -> Result<Output<Self::Encoded>, ProviderError> {
                Ok(Output::Pending)
            }
        }

        fn test_provider() -> FakeProvider {
            FakeProvider::new()
                .with_identity(SessionIdentity {
                    provider: "test".into(),
                    session_id: 2,
                    account: "S-1-5-21-1000".into(),
                    logon_id: 7,
                    desktop: "WinSta0\\Default".into(),
                    worker_pid: 42,
                    worker_created: 99,
                })
                .with_simple_leases()
        }

        fn video_format() -> StreamFormat {
            let negotiated = Negotiated {
                whole_frames: true,
                codec: 0,
                ..Default::default()
            };
            StreamFormat::new(60_000, 6000, false)
                .unwrap()
                .with_window(
                    WindowFormat::from_negotiated(&negotiated, (0, 0), (1280, 720), 96).unwrap(),
                )
                .unwrap()
        }

        struct MultiRecipientHarness {
            host: Arc<Mutex<Coordinator<FakeProvider>>>,
            feed: Feed<ScriptedSource>,
            fail_recheck: Arc<AtomicBool>,
            owner: Attachment,
            owner_sender: Sender,
            viewers: Vec<(Attachment, Sender)>,
        }

        fn setup_multi_recipient() -> MultiRecipientHarness {
            let pres = PresentationId::new();
            let mut host = Coordinator::new(test_provider());
            let owner = host
                .start(StartRequest {
                    device: DeviceSession::new("ctrl", true, true),
                    role: Role::Control,
                    path: AccessPath::Lan,
                    presentation: pres,
                    grant: Permissions {
                        viewer: Some(pres),
                        control: true,
                        ..Default::default()
                    },
                    lock_policy: LockPolicy::DisconnectOnLock,
                })
                .unwrap()
                .attachment;
            let mut viewers = Vec::new();
            for dev in ["viewer-1", "viewer-2"] {
                host.grant(
                    dev,
                    Permissions {
                        viewer: Some(pres),
                        ..Default::default()
                    },
                )
                .unwrap();
                let viewer = host
                    .admit(AttachRequest {
                        device: DeviceSession::new(dev, true, true),
                        role: Role::Viewer,
                        path: AccessPath::Lan,
                        presentation: pres,
                    })
                    .unwrap();
                viewers.push(viewer);
            }

            let format = video_format();
            let fail_recheck = Arc::new(AtomicBool::new(false));
            let surface = Surface::open(&mut host, &owner, pres).unwrap();
            let mut feed = Feed::paced(
                surface,
                ScriptedSource {
                    format,
                    frames: VecDeque::new(),
                    fail_recheck: fail_recheck.clone(),
                },
                format,
            );
            let (mut owner_senders, _) = subscribe(
                &mut host,
                &owner,
                Request {
                    challenge: [1; 16],
                    selection: 1,
                    presentation: 2,
                    revision: 1,
                    viewer: false,
                },
                &mut [&mut feed],
            )
            .unwrap();
            let mut viewer_pairs = Vec::new();
            for (idx, viewer) in viewers.into_iter().enumerate() {
                let (mut senders, _) = subscribe(
                    &mut host,
                    &viewer,
                    Request {
                        challenge: [(idx + 2) as u8; 16],
                        selection: 1,
                        presentation: 2,
                        revision: 1,
                        viewer: true,
                    },
                    &mut [&mut feed],
                )
                .unwrap();
                viewer_pairs.push((viewer, senders.remove(0)));
            }
            MultiRecipientHarness {
                host: Arc::new(Mutex::new(host)),
                feed,
                fail_recheck,
                owner,
                owner_sender: owner_senders.remove(0),
                viewers: viewer_pairs,
            }
        }

        fn push_and_advance(
            feed: &mut Feed<ScriptedSource>,
            host: &Mutex<Coordinator<FakeProvider>>,
            bytes: Vec<u8>,
            idr: bool,
        ) {
            std::thread::sleep(Duration::from_millis(1));
            let captured = Instant::now();
            feed.source
                .as_mut()
                .unwrap()
                .frames
                .push_back((captured, AccessUnit { bytes, idr }));
            let mut lock = host;
            assert_eq!(feed.drive_unlocked(&mut lock, 6000), Ok(true));
        }

        #[test]
        fn deliver_video_leased_multi_recipient_zero_copy_and_out_of_lock_delivery() {
            let MultiRecipientHarness {
                host,
                mut feed,
                fail_recheck: _,
                owner,
                mut owner_sender,
                mut viewers,
            } = setup_multi_recipient();

            // Frame 1 (IDR): deliver to controller + both viewers via zero-copy lease handoff.
            let payload1: Vec<u8> = (0..18_000usize).map(|i| (i * 13) as u8).collect();
            push_and_advance(&mut feed, &host, payload1, true);

            let stage = |feed: &mut Feed<ScriptedSource>,
                         sender: &mut Sender,
                         expected_member: &Attachment,
                         ts: u32| {
                let expected_key = sender.window_key();
                let mut cb_outer = None;
                let mut cb_inners = Vec::new();
                let mut staged = None;
                let ready = feed
                    .deliver_video_leased_unlocked(&*host, sender, ts, |member, track, lease| {
                        assert_eq!(member, expected_member);
                        assert_eq!(track, expected_key);
                        cb_outer = Some((lease.packets.as_ptr(), lease.packets.capacity()));
                        cb_inners = lease
                            .as_slice()
                            .iter()
                            .map(|p| (p.as_ptr(), p.capacity()))
                            .collect();
                        staged = Some(lease);
                        true
                    })
                    .unwrap();
                assert!(ready);
                let lease = staged.expect("leased batch staged");
                // Zero-copy guarantee: moving `PacketLease` out of the callback preserves
                // the exact outer Vec pointer and every inner packet buffer pointer.
                assert_eq!(
                    Some((lease.packets.as_ptr(), lease.packets.capacity())),
                    cb_outer
                );
                let moved_inners: Vec<_> = lease
                    .as_slice()
                    .iter()
                    .map(|p| (p.as_ptr(), p.capacity()))
                    .collect();
                assert_eq!(moved_inners, cb_inners);
                (lease, cb_outer.unwrap(), cb_inners)
            };

            let (v1_member, mut v1_sender) = viewers.remove(0);
            let (v2_member, mut v2_sender) = viewers.remove(0);

            let (ctrl_lease1, ctrl_outer1, ctrl_inners1) =
                stage(&mut feed, &mut owner_sender, &owner, 1000);
            let (v1_lease1, v1_outer1, v1_inners1) =
                stage(&mut feed, &mut v1_sender, &v1_member, 1000);
            let (v2_lease1, v2_outer1, v2_inners1) =
                stage(&mut feed, &mut v2_sender, &v2_member, 1000);

            // Each recipient has its own encrypted stream key, so ciphertext differs while
            // packet counts match and every lease is readable completely outside `host` lock.
            assert_eq!(ctrl_lease1.len(), v1_lease1.len());
            assert_eq!(ctrl_lease1.len(), v2_lease1.len());
            assert_ne!(ctrl_lease1.as_slice(), v1_lease1.as_slice());
            assert_ne!(v1_lease1.as_slice(), v2_lease1.as_slice());

            // Prove `host` mutex is completely free while holding and transmitting all 3 leases.
            let host_clone = host.clone();
            let lock_probe = std::thread::spawn(move || {
                let guard = host_clone
                    .try_lock()
                    .expect("coordinator lock must be free");
                guard.workstation().is_some()
            });
            assert!(lock_probe.join().unwrap());

            // Dropping all 3 leases returns buffers to each sender's own bounded pool.
            drop(ctrl_lease1);
            drop(v1_lease1);
            drop(v2_lease1);

            // Frame 2 (P-frame): every recipient must reuse its exact outer + inner allocations.
            let payload2: Vec<u8> = (0..18_000usize).map(|i| (i * 29 + 3) as u8).collect();
            push_and_advance(&mut feed, &host, payload2, false);

            let (ctrl_lease2, ctrl_outer2, ctrl_inners2) =
                stage(&mut feed, &mut owner_sender, &owner, 2000);
            let (v1_lease2, v1_outer2, v1_inners2) =
                stage(&mut feed, &mut v1_sender, &v1_member, 2000);
            let (v2_lease2, v2_outer2, v2_inners2) =
                stage(&mut feed, &mut v2_sender, &v2_member, 2000);

            for (label, outer1, inners1, outer2, inners2) in [
                (
                    "controller",
                    ctrl_outer1,
                    ctrl_inners1,
                    ctrl_outer2,
                    ctrl_inners2,
                ),
                ("viewer-1", v1_outer1, v1_inners1, v1_outer2, v1_inners2),
                ("viewer-2", v2_outer1, v2_inners1, v2_outer2, v2_inners2),
            ] {
                assert_eq!(outer2, outer1, "{label} must reuse outer Vec");
                let set1: BTreeSet<_> = inners1.into_iter().collect();
                assert!(!inners2.is_empty());
                for ptr in inners2 {
                    assert!(
                        set1.contains(&ptr),
                        "{label} must reuse pooled inner packet buffer"
                    );
                }
            }
            drop(ctrl_lease2);
            drop(v1_lease2);
            drop(v2_lease2);
        }

        #[test]
        fn packet_lease_reclaims_buffers_on_non_idr_skip_rejection_error_and_sender_drop() {
            let MultiRecipientHarness {
                host,
                mut feed,
                fail_recheck,
                owner,
                mut owner_sender,
                mut viewers,
            } = setup_multi_recipient();
            let (viewer1, mut viewer1_sender) = viewers.remove(0);

            // 1. Non-IDR frame while `needs_keyframe == true`: sealed before `deliver_unlocked_with`,
            //    not delivered (`Ok(false)`), and all buffers must still reclaim to the pool.
            let p_payload = vec![0x5Au8; 10_000];
            push_and_advance(&mut feed, &host, p_payload, false);
            let mut called = false;
            let delivered = feed
                .deliver_video_leased_unlocked(&*host, &mut owner_sender, 1000, |_, _, _| {
                    called = true;
                    true
                })
                .unwrap();
            assert!(!delivered);
            assert!(!called);
            {
                let spare = owner_sender.pool.spare.lock().unwrap();
                assert_eq!(
                    spare.batches.len(),
                    1,
                    "undelivered non-IDR batch must return to pool"
                );
                assert!(
                    !spare.packets.is_empty(),
                    "undelivered non-IDR packet buffers must return to pool"
                );
            }

            // 2. Callback returns `false` (cancelled/rejected send): dropping lease reclaims buffers.
            let idr_payload = vec![0xA5u8; 10_000];
            push_and_advance(&mut feed, &host, idr_payload, true);
            let delivered = feed
                .deliver_video_leased_unlocked(&*host, &mut owner_sender, 2000, |_, _, lease| {
                    assert!(!lease.is_empty());
                    false
                })
                .unwrap();
            assert!(!delivered);
            {
                let spare = owner_sender.pool.spare.lock().unwrap();
                assert_eq!(spare.batches.len(), 1);
                assert!(!spare.packets.is_empty());
            }

            // 3. Viewer succeeds and holds a live lease while the Sender is dropped; the lease
            //    must remain readable and drop cleanly without panicking.
            let mut held_lease = None;
            let delivered = feed
                .deliver_video_leased_unlocked(&*host, &mut viewer1_sender, 2000, |m, _, lease| {
                    assert_eq!(m, &viewer1);
                    held_lease = Some(lease);
                    true
                })
                .unwrap();
            assert!(delivered);
            let held_lease = held_lease.expect("viewer lease");
            let snapshot = held_lease.as_slice().to_vec();
            drop(viewer1_sender);
            assert_eq!(held_lease.as_slice(), snapshot.as_slice());
            drop(held_lease);

            // 4. Error during `deliver_unlocked_with` (source.recheck failure) returns Err(Denied)
            //    and reclaims the pre-sealed batch back into the sender's pool.
            let idr2 = vec![0x3Cu8; 10_000];
            push_and_advance(&mut feed, &host, idr2, true);
            fail_recheck.store(true, Ordering::Release);
            let err =
                feed.deliver_video_leased_unlocked(&*host, &mut owner_sender, 3000, |m, _, _| {
                    assert_eq!(m, &owner);
                    true
                });
            assert_eq!(err, Err(Error::Denied));
            {
                let spare = owner_sender.pool.spare.lock().unwrap();
                assert_eq!(
                    spare.batches.len(),
                    1,
                    "failed delivery must reclaim pre-sealed outer batch"
                );
                assert!(
                    !spare.packets.is_empty(),
                    "failed delivery must reclaim pre-sealed packet buffers"
                );
            }
        }

        #[test]
        fn packet_lease_concurrent_recycling_preserves_bytes_and_bounds_pool() {
            let key = [0x77u8; 16];
            let mut pool = PacketPool::default();
            let mut packetizer = VideoPacketizer {
                sequence: 1,
                iv_counter: 1,
                frame: 1,
                packet_size: PACKET_SIZE,
                fec_percent: 20,
                min_fec: 2,
                key: Some(key),
            };
            let mut reference = packetizer.clone();

            // 1. Steady-state producer -> writer channel recycling across threads.
            let (tx, rx) = mpsc::sync_channel::<(PacketLease, Vec<Vec<u8>>)>(2);
            let writer = std::thread::spawn(move || {
                let mut seen = 0usize;
                while let Ok((lease, expected)) = rx.recv() {
                    assert_eq!(lease.as_slice(), expected.as_slice());
                    seen += 1;
                    drop(lease);
                }
                seen
            });
            for frame in 1..=24u32 {
                let payload: Vec<u8> = (0..24_000usize)
                    .map(|i| (i.wrapping_mul(frame as usize + 5)) as u8)
                    .collect();
                packetizer.frame = frame;
                reference.frame = frame;
                let expected = reference
                    .encode(&payload, frame == 1, frame * 1500, 0)
                    .unwrap();
                let lease = pool
                    .seal(&mut packetizer, &payload, frame == 1, frame * 1500)
                    .unwrap();
                tx.send((lease, expected)).unwrap();
            }
            drop(tx);
            assert_eq!(writer.join().unwrap(), 24);

            // 2. Concurrent burst exceeding pool bounds: dropping many in-flight leases
            //    simultaneously across threads must never exceed MAX_POOLED_BATCHES/PACKETS.
            let burst_count = MAX_POOLED_BATCHES + 6;
            let big_payload = vec![0xEEu8; 300_000];
            let mut leases = Vec::with_capacity(burst_count);
            for frame in 100..(100 + burst_count as u32) {
                packetizer.frame = frame;
                leases.push(
                    pool.seal(&mut packetizer, &big_payload, true, frame * 1500)
                        .unwrap(),
                );
            }
            let barrier = Arc::new(Barrier::new(burst_count));
            let handles: Vec<_> = leases
                .into_iter()
                .map(|lease| {
                    let barrier = barrier.clone();
                    std::thread::spawn(move || {
                        assert!(!lease.is_empty());
                        barrier.wait();
                        drop(lease);
                    })
                })
                .collect();
            for handle in handles {
                handle.join().unwrap();
            }
            let spare = pool.spare.lock().unwrap();
            assert!(
                spare.batches.len() <= MAX_POOLED_BATCHES,
                "pooled batches {} exceeded bound {}",
                spare.batches.len(),
                MAX_POOLED_BATCHES
            );
            assert!(
                spare.packets.len() <= MAX_POOLED_PACKETS,
                "pooled packets {} exceeded bound {}",
                spare.packets.len(),
                MAX_POOLED_PACKETS
            );
            assert_eq!(spare.batches.len(), MAX_POOLED_BATCHES);
            assert_eq!(spare.packets.len(), MAX_POOLED_PACKETS);
        }
    }
}
