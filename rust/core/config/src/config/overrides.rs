//! The settings a device or an app may override.
use super::catalog_gen::OVERRIDE_ALLOWED;
use std::sync::LazyLock;

static OVERRIDE_ALLOWED_SORTED: LazyLock<Box<[&'static str]>> = LazyLock::new(|| {
    let mut keys: Vec<&'static str> = OVERRIDE_ALLOWED.to_vec();
    keys.sort_unstable();
    keys.into_boxed_slice()
});

/// Whether a device or an app may override `key` for its streams. As in
/// Vibepollo, overrides cover stream, input, display and encoder behaviour;
/// identity, network, paths and integrations stay host-wide.
pub fn override_allowed(key: &str) -> bool {
    OVERRIDE_ALLOWED_SORTED.binary_search(&key).is_ok()
}
