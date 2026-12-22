#!/usr/bin/env bash
# Wait for the booted iOS Simulator, install and launch Nightjar.app, verify liveness, and capture a screenshot.
# Expects SIM_UDID, SIM_TRIPLE, and RUNNER_TEMP; runs from the protocol working directory.
set -euo pipefail

udid="$SIM_UDID"
echo "$(date -u +%H:%M:%S) Waiting for Simulator boot ($udid)..."
xcrun simctl bootstatus "$udid" -b
echo "$(date -u +%H:%M:%S) Installing Nightjar.app..."
xcrun simctl install "$udid" "target/$SIM_TRIPLE/debug/Nightjar.app"
echo "$(date -u +%H:%M:%S) Launching io.github.ramazankara.nightjar.ios..."
xcrun simctl launch "$udid" io.github.ramazankara.nightjar.ios >"$RUNNER_TEMP/launch.txt" </dev/null
launch_out=$(cat "$RUNNER_TEMP/launch.txt")
echo "$(date -u +%H:%M:%S) $launch_out"
pid=$(echo "$launch_out" | awk -F': ' '{print $2}' | tr -d '[:space:]')
sleep 6
alive=1
if [ -n "$pid" ] && ! ps -p "$pid" >/dev/null 2>&1; then
  alive=0
fi
data_dir=$(xcrun simctl get_app_container "$udid" io.github.ramazankara.nightjar.ios data || true)
if [ -n "$data_dir" ]; then
  find "$data_dir" -maxdepth 4 -name 'nightjar*.log' -exec sh -c 'echo "=== $1 ==="; tail -n 80 "$1"' _ {} \;
fi
if [ "$alive" -ne 1 ]; then
  echo "::error::Nightjar simulator process $pid exited prematurely"
  xcrun simctl spawn "$udid" log show --last 2m --predicate 'process == "nightjar"' --style compact 2>/dev/null | tail -n 80 || true
  for f in ~/Library/Logs/DiagnosticReports/*nightjar* ~/Library/Logs/DiagnosticReports/*Nightjar*; do
    [ -f "$f" ] && { echo "=== $f ==="; head -n 120 "$f"; }
  done
  xcrun simctl shutdown "$udid" || true
  exit 1
fi
mkdir -p "$RUNNER_TEMP/ios-artifacts"
echo "$(date -u +%H:%M:%S) Capturing Simulator screenshot..."
xcrun simctl io "$udid" screenshot --display=internal "$RUNNER_TEMP/ios-artifacts/ios-simulator-launch.png" 2>/dev/null \
  || xcrun simctl io "$udid" screenshot --display=1 "$RUNNER_TEMP/ios-artifacts/ios-simulator-launch.png" 2>/dev/null \
  || xcrun simctl io "$udid" screenshot "$RUNNER_TEMP/ios-artifacts/ios-simulator-launch.png"
xcrun simctl terminate "$udid" io.github.ramazankara.nightjar.ios || true
xcrun simctl shutdown "$udid" || true
