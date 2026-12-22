"""Detached Flatpak launcher for starting or resuming Nightjar from SteamOS Quick Access."""

from __future__ import annotations

import json
import os
import subprocess
import threading
from pathlib import Path
from typing import Any, Callable, Mapping

from ._compat import shlex_join
from .flatpak import (
    FlatpakInstall,
    build_launch_argv,
    build_steam_shortcut_spec,
    clean_subprocess_env,
)

PopenFactory = Callable[..., Any]

MANAGED_SHORTCUT_NAME = "Nightjar (Decky)"
_MANAGED_SHORTCUT_FILE = "managed_shortcut.json"


def _managed_shortcut_path(settings_dir: Path | str | None) -> Path | None:
    if settings_dir is None:
        return None
    text = str(settings_dir).strip()
    if not text:
        return None
    return Path(text) / _MANAGED_SHORTCUT_FILE


def load_managed_shortcut_id(settings_dir: Path | str | None) -> int | None:
    """Return the persisted Decky-managed Steam shortcut AppID, if valid."""
    path = _managed_shortcut_path(settings_dir)
    if path is None or not path.is_file():
        return None
    try:
        payload = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    if not isinstance(payload, Mapping):
        return None
    raw = payload.get("app_id")
    if isinstance(raw, bool) or not isinstance(raw, int) or raw <= 0 or raw > 0xFFFFFFFF:
        return None
    return raw


def save_managed_shortcut_id(settings_dir: Path | str | None, app_id: int | None) -> bool:
    """Persist or clear the dedicated Decky-managed Steam shortcut AppID."""
    path = _managed_shortcut_path(settings_dir)
    if path is None:
        return False
    if app_id is None:
        try:
            path.unlink(missing_ok=True)
            return True
        except OSError:
            return False
    if isinstance(app_id, bool) or not isinstance(app_id, int) or app_id <= 0 or app_id > 0xFFFFFFFF:
        return False
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(
            json.dumps({"app_id": app_id}, sort_keys=True) + "\n",
            encoding="utf-8",
        )
        return True
    except OSError:
        return False


def prepare_steam_launch(
    host_ref: str | None = None,
    app_ref: str | None = None,
    *,
    install: FlatpakInstall | None = None,
    settings_dir: Path | str | None = None,
    flatpak_bin: str | None = None,
) -> dict[str, Any]:
    """Build a Steam-managed launch specification without altering existing user shortcuts."""
    if install is not None and not install.installed:
        return {
            "ok": False,
            "shortcut_name": MANAGED_SHORTCUT_NAME,
            "exe": "",
            "start_dir": "",
            "launch_options": "",
            "argv": [],
            "command": "",
            "managed_app_id": load_managed_shortcut_id(settings_dir),
            "host": host_ref,
            "app": app_ref,
            "error": install.error or "Nightjar Flatpak is not installed",
        }
    branch = install.branch if install is not None else None
    spec = build_steam_shortcut_spec(
        host_ref=host_ref,
        app_ref=app_ref,
        branch=branch,
        flatpak_bin=flatpak_bin,
        shortcut_name=MANAGED_SHORTCUT_NAME,
    )
    return {
        "ok": True,
        **spec,
        "managed_app_id": load_managed_shortcut_id(settings_dir),
        "host": host_ref,
        "app": app_ref,
        "error": None,
    }


def _reap_child(proc: Any) -> None:
    """Wait on a detached child process in a daemon thread so it never lingers as a zombie."""
    wait = getattr(proc, "wait", None)
    if not callable(wait):
        return

    def _wait() -> None:
        try:
            wait()
        except Exception:
            pass

    threading.Thread(
        target=_wait,
        name="nightjar-flatpak-reap",
        daemon=True,
    ).start()


def launch_flatpak(
    host_ref: str | None = None,
    app_ref: str | None = None,
    *,
    install: FlatpakInstall | None = None,
    flatpak_bin: str = "flatpak",
    popen: PopenFactory = subprocess.Popen,
    env: Mapping[str, str] | None = None,
) -> dict[str, Any]:
    """Spawn Nightjar Flatpak detached without blocking Decky's event loop."""
    if install is not None and not install.installed:
        return {
            "ok": False,
            "pid": None,
            "argv": [],
            "command": "",
            "error": install.error or "Nightjar Flatpak is not installed",
        }

    branch = install.branch if install is not None else None
    argv = build_launch_argv(
        host_ref=host_ref,
        app_ref=app_ref,
        branch=branch,
        flatpak_bin=flatpak_bin,
    )
    clean_env = clean_subprocess_env(env)
    if (clean_env.get("GAMESCOPE_WAYLAND_DISPLAY") or "").strip():
        # Game Mode: keep Flatpak off every Wayland socket (its wayland-0 autodiscovery
        # would bind gamescope's wlserver or a stale desktop socket and the window would
        # never be shown) and put Nightjar on gamescope's Xwayland like a Steam game
        # (nightjar#340).
        insert_at = argv.index("run") + 1 if "run" in argv else 1
        argv[insert_at:insert_at] = ["--nosocket=wayland", "--socket=x11"]
    kwargs: dict[str, Any] = {
        "env": clean_env,
        "stdin": subprocess.DEVNULL,
        "stdout": subprocess.DEVNULL,
        "stderr": subprocess.DEVNULL,
    }
    if os.name == "posix":
        kwargs["start_new_session"] = True

    try:
        proc = popen(argv, **kwargs)
    except FileNotFoundError:
        return {
            "ok": False,
            "pid": None,
            "argv": argv,
            "command": shlex_join(argv),
            "error": "flatpak binary not found",
        }
    except OSError as exc:
        return {
            "ok": False,
            "pid": None,
            "argv": argv,
            "command": shlex_join(argv),
            "error": str(exc),
        }

    _reap_child(proc)

    return {
        "ok": True,
        "pid": getattr(proc, "pid", None),
        "argv": argv,
        "command": shlex_join(argv),
        "error": None,
    }
