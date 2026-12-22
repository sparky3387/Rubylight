---
name: isolated-e2e
description: Validate packaged hosts with isolated streams, protocol checks, soak or shaped links.
---

# Isolated streaming

- Require `e2e_host.installed_idle()` before GPU/stream tests. Use a test-owned host, fresh profile and loopback ports (E2E HTTP 48523, soak HTTP 48723). Never modify or restart the installed service for tests.
- **Exit 3 means AMD hang. Stop immediately, never retry.** Check `result.json` → `gpu_hang`, `config/logs/butterpollo.log`, LiveKernelReports and Device Manager Code 31. Installed log is `C:\ProgramData\Butterpollo\config\logs\butterpollo.log`. Never stream on a resetting GPU.
- Use short Windows TEMP/TMP (`D:\t`). Keep GPU-LOCK, BUILD-LOCK, RELEASE-LOCK and PRIORITY intact. Use `tools/dev.py cargo` and `tools/build_lock.py` for web builds. Machine settings and fixtures live under `C:\src\butterpollo-release`.

## Pick the relevant check

```powershell
python rust/release/e2e.py --package <pkg-dir> --work <work-dir> --client <fixtures>\moonlight-client.exe --codec hevc --mode 1920x1080x60 --seconds 12 --record
python rust/release/protocol.py --package <pkg-dir> --work <work-dir>
pwsh rust/release/soak.ps1 -Mode short -Package <pkg-dir> -Client <fixtures>\moonlight-client.exe -GpuLoad <fixtures>\gpu_load.exe -Work <work-dir>
python rust/release/timing_report.py <frames.csv> --host-record <host-record>
```

- Let `e2e.py` run `interop.py` with the isolated ports. Run `python rust/tests/web_api.py --url https://127.0.0.1:48524` only against a verified, running test host with `BUTTERPOLLO_TEST_PASSWORD` set for that fixture. Both clients mutate state.
- For a shaped link run `python tools/dev.py cargo -- build --profile fixture -p butterpollo-probes --bin udp_shaper`. Immediately copy `<target>\fixture\udp_shaper.exe` from the printed pool slot into the work directory before reuse. Run `rust/release/bottleneck.py` with package, work, client, `--shaper`, codec, mode, bitrate, `--rate-kbps` and `--queue-kib`. Gated probes need `--features dev-probes`.
- Iterate with `pwsh rust/release/check.ps1 <tag> -Fast -NoInstall -NoUpload`. Never promote `VALIDATION-FAST.json`. For full isolated validation replace `-Fast` with `-VirtualHdr` after minimizing dark fullscreen windows. **Omitting the two safety flags installs over the host and overwrites published results.** Reserve that for approved post-publish checks.
- Inspect `<work>/e2e-<name>/result.json` for quiet_wait, machine_load, audio_sink, warnings, timing and gpu_hang before diagnosing regressions. Use `frames.csv` and the recorded host timings.
