"""Unit tests for tools/mcp.py and tools/mcp_e2e.py."""
from __future__ import annotations

import contextlib
import hashlib
import io
import json
import os
import pathlib
import socket
import stat
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest import mock

TOOLS_DIR = pathlib.Path(__file__).resolve().parent
if str(TOOLS_DIR) not in sys.path:
    sys.path.insert(0, str(TOOLS_DIR))

import mcp  # noqa: E402
import mcp_e2e  # noqa: E402


class TestMcpTool(unittest.TestCase):
    def test_default_paths_by_platform(self):
        linux_dir = mcp.default_install_dir(platform='linux', env={'XDG_CACHE_HOME': '/tmp/xdg-cache'})
        self.assertEqual(linux_dir, pathlib.Path('/tmp/xdg-cache/rubylight-build/bin'))
        self.assertEqual(mcp.binary_name('linux'), 'rubylight-mcp')
        self.assertEqual(mcp.binary_name('darwin'), 'rubylight-mcp')

        win_dir = mcp.default_install_dir(platform='win32', env={'LOCALAPPDATA': r'C:\Users\Test\AppData\Local'})
        self.assertEqual(win_dir.parts[-2:], ('Rubylight', 'bin'))
        self.assertIn('AppData', str(win_dir))
        self.assertEqual(mcp.binary_name('win32'), 'rubylight-mcp.exe')

    def test_staged_binary_path_overrides(self):
        with tempfile.TemporaryDirectory() as tmp:
            install_dir = pathlib.Path(tmp) / 'custom-bin'
            resolved = mcp.staged_binary_path(install_dir=install_dir, platform='linux')
            self.assertEqual(resolved, install_dir.resolve() / 'rubylight-mcp')

            explicit = pathlib.Path(tmp) / 'my-mcp'
            self.assertEqual(mcp.staged_binary_path(staged_path=explicit), explicit.resolve())

    def test_extract_target_dir(self):
        sample = 'info: compiling...\ndev cargo: target /tmp/pool/incr-abc\nFinished `release`\n'
        self.assertEqual(mcp.extract_target_dir(sample), pathlib.Path('/tmp/pool/incr-abc'))
        self.assertIsNone(mcp.extract_target_dir('no target line here'))

    def test_build_and_stage_defaults_to_sccache_and_accepts_incremental(self):
        with tempfile.TemporaryDirectory() as tmp:
            target = pathlib.Path(tmp) / 'pool-target'
            built = target / 'release' / mcp.binary_name()
            built.parent.mkdir(parents=True)
            built.write_bytes(b'bin')
            install_dir = pathlib.Path(tmp) / 'bin'

            seen_cmds = []

            def fake_popen(cmd, **kwargs):
                seen_cmds.append(cmd)
                proc = mock.Mock()
                proc.stderr = iter([f'dev cargo: target {target}\n'])
                proc.wait.return_value = 0
                return proc

            with mock.patch.object(mcp.subprocess, 'Popen', side_effect=fake_popen):
                rc1, _ = mcp.build_and_stage(release=True, install_dir=install_dir)
                rc2, _ = mcp.build_and_stage(release=True, incremental=True, install_dir=install_dir)
            self.assertEqual(rc1, 0)
            self.assertEqual(rc2, 0)
            self.assertNotIn('--incremental', seen_cmds[0])
            self.assertIn('--incremental', seen_cmds[1])

    def test_stage_binary_copies_and_hashes(self):
        with tempfile.TemporaryDirectory() as tmp:
            src = pathlib.Path(tmp) / 'built' / 'rubylight-mcp'
            src.parent.mkdir()
            payload = b'#!/bin/sh\nexit 0\n'
            src.write_bytes(payload)
            dest = pathlib.Path(tmp) / 'staged' / 'rubylight-mcp'

            staged, digest = mcp.stage_binary(src, dest)
            self.assertEqual(staged, dest.resolve())
            self.assertEqual(dest.read_bytes(), payload)
            self.assertEqual(digest, hashlib.sha256(payload).hexdigest())
            if sys.platform != 'win32':
                self.assertTrue(dest.stat().st_mode & stat.S_IXUSR)

    def test_build_run_command_normalizes_desktop_target(self):
        staged = pathlib.Path('/opt/bin/rubylight-mcp')
        cmd = mcp.build_run_command(
            staged,
            dev=True,
            target='desktop',
            manifest='/tmp/run.json',
            extra_args=['--socket', '/tmp/s.sock'],
        )
        self.assertEqual(
            cmd,
            [
                str(staged),
                '--target',
                'nightjar',
                '--dev',
                '--manifest',
                str(pathlib.Path('/tmp/run.json').resolve()),
                '--socket',
                '/tmp/s.sock',
            ],
        )

    def test_print_config_valid_json(self):
        with tempfile.TemporaryDirectory() as tmp:
            staged = pathlib.Path(tmp) / 'rubylight-mcp'
            buf = io.StringIO()
            with contextlib.redirect_stdout(buf):
                rc = mcp.main(['print-config', '--staged-path', str(staged)])
            self.assertEqual(rc, 0)
            parsed = json.loads(buf.getvalue())
            self.assertEqual(parsed['mcpServers']['rubylight']['command'], str(staged.resolve()))
            self.assertEqual(parsed['mcpServers']['rubylight']['args'], ['--target', 'auto'])
            self.assertTrue(parsed['mcpServers']['rubylight-dev']['disabled'])
            self.assertIn('--dev', parsed['mcpServers']['rubylight-dev']['args'])

            buf_dev = io.StringIO()
            with contextlib.redirect_stdout(buf_dev):
                rc_dev = mcp.main(['print-config', '--dev', '--target', 'host', '--staged-path', str(staged)])
            self.assertEqual(rc_dev, 0)
            parsed_dev = json.loads(buf_dev.getvalue())
            self.assertNotIn('disabled', parsed_dev['mcpServers']['rubylight-dev'])
            self.assertEqual(parsed_dev['mcpServers']['rubylight-dev']['args'], ['--target', 'host', '--dev'])

    def test_doctor_preserves_exit_code_3(self):
        with tempfile.TemporaryDirectory() as tmp:
            staged = pathlib.Path(tmp) / 'rubylight-mcp'
            staged.write_bytes(b'stub')
            manifest = pathlib.Path(tmp) / 'run-manifest.json'
            fake_proc = mock.Mock(returncode=3)
            with mock.patch.object(mcp.subprocess, 'run', return_value=fake_proc) as run_mock:
                rc = mcp.main([
                    'doctor',
                    '--staged-path', str(staged),
                    '--manifest', str(manifest),
                    '--json',
                ])
            self.assertEqual(rc, 3)
            run_mock.assert_called_once_with(
                [str(staged.resolve()), '--doctor', '--manifest', str(manifest.resolve()), '--json'],
                check=False,
            )

    def test_run_missing_binary_keeps_stdout_clean(self):
        with tempfile.TemporaryDirectory() as tmp:
            missing = pathlib.Path(tmp) / 'does-not-exist'
            out, err = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
                rc = mcp.main(['run', '--staged-path', str(missing)])
            self.assertEqual(rc, 1)
            self.assertEqual(out.getvalue(), '')
            self.assertIn('not found', err.getvalue())


class TestMcpE2e(unittest.TestCase):
    def test_manifest_create_write_and_validate_schema(self):
        with tempfile.TemporaryDirectory() as tmp:
            out_path = pathlib.Path(tmp) / 'run-manifest.json'
            profile_dir = pathlib.Path(tmp) / 'config'
            manifest = mcp_e2e.create_manifest(
                profile_dir=profile_dir,
                run_id='test-run-1',
                build_sha='deadbeef1234',
                host_pid=4242,
                host_exe=str(pathlib.Path(tmp) / 'butterpollo'),
                host_pipe='/tmp/host.sock',
                client_pid=5252,
                client_exe=str(pathlib.Path(tmp) / 'nightjar-desktop'),
                client_pipe='/tmp/client.sock',
            )
            written = mcp_e2e.write_manifest(manifest, out_path)
            loaded = mcp_e2e.load_manifest(written)
            self.assertTrue(loaded['isolated'])
            for field in mcp_e2e.REQUIRED_MANIFEST_FIELDS:
                self.assertIn(field, loaded)
            self.assertEqual(loaded['host_pid'], 4242)
            self.assertEqual(loaded['client_pid'], 5252)
            self.assertNotIn(b'\r\n', written.read_bytes())

    def test_probe_process_started_unix_ms_and_create_manifest_auto_probe(self):
        self.assertIsNone(mcp_e2e.probe_process_started_unix_ms(0))
        self.assertIsNone(mcp_e2e.probe_process_started_unix_ms(-5))
        self.assertIsNone(mcp_e2e.probe_process_started_unix_ms(999_999_999))

        if sys.platform.startswith('linux') or os.name == 'nt':
            pid = os.getpid()
            started_ms = mcp_e2e.probe_process_started_unix_ms(pid)
            now_ms = int(time.time() * 1000)
            self.assertIsInstance(started_ms, int)
            assert started_ms is not None
            self.assertGreater(started_ms, 1_500_000_000_000)
            self.assertLessEqual(started_ms, now_ms + 5_000)

            manifest = mcp_e2e.create_manifest(
                profile_dir='/tmp/safe-auto-probe',
                run_id='auto-probe-1',
                host_pid=pid,
                client_pid=pid,
            )
            self.assertIsNotNone(manifest.host_started_unix_ms)
            self.assertIsNotNone(manifest.client_started_unix_ms)
            assert manifest.host_started_unix_ms is not None
            assert manifest.client_started_unix_ms is not None
            self.assertLessEqual(abs(manifest.host_started_unix_ms - started_ms), 2_000)
            self.assertLessEqual(abs(manifest.client_started_unix_ms - started_ms), 2_000)

            # Explicit started_unix_ms overrides are preserved.
            explicit = mcp_e2e.create_manifest(
                profile_dir='/tmp/safe-auto-probe',
                run_id='auto-probe-2',
                host_pid=pid,
                host_started_unix_ms=1_700_000_001_234,
                client_pid=pid,
                client_started_unix_ms=1_700_000_005_678,
            )
            self.assertEqual(explicit.host_started_unix_ms, 1_700_000_001_234)
            self.assertEqual(explicit.client_started_unix_ms, 1_700_000_005_678)

    def test_validate_manifest_safety_rejections(self):
        base = mcp_e2e.create_manifest(profile_dir='/tmp/safe-mcp-profile', run_id='safe-1').to_dict()
        self.assertEqual(mcp_e2e.validate_manifest(base), [])

        bad_iso = dict(base, isolated=False)
        self.assertTrue(any('isolated' in e for e in mcp_e2e.validate_manifest(bad_iso)))

        bad_profile = dict(base, profile_dir=r'C:\ProgramData\Butterpollo\config')
        self.assertTrue(any('installed service config' in e for e in mcp_e2e.validate_manifest(bad_profile)))

        bad_port = dict(base, ports={'http': 47989})
        self.assertTrue(any('collides' in e for e in mcp_e2e.validate_manifest(bad_port)))

        for prod_port in (47984, 47985, 47990, 47991, 48010):
            bad_prod = dict(base, ports={'http': prod_port})
            self.assertTrue(
                any('collides' in e for e in mcp_e2e.validate_manifest(bad_prod)),
                f'expected production port {prod_port} to be rejected',
            )

        for oob_port in (80, 48517, 48600, 50000):
            bad_oob = dict(base, ports={'http': oob_port})
            self.assertTrue(
                any('outside the isolated port range' in e for e in mcp_e2e.validate_manifest(bad_oob)),
                f'expected out-of-range port {oob_port} to be rejected',
            )

        # Verify default isolated ports match `Ports::from_base(48523)` in types.rs 100%.
        self.assertEqual(
            mcp_e2e.DEFAULT_ISOLATED_PORTS,
            {
                'https': 48518,
                'http': 48523,
                'web': 48524,
                'guest': 48525,
                'video': 48532,
                'control': 48533,
                'audio': 48534,
                'mic': 48536,
                'rtsp': 48544,
            },
        )

        # Inconsistent offsets (like old wrong rtsp=48525, control=48534, audio=48535) must fail.
        for bad_name, bad_val in (('rtsp', 48525), ('control', 48534), ('audio', 48535), ('web', 48530)):
            bad_offsets = dict(base, ports={'http': 48523, bad_name: bad_val})
            errs = mcp_e2e.validate_manifest(bad_offsets)
            self.assertTrue(
                any('inconsistent' in e for e in errs),
                f'expected inconsistent {bad_name}={bad_val} to be rejected, got {errs}',
            )

        # Base port whose derived rtsp (base + 21) exceeds 48599 must be rejected; 48578 (rtsp=48599) passes.
        bad_derived = dict(base, ports={'http': 48579})
        self.assertTrue(any('outside the isolated port range' in e for e in mcp_e2e.validate_manifest(bad_derived)))
        max_base_ok = dict(base, ports=mcp_e2e.derive_host_ports(48578))
        self.assertEqual(mcp_e2e.validate_manifest(max_base_ok), [])

        boundary_ok = dict(base, ports={'https': 48518, 'extra': 48599})
        self.assertEqual(mcp_e2e.validate_manifest(boundary_ok), [])

        bad_pid_zero = dict(base, host_pid=0)
        self.assertTrue(any('host_pid' in e for e in mcp_e2e.validate_manifest(bad_pid_zero)))

        bad_pid_bool = dict(base, client_pid=True)
        self.assertTrue(any('client_pid' in e for e in mcp_e2e.validate_manifest(bad_pid_bool)))

        missing = dict(base)
        del missing['ports']
        self.assertTrue(any('missing required field: ports' in e for e in mcp_e2e.validate_manifest(missing)))

    def test_is_pid_owned_enforces_isolation(self):
        manifest = mcp_e2e.create_manifest(
            profile_dir='/tmp/safe-mcp-profile',
            host_pid=1001,
            client_pid=2002,
        ).to_dict()
        self.assertTrue(mcp_e2e.is_pid_owned(manifest, 1001))
        self.assertTrue(mcp_e2e.is_pid_owned(manifest, 2002))
        self.assertFalse(mcp_e2e.is_pid_owned(manifest, 9999))
        self.assertFalse(mcp_e2e.is_pid_owned(manifest, 0))
        self.assertFalse(mcp_e2e.is_pid_owned(dict(manifest, isolated=False), 1001))

    def test_smoke_preserves_exit_code_3_without_retry(self):
        with tempfile.TemporaryDirectory() as tmp:
            mpath = pathlib.Path(tmp) / 'run-manifest.json'
            mcp_e2e.write_manifest(
                mcp_e2e.create_manifest(profile_dir=pathlib.Path(tmp) / 'cfg', host_pid=1111),
                mpath,
            )
            calls: list[list[str]] = []

            def fake_runner(cmd: list[str]) -> int:
                calls.append(cmd)
                return 3

            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                rc = mcp_e2e.run_smoke(
                    manifest_path=mpath,
                    staged_path=pathlib.Path(tmp) / 'rubylight-mcp',
                    expect_stopped=True,
                    runner=fake_runner,
                    alive_fn=lambda _pid: True,
                )
            self.assertEqual(rc, 3)
            self.assertEqual(len(calls), 1)
            self.assertIn('never retrying', err.getvalue())

    def test_smoke_rejects_invalid_manifest_without_running_doctor(self):
        with tempfile.TemporaryDirectory() as tmp:
            mpath = pathlib.Path(tmp) / 'bad.json'
            mpath.write_text(json.dumps({'isolated': False}), encoding='utf-8')
            calls: list[list[str]] = []
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                rc = mcp_e2e.run_smoke(
                    manifest_path=mpath,
                    staged_path=pathlib.Path(tmp) / 'rubylight-mcp',
                    runner=lambda cmd: calls.append(cmd) or 0,
                )
            self.assertEqual(rc, 2)
            self.assertEqual(calls, [])
            self.assertIn('invalid manifest', err.getvalue())

    def test_smoke_expect_stopped_fails_on_live_owned_pid(self):
        with tempfile.TemporaryDirectory() as tmp:
            mpath = pathlib.Path(tmp) / 'run-manifest.json'
            mcp_e2e.write_manifest(
                mcp_e2e.create_manifest(profile_dir=pathlib.Path(tmp) / 'cfg', host_pid=7777),
                mpath,
            )
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                rc = mcp_e2e.run_smoke(
                    manifest_path=mpath,
                    staged_path=pathlib.Path(tmp) / 'rubylight-mcp',
                    expect_stopped=True,
                    runner=lambda _cmd: (0, json.dumps({'reachable_count': 1})),
                    alive_fn=lambda pid: pid == 7777,
                )
            self.assertEqual(rc, 1)
            self.assertIn('7777', err.getvalue())

    def test_smoke_live_reachability_pass_and_failure(self):
        with tempfile.TemporaryDirectory() as tmp:
            mpath = pathlib.Path(tmp) / 'run-manifest.json'
            mcp_e2e.write_manifest(
                mcp_e2e.create_manifest(profile_dir=pathlib.Path(tmp) / 'cfg', host_pid=7777),
                mpath,
            )
            rc_ok = mcp_e2e.run_smoke(
                manifest_path=mpath,
                staged_path=pathlib.Path(tmp) / 'rubylight-mcp',
                expect_stopped=False,
                runner=lambda _cmd: (0, json.dumps({'ok': True, 'reachable_count': 1})),
                alive_fn=lambda pid: pid == 7777,
            )
            self.assertEqual(rc_ok, 0)

            rc_down = mcp_e2e.run_smoke(
                manifest_path=mpath,
                staged_path=pathlib.Path(tmp) / 'rubylight-mcp',
                expect_stopped=False,
                runner=lambda _cmd: (2, json.dumps({'ok': False, 'reachable_count': 0})),
                alive_fn=lambda _pid: False,
            )
            self.assertEqual(rc_down, 2)

            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                rc_zero = mcp_e2e.run_smoke(
                    manifest_path=mpath,
                    staged_path=pathlib.Path(tmp) / 'rubylight-mcp',
                    expect_stopped=False,
                    runner=lambda _cmd: (0, json.dumps({'reachable_count': 0})),
                    alive_fn=lambda _pid: False,
                )
            self.assertEqual(rc_zero, 1)
            self.assertIn('reachable_count=0', err.getvalue())

    def test_smoke_teardown_pass_when_doctor_exits_2_with_zero_reachable(self):
        with tempfile.TemporaryDirectory() as tmp:
            mpath = pathlib.Path(tmp) / 'run-manifest.json'
            mcp_e2e.write_manifest(
                mcp_e2e.create_manifest(profile_dir=pathlib.Path(tmp) / 'cfg', host_pid=7777),
                mpath,
            )
            rc_pass = mcp_e2e.run_smoke(
                manifest_path=mpath,
                staged_path=pathlib.Path(tmp) / 'rubylight-mcp',
                expect_stopped=True,
                runner=lambda _cmd: (2, json.dumps({'ok': False, 'reachable_count': 0})),
                alive_fn=lambda _pid: False,
            )
            self.assertEqual(rc_pass, 0)

            # Teardown MUST FAIL if a bridge is still reachable after candidate stop.
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                rc_still_up = mcp_e2e.run_smoke(
                    manifest_path=mpath,
                    staged_path=pathlib.Path(tmp) / 'rubylight-mcp',
                    expect_stopped=True,
                    runner=lambda _cmd: (0, json.dumps({'ok': True, 'reachable_count': 1})),
                    alive_fn=lambda _pid: False,
                )
            self.assertEqual(rc_still_up, 1)
            self.assertIn('bridge still reachable', err.getvalue())

            # Unexpected doctor failure (e.g., exit 1) must NOT be treated as teardown success.
            err_crash = io.StringIO()
            with contextlib.redirect_stderr(err_crash):
                rc_err = mcp_e2e.run_smoke(
                    manifest_path=mpath,
                    staged_path=pathlib.Path(tmp) / 'rubylight-mcp',
                    expect_stopped=True,
                    runner=lambda _cmd: (1, ''),
                    alive_fn=lambda _pid: False,
                )
            self.assertEqual(rc_err, 1)

    def test_manifest_real_rubylight_mcp_doctor_roundtrip(self):
        staged = mcp.staged_binary_path()
        if not staged.is_file():
            self.skipTest(f'staged rubylight-mcp binary missing at {staged}')

        with tempfile.TemporaryDirectory() as tmp:
            tmp_dir = pathlib.Path(tmp)
            sock_path = tmp_dir / 'isolated-client.sock'
            mpath = tmp_dir / 'run-manifest.json'
            manifest = mcp_e2e.create_manifest(
                profile_dir=tmp_dir / 'config',
                run_id='cross-tool-roundtrip-1',
                host_exe=str(tmp_dir / 'butterpollo'),
                client_exe=str(tmp_dir / 'nightjar'),
                client_pipe=str(sock_path),
                ports={'https': 48518, 'http': 48523, 'web': 48524},
            )
            mcp_e2e.write_manifest(manifest, mpath)

            # 1. With no bridge listening, real rubylight-mcp must parse the Python manifest
            # cleanly (zero schema errors -> exit 2, NOT exit 1!) and report reachable_count == 0.
            completed = subprocess.run(
                [str(staged), '--manifest', str(mpath), '--doctor', '--json'],
                capture_output=True,
                text=True,
                encoding='utf-8',
                check=False,
            )
            self.assertEqual(
                completed.returncode,
                2,
                f'expected exit 2 (unreachable isolated socket), got {completed.returncode}; stderr={completed.stderr}',
            )
            self.assertNotIn('invalid --manifest', completed.stderr)
            report = json.loads(completed.stdout)
            self.assertEqual(report['reachable_count'], 0)
            self.assertEqual(report['ok'], False)
            self.assertEqual(report['manifest']['run_id'], 'cross-tool-roundtrip-1')
            self.assertEqual(report['manifest']['ports'], {'https': 48518, 'http': 48523, 'web': 48524})
            self.assertEqual(len(report['endpoints']), 1)
            self.assertEqual(report['endpoints'][0]['endpoint'], str(sock_path))

            # Post-teardown smoke against the real binary succeeds (exit 0) when nothing is listening.
            rc_teardown = mcp_e2e.run_smoke(manifest_path=mpath, staged_path=staged, expect_stopped=True)
            self.assertEqual(rc_teardown, 0)

            # 1b. Explicit --socket outside --manifest MUST fail closed.
            outside_sock = tmp_dir / 'outside.sock'
            outside_res = subprocess.run(
                [str(staged), '--manifest', str(mpath), '--socket', str(outside_sock), '--doctor', '--json'],
                capture_output=True,
                text=True,
                encoding='utf-8',
                check=False,
            )
            self.assertNotEqual(outside_res.returncode, 0)
            self.assertIn('outside --manifest', outside_res.stderr)

            # 2. On Unix, spin up a live mock IPC bridge on sock_path and verify live smoke == 0,
            # and verify omitting run_id fails closed!
            if hasattr(socket, 'AF_UNIX'):
                stop_evt = threading.Event()
                bridge_run_id: list[str | None] = ['cross-tool-roundtrip-1']
                srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                srv.bind(str(sock_path))
                srv.listen(4)
                srv.settimeout(0.2)

                def serve() -> None:
                    while not stop_evt.is_set():
                        try:
                            conn, _ = srv.accept()
                        except TimeoutError:
                            continue
                        except OSError:
                            break
                        with conn:
                            data = b''
                            while not data.endswith(b'\n'):
                                chunk = conn.recv(4096)
                                if not chunk:
                                    break
                                data += chunk
                            if not data:
                                continue
                            req = json.loads(data.decode('utf-8'))
                            bridge_info: dict[str, object] = {
                                'target': 'nightjar',
                                'version': '8.0.0',
                                'capabilities': ['session_status'],
                                'endpoint': str(sock_path),
                            }
                            if bridge_run_id[0] is not None:
                                bridge_info['run_id'] = bridge_run_id[0]
                            resp = {
                                'id': req['id'],
                                'version': 1,
                                'ok': True,
                                'result': {
                                    'kind': 'session_status',
                                    'target': 'nightjar',
                                    'streaming': False,
                                    'mode': 'desktop',
                                    'active_app': None,
                                    'geometry': {
                                        'stream_width': 1280,
                                        'stream_height': 720,
                                        'logical_width': 1280,
                                        'logical_height': 720,
                                        'dpi_scale': 1.0,
                                        'display_id': None,
                                        'spectator_isolated': False,
                                    },
                                    'agent_state': 'idle',
                                    'human_override_active': False,
                                    'cooldown_remaining_ms': 0,
                                    'takeover_hotkey': 'Ctrl+Alt+Esc',
                                    'held_keys': 0,
                                    'held_buttons': 0,
                                    'audit_count': 0,
                                    'bridge_info': bridge_info,
                                },
                            }
                            conn.sendall((json.dumps(resp) + '\n').encode('utf-8'))

                thread = threading.Thread(target=serve, daemon=True)
                thread.start()
                try:
                    rc_live = mcp_e2e.run_smoke(manifest_path=mpath, staged_path=staged, expect_stopped=False)
                    self.assertEqual(rc_live, 0)

                    # Bridge omitting run_id MUST fail closed in --doctor --manifest (exit 2).
                    bridge_run_id[0] = None
                    no_run_doc = subprocess.run(
                        [str(staged), '--manifest', str(mpath), '--doctor', '--json'],
                        capture_output=True,
                        text=True,
                        encoding='utf-8',
                        check=False,
                    )
                    self.assertEqual(no_run_doc.returncode, 2)
                    no_run_report = json.loads(no_run_doc.stdout)
                    self.assertFalse(no_run_report['ok'])
                    self.assertEqual(no_run_report['verified_count'], 0)
                    self.assertIn('omitted run_id', no_run_report['endpoints'][0]['error'])

                    bridge_run_id[0] = 'cross-tool-roundtrip-1'
                    # Teardown smoke MUST fail while the bridge is still reachable.
                    err_live = io.StringIO()
                    with contextlib.redirect_stderr(err_live):
                        rc_teardown_fail = mcp_e2e.run_smoke(
                            manifest_path=mpath, staged_path=staged, expect_stopped=True
                        )
                    self.assertEqual(rc_teardown_fail, 1)
                    self.assertIn('bridge still reachable', err_live.getvalue())
                finally:
                    stop_evt.set()
                    srv.close()
                    thread.join(timeout=2)
                    sock_path.unlink(missing_ok=True)

    def test_check_installed_idle_skips_on_non_windows(self):
        ok, msg = mcp_e2e.check_installed_idle(platform='linux')
        self.assertTrue(ok)
        self.assertIn('skipped', msg)

    def test_manifest_cli_rejects_installed_port(self):
        with tempfile.TemporaryDirectory() as tmp:
            out_path = pathlib.Path(tmp) / 'run-manifest.json'
            err = io.StringIO()
            with contextlib.redirect_stderr(err):
                rc = mcp_e2e.main([
                    'manifest', 'create',
                    '--out', str(out_path),
                    '--port', 'http=47989',
                ])
            self.assertEqual(rc, 1)
            self.assertFalse(out_path.exists())
            self.assertIn('collides', err.getvalue())


if __name__ == '__main__':
    unittest.main()
