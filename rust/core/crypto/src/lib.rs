//! Cryptographic primitives, X.509 identity, API token hashing, and Moonlight pairing.
#![warn(
    clippy::print_stdout,
    clippy::print_stderr,
    clippy::undocumented_unsafe_blocks
)]

pub mod aead_media;
pub mod auth;
pub mod crypto;
pub mod pairing;
pub mod pairing_seal;
pub mod spake2;
