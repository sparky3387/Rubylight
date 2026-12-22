//! Portable bridge between a retained Windows child session and a pinned worker.
//!
//! [`ChildProvider`] joins the desktop connection provider and the worker for one
//! workstation generation. The desktop connection outlives client detach and is only
//! ended during explicit shutdown or failed-start rollback. Every worker observation
//! and frame is bracketed by desktop identity checks, and cleanup is always forwarded
//! to the worker even when the desktop identity can no longer be verified.

use super::provider::{
    ProviderError, ProviderFrame, ProviderSession, ProviderStart, WorkstationProvider,
};
use super::{
    Effects, IsolationEvidence, PresentationId, SessionEvidence, SessionIdentity,
    presentation::{
        Surface,
        bridge::{AccessUnit, Leases, Selection},
        feed::{Feed, WindowSource},
    },
    supervisor::{Application, LaunchReply, LaunchRequest, SupervisedDesktop, VideoLauncher},
};

/// The parent console and child Windows session pair for one retained connection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChildSessions {
    pub parent: u32,
    pub child: u32,
}

impl ChildSessions {
    pub(super) fn validate(self) -> Result<(), ProviderError> {
        if matches!(self.parent, 0 | u32::MAX)
            || matches!(self.child, 0 | u32::MAX)
            || self.parent == self.child
        {
            return Err(ProviderError::failed("invalid child session pair"));
        }
        Ok(())
    }
}

/// Desktop connection boundary for the retained child session.
pub trait ChildDesktop {
    fn connect(&mut self, generation: u64) -> Result<ChildSessions, ProviderError>;
    fn recheck(&mut self, generation: u64) -> Result<ChildSessions, ProviderError>;
    /// Read immediately after recheck. A desktop that launched a helper
    /// must return its independently checked identity or an error. Bare
    /// connection owners have no separate process binding.
    fn pinned_worker(&self, generation: u64) -> Result<Option<SessionEvidence>, ProviderError>;
    /// Run one operation between fresh checks of the same desktop and worker.
    /// The operation's own outcome is part of T, so even a failed operation
    /// must pass the final checks. Cleanup never uses this path.
    fn with_checked_worker<T>(
        &mut self,
        generation: u64,
        pair: ChildSessions,
        run: impl FnOnce(Option<&SessionEvidence>) -> Result<T, ProviderError>,
    ) -> Result<T, ProviderError>
    where
        Self: Sized,
    {
        if self.recheck(generation)? != pair {
            return Err(ProviderError::failed("desktop session identity changed"));
        }
        let pinned = self.pinned_worker(generation)?;
        let result = run(pinned.as_ref());
        if self.recheck(generation)? != pair || self.pinned_worker(generation)? != pinned {
            return Err(ProviderError::failed("desktop session identity changed"));
        }
        result
    }

    /// Cancel only an unstarted preparation for this desktop. A desktop
    /// without a supervised launcher has no suspended instance to release.
    fn cancel_application(&mut self, _generation: u64) -> Result<(), ProviderError> {
        Ok(())
    }
    /// End only the owned generation. Must be idempotent after a partial start and is
    /// never called for detach or provider loss.
    fn end(&mut self, generation: u64) -> Result<(), ProviderError>;
}

/// Worker pinned to one logon and process instance. Both cleanup methods
/// must accept a partially completed or never-started bind for this generation.
/// A failed bind must not leave the coordinator unable to roll back the desktop.
pub trait ChildWorker {
    fn bind(
        &mut self,
        start: &ProviderStart,
        sessions: ChildSessions,
        pinned: Option<&SessionEvidence>,
    ) -> Result<SessionEvidence, ProviderError>;
    fn observe(&mut self, session: &ProviderSession) -> Result<IsolationEvidence, ProviderError>;
    fn first_frame(
        &mut self,
        session: &ProviderSession,
        presentation: PresentationId,
    ) -> Result<ProviderFrame, ProviderError>;
    fn apply_effects(&mut self, generation: u64, effects: Effects) -> Result<(), ProviderError>;
    fn shutdown(&mut self, generation: u64) -> Result<(), ProviderError>;
    /// Clear persistent ownership only after the desktop acknowledges End.
    fn desktop_ended(&mut self, _generation: u64) -> Result<(), ProviderError> {
        Ok(())
    }
}

struct Owned {
    generation: u64,
    sessions: Option<ChildSessions>,
    identity: Option<SessionIdentity>,
    worker_pinned: bool,
    desktop_lost: bool,
    worker_shutdown: bool,
}

/// Workstation provider over one retained desktop connection and one pinned worker.
pub struct ChildProvider<D, W> {
    desktop: D,
    worker: W,
    owned: Option<Owned>,
    last_ended: Option<u64>,
}

impl<L: VideoLauncher, W: ChildWorker> ChildProvider<SupervisedDesktop<L>, W> {
    fn check_worker(&self, surface: &Surface) -> Result<(), ProviderError> {
        let session = &surface.provider;
        self.owned
            .as_ref()
            .filter(|o| {
                o.generation == session.generation
                    && o.worker_pinned
                    && !o.desktop_lost
                    && !o.worker_shutdown
                    && o.identity.as_ref() == Some(&session.identity)
            })
            .ok_or(ProviderError::Unavailable)?;
        Ok(())
    }

    pub(super) fn withdraw_application(
        &mut self,
        generation: u64,
        id: u64,
    ) -> Result<bool, ProviderError> {
        let Some(key) = self.desktop.approval(generation, id) else {
            return Ok(false);
        };
        self.desktop.withdraw_application(generation, key)?;
        Ok(true)
    }

    pub(super) fn application_launch(
        &mut self,
        surface: &Surface,
        request: LaunchRequest,
        still_allowed: impl FnOnce() -> bool,
    ) -> Result<LaunchReply, ProviderError> {
        self.check_worker(surface)?;
        self.desktop
            .application_launch(surface, request, still_allowed)
    }

    pub(super) fn select_video(
        &mut self,
        surface: &Surface,
        application: Application,
    ) -> Result<Selection, ProviderError> {
        self.check_worker(surface)?;
        self.desktop.select_video(surface, application)
    }

    pub(super) fn video(
        &mut self,
        leases: &mut Leases,
        selection: Selection,
        surface: Surface,
    ) -> Result<Feed<impl WindowSource<Encoded = AccessUnit> + use<L, W>>, ProviderError> {
        self.check_worker(&surface)?;
        self.desktop.video(leases, selection, surface)
    }
}

impl<D: ChildDesktop, W: ChildWorker> ChildProvider<D, W> {
    pub fn new(desktop: D, worker: W) -> Self {
        Self {
            desktop,
            worker,
            owned: None,
            last_ended: None,
        }
    }

    /// Bracket worker binding, reads and frame capture with live rechecks.
    /// A failed worker operation can also coincide with a desktop change.
    /// Cleanup deliberately does not go through this path.
    pub(super) fn checked<T>(
        &mut self,
        generation: u64,
        expected: Option<&SessionIdentity>,
        run: impl FnOnce(&mut W, ChildSessions, Option<&SessionEvidence>) -> Result<T, ProviderError>,
    ) -> Result<T, ProviderError> {
        let owned = self
            .owned
            .as_mut()
            .filter(|o| o.generation == generation && !o.desktop_lost && !o.worker_shutdown)
            .ok_or(ProviderError::Unavailable)?;
        if owned.identity.as_ref() != expected {
            return Err(ProviderError::failed("mixed worker identity"));
        }
        let pair = owned.sessions.ok_or(ProviderError::Unavailable)?;
        // Fence first. A failed or interrupted recheck cannot revive the
        // old binding just because the next observation looks familiar.
        owned.desktop_lost = true;
        let (worker_pinned, result) =
            self.desktop
                .with_checked_worker(generation, pair, |pinned| {
                    if expected.is_some() && owned.worker_pinned != pinned.is_some() {
                        return Err(ProviderError::failed("worker binding changed"));
                    }
                    if let Some(proof) = pinned {
                        validate_session_evidence(proof, pair, expected)?;
                    }
                    Ok((pinned.is_some(), run(&mut self.worker, pair, pinned)))
                })?;
        owned.worker_pinned = worker_pinned;
        owned.desktop_lost = false;
        result
    }

    /// Cheap per-batch ownership check for the bounded playback fast path.
    /// The coordinator still runs the full desktop, helper and worker
    /// observation on its bounded-period verifier; this only rejects a
    /// generation/identity mismatch or a worker that was already fenced
    /// without taking the blocking desktop/helper ping path.
    pub(super) fn check_playback(&self, session: &ProviderSession) -> Result<(), ProviderError> {
        self.owned
            .as_ref()
            .filter(|owned| {
                owned.generation == session.generation
                    && owned.worker_pinned
                    && !owned.desktop_lost
                    && !owned.worker_shutdown
                    && owned.identity.as_ref() == Some(&session.identity)
            })
            .map(|_| ())
            .ok_or(ProviderError::Unavailable)
    }

    /// Keep the desktop fenced until the operation and its fresh, independent
    /// worker observation have both completed. Neither result can escape a
    /// failed final desktop or process identity check.
    pub(super) fn checked_observed<T>(
        &mut self,
        session: &ProviderSession,
        run: impl FnOnce(&mut W, Option<&SessionEvidence>) -> Result<T, ProviderError>,
    ) -> Result<(T, IsolationEvidence), ProviderError> {
        self.checked(
            session.generation,
            Some(&session.identity),
            |worker, pair, pinned| {
                let value = run(worker, pinned)?;
                let evidence = worker.observe(session)?;
                validate_session_evidence(&evidence.session, pair, Some(&session.identity))?;
                Ok((value, evidence))
            },
        )
    }
}

impl<D: ChildDesktop, W: ChildWorker> WorkstationProvider for ChildProvider<D, W> {
    fn initialize(&mut self, request: &ProviderStart) -> Result<ProviderSession, ProviderError> {
        let generation = request.generation;
        if self.owned.is_some() || generation <= self.last_ended.unwrap_or(0) {
            return Err(ProviderError::failed("generation already owned or retired"));
        }
        let owned = self.owned.insert(Owned {
            generation,
            sessions: None,
            identity: None,
            worker_pinned: false,
            desktop_lost: false,
            worker_shutdown: false,
        });
        let sessions = self.desktop.connect(generation)?;
        sessions.validate()?;
        owned.sessions = Some(sessions);
        let evidence = self.checked(generation, None, |worker, pair, pinned| {
            let evidence = worker.bind(request, pair, pinned)?;
            if pinned.is_some_and(|proof| proof != &evidence) {
                return Err(ProviderError::failed(
                    "worker differs from the supervised process",
                ));
            }
            Ok(evidence)
        })?;
        validate_session_evidence(&evidence, sessions, None)?;
        let identity = evidence.target;
        let owned = self.owned.as_mut().ok_or(ProviderError::Unavailable)?;
        owned.identity = Some(identity.clone());
        Ok(ProviderSession {
            generation,
            identity,
        })
    }

    fn observe(&mut self, session: &ProviderSession) -> Result<IsolationEvidence, ProviderError> {
        self.checked_observed(session, |_, _| Ok(()))
            .map(|(_, evidence)| evidence)
    }

    fn first_frame(
        &mut self,
        session: &ProviderSession,
        presentation: PresentationId,
    ) -> Result<ProviderFrame, ProviderError> {
        self.checked(
            session.generation,
            Some(&session.identity),
            |worker, _, _| {
                let frame = worker.first_frame(session, presentation)?;
                if frame.identity != session.identity || frame.presentation != presentation {
                    return Err(ProviderError::failed("mixed worker frame identity"));
                }
                Ok(frame)
            },
        )
    }

    fn apply_effects(&mut self, generation: u64, effects: Effects) -> Result<(), ProviderError> {
        match &self.owned {
            Some(owned) if owned.generation == generation => {
                if owned.worker_shutdown {
                    return Ok(());
                }
                // Never let an unavailable launcher skip input/media cleanup.
                let cleanup = self.worker.apply_effects(generation, effects);
                if effects.stop_media || effects.release_input || effects.close_channels {
                    let cancelled = self.desktop.cancel_application(generation);
                    cleanup.and(cancelled)
                } else {
                    cleanup
                }
            }
            None if self.last_ended == Some(generation) => Ok(()),
            _ => Err(ProviderError::failed("not the owned generation")),
        }
    }

    fn shutdown(&mut self, generation: u64) -> Result<(), ProviderError> {
        if self.owned.is_none() && self.last_ended == Some(generation) {
            return Ok(());
        }
        let owned = self
            .owned
            .as_mut()
            .filter(|o| o.generation == generation)
            .ok_or_else(|| ProviderError::failed("not the owned generation"))?;
        owned.desktop_lost = true;
        if !owned.worker_shutdown {
            self.worker.shutdown(generation)?;
            owned.worker_shutdown = true;
        }
        self.desktop.end(generation)?;
        self.worker.desktop_ended(generation)?;
        self.owned = None;
        self.last_ended = Some(generation);
        Ok(())
    }
}

fn validate_session_evidence(
    evidence: &SessionEvidence,
    sessions: ChildSessions,
    expected: Option<&SessionIdentity>,
) -> Result<(), ProviderError> {
    evidence
        .verify()
        .map_err(|loss| ProviderError::failed(format!("invalid session evidence: {loss:?}")))?;
    if evidence.target.session_id != sessions.child
        || evidence.console_session_id != sessions.parent
    {
        return Err(ProviderError::failed(
            "session evidence does not match child sessions",
        ));
    }
    if let Some(expected) = expected
        && evidence.target != *expected
    {
        return Err(ProviderError::failed("mixed worker identity"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workstation::{
        AccessPath, ClipboardBoundary, DeviceBoundary, InputBoundary, LockPolicy, MediaBoundary,
        Permissions, Role,
        provider::{
            AttachRequest, Coordinator, CoordinatorError, CoordinatorPhase, DeviceSession,
            EndConfirmation, StartRequest,
        },
    };
    use std::cell::{RefCell, RefMut};
    use std::collections::VecDeque;
    use std::rc::Rc;
    use uuid::Uuid;

    const ACCOUNT: &str = "S-1-5-21-1000";

    fn presentation() -> PresentationId {
        PresentationId(Uuid::from_u128(1))
    }

    fn sessions() -> ChildSessions {
        ChildSessions {
            parent: 1,
            child: 2,
        }
    }

    fn identity(target: u32) -> SessionIdentity {
        SessionIdentity {
            provider: "native child session".into(),
            session_id: target,
            account: ACCOUNT.into(),
            logon_id: 77,
            desktop: "WinSta0\\Default".into(),
            worker_pid: 4242,
            worker_created: 99,
        }
    }

    fn session_evidence(sessions: ChildSessions) -> SessionEvidence {
        SessionEvidence {
            target: identity(sessions.child),
            target_active: true,
            console_session_id: sessions.parent,
            console_account: ACCOUNT.into(),
            console_active: true,
        }
    }

    fn isolation_evidence(sessions: ChildSessions, sample: u64) -> IsolationEvidence {
        IsolationEvidence {
            sample,
            session: session_evidence(sessions),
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

    fn signed_in(device: &str) -> DeviceSession {
        DeviceSession::new(device, true, true)
    }

    fn start_request() -> StartRequest {
        let presentation = presentation();
        StartRequest {
            device: signed_in("laptop"),
            role: Role::Control,
            path: AccessPath::Lan,
            presentation,
            grant: Permissions {
                viewer: Some(presentation),
                control: true,
                ..Permissions::default()
            },
            lock_policy: LockPolicy::DisconnectOnLock,
        }
    }

    fn attach_request() -> AttachRequest {
        AttachRequest {
            device: signed_in("laptop"),
            role: Role::Control,
            path: AccessPath::Lan,
            presentation: presentation(),
        }
    }

    #[derive(Default)]
    struct TestState {
        events: Vec<&'static str>,
        connect_calls: Vec<u64>,
        recheck_calls: Vec<u64>,
        end_calls: Vec<u64>,
        bind_calls: Vec<(ProviderStart, ChildSessions)>,
        observe_calls: Vec<ProviderSession>,
        frame_calls: Vec<(ProviderSession, PresentationId)>,
        apply_calls: Vec<(u64, Effects)>,
        shutdown_calls: Vec<u64>,
        connect_plan: VecDeque<Result<ChildSessions, ProviderError>>,
        recheck_plan: VecDeque<Result<ChildSessions, ProviderError>>,
        bind_plan: VecDeque<Result<SessionEvidence, ProviderError>>,
        observe_plan: VecDeque<Result<IsolationEvidence, ProviderError>>,
        frame_plan: VecDeque<Result<ProviderFrame, ProviderError>>,
        end_failures: usize,
        apply_failures: usize,
        shutdown_failures: usize,
        pinned: Option<SessionEvidence>,
        bound_sessions: Option<ChildSessions>,
        next_sample: u64,
        next_sequence: u64,
    }

    struct TestDesktop(Rc<RefCell<TestState>>);

    struct TestWorker(Rc<RefCell<TestState>>);

    impl ChildDesktop for TestDesktop {
        fn connect(&mut self, generation: u64) -> Result<ChildSessions, ProviderError> {
            let mut state = self.0.borrow_mut();
            state.events.push("desktop.connect");
            state.connect_calls.push(generation);
            match state.connect_plan.pop_front() {
                Some(result) => result,
                None => Ok(sessions()),
            }
        }

        fn recheck(&mut self, generation: u64) -> Result<ChildSessions, ProviderError> {
            let mut state = self.0.borrow_mut();
            state.events.push("desktop.recheck");
            state.recheck_calls.push(generation);
            match state.recheck_plan.pop_front() {
                Some(result) => result,
                None => Ok(sessions()),
            }
        }

        fn pinned_worker(&self, _: u64) -> Result<Option<SessionEvidence>, ProviderError> {
            Ok(self.0.borrow().pinned.clone())
        }

        fn end(&mut self, generation: u64) -> Result<(), ProviderError> {
            let mut state = self.0.borrow_mut();
            state.events.push("desktop.end");
            state.end_calls.push(generation);
            if state.end_failures > 0 {
                state.end_failures -= 1;
                return Err(ProviderError::failed("end"));
            }
            Ok(())
        }
    }

    impl ChildWorker for TestWorker {
        fn bind(
            &mut self,
            start: &ProviderStart,
            sessions: ChildSessions,
            pinned: Option<&SessionEvidence>,
        ) -> Result<SessionEvidence, ProviderError> {
            assert_eq!(pinned, self.0.borrow().pinned.as_ref());
            let mut state = self.0.borrow_mut();
            state.events.push("worker.bind");
            state.bind_calls.push((start.clone(), sessions));
            state.bound_sessions = Some(sessions);
            match state.bind_plan.pop_front() {
                Some(result) => result,
                None => Ok(session_evidence(sessions)),
            }
        }

        fn observe(
            &mut self,
            session: &ProviderSession,
        ) -> Result<IsolationEvidence, ProviderError> {
            let mut state = self.0.borrow_mut();
            state.events.push("worker.observe");
            state.observe_calls.push(session.clone());
            if let Some(result) = state.observe_plan.pop_front() {
                if let Ok(evidence) = &result {
                    state.next_sample = state.next_sample.max(evidence.sample);
                }
                return result;
            }
            state.next_sample += 1;
            let sample = state.next_sample;
            let sessions = state.bound_sessions.unwrap_or_else(sessions);
            Ok(isolation_evidence(sessions, sample))
        }

        fn first_frame(
            &mut self,
            session: &ProviderSession,
            presentation: PresentationId,
        ) -> Result<ProviderFrame, ProviderError> {
            let mut state = self.0.borrow_mut();
            state.events.push("worker.first_frame");
            state.frame_calls.push((session.clone(), presentation));
            if let Some(result) = state.frame_plan.pop_front() {
                if let Ok(frame) = &result {
                    state.next_sequence = state.next_sequence.max(frame.sequence);
                }
                return result;
            }
            state.next_sequence += 1;
            Ok(ProviderFrame {
                identity: session.identity.clone(),
                presentation,
                sequence: state.next_sequence,
            })
        }

        fn apply_effects(
            &mut self,
            generation: u64,
            effects: Effects,
        ) -> Result<(), ProviderError> {
            let mut state = self.0.borrow_mut();
            state.events.push("worker.apply_effects");
            state.apply_calls.push((generation, effects));
            if state.apply_failures > 0 {
                state.apply_failures -= 1;
                return Err(ProviderError::failed("apply effects"));
            }
            Ok(())
        }

        fn shutdown(&mut self, generation: u64) -> Result<(), ProviderError> {
            let mut state = self.0.borrow_mut();
            state.events.push("worker.shutdown");
            state.shutdown_calls.push(generation);
            if state.shutdown_failures > 0 {
                state.shutdown_failures -= 1;
                return Err(ProviderError::failed("shutdown"));
            }
            Ok(())
        }
    }

    struct Harness {
        state: Rc<RefCell<TestState>>,
    }

    impl Harness {
        fn new() -> Self {
            Self {
                state: Rc::new(RefCell::new(TestState::default())),
            }
        }

        fn state(&self) -> RefMut<'_, TestState> {
            self.state.borrow_mut()
        }

        fn provider(&self) -> ChildProvider<TestDesktop, TestWorker> {
            ChildProvider::new(
                TestDesktop(self.state.clone()),
                TestWorker(self.state.clone()),
            )
        }

        fn coordinator(&self) -> Coordinator<ChildProvider<TestDesktop, TestWorker>> {
            Coordinator::new(self.provider())
        }
    }

    fn assert_bracketed(state: &TestState, action: &str) -> usize {
        let mut count = 0;
        for (index, event) in state.events.iter().enumerate() {
            if *event == action {
                assert_eq!(state.events[index - 1], "desktop.recheck");
                assert_eq!(state.events[index + 1], "desktop.recheck");
                count += 1;
            }
        }
        count
    }

    #[test]
    fn detach_resume_and_explicit_end_keep_desktop_and_worker_identity() {
        let harness = Harness::new();
        let mut coordinator = harness.coordinator();
        let live = coordinator.start(start_request()).unwrap();
        {
            let state = harness.state();
            assert_eq!(state.connect_calls, [1]);
            assert_eq!(state.bind_calls.len(), 1);
            assert_eq!(state.bind_calls[0].1, sessions());
            assert_eq!(assert_bracketed(&state, "worker.bind"), 1);
            assert_eq!(assert_bracketed(&state, "worker.observe"), 2);
            assert_eq!(assert_bracketed(&state, "worker.first_frame"), 1);
            assert!(state.apply_calls.is_empty());
            assert!(state.shutdown_calls.is_empty());
            assert!(state.end_calls.is_empty());
        }
        assert_eq!(live.frame.sequence, 1);

        let effects = coordinator.detach().unwrap();
        assert_eq!(effects, Effects::all());
        assert_eq!(coordinator.phase(), CoordinatorPhase::Detached);
        {
            let state = harness.state();
            assert_eq!(state.apply_calls.last(), Some(&(1, effects)));
            assert_eq!(state.connect_calls, [1]);
            assert_eq!(state.bind_calls.len(), 1);
            assert!(state.shutdown_calls.is_empty());
            assert!(state.end_calls.is_empty());
        }

        let resumed = coordinator.resume(attach_request()).unwrap();
        {
            let state = harness.state();
            assert_eq!(state.connect_calls, [1]);
            assert_eq!(state.bind_calls.len(), 1);
            assert_eq!(assert_bracketed(&state, "worker.observe"), 4);
            assert_eq!(assert_bracketed(&state, "worker.first_frame"), 2);
            assert!(state.shutdown_calls.is_empty());
            assert!(state.end_calls.is_empty());
        }
        assert!(resumed.attachment.generation > live.attachment.generation);
        assert!(resumed.frame.sequence > live.frame.sequence);
        assert_eq!(coordinator.phase(), CoordinatorPhase::Active);

        let generation = coordinator.workstation().unwrap().generation();
        let ended = coordinator
            .end(
                &signed_in("laptop"),
                generation,
                EndConfirmation::EndConfirmed,
            )
            .unwrap();
        assert_eq!(ended, Effects::all());
        {
            let state = harness.state();
            assert_eq!(state.apply_calls.last(), Some(&(1, ended)));
            assert_eq!(state.shutdown_calls, [1]);
            assert_eq!(state.end_calls, [1]);
            let tail: Vec<_> = state
                .events
                .iter()
                .rev()
                .take(3)
                .copied()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            assert_eq!(
                tail,
                ["worker.apply_effects", "worker.shutdown", "desktop.end"]
            );
        }
        assert_eq!(coordinator.phase(), CoordinatorPhase::Ended);
        assert!(coordinator.published_frame().is_none());
    }

    #[test]
    fn desktop_loss_or_replacement_across_frame_blocks_and_never_reuses_identity() {
        let cases = [
            Err(ProviderError::Unavailable),
            Ok(ChildSessions {
                parent: 1,
                child: 9,
            }),
        ];
        for after_frame in cases {
            let harness = Harness::new();
            let mut coordinator = harness.coordinator();
            coordinator.start(start_request()).unwrap();
            coordinator.detach().unwrap();
            {
                let mut state = harness.state();
                state.recheck_plan =
                    VecDeque::from([Ok(sessions()), Ok(sessions()), Ok(sessions()), after_frame]);
            }
            assert!(matches!(
                coordinator.resume(attach_request()),
                Err(CoordinatorError::Provider(_))
            ));
            {
                let state = harness.state();
                assert_eq!(coordinator.phase(), CoordinatorPhase::Blocked);
                assert!(coordinator.published_frame().is_none());
                assert_eq!(state.frame_calls.len(), 2);
                assert_eq!(state.apply_calls.last(), Some(&(1, Effects::all())));
                let observe_calls = state.observe_calls.len();
                let recheck_calls = state.recheck_calls.len();
                drop(state);

                let mut coordinator = coordinator;
                assert!(matches!(
                    coordinator.recover(attach_request()),
                    Err(CoordinatorError::Provider(_))
                ));
                assert_eq!(coordinator.phase(), CoordinatorPhase::Blocked);
                let state = harness.state();
                assert_eq!(state.observe_calls.len(), observe_calls);
                assert_eq!(state.recheck_calls.len(), recheck_calls);
            }
        }
    }

    #[test]
    fn desktop_loss_before_frame_avoids_worker_capture_and_still_forwards_cleanup() {
        let harness = Harness::new();
        let mut coordinator = harness.coordinator();
        coordinator.start(start_request()).unwrap();
        coordinator.detach().unwrap();
        {
            let mut state = harness.state();
            state.recheck_plan = VecDeque::from([
                Ok(sessions()),
                Ok(sessions()),
                Err(ProviderError::Unavailable),
            ]);
        }
        assert!(coordinator.resume(attach_request()).is_err());
        let state = harness.state();
        assert_eq!(coordinator.phase(), CoordinatorPhase::Blocked);
        assert_eq!(state.frame_calls.len(), 1);
        assert_eq!(state.apply_calls.last(), Some(&(1, Effects::all())));
    }

    #[test]
    fn cleanup_retries_only_own_generation_and_orders_idempotent_worker_shutdown() {
        let harness = Harness::new();
        let mut coordinator = harness.coordinator();
        coordinator.start(start_request()).unwrap();
        {
            let mut state = harness.state();
            state.apply_failures = 1;
            state.end_failures = 1;
        }
        let generation = coordinator.owned_session().unwrap().generation;
        assert!(matches!(
            coordinator.end(
                &signed_in("laptop"),
                generation,
                EndConfirmation::EndConfirmed
            ),
            Err(CoordinatorError::CleanupFailed(ProviderError::Failed(_)))
        ));
        {
            let state = harness.state();
            assert_eq!(coordinator.phase(), CoordinatorPhase::Blocked);
            assert!(coordinator.has_pending_cleanup());
            assert_eq!(state.apply_calls.len(), 1);
            assert!(state.shutdown_calls.is_empty());
            assert!(state.end_calls.is_empty());
        }

        assert!(matches!(
            coordinator.retry_cleanup(),
            Err(CoordinatorError::CleanupFailed(ProviderError::Failed(_)))
        ));
        {
            let state = harness.state();
            assert_eq!(coordinator.phase(), CoordinatorPhase::Blocked);
            assert!(coordinator.has_pending_cleanup());
            assert_eq!(state.apply_calls.last(), Some(&(1, Effects::all())));
            assert_eq!(state.shutdown_calls, [1]);
            assert_eq!(state.end_calls, [1]);
            assert_eq!(state.events.last(), Some(&"desktop.end"));
        }

        coordinator.retry_cleanup().unwrap();
        {
            let state = harness.state();
            assert_eq!(coordinator.phase(), CoordinatorPhase::Ended);
            assert!(!coordinator.has_pending_cleanup());
            assert_eq!(state.shutdown_calls, [1]);
            assert_eq!(state.end_calls, [1, 1]);
            assert_eq!(state.events.last(), Some(&"desktop.end"));
        }
    }

    #[test]
    fn partial_initialize_failures_validate_inputs_and_clean_up_the_generation() {
        type Setup = Box<dyn FnOnce(&mut TestState)>;
        let cases: Vec<(&str, Setup)> = vec![
            (
                "connect error",
                Box::new(|state| {
                    state
                        .connect_plan
                        .push_back(Err(ProviderError::failed("connect")));
                }),
            ),
            (
                "invalid pair",
                Box::new(|state| {
                    state.connect_plan.push_back(Ok(ChildSessions {
                        parent: 2,
                        child: 2,
                    }));
                }),
            ),
            (
                "desktop changed during bind",
                Box::new(|state| {
                    state.recheck_plan = VecDeque::from([
                        Ok(sessions()),
                        Ok(ChildSessions {
                            parent: 1,
                            child: 9,
                        }),
                    ]);
                }),
            ),
            (
                "bind error",
                Box::new(|state| {
                    state
                        .bind_plan
                        .push_back(Err(ProviderError::failed("bind")));
                }),
            ),
            (
                "wrong child session evidence",
                Box::new(|state| {
                    state
                        .bind_plan
                        .push_back(Ok(session_evidence(ChildSessions {
                            parent: 1,
                            child: 3,
                        })));
                }),
            ),
            (
                "inactive session evidence",
                Box::new(|state| {
                    let mut evidence = session_evidence(sessions());
                    evidence.target_active = false;
                    state.bind_plan.push_back(Ok(evidence));
                }),
            ),
            (
                "observe error",
                Box::new(|state| {
                    state
                        .observe_plan
                        .push_back(Err(ProviderError::failed("observe")));
                }),
            ),
            (
                "mixed observe evidence",
                Box::new(|state| {
                    let mut evidence = isolation_evidence(sessions(), 1);
                    evidence.session.target.worker_pid += 1;
                    state.observe_plan.push_back(Ok(evidence));
                }),
            ),
            (
                "first frame error",
                Box::new(|state| {
                    state
                        .frame_plan
                        .push_back(Err(ProviderError::failed("frame")));
                }),
            ),
        ];
        for (name, setup) in cases {
            let harness = Harness::new();
            setup(&mut harness.state());
            let mut coordinator = harness.coordinator();
            assert!(
                coordinator.start(start_request()).is_err(),
                "case {name} should fail"
            );
            let state = harness.state();
            assert_eq!(coordinator.phase(), CoordinatorPhase::Idle, "{name}");
            assert!(coordinator.published_frame().is_none(), "{name}");
            assert_eq!(
                state.apply_calls,
                vec![(1, Effects::all())],
                "cleanup effects for {name}"
            );
            assert_eq!(state.shutdown_calls, [1], "worker shutdown for {name}");
            assert_eq!(state.end_calls, [1], "desktop end for {name}");
            assert_eq!(state.events.last(), Some(&"desktop.end"), "{name}");
            let shutdown = state
                .events
                .iter()
                .position(|event| *event == "worker.shutdown")
                .unwrap();
            let end = state
                .events
                .iter()
                .position(|event| *event == "desktop.end")
                .unwrap();
            assert!(shutdown < end, "worker shuts down before end for {name}");
        }
    }

    #[test]
    fn provider_rejects_mixed_generation_identity_and_foreign_cleanup() {
        let harness = Harness::new();
        let mut provider = harness.provider();
        let start = start_request();
        let provider_start = ProviderStart {
            generation: 7,
            device: start.device.device,
            role: start.role,
            presentation: start.presentation,
        };
        let session = provider.initialize(&provider_start).unwrap();

        let mut wrong_generation = session.clone();
        wrong_generation.generation = 8;
        assert!(provider.observe(&wrong_generation).is_err());
        let mut wrong_identity = session.clone();
        wrong_identity.identity.worker_pid += 1;
        assert!(provider.observe(&wrong_identity).is_err());
        assert!(
            provider
                .first_frame(&wrong_generation, presentation())
                .is_err()
        );
        assert!(provider.apply_effects(8, Effects::all()).is_err());
        assert!(provider.shutdown(8).is_err());
        {
            let state = harness.state();
            assert!(state.observe_calls.is_empty());
            assert!(state.frame_calls.is_empty());
            assert!(state.apply_calls.is_empty());
            assert!(state.shutdown_calls.is_empty());
            assert!(state.end_calls.is_empty());
        }

        provider.apply_effects(7, Effects::all()).unwrap();
        harness.state().end_failures = 1;
        assert!(provider.shutdown(7).is_err());
        assert!(provider.observe(&session).is_err());
        provider.apply_effects(7, Effects::all()).unwrap();
        provider.shutdown(7).unwrap();
        assert!(provider.initialize(&provider_start).is_err());
        provider.apply_effects(7, Effects::all()).unwrap();
        provider.shutdown(7).unwrap();
        {
            let state = harness.state();
            assert_eq!(state.apply_calls, vec![(7, Effects::all())]);
            assert_eq!(state.shutdown_calls, [7]);
            assert_eq!(state.end_calls, [7, 7]);
            assert_eq!(state.apply_calls.len(), 1);
        }
        assert!(provider.shutdown(8).is_err());
    }

    #[test]
    fn supervised_binding_rejects_replaced_process_in_the_same_session() {
        let changes: &[fn(&mut SessionIdentity)] = &[
            |v| v.worker_pid += 1,
            |v| v.worker_created += 1,
            |v| v.logon_id += 1,
            |v| v.desktop.push('2'),
        ];
        for change in changes {
            let harness = Harness::new();
            let mut proof = session_evidence(sessions());
            change(&mut proof.target);
            harness.state().pinned = Some(proof);
            let mut coordinator = harness.coordinator();
            assert!(coordinator.start(start_request()).is_err());
            let state = harness.state();
            assert!(state.observe_calls.is_empty() && state.frame_calls.is_empty());
            assert_eq!(state.end_calls.len(), 1);
        }
    }

    #[test]
    fn observed_io_samples_after_the_operation_and_discards_data_on_a_changed_pin() {
        let harness = Harness::new();
        harness.state().pinned = Some(session_evidence(sessions()));
        let mut provider = harness.provider();
        let start = start_request();
        let session = provider
            .initialize(&ProviderStart {
                generation: 1,
                device: start.device.device,
                role: start.role,
                presentation: start.presentation,
            })
            .unwrap();
        harness.state().events.clear();
        let (value, first) = provider
            .checked_observed(&session, |_, pinned| {
                assert!(pinned.is_some());
                harness.state().events.push("worker.io");
                Ok(42)
            })
            .unwrap();
        assert_eq!(value, 42);
        assert_eq!(
            harness.state().events,
            [
                "desktop.recheck",
                "worker.io",
                "worker.observe",
                "desktop.recheck"
            ]
        );
        let (_, second) = provider.checked_observed(&session, |_, _| Ok(())).unwrap();
        assert!(second.sample > first.sample);
        let data = provider.checked_observed(&session, |_, _| {
            harness.state().pinned = None;
            Ok(43)
        });
        assert!(data.is_err());
        harness.state().pinned = Some(session_evidence(sessions()));
        assert!(provider.observe(&session).is_err());
    }

    #[test]
    fn losing_the_supervisors_proof_cannot_downgrade_to_worker_only() {
        let harness = Harness::new();
        harness.state().pinned = Some(session_evidence(sessions()));
        let mut coordinator = harness.coordinator();
        coordinator.start(start_request()).unwrap();
        let calls = harness.state().observe_calls.len();
        harness.state().pinned = None;
        assert!(coordinator.recheck_isolation().is_err());
        assert_eq!(harness.state().observe_calls.len(), calls);
        assert!(coordinator.published_frame().is_none());
    }
}
