# Item 30: Rubylight 7.1 parity: transport, displays, peripherals, presentation and control (Waves 1–5)

[Rubylight docs](../README.md) › [Engineering notes](../README.md#engineering-notes) · [Reservations](00-protocol-reservations.md#10-rubylight-74-parity-reservations-30-r71-paritymd)

Status: engineering design, written 2026-11-29. Wave 1 is being implemented in parallel (§6.1); Waves 2–5 are design only. Every wire name, id and route below is reserved in [`00-protocol-reservations.md` §10](00-protocol-reservations.md#10-rubylight-74-parity-reservations-30-r71-paritymd); implementers allocate nothing outside it.

Depth bar: [`docs/encoder-focus-design.md`](../encoder-focus-design.md). Each feature that touches the capture, encode, send, receive, decode or present path ships **off or opt-in** until its measurement gate (§6.3) passes on our own release builds; turning a default on is a separate change that quotes the numbers in `rust/PERFORMANCE.md`.

## 1. Summary & User Experience

Rubylight 7.1 closes the remaining gaps between Rubylight + Nightjar and the best streaming stacks: stronger loss repair, safer pairing, a stream that survives the PC's displays changing under it, controllers that need no extra driver package, a client that shows exactly where its time goes, and a host that scripts and shares cleanly. In the user's words:

**Wave 1: transport and recovery**
- **Stronger loss repair at high bitrates.** Very large frames (4K at high bitrate, 8 Gbps PyroWave on a wired LAN) are repaired by one wide error-correction block instead of being split into many small ones that each give up early. Stock Moonlight clients keep today's repair, byte for byte.
- **Pairing without a man in the middle.** The PIN now proves both devices' certificates: someone between the device and the PC gets one guess, not an offline search. The existing PIN pairing keeps working for every client.
- **A faster cipher on TVs and older phones.** Devices without AES hardware (many Android TVs and 32-bit ARM boxes) can use ChaCha20-Poly1305, and audio and microphone packets gain authenticated encryption on clients that ask.
- **Recovery without grey smears.** After a lost packet the client keeps the last good picture until a proven clean picture arrives, and the host repairs from a reference the client confirmed it has, instead of a full keyframe, where the encoder supports it.
- **Bitrate changes we can trust.** The host's bitrate and pacing controller is checked in every build against recorded links (Wi-Fi fades, cellular hand-offs, bufferbloat), so a change that makes it worse fails a test instead of a user's evening.

**Wave 2: the PC's displays and encoders**
- **Direct encoding in the virtual display.** The virtual display can encode its own picture, skipping a copy between processes; where it cannot, the stream uses today's path and says so.
- **Streams that survive display changes.** A monitor waking, a dock replugging, a driver update or a TV going to standby no longer ends the stream: the client holds the last picture and shows "The PC's display changed. Recovering…", and the host recovers step by step.
- **Physical screens can go dark.** While streaming to the virtual display, the PC's own monitors can be told to sleep over DDC/CI and are woken when the stream ends, a crash included.
- **Right colours and size everywhere.** Windows 11 24H2's separate wide-colour and HDR switches are honoured on the virtual display; the virtual display reports the client screen's physical size, so Windows picks the right text size; AMD GPUs that write a different colour range than asked are measured at start-up and streamed correctly.
- **No fight with NVIDIA Instant Replay.** When Instant Replay would share the encoder with a stream, the host pauses it for the stream and resumes it after.
- **HDR in Vulkan games on the virtual display**, through a small Vulkan layer that is active only while such a stream runs.

**Wave 3: controllers and audio**
- **Controllers without USB/IP.** Steam Deck, Switch, mouse and precision touchpad devices become Rubylight's own signed drivers; the separate USB/IP package is no longer needed for them.
- **DualSense speaker and haptics, all four channels**, from games on the PC to the controller in the player's hands.
- **Voice chat stays yours.** Discord and similar apps can be kept out of the stream's sound, so the remote player does not hear themselves.
- **Lossless audio for listeners who care**: 16- or 24-bit PCM up to 176.4 kHz on a LAN, extra audio protection only while packets are actually being lost, and a pro-audio path on Linux.
- **Co-pilot.** A second device's controller can drive the same player, like a console's co-pilot mode.

**Wave 4: Nightjar presentation**
- **Decoders without FFmpeg** on Windows (D3D11 video), Linux and Windows (Vulkan Video) and Linux ARM (V4L2), with FFmpeg kept as the fallback.
- **Latest-frame presentation and an honest clock.** Nightjar shows the newest frame without tearing where the GPU supports it and measures when each picture actually reached the glass.
- **Live p50/p95 numbers** for every stage in the HUD, and a statistics file (`--stats-json`) for testers.
- **All monitors or one window.** Nightjar desktop can show the PC's whole desktop across monitors, or make the PC's virtual display match its window.
- **Foldables.** On a foldable phone the stream spans the inner screen around the hinge, or sits on the top half with controls, keyboard and statistics on the bottom half.
- **Browser play in HDR**, with a WebSocket fallback where a network blocks WebRTC.

**Wave 5: console and control**
- **The console shows the PC.** An interactive map of the PC's displays, a performance recorder with charts, and a live controller view.
- **Scripts that fit.** A live event stream, command hooks that can hold a game's launch until they finish, a `host.sleeping` event, and elevated hooks only after an administrator allowed them at the PC's command line.
- **Ask, don't type a PIN.** A device can request access; both screens show the same device code; the owner approves. Access can expire, with warnings five and one minute before.
- **Take turns on one PC.** Each player streams their own Windows account, one at a time, switched like Windows' own Switch user.
- **Shared stream settings**, so a game's settings follow the person across their devices.
- **The mouse that does the right thing.** The client switches between relative and absolute mouse as the game captures or frees the cursor; a controller can be a mouse in three modes; holding Select reaches the menu, the controller mouse or disconnect by how long it is held; Nightjar gains a command line and editable shortcuts.

Copy rules: no "Experimental" labels, no mod names, no upstream project names in any UI text or release note (credits live in `NOTICE` and `rust/THIRD_PARTY.md` only), dynamic button glyphs, plain-English errors that say what happened and what to do.

## 2. Protocol, Native API & Capability Contract

### 2.1 Invariants

1. `PROTOCOL_VERSION` and `rubylight_native_api::API_VERSION = 1` stay unchanged. Every addition is additive: an element, a DESCRIBE line, an ANNOUNCE attribute, a launch parameter, a control id in `RUBYLIGHT_71_CONTROL_IDS = 0x5550..=0x555F`, or a new native route.
2. **A client that asks for nothing new sees nothing new.** `tests/host/tests/reconnect_tests/extension_tests.rs` gains one case per item: stock serverinfo, DESCRIBE and stream bytes are unchanged when the client sends no opt-in. GF(2^16) FEC, the video header flag `0x20`, ChaCha20, AEAD audio, recovery anchors, pad audio and statistics appear only after the stream's own ANNOUNCE or launch opt-in.
3. **Gate on capabilities, never on brand or version.** Nightjar adds each feature to `Feature` (`client/protocol/policy/src/http/capabilities/types.rs`), `Feature::ALL`, `Evidence`, `with_native` and Java `HostCapabilities.Feature`, with recorded serverinfo and `/capabilities` fixtures under `client/app/src/test/resources/protocol/capabilities/` checked by `client/protocol/client/tests/capabilities_contract.rs` (§9.7 of the reservations).
4. **Land with the client side.** Every wire item lands in one change across `rubylight-protocol`, `rubylight-wire`, `rubylight-native-api`, the host, `nightjar-core`/`nightjar-policy`, both apps, `docs/control-messages.md` / `docs/native-api.md`, `client/protocol/client/tests/control_messages_contract.rs` and `tests/interop/`.
5. **Fail visibly.** A refused opt-in answers the ANNOUNCE or launch with a named reason; the host never silently drops to another FEC scheme, cipher, encoder path or HID backend mid-stream.

### 2.2 Per-item contract (summary of reservations §9)

| Item | Offer | Opt-in | Notes |
| --- | --- | --- | --- |
| GF(2^16) FEC | `FecGf16Version=1`, `a=x-rl-video.fecGf16:1` | ANNOUNCE `x-rl-video[0].fecGf16:1` | Header byte 26 flag `0x20` marks a GF(2^16) block. Shard length even. Used only when a frame needs more than 255 shards or more than 4 GF(2^8) blocks; otherwise the stream sends today's GF(2^8) blocks. |
| Hi-Res PCM | `AudioHiResPcmVersion=1`, `a=x-rl-audio.pcmFormats:<maxHz>,<maxBits>` | ANNOUNCE `x-rl-audio.pcmFormat:<Hz>,<bits>` | 16/24-bit, 44.1/48/88.2/96/176.4 kHz stereo; at most 96 kHz for 7.1 and 7.1.4. Refused when the route's measured capacity is below twice the PCM rate. |
| Audio redundancy | rides `AudioHiResPcmVersion` | ANNOUNCE `x-rl-audio.redundancy:1` | Loss-gated (§4.9); no new control id. |
| SPAKE2 pairing | `PairingPakeVersion=1` | `POST /access/v1/pake/start` + `/finish` | Identities are both certificates' SHA-256 fingerprints; key confirmation MACs over the transcript; 5 attempts per PIN. |
| ChaCha20 / AEAD audio | `SessionCiphers` mask | ANNOUNCE `x-rl-cipher.choice`, `x-rl-audio.aead:1` | HKDF-SHA256 key derivation (reservations §9.3). Stock clients keep AES-128-GCM video/control and AES-128-CBC audio. AEAD audio/mic carries a 64-packet sliding replay window. |
| Acked long-term references | `LtrAckVersion=1` | launch `rlLtrAck=1` | Stock `0x0350 SS_LTR_FRAME_ACK`; the host sets the video header's ack-request bit (`extra_flags & 0x1`) only on opted-in streams and only after loss (§4.3). |
| Recovery anchors | `RecoveryAnchorVersion=1`, `0x5551` | launch `rlRecoveryAnchor=1` | Without it, the client's recovery gate still runs on IDR and local recovery-point SEI. |
| Display notice | `DisplayNoticeVersion=1`, `0x5552` | launch `rlDisplayNotice=1` | |
| Physical size | `DisplayPhysicalSizeVersion=1` | launch `rlDisplayMm=<w>x<h>` | Written into the virtual display's EDID (§3.2). |
| Pad audio | `PadAudioVersion=1`, `0x5553` | launch `rlPadAudio=1` | |
| Co-pilot | `CopilotVersion=1`, `0x5555` | launch `rlCopilot=1` | Owner approval through the existing guest flow. |
| Statistics, glass clock | `StreamStatsVersion=1`, `0x5550`, `0x5557` | launch `rlStreamStats=1` | Native `GET /stream/stats` for snapshots. |
| All monitors | `AllMonitorsVersion=1` | launch `rlCaptureAll=1` | Desktop streams only. |
| Pointer mode | `PointerModeVersion=1`, `0x5554` | launch `rlPointerMode=auto` | |
| Expiring access | native `session.access`, `0x5556` | launch `rlAccessNotice=1` | |
| Request Access | `RequestAccessVersion=1` | `/access/v1/request` | Approval: console or native `access.requests` with `host_control`. |
| Events, take turns, shared overrides, display map | native `host.events`, `session.take_turns`, `stream.shared_overrides`, `display.map` | — | Reservations §9.4. |

## 3. Architecture & Layering

Pure decisions in `rust/core/{crypto,config,media-policy,input-policy,session}/` and `client/protocol/policy/`; Windows calls in `rust/windows/{abi,graphics,display,io}/`; wiring in `rust/host/{stream,webrtc,web}/`; Nightjar engine in `client/protocol/client/`, desktop split across `desktop-{config,ui,media}` and `desktop/`. Every new Rust module opens with `//!`, every new Java/Kotlin file with `/**`; no raw `Config` reads in `rust/host/stream/src/stream(.rs|/**)` outside `stream/config.rs`; `cfg(unix)` intent annotated in desktop crates; loopback (`127.0.0.1`/`[::1]`) in every test and probe. Ported files name their source in the header (see §8). Paths are checked against `docs/code-map.md` and `client/docs/code-map.md` before coding, and the maps gain each new module in the change that adds it (`python tools/code_map.py check`).

### 3.1 Homes per item

| Item | Decides | Does (Windows / drivers) | Wires (host) | Nightjar |
| --- | --- | --- | --- | --- |
| GF(2^16) FEC | `media-policy/src/fec_gf16.rs`, `packet.rs`, `pyrowave.rs` | — | `video_send.rs`, `stream/slices.rs` | `client/protocol/core/src/fec_gf16.rs`, `client/protocol/client/src/fec_gf16.rs`, `fec.rs`, `video/queue.rs` |
| Hi-Res PCM, redundancy | `media-policy/src/audio_passthrough.rs`, `audio.rs` | `io/src/audio.rs` | `stream/audio.rs`, `audio_encoder.rs` | `client/protocol/core/src/audio_ext.rs`, `client/src/audio/` |
| SPAKE2, ChaCha20, AEAD audio | `crypto/src/spake2.rs`, `crypto/src/aead_media.rs`, `crypto/src/pairing.rs` | — | `nvhttp/access.rs` (new), `rtsp_server.rs` | `client/protocol/wire/src/spake2.rs`, `aead_media.rs`, `crypto.rs`; `client/src/http/pake.rs` (new) |
| Bitrate simulator | `media-policy/src/abr_sim/` over `adaptive_bitrate.rs`, `link_rate.rs`, `network_pacing.rs`, `congestion.rs` | — | — | — |
| Acked LTR, recovery anchors | `media-policy/src/ltr.rs` (`AckedRefs`), `media-policy/src/recovery_anchor.rs` (new) | `graphics/src/amf/intra_refresh.rs`, `nvenc/recovery_tuning.rs` | `stream/control/qos.rs`, `stream/video/run/` | `client/protocol/policy/src/reanchor_gate.rs`, `client/protocol/core/src/recovery_anchor.rs` |
| Direct driver encode | `media-policy/src/idd_encode_policy.rs` (new) | `rust/drivers/rubylight-vdisplay/` (encode backends), `rubylight-vdisplay-proto/src/encode.rs`, `display/src/wudfhost.rs`, `graphics/src/capture/idd_encode.rs` | `stream.rs` (`configure_encoder`), `stream/video/setup.rs` | — |
| Display immunity, DDC | `media-policy/src/display_disturbance.rs` (classifier + coordinator) | `display/src/display_events.rs` (actor), `display/src/ddc.rs` | `display_session/`, `stream/capture.rs`, `stream/video/run.rs` | `client/protocol/core/src/display_disturbance.rs`, notice in `desktop-media/src/stream/notices.rs`, Android `GameOverlays.java` |
| 24H2 WCG | `media-policy/src/display_caps.rs` | `display/src/display/advanced_color.rs` (new) | `display_session.rs` | — |
| EDID physical size | `media-policy/src/edid.rs` | `rubylight-vdisplay` (EDID hand-off) | `nvhttp/launch_steps.rs` | `client/protocol/policy/src/display_profile.rs` sends `rlDisplayMm` |
| AMF range probe | `media-policy/src/encoder_policy.rs` | `graphics/src/amf/range_probe.rs` | `state.rs` (start-up probe) | — |
| Instant Replay pause | `media-policy/src/nvidia_component.rs` neighbour `session/src/instant_replay.rs` (new, pure) | `io/src/nvidia_instant_replay.rs` | `stream/video/setup.rs`, `session_control.rs` | — |
| Vulkan HDR layer | `media-policy/src/hdr.rs` | `rust/drivers/rubylight-vkhdr-layer/` (own workspace) | `display_session.rs` (flag), setup installs | — |
| UMDF2 peripherals | `input-policy/src/virtual_hid.rs`, `steam_deck.rs`, `switch2.rs` | `rust/drivers/rubylight-vhid/`, `rubylight-vgamepad-proto/src/profiles/{steam_deck,switch2}.rs`, `io/src/input/virtual_hid.rs` | `controller_sessions.rs` | — |
| Pad audio | `media-policy/src/audio_dsp/pad_mix.rs` (new) | `io/src/pad_audio_endpoint.rs` | `stream/pad_audio.rs` | `client/protocol/core/src/pad_audio.rs`, `desktop-media/src/pad_audio/`, Android `binding/audio/` |
| Voice route | `session/src/voice_route.rs` (new, pure: which apps, which endpoint) | `io/src/voice_route.rs` | `stream/audio.rs` | — |
| Co-pilot | `input-policy/src/copilot.rs` (merge rule) | `io/src/input/gamepads.rs` | `stream/control/copilot.rs`, `multiclient.rs` | `client/protocol/client/src/control/copilot.rs` |
| Native decoders | `client/protocol/policy/src/video_codec.rs` | — | — | `desktop-media/src/native_decode/{d3d11va,vulkan,v4l2}.rs` |
| Present timing, glass clock | `client/protocol/policy/src/vsync.rs`, `video_pacing.rs` | — | `stream/control/glass_clock.rs` | `desktop-media/src/stream/present/glass_clock.rs`, `glass_clock/{vk,dxgi,metal}.rs` |
| HUD, statistics file | `client/protocol/policy/src/stream_stats.rs`, `media-policy/src/performance.rs` | — | `stream/stream_stats.rs` (0x5550) | `desktop-ui/src/ui/stream_hud.rs`, Android `GameOverlays.java`, `desktop/src/cli.rs` (`--stats-json`) |
| All monitors, match window | `media-policy/src/capture_policy.rs` | `graphics/src/capture/all_monitors.rs` (new) | `stream/capture.rs`, `stream/control/` (0x5532) | `desktop-media/src/stream/negotiate.rs`, `desktop/src/app/launch.rs` |
| Foldables | `client/protocol/policy/src/fold_layout.rs` | — | — | Android `ui/FoldLayout.java`, `ui/CompanionPanel.java` |
| Browser HDR, WebSocket | `session/src/webrtc/` | — | `webrtc/src/ws_transport.rs` (new) | `rust/web/src/play/` (WebGPU renderer) |
| Display map, perf recorder, controller view | `session/src/display_map.rs`, `media-policy/src/performance.rs` | `display/src/display_arrangement.rs` | `web/displays.rs`, `web/perf.rs`, `web/controllers.rs` | console `rust/web/src/components/{displays,diagnostics/performance,diagnostics/controllers}/` |
| Events, hooks, holds | `session/src/events.rs`, `session/src/hooks.rs` | `io/src/process.rs` (run as session user) | `stream/events.rs`, `stream/hooks.rs`, `web/events.rs` | `client/protocol/client/src/http/events.rs` |
| Request Access, expiring access | `session/src/access.rs`, `crypto/src/auth.rs` | — | `nvhttp/access.rs`, `native_api/access.rs`, `stream/control/access.rs` | `client/protocol/client/src/http/access.rs`, both apps' pairing screens |
| Take turns | `session/src/take_turns.rs` | `io/src/console_session.rs` | `native_api/take_turns.rs` | host page in both apps |
| Shared overrides | `session/src/device_overrides.rs` | — | `stream/config.rs`, `native_api/overrides.rs` | `client/protocol/client/src/http/native.rs` |
| Pointer mode, controller mouse, Hold-Select, CLI, shortcuts | `input-policy/src/pointer_mode.rs` | `io/src/input.rs` (cursor clip/visibility read) | `stream/control/pointer_mode.rs` | `client/protocol/policy/src/{controller_mouse,hold_select,shortcuts}.rs`, `protocol/cli/`, `desktop/src/cli.rs` |

### 3.2 Notes per area

**GF(2^16) FEC.** The codec is `reed-solomon-simd` (Leopard-RS, O(n log n), up to 65 535 shards per block, even shard length). The packetizer chooses per frame: GF(2^8) Cauchy (today, nanors-compatible) while the frame fits 255 shards in at most 4 blocks; GF(2^16) for larger frames on opted-in streams. The receive queue (`video/queue.rs`) reconstructs a GF(2^16) block once any `data` shards of it arrived. Encoder and decoder state are cached per session (no per-frame allocation). The PyroWave 8 Gbps cap and bits-per-pixel sizing live beside it in `pyrowave.rs`.

**SPAKE2.** `spake2` (Ed25519 group) with identities `A = SHA-256(client cert)`, `B = SHA-256(host cert)`; a wrong PIN yields a different key, and the confirmation MACs (HMAC-SHA256 over both messages and both fingerprints) disagree. The host stores the device as paired only after both MACs verify. The PIN is single-use and void after 5 failed attempts or 120 s. Existing Moonlight PIN pairing (`crypto/src/pairing.rs`) is untouched.

**ChaCha20 and AEAD audio.** `aead_media.rs` exposes one `MediaCipher` over AES-128-GCM and ChaCha20-Poly1305 with the existing 12-byte nonce layout; ChaCha keys come from HKDF (reservations §9.3). AEAD audio replaces AES-128-CBC only for streams that chose `x-rl-audio.aead:1`; a 64-entry sliding replay window drops duplicates and stale packets. Cipher choice is the client's (it knows whether it has AES hardware: `nightjar-policy` asks the platform), bounded by the host's `session_cipher` setting.

**Acked LTR and the recovery gate.** Host: `ltr::AckedRefs` tracks frames the client acknowledged (0x0350); after a loss, recovery references the newest acknowledged frame instead of forcing an IDR, decaying back to normal after 10 s without loss. Client: `reanchor_gate::ReanchorGate` holds the last good picture after a loss and lifts only on a real IDR, an honoured acknowledged-reference anchor, an intra-refresh wave's close after its start was seen since the loss, or a local recovery-point SEI; `AuAdmission` keeps access units that reference a lost picture off the decoder; a 500 ms freeze requests an IDR; a 2 s cooldown stops repeated jumps. Recovery anchors (0x5551) carry the frame index and kind for hosts that send them.

**Direct encoding in the virtual display driver.** The host creates an unnamed section and a ready event, verifies the target process image is `%SystemRoot%\System32\WUDFHost.exe` (`OpenProcess` with `PROCESS_DUP_HANDLE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE`, then `QueryFullProcessImageNameW`, no fallbacks), duplicates both handles into it and sends `IOCTL_SET_ENCODE` with codec, mode, bitrate, HDR metadata and an ordered backend list (AMF, NVENC). The driver answers which backend took, its capabilities and the applied bitrate, or a named failure. The host then reads access units from the section; the texture ring and host encoder are not created. Selection is at session start only: if the driver refuses, the session logs `idd direct encode: refused (<reason>)`, sets the session warning `idd_direct_encode`, and uses today's `idd-push` texture ring and host encoder. A failure mid-stream ends in the normal encoder recovery with the same warning, never a silent switch. AMF inside WUDFHost converts BGRA itself, so the AMF range probe (below) applies to it. NVENC in the driver is checked against `rust/windows/abi/include/nvEncodeAPI.h` and NVIDIA's samples only.

**Display disturbance immunity.** One display actor thread (`display_events.rs`) owns a hidden window for `WM_DEVICECHANGE` with `RegisterDeviceNotificationW(GUID_DEVINTERFACE_MONITOR)`, `DBT_DEVNODES_CHANGED` and `WM_DISPLAYCHANGE`, plus AMD's ADL display-change callback where present; it is the only reader of the CCD inventory on the hot path. A pure classifier (`display_disturbance.rs`) turns capture clocks, encoder telemetry and those events into `Idle`, `Stall` or `Disturbed`; a pure coordinator picks the next step of a ladder: hold the last picture → restart capture presentation → reset the encoder → re-create the virtual display → fail with a plain-English reason. The capture thread owns presentation restarts, the stream loop owns encoder resets. DDC/CI (`ddc.rs`) sends VESA MCCS VCP `0xD6` value `0x04` (DPMS off) to physical panels when the user opted in, never `0x05`, and restores `0x01` from the journal; monitors without DDC are skipped with one log line.

**24H2 wide colour.** On Windows 11 24H2 and later, read `DISPLAYCONFIG_DEVICE_INFO_GET_ADVANCED_COLOR_INFO_2` and set HDR and WCG separately (`DISPLAYCONFIG_DEVICE_INFO_SET_HDR_STATE`, `DISPLAYCONFIG_DEVICE_INFO_SET_WCG_STATE`, Windows SDK 10.0.26100 `wingdi.h`; verify the names and values there before use). Older builds keep today's `SET_ADVANCED_COLOR_STATE`. Applies only to Rubylight's virtual display unless the user chose otherwise; journaled.

**EDID physical size.** `rlDisplayMm` sets the base block's maximum image size (bytes `0x15`/`0x16`, cm) and the preferred detailed timing's image size (mm), so Windows' recommended scale follows the client's real screen. `DisplayScaleVersion`'s explicit scale still wins when sent.

**AMF range probe.** At host start, per render adapter and driver version: encode a half-black, half-white BGRA picture through AMF's own RGB-to-YUV conversion, decode it with Windows' H.264 decoder (Media Foundation), and read the luma levels. A GPU that writes studio range whatever it is told is streamed as studio range (VUI `video_full_range_flag = 0`), so every client shows it right. The result is cached in the host's state file and re-measured on a driver change. Paths that convert in Rubylight's own D3D12 compute are unaffected.

**Instant Replay pause.** Reads the NVIDIA App's `ShareSettings.json` (path confirmed on a real install, never guessed) for Instant Replay's state and the user's toggle hotkey, presses that hotkey once on the user's desktop through the existing user-session helper, and reads the file back; the file, not the keystroke, is the truth. `auto` pauses when a stream falls behind cadence while another NVENC session runs; `on` pauses at stream start; `off` never. Resumed at stream end and by the journal after a crash. Not claimed as run on NVIDIA hardware.

**Vulkan HDR layer.** An implicit layer `VK_LAYER_RUBYLIGHT_hdr_inject` (own Cargo workspace under `rust/drivers/`, like the drivers) adds `VK_COLOR_SPACE_HDR10_ST2084_EXT` and `VK_COLOR_SPACE_EXTENDED_SRGB_LINEAR_EXT` formats for surfaces on a Rubylight virtual display while that display runs HDR, and passes everything through otherwise. Setup installs it only when `vulkan_hdr_layer` is `auto` and removes it on uninstall; the host's per-stream flag lives in a named section the layer reads.

**UMDF2 peripherals without USB/IP.** Pads gain Steam Deck and Switch 2 profiles in `rubylight-vgamepad-proto` (descriptors and feature replies from `input-policy/src/steam_deck.rs` and `switch2.rs`, already credited), served by the existing signed `rubylight-vgamepad` driver; mouse (relative, absolute, high-resolution wheel) and precision touchpad move to a new UMDF2 HID minidriver `rust/drivers/rubylight-vhid`. `virtual_hid_backend = auto` uses these where installed and their self-test passes, otherwise the USB/IP path with a console notice that names the reason. USB/IP stays for real USB forwarding and as the fallback.

**DualSense pad audio.** At host start, one 4-channel 48 kHz render endpoint per pad slot is provisioned and stamped with the virtual pad's container id and a name games match as the pad's speaker (needs the Steam Streaming Speakers driver, which Steam installs; without it pad audio stays on the USB/IP composite path, with a notice). Per pad, a thread loopback-captures it, splits speaker and voice-coil pairs, gates silence, encodes 4-channel Opus CBR and sends 0x5553; capture death reopens with backoff and a monotonic sequence. Nightjar desktop plays the speaker pair and haptic pair to the physical DualSense over USB (4-channel output) or Bluetooth (the existing report path in `dualsense_bt_audio.rs`); Android uses `libmoonlight-core`'s DualSense USB audio.

**Voice route.** `voice_chat_exclusion` pins known voice apps (an editable list; Discord, TeamSpeak, Mumble by default) to another endpoint through `AudioPolicyConfig::SetPersistedDefaultAudioEndpoint`, run as the console user by the host binary (SYSTEM cannot write the per-user store). Undocumented API: opt-in, Windows build checked, every pin journaled with the previous value and restored.

**Co-pilot.** `copilot::merge` ORs buttons, takes the larger-magnitude stick per axis and the larger trigger, and mirrors rumble to both; the owner approves through the existing guest prompt; either side leaves with 0x5555.

**Native decoders.** `native_decode/` drives `ID3D11VideoDecoder` (Windows), Vulkan Video (`VK_KHR_video_decode_{h264,h265,av1}`) and V4L2 stateful/stateless (Linux ARM) directly, with the bitstream parsing they need (slice headers, picture parameters). FFmpeg stays as fallback; the choice is per device from a run-time probe, logged, and never switched for a whole vendor on one report. Any vendored parser keeps its own licence notice and gets its `NOTICE` entry when it lands.

**Present timing.** Vulkan: `VK_KHR_present_mode_fifo_latest_ready` where exposed (newest frame each vblank, no tearing), `VK_KHR_present_wait` + `VK_KHR_present_id` for on-glass stamps on a waiter thread, `VK_EXT_present_timing` when exposed (its stamp replaces the wake time; a present reported as never shown yields no sample). D3D11: `IDXGISwapChain::GetFrameStatistics` + `GetLastPresentCount` stamp the present that reached a vblank; replaced presents count as unshown; under tearing a sample is an estimate (`glass=est`). Metal: `MTLDrawable.presentedTime`.

**HUD and statistics.** `stream_stats.rs` keeps rolling p50/p95 windows (1 s, 10 s) for network jitter, reassembly, decode, present-to-glass and the host stages from 0x5550; the HUD shows them compactly; `--stats-json <path>` (desktop) and a developer setting (Android) write one JSON line per second.

**All monitors and match window.** All monitors composes every output of the desktop into one texture (Desktop Duplication per output or WGC per monitor) at the desktop's bounding box, capped at the encoder's maximum; refused with an app stream. Match window sends the window's client size through 0x5532 reconfigure, debounced 300 ms after the resize ends.

**Foldables.** `fold_layout.rs` takes Jetpack WindowManager's `FoldingFeature` (bounds, orientation, `isSeparating`, posture) and chooses: span with the hinge band masked (book, separating hinge), stream on the top half and the companion panel (keyboard, controls, statistics) on the bottom (tabletop), or full screen (flat, non-separating). Tested on the Galaxy Fold7.

**Browser play.** The `/play` and `/guest` renderers use WebGPU with an `rgba16float` canvas and `toneMapping: { mode: "extended" }` on HDR displays, WebGL2 SDR otherwise; when ICE fails within 8 s, media falls back to a WebSocket over the console's HTTPS port (`/play/ws`, `/guest/ws`) with a notice that latency is higher.

**Events and hooks.** `session/src/events.rs` is a process-wide broadcast with a bounded catch-up ring (1024 events): subscribers resume with `since = last seq`; a subscriber that fell off gets `dropped: true` and resyncs from REST. `emit` never blocks. Command hooks receive the event JSON on stdin and `RL_EVENT_*` variables, run as the signed-in user (WTS session user token for the SYSTEM host), and run elevated only when the administrator ran `butterpollo.exe hooks allow-elevated on` at the PC; neither the console nor any API can set that. `game.launching` waits for every hook with `hold: true` and every live hold (`POST /api/holds/{token}/release`), each to its own deadline (default 10 s, maximum 60 s); late, failed or refused holds are logged and the launch goes ahead (fail-open). `host.sleeping` fires before the host lets the PC sleep, with the remaining sessions.

**Request Access and device codes.** An unpaired device posts its certificate and name to `/access/v1/request`; the host shows the request in the console and to devices with `host_control`, with a six-digit device code = `HMAC-SHA256(key = request nonce, SHA-256(host cert) ‖ SHA-256(device cert)) mod 10^6` that both screens show; approval pairs the device with the chosen permissions and optional expiry. Requests expire after 5 minutes; at most 4 wait at once; a device that was denied waits 60 s before asking again.

**Expiring access.** `access.rs` keeps each device's expiry; a watcher sends 0x5556 warnings at T−5 min and T−1 min, ends the session at expiry with a plain message, and re-reads grants on every pairing change (a revoke ends the session within 1 s).

**Take turns.** `take_turns.rs` decides from what Windows reports (sessions, their users, which owns the console): play here, switch the console to this account (the SYSTEM host connects that user's disconnected session to the console, as Windows' Switch user does), or tell the player to sign in at the PC once. One account at a time; no Remote Desktop, no Windows Server.

**Shared overrides.** A game's stream overrides can be saved as *shared* for a device group (the devices of one person, as the console groups them); the cascade becomes app+device → app shared → app → device → host, read only through `stream/config.rs`.

**Pointer mode and controller mouse.** The host reads the foreground window's cursor state (`GetCursorInfo` visibility, `GetClipCursor`) on the input thread at 10 Hz and sends 0x5554 on change; Nightjar switches between captured relative and absolute mouse unless the user pinned a mode. `controller_mouse.rs`: off; touchpad (the pad stays a pad, its touchpads move the pointer); full (sticks move and scroll, A/RT left button, B/LT right button, outputs as levels so two sources never double-press, buttons held on entry ignored until released). `hold_select.rs`: holding Select 0.6 s opens the Control Center, 1.5 s toggles the controller mouse, 3 s disconnects after a filling ring, with the glyph of the connected controller.

## 4. State Machines, Reconnect Matrix & Crash-Restore Journal

### 4.1 Direct driver encode

```text
[configure_encoder] ─ idd_direct_encode = off ─▶ [Texture ring + host encoder] (today)
        │ auto & virtual display & driver reports encode caps
        ▼
 [Verify WUDFHost image] ─ fail ─▶ warning idd_direct_encode(wudfhost_unverified) ─▶ [Texture ring]
        ▼
 [IOCTL_SET_ENCODE] ─ named failure ─▶ warning idd_direct_encode(<reason>) ─▶ [Texture ring]
        ▼ backend + caps
 [Direct AUs] ─ driver restart / device loss ─▶ [Encoder recovery] ─▶ re-run selection once,
                                                  same warning if it falls back
```

### 4.2 Display disturbance ladder

```text
[Streaming] ─ gap with activity evidence or display event ─▶ [Disturbed: hold last picture, 0x5552 disturbed]
  ▶ restart capture presentation (≤ 1 s) ─ frame ─▶ [Recovered: 0x5552 recovered]
  ▶ reset encoder (≤ 2 s)                 ─ frame ─▶ [Recovered]
  ▶ re-create virtual display (≤ 6 s)     ─ frame ─▶ [Recovered]
  ▶ [Failed: 0x5552 failed + plain reason; stream ends as today]
A gap with no activity evidence is Idle (no step taken).
```

### 4.3 Acked references and recovery gate

Host: `Normal` → (loss report) → `Acking` (header ack bit on, `AckedRefs` fills) → (further loss) recovery from the newest acknowledged frame, else IDR → (10 s clean) `Normal`. Client: `Showing` → (gap) `Holding` (last good picture, `AuAdmission` filters) → (IDR | anchor | wave close after wave start | local recovery SEI) `Showing`; `Holding` for 500 ms → IDR request; lifts within 2 s of the previous one are deferred.

### 4.4 Access

`Pending request` → (approve) `Paired{expiry}` / (deny | 5 min) `Gone`; `Paired{expiry}` → (T−5, T−1) warnings → (T) `Expired`: session ends, device stays listed as expired until re-approved or removed.

### 4.5 Take turns

`Here` (this account owns the console) → play. `Disconnected session exists` → switch console to it → `Here`. `No session` → "Sign in to <account> on the PC once" → poll. Switching while another account streams is refused with that account's name.

### 4.6 Launch holds

`game.launching` emitted → wait for all holds in parallel, each to its deadline → launch (always; fail-open) → `game.started`.

### 4.7 Instant Replay

`Untouched` → (policy says pause) press hotkey once, read file → `Paused by Rubylight` (journaled) → (stream end | crash restart) press once, read file → `Untouched`. If the file shows the user changed it meanwhile, Rubylight does not press again.

### 4.8 Pad audio endpoint

Provisioned once at host start (persistent devnodes, removed on uninstall). Per stream: `Idle` → (pad connected, `rlPadAudio=1`) `Capturing` → (capture lost) backoff 0.5/1/2/4 s → `Capturing`; sequence stays monotonic.

### 4.9 Audio redundancy

`Off` → (loss seen in the last 2 s) `On` (each packet also carries the previous frame) → (10 s without loss) `Off`. Zero overhead on a clean link.

### 4.10 Reconnect matrix

| Case | Must hold |
| --- | --- |
| Resume on the same device | Opt-ins are renegotiated from the new ANNOUNCE/launch, never assumed; direct-encode selection and FEC scheme are chosen again; pad audio endpoints are reused. |
| Second device joins (guest, co-pilot) | Its own cipher and FEC choice; co-pilot merge starts only after owner approval; leaving restores the owner's sole control within one input frame. |
| Roam (network change) | Statistics windows reset; audio redundancy restarts `Off` and re-arms on loss; ChaCha/AES keys are the session's, unchanged. |
| Host restart mid-stream | Journal replays: DDC panels on, WCG/HDR states back, voice routes back, Instant Replay resumed, take-turns console restored if that session still exists. |
| Driver restart / TDR | Direct encode falls into encoder recovery (§4.1); display ladder (§4.2) owns the rest. |
| Display disturbed during resume | The ladder runs before the first frame; the client's connecting screen stays up, not a black stream. |
| Access expires mid-stream | Warnings, then a clean end with "Your access to this PC has ended." |
| Console switched by take turns while streaming | Refused; the other player is named. |

Lock order: `paired` (read) → `config` (read) → session state; the event bus and hooks never hold any of them while emitting or running; the display actor never takes session locks (it posts messages).

### 4.11 Crash-restore journal (`RecoveryJournalV2`)

| Mutation | Journaled before | Restored on every exit, crash included |
| --- | --- | --- |
| DDC panel power (VCP `0xD6`) | each panel's previous value | `0x01` (on) per panel that answered |
| HDR / WCG state of a display | previous states per target | previous states |
| Per-app voice routes | previous persisted endpoint per app id | previous endpoint (or cleared) |
| Instant Replay pause | "paused by Rubylight" + file snapshot | one press, verified by the file |
| Take-turns console switch | session that owned the console | reconnect it if it still exists |
| Display map arrangement | existing display journal | existing restore |
| Vulkan HDR layer flag | per-stream flag in a named section | cleared (layer passes through) |

## 5. Settings & Craft

Host settings go in `rust/core/config/settings.toml` (then `python tools/generated_docs.py`), with English copy that says what the user gets, what it costs and when to change it, and translations in every `rust/assets/locale/` file (`tools/i18n.py`).

| Key | Values (default first) | Override | Notes |
| --- | --- | --- | --- |
| `video_fec_gf16` | `auto`, `off` | app, device | `auto`: GF(2^16) only for opted-in clients and frames past 255 shards / 4 blocks. |
| `session_cipher` | `auto`, `aes`, `chacha20` | device | Bounds the client's choice; `aes` refuses ChaCha with a reason. |
| `pairing_pake` | `true`, `false` | — | Offers certificate-bound PIN pairing beside the classic one. |
| `acked_references` | `off`, `auto` | app, device | Flips to `auto` only after M1 (§6.3). |
| `idd_direct_encode` | `off`, `auto` | app, device | Flips only after M2. |
| `display_immunity` | `true`, `false` | — | Passive listener and hold; no work on the default path. |
| `ddc_power_off` | `false`, `true` | device | Physical panels only. |
| `virtual_display_wcg` | `auto`, `off` | device | 24H2+ split HDR/WCG on the virtual display. |
| `nvidia_instant_replay_pause` | `auto`, `on`, `off` | — | |
| `vulkan_hdr_layer` | `auto`, `off` | — | Install-time; restart of the game needed. |
| `virtual_hid_backend` | `auto`, `umdf`, `usbip` | — | `auto` falls back with a notice. |
| `pad_audio` | `true`, `false` | device | |
| `voice_chat_exclusion` | `false`, `true` | — | Plus `voice_chat_apps` (list). |
| `audio_redundancy` | `auto`, `off` | device | Loss-gated. |
| `copilot` | `true`, `false` | — | Owner approval always. |
| `access_default_expiry` | `never`, `1h`, `1d`, `7d` | — | For approved requests. |
| `take_turns` | `false`, `true` | — | |
| `pointer_mode_hints` | `true`, `false` | app | |
| `hooks` | list | — | Secret-like: never shown again after saving; `hooks_elevated_allowed` is CLI-only and absent from the console and APIs. |

Nightjar settings go in `client/protocol/policy/settings.toml` (then `python client/scripts/generate-settings.py`), with rows in both apps and strings in every language.

| Key | Values (default first) | Apps | Notes |
| --- | --- | --- | --- |
| `decoder_backend` | `ffmpeg`, `auto`, `native` | desktop | Default flips to `auto` only after M4 on two devices per platform. |
| `present_mode` | `auto`, `latest_ready`, `fifo`, `mailbox` | desktop | `auto` takes `latest_ready` where exposed after M4. |
| `stats_overlay` | `off`, `compact`, `full` | both | |
| `desktop_monitors` | `primary`, `all` | desktop | |
| `match_window` | `false`, `true` | desktop | |
| `fold_layout` | `auto`, `span`, `companion`, `off` | Android | |
| `controller_mouse` | `off`, `touchpad`, `full` | both | |
| `hold_select` | `true`, `false` | both | |
| `pointer_mode` | `auto`, `relative`, `absolute` | both | |
| `linux_pro_audio` | `auto`, `off` | desktop (Linux) | PipeWire pro-audio profile for multichannel and Hi-Res PCM. |
| `cipher` | `auto` | both | Hidden; diagnostics only. |

Craft: safe measured defaults over extra settings; zero stream-time blur; dynamic glyphs; every refusal and fallback names its reason in the console, the host log, and (where the user sees it) the client; nothing adds latency to the default path.

## 6. Disjoint Slices & Verification Plan

### 6.1 Wave 1 (in flight, 2026-11-29)

| Slice | Owner | Exclusive files |
| --- | --- | --- |
| Credits, reservations, this design | spec-notices | `NOTICE`, `rust/THIRD_PARTY.md`, `third-party/licenses/punktfunk-LICENSE-{MIT,APACHE}.txt`, `docs/designs/00-protocol-reservations.md`, `docs/designs/30-r71-parity.md` |
| GF(2^16) FEC, PyroWave cap, Hi-Res PCM, audio redundancy | fec-gf16 | `client/protocol/core/src/fec_gf16.rs`, `client/protocol/client/src/fec_gf16.rs`, `rust/core/media-policy/src/fec_gf16.rs`, `packet.rs`, `pyrowave.rs`, `audio_passthrough.rs`, `client/protocol/client/src/fec.rs`, `client/protocol/core/src/audio_ext.rs` |
| SPAKE2, ChaCha20, AEAD audio | crypto-spake2 | `rust/core/crypto/src/{spake2,aead_media}.rs`, `client/protocol/wire/src/{spake2,aead_media}.rs` |
| Bitrate simulator, recovery gate, acked references | abr-sim | `rust/core/media-policy/src/abr_sim/`, `client/protocol/policy/src/reanchor_gate.rs`, `rust/core/media-policy/src/ltr.rs`, `rust/host/stream/src/stream/control/qos.rs`, `client/protocol/core/src/ids.rs` (0x0350 entry only) |

Wave 1 lands policy and codecs; the wire opt-ins (serverinfo, DESCRIBE, ANNOUNCE, launch parameters, capability features) and both apps' UI land in the Wave 2 integration step with `extension_tests.rs` cases.

### 6.2 Waves 2–5 slices (each row disjoint from the others in its wave)

| Wave | Slice | Files |
| --- | --- | --- |
| 2 | Wire integration of Wave 1 | `rust/core/media-policy/src/extensions.rs`, `rust/host/stream/src/extensions.rs`, `rust/host/stream/src/rtsp_server.rs`, `client/protocol/policy/src/http/capabilities*`, `HostCapabilities.java`, fixtures, `extension_tests.rs` |
| 2 | Direct driver encode | `rust/drivers/rubylight-vdisplay/`, `rust/drivers/rubylight-vdisplay-proto/src/encode.rs`, `rust/windows/display/src/wudfhost.rs`, `rust/windows/graphics/src/capture/idd_encode.rs`, `rust/core/media-policy/src/idd_encode_policy.rs` |
| 2 | Display immunity + DDC + 24H2 WCG | `rust/windows/display/src/{display_events,ddc}.rs`, `rust/windows/display/src/display/advanced_color.rs`, `rust/core/media-policy/src/display_disturbance.rs`, `client/protocol/core/src/display_disturbance.rs` |
| 2 | EDID size, AMF range, Instant Replay, Vulkan layer | `rust/core/media-policy/src/edid.rs`, `rust/windows/graphics/src/amf/range_probe.rs`, `rust/windows/io/src/nvidia_instant_replay.rs`, `rust/core/session/src/instant_replay.rs`, `rust/drivers/rubylight-vkhdr-layer/` |
| 3 | UMDF2 peripherals | `rust/drivers/rubylight-vhid/`, `rust/drivers/rubylight-vgamepad-proto/src/profiles/{steam_deck,switch2}.rs`, `rust/windows/io/src/input/virtual_hid.rs` |
| 3 | Pad audio | `rust/windows/io/src/pad_audio_endpoint.rs`, `rust/host/stream/src/stream/pad_audio.rs`, `rust/core/media-policy/src/audio_dsp/pad_mix.rs`, `client/protocol/core/src/pad_audio.rs`, `client/protocol/desktop-media/src/pad_audio/` |
| 3 | Voice route, Linux pro audio | `rust/windows/io/src/voice_route.rs`, `rust/core/session/src/voice_route.rs`, `client/protocol/desktop-media/src/stream/pipewire_pro.rs` |
| 3 | Co-pilot | `rust/core/input-policy/src/copilot.rs`, `rust/host/stream/src/stream/control/copilot.rs`, `client/protocol/core/src/copilot.rs`, `client/protocol/client/src/control/copilot.rs` |
| 4 | Native decoders | `client/protocol/desktop-media/src/native_decode/` |
| 4 | Present timing, glass clock, statistics | `client/protocol/desktop-media/src/stream/present/glass_clock*`, `client/protocol/policy/src/stream_stats.rs`, `client/protocol/core/src/{stream_stats,glass_clock}.rs`, `rust/host/stream/src/stream/stream_stats.rs` |
| 4 | All monitors, match window | `rust/windows/graphics/src/capture/all_monitors.rs`, `rust/core/media-policy/src/capture_policy.rs`, `client/protocol/desktop/src/app/launch.rs` |
| 4 | Foldables | `client/protocol/policy/src/fold_layout.rs`, Android `ui/FoldLayout.java`, `ui/CompanionPanel.java` |
| 4 | Browser HDR + WebSocket | `rust/web/src/play/`, `rust/web/src/guest/`, `rust/host/webrtc/src/ws_transport.rs` |
| 5 | Events, hooks, holds | `rust/core/session/src/{events,hooks}.rs`, `rust/host/stream/src/{events,hooks}.rs`, `rust/host/web/src/web/events.rs`, `docs/webhooks.md` |
| 5 | Access (request, device code, expiry) | `rust/core/session/src/access.rs`, `rust/host/stream/src/nvhttp/access.rs`, `rust/host/web/src/native_api/access.rs`, `client/protocol/client/src/http/access.rs` |
| 5 | Take turns, shared overrides | `rust/core/session/src/take_turns.rs`, `rust/windows/io/src/console_session.rs`, `rust/core/session/src/device_overrides.rs`, `rust/host/web/src/native_api/{take_turns,overrides}.rs` |
| 5 | Console pages | `rust/web/src/components/{displays,diagnostics}/`, `rust/host/web/src/web/{displays,perf,controllers}.rs` |
| 5 | Pointer mode, controller mouse, Hold-Select, CLI, shortcuts | `rust/core/input-policy/src/pointer_mode.rs`, `client/protocol/policy/src/{controller_mouse,hold_select,shortcuts}.rs`, `client/protocol/cli/`, `client/protocol/desktop/src/cli.rs` |

### 6.3 Verification

**Unit (no GPU, any OS):** `python tools/dev.py cargo -- test -p butterpollo-media-policy --locked fec_gf16 abr_sim ltr display_disturbance edid` · `-p butterpollo-crypto spake2 aead_media` · `-p butterpollo-session events hooks access take_turns` · `-p butterpollo-input-policy copilot pointer_mode` · `python tools/dev.py cargo --client -- test -p nightjar-policy reanchor_gate stream_stats controller_mouse hold_select fold_layout` · `-p rubylight-wire spake2 aead_media` · `-p rubylight-protocol ids`. Cross-check vectors: host and client SPAKE2/AEAD produce identical bytes; GF(2^16) round-trips past 255 shards and rejects odd shard lengths; GF(2^8) parity stays byte-identical to the nanors vectors; the bitrate simulator matches its checked-in baseline TSV bit for bit.

**Interop:** `python tools/dev.py cargo -- test -p rubylight-interop --locked` gains GF(2^16) loss repair, ChaCha20 stream, AEAD audio replay rejection, 0x5550–0x5557 round trips. `tests/host/tests/reconnect_tests/extension_tests.rs`: stock bytes unchanged per item; resume, guest and roam rows of §4.10.

**Console:** `node --test "*.test.mjs"` for the display map, performance recorder, controller view and hooks pages; screenshots through the `visual-ux-review` skill (themes, German/CJK stress).

**Visual (Nightjar):** HUD, display notice, foldable layouts, Hold-Select ring and controller-mouse badge through `visual-ux-review` on phone, handheld, TV and desktop renders.

**Hardware (isolated test host, `isolated-e2e` skill; exit code 3 is an AMD encoder hang: investigate, never retry):**

| Gate | What | Devices | Passes when |
| --- | --- | --- | --- |
| M1 acked references | `e2e.py` with `BUTTERPOLLO_TEST_SEND_LOSS` 1/3/5 %, ABBA, 90 s per arm | RX 7900 XT, Radeon 780M | IDR count and freeze time drop beyond noise; `present_to_sent` p99 within +0.2 ms. |
| M2 direct driver encode | timing record ABBA vs texture ring at 1080p60 and 4K60 HEVC | RX 7900 XT, 780M | host_total p99 lower beyond noise and no new stalls in 30 min soak. NVIDIA: header and sample check only. |
| M3 display immunity | `crash_restore_soak.py` plus scripted monitor power cycles, dock unplug, driver restart | RX 7900 XT desktop | stream survives each with a notice; panels and scales restored after a killed host. |
| M4 decoders, present | `--stats-json` decode and present-to-glass p50/p95, native vs FFmpeg | NUC (Linux), this PC, laptop; Fold7, Retroid Pocket 6, TCL TV for Android rows | native at least as good on two devices per platform, no new decoder errors. |
| M5 GF(2^16) | 4K120 / PyroWave high-rate with 2 % loss, receiver CPU | wired LAN, NUC and this PC | fewer unrecoverable frames, decode CPU within +5 %. |
| M6 peripherals and pad audio | Steam sees Deck and Switch pads; DualSense speaker and haptics reach a real controller | this PC, laptop | each device recognised by Steam and games without USB/IP. |

Performance claims quote only these runs. NVIDIA paths are never claimed as run on hardware.

## 7. Risks

1. **WUDFHost encode environment.** The driver host runs under a restricted account; loading the AMF runtime and NVIDIA's encoder there may fail on some driver versions. The probe at selection answers per GPU and driver; the fallback is today's path, announced.
2. **Undocumented Windows APIs** (per-app audio routes, 24H2 colour states): build-checked, journaled, opt-in where they write user state.
3. **Steam Streaming Speakers dependency** for pad audio: absent without Steam; the USB/IP composite path stays.
4. **Vulkan layer reach.** An implicit layer loads into every Vulkan process; it must pass through untouched outside an HDR virtual-display stream. A crash there would hit unrelated apps: fuzz its format enumeration and keep it minimal.
5. **GF(2^16) receiver cost** on weak clients: offered only to opted-in clients, used only past 255 shards; M5 measures CPU.
6. **Native decoders** carry bitstream parsing risk: property tests on the parsers (`client/protocol/core/src/fuzz.rs` style), FFmpeg fallback, per-device probe.
7. **Elevated hooks** are a privilege boundary: CLI-only opt-in, session-user tokens, no console or API path to enable, every elevated run logged.
8. **Take turns** touches Windows sessions: refuse on Windows Server and while another account streams; never kill a session.
9. **Display immunity false positives** could hold a picture during a real end: the ladder is bounded (≤ 9 s total) and ends with a named failure.

## 8. Provenance & Licensing

Parts of this work are ported or adapted from MIT-licensed upstream code; they are credited file by file in [`NOTICE`](../../NOTICE) and [`rust/THIRD_PARTY.md`](../../rust/THIRD_PARTY.md), with the licence texts in `third-party/licenses/`, and each ported file names its source in its header comment, as [`AGENTS.md`](../../AGENTS.md) requires. Credits never appear in UI text or release notes. Dependencies are recorded in `rust-dependencies.json` and `Cargo.lock`. An implementer who adds a ported file not yet listed in `NOTICE` adds its entry in the same change.
