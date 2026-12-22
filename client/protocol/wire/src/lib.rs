//! Shared std wire codecs, packet framing, and crypto primitives for Rubylight and Nightjar.
pub mod aead_media;
pub mod controller_audio;
pub mod crypto;
pub mod fec_status;
pub mod haptics;
pub mod input;
#[cfg(test)]
mod input_shared_magic_tests;
pub mod mic;
pub mod packet;
pub mod rtsp;
pub mod spake2;
pub mod work_audio;
pub mod work_bind;
pub mod work_clipboard;
pub mod work_files;
pub mod work_input;
pub mod work_video;
pub mod work_webauthn;
