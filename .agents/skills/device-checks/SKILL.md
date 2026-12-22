---
name: device-checks
description: Run hardware batches or Windows and Android device checks, collect evidence and clean up.
---

# Device checks

Use unit, fake-device and interop tests first. Keep addresses, serials and logins outside Git. Follow [isolated-e2e](../isolated-e2e/SKILL.md) for streams. Never alter the installed host during testing. **AMD exit 3/HANG means stop, investigate and never retry.**

## Batch

- Inspect commands and release/package variables in `tools/hw/catalog.yaml`. Preview `tools\hw\run.ps1 -Batch <device> -Only <id>,<id> -DryRun` with any `-Var name=value` overrides. Run only the reviewed, authorized selection. Keep `-Only` and omit `-DryRun`. Exclude manual and pending cases.
- Never run unfiltered batches. Desktop `release-check` installs over the host despite `-NoUpload`. Require explicit approval and an idle machine for install or restart checks.
- Failed idle, port, system or GPU checks halt the batch. Never break locks. Fix blockers before rerunning only failed/blocked cases. Judge REVIEW against `pass`. Report NOT RUN separately.

## Windows

- Check a pushed branch with `tools\remote-check.ps1 -Host laptop -Branch <branch> [-Wait]`. Exit 4 means busy, 5 means no matching console user. Reverse roles with `pwsh tools/hw/laptop-host.ps1 -Out <dir>`.
- Narrow SSH checks use `python tools/dev.py check --local --paths <paths>` (PowerShell `-Paths` takes comma-separated arrays). Copy ASCII scripts via scp to avoid inline `$_` mangling. Use short TEMP/TMP. GUI, capture and process tests require interactive session 1 via `tools/remote-check/start.ps1`, never SSH session 0.
- Prefer loopback and fixed firewall-allowed paths (warm slots, `-LaptopPackage`, `tools\nightjar-test-client.ps1 -From <exe-or-zip>`). Identify the exact executable before requesting firewall approval.
- Appliance-only NUCs permit non-build cases only. Never run `tools/hw/nuc-gamescope.ps1` there. It builds even without `-BuildBundle`.

## Physical Android devices

Use a paired device and select its serial. For arm64 debug run
`python tools/build_lock.py --lane gradle --label nightjar-apk -- cmd /c client\gradlew.bat -p client --no-daemon --max-workers=2 -PabiFilters=arm64-v8a -PrustProfile=android-dev assembleNonRootDebug`.
Omit ABI/profile overrides for universal or release checks. Install the debug APK only (`-PdebugIdSuffix=.<tag>` for isolation). Capture logcat and screenshots. Restore changed properties and display settings. Never uninstall or clear the user's release app.

## Evidence

Copy each run's summary, case logs and stream timings back before cleanup. Report device, build SHA, outcomes, reruns and gaps. After processes exit, remove only this run's scratch files and tasks. Preserve pairings, approved folders and other runs.
