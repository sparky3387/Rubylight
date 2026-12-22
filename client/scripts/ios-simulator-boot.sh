#!/usr/bin/env bash
# Select or create an iOS Simulator and start it for the smoke test.
# Appends SIM_UDID=<udid> to $GITHUB_ENV; invokes xcrun simctl boot on the chosen device.
set -euo pipefail

udid=$(python3 - <<'PY'
import json, subprocess, sys
sdk_ver = subprocess.check_output(
    ["xcrun", "--sdk", "iphonesimulator", "--show-sdk-version"], text=True
).strip()
sdk_tag = f"iOS-{sdk_ver.replace('.', '-')}"
data = json.loads(subprocess.check_output(
    ["xcrun", "simctl", "list", "devices", "available", "--json"], text=True
))

def pick_device(runtimes):
    for rt in runtimes:
        devs = [
            d for d in data["devices"].get(rt, [])
            if d.get("isAvailable") and "iPhone" in d.get("name", "")
        ]
        # Prefer lighter non-Pro devices for faster CI Simulator boot.
        devs.sort(key=lambda d: (
            "Pro" in d["name"] or "Max" in d["name"] or "Plus" in d["name"],
            d["name"],
        ))
        if devs:
            sys.stderr.write(f"Selected simulator: {devs[0]['name']} ({rt})\n")
            return devs[0]["udid"]
    return None

ios_runtimes = [rt for rt in data["devices"] if "iOS" in rt]
matched = [rt for rt in ios_runtimes if sdk_tag in rt]
older_first = sorted(rt for rt in ios_runtimes if rt not in matched)
udid = pick_device(matched + older_first)
if udid:
    print(udid)
    sys.exit(0)

runtimes = json.loads(subprocess.check_output(
    ["xcrun", "simctl", "list", "runtimes", "available", "--json"], text=True
))["runtimes"]
ios_rts = [
    r for r in runtimes
    if r.get("platform") == "iOS" or "iOS" in r.get("name", "")
]
ios_rts.sort(key=lambda r: (r.get("version") != sdk_ver, r.get("version", "")))
if not ios_rts:
    raise SystemExit("No available iOS Simulator runtime found")
ios_rt = ios_rts[0]["identifier"]
sys.stderr.write(f"Creating simulator on {ios_rt}\n")
udid = subprocess.check_output([
    "xcrun", "simctl", "create", "Nightjar-CI-iPhone",
    "com.apple.CoreSimulator.SimDeviceType.iPhone-16", ios_rt,
], text=True).strip()
print(udid)
PY
)
echo "SIM_UDID=$udid" >> "$GITHUB_ENV"
echo "$(date -u +%H:%M:%S) Booting iOS Simulator UDID: $udid"
xcrun simctl boot "$udid" || true
