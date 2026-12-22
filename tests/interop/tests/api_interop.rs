//! Consolidated Native API, pairing capability, and pairing/HTTPS interop tests.

mod common;

#[path = "api_interop/native_api.rs"]
mod native_api;
#[path = "api_interop/pairing_capabilities.rs"]
mod pairing_capabilities;
#[path = "api_interop/pairing_https.rs"]
mod pairing_https;
