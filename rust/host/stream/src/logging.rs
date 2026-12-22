//! The host's log filter. It follows the console's log level without a
//! restart; RUST_LOG, when set, stays in charge instead.

use rubylight_native_api::mcp_ipc::DevLogEntry;
use std::collections::VecDeque;
use std::fmt::Write as _;
use std::sync::{
    Mutex, OnceLock,
    atomic::{AtomicBool, Ordering},
};
use std::time::{SystemTime, UNIX_EPOCH};
use tracing_subscriber::{EnvFilter, Registry, reload};

/// Maximum number of log entries retained by the opt-in MCP developer log ring.
pub const DEV_LOG_RING_CAPACITY: usize = 512;

static FILTER: OnceLock<reload::Handle<EnvFilter, Registry>> = OnceLock::new();
static RING_ACTIVE: AtomicBool = AtomicBool::new(false);
static DEV_LOG_RING: Mutex<Option<VecDeque<DevLogEntry>>> = Mutex::new(None);

/// Debug applies to Rubylight's own crates, so the HTTP, TLS and discovery
/// libraries do not flood a debug log.
fn directives(level: &str) -> &str {
    match level {
        "debug" => {
            "info,butterpollo=debug,butterpollo_stream=debug,butterpollo_webrtc=debug,butterpollo_web=debug,butterpollo_crypto=debug,butterpollo_config=debug,butterpollo_media_policy=debug,butterpollo_input_policy=debug,butterpollo_session=debug,butterpollo_win_abi=debug,butterpollo_win_graphics=debug,butterpollo_win_display=debug,butterpollo_win_io=debug"
        }
        level => level,
    }
}

/// The filter layer for the subscriber, from RUST_LOG, an optional CLI override, or the saved level.
pub fn layer(level: &str) -> reload::Layer<EnvFilter, Registry> {
    layer_with_override(level, None)
}

/// The filter layer for the subscriber, preferring `RUST_LOG`, then `rust_log`, then `level`.
pub fn layer_with_override(
    level: &str,
    rust_log: Option<&str>,
) -> reload::Layer<EnvFilter, Registry> {
    let environment = EnvFilter::try_from_default_env().ok().or_else(|| {
        rust_log
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .and_then(|s| match EnvFilter::try_new(s) {
                Ok(filter) => Some(filter),
                Err(error) => {
                    eprintln!("ignoring invalid --rust-log filter {s:?}: {error}");
                    None
                }
            })
    });
    let fixed = environment.is_some();
    let (layer, handle) =
        reload::Layer::new(environment.unwrap_or_else(|| EnvFilter::new(directives(level))));
    if !fixed {
        let _ = FILTER.set(handle);
    }
    layer
}

/// Applies a newly saved log level to the running host.
pub fn apply(level: &str) {
    if let Some(handle) = FILTER.get() {
        let filter = EnvFilter::new(directives(level));
        let max = filter
            .max_level_hint()
            .unwrap_or(tracing::level_filters::LevelFilter::TRACE);
        if let Err(error) = handle.reload(filter) {
            tracing::warn!(%error, "the new log level could not be applied; it applies after a restart");
        } else {
            log::set_max_level(match max {
                tracing::level_filters::LevelFilter::OFF => log::LevelFilter::Off,
                tracing::level_filters::LevelFilter::ERROR => log::LevelFilter::Error,
                tracing::level_filters::LevelFilter::WARN => log::LevelFilter::Warn,
                tracing::level_filters::LevelFilter::INFO => log::LevelFilter::Info,
                tracing::level_filters::LevelFilter::DEBUG => log::LevelFilter::Debug,
                _ => log::LevelFilter::Trace,
            });
        }
    }
}

/// Zero-overhead opt-in tracing layer that buffers recent log events for the
/// MCP developer profile (`dev_logs`). When [`RING_ACTIVE`] is `false` (the
/// default), `on_event` returns immediately after a single relaxed atomic load.
pub struct DevLogRingLayer;

/// Returns the opt-in developer log ring tracing layer.
pub fn dev_log_ring_layer() -> DevLogRingLayer {
    DevLogRingLayer
}

/// Enables or disables capturing tracing events into the bounded developer log
/// ring. Disabling clears buffered entries and drops the backing allocation.
pub fn set_dev_log_ring_enabled(enabled: bool) {
    RING_ACTIVE.store(enabled, Ordering::Release);
    if !enabled {
        let mut ring = DEV_LOG_RING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *ring = None;
    }
}

/// Returns whether the developer log ring is currently capturing events.
pub fn dev_log_ring_enabled() -> bool {
    RING_ACTIVE.load(Ordering::Relaxed)
}

/// Returns up to `limit` most-recent entries from the developer log ring in
/// chronological order (oldest first), optionally filtered by minimum `level`
/// and `target_prefix`.
pub fn tail_dev_logs(
    level: Option<&str>,
    target_prefix: Option<&str>,
    limit: usize,
) -> Vec<DevLogEntry> {
    if limit == 0 || !RING_ACTIVE.load(Ordering::Relaxed) {
        return Vec::new();
    }
    let min_rank = level.and_then(level_rank);
    let ring = DEV_LOG_RING
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(entries) = ring.as_ref() else {
        return Vec::new();
    };
    let mut matched: Vec<DevLogEntry> = entries
        .iter()
        .filter(|entry| {
            let level_ok = match min_rank {
                Some(min) => level_rank(&entry.level).is_some_and(|rank| rank >= min),
                None => true,
            };
            let target_ok = match target_prefix {
                Some(prefix) => entry.target.starts_with(prefix),
                None => true,
            };
            level_ok && target_ok
        })
        .cloned()
        .collect();
    if matched.len() > limit {
        matched.drain(0..matched.len() - limit);
    }
    matched
}

fn level_rank(level: &str) -> Option<u8> {
    match level.to_ascii_lowercase().as_str() {
        "trace" => Some(0),
        "debug" => Some(1),
        "info" => Some(2),
        "warn" | "warning" => Some(3),
        "error" => Some(4),
        _ => None,
    }
}

#[derive(Default)]
struct MessageVisitor {
    message: String,
    fields: String,
}

impl tracing::field::Visit for MessageVisitor {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        if field.name() == "message" {
            let _ = write!(self.message, "{value:?}");
        } else {
            if !self.fields.is_empty() {
                self.fields.push(' ');
            }
            let _ = write!(self.fields, "{}={value:?}", field.name());
        }
    }

    fn record_str(&mut self, field: &tracing::field::Field, value: &str) {
        if field.name() == "message" {
            self.message.push_str(value);
        } else {
            if !self.fields.is_empty() {
                self.fields.push(' ');
            }
            let _ = write!(self.fields, "{}={value}", field.name());
        }
    }
}

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for DevLogRingLayer {
    fn on_event(
        &self,
        event: &tracing::Event<'_>,
        _ctx: tracing_subscriber::layer::Context<'_, S>,
    ) {
        if !RING_ACTIVE.load(Ordering::Relaxed) {
            return;
        }
        let mut visitor = MessageVisitor::default();
        event.record(&mut visitor);
        let message = if visitor.fields.is_empty() {
            visitor.message
        } else if visitor.message.is_empty() {
            visitor.fields
        } else {
            format!("{} {}", visitor.message, visitor.fields)
        };
        let metadata = event.metadata();
        let timestamp_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_millis().min(u128::from(u64::MAX)) as u64)
            .unwrap_or(0);
        let entry = DevLogEntry {
            timestamp_ms,
            level: metadata.level().as_str().to_owned(),
            target: metadata.target().to_owned(),
            message,
        };
        let mut ring = DEV_LOG_RING
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let entries = ring.get_or_insert_with(|| VecDeque::with_capacity(DEV_LOG_RING_CAPACITY));
        if entries.len() >= DEV_LOG_RING_CAPACITY {
            entries.pop_front();
        }
        entries.push_back(entry);
    }
}

#[cfg(test)]
mod tests {
    use tracing_subscriber::layer::SubscriberExt;

    #[test]
    fn debug_stays_on_the_hosts_own_crates() {
        assert_eq!(super::directives("info"), "info");
        assert_eq!(super::directives("trace"), "trace");
        assert!(super::directives("debug").starts_with("info,butterpollo=debug,butterpollo_stream=debug,butterpollo_webrtc=debug,butterpollo_web=debug"));
    }

    #[test]
    fn layer_with_override_accepts_valid_filter_and_ignores_invalid() {
        let _valid = super::layer_with_override("info", Some("info,pacing=trace"));
        let _invalid = super::layer_with_override("info", Some("invalid[[filter"));
    }

    #[test]
    fn dev_log_ring_is_disabled_by_default_bounded_and_filterable() {
        let subscriber = tracing_subscriber::registry().with(super::dev_log_ring_layer());
        let _guard = tracing::subscriber::set_default(subscriber);

        super::set_dev_log_ring_enabled(false);
        tracing::info!(target: "butterpollo_stream::test", "should-not-capture");
        assert!(super::tail_dev_logs(None, None, 10).is_empty());

        super::set_dev_log_ring_enabled(true);
        tracing::info!(target: "butterpollo_stream::alpha", "info-msg");
        tracing::warn!(target: "butterpollo_stream::alpha", "warn-msg");
        tracing::error!(target: "butterpollo_session::beta", "error-msg");

        let warns = super::tail_dev_logs(Some("warn"), Some("butterpollo_stream"), 10);
        assert_eq!(warns.len(), 1);
        assert_eq!(warns[0].level, "WARN");
        assert!(warns[0].message.contains("warn-msg"));

        for i in 0..super::DEV_LOG_RING_CAPACITY + 25 {
            tracing::info!(target: "butterpollo_stream::flood", "entry-{i}");
        }
        let all = super::tail_dev_logs(None, None, super::DEV_LOG_RING_CAPACITY + 100);
        assert_eq!(all.len(), super::DEV_LOG_RING_CAPACITY);

        super::set_dev_log_ring_enabled(false);
        assert!(super::tail_dev_logs(None, None, 10).is_empty());
    }
}
