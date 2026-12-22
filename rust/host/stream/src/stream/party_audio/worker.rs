//! Serialized background control worker for offloaded Couch Party Audio transitions.

use super::control::queue_broadcast;
use crate::state::Session;
use rubylight_native_api::party_audio::HostOutputMode;
use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex, PoisonError, Weak, atomic::Ordering},
    thread::{self, JoinHandle},
};

pub(super) enum ControlTask {
    SetHostOutput {
        host: Weak<crate::state::Host>,
        session: Weak<Session>,
        mode: HostOutputMode,
        epoch: u64,
    },
    UnregisterStream {
        host: Weak<crate::state::Host>,
        launch_id: String,
    },
}

struct WorkerState {
    queue: VecDeque<ControlTask>,
    closed: bool,
}

pub(super) struct ControlWorker {
    state: Arc<(Mutex<WorkerState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl ControlWorker {
    pub(super) fn spawn() -> std::io::Result<Self> {
        let state = Arc::new((
            Mutex::new(WorkerState {
                queue: VecDeque::new(),
                closed: false,
            }),
            Condvar::new(),
        ));
        let worker_state = state.clone();
        let handle = thread::Builder::new()
            .name("party-audio-ctl".into())
            .spawn(move || run_control_worker(worker_state))?;
        Ok(Self {
            state,
            handle: Some(handle),
        })
    }

    pub(super) fn push(&self, task: ControlTask) {
        let mut state = self.state.0.lock().unwrap_or_else(PoisonError::into_inner);
        if state.closed {
            return;
        }
        match &task {
            ControlTask::SetHostOutput { .. } => {
                // Coalesce consecutive pending SetHostOutput transitions while preserving
                // exact FIFO order relative to any intervening UnregisterStream tasks.
                if let Some(last @ ControlTask::SetHostOutput { .. }) = state.queue.back_mut() {
                    *last = task;
                } else {
                    state.queue.push_back(task);
                }
            }
            ControlTask::UnregisterStream { .. } => {
                state.queue.push_back(task);
            }
        }
        self.state.1.notify_one();
    }
}

impl Drop for ControlWorker {
    fn drop(&mut self) {
        {
            let mut state = self.state.0.lock().unwrap_or_else(PoisonError::into_inner);
            state.closed = true;
            state.queue.clear();
        }
        self.state.1.notify_all();
        if let Some(handle) = self.handle.take()
            && handle.thread().id() != thread::current().id()
        {
            let _ = handle.join();
        }
    }
}

fn run_control_worker(state: Arc<(Mutex<WorkerState>, Condvar)>) {
    loop {
        let task = {
            let mut guard = state.0.lock().unwrap_or_else(PoisonError::into_inner);
            while guard.queue.is_empty() && !guard.closed {
                guard = state.1.wait(guard).unwrap_or_else(PoisonError::into_inner);
            }
            if guard.closed && guard.queue.is_empty() {
                return;
            }
            guard.queue.pop_front()
        };
        if let Some(task) = task {
            run_control_task(task);
        }
    }
}

pub(super) fn run_control_task(task: ControlTask) {
    match task {
        ControlTask::SetHostOutput {
            host,
            session,
            mode,
            epoch,
        } => {
            let Some(host) = host.upgrade() else {
                return;
            };
            let hub = &host.party_audio;
            if hub.teardown_epoch.load(Ordering::Acquire) != epoch
                || host.stop.load(Ordering::Acquire)
            {
                return;
            }
            if mode == HostOutputMode::CouchMirror && session.upgrade().is_none_or(|s| s.stopping())
            {
                let mut inner = hub.inner.lock().unwrap_or_else(PoisonError::into_inner);
                queue_broadcast(&mut inner, &hub.voice_bus, &hub.outgoing_pending);
                return;
            }
            let _ = hub.set_host_output_mode(&host, mode, Some(epoch), Some(&session));
            if hub.teardown_epoch.load(Ordering::Acquire) == epoch
                && !host.stop.load(Ordering::Acquire)
            {
                let mut inner = hub.inner.lock().unwrap_or_else(PoisonError::into_inner);
                queue_broadcast(&mut inner, &hub.voice_bus, &hub.outgoing_pending);
            }
        }
        ControlTask::UnregisterStream { host, launch_id } => {
            let Some(host) = host.upgrade() else {
                return;
            };
            host.party_audio
                .unregister_stream(&launch_id, &host.directory);
        }
    }
}
