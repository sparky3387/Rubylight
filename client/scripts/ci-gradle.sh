#!/usr/bin/env bash
# Run from Nightjar's root. Only a Maven Central HTTP 429 warrants switching
# repositories. APK builds, lint and tests keep the same flags on the retry.
set -euo pipefail

log=$(mktemp)
trap 'rm -f -- "$log"' EXIT
if bash gradlew "$@" 2>&1 | tee "$log"; then
    exit 0
else
    status=$?
fi

# Gradle's short test output omits the HTTP status and URL. Only inspect the
# XML when this invocation failed in Robolectric's own Maven downloader.
robolectric_rate_limited() {
    grep -Fq 'MavenArtifactFetcher.java:' "$log" || return 1
    "${PYTHON:-python3}" - <<'PY'
from pathlib import Path
import re
import xml.etree.ElementTree as ET

central = re.compile(r"Server returned HTTP response code: 429 for URL: "
                     r"https://(repo1\.maven\.org|repo\.maven\.apache\.org)/maven2/org/robolectric/android-all(-instrumented)?/")
found = False
for task_dir in ("testDebugPureUnitTest", "testDebugRobolectricLiteUnitTest", "testDebugUnitTest"):
    for report in (Path("app/build/test-results") / task_dir).glob("TEST-*.xml"):
        for node in ET.parse(report).iter():
            if node.tag in ("failure", "error"):
                # Never rerun a mixed failure and risk masking a broken test.
                trace = "".join(node.itertext())
                if "MavenArtifactFetcher.java:" not in trace or not central.search(trace):
                    raise SystemExit(1)
                found = True
raise SystemExit(0 if found else 1)
PY
}

if ! grep -Eq 'Could not (GET|HEAD) .https://repo\.maven\.apache\.org/maven2/.*Received status code 429([^0-9]|$)' "$log" &&
        ! robolectric_rate_limited; then
    exit "$status"
fi

echo '::warning::Maven Central rate limited this runner. Retrying once with the Google Cloud Maven Central mirror.'
NIGHTJAR_CENTRAL_MIRROR=1 bash gradlew "$@"
