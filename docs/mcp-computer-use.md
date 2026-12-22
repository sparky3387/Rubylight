# Rubylight MCP Server (`rubylight-mcp`)

`rubylight-mcp` is a standalone dual-mode Model Context Protocol (MCP) server for **Nightjar Desktop** and **Rubylight Host**. It lives in its own workspace crate (`rust/mcp`) so neither `butterpollo` nor `nightjar-desktop` depends on `rmcp`.

All communication with the running streaming host or desktop client uses the shared, `serde`-only localhost IPC wire protocol in `client/protocol/native-api/src/mcp_ipc.rs` (`MAX_IPC_REQUEST_BYTES = 64 KiB`, `MAX_IPC_RESPONSE_BYTES = 16 MiB`, 5 s capture timeout, 2 s control timeout).

## Build & Stage

Build via the shared incremental Cargo pool (never leave a private `target/` inside the worktree):

```bash
python3 tools/dev.py cargo --incremental -- build --release -p rubylight-mcp
```

Or build and stage atomically to a stable absolute path outside the leased target pool:

```bash
python3 tools/mcp.py build --release
```

Default staging locations (override with `--install-dir DIR`):

- **Linux / macOS:** `$XDG_CACHE_HOME/rubylight-build/bin/rubylight-mcp` (default `~/.cache/rubylight-build/bin/rubylight-mcp`)
- **Windows:** `%LOCALAPPDATA%\Rubylight\bin\rubylight-mcp.exe` (and bundled directly at `C:\Program Files\Rubylight\rubylight-mcp.exe` by `rubylight-setup.exe`)

`python3 tools/mcp.py build` prints the staged absolute path and its SHA-256 digest.

## Quick Start

### Launch via wrapper (`tools/mcp.py run`)

```bash
python3 tools/mcp.py run --target auto
python3 tools/mcp.py run --target auto --dev
```

`--target desktop` is accepted by `tools/mcp.py` as an alias and normalized to `nightjar` when invoking `rubylight-mcp`.

### Direct stdio (default)

```bash
rubylight-mcp --target auto
rubylight-mcp --target auto --dev
```

### CLI Flags

#### `rubylight-mcp` binary (`rust/mcp/src/main.rs`)

| Flag | Description |
| --- | --- |
| `--dev` | Register the 8 `dev_*` diagnostic tools in addition to the 9 computer-use tools (default: off). |
| `--target auto\|nightjar\|host` | Localhost bridge to connect to (`auto` tries Nightjar first, then Host). |
| `--socket <path>` | Override the default Unix socket or Windows named-pipe path (when combined with `--manifest`, must match one of the manifest's declared endpoints for `--target` or startup fails closed). |
| `--manifest <path>` | Load and validate an isolated JSON `RunManifest` (`isolated: true`, non-empty `run_id`, non-installed `profile_dir`, `ports` within `48518..=48599`), scoping `dev_process` ownership/launch verification, restricting endpoint discovery exclusively to manifest endpoints, and verifying `bridge_info` (endpoint + exact `run_id`) on every IPC connect/reconnect. |
| `--doctor` | Probe Nightjar Desktop and Rubylight Host bridges—or strictly the `--manifest` endpoints (requiring matching `bridge_info` endpoint and exact `run_id`) when `--manifest` is passed—print a JSON diagnostic report, and exit `0` (healthy) or `2` (unreachable/unverified). |
| `--http <127.0.0.1:port>` | Serve Streamable HTTP at `/mcp` on a loopback address only. |
| `--token <tok>` | Explicit Bearer token for `--http` (mutually exclusive with `--token-file`). |
| `--token-file <path>` | Read Bearer token from file for `--http`. |

#### `tools/mcp.py` wrapper flags

| Flag | Description |
| --- | --- |
| `build [--release\|--debug] [--incremental] [--install-dir DIR] [--json]` | Build via `tools/dev.py cargo` (warm `sccache` target pool by default; pass `--incremental` for a checkout-pinned slot) and stage the binary outside the target pool. |
| `doctor [--manifest PATH] [--json] [--build]` | Run `rubylight-mcp --doctor` (with optional `--manifest`) against live bridges and any manifest endpoints. |
| `run [--dev] [--target auto\|desktop\|nightjar\|host] [--manifest PATH]` | Launch the staged binary by absolute path with inherited stdio. |
| `print-config [--dev] [--target ...] [--manifest PATH] [--staged-path PATH]` | Emit ready-to-paste MCP client JSON using the exact staged absolute path. |

#### Rubylight Host bridge flags (`rust/host/src/cli.rs`)

| Flag / Env | Description |
| --- | --- |
| `--config-dir <path>` | Isolate host profile directory (never use `C:\ProgramData\Butterpollo\config` for E2E). |
| `--port <base_port>` | Isolate host base HTTP port (e.g. `48523`, deriving `https = base - 5` through `rtsp = base + 21` inside `48518..=48599`; required for isolated manifest launches). |
| `--enable-mcp-bridge` | Bind the local MCP IPC socket/pipe (disabled by default unless enabled in settings or CLI). |
| `--mcp-allow-control` | Permit MCP computer-use control actions without requiring `mcp_computer_use_enabled = true` (human approval still applies unless disabled). |
| `--mcp-allow-dev` | Enable the MCP developer diagnostics profile (`dev_*` operations; off by default). |
| `--mcp-socket <path>` (alias `--mcp-pipe`) | Override the Rubylight Host MCP IPC socket or Windows named-pipe path. |
| `RUBYLIGHT_RUN_ID=<run_id>` | Propagate the isolated manifest `run_id` into `bridge_info.run_id` (required for manifest-verified IPC; `RUBYLIGHT_MCP_RUN_ID` is also accepted as a fallback). |

#### Nightjar Desktop bridge flags (`client/protocol/desktop/src/cli.rs`)

| Flag / Env | Description |
| --- | --- |
| `NIGHTJAR_CONFIG_DIR=<path>` | Isolate Nightjar Desktop config/logs directory (Nightjar rejects `--config-dir` / `--profile-dir`; `dev_process` sets `NIGHTJAR_CONFIG_DIR` automatically to the manifest's `profile_dir`). |
| `--enable-mcp-bridge` | Bind the private localhost MCP IPC socket/pipe (auto-starts from `mcp_computer_use_enabled` setting, or via this flag). |
| `--mcp-allow-control` | Permit agent control lease requests via the MCP bridge (still requires human approval by default). |
| `--mcp-allow-dev` | Enable the Nightjar Desktop MCP developer diagnostics profile (`dev_telemetry`, `dev_logs`, `dev_watchdogs`; off by default). |
| `--mcp-socket <path>` | Override the Nightjar Desktop MCP IPC socket or named-pipe path. |
| `NIGHTJAR_MCP_RUN_ID=<run_id>` | Propagate the isolated manifest `run_id` into Nightjar's `bridge_info.run_id` (set alongside `RUBYLIGHT_RUN_ID=<run_id>`; `dev_process` sets both automatically). |

Default socket paths:

- **Nightjar Desktop**: `$XDG_RUNTIME_DIR/nightjar-mcp/mcp.sock` (Linux), `<temp_dir>/nightjar-mcp-<uid>/mcp.sock` (macOS), `\\.\pipe\rubylight-mcp-desktop-<sid>` (Windows, via `default_desktop_endpoint()`)
- **Rubylight Host**: `$XDG_RUNTIME_DIR/rubylight/mcp.sock` (Linux), `<temp_dir>/rubylight-mcp-<uid>/mcp.sock` (macOS), `\\.\pipe\rubylight-mcp-host-<sid>` (Windows, via `default_host_endpoint()`)

## Client Setup (T3 Code, Claude, Codex, Antigravity)

The repository ships a default [`.mcp.json`](../.mcp.json) that launches `python3 tools/mcp.py run --target auto` (Profile A only) plus a disabled `rubylight-dev` entry that developers can opt into locally.

For clients that require an absolute binary path (or on Windows where `python` may be preferred over `python3`), generate ready-to-paste JSON after running `python3 tools/mcp.py build`:

```bash
python3 tools/mcp.py print-config
python3 tools/mcp.py print-config --dev
```

- **T3 Code:** pass the staged path and args from `print-config` to `t3_mcp_server_update` (keep `rubylight-dev` disabled outside active isolated E2E sessions).
- **Claude Code / Codex / Antigravity:** paste the `mcpServers` block from `print-config` into the client's MCP config file (or use the repo `.mcp.json` directly on Linux/macOS).

## Tool Profiles & Honest Capability Boundaries

### Profile A — `computer-use` (default, 9 tools)

1. `session_status` — active mode, virtual display dimensions/DPI scale, agent state, human-override cooldown, held keys/buttons.
2. `screen_capture` — `{ max_width?, format?: "webp"|"jpeg"|"png", crop?: { x, y, width, height } }` → MCP `ImageContent` + geometry/DPI/hash metadata. Local IPC fetches PNG directly (unless the bridge advertises `capture_webp`/`capture_jpeg`) and transcodes to WebP/JPEG inside `rubylight-mcp`, consuming a single bridge rate-limit action.
3. `wait_for_visual_change` — `{ since_hash?, timeout_ms?, min_diff_pct?, region?, format?, max_width? }` → polls frames (`150 ms` minimum interval, scaled to leave headroom under `max_actions_per_sec`, capped at 30 s) and returns real pixel delta % + updated `ImageContent`.
4. `mouse_action` — `move`, `click`, `double_click`, `right_click`, `down`, `up`, `drag`, `scroll`. Logical coordinates are validated against `DisplayGeometry::logical_to_stream` before forwarding.
   - Note: `MouseActionReq` carries validated **logical** coordinates (`f64`) so bridges applying `DisplayGeometry::logical_to_stream` do not double-scale on HiDPI displays. The tool response also includes the computed physical stream coordinates (`stream`, `stream_to`).
5. `keyboard_type` — Unicode text input over the reliable channel.
6. `keyboard_hotkey` — key chords (e.g. `["Ctrl", "C"]`) with guaranteed modifier-release tracking.
7. `clipboard_get` — read clipboard text (value redacted in audit logs).
8. `clipboard_set` — write clipboard text (value redacted in audit logs).
9. `agent_control` — `request_control`, `release_control`, `select_spectator_display`, `pause_for_human`, `status`, `audit_tail`. Human-only actions (`approve_session`, `deny_session`, `reset_kill_switch`) are never exposed as MCP tools.

### Profile B — `diagnostics` (`--dev` only, 8 additional tools)

Registered only when `--dev` is passed:

1. `dev_process` — `status`, `launch`, `stop`, `restart`, `force_kill` for allowlisted `butterpollo` / `nightjar` processes only (no arbitrary shell execution). Destructive actions (`stop`, `restart`, `force_kill`) fail closed and verify ownership strictly against PIDs launched by this `rubylight-mcp` instance or declared in `--manifest` by checking both canonical full executable path and a required non-zero OS process creation timestamp (`host_started_unix_ms` / `client_started_unix_ms`, verified via `OpenProcess` + `QueryFullProcessImageNameW` + `GetProcessTimes` on Windows and `/proc/<pid>/exe` + `/proc/<pid>/stat` on Linux). `launch` and `restart` refuse bare executables, propagate `RUBYLIGHT_RUN_ID` (and `NIGHTJAR_MCP_RUN_ID` + `NIGHTJAR_CONFIG_DIR` for Nightjar), verify consistent `Ports::from_base` manifest offsets, and require target-specific isolated `launch_args`: `--config-dir` + `--port <base_port>` + `--mcp-pipe`/`--mcp-socket` for `butterpollo`, and `--enable-mcp-bridge` + `--mcp-socket` (rejecting `--config-dir`/`--profile-dir`) for `nightjar`.
2. `dev_telemetry` — lock-free `TelemetrySnapshot` (via `Stats::mcp_snapshot` on the host).
3. `dev_logs` — filtered tracing log tail (`level`, `target_prefix`, `limit`).
4. `dev_config` — `get`, `diff`, `patch`, `switch_profile` (`gaming` | `workstation`), `verify_migration`. All `mcp_*` guardrail settings are human-managed and read-only (rejected by `patch`).
5. `dev_fault_inject` — `idr_request`, `bandwidth_cap_kbps` (with optional `duration_ms` auto-expiry and full bitrate/FEC/controller restore), and `clear_all` (`packet_loss_pct`, `jitter_ms`, and `disconnect_reconnect` return `Unsupported` on the host).
6. `dev_watchdogs` — live virtual-display, audio-route, and stuck-key watchdog health report.
7. `dev_wait_for_state` — polls `session_status` with rate-limit backoff until a dotted JSON field matches `equals` or times out.
8. `dev_assert_frame` — captures a bounded frame and verifies non-blank content, dimensions/crop, or hash equality/inequality; returns `frame_seq`, `timestamp_ms`, and `sha256_hash`.

### Per-Target Capability Matrix (8.0)

| Capability / Tool | Nightjar Desktop (`--target nightjar`) | Rubylight Host (`--target host`) |
| --- | --- | --- |
| `session_status` | Supported (active stream, geometry, DPI scale, guard state) | Supported (active stream/workstation state, exact target monitor geometry & DPI scale, guard state; additive `dev_faults` in `--dev`) |
| `screen_capture`, `wait_for_visual_change`, `dev_assert_frame` | Supported (bounded PNG/JPEG IPC; `rubylight-mcp` transcodes WebP locally in 1 IPC action) | Supported on Windows (direct GDI desktop capture via top-down 32-bit DIB; strictly targets the isolated Spectator virtual display when leased and fails closed if isolation is unverified or bounds cannot be resolved; bounded PNG/raw RGBA IPC with local WebP/JPEG transcoding in `rubylight-mcp`) |
| `mouse_action`, `keyboard_type`, `keyboard_hotkey` | Supported (approved lease, DPI-mapped coordinates, stuck-key tracking) | Supported on Windows (direct Win32 `SendInput` for all mouse actions/buttons, UTF-16 Unicode text, and reverse-release key chords; virtual-desktop pointer coordinates, coordinate-free scroll cursor bounds, and foreground-window keyboard focus are strictly confined to the verified Spectator monitor when leased, failing closed if unverified or outside spectator bounds) |
| `clipboard_get`, `clipboard_set` | Supported (redacted in audit log) | Supported on Windows (redacted in audit log) |
| `agent_control` (approval, pause/takeover, panic kill switch, audit tail) | Supported (local Desktop HUD & Work toolbar approval/pause/takeover/reset + `Ctrl+Alt+Esc`; remote host supervision via capability-gated `/api/native/v1/workstation/agent`; approval/denial/reset rejected over IPC) | Supported (host Console HUD + capability-gated `/api/native/v1/workstation/agent` (`feature::WORKSTATION_AGENT`) remote supervision from Nightjar Desktop & Android + Windows Raw Input physical mouse/keyboard preemption + global `Ctrl+Alt+Esc` when registered + `WorkstationRuntime::interrupt` + held-input release; approval/denial/reset rejected over IPC) |
| Isolated Spectator virtual display (`select_spectator_display`) | Not applicable (client-side stream view) | Supported on Windows when virtual display driver is installed (auto-acquired on control activation when `mcp_spectator_virtual_display = true`, failing closed if unavailable or unverified) |
| `dev_telemetry` | Supported (client pipeline snapshot) | Supported (`Stats::mcp_snapshot` lock-free host telemetry) |
| `dev_logs` | Supported (bounded persistent log tail) | Supported (opt-in host tracing log ring) |
| `dev_watchdogs` | Supported (held-input and session watchdogs) | Supported (virtual-display, audio-route, and stuck-key watchdogs) |
| `dev_config` | **`Unsupported` in 8.0** | Supported (`--dev` only): `get` (sanitized config & status), `diff` (against defaults), `patch` (validated, unknown/secret/`mcp_*` guardrail keys rejected, persisted to active `--config-dir`, bumps `config_version`), `switch_profile` (`gaming` \| `workstation`), and `verify_migration` (round-trip & schema check) |
| `dev_fault_inject` | **`Unsupported` in 8.0** | Supported (`--dev` only): `idr_request`, `bandwidth_cap_kbps` (with optional `duration_ms` auto-expiry and full bitrate/FEC/controller restore without clobbering intervening client changes), and `clear_all` (`packet_loss_pct`, `jitter_ms`, and `disconnect_reconnect` return `Unsupported`) |
| `dev_process`, `dev_wait_for_state` | Handled inside `rubylight-mcp` (`--dev`, manifest-scoped) | Handled inside `rubylight-mcp` (`--dev`, manifest-scoped) |

### Current Capabilities & Platform Boundaries

- **Nightjar Desktop** auto-starts its opt-in localhost IPC bridge from `mcp_computer_use_enabled` or `--enable-mcp-bridge` (with `--mcp-allow-control`, `--mcp-allow-dev`, `--mcp-socket`), serves bounded captures so 1440p/4K frames fit cleanly under the 16 MiB IPC ceiling, and renders zero-blur HUD and Work-toolbar controls for **Approve session**, **Deny**, **Pause**, **Take over**, **Reset**, and the 5-row recent actions feed.
- **Rubylight Host** wires the local IPC bridge (`--enable-mcp-bridge`, `--mcp-allow-control`, `--mcp-allow-dev`, `--mcp-socket` / `--mcp-pipe`) to direct Windows GDI screen capture (zero DXGI/encoder contention, RAII handle guards, fail-closed spectator monitor isolation), direct Win32 `SendInput` mouse/text/hotkey injection (clamped strictly to the verified spectator monitor when leased, verifying foreground-window `HMONITOR` for keyboard input and pointer bounds for coordinate-free scroll, with reverse-order key unwind on partial failure), automatic Windows Raw Input (`RIDEV_INPUTSINK`) physical mouse/keyboard preemption, `Stats::mcp_snapshot`, the opt-in log ring, `WorkstationRuntime::interrupt`, held-input release, Windows clipboard, isolated Spectator virtual display leases (`Arrangement::Isolated`, auto-acquired on control activation when configured and dynamically updating output identity across display recovery), global panic shortcut registration (`Ctrl+Alt+Esc` when available), live host watchdogs, full `--dev` `dev_config` (`get`/`diff`/`patch`/`switch_profile`/`verify_migration` with `mcp_*` guardrails read-only), and honest `--dev` `dev_fault_inject` (`idr_request`, timed `bandwidth_cap_kbps` with full bitrate/FEC/controller restore, `clear_all`).
- **Remote host AI-agent supervision (Native API v1):** When the host advertises `feature::WORKSTATION_AGENT` (`"workstation_agent"`), both **Nightjar Desktop** and **Nightjar Android** gate remote supervision controls on that capability and communicate with `GET /api/native/v1/workstation/agent` (View, Launch, or Host control; `Cache-Control: no-store`) and `POST /api/native/v1/workstation/agent` (`{"action": "approve" | "deny" | "pause" | "takeover" | "reset"}`, strictly requiring live `Launch` + `Host control` permissions re-verified after reading the request body), alongside the Host Web Console (`/api/workstations`) and host global `Ctrl+Alt+Esc` panic shortcut.
- **`rubylight-mcp`** implements `--dev`, `--target`, `--socket`, `--manifest`, `--doctor`, `--http` (with a dedicated per-session IPC connection and isolated `DELETE` teardown per authenticated HTTP session), `--token`, and `--token-file`.
- No arbitrary shell execution is exposed anywhere in `rubylight-mcp`; `dev_process` is strictly allowlisted to `butterpollo` and `nightjar`, refuses bare launches/restarts, and refuses to stop unowned or identity-unverifiable processes.

## Isolated E2E & Windows Worker Workflow

See [`.agents/skills/mcp-e2e/SKILL.md`](../.agents/skills/mcp-e2e/SKILL.md) for the step-by-step agent skill.

1. **Check installed host is idle (Windows):**
   ```powershell
   python tools/mcp_e2e.py check-idle
   ```
   Delegates to `rust/release/e2e_host.installed_idle()`. Never touch the installed service or `C:\ProgramData\Butterpollo\config`.
2. **Launch isolated candidates with matching `RUBYLIGHT_RUN_ID` and create/validate the `RunManifest`:**
   ```powershell
   $RunId = "e2e-run-1"

   # Isolated Rubylight Host (uses --config-dir, --port matching manifest http port, and RUBYLIGHT_RUN_ID)
   $env:RUBYLIGHT_RUN_ID = $RunId
   $hostProc = Start-Process -PassThru -FilePath "<work>/bin/butterpollo.exe" -ArgumentList @(
       "--config-dir", "<work>/config",
       "--port", "48523",
       "--enable-mcp-bridge",
       "--mcp-pipe", "\\.\pipe\rubylight-mcp-host-e2e-$RunId"
   )

   # Isolated Nightjar Desktop (uses NIGHTJAR_CONFIG_DIR — NEVER --config-dir — plus --enable-mcp-bridge and --mcp-socket)
   $env:NIGHTJAR_CONFIG_DIR = "<work>/config"
   $env:RUBYLIGHT_RUN_ID = $RunId
   $env:NIGHTJAR_MCP_RUN_ID = $RunId
   $clientProc = Start-Process -PassThru -FilePath "<work>/bin/nightjar.exe" -ArgumentList @(
       "--enable-mcp-bridge",
       "--mcp-socket", "\\.\pipe\rubylight-mcp-desktop-e2e-$RunId"
   )

   # `manifest create` automatically probes host_started_unix_ms / client_started_unix_ms for live PIDs
   # and derives all host service ports from base 48523 (https=48518 .. rtsp=48544) matching Ports::from_base
   python tools/mcp_e2e.py manifest create --out <work>/run-manifest.json `
       --run-id $RunId `
       --profile-dir <work>/config `
       --host-pid $hostProc.Id --host-exe <work>/bin/butterpollo.exe `
       --host-pipe "\\.\pipe\rubylight-mcp-host-e2e-$RunId" `
       --client-pid $clientProc.Id --client-exe <work>/bin/nightjar.exe `
       --client-pipe "\\.\pipe\rubylight-mcp-desktop-e2e-$RunId" `
       --port http=48523
   python tools/mcp_e2e.py manifest validate <work>/run-manifest.json
   ```
   (On Linux/macOS, pass isolated Unix socket paths such as `<work>/host.sock` and `<work>/client.sock` for `--host-pipe` and `--client-pipe`, setting `RUBYLIGHT_RUN_ID=<run_id>` with `--config-dir <work>/config --port 48523 --enable-mcp-bridge --mcp-socket <work>/host.sock` for Host and `NIGHTJAR_CONFIG_DIR=<work>/config RUBYLIGHT_RUN_ID=<run_id> NIGHTJAR_MCP_RUN_ID=<run_id>` with `--enable-mcp-bridge --mcp-socket <work>/client.sock` for Nightjar Desktop.)
   Manifests enforce `isolated: true`, non-empty `run_id`, consistent `Ports::from_base` isolated ports strictly within `48518..=48599` (rejecting installed production ports `47984..=47991`, `47998..=48000`, `48002`, `48010`, and out-of-range or inconsistent offsets), non-installed profile directories, valid positive owned PIDs, and recorded process creation timestamps (`host_started_unix_ms` / `client_started_unix_ms`) for destructive `dev_process` actions.
3. **Run in interactive desktop session 1** (never SSH session 0 for GUI launch, capture, or input hooks), with short `TEMP`/`TMP` (e.g. `D:\t`). Prefer `stdio` over SSH or loopback-only `--http 127.0.0.1:<port>`.
4. **Run live reachability smoke (while candidates are running) and post-teardown smoke (after candidates stop):**
   ```powershell
   # Live verification: succeeds (exit 0) only when doctor exits 0 with reachable_count >= 1
   python tools/mcp_e2e.py smoke --manifest <work>/run-manifest.json --json

   # Post-teardown verification: succeeds (exit 0) only when owned PIDs have exited
   # and doctor exits 2 with reachable_count == 0
   python tools/mcp_e2e.py smoke --manifest <work>/run-manifest.json --expect-stopped --json
   ```
   Exit code `3` indicates an AMD video-engine hang — stop immediately, inspect logs, and **never retry**.

## Safety Guardrails

Enforced in the bridge via `rubylight_native_api::mcp_ipc::AgentGuard`:

- **Disabled by default**: agent control starts in `Disabled` and rejects lease requests and input until explicitly enabled in the host/client UI.
- **Explicit session approval**: requesting control transitions to `AwaitingApproval`; input actions fail until the human approves.
- **Immediate human preemption**: local human input immediately transitions `Active` → `HumanPaused`, releases all held keys/buttons, and enforces a takeover cooldown (default 5 s). After cooldown expiry, state returns to `Idle` and requires a fresh `request_control`.
- **Global panic kill switch**: default `Ctrl+Alt+Esc` immediately enters `Killed`, releases all held keys/buttons, and cannot be cleared by the agent.
- **Rate limiting**: sliding 1-second window (default 10 actions/s, clamped to `1..=60`).
- **Stuck-key watchdog & disconnect cleanup**: held keys/buttons are released after inactivity timeout or immediately on IPC disconnect.
- **Redacted audit log**: bounded 64-entry ring buffer; clipboard contents are stored only as `<redacted N bytes>`.

## Loopback Streamable HTTP Security (`--http`)

When `--http <addr:port>` is enabled:

- Rejects any non-loopback IP address (`0.0.0.0`, `[::]`, LAN IPs) at startup.
- Generates a 32-byte (256-bit) CSPRNG hex Bearer token printed once to `stderr` if neither `--token` nor `--token-file` is provided.
- Validates `Authorization: Bearer <token>` in constant time (`subtle::ConstantTimeEq`), returning `401 Unauthorized` otherwise.
- Validates `Host` against exact loopback authorities (`127.0.0.1:<port>`, `[::1]:<port>`, `localhost:<port>`), returning `403 Forbidden` to prevent DNS rebinding.
- Rejects any non-loopback `Origin` header (and `Origin: null`) with `403 Forbidden`.
- Enforces a `2 MiB` maximum request body size (`413 Payload Too Large`).
