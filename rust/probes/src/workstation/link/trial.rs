//! Two limited processes keep the independently authenticated control link
//! while disconnecting and replacing a separate exercise pipe. Only fixed
//! checkpoints cross that pipe. No marker, window handle or input payload
//! is accepted from a peer. Both processes must independently opt in.

use super::{Peer, Pipe, client, server};
use crate::assess::isolation::Mode;
use anyhow::{Context, Result, ensure};
use butterpollo_win_io::workstation::clipboard::DiagnosticMarker;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[path = "interactive.rs"]
mod interactive;

pub(crate) fn preflight() -> Result<()> {
    if requested()?.is_some() {
        interactive::idle()?;
        crate::input::check_desktop()?;
    }
    Ok(())
}

pub(crate) fn requested() -> Result<Option<Mode>> {
    std::env::var_os("RUBYLIGHT_WORKSTATION_TRIAL")
        .map(|s| {
            s.to_str()
                .and_then(Mode::parse)
                .context("unknown workstation trial")
        })
        .transpose()
}

fn wait<T>(mut poll: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    let start = Instant::now();
    loop {
        ensure!(
            start.elapsed() < Duration::from_secs(3),
            "trial peer timed out"
        );
        if let Some(value) = poll()? {
            return Ok(value);
        }
        std::thread::sleep(Duration::from_millis(4));
    }
}

// Keep the worker's modifier held until Windows reports that the original
// console endpoint actually went away. A missing message or timeout is not
// a disconnect. The final acknowledgement also orders the last two samples.
fn detach(pipe: Pipe, console: bool, mut pump: impl FnMut() -> Result<()>) -> Result<()> {
    use windows::{Win32::Foundation::ERROR_BROKEN_PIPE, core::HRESULT};
    const ARMED: &[u8] = b"armed";
    if console {
        let reply = wait(|| {
            pump()?;
            pipe.receive_bytes()
        })?;
        ensure!(reply == ARMED, "worker not armed for detach");
    } else {
        pipe.send_bytes(ARMED)?;
        wait(|| {
            pump()?;
            match pipe.receive_bytes() {
                Ok(None) => Ok(None),
                Ok(Some(_)) => anyhow::bail!("unexpected message during detach"),
                Err(error)
                    if error
                        .downcast_ref::<windows::core::Error>()
                        .is_some_and(|e| e.code() == HRESULT::from_win32(ERROR_BROKEN_PIPE.0)) =>
                {
                    Ok(Some(()))
                }
                Err(error) => Err(error),
            }
        })?;
    }
    drop(pipe);
    Ok(())
}

struct Side<'a> {
    control: &'a Pipe,
    peer: Peer,
    console: bool,
    verify: &'a mut dyn FnMut() -> Result<()>,
}

impl Side<'_> {
    fn attach(&mut self, mode: Mode) -> Result<(Pipe, String)> {
        (self.verify)()?;
        let (pipe, id) = if self.console {
            let (pipe, id) = server()?;
            self.control.send(&(mode.name(), &id))?;
            wait(|| Ok(pipe.connected(self.peer.pid)?.then_some(())))?;
            (pipe, id)
        } else {
            let (kind, id) = wait(|| self.control.receive::<(String, String)>())?;
            ensure!(kind == mode.name(), "trial mode mismatch");
            (client(&id, self.peer)?, id)
        };
        (self.verify)()?;
        Ok((pipe, id))
    }

    fn synchronize(
        &mut self,
        pipe: &Pipe,
        step: u8,
        mut pump: impl FnMut() -> Result<()>,
    ) -> Result<()> {
        (self.verify)()?;
        pipe.send_bytes(&[step, u8::from(self.console)])?;
        let reply = wait(|| {
            pump()?;
            pipe.receive_bytes()
        })?;
        ensure!(
            reply == [step, u8::from(!self.console)],
            "unexpected trial checkpoint"
        );
        pump()?;
        (self.verify)()
    }

    fn run(&mut self, mode: Mode) -> Result<Value> {
        let (first, original) = self.attach(mode)?;
        let mut prepared = Trial::prepare(mode, self.console);
        // Both windows must already have focus, or both boards must already
        // be empty and covered by their own subscriptions. Return a fixed
        // refusal for offline assessment without sharing desktop details.
        first.send_bytes(&[0, u8::from(self.console), u8::from(prepared.is_ok())])?;
        let ready = wait(|| {
            if let Ok(trial) = &mut prepared {
                trial.pump()?;
            }
            first.receive_bytes()
        })?;
        ensure!(
            matches!(ready.as_slice(), [0, role, 0 | 1] if *role == u8::from(!self.console)),
            "unexpected trial readiness"
        );
        if prepared.is_err() || ready[2] == 0 {
            let reason = match prepared.as_ref().err().map(ToString::to_string).as_deref() {
                None => "peer_not_ready",
                Some("console idle time unconfirmed") => "console_idle",
                Some("invalid or expired console idle confirmation") => "idle_confirmation",
                Some("local foreground changed") => "foreground",
                Some("trial window changed") => "window",
                Some("unexpected input or focus loss") => "input_or_focus",
                Some("unexpected pointer or held state") => "pointer_or_key",
                Some("input desktop changed") => "desktop",
                _ => "preparation",
            };
            return Ok(json!({"mode":mode.name(), "status":"not_ready", "reason":reason}));
        }
        let mut trial = prepared?;
        (self.verify)()?;
        trial.sample()?;
        for step in 1..=3 {
            (self.verify)()?;
            match &mut trial {
                Trial::Input(window) if step == 1 => window.exercise(&mut self.verify)?,
                Trial::Input(window) if step == 3 => window.hold()?,
                Trial::Clipboard {
                    marker, published, ..
                } if step == if self.console { 1 } else { 2 } => {
                    marker.publish()?;
                    *published = true;
                }
                _ => {}
            }
            self.synchronize(&first, step, || trial.pump())?;
            trial.sample()?;
        }
        // End the attachment with a held modifier. Its key-up is required
        // on the original foreground desktop before another pipe can open.
        detach(first, self.console, || trial.pump())?;
        let detached = Instant::now();
        if let Trial::Input(window) = &mut trial {
            window.disconnected()?;
        }
        for _ in 0..3 {
            let until = Instant::now() + Duration::from_millis(250);
            while Instant::now() < until {
                trial.pump()?;
                std::thread::sleep(Duration::from_millis(5));
            }
            (self.verify)()?;
            trial.sample()?;
        }
        let (second, attachment) = self.attach(mode)?;
        ensure!(attachment != original, "trial attachment reused");
        self.synchronize(&second, 4, || trial.pump())?;
        let gap = detached.elapsed().as_millis();
        ensure!((750..=5000).contains(&gap), "trial reconnect expired");
        trial.sample()?;
        for step in 5..=8 {
            match &mut trial {
                Trial::Input(window) if step == 5 => window.resumed()?,
                Trial::Clipboard {
                    marker, published, ..
                } if step == if self.console { 6 } else { 7 } => {
                    marker.clear()?;
                    *published = false;
                }
                _ => {}
            }
            self.synchronize(&second, step, || trial.pump())?;
            trial.sample()?;
        }
        let evidence = match &mut trial {
            Trial::Input(window) => window.finish()?,
            Trial::Clipboard {
                samples, published, ..
            } => {
                ensure!(
                    !*published && samples.len() == 12,
                    "incomplete clipboard trial"
                );
                json!({"history":false,"roaming":false,"redirection":false,
                    "before":&samples[..4],"detached":&samples[4..7],"resumed":&samples[7..],
                    "foreign_samples":0,"cleared_owned_marker":true})
            }
        };
        self.synchronize(&second, 9, || trial.pump())?;
        Ok(json!({
            "version":1,"mode":mode.name(),"side":if self.console {"console"} else {"child"},
            "attachment":attachment,"detached_ms":gap,"reconnected":true,
            "evidence":evidence,"isolation_verified":false
        }))
    }
}

enum Trial {
    Input(interactive::Window),
    Clipboard {
        marker: DiagnosticMarker,
        samples: Vec<&'static str>,
        local: &'static str,
        published: bool,
    },
}

impl Trial {
    fn prepare(mode: Mode, console: bool) -> Result<Self> {
        match mode {
            Mode::Input => Ok(Self::Input(interactive::Window::open(console)?)),
            Mode::Clipboard => {
                if console {
                    interactive::idle()?;
                }
                Ok(Self::Clipboard {
                    marker: DiagnosticMarker::prepare()?,
                    samples: Vec::new(),
                    local: if console { "console" } else { "child" },
                    published: false,
                })
            }
        }
    }

    fn pump(&mut self) -> Result<()> {
        if let Self::Input(window) = self {
            window.check()?;
        }
        Ok(())
    }

    fn sample(&mut self) -> Result<()> {
        match self {
            Self::Input(window) => window.check(),
            Self::Clipboard {
                marker,
                samples,
                local,
                published,
            } => {
                marker.sample()?;
                samples.push(if *published { *local } else { "empty" });
                Ok(())
            }
        }
    }
}

pub(super) fn console(
    control: &Pipe,
    peer: Peer,
    mode: Mode,
    mut verify: impl FnMut() -> Result<()>,
) -> Result<Value> {
    Side {
        control,
        peer,
        console: true,
        verify: &mut verify,
    }
    .run(mode)
}

pub(super) fn child(
    control: &Pipe,
    peer: Peer,
    mode: Mode,
    mut verify: impl FnMut() -> Result<()>,
) -> Result<Value> {
    verify()?;
    control.send_bytes(mode.name().as_bytes())?;
    Side {
        control,
        peer,
        console: false,
        verify: &mut verify,
    }
    .run(mode)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn worker_requires_an_actual_broken_pipe_before_release() -> Result<()> {
        let peer = Peer::check(
            std::process::id(),
            butterpollo_win_io::process::current_session()?,
        )?;
        let (sender, id) = server()?;
        let receiver = client(&id, peer)?;
        ensure!(sender.connected(peer.pid)?, "missing local peer");
        let worker = std::thread::spawn(move || detach(receiver, false, || Ok(())));
        detach(sender, true, || Ok(()))?;
        worker.join().unwrap()?;

        let (sender, id) = server()?;
        let receiver = client(&id, peer)?;
        ensure!(sender.connected(peer.pid)?, "missing local peer");
        sender.send_bytes(b"disconnected")?;
        assert!(detach(receiver, false, || Ok(())).is_err());
        Ok(())
    }
}
