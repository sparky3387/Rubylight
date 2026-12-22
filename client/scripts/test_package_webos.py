"""Unit tests for client/scripts/package-webos.py glibc ceiling verification."""

import importlib.util
import subprocess
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / "package-webos.py"
SPEC = importlib.util.spec_from_file_location("package_webos", SCRIPT)
package_webos = importlib.util.module_from_spec(SPEC)
assert SPEC.loader is not None
SPEC.loader.exec_module(package_webos)


def _fake_runner(stdout="", returncode=0, stderr=""):
    def run(cmd, **_kwargs):
        return subprocess.CompletedProcess(cmd, returncode, stdout=stdout, stderr=stderr)

    return run


class VerifyMaxGlibcTest(unittest.TestCase):
    def test_accepts_versions_below_and_equal_to_ceiling(self):
        with tempfile.TemporaryDirectory() as td:
            binary = Path(td) / "nightjar"
            binary.write_bytes(b"\x7fELF")
            # Strictly below ceiling (e.g. GLIBC_2.18 <= 2.24) must pass, including multi-digit compare.
            package_webos.verify_max_glibc(
                [binary],
                "2.24",
                runner=_fake_runner("  0x0010: Name: GLIBC_2.4\n  0x0020: Name: GLIBC_2.9\n  0x0030: Name: GLIBC_2.18\n"),
            )
            # Equal to ceiling (GLIBC_2.24 <= 2.24) must pass.
            package_webos.verify_max_glibc(
                [binary],
                "2.24",
                runner=_fake_runner("  0x0010: Name: GLIBC_2.17\n  0x0020: Name: GLIBC_2.24\n"),
            )

    def test_rejects_version_above_ceiling(self):
        with tempfile.TemporaryDirectory() as td:
            binary = Path(td) / "nightjar"
            binary.write_bytes(b"\x7fELF")
            with self.assertRaisesRegex(RuntimeError, r"GLIBC_2\.28.*GLIBC_2\.24"):
                package_webos.verify_max_glibc(
                    [binary],
                    "2.24",
                    runner=_fake_runner("  0x0010: Name: GLIBC_2.18\n  0x0020: Name: GLIBC_2.28\n"),
                )

    def test_rejects_bundled_shared_lib_above_ceiling(self):
        with tempfile.TemporaryDirectory() as td:
            binary = Path(td) / "nightjar"
            lib = Path(td) / "libopus.so.0"
            binary.write_bytes(b"\x7fELF")
            lib.write_bytes(b"\x7fELF")

            def per_file(cmd, **_kwargs):
                out = "GLIBC_2.18\n" if cmd[-1].endswith("nightjar") else "GLIBC_2.28\n"
                return subprocess.CompletedProcess(cmd, 0, stdout=out, stderr="")

            with self.assertRaisesRegex(RuntimeError, r"libopus\.so\.0.*GLIBC_2\.28"):
                package_webos.verify_max_glibc([binary, lib], "2.24", runner=per_file)

    def test_includes_and_rejects_bundled_sdl_above_ceiling(self):
        with tempfile.TemporaryDirectory() as td:
            binary = Path(td) / "nightjar"
            lib = Path(td) / "libopus.so.0"
            sdl = Path(td) / "libSDL2-2.0.so.0"
            for path in (binary, lib, sdl):
                path.write_bytes(b"\x7fELF")

            paths = package_webos.glibc_check_paths(binary, [lib], sdl)
            self.assertEqual(paths, [binary, lib, sdl])
            self.assertEqual(package_webos.glibc_check_paths(binary, [lib], None), [binary, lib])

            def per_file(cmd, **_kwargs):
                out = "GLIBC_2.28\n" if cmd[-1].endswith("libSDL2-2.0.so.0") else "GLIBC_2.18\n"
                return subprocess.CompletedProcess(cmd, 0, stdout=out, stderr="")

            with self.assertRaisesRegex(RuntimeError, r"libSDL2-2\.0\.so\.0.*GLIBC_2\.28"):
                package_webos.verify_max_glibc(paths, "2.24", runner=per_file)

    def test_rejects_missing_file_failed_readelf_and_empty_symbols(self):
        with tempfile.TemporaryDirectory() as td:
            missing = Path(td) / "does-not-exist"
            with self.assertRaisesRegex(RuntimeError, r"missing binary"):
                package_webos.verify_max_glibc([missing], "2.24", runner=_fake_runner("GLIBC_2.4\n"))

            binary = Path(td) / "nightjar"
            binary.write_bytes(b"\x7fELF")
            with self.assertRaisesRegex(RuntimeError, r"readelf -V failed"):
                package_webos.verify_max_glibc(
                    [binary], "2.24", runner=_fake_runner(returncode=1, stderr="not an ELF")
                )
            with self.assertRaisesRegex(RuntimeError, r"no GLIBC_\* symbols"):
                package_webos.verify_max_glibc([binary], "2.24", runner=_fake_runner(""))


if __name__ == "__main__":
    unittest.main()
