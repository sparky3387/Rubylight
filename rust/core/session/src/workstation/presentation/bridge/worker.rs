//! Limited worker end. GPU images never leave this thread. At most one
//! captured image or one asynchronous encoder submission may be outstanding.

use super::{
    Binding, CAPTURE_MAX_AGE, ENCODE_WAIT, Port, ProviderError, Reply, Request, Result, Topology,
    WAIT, decode, encode, fragments, require, send,
};
use crate::workstation::presentation::feed::{Output, StreamFormat, WindowSource};
use std::time::{Duration, Instant};

enum Phase<I> {
    Empty,
    Captured(u64, I),
    Encoding(u64, Instant),
}

/// A single authenticated pipe and an already verified local window.
/// Dropping the worker releases the native image, encoder and capture.
pub struct Worker<P, S: WindowSource> {
    active: Option<Active<P, S>>,
    released: Option<Released<P>>,
}

// The out-of-band emergency fence can arrive before CloseInput. Keep
// only enough state to acknowledge that exact released stream once. No
// window, capture, input endpoint or image can be recovered from this state.
struct Released<P> {
    port: P,
    key: [u8; 16],
    sequence: u64,
    stream: u64,
    deadline: Instant,
}

impl<P: Port> Released<P> {
    fn pump(&mut self) -> Result<bool> {
        require(Instant::now() < self.deadline)?;
        let Some(message) = self.port.try_receive()? else {
            return Ok(false);
        };
        let sequence = self
            .sequence
            .checked_add(1)
            .ok_or(ProviderError::Unavailable)?;
        let reply = match decode(self.key, sequence, &message)? {
            Request::CloseInput { stream } if stream == self.stream => {
                Reply::InputClosed { stream }
            }
            Request::CheckInput { stream } if stream == self.stream => Reply::InputStatus {
                stream,
                active: false,
            },
            _ => return Err(ProviderError::Unavailable),
        };
        send(
            &mut self.port,
            &encode(self.key, sequence, reply)?,
            self.deadline,
        )?;
        Ok(true)
    }
}

struct Active<P, S: WindowSource> {
    input: Option<super::input::Route>,
    application: Option<u64>,
    topology: Option<Topology>,
    format: StreamFormat,
    phase: Phase<S::Image>,
    source: S,
    port: P,
    key: [u8; 16],
    sequence: u64,
    last: Option<Instant>,
    last_picture: Option<u64>,
    activity: Instant,
}

impl<P: Port, S: WindowSource> Worker<P, S>
where
    S::Encoded: AsRef<[u8]>,
{
    pub fn new(port: P, binding: Binding, mut source: S) -> Result<Self> {
        source.recheck()?;
        let format = source.stream_format()?;
        Ok(Self {
            released: None,
            active: Some(Active {
                input: None,
                application: binding.selection().application_id(),
                topology: None,
                format,
                phase: Phase::Empty,
                source,
                port,
                key: binding.key(),
                sequence: 0,
                last: None,
                last_picture: None,
                activity: Instant::now(),
            }),
        })
    }

    /// Local emergency fence, independent of the coordinator's media loop.
    pub fn release_input(&mut self) -> Result<()> {
        if let Some(active) = self.active.as_mut()
            && let Some(input) = active.input.take()
        {
            input.interrupt()?;
        }
        Ok(())
    }

    /// Immediately release held controls and discard capture on a local
    /// emergency stop. A racing close must still obtain proof of release.
    pub fn fence(&mut self) -> Result<()> {
        if let Some(mut active) = self.active.take()
            && let Some(input) = active.input.take()
        {
            let stream = input.interrupt()?;
            self.released = Some(Released {
                port: active.port,
                key: active.key,
                sequence: active.sequence,
                stream,
                deadline: Instant::now() + WAIT,
            });
        }
        Ok(())
    }

    /// Drop the matching capture before acknowledging a local withdrawal,
    /// even if the host never asks for another picture.
    pub fn withdraw_application(&mut self, id: u64) -> bool {
        if self
            .active
            .as_ref()
            .is_some_and(|feed| feed.application == Some(id))
        {
            self.active = None;
            return true;
        }
        false
    }

    /// Process one message, yielding to the lifecycle and heartbeat loop
    /// between requests. A refusal permanently closes this source.
    pub fn pump(&mut self) -> Result<bool> {
        if let Some(mut released) = self.released.take() {
            if released.pump()? {
                return Ok(true);
            }
            self.released = Some(released);
            return Ok(false);
        }
        let active = self.active.as_mut().ok_or(ProviderError::Unavailable)?;
        let result = active.pump();
        if result.is_err() {
            self.active = None;
        }
        result
    }
}

const ACTIVITY_TIMEOUT: Duration = Duration::from_secs(30);

impl<P: Port, S: WindowSource> Active<P, S>
where
    S::Encoded: AsRef<[u8]>,
{
    fn workspace_displays(&mut self) -> Result<&Topology> {
        require(self.application.is_some() && self.format.window().is_some())?;
        let observed = self.source.workspace_displays()?;
        if let Some(first) = &self.topology {
            require(first == &observed)?;
        }
        Ok(self.topology.get_or_insert(observed))
    }

    fn verify_workspace(&mut self) -> Result<()> {
        if self.topology.is_some() {
            self.workspace_displays()?;
        }
        Ok(())
    }

    fn pump(&mut self) -> Result<bool> {
        // Abandoned hosts must not leave a native capture running indefinitely,
        // while surviving cold hardware encoder init across sibling windows.
        require(self.activity.elapsed() < ACTIVITY_TIMEOUT)?;
        if let Phase::Encoding(_, started) = self.phase {
            require(started.elapsed() < ENCODE_WAIT)?;
        }
        if let Some(route) = &mut self.input {
            route.check_held(Instant::now())?;
        }
        let Some(message) = self.port.try_receive()? else {
            return Ok(false);
        };
        self.activity = Instant::now();
        self.sequence = self
            .sequence
            .checked_add(1)
            .ok_or(ProviderError::Unavailable)?;
        let request = decode(self.key, self.sequence, &message)?;
        require(matches!(request, Request::Describe {}) == (self.sequence == 1))?;
        // A Check request is itself the read-only full check: verify any pinned
        // workspace topology and the source once before replying, instead of
        // bracketing that no-op with a second duplicate pre/post pair.
        let check_only = matches!(request, Request::Check {});
        let poll_request = matches!(request, Request::Poll { .. });
        let checks_workspace_after =
            matches!(request, Request::Encode { .. } | Request::Poll { .. });
        if !check_only {
            if poll_request {
                self.verify_workspace()?;
            }
            self.source.recheck()?;
        }
        let (reply, picture) = match request {
            Request::GameAudio {
                image,
                packet_ms,
                high_quality,
            } => {
                require(self.application.is_some() && self.last_picture == Some(image))?;
                let format = super::audio::Format::new(packet_ms, high_quality)?;
                let packet = self.source.game_audio(format)?;
                self.source.recheck()?;
                let (length, age_ns) = match packet.as_ref() {
                    Some(frame) => {
                        require(frame.format == format)?;
                        let age = frame.captured.elapsed();
                        require(age < super::audio::EXPIRY)?;
                        (frame.bytes.len() as u16, age.as_nanos() as u64)
                    }
                    None => (0, 0),
                };
                let deadline = self.activity + super::audio::EXPIRY;
                let reply = Reply::GameAudio {
                    image,
                    length,
                    age_ns,
                };
                send(
                    &mut self.port,
                    &encode(self.key, self.sequence, reply)?,
                    deadline,
                )?;
                if let Some(frame) = packet {
                    fragments::send(self.key, self.sequence, &frame.bytes, |part| {
                        send(&mut self.port, part, deadline)
                    })?;
                }
                return Ok(true);
            }
            Request::Describe {} => {
                let format = self.format;
                (
                    Reply::Format {
                        rate_millihz: format.rate_millihz(),
                        bitrate_kbps: format.bitrate_kbps(),
                        full_chroma: format.full_chroma(),
                        capture_lead_ns: self
                            .source
                            .capture_lead()
                            .as_nanos()
                            .try_into()
                            .map_err(|_| ProviderError::Unavailable)?,
                        window: format.window(),
                    },
                    None,
                )
            }
            Request::OpenInput { image } => {
                require(self.last_picture == Some(image) && self.input.is_none())?;
                self.input = super::input::Route::open(self.sequence, &mut self.source)?;
                (
                    Reply::InputOpened {
                        stream: self.sequence,
                        supported: self.input.is_some(),
                    },
                    None,
                )
            }
            Request::SendInput {
                stream,
                image,
                event,
            } => {
                require(self.last_picture == Some(image))?;
                let route = self.input.as_mut().ok_or(ProviderError::Unavailable)?;
                let delivered = route.deliver(stream, &mut self.source, event)?;
                if !delivered {
                    // A refusal also acknowledges release of prior held
                    // controls. Do not send it if cleanup is uncertain.
                    self.input
                        .take()
                        .ok_or(ProviderError::Unavailable)?
                        .close(stream)?;
                }
                (Reply::InputResult { stream, delivered }, None)
            }
            Request::CheckInput { stream } => {
                let route = self.input.as_mut().ok_or(ProviderError::Unavailable)?;
                let active = route.status(stream)?;
                if !active {
                    // This reply acknowledges the release. A new endpoint
                    // is possible only with a fresh OpenInput sequence.
                    self.input = None;
                }
                (Reply::InputStatus { stream, active }, None)
            }
            Request::CloseInput { stream } => {
                self.input
                    .take()
                    .ok_or(ProviderError::Unavailable)?
                    .close(stream)?;
                (Reply::InputClosed { stream }, None)
            }
            Request::ObserveTarget { image, target } => {
                require(self.last_picture == Some(image))?;
                let observation = self.source.observe_target(target)?;
                (Reply::TargetObserved { image, observation }, None)
            }
            Request::WorkspaceDisplays {} => (
                Reply::WorkspaceDisplays {
                    topology: hex::encode(self.workspace_displays()?.encode()),
                },
                None,
            ),
            Request::Check {} => {
                self.verify_workspace()?;
                self.source.recheck()?;
                (Reply::Checked {}, None)
            }
            Request::RefreshCapture {} => {
                require(!matches!(self.phase, Phase::Encoding(..)))?;
                self.phase = Phase::Empty;
                // Preserve the timestamp floor and the original source pins.
                // Refreshing must never re-authorize a discarded image.
                self.source.refresh_capture()?;
                (Reply::Refreshed {}, None)
            }
            Request::Acquire {} => {
                require(!matches!(self.phase, Phase::Encoding(..)))?;
                self.phase = Phase::Empty;
                match self.source.acquire()? {
                    Some((stamp, image)) => {
                        let age = Instant::now()
                            .checked_duration_since(stamp)
                            .ok_or(ProviderError::Unavailable)?;
                        if self.last.is_some_and(|last| stamp <= last) || age >= CAPTURE_MAX_AGE {
                            (Reply::Idle {}, None)
                        } else {
                            self.last = Some(stamp);
                            self.phase = Phase::Captured(self.sequence, image);
                            (
                                Reply::Captured {
                                    age_ns: age.as_nanos() as u64,
                                },
                                None,
                            )
                        }
                    }
                    None => (Reply::Idle {}, None),
                }
            }
            Request::Encode {
                image,
                keyframe,
                bitrate_kbps,
            } => {
                let Phase::Captured(id, pixels) = std::mem::replace(&mut self.phase, Phase::Empty)
                else {
                    return Err(ProviderError::Unavailable);
                };
                require(id == image && (1..=self.format.bitrate_kbps()).contains(&bitrate_kbps))?;
                require(self.last.is_some_and(|stamp| stamp.elapsed() < WAIT))?;
                let started = Instant::now();
                let output = self.source.encode(pixels, keyframe, bitrate_kbps)?;
                self.output(id, started, output)?
            }
            Request::Poll { image } => {
                let Phase::Encoding(id, started) = self.phase else {
                    return Err(ProviderError::Unavailable);
                };
                require(id == image)?;
                let output = self.source.poll()?;
                self.output(id, started, output)?
            }
        };
        if !check_only {
            if checks_workspace_after {
                self.verify_workspace()?;
            }
            self.source.recheck()?;
        }
        let deadline = Instant::now() + WAIT;
        send(
            &mut self.port,
            &encode(self.key, self.sequence, reply)?,
            deadline,
        )?;
        if let Some(data) = picture {
            fragments::send(self.key, self.sequence, data.as_ref(), |part| {
                send(&mut self.port, part, deadline)
            })?;
        }
        Ok(true)
    }

    fn output(
        &mut self,
        image: u64,
        started: Instant,
        output: Output<S::Encoded>,
    ) -> Result<(Reply, Option<S::Encoded>)> {
        require(started.elapsed() < ENCODE_WAIT)?;
        match output {
            Output::Pending => {
                self.phase = Phase::Encoding(image, started);
                Ok((Reply::Pending { image }, None))
            }
            Output::Whole { data, independent } => {
                let len = data.as_ref().len();
                require((1..=fragments::MAX_FRAME).contains(&len))?;
                self.phase = Phase::Empty;
                // A failed send permanently retires the pipe before it can
                // answer any query about this picture.
                self.last_picture = Some(image);
                Ok((
                    Reply::Picture {
                        image,
                        length: len as u32,
                        independent,
                    },
                    Some(data),
                ))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[derive(Default)]
    struct Pipe {
        request: Option<Vec<u8>>,
        reply: Option<Vec<u8>>,
    }
    impl Port for Pipe {
        fn try_send(&mut self, data: &[u8]) -> Result<bool> {
            self.reply = Some(data.to_vec());
            Ok(true)
        }
        fn try_receive(&mut self) -> Result<Option<Vec<u8>>> {
            Ok(self.request.take())
        }
    }

    #[test]
    fn fenced_pipe_only_acknowledges_the_released_route_and_next_sequence() {
        let reply = |request, seq, key| {
            let mut fence = Released {
                port: Pipe {
                    request: Some(encode(key, seq, request).unwrap()),
                    reply: None,
                },
                key: [1; 16],
                sequence: 7,
                stream: 2,
                deadline: Instant::now() + WAIT,
            };
            fence.pump().ok()?;
            decode::<Reply>([1; 16], 8, &fence.port.reply?).ok()
        };
        assert!(matches!(
            reply(Request::CloseInput { stream: 2 }, 8, [1; 16]),
            Some(Reply::InputClosed { stream: 2 })
        ));
        assert!(matches!(
            reply(Request::CheckInput { stream: 2 }, 8, [1; 16]),
            Some(Reply::InputStatus {
                stream: 2,
                active: false
            })
        ));
        assert!(reply(Request::CloseInput { stream: 3 }, 8, [1; 16]).is_none());
        assert!(reply(Request::CloseInput { stream: 2 }, 7, [1; 16]).is_none());
        assert!(reply(Request::CloseInput { stream: 2 }, 8, [2; 16]).is_none());
        assert!(reply(Request::Acquire {}, 8, [1; 16]).is_none());
        assert!(
            reply(
                Request::SendInput {
                    stream: 2,
                    image: 1,
                    event: [0; 16]
                },
                8,
                [1; 16]
            )
            .is_none()
        );
    }
}
