---
name: add-control-message
description: Add a negotiated host and Nightjar control message over ENet or WebRTC.
---

# Control message

1. Check `docs/designs/00-protocol-reservations.md` and `CONTROL_IDS` in `client/protocol/core/src/ids.rs`. Never reuse a reserved or existing u16 ID. Preview `python3 tools/scaffold.py control-message <name> --id 0x55XX --dry-run`, then apply without `--dry-run`.
2. In that crate export the `no_std` module, register the ID and test round trips and malformed input in `fuzz.rs`. Start little-endian payloads with `version: u8 = 1`. Accept trailing bytes. Reject truncation, unknown versions and implausible values without panic.
3. Add opt-in serverinfo and DESCRIBE to `Offered` in `rust/core/media-policy/src/extensions.rs` and populate `stream_offered` in `rust/host/stream/src/extensions.rs`. Preserve stock DESCRIBE.
4. Under `rust/host/stream/src/stream/control/`, route via `event_loop.rs` to qos, clipboard or extensions. Use a worker beside `control.rs` for stateful, slow or I/O work. Never block ENet.
5. In `client/protocol/client/src/control/` update messages, events and session. Send only IDs announced via `a=x-rl-control` (`negotiation.rs`, `announcement`). Wire Android engine, JNI, listener, bridge, `NightjarJni` and `RustBridge`, plus `client/protocol/desktop-media/src/stream/`.
6. Document framing and negotiation in `docs/control-messages.md`. Cover `control_messages_contract.rs`, `MoonBridgeControlMessagesTest` and host `extension_tests.rs`. Add reconnect and interop tests for cross-peer state.

Run `python3 tools/dev.py cargo --client -- nextest run --locked -p rubylight-protocol -p nightjar-core`. On Windows run `python tools/dev.py cargo -- nextest run --locked -p butterpollo-host-tests --test reconnect_tests` and test `rubylight-interop`.
