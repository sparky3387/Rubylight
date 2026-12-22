"""Refresh the Android shard weights after a full :app:testDebugUnitTest run."""
from pathlib import Path
import sys
import xml.etree.ElementTree as ET


APP = Path(__file__).resolve().parents[1] / "app"


def measure(results: Path, expected: set[str]) -> dict[str, int]:
    timings = {}
    for report in results.glob("testDebug*UnitTest/TEST-*.xml"):
        suite = ET.parse(report).getroot().attrib
        if int(suite["failures"]) or int(suite["errors"]):
            raise ValueError(f"Failed tests in {report}")
        name = suite["name"].replace(".", "/")
        if name in timings:
            raise ValueError(f"Duplicate report for {name}")
        timings[name] = max(1, round(float(suite["time"]) * 1000))
    missing = expected - timings.keys()
    if not expected or missing or timings.keys() - expected:
        raise ValueError(f"Expected a full run in {results}, found {len(missing)} missing and "
                         f"{len(timings.keys() - expected)} unexpected classes")
    return timings


if __name__ == "__main__":
    results = Path(sys.argv[1]) if len(sys.argv) > 1 else APP / "build/test-results"
    classes = {
        source.relative_to(root).with_suffix("").as_posix()
        for root in (APP / "src/test/java", APP / "src/testDebug/java")
        for pattern in ("*Test.java", "*Test.kt")
        for source in root.rglob(pattern)
    }
    weights = measure(results, classes)
    (APP / "test-shard-timings.properties").write_text(
        "# Gradle JUnit XML suite times in ms. New tests use the planner's fallback.\n"
        "# Refresh from client/ with ./gradlew :app:testDebugUnitTest --rerun-tasks\n"
        "# then python3 scripts/update_test_shard_timings.py [path/to/test-results]\n"
        + "".join(f"{key}={weights[key]}\n" for key in sorted(weights)),
        encoding="utf-8",
    )
