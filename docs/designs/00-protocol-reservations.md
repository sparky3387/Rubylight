# Protocol ID, Capability & Native API Reservations (Rubylight & Nightjar 7.0.0)

Status: design reservation table (Phase 0 contract). Rebased onto post-refactoring `origin/main` `955ef39598` (`v6.4.1`, ready for `6.4.2`).

This single document reserves every new control-stream message ID, input packet magic, `/serverinfo` element, RTSP `DESCRIBE` / `ANNOUNCE` attribute, launch parameter, `rubylight-native-api` v1 feature string, HTTP route, and `HostCapabilities::Feature` variant across Waves 1–3 of the 7.0.0 roadmap. Parallel implementer branches MUST NOT allocate IDs outside this table.

Follow `origin/main`'s official workflow skills when wiring any entry here:
- `.agents/skills/add-control-message/SKILL.md` (`python tools/scaffold.py control-message <name> --id 0x55XX`)
- `.agents/skills/add-native-endpoint/SKILL.md` (`python tools/scaffold.py native-endpoint <name> ...`)

## 1. Non-Negotiable Compatibility Invariants

1. **`PROTOCOL_VERSION` stays unchanged.** Stock Moonlight clients and older Nightjar builds negotiate and stream byte-for-byte as before; any client that opts into nothing new sees nothing new (`tests/host/tests/reconnect_tests/extension_tests.rs`).
2. **`rubylight_native_api::API_VERSION` stays `1`.** All native API changes are strictly additive: new endpoints under `/api/native/v1`, new optional response fields (`#[serde(default)]`), `#[serde(deny_unknown_fields)]` on request bodies, and `Unknown` catch-all enum variants. The existing `ErrorBody { error: ApiError { code, message, setting, retry_after_ms } }` envelope in `client/protocol/native-api/src/error.rs` is preserved intact (any new fields are optional additions inside `ApiError`).
3. **Capability-gated, never brand-gated.** Nightjar gates every feature strictly via `HostCapabilities::has(Feature::...)` (both Rust `client/protocol/policy/src/http/capabilities.rs` and Java `client/app/src/main/java/com/limelight/nvstream/http/HostCapabilities.java`), never on `Family::Rubylight` or version strings (`tools/arch_check.py` enforces this).
4. **Protocol changes land with their client side** in the same change (`rubylight-protocol`, `rubylight-wire`, `rubylight-native-api`, `nightjar-policy`, `nightjar-core`, `nightjar-desktop-*`, `nightjar-android` / Java, plus contract & `tests/interop/` tests).
5. **No collisions with reserved/foreign ranges** in `client/protocol/core/src/ids.rs`:
   - Existing `RUBYLIGHT_3_CONTROL_IDS = 0x5539..=0x5546` (`0x5542` remains reserved for cursor position), followed by `0x5547` (`transport_feedback::TRANSPORT_FEEDBACK_MESSAGE_TYPE`).
   - Foreign client range: `0x5506..=0x5510` (untouched; only adopted `0x5508`, `0x5510`).
   - DualSense haptics: `0x5601`; capability bit mask `HAPTICS_CAPABILITY = 0x8000` (all reserved IDs keep bit 15 clear).
   - Existing input magics up to `0x5500_0080` (`CONTROLLER_IDENTITY_MAGIC`), reserved touchpad magics `[0x5500_0009, 0x5500_000A]`.
6. **Per-route body limits**: `rust/host/web/src/native_api.rs` enforces a router-wide `DefaultBodyLimit::max(16 * 1024)` (16 KiB). Routes accepting larger JSON payloads (`PUT /hub/profiles/{id}` and `PUT /input/decks/{id}`, up to 64 KiB) MUST attach an explicit per-route `.layer(DefaultBodyLimit::disable())` and read the body via `axum::body::to_bytes(req.into_body(), 64 * 1024)`, rejecting oversize payloads with structured JSON `ErrorBody` (`ErrorCode::TooLarge`, `"too_large"`, HTTP `413`) instead of Axum's plain-text `LengthLimitError`.

## 2. Control-Stream Message IDs (`client/protocol/core/src/ids.rs`)

Add `pub const RUBYLIGHT_7_CONTROL_IDS: RangeInclusive<u16> = 0x5548..=0x554F;` (with `0x5548..=0x554E` active and `0x554F` in `RESERVED_CONTROL_IDS`) and extend `ids.rs` uniqueness/range tests.

| ID | Constant & Module (`client/protocol/core/src/`) | Item | Direction | Delivery | Summary |
| --- | --- | --- | --- | --- | --- |
| `0x5548` | `launch_curtain::LAUNCH_CURTAIN_STATE_MESSAGE_TYPE` | 03 `launch-curtain` | Host → Client | Reliable | Launch progress phase, launcher prompt metadata, curtain lift / timeout / error reason |
| `0x5549` | `frame_warp_v2::FRAME_WARP_V2_META_MESSAGE_TYPE` | 04 `frame-warp-2` | Host → Client | Unreliable | Frame Warp per-frame meta: camera confidence, HUD stability, gyro packet and gain, edge fill and HUD probe hints. Frame Warp 2 replaces Frame Warp 1: `0x5543` keeps its ID but carries only the 12-byte version 2 request (`frame_warp_v2::RequestV2`; a host ignores the 8-byte version 1 request), `0x5544`..`0x5546` keep their layouts |
| `0x554A` | `stream_dvr::DVR_STATE_MESSAGE_TYPE` | 05 `stream-dvr` | Bidirectional | Reliable | Instant-replay clip save / manual record toggle and host DVR ring status / clip result |
| `0x554B` | `quick_suspend::QUICK_SUSPEND_MESSAGE_TYPE` | 08 `quick-suspend` | Bidirectional | Reliable | Freeze / unfreeze active game process tree, state confirmation, refusal reason |
| `0x554C` | `party_audio::PARTY_AUDIO_CONTROL_MESSAGE_TYPE` | 10 `couch-party-audio` | Bidirectional | Reliable | Live per-guest audio mix, voice ducking, and local/remote speaker balance |
| `0x554D` | `input_deck::INPUT_DECK_ACTION_MESSAGE_TYPE` | 13 `client-input-deck` | Bidirectional | Reliable | Radial/chord action trigger, virtual pad slot profile switch, active layer sync |
| `0x554E` | `coherence::COHERENCE_WINDOW_MESSAGE_TYPE` | 14 `coherence-workstation` | Bidirectional | Reliable | Multi-window list, active window focus/bounds/DPI change, close/minimize command |
| `0x554F` | *(Reserved in `RESERVED_CONTROL_IDS`)* | 7.0.x headroom | — | — | Kept free and asserted unused in `ids.rs::tests::reserved_ids_stay_free` |

## 3. Input Packet Magics (`client/protocol/core/src/ids.rs`)

| Magic (`u32` LE) | Constant & Module | Item | Direction | Summary |
| --- | --- | --- | --- | --- |
| `0x5500_0081` | `input_deck::INPUT_DECK_VIRTUAL_AXIS_MAGIC` | 13 `client-input-deck` | Client → Host | High-rate virtual analog stick / radial dial / gyro-mapped axis routed to `rubylight-vgamepad` VHF slots (no unsigned KMDF) |

## 4. `/serverinfo` Elements, RTSP `DESCRIBE` / `ANNOUNCE`, and Launch Parameters

All fields appear in `rust/core/media-policy/src/extensions.rs` (`Offered`) only when the host has the capability enabled and ready.

| Item | `/serverinfo` Element | Value | `DESCRIBE` Line | Launch / `ANNOUNCE` Opt-In |
| --- | --- | --- | --- | --- |
| 03 `launch-curtain` | `LaunchCurtainVersion` | `1` | `a=x-rl-control:0x5548` | Launch `rlLaunchCurtain=1` |
| 04 `frame-warp-2` | `FrameWarpProtocol` *(replaces `FrameWarpVersion`, which 7.0 hosts no longer send)* | `2` | `a=x-rl-control:0x5549` *(with `0x5543..0x5546`)* | Request `0x5543` version 2 (12 bytes) |
| 05 `stream-dvr` | `StreamDvrVersion` | `1` | `a=x-rl-control:0x554A` | Control `0x554A` or Native API |
| 06 `hdr-sdr-tonemap` | `HdrToneMapVersion` | `1` | `a=x-rl-video.sdrToneMap:1` | Launch `rlSdrToneMap=auto\|bt2390\|off` |
| 08 `quick-suspend` | `QuickSuspendVersion` | `1` | `a=x-rl-control:0x554B` | Control `0x554B` or Native API |
| 09 `host-hub-sync` | *(via `NativeApiVersion`)* | `1` | *(none)* | Native API v1 `hub.sync` |
| 10 `couch-party-audio` | `PartyAudioVersion` | `1` | `a=x-rl-control:0x554C` | Launch `rlPartyAudio=1` + control `0x554C` |
| 11 `stream-doctor` | *(via `NativeApiVersion`)* | `1` | *(reuses `0x5536`, `0x5538`, `0x5539`, `0x553D`)* | Native API v1 `stream.doctor_v2` |
| 12 `phone-safe-area` | *(client-only)* | — | *(reuses existing `0x5532` reconfigure)* | None |
| 13 `client-input-deck` | `InputDeckVersion` | `1` | `a=x-rl-control:0x554D` | Launch `rlInputDeck=1` + control `0x554D` |
| 14 `coherence-workstation` | `CoherenceVersion` | `1` | `a=x-rl-control:0x554E` | Launch `rlCoherence=1` |
| 15 `away-wake-relay` | `AwayWakeRelayVersion` | `1` | *(none; `rubylight-traverse` peer relay)* | Native API v1 `wake.relay` |

## 5. Native API v1 Features & Routes (`client/protocol/native-api/src/` & `rust/host/web/src/native_api/`)

All routes live under `/api/native/v1`, authenticate paired device TLS certificates, verify device permissions on every call, and use `client/protocol/native-api/src/error.rs` status codes (`not_paired` → `403`, `permission_required` → `403`, `not_session_owner` → `409`, `not_writable` → `409`, `too_large` → `413`).

| Item | `feature::*` Constant & Wire String | Routes | Required Permission |
| --- | --- | --- | --- |
| 03 `launch-curtain` | `LAUNCH_CURTAIN = "session.launch_curtain"` | `GET /session/curtain`, `POST /session/curtain/dismiss` | `view` (read), `launch` (dismiss) |
| 05 `stream-dvr` | `STREAM_DVR = "stream.dvr"` | `GET /dvr`, `POST /dvr/clip`, `POST /dvr/record`, `GET /dvr/clips`, `DELETE /dvr/clips/{id}` | `view` (read), `launch` (clip/record), `host_control` (delete) |
| 06 `hdr-sdr-tonemap` | `STREAM_SETTINGS = "stream.settings"`, `HDR_SDR_TONEMAP = "video.sdr_tonemap"` | **New** `GET /stream/settings`, `POST /stream/settings` (`client/protocol/native-api/src/stream.rs`, `rust/host/web/src/native_api/stream_settings.rs`) | `launch` |
| 08 `quick-suspend` | `QUICK_SUSPEND = "session.quick_suspend"` | `GET /session/suspend`, `POST /session/suspend`, `POST /session/resume` | `view` (read), `launch` (owner) or `host_control` |
| 09 `host-hub-sync` | `HUB_SYNC = "hub.sync"` | `GET /hub/snapshot`, `PUT /hub/profiles/{id}` *(64 KiB body limit)*, `DELETE /hub/profiles/{id}`, `GET /hub/covers/{app_id}` | `list` (read), `launch` (own device profiles) |
| 10 `couch-party-audio` | `AUDIO_PARTY = "audio.party"` | `GET /audio/party`, `POST /audio/party` | `view` (read), `launch` or active guest (own slot) |
| 11 `stream-doctor` | `STREAM_DOCTOR_V2 = "stream.doctor_v2"` | `GET /stream/doctor`, `POST /stream/doctor/apply` | `view` (read), `launch` (apply safe recommendation) |
| 13 `client-input-deck` | `INPUT_DECK = "input.deck"` | `GET /input/decks`, `PUT /input/decks/{id}` *(64 KiB body limit)*, `DELETE /input/decks/{id}`, `POST /input/decks/active` | `launch` (own device decks) |
| 14 `coherence-workstation` | `COHERENCE = "session.coherence"` | `GET /session/windows`, `POST /session/windows/select`, `POST /session/windows/action` | `view` (list), `launch` (select/action) |
| 15 `away-wake-relay` | `WAKE_RELAY = "wake.relay"` | `GET /wake/relay`, `POST /wake/relay/enroll` (`/wake/relay/wake` stays reserved, unused: a device asks a relay over Traverse) | `host_control` (enroll), `launch` (keys) |

## 6. Nightjar `HostCapabilities::Feature` Mapping

Every new capability is added in lockstep to `client/protocol/policy/src/http/capabilities.rs` (`Feature`, `Feature::ALL`, `Evidence`, `with_native`) AND `client/app/src/main/java/com/limelight/nvstream/http/HostCapabilities.java`, backed by recorded fixtures in `client/app/src/test/resources/protocol/capabilities/` verified by `client/protocol/client/tests/capabilities_contract.rs`.

| Item | Rust `Feature` / Java `HostCapabilities.Feature` | Proven By |
| --- | --- | --- |
| 03 | `LaunchCurtain` / `LAUNCH_CURTAIN` | `LaunchCurtainVersion >= 1` or native `session.launch_curtain` |
| 04 | `FrameWarp` / `FRAME_WARP` *(no new feature)* | `FrameWarpProtocol >= 2`; `FrameWarpVersion` without it is `Unsupported(UpdateHost)` |
| 05 | `StreamDvr` / `STREAM_DVR` | `StreamDvrVersion >= 1` and native `stream.dvr` |
| 06 | `HdrSdrToneMap` / `HDR_SDR_TONEMAP` | `HdrToneMapVersion >= 1` or native `video.sdr_tonemap` |
| 08 | `QuickSuspend` / `QUICK_SUSPEND` | `QuickSuspendVersion >= 1` and native `session.quick_suspend` |
| 09 | `HubSync` / `HUB_SYNC` | Native `hub.sync` |
| 10 | `PartyAudio` / `PARTY_AUDIO` | `PartyAudioVersion >= 1` and native `audio.party` |
| 11 | `StreamDoctorV2` / `STREAM_DOCTOR_V2` | Native `stream.doctor_v2` |
| 13 | `InputDeck` / `INPUT_DECK` | `InputDeckVersion >= 1` and native `input.deck` |
| 14 | `Coherence` / `COHERENCE` | `CoherenceVersion >= 1` and native `session.coherence` |
| 15 | `AwayWakeRelay` / `AWAY_WAKE_RELAY` | `AwayWakeRelayVersion >= 1` and native `wake.relay` |

## 7. Items Requiring Zero Wire Changes

- **Wave 0 (`01`, `02`)**, **Wave 1 (`07`, `21`, `27`, `28`, `29`)**, **Wave 2 (`12`, `24`)**, **Wave 4 (`16`, `17`)**, and **Wave 5 (`18`, `19`, `20`)** require zero new control message IDs or wire protocol changes (`12` reuses existing `0x5532` reconfigure; `24` reuses existing `0x553A` TLS USB tunnel).

## 8. Vibepollo Interop & Adopted Wire Contracts (`22`, `23`, `25`, `26`)

Zero collision with `RUBYLIGHT_7_CONTROL_IDS = 0x5548..=0x554F`, `INPUT_DECK_VIRTUAL_AXIS_MAGIC = 0x5500_0081`, or `OTHER_CLIENTS_CONTROL_IDS = 0x5506..=0x5510`:

| Item | Surface / ID | Exact Wire Contract & Collision Safeguard |
| --- | --- | --- |
| **22** | `/launch`, `/resume` XML `<clientWarning>` & `<clientWarningMessage>`; query `&psmap=<mask>` | Depth-2 `<root>` XML emitted ONLY on HTTP 200 `<gamesession>1` or `<resume>1` (sanitized: `<=16 KiB`, no DTD, no duplicates, plain text, strip `Cc`/`Cf` except ZWJ/ZWNJ, `<=3` `\n`, `<=512` UTF-8 bytes); `&psmap=` masks `LI_CTYPE_PS` slots by `gcmap & 0xFFFF`. `"gpu_encoder_percent"` added inside existing `/api/native/v1/hardware-metrics`. |
| **23** | RTSP `a=x-ss-audio-codec-offer:AC3\|EAC3`, `a=x-ss-audio-codec-accept:AC3\|EAC3`, response `X-SS-Audio-Codec` | Used ONLY when `a=x-rl-audio.codecs` is absent and channels in `{2, 6}`; case-insensitive response confirms Dolby (`32 ms`, unchunked `4096 + 64` B receive/RS cap, NO `assemble_frames()` / `ChunkHeader`). |
| **25** | Control `0x5602` (unreliable ENet ch `0x08`, 992 B), `x-ml-general.featureFlags` bit `0x08`, PS cap `0x4000` (`type == 0x02`), Input `0x5500_0009` (20 B) | **Strict `0x5500_0009` length disambiguation:** `20 B` (`declared==16`) -> Vibepollo `ControllerSpeakerBinding` (ONLY with `ml_features & 0x08` + encrypted proto 13); `40 B` (`declared==36`) -> Foundation `Touchpad` (ONLY with `native_touchpad`). **`0x4000` scoping:** PS speaker ONLY on `type == 0x02`; `type == 0x04` keeps `LI_CCAP_STEAM_ATTRIBUTES`. Client NEVER emits `0x5500_0009`/`0x08`/`0x4000` if host offers `0x5533` in `a=x-rl-control` OR Foundation `x-ss-general.featureFlags & 0x10`. `0x5602` is right beside `0x5601`, bit-15 clear. |
| **26** | Existing `0x5500_0008`, `0x5504`, `0x5505` | Reuses already-registered `STEAM_ATTRIBUTES_MAGIC` (`0x5500_0008`), `STEAM_HAPTIC_MESSAGE_TYPE` (`0x5504`), and `STEAM_SETTINGS_MESSAGE_TYPE` (`0x5505`) for physical Steam Controller (2026) (`28de:1302`/`1304`), preserving `0x40_0000` Switch 2 C-button vs `LEFT_GRIP_TOUCH_FLAG` guard. |

## 9. Item 30: Automatic mouse mode

[`30-automatic-mouse-mode.md`](30-automatic-mouse-mode.md) allocates **no control message id**. It extends the cursor shape extension (`0x5540`..`0x5542`, [`cursor-shape.md`](../../client/docs/protocol/cursor-shape.md)) to version 3:

| Surface | Reservation | Notes |
| --- | --- | --- |
| `/serverinfo` `CursorShapeVersion` | value `3` (`cursor_shape::SERVERINFO_VERSION`) | A host that sends 3 also speaks 1 and 2. DESCRIBE is unchanged (`a=x-rl-control:0x5540,0x5542` under the existing rules). |
| `0x5540` request, v2 `flags` | bit 1 `CURSOR_REQUEST_FLAG_WANT_STATE` | Valid only with bit 0 (positions); a version 2 host ignores it. Bits 2..7 stay 0. |
| `0x5542` version 2 | 20-byte cursor state (`cursor_shape::CursorState`): `0 version = 2`, `1 flags` (bit 0 `VISIBLE`, bit 1 `CLIPPED`, bit 2 `COMPOSITED`), `2 x_norm u16`, `4 y_norm u16`, `6 reserved u16`, `8 seq u32`, `12..20` clip left/top/right/bottom `u16` (inclusive, normalized like positions) | Sent only to a client that set bit 1. Position-only changes go unreliable; changes of a flag or the clip go both unreliable and reliable with the same `seq`. `0x5542` keeps its id (`ids.rs`: "cursor position and state"). |
| `HostCapabilities::Feature` | `AutomaticMouse` / Java `AUTOMATIC_MOUSE` | Proven by `CursorShapeVersion >= 3`. |

## 10. Rubylight 7.4 Parity Reservations ([`30-r71-parity.md`](30-r71-parity.md))

Reserved originally 2026-11-29 and reconciled for Rubylight 7.4.0. Same invariants as §1: `PROTOCOL_VERSION` and `API_VERSION = 1` unchanged, every client extra gated by `HostCapabilities`, a client that asks for nothing new sees nothing new, and each entry lands with its client side. Names marked *(in code)* are implemented in Wave 1.

### 10.1 Control-Stream Message IDs (`client/protocol/core/src/ids.rs`)

Add `pub const RUBYLIGHT_71_CONTROL_IDS: RangeInclusive<u16> = 0x5550..=0x555F;` when the first `0x555x` message lands, extend `reserved_ids_stay_free` to accept the new range, and add a range test listing one id per line. Verified free: `CONTROL_IDS` and `RESERVED_CONTROL_IDS` hold nothing in `0x5550..=0x555F`; every id keeps bit 15 (`HAPTICS_CAPABILITY`) clear and stays out of `OTHER_CLIENTS_CONTROL_IDS = 0x5506..=0x5510`. Note: Automatic mouse mode shipped in 7.2.0 via `CursorShapeVersion` 3 (§9) without consuming `0x5554`.

| ID | Constant & Module (`client/protocol/core/src/`) | Wave / Item | Direction | Delivery | Summary |
| --- | --- | --- | --- | --- | --- |
| `0x0350` | *(stock, Sunshine family)* `SS_LTR_FRAME_ACK`, already sent by `client/protocol/client/src/control/wire.rs::ptype::LTR_FRAME_ACK` | W1 acked long-term references | Client → Host | Reliable (urgent channel) | **No new id.** Register it in `CONTROL_IDS` as `"LTR frame ack"`; the host honours it and marks LTR frames via `extra_flags` bit `0x1` when the client opts in with `rlLtrAck=1`. |
| `0x5550` | `stream_stats::STREAM_STATS_MESSAGE_TYPE` | W4 live statistics | Host → Client | Unreliable, 1 Hz | Host stage p50/p95 (capture, convert, encode, packetize, send), encoder bitrate, FEC scheme and percentage, bitrate controller verdict. Drives the HUD and the statistics file. |
| `0x5551` | `recovery_anchor::RECOVERY_ANCHOR_MESSAGE_TYPE` | W1/W4 recovery gate | Host → Client | Reliable | `{frame_index: u32, kind: u8}`: IDR, acknowledged-LTR anchor, intra-refresh wave start, intra-refresh wave close. Lets the client's recovery gate lift only on a proven anchor. |
| `0x5552` | `display_disturbance::DISPLAY_DISTURBANCE_MESSAGE_TYPE` | W2 display immunity | Host → Client | Reliable | `{phase: u8 (disturbed, recovering, recovered, failed), cause: u8, hold_ms: u16}`: the PC's display changed under the stream; the client holds the last picture and shows a quiet notice instead of a black frame. |
| `0x5553` | `pad_audio::PAD_AUDIO_MESSAGE_TYPE` | W3 DualSense pad audio | Host → Client | Unreliable | `{slot: u8, seq: u16, opus}`: four-channel 48 kHz Opus (speaker pair, haptic voice-coil pair) for one controller slot. Beside, not replacing, `0x5601` haptics and `0x5602` speaker PCM. |
| `0x5554` | *(Free — Automatic mouse mode shipped via §9 `CursorShapeVersion` 3)* | — | — | — | Kept free. |
| `0x5555` | `copilot::COPILOT_MESSAGE_TYPE` | W3 co-pilot | Bidirectional | Reliable | Join, leave and state of a co-pilot: a second device's controller merged into an existing player slot. |
| `0x5556` | `access::ACCESS_UPDATE_MESSAGE_TYPE` | W5 expiring access | Host → Client | Reliable | `{remaining_s: u32 (0 = permanent), grants: u32, warning: u8 (none, five_minutes, one_minute, ended)}`. |
| `0x5557` | `glass_clock::GLASS_CLOCK_MESSAGE_TYPE` | W4 glass clock | Client → Host | Unreliable, 1 Hz | Client on-glass present samples (p50/p95 decode-to-glass, unshown count, estimate flag) so host statistics show the whole path. |
| `0x5558..=0x555F` | *(Reserved in `RESERVED_CONTROL_IDS`)* | Headroom | — | — | Asserted unused in `ids.rs::tests::reserved_ids_stay_free`. |

### 10.2 Video Header Bits & Input Magics

| Surface | Value | Wave / Item | Summary |
| --- | --- | --- | --- |
| Video packet header byte 26, flag `0x20` *(in code)* | multi-FEC / GF(2^16) block | W1 GF(2^16) FEC | Set only on streams whose ANNOUNCE chose GF(2^16); stock streams keep the byte unchanged. |
| Video packet header byte 25, flag `0x01` *(in code)* | `EXTRA_FLAG_LTR_FRAME` | W1 acked LTR | Set on AMF long-term reference frames when `rlLtrAck=1` is negotiated, prompting clients to send `0x0350` (`SS_LTR_FRAME_ACK`). |
| Input magics | *(none)* | — | Reuses existing magics (`0x5500_0002` touch, `0x5500_0009`/`0x5500_000A` touchpad, `0x5500_0004`..`0x5500_0007` controller, `0x5500_0080` identity). Next free stays `0x5500_0082`. |

### 10.3 `/serverinfo` Elements, RTSP `DESCRIBE` / `ANNOUNCE`, and Launch Parameters

All fields are filled from `rust/core/media-policy/src/extensions.rs` (`Offered`) only when the host has the capability on and ready.

| Item | `/serverinfo` Element | Value | `DESCRIBE` Line | `ANNOUNCE` / Launch Opt-In |
| --- | --- | --- | --- | --- |
| W1 GF(2^16) FEC | `FecGf16Version` *(in code)* | `1` | `a=x-rl-video.fecGf16:1` *(in code)* | ANNOUNCE `x-rl-video[0].fecGf16:1` *(in code)* |
| W1 Hi-Res PCM | `AudioHiResPcmVersion` *(in code)* | `1` | `a=x-rl-audio.pcmFormats:<maxHz>,<maxBits>` *(in code)* | ANNOUNCE `x-rl-audio.pcmFormat:<Hz>,<bits>` *(in code)* |
| W1/W3 loss-gated audio redundancy | *(rides `AudioHiResPcmVersion`)* | — | *(none)* | ANNOUNCE `x-rl-audio.redundancy:1` *(in code)*; gating reads the existing loss statistics (`0x0201`) and transport feedback (`0x5547`) |
| W1 SPAKE2 pairing | `PairingPakeVersion` *(in code)* | `1` | *(none)* | HTTPS routes in §10.5 |
| W1 ChaCha20-Poly1305 / AEAD audio | `SessionCiphers` *(in code)* | mask: `1` AES-128-GCM (implied), `2` ChaCha20-Poly1305, `4` AEAD audio and microphone | `a=x-rl-cipher:<mask>` | ANNOUNCE `x-rl-cipher.choice:<one bit>`, `x-rl-audio.aead:1`. ChaCha key: HKDF-SHA256(ikm = `rikey`, salt = `rikeyid` big-endian, info = `"rubylight chacha20-poly1305 v1"`), 32 bytes |
| W1 acked long-term references | `LtrAckVersion` *(in code)* | `1` | *(stock `0x0350`)* | Launch `rlLtrAck=1` |
| W1/W4 recovery anchors | `RecoveryAnchorVersion` | `1` | `a=x-rl-control:0x5551` | Launch `rlRecoveryAnchor=1` |
| W2 display immunity notice | `DisplayNoticeVersion` | `1` | `a=x-rl-control:0x5552` | Launch `rlDisplayNotice=1` |
| W2 physical display size (EDID DPI) | `DisplayPhysicalSizeVersion` | `1` | *(none)* | Launch `rlDisplayMm=<w>x<h>` (millimetres, each `50..=3000`; anything else is refused at launch) |
| W3 DualSense pad audio | `PadAudioVersion` | `1` | `a=x-rl-control:0x5553` | Launch `rlPadAudio=1` |
| W3 co-pilot | `CopilotVersion` | `1` | `a=x-rl-control:0x5555` | Launch `rlCopilot=1` |
| W4 live statistics & glass clock | `StreamStatsVersion` | `1` | `a=x-rl-control:0x5550,0x5557` | Launch `rlStreamStats=1` |
| W4 all monitors | `AllMonitorsVersion` | `1` | *(none)* | Launch `rlCaptureAll=1` (desktop streams only; refused with an app) |
| W4 match window | *(reuses `0x5532` reconfigure + `DisplayScaleVersion`)* | — | — | None |
| W5 expiring access | *(via native `session.access`)* | — | `a=x-rl-control:0x5556` | Launch `rlAccessNotice=1` |
| W5 Request Access | `RequestAccessVersion` | `1` | *(none)* | HTTPS routes in §10.5 |

### 10.4 Native API v1 Features & Routes (`client/protocol/native-api/src/`, `rust/host/web/src/native_api/`)

All under `/api/native/v1`, same authentication, permission and error rules as §5.

| Item | `feature::*` Constant & Wire String | Routes | Required Permission |
| --- | --- | --- | --- |
| W5 host events | `HOST_EVENTS = "host.events"` | `GET /events` (SSE, `text/event-stream`, `?since=<seq>`, `Last-Event-ID`) | `view` (events of the caller's own sessions), `host_control` (all) |
| W5 expiring access | `SESSION_ACCESS = "session.access"` | `GET /session/access` | any paired device (its own grant) |
| W5 Request Access approval | `ACCESS_REQUESTS = "access.requests"` | `GET /access/requests`, `POST /access/requests/{id}/approve`, `POST /access/requests/{id}/deny` | `host_control` |
| W5 take turns | `TAKE_TURNS = "session.take_turns"` | `GET /session/accounts`, `POST /session/accounts/switch` | `launch` |
| W5 shared stream overrides | `SHARED_OVERRIDES = "stream.shared_overrides"` | `GET /stream/overrides`, `PUT /stream/overrides/shared` *(64 KiB body limit, §1.6)*, `DELETE /stream/overrides/shared` | `list` (read), `launch` (write the caller's own), `host_control` (write for every device) |
| W4 live statistics | `STREAM_STATS = "stream.stats"` | `GET /stream/stats` | `view` or `launch` |
| W2/W4 display map | `DISPLAY_MAP = "display.map"` | `GET /display/map` | `view` |

### 10.5 Other HTTP Routes

| Route | Port / Auth | Item | Summary |
| --- | --- | --- | --- |
| `POST /access/v1/pake/start`, `POST /access/v1/pake/finish` | HTTPS stream port; unpaired TLS client certificate | W1 SPAKE2 pairing | Certificate-fingerprint-bound SPAKE2 PIN exchange; 5 attempts per PIN, then the PIN is void. |
| `POST /access/v1/request`, `GET /access/v1/request/{id}` | HTTPS stream port; unpaired TLS client certificate | W5 Request Access | A device asks to pair without a PIN; the answer carries a six-digit device code shown on both screens; the admin approves in the console or from a device with `host_control`. |
| `GET /api/v1/events` | Console: sign-in or API token scope `events` | W5 host events | SSE stream of host lifecycle events. The first versioned console route: its JSON is additive-only within `schema_version`. |
| `GET /api/hooks`, `POST /api/hooks`, `POST /api/hooks/delete`, `POST /api/hooks/test` | Console: sign-in or token scope `hooks` | W5 command hooks | Command hooks beside `/api/webhooks`; an `elevated` hook needs the CLI opt-in (`butterpollo.exe hooks allow-elevated on`), never the console or the API. |
| `POST /api/holds/{token}/release` | Console: sign-in or token scope `hooks` | W5 launch holds | A hook or automation releases a launch it holds. |
| `GET /api/displays/map`, `POST /api/displays/map` | Console | W5 display map | Interactive arrangement of physical and virtual displays, journaled like every display change. |
| `POST /api/perf/record`, `GET /api/perf/records`, `GET /api/perf/records/{id}`, `DELETE /api/perf/records/{id}` | Console | W5 performance recorder | Start and stop a timing record of a live stream; list, read and delete records. |
| `GET /api/controllers/live` | Console | W5 controller view | SSE stream of the live controller state for the console's controller view. |
| `GET /api/access/requests`, `POST /api/access/requests/{id}/approve`, `POST /api/access/requests/{id}/deny`, `POST /api/clients/access` | Console | W5 Request Access, expiring access | Approve or deny waiting devices; set a device's access expiry. |
| `GET /play/ws`, `GET /guest/ws` | Browser play | W4 WebSocket fallback | WebSocket transport for browser play where WebRTC's UDP is blocked. |

### 10.6 Host Event Names (`GET /api/v1/events`, `GET /api/native/v1/events`, hooks)

Existing webhook names stay as they are (`pairing.paired`, `pairing.unpaired`, `app.started`, `app.stopped`, `power.restart`, `power.shutdown`, `webhook.test`, … in `rust/core/session/src/webhook.rs`). New names: `stream.started`, `stream.ended`, `game.launching` (holdable), `access.requested`, `access.expiring`, `access.ended`, `host.sleeping`, `host.waking`, `display.disturbed`, `display.recovered`, `console.switching` (take turns).

### 10.7 Nightjar `HostCapabilities::Feature` Mapping

Added in lockstep to `client/protocol/policy/src/http/capabilities/types.rs` (`Feature`, `Feature::ALL`, `Evidence`), `capabilities.rs` (`with_native`) and `HostCapabilities.java`, with recorded fixtures in `client/app/src/test/resources/protocol/capabilities/`.

| Item | Rust `Feature` / Java `HostCapabilities.Feature` | Proven By |
| --- | --- | --- |
| W1 | `Gf16Fec` / `GF16_FEC` | `FecGf16Version >= 1` |
| W1 | `HiResPcm` / `HI_RES_PCM` | `AudioHiResPcmVersion >= 1` |
| W1 | `AudioRedundancy` / `AUDIO_REDUNDANCY` | `AudioHiResPcmVersion >= 1` |
| W1 | `PakePairing` / `PAKE_PAIRING` | `PairingPakeVersion >= 1` |
| W1 | `ChaChaCipher` / `CHACHA_CIPHER` | `SessionCiphers & 2` |
| W1 | `AeadAudio` / `AEAD_AUDIO` | `SessionCiphers & 4` |
| W1 | `AckedLtr` / `ACKED_LTR` | `LtrAckVersion >= 1` |
| W1/W4 | `RecoveryAnchor` / `RECOVERY_ANCHOR` | `RecoveryAnchorVersion >= 1` |
| W2 | `DisplayNotice` / `DISPLAY_NOTICE` | `DisplayNoticeVersion >= 1` |
| W2 | `DisplayPhysicalSize` / `DISPLAY_PHYSICAL_SIZE` | `DisplayPhysicalSizeVersion >= 1` |
| W3 | `PadAudio` / `PAD_AUDIO` | `PadAudioVersion >= 1` |
| W3 | `Copilot` / `COPILOT` | `CopilotVersion >= 1` |
| W4 | `StreamStats` / `STREAM_STATS` | `StreamStatsVersion >= 1` (native `stream.stats` adds the snapshot route) |
| W4 | `AllMonitors` / `ALL_MONITORS` | `AllMonitorsVersion >= 1` |
| W2/W4 | `DisplayMap` / `DISPLAY_MAP` | native `display.map` |
| W5 | `HostEvents` / `HOST_EVENTS` | native `host.events` |
| W5 | `ExpiringAccess` / `EXPIRING_ACCESS` | native `session.access` |
| W5 | `RequestAccess` / `REQUEST_ACCESS` | `RequestAccessVersion >= 1` (approving from a device also needs native `access.requests` and `host_control`) |
| W5 | `TakeTurns` / `TAKE_TURNS` | native `session.take_turns` and `launch` |
| W5 | `SharedStreamOverrides` / `SHARED_STREAM_OVERRIDES` | native `stream.shared_overrides` |

### 10.8 Items Requiring Zero Wire Changes

Deterministic bitrate simulator (W1), direct encoding in the virtual display driver and its fallback (landed in 7.1.0), 24H2 wide colour gamut, AMF colour range probe, NVIDIA Instant Replay pause and the HDR Vulkan layer (W2), UMDF2 virtual peripherals, Linux pro audio and voice chat routing (W3), native decoders, the recovery gate's local decisions, present-mode and present-timing choices, the foldable split and companion panel and WebGPU HDR (W4), the three-mode controller mouse, tiered Hold-Select, and the user CLI and shortcuts (W5) change no wire format. The AMF range probe changes only what the stream's own bitstream signals (VUI `video_full_range_flag`), which every client already reads.

## 11. Workstation Mode 8.0

| Feature | Native API v1 route | Nightjar feature | Required access |
| --- | --- | --- | --- |
| `WORKSTATION_WORKSPACES` = `workstation.workspaces.v1` | `POST /workstation/workspaces` | `WorkstationWorkspaces` / `WORKSTATION_WORKSPACES` | Paired device with live view permission and its own verified Work control attachment, current generation and matching access path. A gaming grant alone confers no Work access. |
| `WORKSTATION_CONTROL` = `workstation.control.v1` | `GET /workstation/status`, `POST /workstation/session`, `/workstation/viewers`, `/workstation/displays`, `/workstation/apps`, `/workstation/manage`, `/workstation/browser`, `/workstation/files` | `WorkstationControl` / `WORKSTATION_CONTROL` | Paired device with a live Work grant (view or control) on its access path and a registered, verified provider. `status` and `watch` take a view grant; every mutation takes control; `open_terminal` takes the separate `terminal` grant; `/workstation/files` takes control plus `files_read` (`list_directory`/`stat`), `files_write` (`prepare_upload`), or either (`list_shares`). A gaming grant alone confers no Work access. |

Workspace reads and writes carry the attachment in the request body and never in a URL. No control-stream IDs, input magics, launch keys, SDP changes or serverinfo fields are allocated. The host withholds this capability without a live, verified provider. The earlier `session.coherence` reservation remains separate.

The eight `workstation.control.v1` routes are strictly additive v1: requests reject unknown fields and cap at 16 KiB, responses ignore unknown fields and unknown enums, and every answer is `application/json; charset=utf-8` with `Cache-Control: no-store`. `POST /workstation/session` takes a typed action (`start`, `resume`, `watch`, `handoff`, `disconnect`, `restart`, `end`) with a nonzero `request_id`, the `expected_generation` and `expected_revision` the caller last read from `status`, and explicit `confirm_end`/`confirm_restart` flags; it answers an `AttachmentTicket` (opaque `attachment_token`, `generation`, `role`, `scope`, `work_alpn: "rubylight-work/1"`, `work_port` — default `55421`, outside the default host span `47984..=48010` so guest HTTPS `47991` never collides) or a structured refusal. `viewers` takes `list`, `invite` and an exact `remove` of one visit id; `displays` takes `get`, `apply` (the whole canonical display list, validated) and `match_client`; `apps` takes `list`, `launch`, `transfer` and `close_window` by opaque catalog ids; `manage` takes `list_processes`, `terminate_process` (PID plus start-time verification), `list_peripherals`, `attach_peripheral`, `detach_peripheral` and `open_terminal`; `browser` issues and revokes explicit expiring browser attach grants, distinct from `/play` and `/guest`. `POST /workstation/files` (`FILES_PATH = "/workstation/files"`) provides controller-only authenticated shared-folder enumeration and bounded directory browsing (`list_shares`, `list_directory { share, parent_entry?, cursor? }` with cursor `<= 256` bytes, `stat { share, entry }`, and `prepare_upload { share, parent_entry?, name, size, sha256 }` with single-component filename validation and `size <= 16 GiB`), returning a `FilesReply` carrying the live nonzero `policy_revision` and opaque summaries (`ShareSummary { share_id, name, read_only }`, `FileEntrySummary { entry_id, name, is_dir, size, version, modified_unix_ms, sha256 }`, `PreparedUpload { share_id, source_id, destination_id, version, policy_revision }`) with zero OS paths ever exposed. No title, filename, PID, account name or session detail travels before authorization, and process summaries carry no names. The host advertises the capability only while a real provider is registered and the caller's live grant holds; with no provider (the default), `/capabilities` omits it and every route answers 403 `permission_required`.

`GET /workstation/status` carries an optional additive `capabilities` object (`WorkstationCapabilities`) with nine boolean flags, all defaulting to `false` and omitted entirely when empty so older clients and fixtures remain byte-compatible:

| Flag | Meaning | Default / Unsupported-Host Discovery Behavior |
| --- | --- | --- |
| `security_key` | Isolated FIDO2 / WebAuthn forwarding (`RWWA` v1, `RWBN` kind `10`). | `false` until child-session `[MS-RDPEWA]` DVC isolation passes live verification. |
| `wheel_input` | Native horizontal/vertical scroll wheel records (`RWIP` v1 kind `7`). | `false` on older hosts; Nightjar `Channels::send_wheel` refuses with `Error::Denied` without retiring the input channel. |
| `pen_input` | Native stylus/pen pressure/tilt/button records (`RWIP` v1 kind `8`, requires `PeripheralClass::Tablet`). | `true` in Rubylight 8.0 on supported Windows child sessions via session-isolated `CreateSyntheticPointerDevice` + `InjectSyntheticPointerInput` (`PT_PEN`). Nightjar `Channels::send_pen` refuses with `Error::Denied` without retiring the channel when `false`. |
| `clipboard_image` | Bidirectional RGBA8 clipboard images (`RWCB` kind `2` / `RWCF`). | `false` on older hosts; clients degrade to text-only clipboard. |
| `file_cancel` | Authenticated cancellation of individual active or paused file bindings over [RWFC](#cancel-a-work-file-transfer). | Omitted or false on older hosts. Nightjar sends no `RWFC` to those hosts. |
| `files_download` | Host-to-client file downloads (clipboard offers and `RWBN` kind `11` direct shared-folder downloads). | `false` on older hosts; Nightjar `Channels::begin_direct_file` refuses `Download` with `Error::Denied`. |
| `multi_app` | Concurrent multi-window subscriptions and per-window input binding (`serve_channels_windows`). | `false` on single-window hosts; clients stay single-window. |
| `microphone` | Isolated client-to-workstation microphone audio (`RWAU` direction `2`, `RWBN` kind `2`). | Supported in Rubylight 8.0 on Windows host, Nightjar Desktop, and Nightjar Android via a private virtual capture endpoint inside the limited owner helper when **Isolated microphone** is enabled in setup. Browser `/work/` sessions advertise `false` (playback-only). |
| `desktop_presentation` | Full isolated workstation desktop presentation (`PresentationTarget::Desktop`) with explicit viewer sharing decisions. | `false` until isolated full-desktop capture is verified; host refuses `PresentationTarget::Desktop` with `ProviderError::Unavailable`. |

The private Windows helper channel `Butterpollo.Workstation.Owner.<guid>` is local to the installed host. Each helper has a separate instance. The host starts its own executable with `--workstation-owner` or `--workstation-worker`, the host PID and a GUID suffix. Only the SYSTEM host can open the desktop, bind the limited worker, check the session, stop the worker and end the owned desktop over this channel. Requests and replies are bound to one generation and ordered within the pipe. No network listener, client message, application path, credential or arbitrary command is part of the channel.

Reserve `Butterpollo.Workstation.Confirmation.<guid>` for the worker's local [relationship check](../../rust/core/session/src/workstation/supervisor/confirmation.rs). It shares the worker control pipe's GUID under a distinct prefix. The SYSTEM host owns this single-instance pipe and pins the limited worker process. The worker verifies the server PID, session, SYSTEM owner and access list. The pipe authenticates the peers. The digest below checks freshness and agreement on the observations.

Each request contains a little-endian 64-bit sequence starting at 1 and a fresh 16-byte nonce. The 40-byte reply repeats the sequence and appends SHA-256 over `Rubylight.Workstation.Confirmation.v1\0` (including one terminating NUL), the 24-byte request and the following little-endian fields in order. Parent session ID, child session ID and worker PID each occupy 32 bits. Process creation time, logon LUID and the parent and child WTS logon times each occupy 64 bits. The reply never carries raw process or account identifiers. The [worker](../../rust/core/session/src/workstation/supervisor/handshake.rs) retires the link on any disagreement, sequence exhaustion, unexpected message or response taking one second or more. The diagnostic uses the same records over its own local pipe after reconnect. Its results cannot admit a worker or grant permissions.

Reserve `provision_application` and `withdraw_application` on this private channel. After both helper identities have been checked, the SYSTEM host can provision a locally approved executable on the limited worker. Only the local launcher can mint the read-only file reference in the worker process. The worker must reopen the executable independently under its own token. The request binds the application ID, worker generation, file identity, a fresh approval nonce and a bounded projection of video settings. The response echoes the application ID and nonce. Withdrawal retires that approval and any pending preparation or capture without closing a running app. Provisioning never launches a process and never grants device access. No network or Nightjar operation can supply these records.

The private `application_launch` operation accepts only a bound worker. For an explicit restore, `prepare` carries a saved application ID and a digest of the current attachment and presentation. The worker looks up its own approval, creates one suspended process and returns a single-use ticket with a random nonce, generation, application ID and digest. The ten-second deadline begins before process creation. The host checks the saved revision and live controller again before `start`. The worker accepts only that ticket for `start` or `cancel`. Withdrawal, cancellation and expiry discard the pending instance. A missing reply to a start requires checking the worker before another action. Launch messages carry no application paths, arguments, window handles or document references. Workspace sync cannot issue these operations.

On the private owner channel, `select_video` asks the bound worker to select an already registered application instance. The request carries an opaque catalog ID, its optional saved reference and a digest of the current attachment and presentation. Both IDs must match the registration exactly. The reference cannot launch or reopen anything. A `video_selected` reply echoes the application reference and returns a short-lived, single-use selection bound to that app ID. The media binding includes this ID so withdrawing one app can close its feed without interrupting other apps. A `video_missing` reply leaves other windows running. The host checks approval and the workspace revision again before `bind_video` and before publishing the resulting feed.

The private `Butterpollo.Workstation.Media.<guid>` pipe carries one preselected window on the same PC. Only a bound child worker can accept `bind_video` on its existing control pipe. The host and worker tie the separate pipe to the worker generation and a one-use selection. A digest binds that selection to the presentation and the controller’s current attachment without exposing the attachment token. Handoff and reconnect require fresh selections. Neither endpoint accepts a window handle, PID, path or client-selected crop. The first host request on version 1 is `describe`. The bound worker replies with `format` containing only its negotiated `rate_millihz`, `bitrate_kbps` and `full_chroma` flag. This sets the capture budget for the lifetime of that window. Invalid limits close the pipe. Subsequent requests for acquire, encode, poll, check and `observe_target` are ordered. One bounded reply describes a complete access unit, pending work, an idle source or a validation result. Encoded bytes follow in ordered local messages of at most 64 KiB each with a 16 MiB picture limit. Closing the pipe retires that source. This reservation allocates no GameStream message, RTSP flag, network endpoint or public capability.

The controller can request a read-only focus or hit test for the last complete picture delivered on that feed. The host checks the controller’s attachment, delivery sequence and live grants. The worker receives its own image number and either `keyboard` or `pointer` with physical client coordinates. The `target_observed` reply must echo the same image number and returns `matched` or `unconfirmed`. A match conveys no input grant. No key code, button, text or activation command is accepted.

### 11.1 Private Work clipboard records

Reserve `RWCB` version 1 for the dedicated Work attachment bulk stream. This prototype has no public endpoint, advertised capability, control ID or launch parameter. It never uses the gaming clipboard message `0x5508`, gaming file offers, an admin cookie or a desktop clipboard fallback.

Each authenticated record binds a fresh attachment identifier, host generation, direction and strictly increasing sequence. A fresh key is required for every attachment. A record carries one UTF-8 text item, one tightly packed RGBA8 image or an offer of file references. File offers contain bounded display names and opaque share, source and version identifiers with byte counts and SHA-256 digests. They grant no filesystem access. File contents use the separately authorized transfer engine. No path, command, credential or notification operation is defined.

The host and Nightjar use a one-use invitation on the owner attachment. The paired TLS path derives it at each end using [RWBN](#private-work-controller-bindings). A fresh 16-byte challenge binds the response to Nightjar’s current consent. The granted directions are the intersection of that consent and the host’s live grants. Each binding uses a new independent 32-byte key and random 16-byte stream ID, including after a reconnect or a new consent on the same attachment. Both endpoints take a local revision baseline to suppress pre-existing contents and echoes.

The 44-byte header uses little-endian integers. ChaCha20-Poly1305 authenticates the whole header as associated data. The nonce consists of the three bytes `RWC`, the direction byte and the eight sequence bytes. A 16-byte tag follows the encrypted body. Only an authenticated record advances the receive counter. Reject repeats and older sequences even if publication failed.

| Bytes | Field |
| --- | --- |
| 0–3 | `RWCB` |
| 4–7 | Version 1, direction (1 to Nightjar, 2 to the worker), two zero bytes |
| 8–15 | Nonzero attachment generation |
| 16–31 | Stream ID |
| 32–39 | Per-direction sequence starting at 1, never wrapping |
| 40–43 | Body length excluding the tag, from 1 to 33,554,441 bytes |

The first body byte selects the format. Kind 1 contains nonempty UTF-8 text with no NUL and a 1 MiB limit when encoded as UTF-16 including the terminator. Kind 2 has two 32-bit dimensions followed by exactly four bytes per pixel, at most 16,384 pixels per side and 32 MiB of pixels. Kind 3 has a 16-bit count of 1–128 files. Each entry holds four 64-bit values (share, source, version and byte count), the 32-byte digest, a 16-bit name length in bytes and a UTF-8 display name. Names must be unique single components. The receiver chooses the actual destination. An upload uses the host’s share and destination version. The stream ID, direction and authenticated sequence identify the offer on both sides. Each side compares its own clipboard revision locally before accepting an entry. A changed revision discards the old offer.

### Private Work audio records

Reserve `RWAU` version 1 for the isolated Work audio adapters. This contract adds no public capability, socket, ENet packet type or gaming audio flag. Only the authenticated controller can request audio. Playback and microphone are separately negotiated one-way streams, each with a fresh 16-byte challenge, 16-byte stream ID and 32-byte secret. On the [paired Work connection](#private-work-controller-bindings), each side derives the one-use invitation independently. The recipient checks the owner attachment token, attachment generation, direction and challenge before consuming it. Every rebind requires fresh material.

Each datagram contains one 5 ms block of signed 16-bit little-endian PCM at 48 kHz. Playback carries 240 interleaved stereo frames and microphone carries 240 mono frames. The 40-byte clear header is authenticated as associated data with ChaCha20-Poly1305. The encrypted samples follow the header, then the 16-byte tag. No padding or extra data is allowed. The nonce consists of four zero bytes followed by the little-endian sequence. Derive the stream key with HMAC-SHA-256 using the 32-byte secret as the key. Its input concatenates header bytes 0–31, the SHA-256 digest of the ASCII attachment token and the 16-byte challenge in that order. Accept only strictly increasing authenticated sequences. Loss can leave gaps. An invalid tag must never advance the receiver.

| Bytes | Field |
| --- | --- |
| 0–3 | ASCII `RWAU` |
| 4–7 | Version 1, direction (1 playback to Nightjar, 2 microphone to worker), two zero bytes |
| 8–15 | Nonzero attachment generation, little-endian |
| 16–31 | Nonzero stream ID |
| 32–39 | Sequence starting at 1, little-endian, never wrapping |

Both receivers discard a block once 50 ms has elapsed since its first locally observed byte. Authenticate a late block and consume its sequence so it cannot be replayed. Keep the route open for fresh blocks. Include time spent in the TLS receive buffer and waiting for worker delivery. The worker must check the age and live grant together immediately before writing any microphone samples. This bound measures local delay only.

The sender and receiver must recheck the original binding at delivery. An earlier attachment, presentation, audio route or local consent cannot authorize buffered samples on a new one. The worker must discard audio on loss and must never select a physical fallback endpoint.

### Private Work window input

Reserve `RWIP` version 1 for an ordered, reliable, controller-to-host stream bound to one window feed and its original authenticated owner receiver. Each invitation is single use. It binds a fresh 16-byte challenge, a nonzero first presented picture, attachment token, attachment generation, fresh 16-byte stream ID and fresh 32-byte secret. Use [RWBN](#private-work-controller-bindings) to bind these fields on the paired Work connection. No public socket, gaming input magic, control message, API capability or arbitrary window target is allocated.

A record is exactly 80 bytes. All integers are little endian. The first 48 bytes are associated data. Bytes 0–3 are ASCII `RWIP`, byte 4 is 1 and bytes 5–7 are zero. Bytes 8–15 contain the attachment generation, 16–31 the stream ID, 32–39 the sequence starting at 1 without gaps or wrap, and 40–47 the presented picture. Picture IDs never decrease. Bytes 48–63 contain the encrypted event followed by a 16-byte ChaCha20-Poly1305 tag at 64–79. Use four zero bytes and the sequence for the nonce. The key is HMAC-SHA-256 keyed by the secret over header bytes 0–31, SHA-256 of the ASCII attachment token, the challenge, first picture, opaque 64-bit window ID and 64-bit incarnation in order. Both IDs are nonzero and come from the original authenticated video subscription. The host resolves the receiver from its own transport context before comparing the IDs. A match never authorizes switching to a different receiver. Retire on authentication or sequence failure. Never retry a possibly applied event.

The 16-byte plaintext contains a kind at byte 0, zero at byte 1, and kind-specific little-endian fields in bytes 2–15. Kinds 1 and 2 press and release a keyboard HID usage on page 7 (0x04–0xa4 or 0xe0–0xe7) in bytes 2–3 with bytes 4–15 zero. Kind 3 moves the pointer (`x` at bytes 4–7, `y` at bytes 8–11) with bytes 2–3 and 12–15 zero. Kinds 4 and 5 press and release mouse buttons 1–5 in bytes 2–3 with `x`/`y` at bytes 4–11 and bytes 12–15 zero. Kind 6 releases the route with bytes 2–15 zero. Kind 7 sends native scroll wheel deltas (`dx: i16` at bytes 2–3, `x: u32` at bytes 4–7, `y: u32` at bytes 8–11, `dy: i16` at bytes 12–13, reserved zero bytes 14–15) requiring `dx != 0 || dy != 0`. Kind 8 sends native pen/stylus state (`pressure: u16` in `0..=1024` at bytes 2–3, `x: u32` at bytes 4–7, `y: u32` at bytes 8–11, `tilt_x: i8` and `tilt_y: i8` in `-90..=90` at bytes 12 and 13, `buttons: u8` bitmask `0x01` barrel / `0x02` eraser / `0x04` tip at byte 14 rejecting bits `> 0x07`, and `flags: u8` bitmask `0x01` in-range / `0x02` inverted at byte 15 rejecting bits `> 0x03`). Coordinates must be below 16384 and inside the worker's pinned client area. No text, device names, window handles, global coordinates or operating system commands are accepted.

Rubylight accepts only the 128 most recent pictures in an uninterrupted run of successful deliveries to that receiver. A failed send or missing picture cancels the route. Kind 8 (`Event::Pen`) additionally requires a live `PeripheralClass::Tablet` grant on the controller; if the `Tablet` grant is absent or withdrawn mid-stroke, Rubylight refuses `Event::Pen` and synchronously releases any held pen contact (`buttons != 0`) without disrupting unrelated keyboard/mouse input when the endpoint supports isolated pen release (or retires the full input lease otherwise). Switching focused input between windows (`A → B`) enforces strict stop-before-rebind (`RWST` on `A` releasing all held keys, buttons and pen state before `RWBN` on `B`), and disappearing subscribed targets are retired immediately on the next poll. Nightjar clears held controls locally on focus loss, automatically emits a clean zero-pressure pen-lift before `RWST` or teardown whenever pen contact is held, and may still close its original route with a terminal release after a focus change. A viewer cannot open an input route.

On the authenticated private media pipe, `open_input` names the worker’s most recent completed image. Its request sequence identifies the route. Each `send_input` carries that route, the latest completed image and one canonical event. The worker checks focus and pointer hits again at delivery. `close_input` releases only that route’s held controls. An uncertain reply closes the pipe without a retry. The Windows worker refuses input until a verified isolated endpoint is available.

### 11.4 Private Work file records

Reserve `RWFT` version 1 for a reliable, ordered, single-file transfer on an authenticated Work attachment. This private prototype has no public capability, network listener, ENet packet type or gaming fallback. Starting a clipboard transfer consumes one accepted offer entry. The source and destination come from independently approved local objects. No file name, path, command, credential or general filesystem operation travels in a file record.

An invitation binds the attachment token, generation, direction, random 16-byte challenge and 16-byte stream ID, source share, object and version, opaque destination, file size, SHA-256 and exact starting offset. Each binding uses a new 32-byte secret and distinct keys in the two directions. The [paired connection](#paired-work-files) derives the one-use invitation independently at each endpoint. Reconnection requires fresh consent on a newly presented controller attachment, matching transfer history, device, objects and original worker. All old stream material expires.

Integers are little endian. ChaCha20-Poly1305 authenticates a 40-byte header. Bytes 0–3 contain `RWFT`, byte 4 is 1, byte 5 is 1 for download or 2 for upload, byte 6 is 1 for host or 2 for client and byte 7 is zero. Bytes 8–15 contain the generation, 16–31 the stream ID and 32–39 the sequence number. Each direction starts at sequence 1 and rejects gaps, repeats and wrap. The nonce consists of four zero bytes and the sequence. A 16-byte tag follows the encrypted payload.

Derive each sender key with HMAC-SHA-256 using the new secret as the key. Concatenate header bytes 0–31, SHA-256 of the ASCII attachment token, the challenge, the four 64-bit identifiers (source share, source object, source version, destination), 64-bit file length, 32-byte file digest and 64-bit starting offset. All numbers use the header byte order. The sender role in the header separates the keys. Any failure to authenticate or sequence a received record retires that binding.

Each file is at most 16 GiB. Transfers use full chunks except for the final partial chunk. The host checks a separate local destination share and version for uploads. Both ends limit outstanding files to 32 per workstation session.

| Kind | Sender | Encrypted payload after the one-byte kind |
| --- | --- | --- |
| 1 Data | File source | 64-bit offset and 1 to 65,536 bytes |
| 2 Ack | File recipient | Next 64-bit offset after staging the complete chunk |
| 3 Finish | Nightjar | 32-byte SHA-256 of the entire file |
| 4 Commit | Rubylight | 32-byte verified SHA-256 authorizing the final publication or confirming upload completion |
| 5 Publication failed | Rubylight, uploads only | 32-byte verified SHA-256 identifying the upload the host could not save |

Rubylight sends exactly one terminal record for a verified file. It chooses the outcome after checking the destination and publishing the upload. A replaced clipboard, a conflicting destination or a failed save must never yield a successful commit. Nightjar checks the digest on either outcome, discards the failed transfer and keeps unrelated channels open. A paused clipboard upload can retain its private, content-free marker on disconnect. Publication still requires that exact clipboard sequence, owner and marker under the clipboard lock. A newer copy always wins.

Only one chunk can await acknowledgment. Record authentication failure, corruption or an I/O failure discards that transfer and its private staging. A clean interruption can leave one uncertain chunk. Resume reconciles the exact offset and verifies any retransmitted chunk against its original identity and digest. No append is repeated. The receiver uses a private, empty staging object, verifies the full staged contents and exposes the completed handle only after final authorization. Zero-byte files still require Finish and Commit. A lost final confirmation must never automatically start a second upload.

### 11.5 Private Work window video subscriptions

Reserve `RWVS` version 1 for key derivation in the private Work prototype. One authenticated attachment can request a snapshot of 1–32 approved windows. The worker describes each window through the local media pipe. The host chooses the surfaces, assigns fresh opaque IDs and fixes a capture sequence floor per subscriber. The client supplies a fresh 16-byte challenge, selection, presentation, snapshot revision and viewer flag. These echo the local request. Only the host's live attachment and grants determine access.

Use a new 32-byte secret and 16-byte subscription ID for each invitation. Derive each AES key from the first 16 bytes of HMAC-SHA-256 over `RWVS`, byte 1, subscription ID, SHA-256 of the ASCII attachment token, 64-bit generation, challenge, 64-bit selection, presentation and snapshot revision, viewer byte, track count byte, all track descriptions in order and the zero-based track index byte. Integers are little endian and boolean bytes are 0 or 1. Each description contains 64-bit window ID, incarnation and capture floor, signed 32-bit client origin x and y, 32-bit client width and height, 16-bit scale percentage, 32-bit negotiated video width, height and format, and one byte each for color matrix, HDR, chroma packing and full range. Never send titles, handles or keys in a video packet.

Use the existing AES-GCM video packet format with a negotiated packet size of 1392. Each track starts with an independent picture. The authenticated frame number is the capture sequence minus that track's floor, in 1 through 2,147,483,647. Renew the subscription before wrap. Nightjar adds back the floor and acknowledges local presentation only after the renderer accepts the picture for that window. A replacement snapshot retires the old receivers and input consent. The invitation is exchanged in process for offline tests. No public capability, network endpoint or control packet ID is assigned.

### Private Work video for saved applications

Reserve `RWVS` version 2 for an explicit, controller-only workspace subscription. The invitation is local to the private Work prototype. It requires the same attachment and live approvals as opening the saved applications. The caller supplies no application references. The host obtains one approved application per pinned feed, in track order. Reject missing, zero or duplicate application IDs, zero reopen references, mismatched counts and viewers. Never offer these bindings on an ordinary video subscription.

Use the version 1 derivation with version byte 2. After all track descriptions and before the stream index, append each application's 64-bit ID followed by its 64-bit opaque reopen reference (zero for absent), in order and little endian. Each key covers the entire mapping. The two invitation types require separate acceptance paths. The packet format, public feature listings and Moonlight negotiation are unchanged. Only a fully presented set of tracks can supply window placements to the workspace manager. The host rechecks application approvals independently for each catalog edit.

### Private Work monitor layout

Reserve `RWVS` version 3 for controller-only saved application tracks with a worker-observed monitor layout. Follow version 2 with version byte 3 and append the canonical display list after all application mappings and before the stream index. Version 1 remains the ordinary video format. Neither version 1 nor version 2 carries a monitor layout. Nightjar requires version 3 for saving rendered application placements.

The display list starts with a count byte (1–16). Each display occupies 24 bytes in ascending order of nonzero opaque display ID. Fields in order are the 64-bit ID, signed 32-bit horizontal and vertical origins in physical pixels, 16-bit width, height and scale percentage, an orientation byte (0 landscape, 1 portrait, 2 landscape flipped, 3 portrait flipped) and a primary byte (0 or 1). Integers are little endian. Apply the saved layout bounds, require exactly one primary and reject overlaps, duplicate IDs and trailing bytes. Device names, paths, monitor handles and physical hardware identifiers stay in the worker.

On the existing private media pipe the host may request `workspace_displays` after `describe` for the controller's approved feeds. The reply with status `workspace_displays` carries the canonical list as lowercase hex in `topology`. The current 1024-byte control limit remains in effect. The worker pins the list, checks it again on subsequent validation and retires the feed on loss or change. All feeds must agree. Losing one approved feed invalidates the saved layout as a whole, including queued pictures and input. A topology change requires fresh evidence and a new subscription. This extension adds no public capability or Moonlight message.

### Private Work controller bindings

Reserve `RWBN` version 1 for the dedicated `rubylight-work/1` ALPN on an already authenticated Work connection. No public listener, discovery capability, launch flag or Moonlight control message is assigned. Both endpoints require a completed full TLS 1.3 handshake, the expected paired peer leaf certificate and the same previously authenticated attachment. Keep one binding state per member connection. A controller uses that connection for video, focused input, audio, clipboard and file negotiation. A viewer uses a separate connection for shared video only. Each side pins the first binding to the active attachment. Nightjar also pins the connection to the local session instance. A reconnect requires a new attachment even if the device, generation and presentation are unchanged.

Capture the local connection identity for the close callback. On connection loss call `member_lost` on the host coordinator and `controller_lost` on the Nightjar window controller with their respective connection identities, then discard the binding state. A stale close must leave a replacement untouched. If a transport task exits before dispatching its close notification, the client refuses further delivery and the host detaches the affected member at its next authorization or isolation check.

Disable resumption and early data. The host resolves the device, attachment and window receiver from the authenticated stream. A request cannot choose a host resource by identifier.

The following records travel inside that connection. Video extends the reply as described below. Integers are unsigned little endian. Requests carry 64 bytes followed by a 32-byte HMAC. An affirmative reply repeats those 64 bytes, changes byte 7 to 1, may narrow byte 6, appends the fresh nonzero 16-byte stream ID, then a 32-byte HMAC. Refusal issues no channel. After transport failure abandon the exchange and retire any undelivered route.

| Bytes | Field |
| --- | --- |
| 0–3 | ASCII `RWBN` |
| 4–7 | Version 1, kind, access mask, request (0), acceptance (1) or refusal (2) |
| 8–15 | Nonzero attachment generation |
| 16–23 | Per-connection request sequence from 1, strict order, no wrap |
| 24–39 | Fresh nonzero consent challenge |
| 40–63 | Input window, incarnation and first picture, each eight bytes and nonzero. All zero for kinds 1–3, 9 and 10. Video and file bindings use these fields as described below. |

Kinds 1 and 2 negotiate `RWAU` playback and microphone separately, 3 negotiates `RWCB` and 4 negotiates `RWIP`. Kind 9 negotiates interleaved clipboard delivery. Kind 10 negotiates controller-only `RWWA` WebAuthn (`Service::WebAuthn = 5`; viewers are always refused). These six single-slot channels (`1..=4, 9, 10`) are tracked in `Service` and stopped via `RWST`. Multi-instance video (`5, 6`) and `RWFT` file bindings (`7, 8, 11`) intentionally have no single-slot `Service` entry and route via `Delivery::Other` so up to 32 concurrent transfers can share one connection without colliding. Only kinds 3 and 9 permit a clipboard access mask. Bits 0–3 grant read, write, file read and file write. Require read or write and the corresponding clipboard permission for file offers. Reject unknown bits.

Export 32 bytes with TLS label `EXPORTER-Rubylight-Work-Binding-v1` and context SHA-256 of the ASCII attachment token followed by the eight-byte generation. Use this exporter as the HMAC-SHA-256 key. The request authenticator covers byte 1 followed by its 64-byte body. The reply authenticator covers byte 2, the entire authenticated request and the full reply body (80 bytes plus any video description). The channel secret uses byte 3 and the same transcript as the reply. Feed it to the existing record codec once per side. No attachment token, endpoint identity, stream key or invitation object is serialized. Nightjar rechecks the original pending consent and presentation before accepting a reply.

### Paired Work video

Reserve kinds 5 and 6 of private `RWBN` v1 for ordinary window video (`RWVS` v1) and controller workspace video (`RWVS` v3). Both share the existing authenticated connection, sequence and generation. A viewer can request only kind 5. Byte 6 is the viewer flag (0 or 1). The three nonzero little-endian u64 fields at offsets 40, 48 and 56 are the local selection revision, presentation reference and subscription revision. These references only correlate the response. The host chooses the feeds from the active presentation and verifies the requesting member and role. A peer can never select an application or monitor by sending an ID here.

The affirmative response starts with the existing 80-byte reply prefix and extends it with a one-byte track count (1–32) and the ordered 58-byte descriptions defined in the RWVS key derivation. Kind 6 then appends the ordered 16-byte application mappings and canonical monitor list. Kind 5 never carries those fields. Each side validates the exact length and rejects trailing data. The maximum response including the tag is 2,866 bytes. HMAC domains 2 and 3 cover the entire extended reply body after the authenticated request, including the count, tracks and any mappings and topology. Use the resulting channel secret and the reply ID with the corresponding RWVS derivation. Never send a stream key or an invitation object. Run video payloads on the existing encrypted per-track media path.

The receiver can subscribe before the first frame. Preserve the active presentation until the replacement passes authentication and the pending reservation is still current. Only a presented frame can authorize focused input. A failed reply retires the undelivered subscription and keeps its revision floor. A viewer disconnect withdraws only that viewer.

### Paired Work files

Reserve kinds 7, 8 and 11 of private `RWBN` v1 for `RWFT` file transfers on the controller TLS connection using the shared request sequence:

- **Kind 7 (clipboard-offer start):** Strictly consumes one single-use clipboard offer from that connection (`offset == 0`). Never used for direct shared-folder transfers.
- **Kind 8 (resume):** Resumes one eligible paused `RWFT` job (whether started from kind 7 or kind 11) on a fresh controller attachment with fresh consent and matching transfer continuity, including a retry at offset zero. Never interpret a failed resume as a start.
- **Kind 11 (`DIRECT_FILE_KIND` / `DirectFile` — direct shared-folder start):** Starts one direct shared-folder `RWFT` transfer without a prior clipboard offer (`offset == 0`), bound to a host-issued `ShareApproval { share, destination, direction, policy_revision }` from `POST /api/native/v1/workstation/files` and validated against live `WorkstationProvisioning` (`shared_folder`, `can_write_share`, and exact nonzero `policy_revision`). `begin_direct_file_tls` accepts **only** kind 11 and refuses kind 7; `begin_file_tls` accepts **only** kind 7 and refuses kind 11. Like kinds 5–8, kind 11 routes via `Delivery::Other` (not single-slot `Service` / `RWST`) so up to 32 concurrent transfers can coexist on one connection.

All three kinds keep the 96-byte request and 112-byte reply layout. Byte 6 is the direction (1 for download or 2 for upload). Bytes 40–47 are the little-endian offset (always zero for kinds 7 and 11). Bytes 48–63 carry a 16-byte truncated HMAC-SHA-256 selection tag under the connection exporter over domain byte `4`:

- For kinds 7 and 8: `[kind, direction]`, 16-byte `challenge`, little-endian u64 `offset`, `share_id`, `source_id`, `version`, `destination_id`, `size`, and 32-byte `sha256`.
- For kind 11 (`DirectFile`): `[11, direction]`, 16-byte `challenge`, little-endian u64 `offset` (`0`), `share_id`, `source_id`, `version`, `destination_id`, `size`, 32-byte `sha256`, and little-endian u64 nonzero `policy_revision`.

Each endpoint computes this tag independently from its local selection and compares it in constant time before consuming a clipboard offer, opening a direct shared-folder transfer, or reopening a paused job. Direct shared-folder transfers revalidate `ShareApproval` (share existence, non-read-only for uploads, and exact `policy_revision`) on start, every chunk, resume, and final publication; any `policy_revision` change retires affected transfers immediately. The binding records carry no file names, OS paths, raw identifiers or file digest.

Use the standard request and reply authenticators. For paired file bindings, Rubylight chooses the first 16 bytes of HMAC-SHA-256 under the current Work binding exporter over domain byte 7 followed by the entire 96-byte authenticated request as the fresh stream ID. Reject a zero ID. Each bind or resume has a fresh sequence and challenge. Nightjar can identify a potentially accepted job if the connection drops before the reply arrives. The ID grants no access. Passing the full locally approved request and the separate channel secret to `RWFT` still requires an authenticated acceptance. A failed reply write retires the undelivered job and private staging. Disconnect retires channel keys and leaves eligible unfinished objects paused. Resume requires the paired transport again.

### Paired Work transport

Within the private `rubylight-work/1` TLS stream, prefix each record with its byte length as a little-endian u32, excluding the prefix itself. Both peers bound the length before buffering a record and validate the sender, record type, generation and header against the inner format. Use the existing authenticators and delivery checks for each channel. No listener, public port, discovery field or gaming transport change is allocated.

| Record | Sender | Bytes excluding prefix |
| --- | --- | --- |
| `RWBN` v1 | Nightjar request, host response | 96 for a request, 112 for a fixed response, up to 2,866 for video |
| [`RWST` v1](#paired-work-channel-stop) | Either peer | 72 |
| `RWIP` v1 | Nightjar | 80 |
| `RWVD` v1 | Host | 33–65,567 |
| `RWAU` v1 | Host playback, Nightjar microphone | 1,016 or 536 respectively |
| `RWCB` v1 | Either peer, kind 3 only | Up to 33,554,501 |
| `RWCF` v1 | Either peer, kind 9 only | 49–16,432 |
| [`RWFC` v1](#cancel-a-work-file-transfer) | Nightjar request, host acknowledgement | 64 |
| `RWFT` v1 | Either peer, subject to transfer direction and record kind | Up to 65,601 |
| [`RWWA` v1](#private-work-webauthn-records) | Either peer, controller-only kind 10 | 64–65,873 |

Reserve `RWVD` version 1 for one sealed RWVS datagram on the same authenticated Work TLS connection. Bytes 0–3 are ASCII `RWVD`, byte 4 is 1 and bytes 5–7 are zero. Bytes 8–15, 16–23 and 24–31 are nonzero little-endian u64 generation, window and incarnation. The remaining 1–65,535 bytes contain one encrypted video packet. Reject a mismatched generation or sender before allocating the payload. Resolve only the indicated track and verify its AES-GCM tag before delivery. No UDP endpoint is negotiated.

Allow one outstanding binding request on the connection. Established channels may still exchange records while waiting for the reply. A host that verified and consumed the request but refused the operation returns a fixed 112-byte response even for video. Copy the original 64-byte request body with byte 7 changed to 2, append 16 zero bytes, then authenticate with the standard domain 2 reply HMAC. Verify this exact response against the pending request. It grants no channel and carries no reason. A later attempt needs a new request and sequence.

A framing error, failed write, unexpected EOF, timeout or unauthenticated binding request closes the connection. Never scan for another record boundary or replay a request after reconnect. On loss, use the retired connection identity to detach the matching member and clear dependent resources on both peers. Video packets remain on the existing encrypted per-track media path.

The [socket adapter](../../client/protocol/wire/src/work_bind/transport.rs) gives each record one absolute deadline of up to 30 seconds. A quiet socket has no running timer. Use `receive_if_ready` or `delivery_at(false, …)` to poll. Each poll permits up to 16 socket operations and 64 KiB of new TCP input. An incomplete TLS record, length prefix, header or payload remains pending between polls. Continue running device, focus and privacy checks. Schedule another poll by `receive_deadline()` even if the socket stays quiet. A blocking `receive` can finish a partial read. Neither a new read nor a write in the other direction extends the deadline. Check it before invoking local device callbacks. Writes are synchronous except for interleaved clipboard pieces. Keep blocking I/O off the UI thread and outside state locks.

For clipboard delivery, supply the current local revision on each poll. A missing or changed revision cancels the paste, even if a later poll supplies the original revision again. Compare the expected revision at the destination immediately before applying content. Count playback and microphone age from the first locally observed bytes. When several records arrive together, draining buffered data later cannot give it a newer arrival time or a new clipboard destination.

### Cancel a Work file transfer

Reserve `RWFC` version 1 for cancelling one file transfer over the paired Work connection when the host advertises `file_cancel`. An interrupted transfer may remain paused for resume. Choosing Cancel explicitly releases the host's destination and any unpublished clipboard batch associated with that transfer.

A record is exactly 64 bytes. Bytes 0–3 are ASCII `RWFC`, byte 4 is 1, byte 5 identifies the sender (2 for Nightjar, 1 for Rubylight), and bytes 6–7 are zero. Bytes 8–15 contain the current attachment generation as a little-endian u64. Bytes 16–31 contain the transfer's last authenticated 16-byte `RWFT` stream ID. Bytes 32–63 contain HMAC-SHA-256 under the current connection's Work binding exporter over the single domain byte 6 followed by bytes 0–31.

The host verifies the controller, ownership history, presentation and current grants. For clipboard transfers it checks both the clipboard and file permissions in that direction. An accepted resume assigns a new stream ID. Cancelling an absent or superseded stream has no effect on a replacement transfer. The host acknowledges the same ID after retiring any matching job. The acknowledgement does not undo a publication already committed.

Nightjar consumes an outstanding bind reply even if the user cancels during negotiation. An accepted binding is cancelled before any more file data is sent. Nightjar discards in-flight records for that ID until the ordered acknowledgement arrives. Every outstanding cancellation has its own absolute record deadline. An invalid or late acknowledgement retires the connection.

If a file bind reply or cancellation acknowledgement is lost, Nightjar retains only the affected opaque IDs for cleanup. After proving continuity of the paired controller, it authenticates each cancellation again with the new connection's exporter before starting another transfer. For an interrupted resume it cancels both the prior stream and the proposed replacement, since only one could still exist. A changed owner or invalid continuity proof discards the IDs locally.

### Interleaved Work clipboard

Reserve `RWBN` kind 9 and `RWCF` version 1 inside the existing paired Work connection. The request, consent mask and response have the same layout as kind 3. Include kind 9 in both authenticators, key derivation and the corresponding `RWST` stop. These modes share one clipboard subscription slot. Never retry a declined request in another mode. There is no public capability, game packet or listener.

Seal the complete item once with `RWCB`. Split those sealed bytes into canonical pieces of 16,384 bytes except for the final remainder. Even a small item travels in one `RWCF` frame. Each frame has the usual length prefix and a 48-byte little-endian header.

| Bytes | Field |
| --- | --- |
| 0–3 | ASCII `RWCF` |
| 4–39 | Copy the corresponding `RWCB` fields unchanged, including version, direction, reserved bytes, generation, stream and sequence |
| 40–43 | Total sealed record length, including header and tag, from 61 to 33,554,501 |
| 44–47 | Absolute offset in that record, starting at zero |
| 48 onward | Exactly the next piece of the original sealed record |

TLS protects the fragments. Check the first embedded header before reserving space. Each direction may have one unfinished item. Reject gaps, overlaps, reordered parts and changed metadata. Keep the original deadline and receiving clipboard revision across every poll, including polls that deliver another service. Allow audio, input and stops between pieces. Discard partial state on retirement. Only the original clipboard channel can authenticate the completed item, check its sequence and authorize publication.

Nightjar requests this mode with `begin_interleaved_clipboard`. Queue the selected revision once with `queue_copy` on Nightjar or `queue_clipboard` on Rubylight. On each tick, check local access, call `flush_clipboard` at most once and keep polling incoming records with `wait=false`. A successful flush returns true once the local socket has accepted the final piece. Only the receiver can confirm a paste.

If the send buffer fills halfway through a piece, the next authorized flush continues the same TLS write. Skip audio sampling and new local binding requests until the write drains. Continue reading the other direction. Between complete pieces a clipboard stop leaves audio and input running. If a stop or another required synchronous write would interrupt a partially written TLS record, close the member connection and release held input. Never send the rest of a withdrawn selection to make room for a stop.

### Paired Work channel stop

Reserve `RWST` v1 only inside the private `rubylight-work/1` connection. Either peer can retire an established playback, microphone, clipboard or focused input channel without disconnecting the member or closing unrelated channels. The same length prefix applies. No public capability, listener, game message or route is allocated.

The record has 72 bytes. Bytes 0–3 are ASCII `RWST`. Bytes 4–7 contain version 1, the corresponding `RWBN` service kind (1–4, 9 or 10), sender (1 host, 2 Nightjar) and a zero reserved byte. Bytes 8–15 contain the attachment generation, 16–23 the successful binding request sequence and 24–39 the 16-byte stream ID from that reply. All integers use little endian. Require nonzero generation, sequence and ID. Bytes 40–71 contain HMAC-SHA-256 under the connection exporter over the domain byte `0x05` followed by bytes 0–39.

Stop local delivery before sending. A receiver must verify the direction, connection, generation, authenticator and the exact installed binding before retiring any route. Crossed stops and delayed records for retired bindings cannot affect replacements. A stop grants no authority, carries no user content and requires a fresh negotiation to restart sharing. Input stop releases all held input on that binding. Clipboard stop discards unaccepted offers. Connection failure still tears down all channels on the affected member.

The controller loop processes established channels while a binding request is pending. If consent ends in flight, Nightjar verifies the reply and immediately stops any subscription that the host opened. A declined request cannot install a route. After local consent or focus changes, call `Channels::sync` before accepting more events. On a device, privacy or grant notification, Rubylight calls `sync_channels` to recheck the worker and any open audio ports. Polling the idle loop also performs that check on the first tick after 500 ms. A failed isolation check closes the member connection. It never signs out the desktop.

### Private Work input status

Reserve `check_input { stream }` and `input_status { stream, active }` on the existing private host-to-worker window pipe. The opening request sequence identifies the input stream. Require an exact match to the one stream on the verified window, the usual pipe binding and the next request sequence. The limited worker rechecks any pinned controls before and after querying the endpoint. While a key or button is held it also performs this check locally, independent of host requests. After local release it retains the stream number to acknowledge a racing close or status request. This request delivers no event, changes no focus and carries no key, position, title or device identity.

An inactive reply confirms the worker has released the entire input endpoint. Acknowledge it once and retire the corresponding host and Nightjar input routes with `RWST`. A new input route requires a fresh negotiation. A missing, mismatched or uncertain reply cannot confirm release. Retire the affected connection and block delivery on uncertain worker cleanup. There is no public opcode, capability or listener.

### Private Work WebAuthn records

Reserve `PeripheralClass::SecurityKey` (`"security_key"`), `Service::WebAuthn = 5` (`RWBN` / `RWST` wire kind `10`, preserving `RWBN` kind `5` for ordinary video), and `RWWA` version 1 for controller-only, session-isolated FIDO2 / WebAuthn forwarding (`docs/designs/33-workstation-webauthn.md`). Viewers and browser guests are always refused, and `status.capabilities.security_key` defaults to `false` until the host's child-session `[MS-RDPEWA]` (`"WebAuthN_Channel"`) DVC bridge passes live connected-key isolation verification. No public socket, gaming control ID or launch flag is allocated.

Each binding uses `RWBN` kind `10` (byte 6 zero, bytes 40–63 zero) with a fresh nonzero 16-byte challenge, 16-byte stream ID and 32-byte channel secret derived via the `RWBN` transcript. Separate host (`1`) and client (`2`) ChaCha20-Poly1305 keys are derived with HMAC-SHA-256 keyed by the 32-byte secret over `RWWA`, version `1`, direction byte (`1` or `2`), two zero bytes, 64-bit generation, 16-byte stream ID, SHA-256 of the ASCII attachment token and the 16-byte challenge in order. All integers are little endian.

The 40-byte clear header is authenticated as associated data, followed by the encrypted body and a 16-byte ChaCha20-Poly1305 tag. The 12-byte nonce is three zero bytes, the direction byte (`1` or `2`) and the 8-byte little-endian sequence. Each direction starts at sequence `1` and strictly rejects gaps, repeats and wrap; a failed tag never advances the receive counter.

| Bytes | Field |
| --- | --- |
| 0–3 | ASCII `RWWA` |
| 4–7 | Version `1`, direction (`1` host → client, `2` client → host), kind (`1` Request, `2` Response, `3` Cancel, `4` Version), reserved zero byte |
| 8–15 | Nonzero attachment generation |
| 16–31 | Nonzero stream ID |
| 32–39 | Per-direction sequence starting at 1, strict order, no wrap |

CBOR payloads are capped at `MAX_WEBAUTHN_PAYLOAD = 65_536` bytes. The host scrubs any Windows `HWND` embedded in `[MS-RDPEWA]` requests before encoding; `RWWA` never carries an `HWND`, PID, username or host path. At most one ceremony may be in flight per generation; cancellation matches `webAuthNPara.cancellationId` and maps to `0x80090036` (`NTE_USER_CANCELLED`).

| Kind | Allowed Direction | Encrypted Payload |
| --- | --- | --- |
| `1` Request | Host → Client (`1`) | Nonzero 16-byte `ceremony_id`, `timeout_ms` (`1..=120_000` u32), `rp_id_len` (`1..=255` u16), UTF-8 `rp_id` (no control chars/whitespace), `cbor_len` (`1..=65_536` u32), sanitized CBOR bytes |
| `2` Response | Client → Host (`2`) | Nonzero 16-byte `ceremony_id`, `status` (`u32`, `0` = OK or HRESULT such as `0x80090036`), `cbor_len` (`0..=65_536` u32; nonzero when `status == 0`, zero when `status != 0`), CBOR response bytes |
| `3` Cancel | Either (`1` or `2`) | Nonzero 16-byte `ceremony_id`, `reason` (`1` UserCancelled, `2` GrantRevoked, `3` Disconnected, `4` Timeout, `5` Busy, `6` IsolationLost) |
| `4` Version | Either (`1` or `2`) | Nonzero `api_version` (`u32`), `flags` (`u32`, must be `0` in v1) |

## 12. Wi-Fi Radio Keep-Awake (Post-7.9.5)

Opt-in gap-filling downlink keep-awake datagrams on the existing video UDP socket so aggressive Wi-Fi power savers (such as Scheduled PM) do not batch quiet or bursty low-bitrate streams into 40+ ms sleep cycles. Preserves `PROTOCOL_VERSION`, `API_VERSION = 1`, and zero default-path overhead or latency. Allocates **no control message ID**.

| Surface | Reservation | Notes |
| --- | --- | --- |
| `/serverinfo` | `WifiKeepAwakeVersion` = `1` (`wifi_keepawake::SERVERINFO_FIELD`) | Advertises host support for RTSP opt-in and Stream Doctor live toggling. |
| RTSP `DESCRIBE` | `a=x-rl-video.wifiKeepAwake:1` (`wifi_keepawake::DESCRIBE_ATTRIBUTE`) | Stock clients ignore unknown `x-rl-*` lines; `Offered::NONE` emits nothing. |
| RTSP `ANNOUNCE` | `a=x-rl-video[0].wifiKeepAwake:<ms>` (`wifi_keepawake::ANNOUNCE_ATTRIBUTE`) | Sent only when offered and enabled on a wireless client; `0` = off, nonzero clamped to `2..=10` ms (default `2` ms). Refused when not offered. |
| Video UDP downlink | 4-byte sentinel `RLKA` (`wifi_keepawake::DATAGRAM`) | The host fills idle gaps `>= interval_ms` after the first real video frame. Nightjar drops these before decryption, statistics and feedback. Older Nightjar versions also use this form on the uplink. |
| Video UDP uplink | `RLKA` followed by 92 zero bytes (`wifi_keepawake::UPLINK_DATAGRAM`) | While active, Nightjar sends one every `12 ms` between ordinary media pings. The host drops both exact forms before session lookup. Earlier v1 hosts ignore the padded form as an unknown ping because it matches neither `PING` nor the session's 16 hexadecimal characters. Neither direction affects the video pacer or bitrate accounting. |
| Native API `RemedyId` | `wifi_keep_awake` (`RemedyId::WifiKeepAwake`) | Additive v1 remedy on existing `GET /stream/doctor` and `POST /stream/doctor/apply` (apply sets `2` ms live; undo restores `0`). |
| `HostCapabilities::Feature` | `WifiKeepAwake` / Java `WIFI_KEEP_AWAKE` | Proven by `WifiKeepAwakeVersion >= 1`. |
