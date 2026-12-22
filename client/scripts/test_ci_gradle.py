"""Exercise the Android CI retry with a local Gradle stub and no network."""

import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


BASH = shutil.which("bash")
if os.name == "nt":
    # The Windows system bash.exe launches WSL without the stub's environment.
    git_bash = Path(os.environ.get("ProgramFiles", "C:/Program Files")) / "Git/bin/bash.exe"
    BASH = str(git_bash) if git_bash.is_file() else None
WRAPPER = Path(__file__).with_name("ci-gradle.sh")
CENTRAL = "https://repo.maven.apache.org/maven2/junit/junit/4.13.2/junit-4.13.2.pom"


@unittest.skipUnless(BASH, "CI runs the wrapper with Bash")
class GradleRetryTest(unittest.TestCase):
    def run_stub(self, message, first=1, second=0, xml=None, extra_xml=None):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            shutil.copyfile(WRAPPER, root / "ci-gradle.sh")
            if xml is not None:
                reports = root / "app/build/test-results/testDebugUnitTest"
                reports.mkdir(parents=True)
                (reports / "TEST-example.xml").write_text(xml, encoding="utf-8")
            if extra_xml:
                for task_dir, content in extra_xml.items():
                    reports = root / "app/build/test-results" / task_dir
                    reports.mkdir(parents=True, exist_ok=True)
                    (reports / "TEST-extra.xml").write_text(content, encoding="utf-8")
            (root / "gradlew").write_text(
                """set -eu
test "$#" = 2 && test "$1" = ':app:lintRelease' && test "$2" = '-Pname=two words' || exit 99
echo "${NIGHTJAR_CENTRAL_MIRROR:-0}" >> calls
echo "$REPORT" >&2
if [[ -n ${NIGHTJAR_CENTRAL_MIRROR:-} ]]; then exit "$SECOND"; fi
exit "$FIRST"
""", encoding="utf-8", newline="\n")
            result = subprocess.run(
                [BASH, "ci-gradle.sh", ":app:lintRelease", "-Pname=two words"],
                cwd=root, capture_output=True, text=True, timeout=15,
                env=dict(os.environ, REPORT=message, FIRST=str(first), SECOND=str(second),
                         NIGHTJAR_CENTRAL_MIRROR="", PYTHON=Path(sys.executable).as_posix()),
            )
            self.assertIn(message, result.stdout + result.stderr)
            return result.returncode, (root / "calls").read_text().splitlines()

    def test_rate_limit_retries_once_and_preserves_a_second_failure(self):
        for method in ("GET", "HEAD"):
            message = f"Could not {method} '{CENTRAL}'. Received status code 429 from server: Too Many Requests"
            self.assertEqual(self.run_stub(message), (0, ["0", "1"]))
            self.assertEqual(self.run_stub(message, second=17), (17, ["0", "1"]))

    def test_robolectric_requires_the_downloader_and_a_central_429_in_the_report(self):
        message = "java.lang.AssertionError at MavenArtifactFetcher.java:129"
        url = "https://repo1.maven.org/maven2/org/robolectric/android-all-instrumented/16/sdk.jar.sha512"
        failure = f"<failure>{message}\njava.io.IOException: Server returned HTTP response code: 429 for URL: {url}</failure>"
        xml = f"<testsuite>{failure}</testsuite>"
        self.assertEqual(self.run_stub(message, xml=xml), (0, ["0", "1"]))
        self.assertEqual(self.run_stub(message, xml=xml, second=13), (13, ["0", "1"]))
        self.assertEqual(self.run_stub("Assertion failed", xml=xml), (1, ["0"]))
        mixed = f"<testsuite>{failure}<failure>Expected 2 but got 3</failure></testsuite>"
        for report in (None, mixed, xml.replace(message, ""), xml.replace("429", "403"),
                       xml.replace("repo1.maven.org", "other.invalid")):
            self.assertEqual(self.run_stub(message, xml=report), (1, ["0"]))
        # Split Robolectric-lite tier retries on 429, but refuses mixed failures across tiers.
        self.assertEqual(
            self.run_stub(message, extra_xml={"testDebugRobolectricLiteUnitTest": xml}),
            (0, ["0", "1"]),
        )
        self.assertEqual(
            self.run_stub(
                message,
                extra_xml={
                    "testDebugRobolectricLiteUnitTest": xml,
                    "testDebugPureUnitTest": "<testsuite><failure>Pure unit failure</failure></testsuite>",
                },
            ),
            (1, ["0"]),
        )

    def test_other_failures_and_success_run_once(self):
        for message in (
            "Unit test failed",
            f"Could not GET '{CENTRAL}'. Received status code 403 from server",
            "Could not GET 'https://other.invalid/app'. Received status code 429 from server",
        ):
            self.assertEqual(self.run_stub(message, first=7), (7, ["0"]))
        self.assertEqual(self.run_stub("BUILD SUCCESSFUL", first=0), (0, ["0"]))


if __name__ == "__main__":
    unittest.main()
