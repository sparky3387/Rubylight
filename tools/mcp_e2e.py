"""Isolated MCP E2E run-manifest manager, idle guard, and smoke runner.

usage: python3 tools/mcp_e2e.py manifest create --out PATH [--profile-dir DIR] [...]
       python3 tools/mcp_e2e.py manifest validate PATH
       python3 tools/mcp_e2e.py check-idle
       python3 tools/mcp_e2e.py smoke --manifest PATH [--staged-path PATH] [--install-dir DIR] [--expect-stopped] [--json]

Integrates with Rubylight's isolated-host safety conventions:
- Run manifests mark `isolated: true`, stay off installed config directories and
  default service ports, and record only test-owned host/client PIDs.
- `check-idle` delegates to `rust/release/e2e_host.installed_idle()` on Windows.
- `smoke` runs `rubylight-mcp --doctor --manifest <path>` exactly once, checks
  teardown state, and preserves exit code 3 (AMD video-engine hang) with an
  immediate stop and zero retries.
"""
from __future__ import annotations

import argparse
import ctypes
import dataclasses
import datetime
import importlib.util
import json
import os
import pathlib
import subprocess
import sys
import tempfile
import uuid

ROOT = pathlib.Path(__file__).resolve().parents[1]
TOOLS_DIR = pathlib.Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import mcp as mcp_tool  # noqa: E402

MANIFEST_SCHEMA_VERSION = 1
EXIT_GPU_HANG = 3

# Default isolated loopback test ports (matching `.agents/skills/isolated-e2e/SKILL.md`: 48518-48599).
ISOLATED_PORT_MIN = 48518
ISOLATED_PORT_MAX = 48599

# Canonical Rubylight host port offsets relative to `--port` (`http`),
# matching `butterpollo_config::config::Ports::from_base` in `rust/core/config/src/config/types.rs`.
HOST_PORT_OFFSETS: dict[str, int] = {
    'https': -5,
    'http': 0,
    'web': 1,
    'guest': 2,
    'video': 9,
    'control': 10,
    'audio': 11,
    'mic': 13,
    'rtsp': 21,
}

DEFAULT_ISOLATED_BASE_PORT = 48523


def derive_host_ports(base_port: int) -> dict[str, int]:
    """Derive all Rubylight host service ports from `--port` (`http`) matching `Ports::from_base`."""
    return {name: base_port + offset for name, offset in HOST_PORT_OFFSETS.items()}


DEFAULT_ISOLATED_PORTS: dict[str, int] = derive_host_ports(DEFAULT_ISOLATED_BASE_PORT)

# Ports owned by an installed Rubylight/Sunshine service (base 47989). Isolated manifests must never bind these.
INSTALLED_DEFAULT_PORTS = frozenset(range(47984, 47992)) | frozenset({47998, 47999, 48000, 48002, 48010})

REQUIRED_MANIFEST_FIELDS = (
    'run_id',
    'build_sha',
    'created_utc',
    'profile_dir',
    'host_pid',
    'host_exe',
    'host_pipe',
    'client_pid',
    'client_exe',
    'client_pipe',
    'ports',
    'isolated',
)


@dataclasses.dataclass
class RunManifest:
    """Structured ownership manifest for an isolated MCP E2E candidate run."""

    run_id: str
    build_sha: str
    created_utc: str
    profile_dir: str
    host_pid: int | None
    host_exe: str | None
    host_pipe: str | None
    client_pid: int | None
    client_exe: str | None
    client_pipe: str | None
    ports: dict[str, int]
    isolated: bool = True
    schema_version: int = MANIFEST_SCHEMA_VERSION
    host_started_unix_ms: int | None = None
    host_launch_args: list[str] = dataclasses.field(default_factory=list)
    client_started_unix_ms: int | None = None
    client_launch_args: list[str] = dataclasses.field(default_factory=list)

    def to_dict(self) -> dict[str, object]:
        return dataclasses.asdict(self)


def utc_now_iso() -> str:
    return datetime.datetime.now(datetime.timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')


def detect_build_sha(root: pathlib.Path = ROOT) -> str:
    try:
        out = subprocess.run(
            ['git', '-C', str(root), 'rev-parse', '--short=12', 'HEAD'],
            capture_output=True,
            text=True,
            encoding='utf-8',
            check=False,
        )
        if out.returncode == 0 and out.stdout.strip():
            return out.stdout.strip()
    except OSError:
        pass
    return 'unknown'


def _norm_posix_lower(path_text: str) -> str:
    return path_text.replace('\\', '/').rstrip('/').lower()


def is_installed_profile_dir(path_text: str) -> bool:
    """Return True if `path_text` points at or inside the installed Butterpollo config tree."""
    norm = _norm_posix_lower(path_text)
    marker = 'programdata/butterpollo/config'
    return norm.endswith('/' + marker) or norm == marker or ('/' + marker + '/') in norm or norm.startswith(marker + '/')


def _is_valid_optional_pid(value: object) -> bool:
    if value is None:
        return True
    return isinstance(value, int) and not isinstance(value, bool) and value > 0


def _is_valid_optional_str(value: object) -> bool:
    if value is None:
        return True
    return isinstance(value, str) and bool(value.strip())


def validate_manifest(data: object) -> list[str]:
    """Validate a RunManifest dictionary. Returns a list of error messages (empty if valid)."""
    errors: list[str] = []
    if not isinstance(data, dict):
        return ['manifest must be a JSON object']

    for key in REQUIRED_MANIFEST_FIELDS:
        if key not in data:
            errors.append(f'missing required field: {key}')
    if errors:
        return errors

    if data['isolated'] is not True:
        errors.append('manifest must set "isolated": true')

    for str_key in ('run_id', 'build_sha', 'created_utc', 'profile_dir'):
        val = data[str_key]
        if not isinstance(val, str) or not val.strip():
            errors.append(f'field "{str_key}" must be a non-empty string')

    profile_dir = data['profile_dir']
    if isinstance(profile_dir, str) and profile_dir.strip() and is_installed_profile_dir(profile_dir):
        errors.append(f'profile_dir must not point to the installed service config: {profile_dir}')

    for pid_key in ('host_pid', 'client_pid'):
        if not _is_valid_optional_pid(data[pid_key]):
            errors.append(f'field "{pid_key}" must be null or a positive integer PID')

    for opt_str_key in ('host_exe', 'host_pipe', 'client_exe', 'client_pipe'):
        if not _is_valid_optional_str(data[opt_str_key]):
            errors.append(f'field "{opt_str_key}" must be null or a non-empty string')

    for ts_key in ('host_started_unix_ms', 'client_started_unix_ms'):
        if ts_key in data and not _is_valid_optional_pid(data[ts_key]):
            errors.append(f'field "{ts_key}" must be null or a positive integer timestamp in ms')

    for args_key in ('host_launch_args', 'client_launch_args'):
        if args_key in data:
            val = data[args_key]
            if not isinstance(val, list) or any(not isinstance(item, str) or not item.strip() for item in val):
                errors.append(f'field "{args_key}" must be a list of non-empty strings')

    ports = data['ports']
    if not isinstance(ports, dict) or not ports:
        errors.append('field "ports" must be a non-empty object mapping service names to ports')
    else:
        valid_ports: dict[str, int] = {}
        for name, port in ports.items():
            if not isinstance(name, str) or not name.strip():
                errors.append(f'port entry name must be a non-empty string: {name!r}')
                continue
            if not isinstance(port, int) or isinstance(port, bool) or not (1 <= port <= 65535):
                errors.append(f'port "{name}" must be an integer in 1..65535 (got {port!r})')
                continue
            if port in INSTALLED_DEFAULT_PORTS:
                errors.append(f'port "{name}"={port} collides with installed Rubylight default service port')
                continue
            if not (ISOLATED_PORT_MIN <= port <= ISOLATED_PORT_MAX):
                errors.append(
                    f'port "{name}"={port} is outside the isolated port range '
                    f'{ISOLATED_PORT_MIN}..={ISOLATED_PORT_MAX}'
                )
                continue
            valid_ports[name] = port

        inferred_base: int | None = None
        if 'http' in valid_ports:
            inferred_base = valid_ports['http']
        else:
            for svc, offset in HOST_PORT_OFFSETS.items():
                if svc in valid_ports:
                    inferred_base = valid_ports[svc] - offset
                    break

        if inferred_base is not None:
            for svc, offset in HOST_PORT_OFFSETS.items():
                derived = inferred_base + offset
                if derived in INSTALLED_DEFAULT_PORTS:
                    errors.append(
                        f'host base port {inferred_base} derives "{svc}"={derived} which collides '
                        'with installed Rubylight default service port'
                    )
                elif not (ISOLATED_PORT_MIN <= derived <= ISOLATED_PORT_MAX):
                    errors.append(
                        f'host base port {inferred_base} derives "{svc}"={derived} outside the '
                        f'isolated port range {ISOLATED_PORT_MIN}..={ISOLATED_PORT_MAX}'
                    )
                if svc in valid_ports and valid_ports[svc] != derived:
                    errors.append(
                        f'port "{svc}"={valid_ports[svc]} is inconsistent with host base port '
                        f'{inferred_base} (expected {derived} = base {offset:+d})'
                    )

    return errors


def load_manifest(path: pathlib.Path) -> dict[str, object]:
    """Load and validate a RunManifest JSON file, raising ValueError on invalid content."""
    raw = json.loads(path.read_text(encoding='utf-8'))
    errors = validate_manifest(raw)
    if errors:
        raise ValueError(f'invalid manifest {path}: ' + '; '.join(errors))
    return raw


def probe_process_started_unix_ms(pid: int) -> int | None:
    """Probe the OS process creation timestamp for `pid` in Unix milliseconds.

    Returns `None` when `pid` is invalid, exited/zombie, inaccessible, or on an
    unsupported platform.
    """
    if not isinstance(pid, int) or isinstance(pid, bool) or pid <= 0:
        return None
    if os.name == 'nt':
        from ctypes import wintypes

        class _FILETIME(ctypes.Structure):
            _fields_ = [
                ('dwLowDateTime', wintypes.DWORD),
                ('dwHighDateTime', wintypes.DWORD),
            ]

        kernel = ctypes.WinDLL('kernel32', use_last_error=True)
        kernel.OpenProcess.restype = wintypes.HANDLE
        kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        kernel.GetProcessTimes.restype = wintypes.BOOL
        kernel.GetProcessTimes.argtypes = [
            wintypes.HANDLE,
            ctypes.POINTER(_FILETIME),
            ctypes.POINTER(_FILETIME),
            ctypes.POINTER(_FILETIME),
            ctypes.POINTER(_FILETIME),
        ]
        kernel.CloseHandle.argtypes = [wintypes.HANDLE]
        handle = kernel.OpenProcess(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
        if not handle:
            return None
        try:
            creation = _FILETIME()
            exit_time = _FILETIME()
            kernel_time = _FILETIME()
            user_time = _FILETIME()
            if not kernel.GetProcessTimes(
                handle,
                ctypes.byref(creation),
                ctypes.byref(exit_time),
                ctypes.byref(kernel_time),
                ctypes.byref(user_time),
            ):
                return None
            ft = (creation.dwHighDateTime << 32) | creation.dwLowDateTime
            unix_100ns = ft - 116444736000000000
            if unix_100ns <= 0:
                return None
            started_ms = unix_100ns // 10000
            return started_ms if started_ms > 0 else None
        finally:
            kernel.CloseHandle(handle)

    if sys.platform.startswith('linux'):
        try:
            stat_text = pathlib.Path(f'/proc/{pid}/stat').read_text(encoding='utf-8', errors='replace')
            close_idx = stat_text.rfind(')')
            if close_idx < 0:
                return None
            fields = stat_text[close_idx + 1:].split()
            # Field 3 (state) is index 0; field 22 (starttime ticks) is index 19.
            if len(fields) < 20 or fields[0] == 'Z':
                return None
            start_ticks = int(fields[19])
            clk_tck = os.sysconf('SC_CLK_TCK')
            if not isinstance(clk_tck, int) or clk_tck <= 0:
                return None
            btime: int | None = None
            for line in pathlib.Path('/proc/stat').read_text(encoding='utf-8', errors='replace').splitlines():
                if line.startswith('btime '):
                    btime = int(line.split()[1])
                    break
            if btime is None or btime <= 0:
                return None
            started_ms = btime * 1000 + (start_ticks * 1000) // clk_tck
            return started_ms if started_ms > 0 else None
        except (OSError, ValueError, IndexError):
            return None

    return None


def create_manifest(
    profile_dir: str | pathlib.Path | None = None,
    run_id: str | None = None,
    build_sha: str | None = None,
    host_pid: int | None = None,
    host_exe: str | None = None,
    host_pipe: str | None = None,
    client_pid: int | None = None,
    client_exe: str | None = None,
    client_pipe: str | None = None,
    ports: dict[str, int] | None = None,
    host_started_unix_ms: int | None = None,
    host_launch_args: list[str] | None = None,
    client_started_unix_ms: int | None = None,
    client_launch_args: list[str] | None = None,
) -> RunManifest:
    """Create a validated isolated RunManifest object."""
    rid = run_id or f'mcp-{uuid.uuid4().hex[:12]}'
    prof = (
        str(pathlib.Path(profile_dir).expanduser().resolve())
        if profile_dir is not None
        else str((pathlib.Path(tempfile.gettempdir()) / f'rubylight-mcp-{rid}' / 'config').resolve())
    )
    if host_pid is not None and host_started_unix_ms is None:
        host_started_unix_ms = probe_process_started_unix_ms(host_pid)
    if client_pid is not None and client_started_unix_ms is None:
        client_started_unix_ms = probe_process_started_unix_ms(client_pid)
    manifest = RunManifest(
        run_id=rid,
        build_sha=build_sha or detect_build_sha(),
        created_utc=utc_now_iso(),
        profile_dir=prof,
        host_pid=host_pid,
        host_exe=str(pathlib.Path(host_exe).expanduser().resolve()) if host_exe else None,
        host_pipe=host_pipe,
        client_pid=client_pid,
        client_exe=str(pathlib.Path(client_exe).expanduser().resolve()) if client_exe else None,
        client_pipe=client_pipe,
        ports=dict(DEFAULT_ISOLATED_PORTS if ports is None else ports),
        isolated=True,
        host_started_unix_ms=host_started_unix_ms,
        host_launch_args=list(host_launch_args or []),
        client_started_unix_ms=client_started_unix_ms,
        client_launch_args=list(client_launch_args or []),
    )
    errors = validate_manifest(manifest.to_dict())
    if errors:
        raise ValueError('invalid manifest parameters: ' + '; '.join(errors))
    return manifest


def write_manifest(manifest: RunManifest, out_path: pathlib.Path) -> pathlib.Path:
    """Write a RunManifest JSON file atomically with LF line endings."""
    out_path = out_path.expanduser().resolve()
    data = manifest.to_dict()
    errors = validate_manifest(data)
    if errors:
        raise ValueError('refusing to write invalid manifest: ' + '; '.join(errors))
    out_path.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix='.run-manifest-', suffix='.tmp', dir=out_path.parent)
    tmp_path = pathlib.Path(tmp_name)
    try:
        with os.fdopen(fd, 'w', encoding='utf-8', newline='\n') as handle:
            json.dump(data, handle, indent=2)
            handle.write('\n')
        os.replace(tmp_path, out_path)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise
    return out_path


def is_pid_owned(manifest: dict[str, object], pid: int) -> bool:
    """Return True only when `pid` is explicitly owned by an isolated manifest."""
    if manifest.get('isolated') is not True:
        return False
    if not isinstance(pid, int) or isinstance(pid, bool) or pid <= 0:
        return False
    owned = {manifest.get('host_pid'), manifest.get('client_pid')}
    return pid in owned


def is_pid_alive(pid: int) -> bool:
    """Best-effort cross-platform check for whether `pid` is currently running."""
    if not isinstance(pid, int) or isinstance(pid, bool) or pid <= 0:
        return False
    if os.name == 'nt':
        from ctypes import wintypes

        kernel = ctypes.WinDLL('kernel32', use_last_error=True)
        kernel.OpenProcess.restype = wintypes.HANDLE
        kernel.OpenProcess.argtypes = [wintypes.DWORD, wintypes.BOOL, wintypes.DWORD]
        kernel.GetExitCodeProcess.argtypes = [wintypes.HANDLE, ctypes.POINTER(wintypes.DWORD)]
        kernel.CloseHandle.argtypes = [wintypes.HANDLE]
        handle = kernel.OpenProcess(0x1000, False, pid)  # PROCESS_QUERY_LIMITED_INFORMATION
        if not handle:
            return ctypes.get_last_error() == 5  # ERROR_ACCESS_DENIED => alive
        try:
            code = wintypes.DWORD()
            if not kernel.GetExitCodeProcess(handle, ctypes.byref(code)):
                return True
            return code.value == 259  # STILL_ACTIVE
        finally:
            kernel.CloseHandle(handle)
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    return True


def owned_live_pids(manifest: dict[str, object], alive_fn=None) -> list[int]:
    """Return any manifest-owned PIDs that are still running."""
    check_alive = is_pid_alive if alive_fn is None else alive_fn
    live: list[int] = []
    for key in ('host_pid', 'client_pid'):
        pid = manifest.get(key)
        if isinstance(pid, int) and not isinstance(pid, bool) and pid > 0 and check_alive(pid):
            live.append(pid)
    return live


def check_installed_idle(platform: str | None = None, root: pathlib.Path = ROOT) -> tuple[bool, str]:
    """Check whether the installed Windows Rubylight host is idle via `e2e_host.installed_idle()`."""
    plat = sys.platform if platform is None else platform
    if plat != 'win32':
        return True, 'skipped: installed Rubylight service check applies on Windows only'
    release_dir = root / 'rust' / 'release'
    e2e_host_path = release_dir / 'e2e_host.py'
    if not e2e_host_path.is_file():
        return False, f'missing {e2e_host_path}'
    sys.path.insert(0, str(release_dir))
    try:
        spec = importlib.util.spec_from_file_location('rubylight_e2e_host', e2e_host_path)
        if spec is None or spec.loader is None:
            return False, f'failed to load {e2e_host_path}'
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        mod.installed_idle()
    except AssertionError as exc:
        return False, f'installed host is busy: {exc}'
    except Exception as exc:  # pragma: no cover - defensive on Windows environment errors
        return False, f'installed idle check failed: {exc}'
    finally:
        if sys.path and sys.path[0] == str(release_dir):
            sys.path.pop(0)
    return True, 'installed host is idle'


def _invoke_doctor(cmd: list[str], runner, emit_json: bool) -> tuple[int, str]:
    """Execute `--doctor` via `subprocess.run` or a test runner and return `(rc, stdout)`."""
    if runner is None:
        completed = subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            encoding='utf-8',
            errors='replace',
            check=False,
        )
        if completed.stderr:
            sys.stderr.write(completed.stderr)
            sys.stderr.flush()
        if emit_json and completed.stdout:
            sys.stdout.write(completed.stdout)
            sys.stdout.flush()
        return int(completed.returncode), completed.stdout

    result = runner(cmd)
    if isinstance(result, tuple):
        rc, stdout = int(result[0]), str(result[1])
    elif hasattr(result, 'returncode'):
        rc = int(result.returncode)
        stdout = str(getattr(result, 'stdout', '') or '')
    else:
        rc, stdout = int(result), ''
    if emit_json and stdout:
        sys.stdout.write(stdout)
        sys.stdout.flush()
    return rc, stdout


def run_smoke(
    manifest_path: pathlib.Path,
    staged_path: pathlib.Path,
    expect_stopped: bool = False,
    emit_json: bool = False,
    runner=None,
    alive_fn=None,
) -> int:
    """Run `rubylight-mcp --doctor --manifest <path> --json` once and verify live or teardown state.

    - Live mode (`expect_stopped=False`): succeeds (exit 0) only when `--doctor`
      exits 0 with `reachable_count >= 1`.
    - Post-teardown mode (`expect_stopped=True`): succeeds (exit 0) only when
      zero manifest-owned PIDs are alive and `--doctor` exits 2 with
      `reachable_count == 0` (fails with exit 1 if any bridge remains reachable).
    - Exit code 3 signals an AMD video-engine hang: stops immediately and never retries.
    """
    try:
        manifest = load_manifest(manifest_path)
    except (OSError, ValueError) as exc:
        print(f'error: {exc}', file=sys.stderr)
        return 2

    if runner is None and not staged_path.is_file():
        print(
            f'error: staged rubylight-mcp not found at {staged_path}. '
            'Run `python3 tools/mcp.py build` first.',
            file=sys.stderr,
        )
        return 1

    cmd = mcp_tool.build_doctor_command(staged_path, manifest=manifest_path, emit_json=True)
    try:
        rc, stdout = _invoke_doctor(cmd, runner=runner, emit_json=emit_json)
    except KeyboardInterrupt:
        return 130
    except OSError as exc:
        print(f'error: failed to execute {staged_path}: {exc}', file=sys.stderr)
        return 1

    if rc == EXIT_GPU_HANG:
        print(
            'error: exit code 3 (AMD video-engine hang) — stopping immediately, never retrying.',
            file=sys.stderr,
        )
        return EXIT_GPU_HANG

    reachable_count: int | None = None
    if stdout.strip():
        try:
            report = json.loads(stdout)
        except json.JSONDecodeError as exc:
            print(f'error: --doctor emitted invalid JSON: {exc}', file=sys.stderr)
            return 1
        if not isinstance(report, dict):
            print('error: --doctor JSON output must be an object', file=sys.stderr)
            return 1
        raw_rc = report.get('reachable_count')
        if not isinstance(raw_rc, int) or isinstance(raw_rc, bool) or raw_rc < 0:
            print(f'error: --doctor JSON missing valid reachable_count (got {raw_rc!r})', file=sys.stderr)
            return 1
        reachable_count = raw_rc

    live = owned_live_pids(manifest, alive_fn=alive_fn)

    if expect_stopped:
        if live:
            print(
                f'error: isolated manifest teardown incomplete; owned PIDs still running: {live}',
                file=sys.stderr,
            )
            return 1
        if rc == 0 or (reachable_count is not None and reachable_count > 0):
            print(
                f'error: isolated manifest teardown incomplete; bridge still reachable '
                f'(doctor exit {rc}, reachable_count={reachable_count})',
                file=sys.stderr,
            )
            return 1
        if rc == 2:
            if runner is None and reachable_count is None:
                print(
                    'error: --doctor exited 2 without JSON report during teardown verification',
                    file=sys.stderr,
                )
                return 1
            return 0
        print(
            f'error: --doctor failed unexpectedly during teardown verification (exit {rc})',
            file=sys.stderr,
        )
        return rc

    # Live reachability verification: doctor must exit 0 with reachable_count >= 1.
    if rc != 0:
        return rc
    if reachable_count is not None and reachable_count < 1:
        print(
            f'error: --doctor exited 0 but reported reachable_count={reachable_count} (expected >= 1)',
            file=sys.stderr,
        )
        return 1
    if runner is None and reachable_count is None:
        print('error: --doctor exited 0 without JSON report', file=sys.stderr)
        return 1
    if live:
        print(f'note: owned manifest PIDs running: {live}', file=sys.stderr)
    return 0


def _parse_port_overrides(items: list[str] | None) -> dict[str, int] | None:
    if not items:
        return None
    overrides: dict[str, int] = {}
    for item in items:
        if '=' not in item:
            raise ValueError(f'invalid --port value "{item}" (expected NAME=PORT)')
        name, raw_port = item.split('=', 1)
        name = name.strip()
        try:
            port = int(raw_port.strip())
        except ValueError as exc:
            raise ValueError(f'invalid port number in "{item}"') from exc
        overrides[name] = port
    base = overrides.get('http', DEFAULT_ISOLATED_BASE_PORT)
    ports = derive_host_ports(base)
    ports.update(overrides)
    return ports


def _cmd_manifest_create(args: argparse.Namespace) -> int:
    try:
        ports = _parse_port_overrides(args.port)
        manifest = create_manifest(
            profile_dir=args.profile_dir,
            run_id=args.run_id,
            build_sha=args.build_sha,
            host_pid=args.host_pid,
            host_exe=args.host_exe,
            host_pipe=args.host_pipe,
            client_pid=args.client_pid,
            client_exe=args.client_exe,
            client_pipe=args.client_pipe,
            ports=ports,
            host_started_unix_ms=args.host_started_unix_ms,
            host_launch_args=args.host_launch_arg,
            client_started_unix_ms=args.client_started_unix_ms,
            client_launch_args=args.client_launch_arg,
        )
        out = write_manifest(manifest, args.out)
    except (OSError, ValueError) as exc:
        print(f'error: {exc}', file=sys.stderr)
        return 1
    print(f'manifest: {out}')
    return 0


def _cmd_manifest_validate(args: argparse.Namespace) -> int:
    try:
        manifest = load_manifest(args.path)
    except (OSError, ValueError) as exc:
        print(f'error: {exc}', file=sys.stderr)
        return 1
    print(f"valid isolated manifest: {manifest['run_id']} ({args.path.resolve()})")
    return 0


def _cmd_check_idle(_args: argparse.Namespace) -> int:
    ok, message = check_installed_idle()
    stream = sys.stdout if ok else sys.stderr
    print(message, file=stream)
    return 0 if ok else 1


def _cmd_smoke(args: argparse.Namespace) -> int:
    staged = mcp_tool.staged_binary_path(install_dir=args.install_dir, staged_path=args.staged_path)
    return run_smoke(
        manifest_path=args.manifest,
        staged_path=staged,
        expect_stopped=args.expect_stopped,
        emit_json=args.json,
    )


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog='tools/mcp_e2e.py',
        description='Isolated MCP E2E manifest manager, idle guard, and smoke runner.',
    )
    sub = parser.add_subparsers(dest='command', required=True)

    p_manifest = sub.add_parser('manifest', help='Create or validate an isolated RunManifest JSON file.')
    msub = p_manifest.add_subparsers(dest='manifest_cmd', required=True)

    p_create = msub.add_parser('create', help='Create a validated isolated RunManifest JSON file.')
    p_create.add_argument('--out', type=pathlib.Path, required=True, help='Output manifest JSON path.')
    p_create.add_argument('--profile-dir', type=pathlib.Path, help='Isolated host profile directory.')
    p_create.add_argument('--run-id', help='Optional run identifier.')
    p_create.add_argument('--build-sha', help='Optional build SHA (defaults to git HEAD).')
    p_create.add_argument('--host-pid', type=int, help='Test-owned host PID.')
    p_create.add_argument('--host-exe', help='Test-owned host executable path.')
    p_create.add_argument('--host-pipe', help='Test-owned host IPC socket or named pipe.')
    p_create.add_argument('--host-started-unix-ms', type=int, help='Test-owned host creation timestamp (Unix ms).')
    p_create.add_argument('--host-launch-arg', action='append', help='Isolated host launch argument (repeatable).')
    p_create.add_argument('--client-pid', type=int, help='Test-owned Nightjar Desktop PID.')
    p_create.add_argument('--client-exe', help='Test-owned Nightjar Desktop executable path.')
    p_create.add_argument('--client-pipe', help='Test-owned Nightjar Desktop IPC socket or named pipe.')
    p_create.add_argument('--client-started-unix-ms', type=int, help='Test-owned client creation timestamp (Unix ms).')
    p_create.add_argument('--client-launch-arg', action='append', help='Isolated client launch argument (repeatable).')
    p_create.add_argument('--port', action='append', help='Override isolated port as NAME=PORT (repeatable).')
    p_create.set_defaults(func=_cmd_manifest_create)

    p_val = msub.add_parser('validate', help='Validate an existing RunManifest JSON file.')
    p_val.add_argument('path', type=pathlib.Path, help='Manifest JSON path to validate.')
    p_val.set_defaults(func=_cmd_manifest_validate)

    p_idle = sub.add_parser('check-idle', help='Check installed Windows host is idle via e2e_host.installed_idle().')
    p_idle.set_defaults(func=_cmd_check_idle)

    p_smoke = sub.add_parser('smoke', help='Run rubylight-mcp --doctor --manifest <path> once and verify live or teardown state.')
    p_smoke.add_argument('--manifest', type=pathlib.Path, required=True, help='Isolated RunManifest JSON path.')
    p_smoke.add_argument('--staged-path', type=pathlib.Path, help='Explicit staged rubylight-mcp path.')
    p_smoke.add_argument('--install-dir', type=pathlib.Path, help='Override staging directory.')
    p_smoke.add_argument(
        '--expect-stopped',
        action='store_true',
        help='Post-teardown mode: succeed only when owned PIDs have exited and doctor exits 2 with reachable_count == 0.',
    )
    p_smoke.add_argument('--json', action='store_true', help='Pass --json through to --doctor.')
    p_smoke.set_defaults(func=_cmd_smoke)

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    return int(args.func(args))


if __name__ == '__main__':
    raise SystemExit(main())
