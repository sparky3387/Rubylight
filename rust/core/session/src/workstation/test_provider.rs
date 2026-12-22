//! Shared configurable `WorkstationProvider` test fake for workstation unit tests.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use super::provider::{
    ProviderError, ProviderFrame, ProviderSession, ProviderStart, WorkstationProvider,
};
use super::{
    ClipboardBoundary, DeviceBoundary, Effects, InputBoundary, IsolationEvidence, MediaBoundary,
    PresentationId, SessionEvidence, SessionIdentity,
};

/// Build default verified [`IsolationEvidence`] for `identity` at `sample`.
pub(crate) fn evidence_for(identity: SessionIdentity, sample: u64) -> IsolationEvidence {
    IsolationEvidence {
        sample,
        session: SessionEvidence {
            target: identity,
            target_active: true,
            console_session_id: 1,
            console_account: "S-1-5-21-1000".into(),
            console_active: true,
        },
        media: MediaBoundary {
            display_lease: 13,
            audio_lease: 11,
            display_bound: true,
            audio_bound: true,
        },
        input: InputBoundary {
            desktop_lease: 12,
            targets_worker: true,
            console_isolated: true,
            supported: true,
        },
        clipboard: ClipboardBoundary {
            clipboard_lease: 14,
            isolated: true,
        },
        device: DeviceBoundary {
            device_lease: 15,
            isolated: true,
        },
    }
}

/// Configurable, call-recording [`WorkstationProvider`] fake used across unit tests.
pub(crate) struct FakeProvider {
    pub(crate) identity: SessionIdentity,
    pub(crate) next_sample: u64,
    pub(crate) next_sequence: u64,
    pub(crate) display_lease: u64,
    pub(crate) audio_lease: u64,
    pub(crate) desktop_lease: u64,
    pub(crate) clipboard_lease: u64,
    pub(crate) device_lease: u64,
    pub(crate) initialize_calls: Vec<ProviderStart>,
    pub(crate) observe_calls: Vec<u64>,
    pub(crate) frame_calls: Vec<PresentationId>,
    pub(crate) apply_attempts: Vec<(u64, Effects)>,
    pub(crate) applied: Vec<(u64, Effects)>,
    pub(crate) shutdown_attempts: Vec<u64>,
    pub(crate) shutdown_successes: Vec<u64>,
    pub(crate) observe_plan: VecDeque<Result<IsolationEvidence, ProviderError>>,
    pub(crate) frame_plan: VecDeque<Result<ProviderFrame, ProviderError>>,
    pub(crate) init_error: Option<ProviderError>,
    pub(crate) session_override: Option<ProviderSession>,
    pub(crate) next_observe_identity: Option<SessionIdentity>,
    pub(crate) observe_count: Option<Arc<AtomicUsize>>,
    pub(crate) fail_observe: Option<Arc<AtomicBool>>,
    pub(crate) fail_effects: usize,
    pub(crate) fail_shutdown: usize,
}

/// Default workstation worker identity shared by unit tests.
pub(crate) fn default_identity() -> SessionIdentity {
    SessionIdentity {
        provider: "test-provider".into(),
        session_id: 2,
        account: "S-1-5-21-1000".into(),
        logon_id: 77,
        desktop: "WinSta0\\Default".into(),
        worker_pid: 4242,
        worker_created: 99,
    }
}

impl FakeProvider {
    pub(crate) fn new() -> Self {
        Self {
            identity: default_identity(),
            next_sample: 1,
            next_sequence: 1,
            display_lease: 13,
            audio_lease: 11,
            desktop_lease: 12,
            clipboard_lease: 14,
            device_lease: 15,
            initialize_calls: Vec::new(),
            observe_calls: Vec::new(),
            frame_calls: Vec::new(),
            apply_attempts: Vec::new(),
            applied: Vec::new(),
            shutdown_attempts: Vec::new(),
            shutdown_successes: Vec::new(),
            observe_plan: VecDeque::new(),
            frame_plan: VecDeque::new(),
            init_error: None,
            session_override: None,
            next_observe_identity: None,
            observe_count: None,
            fail_observe: None,
            fail_effects: 0,
            fail_shutdown: 0,
        }
    }

    pub(crate) fn with_identity(mut self, identity: SessionIdentity) -> Self {
        self.identity = identity;
        self
    }

    pub(crate) fn with_simple_leases(mut self) -> Self {
        self.display_lease = 1;
        self.audio_lease = 2;
        self.desktop_lease = 3;
        self.clipboard_lease = 4;
        self.device_lease = 5;
        self
    }

    pub(crate) fn with_observe_controls(
        mut self,
        observes: Arc<AtomicUsize>,
        fail_observe: Arc<AtomicBool>,
    ) -> Self {
        self.observe_count = Some(observes);
        self.fail_observe = Some(fail_observe);
        self
    }

    pub(crate) fn push_observe(&mut self, result: Result<IsolationEvidence, ProviderError>) {
        self.observe_plan.push_back(result);
    }

    pub(crate) fn push_frame(&mut self, result: Result<ProviderFrame, ProviderError>) {
        self.frame_plan.push_back(result);
    }

    pub(crate) fn note_sample(&mut self, sample: u64) {
        self.next_sample = self.next_sample.max(sample + 1);
    }

    fn evidence(&self, target: SessionIdentity, sample: u64) -> IsolationEvidence {
        IsolationEvidence {
            sample,
            session: SessionEvidence {
                target,
                target_active: true,
                console_session_id: 1,
                console_account: "S-1-5-21-1000".into(),
                console_active: true,
            },
            media: MediaBoundary {
                display_lease: self.display_lease,
                audio_lease: self.audio_lease,
                display_bound: true,
                audio_bound: true,
            },
            input: InputBoundary {
                desktop_lease: self.desktop_lease,
                targets_worker: true,
                console_isolated: true,
                supported: true,
            },
            clipboard: ClipboardBoundary {
                clipboard_lease: self.clipboard_lease,
                isolated: true,
            },
            device: DeviceBoundary {
                device_lease: self.device_lease,
                isolated: true,
            },
        }
    }
}

impl WorkstationProvider for FakeProvider {
    fn initialize(&mut self, request: &ProviderStart) -> Result<ProviderSession, ProviderError> {
        self.initialize_calls.push(request.clone());
        if let Some(error) = self.init_error.clone() {
            return Err(error);
        }
        if let Some(session) = self.session_override.clone() {
            return Ok(session);
        }
        Ok(ProviderSession {
            generation: request.generation,
            identity: self.identity.clone(),
        })
    }

    fn observe(&mut self, session: &ProviderSession) -> Result<IsolationEvidence, ProviderError> {
        if let Some(counter) = &self.observe_count {
            counter.fetch_add(1, Ordering::SeqCst);
        }
        self.observe_calls.push(session.generation);
        if self
            .fail_observe
            .as_ref()
            .is_some_and(|flag| flag.load(Ordering::SeqCst))
        {
            return Err(ProviderError::Unavailable);
        }
        if let Some(result) = self.observe_plan.pop_front() {
            if let Ok(evidence) = &result {
                self.note_sample(evidence.sample);
            }
            return result;
        }
        let sample = self.next_sample;
        self.next_sample += 1;
        let target = self
            .next_observe_identity
            .take()
            .unwrap_or_else(|| self.identity.clone());
        Ok(self.evidence(target, sample))
    }

    fn first_frame(
        &mut self,
        session: &ProviderSession,
        presentation: PresentationId,
    ) -> Result<ProviderFrame, ProviderError> {
        self.frame_calls.push(presentation);
        if let Some(result) = self.frame_plan.pop_front() {
            return result;
        }
        let sequence = self.next_sequence;
        self.next_sequence += 1;
        Ok(ProviderFrame {
            identity: session.identity.clone(),
            presentation,
            sequence,
        })
    }

    fn apply_effects(&mut self, generation: u64, effects: Effects) -> Result<(), ProviderError> {
        self.apply_attempts.push((generation, effects));
        if self.fail_effects > 0 {
            self.fail_effects -= 1;
            return Err(ProviderError::failed("apply effects"));
        }
        self.applied.push((generation, effects));
        Ok(())
    }

    fn shutdown(&mut self, generation: u64) -> Result<(), ProviderError> {
        self.shutdown_attempts.push(generation);
        if self.fail_shutdown > 0 {
            self.fail_shutdown -= 1;
            return Err(ProviderError::failed("shutdown"));
        }
        self.shutdown_successes.push(generation);
        Ok(())
    }
}

/// Shared handle around [`FakeProvider`] so a test can mutate provider state mid-operation.
pub(crate) struct SharedProvider(pub(crate) Arc<Mutex<FakeProvider>>);

impl WorkstationProvider for SharedProvider {
    fn initialize(&mut self, request: &ProviderStart) -> Result<ProviderSession, ProviderError> {
        self.0.lock().unwrap().initialize(request)
    }

    fn observe(&mut self, session: &ProviderSession) -> Result<IsolationEvidence, ProviderError> {
        self.0.lock().unwrap().observe(session)
    }

    fn first_frame(
        &mut self,
        session: &ProviderSession,
        presentation: PresentationId,
    ) -> Result<ProviderFrame, ProviderError> {
        self.0.lock().unwrap().first_frame(session, presentation)
    }

    fn apply_effects(&mut self, generation: u64, effects: Effects) -> Result<(), ProviderError> {
        self.0.lock().unwrap().apply_effects(generation, effects)
    }

    fn shutdown(&mut self, generation: u64) -> Result<(), ProviderError> {
        self.0.lock().unwrap().shutdown(generation)
    }
}
