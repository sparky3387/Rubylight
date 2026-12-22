"""Decky Loader plugin backend entrypoint for Nightjar on SteamOS / Steam Deck."""

from __future__ import annotations

import asyncio
import logging
import os
import sys
import threading
import time
from pathlib import Path
from typing import Any, Mapping

# Ensure bundled `py_modules/` is importable when loaded directly by Decky or tests.
_PLUGIN_DIR = Path(__file__).resolve().parent
_PY_MODULES = _PLUGIN_DIR / "py_modules"
if _PY_MODULES.is_dir() and str(_PY_MODULES) not in sys.path:
    sys.path.insert(0, str(_PY_MODULES))

try:
    import decky  # type: ignore[import-not-found]
except ImportError:
    class _FallbackDecky:
        HOME = str(Path.home())
        DECKY_USER_HOME = str(Path.home())
        logger = logging.getLogger("nightjar-decky")

    decky = _FallbackDecky()

from nightjar_decky.config import ConfigSnapshot, PairedHost, load_snapshot  # noqa: E402
from nightjar_decky.flatpak import (  # noqa: E402
    FlatpakInstall,
    apply_update,
    build_session_env,
    check_update,
    detect_installation,
)
from nightjar_decky.host_probe import DEFAULT_PROBE_TIMEOUT_SECS, probe_host, probe_hosts  # noqa: E402
from nightjar_decky.launcher import (  # noqa: E402
    launch_flatpak,
    prepare_steam_launch,
    save_managed_shortcut_id,
)
from nightjar_decky.wol import send_wol  # noqa: E402


_INSTALL_CACHE_TTL_SECS = 60.0


class Plugin:
    """Decky Loader backend methods invoked from the Quick Access Panel UI."""

    def __init__(
        self,
        *,
        home: Path | None = None,
        env: dict[str, str] | None = None,
        settings_dir: Path | None = None,
    ) -> None:
        self._home = home
        self._env = env
        self._settings_dir_override = settings_dir
        self._install_lock = threading.Lock()
        self._install_cache: tuple[float, FlatpakInstall] | None = None

    async def _main(self) -> None:
        decky.logger.info("Nightjar Decky plugin loaded")

    async def _unload(self) -> None:
        decky.logger.info("Nightjar Decky plugin unloaded")

    async def _uninstall(self) -> None:
        decky.logger.info("Nightjar Decky plugin uninstalled")

    def _effective_settings_dir(self) -> Path | None:
        if self._settings_dir_override is not None:
            return self._settings_dir_override
        raw = getattr(decky, "DECKY_PLUGIN_SETTINGS_DIR", None)
        if raw:
            return Path(str(raw))
        return None

    def _effective_home(self) -> Path:
        if self._home is not None:
            return self._home
        user_home = getattr(decky, "DECKY_USER_HOME", None) or getattr(decky, "HOME", None)
        return Path(user_home) if user_home else Path.home()

    def _config_env(self) -> dict[str, str]:
        """Lightweight environment for config reads without probing display sockets."""
        if self._env is not None:
            return dict(self._env)
        env = dict(os.environ)
        env["HOME"] = str(self._effective_home())
        return env

    def _effective_env(self) -> dict[str, str]:
        if self._env is not None:
            return dict(self._env)
        user_name = getattr(decky, "DECKY_USER", None) or getattr(decky, "USER", None)
        return build_session_env(
            user_home=self._effective_home(),
            user_name=user_name,
            base_env=os.environ,
        )

    def _load_config(self) -> ConfigSnapshot:
        return load_snapshot(home=self._effective_home(), env=self._config_env())

    def _detect_installation_cached(
        self,
        env: Mapping[str, str],
        *,
        force_refresh: bool = False,
    ) -> FlatpakInstall:
        now = time.monotonic()
        if not force_refresh:
            with self._install_lock:
                if self._install_cache is not None:
                    cached_at, cached = self._install_cache
                    if cached.installed and now - cached_at < _INSTALL_CACHE_TTL_SECS:
                        return cached
        install = detect_installation(env=env)
        with self._install_lock:
            self._install_cache = (time.monotonic(), install) if install.installed else None
        return install

    def _invalidate_install_cache(self) -> None:
        with self._install_lock:
            self._install_cache = None

    def _find_host(self, snapshot: ConfigSnapshot, host_ref: str) -> PairedHost | None:
        needle = host_ref.strip()
        if not needle:
            return None
        for host in snapshot.hosts:
            if host.unique_id and host.unique_id == needle:
                return host
        lower = needle.lower()
        for host in snapshot.hosts:
            if (
                host.display_name.lower() == lower
                or host.name.lower() == lower
                or host.address.lower() == lower
            ):
                return host
        return None

    async def get_status(self) -> dict[str, Any]:
        """Return Nightjar config state, Flatpak info, and live paired host statuses."""
        return await asyncio.to_thread(self._get_status_sync)

    def _get_status_sync(self) -> dict[str, Any]:
        snapshot = self._load_config()
        install: FlatpakInstall = self._detect_installation_cached(
            self._effective_env(),
            force_refresh=True,
        )
        probed = probe_hosts(
            snapshot.hosts,
            snapshot.identity,
            timeout=DEFAULT_PROBE_TIMEOUT_SECS,
        )
        return {
            "config_dir": str(snapshot.config_dir) if snapshot.config_dir else None,
            "config_source": snapshot.source,
            "has_identity": snapshot.identity is not None,
            "total_hosts": snapshot.total_hosts,
            "flatpak": install.to_dict(),
            "hosts": [item.to_dict() for item in probed],
        }

    async def get_hosts(self) -> dict[str, Any]:
        """Refresh live host reachability and running game state."""
        return await asyncio.to_thread(self._get_hosts_sync)

    def _get_hosts_sync(self) -> dict[str, Any]:
        snapshot = self._load_config()
        probed = probe_hosts(
            snapshot.hosts,
            snapshot.identity,
            timeout=DEFAULT_PROBE_TIMEOUT_SECS,
        )
        return {
            "config_dir": str(snapshot.config_dir) if snapshot.config_dir else None,
            "config_source": snapshot.source,
            "total_hosts": snapshot.total_hosts,
            "hosts": [item.to_dict() for item in probed],
        }

    async def wake_host(self, host_id: str) -> dict[str, Any]:
        """Send Wake-on-LAN magic packets to a paired host."""
        return await asyncio.to_thread(self._wake_host_sync, host_id)

    def _wake_host_sync(self, host_id: str) -> dict[str, Any]:
        snapshot = self._load_config()
        host = self._find_host(snapshot, host_id)
        if host is None:
            return {
                "ok": False,
                "macs": [],
                "packets_sent": 0,
                "error": f"Paired host {host_id!r} was not found in Nightjar's config.",
            }
        return send_wol(host)

    async def launch_host(
        self,
        host_id: str | None = None,
        app_name: str | None = None,
    ) -> dict[str, Any]:
        """Launch Nightjar Flatpak (launcher, a PC's library, or directly into an app)."""
        return await asyncio.to_thread(self._launch_host_sync, host_id, app_name)

    def _launch_host_sync(
        self,
        host_id: str | None = None,
        app_name: str | None = None,
    ) -> dict[str, Any]:
        env = self._effective_env()
        install = self._detect_installation_cached(env)
        host_ref: str | None = None
        if host_id and host_id.strip():
            snapshot = self._load_config()
            matched = self._find_host(snapshot, host_id)
            host_ref = matched.cli_ref if matched is not None else host_id.strip()
        return launch_flatpak(
            host_ref=host_ref,
            app_ref=app_name,
            install=install,
            env=env,
        )

    async def resume_game(
        self,
        host_id: str,
        app_name: str | None = None,
    ) -> dict[str, Any]:
        """Resume the currently running game on a paired host in Nightjar Flatpak."""
        return await asyncio.to_thread(self._resume_game_sync, host_id, app_name)

    def _resume_game_sync(
        self,
        host_id: str,
        app_name: str | None = None,
    ) -> dict[str, Any]:
        snapshot = self._load_config()
        host = self._find_host(snapshot, host_id)
        if host is None:
            return {
                "ok": False,
                "pid": None,
                "argv": [],
                "command": "",
                "error": f"Paired host {host_id!r} was not found in Nightjar's config.",
            }

        target_app = app_name.strip() if app_name and app_name.strip() else None
        if target_app is None:
            result = probe_host(host, snapshot.identity, timeout=DEFAULT_PROBE_TIMEOUT_SECS)
            if not result.online:
                return {
                    "ok": False,
                    "pid": None,
                    "argv": [],
                    "command": "",
                    "error": f"{host.display_name} is offline.",
                }
            if result.running_app_id <= 0:
                return {
                    "ok": False,
                    "pid": None,
                    "argv": [],
                    "command": "",
                    "error": f"No game is currently running on {host.display_name}.",
                }
            target_app = result.running_app_ref

        env = self._effective_env()
        install = self._detect_installation_cached(env)
        launched = launch_flatpak(
            host_ref=host.cli_ref,
            app_ref=target_app,
            install=install,
            env=env,
        )
        launched["resumed_directly"] = target_app is not None
        return launched

    async def get_launch_spec(
        self,
        host_id: str | None = None,
        app_name: str | None = None,
        resume: bool = False,
    ) -> dict[str, Any]:
        """Return executable and arguments for a Steam-managed launch in Game Mode."""
        return await asyncio.to_thread(self._get_launch_spec_sync, host_id, app_name, resume)

    def _get_launch_spec_sync(
        self,
        host_id: str | None = None,
        app_name: str | None = None,
        resume: bool = False,
    ) -> dict[str, Any]:
        host_ref: str | None = None
        target_app = app_name.strip() if app_name and app_name.strip() else None
        if resume:
            if not host_id or not host_id.strip():
                return prepare_steam_launch(
                    install=FlatpakInstall(installed=False, error="Paired host was not specified."),
                    settings_dir=self._effective_settings_dir(),
                )
            snapshot = self._load_config()
            host = self._find_host(snapshot, host_id)
            if host is None:
                return {
                    **prepare_steam_launch(
                        install=FlatpakInstall(
                            installed=False,
                            error=f"Paired host {host_id!r} was not found in Nightjar's config.",
                        ),
                        settings_dir=self._effective_settings_dir(),
                    ),
                    "resumed_directly": False,
                }
            if target_app is None:
                result = probe_host(host, snapshot.identity, timeout=DEFAULT_PROBE_TIMEOUT_SECS)
                if not result.online:
                    return {
                        **prepare_steam_launch(
                            install=FlatpakInstall(
                                installed=False,
                                error=f"{host.display_name} is offline.",
                            ),
                            settings_dir=self._effective_settings_dir(),
                        ),
                        "resumed_directly": False,
                    }
                if result.running_app_id <= 0:
                    return {
                        **prepare_steam_launch(
                            install=FlatpakInstall(
                                installed=False,
                                error=f"No game is currently running on {host.display_name}.",
                            ),
                            settings_dir=self._effective_settings_dir(),
                        ),
                        "resumed_directly": False,
                    }
                target_app = result.running_app_ref
            host_ref = host.cli_ref
        elif host_id and host_id.strip():
            snapshot = self._load_config()
            matched = self._find_host(snapshot, host_id)
            host_ref = matched.cli_ref if matched is not None else host_id.strip()

        env = self._effective_env()
        install = self._detect_installation_cached(env)
        spec = prepare_steam_launch(
            host_ref=host_ref,
            app_ref=target_app,
            install=install,
            settings_dir=self._effective_settings_dir(),
        )
        if resume:
            spec["resumed_directly"] = target_app is not None
        return spec

    async def set_managed_shortcut_id(self, app_id: int | None = None) -> dict[str, Any]:
        """Persist or clear the AppID of Nightjar Decky's own managed Steam shortcut."""
        saved = await asyncio.to_thread(
            save_managed_shortcut_id,
            self._effective_settings_dir(),
            app_id,
        )
        return {"ok": saved, "app_id": app_id}

    async def check_flatpak_update(self) -> dict[str, Any]:
        """Check whether an update is available for Nightjar's Flatpak."""
        return await asyncio.to_thread(check_update, env=self._effective_env())

    def _apply_flatpak_update_sync(self) -> dict[str, Any]:
        try:
            return apply_update(env=self._effective_env())
        finally:
            self._invalidate_install_cache()

    async def apply_flatpak_update(self) -> dict[str, Any]:
        """Install an available Nightjar Flatpak update non-interactively."""
        return await asyncio.to_thread(self._apply_flatpak_update_sync)
