"""End-to-end async tests for `client/decky/main.py` Plugin methods."""

from __future__ import annotations

import asyncio
import json
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

DECKY_DIR = Path(__file__).resolve().parents[1]
if str(DECKY_DIR) not in sys.path:
    sys.path.insert(0, str(DECKY_DIR))

import main as decky_main  # noqa: E402
from nightjar_decky.config import FLATPAK_APP_ID  # noqa: E402
from nightjar_decky.flatpak import FlatpakInstall  # noqa: E402
from nightjar_decky.host_probe import HostProbeResult  # noqa: E402

SAMPLE_CERT = "-----BEGIN CERTIFICATE-----\nAQIDBA==\n-----END CERTIFICATE-----"


class PluginAsyncTests(unittest.TestCase):
    def _write_sample_config(self, home: Path) -> Path:
        cfg = home / ".var" / "app" / FLATPAK_APP_ID / "config" / "nightjar"
        cfg.mkdir(parents=True)
        (cfg / "hosts.json").write_text(
            json.dumps(
                [
                    {
                        "unique_id": "pc-uuid-1",
                        "name": "GamingPC",
                        "address": "127.0.0.1",
                        "http_port": 47989,
                        "https_port": 47984,
                        "server_certificate": SAMPLE_CERT,
                        "mac": "AA:BB:CC:DD:EE:01",
                    }
                ]
            ),
            encoding="utf-8",
        )
        return cfg

    def test_get_status_and_resume_game_flow(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            self._write_sample_config(home)
            plugin = decky_main.Plugin(home=home, env={"HOME": str(home)})
            snapshot = plugin._load_config()
            host = snapshot.hosts[0]

            fake_probe = HostProbeResult(
                host=host,
                online=True,
                paired_live=True,
                running_app_id=99,
                running_app_name="Hades II",
                running_app_uuid="hades2-uuid",
                active_address="127.0.0.1",
                transport="https",
                apps=(),
            )
            fake_install = FlatpakInstall(
                installed=True,
                version="7.4.0",
                branch="stable",
                installation="user",
            )

            with (
                mock.patch.object(decky_main, "detect_installation", return_value=fake_install),
                mock.patch.object(decky_main, "probe_hosts", return_value=[fake_probe]),
                mock.patch.object(decky_main, "probe_host", return_value=fake_probe),
                mock.patch.object(
                    decky_main,
                    "launch_flatpak",
                    return_value={
                        "ok": True,
                        "pid": 1234,
                        "argv": [
                            "flatpak",
                            "run",
                            "--branch=stable",
                            FLATPAK_APP_ID,
                            "stream",
                            "pc-uuid-1",
                            "hades2-uuid",
                        ],
                        "command": "flatpak run ...",
                        "error": None,
                    },
                ) as mock_launch,
            ):
                status = asyncio.run(plugin.get_status())
                self.assertEqual(status["config_source"], "flatpak")
                self.assertEqual(len(status["hosts"]), 1)
                self.assertEqual(status["hosts"][0]["running_app_name"], "Hades II")
                self.assertEqual(status["hosts"][0]["running_app_ref"], "hades2-uuid")

                resumed = asyncio.run(plugin.resume_game("pc-uuid-1"))
                self.assertTrue(resumed["ok"])
                self.assertTrue(resumed["resumed_directly"])
                mock_launch.assert_called_once()
                _, kwargs = mock_launch.call_args
                self.assertEqual(kwargs["host_ref"], "pc-uuid-1")
                self.assertEqual(kwargs["app_ref"], "hades2-uuid")

    def test_resume_game_falls_back_to_host_view_when_running_title_unknown(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            self._write_sample_config(home)
            plugin = decky_main.Plugin(home=home, env={"HOME": str(home)})
            host = plugin._load_config().hosts[0]

            fake_probe = HostProbeResult(
                host=host,
                online=True,
                paired_live=True,
                running_app_id=99,
                running_app_name=None,
                running_app_uuid=None,
                active_address="127.0.0.1",
                transport="http",
                apps=(),
            )
            fake_install = FlatpakInstall(installed=True, branch="stable")

            with (
                mock.patch.object(decky_main, "detect_installation", return_value=fake_install),
                mock.patch.object(decky_main, "probe_host", return_value=fake_probe),
                mock.patch.object(
                    decky_main,
                    "launch_flatpak",
                    return_value={"ok": True, "pid": 999, "argv": [], "command": "", "error": None},
                ) as mock_launch,
            ):
                resumed = asyncio.run(plugin.resume_game("pc-uuid-1"))
                self.assertTrue(resumed["ok"])
                self.assertFalse(resumed["resumed_directly"])
                _, kwargs = mock_launch.call_args
                self.assertEqual(kwargs["host_ref"], "pc-uuid-1")
                self.assertIsNone(kwargs["app_ref"])

    def test_wake_host_unknown_returns_error(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            self._write_sample_config(home)
            plugin = decky_main.Plugin(home=home, env={"HOME": str(home)})
            res = asyncio.run(plugin.wake_host("does-not-exist"))
            self.assertFalse(res["ok"])
            self.assertIn("not found", res["error"])

    def test_effective_env_overrides_root_home_from_service_environment(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            plugin = decky_main.Plugin(home=home)
            with mock.patch.dict(decky_main.os.environ, {"HOME": "/root"}, clear=False):
                env = plugin._effective_env()
            self.assertEqual(env["HOME"], str(home))

    def test_load_config_skips_display_socket_probing_and_launch_caches_install(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            self._write_sample_config(home)
            plugin = decky_main.Plugin(home=home)
            fake_install = FlatpakInstall(installed=True, version="7.4.0", branch="stable")

            with (
                mock.patch.object(
                    decky_main,
                    "build_session_env",
                    side_effect=AssertionError("config load must not probe sockets"),
                ),
                mock.patch.dict(decky_main.os.environ, {"HOME": "/root"}, clear=False),
            ):
                snapshot = plugin._load_config()
            self.assertEqual(len(snapshot.hosts), 1)

            with (
                mock.patch.object(decky_main, "build_session_env", return_value={"HOME": str(home)}),
                mock.patch.object(decky_main, "detect_installation", return_value=fake_install) as mock_detect,
                mock.patch.object(
                    decky_main,
                    "launch_flatpak",
                    return_value={"ok": True, "pid": 1, "argv": [], "command": "", "error": None},
                ),
                mock.patch.object(
                    decky_main,
                    "apply_update",
                    return_value={"ok": True, "updated": True, "error": None},
                ),
            ):
                asyncio.run(plugin.launch_host("pc-uuid-1"))
                asyncio.run(plugin.launch_host("pc-uuid-1"))
                self.assertEqual(mock_detect.call_count, 1)
                asyncio.run(plugin.apply_flatpak_update())
                asyncio.run(plugin.launch_host("pc-uuid-1"))
                self.assertEqual(mock_detect.call_count, 2)

    def test_get_launch_spec_and_managed_shortcut_persistence(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp)
            settings_dir = Path(tmp) / "plugin-settings"
            self._write_sample_config(home)
            plugin = decky_main.Plugin(
                home=home,
                env={"HOME": str(home)},
                settings_dir=settings_dir,
            )
            snapshot = plugin._load_config()
            fake_install = FlatpakInstall(installed=True, version="7.8.3", branch="stable")
            fake_probe = HostProbeResult(
                host=snapshot.hosts[0],
                online=True,
                paired_live=True,
                running_app_id=7,
                running_app_name="Hollow Knight",
                running_app_uuid="app-uuid-7",
                active_address="127.0.0.1",
                transport="https",
                apps=(),
            )

            with (
                mock.patch.object(decky_main, "detect_installation", return_value=fake_install),
                mock.patch.object(decky_main, "probe_host", return_value=fake_probe),
            ):
                saved = asyncio.run(plugin.set_managed_shortcut_id(2774512345))
                self.assertEqual(saved, {"ok": True, "app_id": 2774512345})

                launch_spec = asyncio.run(plugin.get_launch_spec("pc-uuid-1", "Hollow Knight", False))
                self.assertTrue(launch_spec["ok"])
                self.assertEqual(launch_spec["managed_app_id"], 2774512345)
                self.assertEqual(launch_spec["shortcut_name"], "Nightjar (Decky)")
                self.assertIn("stream pc-uuid-1 'Hollow Knight'", launch_spec["launch_options"])

                resume_spec = asyncio.run(plugin.get_launch_spec("pc-uuid-1", None, True))
                self.assertTrue(resume_spec["ok"])
                self.assertTrue(resume_spec["resumed_directly"])
                self.assertIn("stream pc-uuid-1 app-uuid-7", resume_spec["launch_options"])


if __name__ == "__main__":
    unittest.main()
