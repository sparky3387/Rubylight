#!/usr/bin/env python3
"""Regression tests for the Nightjar iOS update source."""

from pathlib import Path
import plistlib
import tempfile
import unittest
import zipfile

from gen_ios_source import build_source


class IosSourceTest(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.ipa = Path(tmp.name) / "nightjar-ios-8.0.1-arm64.ipa"
        self.info = {
            "CFBundleIdentifier": "io.github.ramazankara.nightjar.ios",
            "CFBundleSupportedPlatforms": ["iPhoneOS"],
            "CFBundleShortVersionString": "8.0.1",
            "CFBundleVersion": "301",
            "MinimumOSVersion": "16.2",
            "NSLocalNetworkUsageDescription": "Find a PC",
            "NSMicrophoneUsageDescription": "Forward microphone",
            "NSCameraUsageDescription": "Scan a code",
            "NSPhotoLibraryUsageDescription": "Additional permission",
        }

    def source(self, version="8.0.1", extra=None):
        with zipfile.ZipFile(self.ipa, "w") as archive:
            archive.writestr("Payload/Nightjar.app/Info.plist", plistlib.dumps(self.info, fmt=plistlib.FMT_BINARY))
            if extra:
                archive.writestr(extra, b"")
        return build_source(self.ipa, version, "RamazanKara/nightjar", "2026-12-21")

    def test_device_metadata_matches_the_archive_and_release(self):
        source = self.source()
        app, = source["apps"]
        release, = app["versions"]
        self.assertEqual(app["bundleIdentifier"], self.info["CFBundleIdentifier"])
        self.assertEqual(release["buildVersion"], "301")
        self.assertEqual(release["minOSVersion"], "16.2")
        self.assertEqual(release["date"], "2026-12-21")
        self.assertEqual(release["size"], self.ipa.stat().st_size)
        self.assertEqual(release["downloadURL"],
                         "https://github.com/RamazanKara/nightjar/releases/download/v8.0.1/" + self.ipa.name)
        self.assertEqual(app["downloadURL"], release["downloadURL"])
        self.assertTrue(source["sourceURL"].endswith("/latest/download/nightjar-source.json"))
        self.assertEqual(app["appPermissions"]["privacy"],
                         {k: v for k, v in self.info.items() if k.endswith("UsageDescription")})

    def test_rejects_mismatched_or_incomplete_packages(self):
        for extra in ("Payload/Other.app/Info.plist", "Payload/Nightjar.app/PlugIns/Widget.appex/Info.plist"):
            with self.subTest(extra=extra), self.assertRaises(ValueError):
                self.source(extra=extra)
        for key, value in [
            ("CFBundleIdentifier", "other"),
            ("CFBundleSupportedPlatforms", ["iPhoneSimulator"]),
            ("CFBundleShortVersionString", "8.0.0"),
            ("CFBundleVersion", ""),
            ("MinimumOSVersion", ""),
            ("NSCameraUsageDescription", ""),
        ]:
            with self.subTest(key=key):
                original = self.info[key]
                self.info[key] = value
                with self.assertRaises(ValueError):
                    self.source()
                self.info[key] = original
        with self.assertRaises(ValueError):
            self.source("8.0.1-rc.1")
        with self.assertRaises(ValueError):
            self.source("8.0.2")


if __name__ == "__main__":
    unittest.main()
