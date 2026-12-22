---
name: mcp-e2e
description: Diagnose live MCP bridges read-only or test isolated host and desktop manifests.
---

# MCP diagnostics and tests

Use existing live bridges only for read-only inspection. Check `session_status`, respect human approval and preemption for capture/control, and use `dev_logs` or `dev_telemetry` only with explicit `--dev` opt-in. Never approve your own session, reset the kill switch, edit installed config or control the installed service.

Process control, config changes, fault injection and GPU/stream tests require an isolated `RunManifest`. **AMD exit 3 means stop, investigate logs and Code 31, never retry.**

## Isolated run

1. Build with `python3 tools/mcp.py build --release` (shared pool). `python3 tools/mcp.py print-config` shows default tools. Keep diagnostics opt-in. Run `python3 tools/mcp_e2e.py check-idle` before streams on Windows. Use short TEMP/TMP and interactive session 1 for GUI, capture or input.
2. Follow the [launch example](../../../docs/mcp-computer-use.md#isolated-e2e--windows-worker-workflow). Use a fresh profile, absolute executables and unique endpoints. Both processes need matching `RUBYLIGHT_RUN_ID` and `--enable-mcp-bridge`. Host takes `--config-dir`, `--port 48523` and `--mcp-pipe` or `--mcp-socket`. Nightjar takes `--mcp-socket`, `NIGHTJAR_MCP_RUN_ID` and `NIGHTJAR_CONFIG_DIR`, never profile/config CLI flags. All derived ports must stay within 48518–48599.
3. Create and validate the manifest. Match endpoints and run ID on every connection. No fallback to default bridges. Before destructive actions require matching PID, canonical executable and OS creation timestamp.

```sh
python3 tools/mcp_e2e.py manifest create --out <file> --run-id <id> --profile-dir <dir> --host-pid <pid> --host-exe <path> --host-pipe <endpoint> --client-pid <pid> --client-exe <path> --client-pipe <endpoint> --port http=48523
python3 tools/mcp_e2e.py manifest validate <file>
python3 tools/mcp.py doctor --manifest <file> --json
python3 tools/mcp_e2e.py smoke --manifest <file> --json
python3 tools/mcp.py run --target desktop --dev --manifest <file>
```

Use stdio over SSH or loopback HTTP with its random Bearer token. Never expose the server on LAN. Live smoke requires doctor exit 0 and at least one reachable endpoint. Stop only owned candidates. Repeat smoke with `--expect-stopped` (owned PIDs gone, doctor exit 2, none reachable) before removing run files.
