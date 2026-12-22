//! Consolidated stream, control, protocol contract, file/clipboard/power, and USB interop tests.

mod common;

#[path = "stream_interop/files_clipboard_power.rs"]
mod files_clipboard_power;
#[path = "stream_interop/parity_74.rs"]
mod parity_74;
#[path = "stream_interop/protocol_contracts.rs"]
mod protocol_contracts;
#[path = "stream_interop/stream_control.rs"]
mod stream_control;
#[path = "stream_interop/usb_forwarding.rs"]
mod usb_forwarding;
