# Rubylight developer guide

[Documentation](../docs/README.md) · [Build guide](../docs/building.md) · [Architecture](../docs/architecture.md) · [API](../docs/api.md) · [Release notes](RELEASE_NOTES.md)

The Windows host, protocol implementation, native helpers, service and setup are written in Rust. The browser console is Svelte. The Rust executables do not link the previous C++ host; codec libraries, GPU SDKs and Windows drivers are external dependencies.

The workspace version is **8.0.1**. This guide covers development and isolated validation. For what Rubylight does, see [Features](../docs/features.md); for measurements, [PERFORMANCE.md](PERFORMANCE.md).

## Start streaming

Use [Getting started](../docs/getting-started.md) for installation, migration, pairing and client selection. [Configuration](../docs/configuration.md) covers capture, HDR, virtual displays, RTSS and updates; [Troubleshooting](../docs/troubleshooting.md) covers symptoms and support reports.

## Build

The Cargo workspace is at the repository root. Build from a Windows x64 checkout with the pinned toolchain in [rust-toolchain.toml](../rust-toolchain.toml); the [build guide](../docs/building.md) lists the prerequisites, toolchains and SDK environment. In a Visual Studio x64 developer PowerShell, which the display driver build needs:

```powershell
.\rust\build.ps1 -FetchDependencies -Package
```

An existing PyroWave SDK can be supplied with `-PyrowaveRoot`.

The [build script](build.ps1) checks formatting, tests and lints, then builds and packages the runtime, helpers, performance probes, console, notices and SHA-256 manifest. PyroWave uses a pinned SDK identity and matching patches. CMake builds the external PyroWave SDK; Cargo builds the host. [rust-windows.yml](../.github/workflows/rust-windows.yml) defines the Windows CI path.

Use release builds for stream-performance work. The [build guide](../docs/building.md) documents dependencies, output paths and packaging options.

## Run and migration

Run a packaged host against an explicitly selected development profile:

```powershell
.\butterpollo.exe --config-dir C:\tests\butterpollo-profile --port 48123 --bind 127.0.0.1
```

This isolated base port uses web 48124, HTTPS 48118 and RTSP 48144. Standard Moonlight UDP offsets remain compatible. Initial administrator setup requires a local connection.

| Mode | Default profile | Service |
| --- | --- | --- |
| Portable / direct host | Existing `config` folder beside the executable (2.2.6 or later); otherwise `%LOCALAPPDATA%\ButterpolloRust\config` | Optional |
| Installed package | `%PROGRAMDATA%\Butterpollo\config` | `ApolloService` for migration compatibility; `RubylightService` when setup installed alongside another host, recorded in `HKLM\SOFTWARE\Rubylight\ServiceName` |

Without arguments, the host listens on all IPv4 interfaces with the console at `https://localhost:47990`. `address_family=both` enables dual-stack listeners; `bind_address` or `--bind` selects an interface. Running or building the host does not install a service. [service.ps1](service.ps1) manages a portable service installation and refuses to alter one belonging to another executable.

Import into an empty destination without starting a host:

```powershell
.\butterpollo.exe --config-dir C:\tests\new-profile --import-config C:\path\to\old\config
```

Import copies identity, settings, state, app IDs, permissions, certificates and covers into owned paths. Unknown fields survive. Game paths and preparation commands keep their existing meaning. Missing configured identity files, links/junctions or excessive profile sizes abort the import before the new profile is committed. The launcher refuses to overwrite a nonempty profile. State writes are atomic.

Keep development profiles and ports distinct from the installed service. See [multiple instances](../docs/configuration.md#multiple-instances) for profile precedence, copied packages and multiseat launch requirements. Tests under `rust/tests` use isolated profiles and stop their own processes.

## Implementation

The [architecture guide's component table](../docs/architecture.md#components) lists the crates: the split core crates `butterpollo-{crypto,config,media-policy,input-policy,session}` ([core](core)), the split Windows crates `butterpollo-win-{abi,pnp,graphics,display,io}` ([windows](windows)), the host runtime crates `butterpollo-{stream,webrtc,web}` and binary `butterpollo` ([host](host)), [setup](setup), [vulkan-layer](vulkan-layer), [probes](probes), the [native API types](../client/protocol/native-api), and the display and virtual gamepad driver protocols ([rubylight-vdisplay-proto](drivers/rubylight-vdisplay-proto), [rubylight-vgamepad-proto](drivers/rubylight-vgamepad-proto)). The WDK drivers ([drivers/rubylight-vdisplay](drivers/rubylight-vdisplay), [drivers/rubylight-vgamepad](drivers/rubylight-vgamepad)) build outside the workspace with the MSVC toolchain, as does the NVIDIA component's NGX adapter ([truehdr-runtime](truehdr-runtime)), which only `build.ps1 -Nvidia` builds.

The Windows service, [service](service), is a workspace of its own with its own version, so `butterpollo-service.exe` stays the same file across releases while that version is unchanged ([the rule](release/README.md#the-service-executable)). It starts and supervises the host, rolls back interrupted updates and runs the rest as `butterpollo.exe` tasks.

The [Svelte console](web) is packaged with the host alongside the standalone `/work/` browser bundle for [Workstation Mode](../docs/workstation-mode.md); server-rendered pages remain a fallback. The [architecture guide](../docs/architecture.md) explains compute queues, producer/output fences, service-mode WGC, HDR and PyroWave.

Useful implementation entry points:

- [compute.rs](windows/graphics/src/compute.rs): capture copies and RGB-to-YUV conversion on D3D12 compute queues, handed to the encoder.
- [amf.rs](windows/graphics/src/amf.rs), [nvenc.rs](windows/graphics/src/nvenc.rs) and [qsv.rs](windows/graphics/src/qsv.rs): the AMD AMF, NVIDIA NVENC and Intel Quick Sync encoders.
- [compute_frame_warp.rs](windows/graphics/src/compute_frame_warp.rs) and [core/media-policy/src/frame_warp](core/media-policy/src/frame_warp): Frame Warp's GPU passes and its per-game model ([Frame Warp](../docs/frame-warp.md)).
- [Windows crates](windows): ABI ([abi](windows/abi)), PnP ([pnp](windows/pnp)), capture/encoders ([graphics](windows/graphics)), virtual displays/recovery ([display](windows/display)) and audio/input/net ([io](windows/io)).
- [Host crates](host): thin binary entry ([host/src](host/src)), streaming/session orchestration and Workstation startup/runtime ([host/stream/src](host/stream/src), [workstation/services/startup.rs](host/stream/src/workstation/services/startup.rs)), browser WebRTC ([host/webrtc/src](host/webrtc/src)), and console/native HTTP API plus isolated `/work/` routes ([host/web/src](host/web/src)).
- [Core crates](core): crypto/pairing ([core/crypto/src](core/crypto/src)), config ([core/config/src](core/config/src)), media policy ([core/media-policy/src](core/media-policy/src)), input policy ([core/input-policy/src](core/input-policy/src)), and session/library/state ([core/session/src](core/session/src)).

PyroWave shares D3D11/Vulkan planar textures and returns only the encoded bitstream to the CPU.

## Validation

The ordinary checks (formatting, Clippy with warnings denied, workspace tests) and the SDK environment they need are listed in the [contributor guide](../.github/CONTRIBUTING.md#building-and-checking). CI runs them through [build.ps1](build.ps1) on every push to main and on pull requests that change the Rust tree. `tools\dev.ps1 check` runs the checks for a worktree's changes, and `-DryRun` lists them first ([build guide](../docs/building.md)). The layers beyond them:

| Validation layer | Entry points and scope |
| --- | --- |
| Ordinary tests | Wire parsing, encryption/replay, FEC, input, state, migration, ownership and recovery policy. |
| Administration and browser | [web_api.py](tests/web_api.py), [console_browser.cjs](tests/console_browser.cjs), [session_restart.py](tests/session_restart.py), [otp_pairing.py](tests/otp_pairing.py). |
| Independent standard-codec streams | [interop.py](tests/interop.py), [moonlight_client.c](tests/moonlight_client.c): real pairing, encrypted RTSP, transport/FEC, FFmpeg and Opus decode. |
| Independent PyroWave streams | [build-pyrowave-client.ps1](tests/build-pyrowave-client.ps1) builds the [live client](tests/moonlight_client.c) and a separate [offline decoder](tests/pyrowave_decode.c); use the latter with [pyrowave_transport.py](tests/pyrowave_transport.py) for recovered packet fixtures. |
| Native GPU, driver and display tests | Explicitly selected ignored tests; requirements and commands in [Running the native checks](#running-the-native-checks). |
| Performance and pixel accuracy | Release probes and fixtures indexed in [PERFORMANCE.md](PERFORMANCE.md#reproduce-on-another-machine). |

Native fixtures may require an active moving desktop, codec DLLs, compatible drivers and particular hardware. Display-changing fixtures record restoration separately. Follow each fixture's prerequisites and run them in a suitable idle test session.

### Running the native checks

After the ordinary checks, in the same SDK environment:

```powershell
cargo test -p butterpollo-win-graphics -p butterpollo-win-display -p butterpollo-win-io --locked -- --ignored --skip native_av1_geometry_and_hdr_are_preserved --skip primary_multitouch_and_secondary_isolation_match_native_hid_reports --skip two_announced_touchpads_share_one_native_surface_side_by_side --skip crash::tests::reporter_process --skip crash::tests::crashing_process --test-threads=1 --nocapture
```

The native command needs the packaged codec DLLs on `PATH` and `libpyrowave-shared-1.dll` beside the test executable (`target\debug\deps`), an AMD D3D11/AMF adapter, working interactive WGC, a moving desktop and a local network route; it does not change display modes, audio defaults or the installed service. `motion_probe DISPLAY SECONDS REPORT.json current 128` can provide movement on an explicitly selected active output without changing its mode. Set `BUTTERPOLLO_TEST_OPUS_ROOT` to the packaged runtime directory, `BUTTERPOLLO_TEST_FFMPEG` and `BUTTERPOLLO_TEST_FFPROBE` to an independent FFmpeg decoder and its ffprobe, and `BUTTERPOLLO_TEST_RFI_REPORT`, `BUTTERPOLLO_TEST_GPU_REPORT`, `BUTTERPOLLO_TEST_REFERENCE_BUDGET_REPORT` and `BUTTERPOLLO_TEST_AUDIO_REPORT` to report files. The two `crash::tests` entry points are skipped because the crash tests start them as child processes; run directly, `reporter_process` ends the test run. `native_virtual_display_recovery_restores_the_requested_mode_and_mode_list` creates a virtual display, which the driver allows only to SYSTEM: run it on its own as SYSTEM (a one-shot `schtasks /RU SYSTEM` task in the signed-in session).

The separately selected `primary_multitouch_and_secondary_isolation_match_native_hid_reports` and `two_announced_touchpads_share_one_native_surface_side_by_side` tests require the signed VHF driver and an idle input session. They create and remove owned neutral DS4/DualSense devices; they are excluded from the codec command above.

`tests/web_api.py`, `tests/console_browser.cjs`, `tests/session_restart.py`, `tests/interop.py` and `tests/otp_pairing.py` run against isolated test-owned profiles and stop only their own processes.

## Profiles and features

The Rust host imports the Vibepollo/Apollo profile format and implements the Windows feature set listed in [Features](../docs/features.md). Application overrides take precedence over client overrides; display recovery normally preserves later user changes, but an arrangement that disabled original displays restores the original layout even after a Win+P change.

The earlier C++ host, its CMake build and installer were removed after 2.0.0-rc.23; [that tag](https://github.com/RamazanKara/Rubylight/tree/2.0.0-rc.23) and its [archived references](https://github.com/RamazanKara/Rubylight/blob/2.0.0-rc.23/docs/legacy/README.md) keep them for migration research. The released Rust package is built through [build.ps1](build.ps1).

An optional [Moonlight 6.2.0 source patch](compatibility/moonlight-6.2.0/README.md) addresses cold-cache CSV artwork shutdown. Its focused Qt validation is recorded separately from the official Windows client's streaming checks.

## Updates

[Configuration](../docs/configuration.md) describes the notify-first controls and idle-install policy. The updater requires the installed service, verifies the official GitHub installer's advertised size and SHA-256 digest, then waits for one minute without active/pending streams, remote monitors or host apps. **Install now** skips that wait and runs setup with `--end-streams`; requested from a paired device, it still waits for other devices' streams. Automatic updates always wait.

Setup backs up replaced package files, verifies that the requested host version starts and restores those files on copying or startup failure. A failed version is not retried automatically; the console offers a manual retry. Recovery records stay under the service profile's `updates` directory.

Windows release signing is documented in [code-signing.md](../docs/code-signing.md) and [rust/release/README.md](release/README.md) (supporting Certum via `CERTUM_SIGNING` and SignPath via `SIGNPATH_PROJECT`). The updater's digest check over HTTPS is an integrity check against the official release, distinct from an Authenticode signature. Portable hosts use release-page downloads. [Release notes](RELEASE_NOTES.md) and the release's validation record describe package provenance and signing status.
