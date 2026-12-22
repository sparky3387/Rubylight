//! Single-flight startup deduplication for shared capture workers.

use super::{CaptureKey, Source};
use anyhow::Result;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, LazyLock, Mutex, Weak};

pub(super) struct Starting<S> {
    state: Mutex<Option<std::result::Result<Arc<S>, String>>>,
    ready: Condvar,
}

pub(super) struct InFlightEntry<K, S>(usize, K, Arc<Starting<S>>);

pub(super) type InFlightList<K, S> = Mutex<Vec<InFlightEntry<K, S>>>;

pub(super) static IN_FLIGHT_CAPTURES: LazyLock<InFlightList<CaptureKey, Source>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

pub(super) enum SingleFlight<'a, K: Eq, S> {
    Ready(Arc<S>),
    Leader(FlightLeader<'a, K, S>),
}

pub(super) struct FlightLeader<'a, K: Eq, S> {
    media_id: usize,
    in_flight: &'a InFlightList<K, S>,
    pub(super) starting: Arc<Starting<S>>,
    completed: bool,
}

impl<K: Eq, S> FlightLeader<'_, K, S> {
    pub(super) fn fail(mut self, error: &anyhow::Error) {
        self.finish_err(format!("{error:#}"));
    }

    fn finish_err(&mut self, message: String) {
        if self.completed {
            return;
        }
        self.completed = true;
        {
            let mut list = self.in_flight.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pos) = list
                .iter()
                .position(|entry| entry.0 == self.media_id && Arc::ptr_eq(&entry.2, &self.starting))
            {
                list.swap_remove(pos);
            }
        }
        let mut done = self
            .starting
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if done.is_none() {
            *done = Some(Err(message));
        }
        drop(done);
        self.starting.ready.notify_all();
    }

    pub(super) fn complete(
        mut self,
        captures: &Mutex<HashMap<K, Weak<S>>>,
        latest: Arc<S>,
        is_healthy: impl Fn(&S) -> bool,
        on_reuse: impl Fn(&S),
    ) -> Arc<S>
    where
        K: std::hash::Hash,
    {
        let mut stale = None;
        let chosen = {
            let mut list = self.in_flight.lock().unwrap();
            let key = list
                .iter()
                .position(|entry| entry.0 == self.media_id && Arc::ptr_eq(&entry.2, &self.starting))
                .map(|pos| list.swap_remove(pos).1);
            let mut captures = captures.lock().unwrap();
            captures.retain(|_, source| source.strong_count() > 0);
            if let Some(key) = key {
                if let Some(existing) = captures.get(&key).and_then(Weak::upgrade)
                    && is_healthy(&existing)
                {
                    stale = Some(latest);
                    existing
                } else {
                    captures.insert(key, Arc::downgrade(&latest));
                    latest
                }
            } else {
                latest
            }
        };
        let stale_dropped = if let Some(extra) = stale {
            drop(extra);
            true
        } else {
            false
        };
        let mut done = self.starting.state.lock().unwrap();
        *done = Some(Ok(chosen.clone()));
        drop(done);
        self.completed = true;
        self.starting.ready.notify_all();
        if stale_dropped {
            on_reuse(&chosen);
        }
        chosen
    }
}

impl<K: Eq, S> Drop for FlightLeader<'_, K, S> {
    fn drop(&mut self) {
        self.finish_err("capture worker startup aborted".to_owned());
    }
}

/// Ensures at most one thread initializes a capture worker for `(captures, key)` at a time.
pub(super) fn acquire_single_flight<'a, K: Eq + std::hash::Hash, S>(
    captures: &Mutex<HashMap<K, Weak<S>>>,
    in_flight: &'a InFlightList<K, S>,
    key: K,
    is_healthy: impl Fn(&S) -> bool,
    on_reuse: impl Fn(&S),
) -> Result<SingleFlight<'a, K, S>> {
    let media_id = captures as *const _ as usize;
    loop {
        {
            let mut captures = captures.lock().unwrap();
            captures.retain(|_, source| source.strong_count() > 0);
            if let Some(existing) = captures.get(&key).and_then(Weak::upgrade)
                && is_healthy(&existing)
            {
                drop(captures);
                on_reuse(&existing);
                return Ok(SingleFlight::Ready(existing));
            }
        }

        let pending = {
            let mut list = in_flight.lock().unwrap();
            if let Some(existing) = list
                .iter()
                .find(|entry| entry.0 == media_id && entry.1 == key)
            {
                existing.2.clone()
            } else {
                let mut captures = captures.lock().unwrap();
                captures.retain(|_, source| source.strong_count() > 0);
                if let Some(existing) = captures.get(&key).and_then(Weak::upgrade)
                    && is_healthy(&existing)
                {
                    drop(captures);
                    drop(list);
                    on_reuse(&existing);
                    return Ok(SingleFlight::Ready(existing));
                }
                drop(captures);
                let starting = Arc::new(Starting {
                    state: Mutex::new(None),
                    ready: Condvar::new(),
                });
                list.push(InFlightEntry(media_id, key, starting.clone()));
                return Ok(SingleFlight::Leader(FlightLeader {
                    media_id,
                    in_flight,
                    starting,
                    completed: false,
                }));
            }
        };

        let mut done = pending.state.lock().unwrap();
        while done.is_none() {
            done = pending.ready.wait(done).unwrap();
        }
        let outcome = done.as_ref().expect("starting outcome").clone();
        drop(done);
        match outcome {
            Ok(source) if is_healthy(&source) => {
                on_reuse(&source);
                return Ok(SingleFlight::Ready(source));
            }
            Ok(_) => continue,
            Err(msg) => anyhow::bail!("{msg}"),
        }
    }
}

#[cfg(test)]
pub(super) fn run_with_single_flight<K: Eq + std::hash::Hash, S>(
    captures: &Mutex<HashMap<K, Weak<S>>>,
    in_flight: &InFlightList<K, S>,
    key: K,
    is_healthy: impl Fn(&S) -> bool,
    on_reuse: impl Fn(&S),
    start: impl FnOnce() -> Result<Arc<S>>,
) -> Result<Arc<S>> {
    let flight = match acquire_single_flight(captures, in_flight, key, &is_healthy, &on_reuse)? {
        SingleFlight::Ready(source) => return Ok(source),
        SingleFlight::Leader(flight) => flight,
    };
    match start() {
        Ok(latest) => Ok(flight.complete(captures, latest, is_healthy, on_reuse)),
        Err(error) => {
            flight.fail(&error);
            Err(error)
        }
    }
}
