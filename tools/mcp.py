"""Reproducible build, staging, doctor, launcher, and config helper for `rubylight-mcp`.

usage: python3 tools/mcp.py build [--release|--debug] [--install-dir DIR] [--json]
       python3 tools/mcp.py doctor [--manifest PATH] [--json] [--build] [--install-dir DIR] [--staged-path PATH]
       python3 tools/mcp.py run [--dev] [--target auto|desktop|nightjar|host] [--manifest PATH] [--install-dir DIR] [--staged-path PATH] [-- <extra args>]
       python3 tools/mcp.py print-config [--dev] [--target auto|desktop|nightjar|host] [--manifest PATH] [--staged-path PATH] [--install-dir DIR]

All builds run through `tools/dev.py cargo` (warm `sccache` target pool by
default; pass `--incremental` to opt into a checkout-pinned incremental slot)
so no private target/ cache is left inside the worktree. The resulting binary
is staged outside the leased Cargo target pool to a stable absolute path for
MCP clients.
"""
from __future__ import annotations

import argparse
import hashlib
import json
import os
import pathlib
import re
import shutil
import stat
import subprocess
import sys
import tempfile

ROOT = pathlib.Path(__file__).resolve().parents[1]
TARGET_CHOICES = ('auto', 'desktop', 'nightjar', 'host')
TARGET_NORMALIZE = {
    'auto': 'auto',
    'desktop': 'nightjar',
    'nightjar': 'nightjar',
    'host': 'host',
}
DEV_TARGET_RE = re.compile(r'dev cargo:\s+target\s+(.+?)\s*$')


def binary_name(platform: str | None = None) -> str:
    """Platform executable filename for `rubylight-mcp`."""
    plat = sys.platform if platform is None else platform
    return 'rubylight-mcp.exe' if plat == 'win32' else 'rubylight-mcp'


def default_install_dir(
    platform: str | None = None,
    env: dict[str, str] | os._Environ[str] | None = None,
) -> pathlib.Path:
    """Stable staging directory outside the leased Cargo target pool."""
    plat = sys.platform if platform is None else platform
    environ = os.environ if env is None else env
    if plat == 'win32':
        local = environ.get('LOCALAPPDATA', '').strip()
        base = pathlib.Path(local) if local else (pathlib.Path.home() / 'AppData' / 'Local')
        return base / 'Rubylight' / 'bin'
    xdg = environ.get('XDG_CACHE_HOME', '').strip()
    base = pathlib.Path(xdg) if xdg else (pathlib.Path.home() / '.cache')
    return base / 'rubylight-build' / 'bin'


def staged_binary_path(
    install_dir: str | pathlib.Path | None = None,
    staged_path: str | pathlib.Path | None = None,
    platform: str | None = None,
    env: dict[str, str] | os._Environ[str] | None = None,
) -> pathlib.Path:
    """Resolve the absolute staged `rubylight-mcp` binary path."""
    if staged_path is not None:
        return pathlib.Path(staged_path).expanduser().resolve()
    directory = (
        pathlib.Path(install_dir).expanduser().resolve()
        if install_dir is not None
        else default_install_dir(platform=platform, env=env).resolve()
    )
    return directory / binary_name(platform=platform)


def normalize_target(target: str) -> str:
    """Normalize wrapper target names (`desktop` -> `nightjar`) for `rubylight-mcp`."""
    if target not in TARGET_NORMALIZE:
        raise ValueError(f"unsupported target '{target}'; expected one of {', '.join(TARGET_CHOICES)}")
    return TARGET_NORMALIZE[target]


def sha256_file(path: pathlib.Path) -> str:
    """Compute lowercase hex SHA-256 digest of a file."""
    digest = hashlib.sha256()
    with path.open('rb') as handle:
        for chunk in iter(lambda: handle.read(65536), b''):
            digest.update(chunk)
    return digest.hexdigest()


def extract_target_dir(text: str) -> pathlib.Path | None:
    """Extract the leased Cargo target directory printed by `tools/dev.py cargo`."""
    found: pathlib.Path | None = None
    for line in text.splitlines():
        match = DEV_TARGET_RE.search(line)
        if match:
            found = pathlib.Path(match.group(1).strip())
    return found


def stage_binary(source: pathlib.Path, destination: pathlib.Path) -> tuple[pathlib.Path, str]:
    """Atomically copy `source` to `destination` and return `(destination, sha256)`."""
    if not source.is_file():
        raise FileNotFoundError(f'built binary not found: {source}')
    destination = destination.resolve()
    destination.parent.mkdir(parents=True, exist_ok=True)
    fd, tmp_name = tempfile.mkstemp(prefix='.rubylight-mcp-', suffix='.tmp', dir=destination.parent)
    tmp_path = pathlib.Path(tmp_name)
    try:
        os.close(fd)
        shutil.copy2(source, tmp_path)
        if sys.platform != 'win32':
            mode = tmp_path.stat().st_mode
            tmp_path.chmod(mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
        os.replace(tmp_path, destination)
    except BaseException:
        tmp_path.unlink(missing_ok=True)
        raise
    return destination, sha256_file(destination)


def build_and_stage(
    release: bool = True,
    incremental: bool = False,
    install_dir: str | pathlib.Path | None = None,
    root: pathlib.Path = ROOT,
    emit_json: bool = False,
) -> tuple[int, dict[str, object] | None]:
    """Build `rubylight-mcp` via `tools/dev.py cargo` and stage it."""
    cargo_cmd = [
        sys.executable,
        str(root / 'tools' / 'dev.py'),
        'cargo',
    ]
    if incremental:
        cargo_cmd.append('--incremental')
    cargo_cmd += ['--', 'build']
    if release:
        cargo_cmd.append('--release')
    cargo_cmd.extend(['-p', 'rubylight-mcp'])

    target_dir: pathlib.Path | None = None
    proc = subprocess.Popen(
        cargo_cmd,
        cwd=root,
        stdout=sys.stderr,
        stderr=subprocess.PIPE,
        text=True,
        encoding='utf-8',
        errors='replace',
    )
    assert proc.stderr is not None
    try:
        for line in proc.stderr:
            sys.stderr.write(line)
            sys.stderr.flush()
            parsed = extract_target_dir(line)
            if parsed is not None:
                target_dir = parsed
        rc = proc.wait()
    except KeyboardInterrupt:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except subprocess.TimeoutExpired:
            proc.kill()
            proc.wait()
        return 130, None

    if rc != 0:
        return rc, None
    if target_dir is None:
        print('error: tools/dev.py cargo succeeded but did not report a target directory', file=sys.stderr)
        return 1, None

    profile_dir = 'release' if release else 'debug'
    built = target_dir / profile_dir / binary_name()
    dest = staged_binary_path(install_dir=install_dir)
    try:
        staged, digest = stage_binary(built, dest)
    except OSError as exc:
        print(f'error: failed to stage binary: {exc}', file=sys.stderr)
        return 1, None

    info: dict[str, object] = {
        'profile': profile_dir,
        'source': str(built),
        'staged_path': str(staged),
        'sha256': digest,
    }
    if emit_json:
        print(json.dumps(info, indent=2))
    else:
        print(f'staged: {staged}')
        print(f'sha256: {digest}')
    return 0, info


def build_doctor_command(
    staged: pathlib.Path,
    manifest: str | pathlib.Path | None = None,
    emit_json: bool = False,
) -> list[str]:
    """Construct `<staged> --doctor ...` invocation."""
    cmd = [str(staged), '--doctor']
    if manifest is not None:
        cmd.extend(['--manifest', str(pathlib.Path(manifest).expanduser().resolve())])
    if emit_json:
        cmd.append('--json')
    return cmd


def build_run_command(
    staged: pathlib.Path,
    dev: bool = False,
    target: str = 'auto',
    manifest: str | pathlib.Path | None = None,
    extra_args: list[str] | tuple[str, ...] = (),
) -> list[str]:
    """Construct `<staged>` stdio launcher invocation."""
    normalized = normalize_target(target)
    cmd = [str(staged), '--target', normalized]
    if dev:
        cmd.append('--dev')
    if manifest is not None:
        cmd.extend(['--manifest', str(pathlib.Path(manifest).expanduser().resolve())])
    cmd.extend(extra_args)
    return cmd


def build_client_config(
    staged: pathlib.Path,
    dev: bool = False,
    target: str = 'auto',
    manifest: str | pathlib.Path | None = None,
) -> dict[str, object]:
    """Build ready-to-paste MCP client JSON configuration using an absolute staged path."""
    normalized = normalize_target(target)
    base_args = ['--target', normalized]
    if manifest is not None:
        base_args.extend(['--manifest', str(pathlib.Path(manifest).expanduser().resolve())])
    dev_entry: dict[str, object] = {
        'command': str(staged),
        'args': [*base_args, '--dev'],
    }
    if not dev:
        dev_entry['disabled'] = True
    return {
        'mcpServers': {
            'rubylight': {
                'command': str(staged),
                'args': base_args,
            },
            'rubylight-dev': dev_entry,
        }
    }


def _cmd_build(args: argparse.Namespace) -> int:
    release = not args.debug
    rc, _ = build_and_stage(
        release=release,
        incremental=args.incremental,
        install_dir=args.install_dir,
        emit_json=args.json,
    )
    return rc


def _cmd_doctor(args: argparse.Namespace) -> int:
    staged = staged_binary_path(install_dir=args.install_dir, staged_path=args.staged_path)
    if not staged.is_file():
        if args.build:
            rc, _ = build_and_stage(release=True, install_dir=staged.parent, emit_json=False)
            if rc != 0:
                return rc
        else:
            print(
                f'error: staged rubylight-mcp not found at {staged}. '
                'Run `python3 tools/mcp.py build` or pass `--build`.',
                file=sys.stderr,
            )
            return 1
    cmd = build_doctor_command(staged, manifest=args.manifest, emit_json=args.json)
    try:
        completed = subprocess.run(cmd, check=False)
    except KeyboardInterrupt:
        return 130
    except OSError as exc:
        print(f'error: failed to run {staged}: {exc}', file=sys.stderr)
        return 1
    return completed.returncode


def _cmd_run(args: argparse.Namespace) -> int:
    staged = staged_binary_path(install_dir=args.install_dir, staged_path=args.staged_path)
    if not staged.is_file():
        print(
            f'error: staged rubylight-mcp not found at {staged}. '
            'Run `python3 tools/mcp.py build` first.',
            file=sys.stderr,
        )
        return 1
    extra = list(args.extra)
    if extra and extra[0] == '--':
        extra = extra[1:]
    cmd = build_run_command(staged, dev=args.dev, target=args.target, manifest=args.manifest, extra_args=extra)
    try:
        completed = subprocess.run(cmd, check=False)
    except KeyboardInterrupt:
        return 130
    except OSError as exc:
        print(f'error: failed to launch {staged}: {exc}', file=sys.stderr)
        return 1
    return completed.returncode


def _cmd_print_config(args: argparse.Namespace) -> int:
    staged = staged_binary_path(install_dir=args.install_dir, staged_path=args.staged_path)
    cfg = build_client_config(staged, dev=args.dev, target=args.target, manifest=args.manifest)
    print(json.dumps(cfg, indent=2))
    return 0


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        prog='tools/mcp.py',
        description='Build, stage, inspect, and launch the standalone rubylight-mcp server.',
    )
    sub = parser.add_subparsers(dest='command', required=True)

    p_build = sub.add_parser('build', help='Build rubylight-mcp via tools/dev.py cargo and stage it.')
    mode = p_build.add_mutually_exclusive_group()
    mode.add_argument('--release', action='store_true', default=True, help='Build in release mode (default).')
    mode.add_argument('--debug', action='store_true', help='Build in debug mode.')
    p_build.add_argument('--incremental', action='store_true', help='Opt into a checkout-pinned CARGO_INCREMENTAL=1 slot.')
    p_build.add_argument('--install-dir', type=pathlib.Path, help='Override staging directory.')
    p_build.add_argument('--json', action='store_true', help='Print staged path and SHA-256 as JSON.')
    p_build.set_defaults(func=_cmd_build)

    p_doc = sub.add_parser('doctor', help='Run `<staged> --doctor` against live bridges or an isolated manifest.')
    p_doc.add_argument('--manifest', type=pathlib.Path, help='Isolated RunManifest JSON path.')
    p_doc.add_argument('--json', action='store_true', help='Pass --json through to --doctor.')
    p_doc.add_argument('--build', action='store_true', help='Build and stage first if binary is missing.')
    p_doc.add_argument('--install-dir', type=pathlib.Path, help='Override staging directory.')
    p_doc.add_argument('--staged-path', type=pathlib.Path, help='Explicit staged binary path.')
    p_doc.set_defaults(func=_cmd_doctor)

    p_run = sub.add_parser('run', help='Launch the staged rubylight-mcp binary with inherited stdio.')
    p_run.add_argument('--dev', action='store_true', help='Enable Profile B diagnostic tools (`dev_*`).')
    p_run.add_argument('--target', choices=TARGET_CHOICES, default='auto', help='Target bridge mode.')
    p_run.add_argument('--manifest', type=pathlib.Path, help='Isolated RunManifest JSON path.')
    p_run.add_argument('--install-dir', type=pathlib.Path, help='Override staging directory.')
    p_run.add_argument('--staged-path', type=pathlib.Path, help='Explicit staged binary path.')
    p_run.add_argument('extra', nargs=argparse.REMAINDER, help='Extra arguments after `--`.')
    p_run.set_defaults(func=_cmd_run)

    p_cfg = sub.add_parser('print-config', help='Print MCP client JSON config using the exact staged path.')
    p_cfg.add_argument('--dev', action='store_true', help='Enable the `rubylight-dev` entry in output.')
    p_cfg.add_argument('--target', choices=TARGET_CHOICES, default='auto', help='Target bridge mode.')
    p_cfg.add_argument('--manifest', type=pathlib.Path, help='Isolated RunManifest JSON path.')
    p_cfg.add_argument('--install-dir', type=pathlib.Path, help='Override staging directory.')
    p_cfg.add_argument('--staged-path', type=pathlib.Path, help='Explicit staged binary path.')
    p_cfg.set_defaults(func=_cmd_print_config)

    return parser


def main(argv: list[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    return int(args.func(args))


if __name__ == '__main__':
    raise SystemExit(main())
