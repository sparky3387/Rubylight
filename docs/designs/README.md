# Design Specifications (`docs/designs/`)

Internal engineering design specifications for Rubylight and Nightjar 7.x and 8.0 features.

> **Source-of-truth note for contributors and AI agents:** Documents here are point-in-time planning and architecture records (many were written before implementation and include rebase notes against `v6.4.1`). For current wire contracts, module paths, and live behaviour, always consult the living docs first:
> - [Host code map](../code-map.md) and [Nightjar code map](../../client/docs/code-map.md)
> - [Control messages](../control-messages.md), [Native API v1](../native-api.md), and [HTTP API](../api.md)
> - [Host configuration](../configuration.md) and [Nightjar settings](../../client/docs/settings.md)

## Index

| Spec | Topic | Status |
| --- | --- | --- |
| [00-protocol-reservations.md](00-protocol-reservations.md) | Protocol ID, capability & Native API reservation table | Active reference |
| [01-ui-rubylight-studio.md](01-ui-rubylight-studio.md) | Rubylight 7.0 Studio Console ground-up redesign | Shipped (7.0+) |
| [02-ui-nightjar-glass.md](02-ui-nightjar-glass.md) | Nightjar 7.0 glass & console-quality UI redesign | Shipped (7.0+) |
| [03-launch-curtain.md](03-launch-curtain.md) | Launch Curtain & smart focus (`0x5548`) | Shipped (7.0+) |
| [04-frame-warp-2.md](04-frame-warp-2.md) | Frame Warp 2.0 (`0x5549`) | Shipped (7.0+) |
| [05-stream-dvr.md](05-stream-dvr.md) | Host-side Stream DVR & instant replay (`0x554A`) | Shipped (7.0+) |
| [06-hdr-sdr-tonemap.md](06-hdr-sdr-tonemap.md) | Real-time HDR-to-SDR tone mapping | Shipped (7.0+) |
| [07-hw-verify.md](07-hw-verify.md) | Serialized hardware verification & measurement plan | Reference / process |
| [08-quick-suspend.md](08-quick-suspend.md) | Quick Suspend & Resume (`0x554B`) | Shipped (7.0+, explicit mode) |
| [09-host-hub-sync.md](09-host-hub-sync.md) | Host Hub Sync (`hub.sync`) | Shipped (7.0+) |
| [10-couch-party-audio.md](10-couch-party-audio.md) | Couch Party Audio routing & spatial mix (`0x554C`) | Shipped (7.0+) |
| [11-stream-doctor.md](11-stream-doctor.md) | Stream Doctor 2.0 & upscaler guidance (`stream.doctor_v2`) | Shipped (7.0+, see §9 As built) |
| [12-phone-safe-area.md](12-phone-safe-area.md) | Phone Safe Area, landscape flip & centering (#152, #190) | Shipped (7.0+) |
| [13-client-input-deck.md](13-client-input-deck.md) | Controller Editor & Client Input Deck (`0x554D`) | Shipped (7.0+) |
| [14-coherence-workstation.md](14-coherence-workstation.md) | Coherence Workstation multi-window streaming (`0x554E`) | Historical design, see 32 |
| [15-away-wake-relay.md](15-away-wake-relay.md) | Away Wake Relay over Traverse (`wake.relay`) | Shipped (7.0+) |
| [16-ui-final-polish.md](16-ui-final-polish.md) | Wave 4 Console-Quality final polish pass | Shipped (7.0+) |
| [17-ux-craft-and-resilience.md](17-ux-craft-and-resilience.md) | UX craft, cold-start, installer, errors & crash-restore soak | Historical / partially shipped |
| [18-showcase-demos-and-videos.md](18-showcase-demos-and-videos.md) | Offline showcase demos, tours & videos | Historical / process |
| [19-websites-10-of-10.md](19-websites-10-of-10.md) | Rubylight & Nightjar websites 7.0 visual redesign | Historical / shipped |
| [20-readmes-and-docs-10-of-10.md](20-readmes-and-docs-10-of-10.md) | READMEs & documentation 7.0 launch overhaul | Historical / shipped |
| [21-desktop-perf-and-nvenc.md](21-desktop-perf-and-nvenc.md) | Desktop performance & host NVENC low-latency overhaul | Shipped (7.0+) |
| [22-vibepollo-parity-core.md](22-vibepollo-parity-core.md) | Vibepollo protocol & telemetry parity core | Shipped (7.0+) |
| [23-vibepollo-dolby-rtsp.md](23-vibepollo-dolby-rtsp.md) | Vibepollo Dolby audio RTSP negotiation & receive parity | Shipped (7.0+) |
| [24-usb-forwarding-convenience.md](24-usb-forwarding-convenience.md) | Desktop USB forwarding convenience (`usbipd-win` / arbitration) | Shipped (7.0+) |
| [25-ps-speaker-pcm-and-bt.md](25-ps-speaker-pcm-and-bt.md) | PlayStation controller speaker BT DualSense & interop | Shipped (7.0+) |
| [26-steam-controller-2026.md](26-steam-controller-2026.md) | Physical Steam Controller (2026) direct HID driver | Shipped (7.0+) |
| [27-security-and-privacy-hardening.md](27-security-and-privacy-hardening.md) | Host network/WebRTC/API hardening & support-bundle redaction | Shipped (7.0+) |
| [28-host-capture-gpu-and-power.md](28-host-capture-gpu-and-power.md) | Multi-GPU routing, `idd-push` LUID coherence & locked-PC launch | Shipped (7.0+) |
| [29-android-pacing-and-transport.md](29-android-pacing-and-transport.md) | High-refresh burst pacing, Android MediaCodec & WebRTC resilience | Shipped (7.0+) |
| [30-automatic-mouse-mode.md](30-automatic-mouse-mode.md) | Automatic mouse mode | Design / review |
| [30-native-desktop-decoders.md](30-native-desktop-decoders.md) | Native FFmpeg-free desktop decoders (Vulkan/D3D12/VA-API/V4L2/VT) | Shipped (7.x, setting-gated) |
| [30-r71-parity.md](30-r71-parity.md) | Rubylight 7.1 parity (Waves 1–5) | In progress / design |
| [31-vdd-in-driver-encode-and-throughput.md](31-vdd-in-driver-encode-and-throughput.md) | In-driver virtual display encoding & host encoder throughput | Design / roadmap |
| [32-workstation-mode.md](32-workstation-mode.md) | Workstation Mode for Rubylight and Nightjar 8.0 | Windows feasibility checks in progress |
| [34-android-passthrough-format.md](34-android-passthrough-format.md) | Android passthrough format selection and Opus fallback | Implemented, awaiting device verification |
| [35-touch-preset-transfer.md](35-touch-preset-transfer.md) | Move saved Android touch presets by file or paired PC | Implemented, awaiting device verification |
| [36-touch-gyro.md](36-touch-gyro.md) | Android gyro aiming for Look touch zones | Implemented, awaiting device verification |
