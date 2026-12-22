//! Nonblocking UDP readiness, bounded receive batches and Linux/Android `sendmmsg` batching
//! shared by the rendezvous node and the tunnel media ends.
//!
//! The node socket is deliberately never put in `UDP_GRO`/URO receive-coalescing mode: STUN,
//! DHT and every tunnel share it, each wire datagram must keep its own sender address and exact
//! length for per-packet AEAD, and coalesced reads lose the segment size on Windows. This module
//! therefore only batches independent datagrams, each with its own `sockaddr_storage`.

use std::{
    io,
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    time::Duration,
};

/// Datagrams drained at most per poll wake on the node socket and local media sockets. A bounded
/// drain keeps one busy peer from starving STUN/DHT lookups or another tunnel on the same thread.
pub(crate) const RECV_BATCH: usize = 64;
/// Datagrams sealed and handed to one `sendmmsg`/send loop on a media forwarder drain.
pub(crate) const MEDIA_SEND_BATCH: usize = 8;

/// Whether a nonblocking send failed only because the kernel/stack queue is full: drop the
/// datagram and count a congestion drop rather than blocking the forwarder or path thread.
pub(crate) fn is_congestion_send_error(error: &io::Error) -> bool {
    if matches!(error.kind(), io::ErrorKind::WouldBlock) {
        return true;
    }
    #[cfg(windows)]
    const CONGESTION_OS_ERRORS: &[i32] = &[10055]; // WSAENOBUFS
    #[cfg(any(target_os = "linux", target_os = "android"))]
    const CONGESTION_OS_ERRORS: &[i32] = &[105]; // ENOBUFS
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "tvos"))]
    const CONGESTION_OS_ERRORS: &[i32] = &[55]; // ENOBUFS
    #[cfg(not(any(
        windows,
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "tvos"
    )))]
    const CONGESTION_OS_ERRORS: &[i32] = &[];
    error
        .raw_os_error()
        .is_some_and(|code| CONGESTION_OS_ERRORS.contains(&code))
}

/// Waits until `socket` has a datagram or error to report, or `timeout` passes. Returns whether
/// the socket is ready; `Ok(false)` is a timeout, not an error.
pub(crate) fn wait_readable(socket: &UdpSocket, timeout: Duration) -> io::Result<bool> {
    wait::wait_readable(socket, timeout)
}

// POSIX poll() readiness on Linux, Android, macOS/iOS and the BSDs; other platforms use the
// Windows or unsupported implementation below.
#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "tvos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
))]
mod wait {
    use std::{io, net::UdpSocket, os::fd::AsRawFd, os::raw::c_int, time::Duration};

    #[repr(C)]
    struct PollFd {
        fd: c_int,
        events: i16,
        revents: i16,
    }

    // POSIX POLLIN is 0x0001 on Linux, Android, macOS and the BSDs.
    const POLLIN: i16 = 0x0001;

    #[cfg(target_os = "linux")]
    type NfdsT = std::os::raw::c_ulong;
    #[cfg(any(
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "tvos",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd"
    ))]
    type NfdsT = std::os::raw::c_uint;

    unsafe extern "C" {
        fn poll(fds: *mut PollFd, nfds: NfdsT, timeout: c_int) -> c_int;
    }

    pub(super) fn wait_readable(socket: &UdpSocket, timeout: Duration) -> io::Result<bool> {
        let timeout_ms = timeout.as_millis().min(c_int::MAX as u128) as c_int;
        let mut fd = PollFd {
            fd: socket.as_raw_fd(),
            events: POLLIN,
            revents: 0,
        };
        // SAFETY: one valid pollfd for a socket that outlives the call.
        let ready = unsafe { poll(&mut fd, 1, timeout_ms) };
        if ready < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(ready > 0)
    }
}

#[cfg(windows)]
mod wait {
    use std::{io, net::UdpSocket, os::windows::io::AsRawSocket, time::Duration};

    #[repr(C)]
    struct WsaPollFd {
        fd: usize,
        events: i16,
        revents: i16,
    }

    const POLLRDNORM: i16 = 0x0100;

    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn WSAPoll(fds: *mut WsaPollFd, count: u32, timeout: i32) -> i32;
    }

    pub(super) fn wait_readable(socket: &UdpSocket, timeout: Duration) -> io::Result<bool> {
        let mut fd = WsaPollFd {
            fd: socket.as_raw_socket() as usize,
            events: POLLRDNORM,
            revents: 0,
        };
        let timeout_ms = timeout.as_millis().min(i32::MAX as u128) as i32;
        // SAFETY: one valid WSAPOLLFD for a socket that outlives the call.
        let ready = unsafe { WSAPoll(&mut fd, 1, timeout_ms) };
        if ready < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(ready > 0)
    }
}

#[cfg(not(any(
    windows,
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "tvos",
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd"
)))]
mod wait {
    use std::{io, net::UdpSocket, time::Duration};

    pub(super) fn wait_readable(_socket: &UdpSocket, _timeout: Duration) -> io::Result<bool> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "UDP readiness polling is unavailable on this platform",
        ))
    }
}

/// Reusable nonblocking receive batch: one buffer per datagram slot plus its exact sender.
pub(crate) struct RecvBatch {
    slots: usize,
    slot_len: usize,
    buffer: Box<[u8]>,
    lengths: Vec<usize>,
    froms: Vec<SocketAddr>,
    #[cfg(any(target_os = "linux", target_os = "android"))]
    mmsg: Option<mmsg::RecvBatch>,
}

impl RecvBatch {
    pub(crate) fn new(slots: usize, slot_len: usize) -> Self {
        let slots = slots.max(1);
        let slot_len = slot_len.max(1);
        let buffer = vec![0u8; slots * slot_len].into_boxed_slice();
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let mmsg = Some(mmsg::RecvBatch::new(slots, slot_len));
        Self {
            slots,
            slot_len,
            buffer,
            lengths: vec![0; slots],
            froms: vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0); slots],
            #[cfg(any(target_os = "linux", target_os = "android"))]
            mmsg,
        }
    }

    /// Drains up to its slot count of immediately available datagrams without blocking. Returns
    /// `WouldBlock` when none is ready; any other receive error is returned unchanged so callers
    /// keep their transient/persistent backoff classification.
    pub(crate) fn recv(&mut self, socket: &UdpSocket) -> io::Result<usize> {
        #[cfg(any(target_os = "linux", target_os = "android"))]
        if self.mmsg.is_some() {
            let result = {
                let Self {
                    buffer,
                    lengths,
                    froms,
                    mmsg,
                    ..
                } = self;
                mmsg.as_mut().unwrap().recv(socket, buffer, lengths, froms)
            };
            match result {
                Err(ref error) if mmsg::unsupported(error) => {
                    self.mmsg = None;
                }
                other => return other,
            }
        }
        self.recv_scalar(socket)
    }

    fn recv_scalar(&mut self, socket: &UdpSocket) -> io::Result<usize> {
        let mut count = 0;
        while count < self.slots {
            let start = count * self.slot_len;
            let slot = &mut self.buffer[start..start + self.slot_len];
            match socket.recv_from(slot) {
                Ok((length, from)) => {
                    self.lengths[count] = length.min(self.slot_len);
                    self.froms[count] = from;
                    count += 1;
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    if count == 0 {
                        return Err(error);
                    }
                    break;
                }
                Err(error) => {
                    if count == 0 {
                        return Err(error);
                    }
                    break;
                }
            }
        }
        Ok(count)
    }

    pub(crate) fn datagram_mut(&mut self, index: usize) -> &mut [u8] {
        let start = index * self.slot_len;
        let end = start + self.lengths[index].min(self.slot_len);
        &mut self.buffer[start..end]
    }

    pub(crate) fn from(&self, index: usize) -> SocketAddr {
        self.froms[index]
    }
}

/// Result of one nonblocking batched send: how many datagrams left the socket and how many were
/// dropped because the kernel/stack was congested.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct SendBatchStats {
    pub(crate) sent: usize,
    pub(crate) congestion_dropped: usize,
    pub(crate) unsent: usize,
}

/// Sends datagrams one by one with `send_to`, classifying each failure: congestion drops are
/// counted separately from other unsent datagrams, and no datagram is retried.
fn send_batch_scalar(
    datagrams: &[&[u8]],
    mut send: impl FnMut(&[u8]) -> io::Result<usize>,
    stats: &mut SendBatchStats,
) {
    for &datagram in datagrams {
        match send(datagram) {
            Ok(_) => stats.sent += 1,
            Err(error) => {
                stats.unsent += 1;
                if is_congestion_send_error(&error) {
                    stats.congestion_dropped += 1;
                }
            }
        }
    }
}

/// Sends already-sealed datagrams nonblocking, batching on Linux/Android with `sendmmsg`.
/// Partial completion advances past what the kernel sent (never resends it), an unsupported
/// `sendmmsg` falls back to scalar sends for the unsent suffix only, datagram-specific errors
/// skip just the offending datagram, and an exhausted queue is never waited for.
pub(crate) fn send_batch(
    socket: &UdpSocket,
    to: SocketAddr,
    datagrams: &[&[u8]],
) -> SendBatchStats {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        mmsg::send_batch(socket, to, datagrams)
    }
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    {
        let mut stats = SendBatchStats::default();
        send_batch_scalar(
            datagrams,
            |datagram| socket.send_to(datagram, to),
            &mut stats,
        );
        stats
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod mmsg {
    use super::{SendBatchStats, is_congestion_send_error, send_batch_scalar};
    use socket2::{SockAddr, SockAddrStorage};
    use std::{
        ffi::c_void,
        io,
        net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
        os::fd::AsRawFd,
        ptr,
        sync::atomic::{AtomicBool, Ordering},
    };

    // Linux/Android ABI constants (all supported architectures share these values).
    const MSG_DONTWAIT: i32 = 0x40;
    const MSG_TRUNC: i32 = 0x20;
    const SEND_BATCH: usize = 32;

    /// Set once `sendmmsg` reports that the kernel refuses the syscall itself (`ENOSYS`,
    /// `EPERM`, `EOPNOTSUPP`), so later batches skip it and use the scalar `send_to` helper.
    static SENDMMSG_UNSUPPORTED: AtomicBool = AtomicBool::new(false);

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct IoVec {
        iov_base: *mut c_void,
        iov_len: usize,
    }

    // Bionic's 32-bit ABI defines `socklen_t` as `i32` (64-bit Android and Linux use `u32`),
    // matching `socket2::SockAddrStorage::size_of`, `SockAddr::len` and `SockAddr::new`.
    #[cfg(all(target_os = "android", target_pointer_width = "32"))]
    type SockLen = i32;
    #[cfg(not(all(target_os = "android", target_pointer_width = "32")))]
    type SockLen = u32;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MsgHdr {
        msg_name: *mut c_void,
        msg_namelen: SockLen,
        msg_iov: *mut IoVec,
        msg_iovlen: usize,
        msg_control: *mut c_void,
        msg_controllen: usize,
        msg_flags: i32,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct MMsgHdr {
        msg_hdr: MsgHdr,
        msg_len: u32,
    }

    const EMPTY_IOVEC: IoVec = IoVec {
        iov_base: ptr::null_mut(),
        iov_len: 0,
    };
    const EMPTY_MMSG: MMsgHdr = MMsgHdr {
        msg_hdr: MsgHdr {
            msg_name: ptr::null_mut(),
            msg_namelen: 0,
            msg_iov: ptr::null_mut(),
            msg_iovlen: 0,
            msg_control: ptr::null_mut(),
            msg_controllen: 0,
            msg_flags: 0,
        },
        msg_len: 0,
    };

    unsafe extern "C" {
        fn recvmmsg(
            sockfd: i32,
            msgvec: *mut MMsgHdr,
            vlen: u32,
            flags: i32,
            timeout: *mut c_void,
        ) -> i32;
        fn sendmmsg(sockfd: i32, msgvec: *mut MMsgHdr, vlen: u32, flags: i32) -> i32;
    }

    pub(super) fn unsupported(error: &io::Error) -> bool {
        // ENOSYS, EPERM, EOPNOTSUPP, EINVAL: the kernel/container refuses recvmmsg itself.
        matches!(error.raw_os_error(), Some(1 | 22 | 38 | 95))
    }

    fn send_unsupported(error: &io::Error) -> bool {
        // ENOSYS, EPERM, EOPNOTSUPP: the kernel/seccomp refuses sendmmsg itself. EINVAL stays
        // a datagram-specific error so only the offending datagram is skipped.
        matches!(error.raw_os_error(), Some(1 | 38 | 95))
    }

    pub(super) struct RecvBatch {
        slots: usize,
        slot_len: usize,
        headers: Box<[MMsgHdr]>,
        iovecs: Box<[IoVec]>,
        addrs: Box<[SockAddrStorage]>,
    }

    impl RecvBatch {
        pub(super) fn new(slots: usize, slot_len: usize) -> Self {
            let addrs: Box<[SockAddrStorage]> = std::iter::repeat_with(SockAddrStorage::zeroed)
                .take(slots)
                .collect();
            let headers = vec![EMPTY_MMSG; slots].into_boxed_slice();
            let iovecs = vec![EMPTY_IOVEC; slots].into_boxed_slice();
            Self {
                slots,
                slot_len,
                headers,
                iovecs,
                addrs,
            }
        }

        /// One `recvmmsg(..., MSG_DONTWAIT | MSG_TRUNC)` call: returns whatever is queued up to
        /// `slots`, preserving each datagram's `sockaddr_storage`, exact wire length and family.
        /// Every header and raw pointer is rebuilt from the current borrows on each call.
        pub(super) fn recv(
            &mut self,
            socket: &UdpSocket,
            buffer: &mut [u8],
            lengths: &mut [usize],
            froms: &mut [SocketAddr],
        ) -> io::Result<usize> {
            let Self {
                slots,
                slot_len,
                headers,
                iovecs,
                addrs,
            } = self;
            let mut chunks = buffer.chunks_exact_mut(*slot_len);
            for ((header, iovec), addr) in headers
                .iter_mut()
                .zip(iovecs.iter_mut())
                .zip(addrs.iter_mut())
            {
                let slot = chunks
                    .next()
                    .expect("receive buffer holds one slot per header");
                *addr = SockAddrStorage::zeroed();
                let addr_len = addr.size_of();
                iovec.iov_base = slot.as_mut_ptr().cast();
                iovec.iov_len = slot.len();
                let iovec_ptr = ptr::from_mut(iovec);
                let addr_ptr = ptr::from_mut(addr);
                header.msg_hdr = MsgHdr {
                    msg_name: addr_ptr.cast(),
                    msg_namelen: addr_len,
                    msg_iov: iovec_ptr,
                    msg_iovlen: 1,
                    msg_control: ptr::null_mut(),
                    msg_controllen: 0,
                    msg_flags: 0,
                };
                header.msg_len = 0;
            }
            // SAFETY: every header points at its live iovec, buffer slot and address storage
            // rebuilt above, all of which outlive this nonblocking call (null timeout).
            let count = unsafe {
                recvmmsg(
                    socket.as_raw_fd(),
                    headers.as_mut_ptr(),
                    *slots as u32,
                    MSG_DONTWAIT | MSG_TRUNC,
                    ptr::null_mut(),
                )
            };
            if count < 0 {
                return Err(io::Error::last_os_error());
            }
            let count = (count as usize).min(*slots);
            for index in 0..count {
                lengths[index] = (headers[index].msg_len as usize).min(*slot_len);
                let namelen = headers[index].msg_hdr.msg_namelen;
                // Replace rather than read+write: moves the kernel-initialized storage out and
                // leaves a fresh zeroed storage for the next call without uninitialized state.
                let storage = std::mem::replace(&mut addrs[index], SockAddrStorage::zeroed());
                // SAFETY: family and length came from the kernel for this socket family.
                let address = unsafe { SockAddr::new(storage, namelen) };
                froms[index] = address
                    .as_socket()
                    .unwrap_or_else(|| SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0));
            }
            Ok(count)
        }
    }

    fn drive_send_batch(
        datagrams: &[&[u8]],
        unsupported: &AtomicBool,
        mut send_chunk: impl FnMut(&[&[u8]]) -> io::Result<usize>,
        mut send_scalar: impl FnMut(&[u8]) -> io::Result<usize>,
    ) -> SendBatchStats {
        let mut stats = SendBatchStats::default();
        if datagrams.is_empty() {
            return stats;
        }
        if unsupported.load(Ordering::Acquire) {
            send_batch_scalar(datagrams, &mut send_scalar, &mut stats);
            return stats;
        }
        let total = datagrams.len();
        let mut offset = 0usize;
        while offset < total {
            let end = (offset + SEND_BATCH).min(total);
            let chunk = &datagrams[offset..end];
            match send_chunk(chunk) {
                Ok(0) => {
                    let remaining = total - offset;
                    stats.unsent += remaining;
                    stats.congestion_dropped += remaining;
                    break;
                }
                Ok(sent) => {
                    let sent = sent.min(chunk.len());
                    stats.sent += sent;
                    offset += sent;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) if send_unsupported(&error) => {
                    unsupported.store(true, Ordering::Release);
                    send_batch_scalar(&datagrams[offset..], &mut send_scalar, &mut stats);
                    break;
                }
                Err(error) if is_congestion_send_error(&error) => {
                    let remaining = total - offset;
                    stats.unsent += remaining;
                    stats.congestion_dropped += remaining;
                    break;
                }
                Err(_) => {
                    // A datagram-specific error (for example EMSGSIZE, EINVAL or an
                    // unreachable route): account for this one datagram and keep sending the
                    // remaining valid datagrams in the batch.
                    stats.unsent += 1;
                    offset += 1;
                }
            }
        }
        stats
    }

    pub(super) fn send_batch(
        socket: &UdpSocket,
        to: SocketAddr,
        datagrams: &[&[u8]],
    ) -> SendBatchStats {
        let address = SockAddr::from(to);
        let namelen = address.len();
        let name = address.as_ptr().cast_mut().cast();
        let mut send_chunk = |chunk: &[&[u8]]| -> io::Result<usize> {
            let mut iovecs = [EMPTY_IOVEC; SEND_BATCH];
            let mut headers = [EMPTY_MMSG; SEND_BATCH];
            for (index, datagram) in chunk.iter().enumerate() {
                iovecs[index] = IoVec {
                    iov_base: datagram.as_ptr().cast_mut().cast(),
                    iov_len: datagram.len(),
                };
                headers[index] = MMsgHdr {
                    msg_hdr: MsgHdr {
                        msg_name: name,
                        msg_namelen: namelen,
                        msg_iov: (&raw mut iovecs[index]).cast(),
                        msg_iovlen: 1,
                        msg_control: ptr::null_mut(),
                        msg_controllen: 0,
                        msg_flags: 0,
                    },
                    msg_len: 0,
                };
            }
            // SAFETY: headers point at live datagram slices, iovecs and the destination address,
            // all of which outlive the syscall.
            let result = unsafe {
                sendmmsg(
                    socket.as_raw_fd(),
                    headers.as_mut_ptr(),
                    chunk.len() as u32,
                    MSG_DONTWAIT,
                )
            };
            if result < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(result as usize)
            }
        };
        drive_send_batch(
            datagrams,
            &SENDMMSG_UNSUPPORTED,
            &mut send_chunk,
            |datagram| socket.send_to(datagram, to),
        )
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn partial_sendmmsg_then_unsupported_falls_back_on_only_the_unsent_suffix() {
            let datagrams: [&[u8]; 5] = [b"zero", b"one", b"two", b"three", b"four"];
            for code in [1, 38, 95] {
                let unsupported = AtomicBool::new(false);
                let mut chunk_calls = 0usize;
                let mut scalar_sent: Vec<Vec<u8>> = Vec::new();
                let stats = drive_send_batch(
                    &datagrams,
                    &unsupported,
                    |_chunk| {
                        chunk_calls += 1;
                        if chunk_calls == 1 {
                            Ok(2)
                        } else {
                            Err(io::Error::from_raw_os_error(code))
                        }
                    },
                    |datagram| {
                        scalar_sent.push(datagram.to_vec());
                        Ok(datagram.len())
                    },
                );
                assert!(
                    unsupported.load(Ordering::Acquire),
                    "fallback flag was not remembered for errno {code}"
                );
                assert_eq!(chunk_calls, 2);
                assert_eq!(
                    scalar_sent,
                    vec![b"two".to_vec(), b"three".to_vec(), b"four".to_vec()],
                    "fallback must send exactly the unsent suffix for errno {code}"
                );
                assert_eq!(
                    stats,
                    SendBatchStats {
                        sent: 5,
                        congestion_dropped: 0,
                        unsent: 0,
                    }
                );
            }
        }

        #[test]
        fn partial_sendmmsg_then_emsgsize_skips_only_oversized_datagram() {
            let datagrams: [&[u8]; 5] = [b"zero", b"one", b"two", b"three", b"four"];
            let unsupported = AtomicBool::new(false);
            let mut chunk_calls = 0usize;
            let mut scalar_called = false;
            let stats = drive_send_batch(
                &datagrams,
                &unsupported,
                |chunk| {
                    chunk_calls += 1;
                    match chunk_calls {
                        1 => {
                            assert_eq!(chunk.len(), 5);
                            Ok(2)
                        }
                        2 => {
                            assert_eq!(chunk[0], b"two".as_slice());
                            Err(io::Error::from_raw_os_error(90))
                        }
                        3 => {
                            assert_eq!(chunk.len(), 2);
                            assert_eq!(chunk[0], b"three".as_slice());
                            assert_eq!(chunk[1], b"four".as_slice());
                            Ok(chunk.len())
                        }
                        _ => unreachable!("unexpected extra sendmmsg call"),
                    }
                },
                |_| {
                    scalar_called = true;
                    Ok(0)
                },
            );
            assert!(!scalar_called);
            assert!(!unsupported.load(Ordering::Acquire));
            assert_eq!(chunk_calls, 3);
            assert_eq!(
                stats,
                SendBatchStats {
                    sent: 4,
                    congestion_dropped: 0,
                    unsent: 1,
                }
            );
        }

        #[test]
        fn partial_sendmmsg_then_congestion_counts_exact_remaining_drops() {
            let datagrams: [&[u8]; 5] = [b"zero", b"one", b"two", b"three", b"four"];
            for enobufs in [false, true] {
                let unsupported = AtomicBool::new(false);
                let mut chunk_calls = 0usize;
                let mut scalar_called = false;
                let stats = drive_send_batch(
                    &datagrams,
                    &unsupported,
                    |_chunk| {
                        chunk_calls += 1;
                        if chunk_calls == 1 {
                            Ok(2)
                        } else if enobufs {
                            Err(io::Error::from_raw_os_error(105))
                        } else {
                            Err(io::Error::from(io::ErrorKind::WouldBlock))
                        }
                    },
                    |_| {
                        scalar_called = true;
                        Ok(0)
                    },
                );
                assert!(!scalar_called);
                assert!(!unsupported.load(Ordering::Acquire));
                assert_eq!(chunk_calls, 2);
                assert_eq!(
                    stats,
                    SendBatchStats {
                        sent: 2,
                        congestion_dropped: 3,
                        unsent: 3,
                    }
                );
            }
        }

        #[test]
        fn remembered_unsupported_flag_skips_sendmmsg_for_later_batches() {
            let datagrams: [&[u8]; 3] = [b"a", b"b", b"c"];
            let unsupported = AtomicBool::new(true);
            let mut chunk_called = false;
            let mut scalar_sent = 0usize;
            let stats = drive_send_batch(
                &datagrams,
                &unsupported,
                |_| {
                    chunk_called = true;
                    Ok(0)
                },
                |datagram| {
                    scalar_sent += 1;
                    Ok(datagram.len())
                },
            );
            assert!(!chunk_called);
            assert_eq!(scalar_sent, 3);
            assert_eq!(
                stats,
                SendBatchStats {
                    sent: 3,
                    congestion_dropped: 0,
                    unsent: 0,
                }
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn congestion_errors_are_classified_separately_from_route_errors() {
        assert!(is_congestion_send_error(&io::Error::from(
            io::ErrorKind::WouldBlock
        )));
        #[cfg(any(target_os = "linux", target_os = "android"))]
        assert!(is_congestion_send_error(&io::Error::from_raw_os_error(105)));
        #[cfg(any(target_os = "macos", target_os = "ios", target_os = "tvos"))]
        assert!(is_congestion_send_error(&io::Error::from_raw_os_error(55)));
        #[cfg(windows)]
        assert!(is_congestion_send_error(&io::Error::from_raw_os_error(
            10055
        )));
        assert!(!is_congestion_send_error(&io::Error::from(
            io::ErrorKind::NetworkUnreachable
        )));
        assert!(!is_congestion_send_error(&io::Error::from(
            io::ErrorKind::HostUnreachable
        )));
        assert!(!is_congestion_send_error(&io::Error::from(
            io::ErrorKind::ConnectionReset
        )));
    }

    #[test]
    fn nonblocking_recv_batch_returns_would_block_when_idle() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_nonblocking(true).unwrap();
        let mut batch = RecvBatch::new(4, 2048);
        let error = batch.recv(&socket).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
    }

    #[test]
    fn recv_batch_preserves_each_datagrams_sender_and_exact_length() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver.set_nonblocking(true).unwrap();
        let sender_a = UdpSocket::bind("127.0.0.1:0").unwrap();
        let sender_b = UdpSocket::bind("127.0.0.1:0").unwrap();
        let first = vec![0x11; 17];
        let second = vec![0x22; 1400];
        let third = vec![0x33; 9000];
        sender_a
            .send_to(&first, receiver.local_addr().unwrap())
            .unwrap();
        sender_b
            .send_to(&second, receiver.local_addr().unwrap())
            .unwrap();
        sender_a
            .send_to(&third, receiver.local_addr().unwrap())
            .unwrap();

        let mut batch = RecvBatch::new(8, 16_384);
        assert!(wait_readable(&receiver, Duration::from_secs(2)).unwrap());
        let count = batch.recv(&receiver).unwrap();
        assert_eq!(count, 3);
        let mut got: Vec<(SocketAddr, Vec<u8>)> = (0..count)
            .map(|index| (batch.from(index), batch.datagram_mut(index).to_vec()))
            .collect();
        got.sort_by_key(|(_, payload)| payload[0]);
        let a = sender_a.local_addr().unwrap();
        let b = sender_b.local_addr().unwrap();
        assert_eq!(got, vec![(a, first), (b, second), (a, third),]);
    }

    #[test]
    fn repeated_batched_receives_rebuild_pointers_after_in_place_mutation() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver.set_nonblocking(true).unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        let to = receiver.local_addr().unwrap();
        let mut batch = RecvBatch::new(8, 16_384);
        for round in 0..4u8 {
            for slot in 0..3u8 {
                let payload = [round, slot, 0xAA, 0xBB, 0xCC];
                sender.send_to(&payload, to).unwrap();
            }
            assert!(wait_readable(&receiver, Duration::from_secs(2)).unwrap());
            let count = batch.recv(&receiver).unwrap();
            assert_eq!(count, 3);
            for index in 0..count {
                let datagram = batch.datagram_mut(index);
                assert_eq!(datagram[0], round);
                assert_eq!(datagram[1], index as u8);
                for byte in datagram.iter_mut() {
                    *byte ^= 0xFF;
                }
                assert_eq!(datagram[0], round ^ 0xFF);
            }
            // Mutate again after the first pass and before the next receive so each call has to
            // rebuild every `iov_base` from the freshly borrowed payload buffer.
            for index in 0..count {
                batch.datagram_mut(index).fill(round);
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn send_batch_skips_oversized_datagram_and_delivers_later_valid_ones() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender.set_nonblocking(true).unwrap();
        let first = vec![0x11; 32];
        let oversized = vec![0x22; 70_000];
        let third = vec![0x33; 48];
        let datagrams: [&[u8]; 3] = [&first, &oversized, &third];
        let stats = send_batch(&sender, receiver.local_addr().unwrap(), &datagrams);
        assert_eq!(stats.sent, 2);
        assert_eq!(stats.unsent, 1);
        assert_eq!(stats.congestion_dropped, 0);
        let mut buffer = vec![0u8; 256];
        let mut got = Vec::new();
        for _ in 0..2 {
            let (length, _) = receiver.recv_from(&mut buffer).unwrap();
            got.push(buffer[..length].to_vec());
        }
        assert_eq!(got, vec![first, third]);
    }

    #[test]
    fn send_batch_sends_more_than_one_internal_chunk() {
        let receiver = UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let sender = UdpSocket::bind("127.0.0.1:0").unwrap();
        sender.set_nonblocking(true).unwrap();
        let payloads: Vec<Vec<u8>> = (0..40u8)
            .map(|index| {
                let mut payload = vec![index; 16 + usize::from(index) * 7];
                payload[0] = index;
                payload
            })
            .collect();
        let refs: Vec<&[u8]> = payloads.iter().map(Vec::as_slice).collect();
        let stats = send_batch(&sender, receiver.local_addr().unwrap(), &refs);
        assert_eq!(stats.sent, payloads.len());
        assert_eq!(stats.congestion_dropped, 0);

        let mut got = vec![false; payloads.len()];
        let mut buffer = vec![0u8; 2048];
        for _ in 0..payloads.len() {
            let (length, _) = receiver.recv_from(&mut buffer).unwrap();
            let index = buffer[0] as usize;
            assert_eq!(&buffer[..length], payloads[index].as_slice());
            got[index] = true;
        }
        assert!(got.into_iter().all(|seen| seen));
    }
}
