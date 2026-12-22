import argparse, io, json, pathlib, subprocess, sys, tempfile, unittest
from unittest import mock
try:
    import linkspeed as ls
except ModuleNotFoundError as exc:
    # A missing module under test is an error, never a skip; only a missing
    # third-party dependency (cryptography/requests, via linkspeed) skips.
    if exc.name == 'linkspeed':
        raise
    raise unittest.SkipTest(f'requires optional dependency ({exc.name})')


class LinkSpeedHarness(unittest.TestCase):
    """A client that cannot reach the host must fail its own arm, never pass off an earlier run's files."""

    def test_client_output_is_cleared_before_the_client_starts(self):
        calls = []
        nuc = lambda *command, **kw: calls.append(('nuc', command))
        popen = lambda command, **kw: calls.append(('popen', command)) or 'client'
        spec = ls.arms()['r50-hevc-hi'] | {'name': 'r50-hevc-hi@b'}
        with mock.patch.object(ls, 'nuc', nuc), mock.patch.object(ls.subprocess, 'Popen', popen):
            self.assertEqual(ls.start_client(spec), 'client')
        self.assertEqual(calls[0], ('nuc', ('docker', 'exec', 'ljs', 'rm', '-rf', '--', '/work/r50-hevc-hi@b')))
        self.assertEqual(calls[1][0], 'popen')
        self.assertIn('linkspeed_client.py', calls[1][1][-1])
        self.assertTrue(calls[1][1][-1].endswith(' /work/r50-hevc-hi@b'))

    def test_client_does_not_start_when_the_old_output_cannot_be_removed(self):
        popen = mock.Mock()
        with mock.patch.object(ls, 'nuc', side_effect=RuntimeError('ssh nuc: rm failed')), \
                mock.patch.object(ls.subprocess, 'Popen', popen):
            with self.assertRaisesRegex(RuntimeError, 'rm failed'):
                ls.start_client(ls.arms()['r50-hevc-hi'])
        popen.assert_not_called()

    def test_firewall_rule_failure_asks_for_an_elevated_shell(self):
        host = ls.Host(r'C:\pkg')
        denied = subprocess.CompletedProcess([], 1, '', 'Access is denied.\r\n')
        with mock.patch.object(ls.subprocess, 'run', return_value=denied):
            with self.assertRaisesRegex(RuntimeError, r'elevated shell.*Access is denied\.\)$'):
                host.firewall(True)
            host.firewall(False)  # removing a rule that was never added stays quiet
        with mock.patch.object(ls.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, '', '')) as run:
            host.firewall(True)
        script = run.call_args.args[0][-1]
        self.assertIn('-ErrorAction Stop', script)
        self.assertIn('exit 1', script)
        quoted = ls.Host(r"C:\O'Brien\pkg")
        with mock.patch.object(ls.subprocess, 'run', return_value=subprocess.CompletedProcess([], 0, '', '')) as run:
            quoted.firewall(True)
        expected_exe = str(quoted.package / 'butterpollo.exe').replace("'", "''")
        self.assertIn(f"-Program '{expected_exe}'", run.call_args.args[0][-1])

    def test_release_lock_only_removes_lock_owned_by_linkspeed(self):
        with tempfile.TemporaryDirectory() as directory:
            lock = pathlib.Path(directory) / 'GPU-LOCK'
            lock.write_text('other-job /tmp/link-speed/work', encoding='utf-8')
            with mock.patch.object(ls, 'LOCK', lock):
                ls.release_lock()
                self.assertTrue(lock.exists())
                lock.write_text(f'{ls.LOCK_NAME} 2026-12-20T11:00:00', encoding='utf-8')
                ls.release_lock()
                self.assertFalse(lock.exists())

    def test_elevation_check(self):
        for admin in (0, 1):
            with mock.patch('ctypes.windll', mock.Mock(**{'shell32.IsUserAnAdmin.return_value': admin}), create=True):
                if admin:
                    ls.require_elevated()
                else:
                    with self.assertRaisesRegex(RuntimeError, 'needs an elevated shell'):
                        ls.require_elevated()

    def test_run_without_elevation_stops_before_the_lock(self):
        args = argparse.Namespace(arms=['r50-hevc-hi'], package=r'C:\pkg', work=None, wait=60, config=[], content_height=0,
                                  keep_memory=False)
        with tempfile.TemporaryDirectory() as directory:
            args.work = directory
            with mock.patch.object(ls, 'require_elevated', side_effect=RuntimeError('needs an elevated shell')), \
                    mock.patch.object(ls, 'installed_idle') as idle, mock.patch.object(ls, 'take_lock') as lock:
                with self.assertRaisesRegex(RuntimeError, 'elevated shell'):
                    ls.run(args)
        idle.assert_not_called(); lock.assert_not_called()

    def test_missing_frames_carries_the_client_error(self):
        with tempfile.TemporaryDirectory() as directory:
            out = pathlib.Path(directory)
            spec = ls.arms()['r50-hevc-hi']
            (out / 'spec.json').write_text(json.dumps(dict(spec, steps_issued=[])))
            (out / 'runner.log').write_text('Traceback (most recent call last):\n  ...\n'
                                            "requests.exceptions.ConnectTimeout: HTTPSConnectionPool(host='192.168.4.69', port=48318)\n")
            result = ls.analyse(out)
            self.assertTrue(result['error'].startswith('no frames.csv (client: requests.exceptions.ConnectTimeout'), result['error'])
            self.assertEqual(json.loads((out / 'result.json').read_text())['error'], result['error'])
            self.assertEqual(result['client_exit'], 'none')

    def test_client_choices_reach_the_container_and_the_result(self):
        calls = []
        nuc = lambda *command, **kw: None
        popen = lambda command, **kw: calls.append(command) or 'client'
        spec = ls.arms()['wifi']
        env = {'LINKSPEED_CLIENT_FEC': 'auto', 'LINKSPEED_CLIENT_PROBE': '1'}
        with mock.patch.dict(ls.os.environ, env), mock.patch.object(ls, 'nuc', nuc), \
                mock.patch.object(ls.subprocess, 'Popen', popen):
            ls.start_client(spec)
        self.assertIn("docker exec -e LINKSPEED_CLIENT_FEC=auto -e LINKSPEED_CLIENT_PROBE=1 ljs python3", calls[0][-1])
        with mock.patch.dict(ls.os.environ, {'LINKSPEED_CLIENT_FEC': '', 'LINKSPEED_CLIENT_PROBE': ''}):
            self.assertEqual(ls.client_env(), [])
        with tempfile.TemporaryDirectory() as directory:
            out = pathlib.Path(directory)
            (out / 'spec.json').write_text(json.dumps(dict(spec, steps_issued=[], client_choices=env)))
            (out / 'probe.json').write_text(json.dumps({'mbps': 140.0, 'first_kbps': 20000}))
            result = ls.analyse(out)
            self.assertEqual(result['client_choices'], env)
            self.assertEqual(result['probe']['first_kbps'], 20000)

    def test_host_start_closes_stdout_log_handle_in_parent(self):
        with tempfile.TemporaryDirectory() as directory:
            profile = pathlib.Path(directory) / 'profile'
            (profile / 'logs').mkdir(parents=True)
            (profile / 'logs' / 'butterpollo.log').write_text('encoder capability probe completed\n')
            opened = []

            class FakeProc:
                pid = 1234

                def poll(self):
                    return None

            def fake_popen(*args, **kwargs):
                opened.append(kwargs['stdout'])
                return FakeProc()

            session = mock.Mock()
            session.get.return_value = mock.Mock(ok=True)
            with mock.patch.object(ls, 'PROFILE', profile), \
                    mock.patch.object(ls.requests, 'Session', return_value=session), \
                    mock.patch.object(ls.time, 'sleep', return_value=None), \
                    mock.patch.object(ls.subprocess, 'CREATE_NO_WINDOW', 0x08000000, create=True), \
                    mock.patch.object(ls.subprocess, 'Popen', side_effect=fake_popen):
                host = ls.Host(directory)
                with mock.patch.object(host, 'firewall'):
                    host.start()
            self.assertEqual(len(opened), 1)
            self.assertTrue(opened[0].closed)

    def test_step_channel_waits_for_completion_and_surfaces_failures(self):
        for marker, expect_error in (('linkshape: rate 15\nSHAPE_DONE:0\n', None),
                                     ('tc failed\nSHAPE_DONE:2\n', 'exited 2')):
            with self.subTest(marker=marker.strip()):
                with tempfile.TemporaryDirectory() as directory:
                    root = pathlib.Path(directory)
                    profile = root / 'profile'
                    (profile / 'record').mkdir(parents=True)
                    (profile / 'logs').mkdir(parents=True)
                    log_path = profile / 'logs' / 'butterpollo.log'
                    log_path.write_text('')
                    work = root / 'work'
                    work.mkdir()

                    host = mock.Mock(web='https://h:1', log=log_path, client_uuid='u')
                    admin = mock.Mock()
                    spec = dict(ls.arms()['r50-hevc-hi'], name='step-test', seconds=1, steps=[(0, 15)])

                    sampler_instance = mock.Mock()
                    sampler_instance.first_live = 0.0
                    sampler_instance.stop_flag = ls.threading.Event()

                    class FakeStdin(io.StringIO):
                        def __init__(self, event):
                            super().__init__()
                            self.event = event
                            self.written = []

                        def write(self, s):
                            self.written.append(s)
                            return super().write(s)

                        def flush(self):
                            super().flush()
                            self.event.set()

                    class FakeStdout:
                        def __init__(self, text, done):
                            self._lines = iter(text.splitlines(keepends=True))
                            self.done = done
                            self.closed = False

                        def __iter__(self):
                            return self

                        def __next__(self):
                            try:
                                line = next(self._lines)
                            except StopIteration:
                                self.done.set()
                                raise
                            if line.startswith('SHAPE_DONE:'):
                                self.done.set()
                            return line

                        def close(self):
                            self.closed = True

                    step_sent = ls.threading.Event()
                    step_done = ls.threading.Event()
                    channel = mock.Mock()
                    channel.stdin = FakeStdin(step_sent)
                    channel.stdout = FakeStdout(marker, step_done)

                    client = mock.Mock()
                    client.poll.return_value = None

                    def fake_communicate(timeout=None):
                        (profile / 'record' / 'host-1.csv').write_text('footer\n')
                        self.assertTrue(step_sent.wait(timeout=2), 'stepper never sent step command')
                        self.assertTrue(step_done.wait(timeout=2), 'stepper never read SHAPE_DONE')
                        return ('ok', '')

                    client.communicate.side_effect = fake_communicate

                    with mock.patch.object(ls, 'PROFILE', profile), \
                            mock.patch.object(ls, 'Sampler', return_value=sampler_instance), \
                            mock.patch.object(ls, 'shape'), \
                            mock.patch.object(ls, 'start_client', return_value=client), \
                            mock.patch.object(ls.subprocess, 'Popen', return_value=channel) as popen, \
                            mock.patch.object(ls.subprocess, 'run'), \
                            mock.patch.object(ls.tr, 'has_footer', return_value=True), \
                            mock.patch.object(ls, 'analyse', return_value={'passed': True}), \
                            mock.patch.object(ls.time, 'sleep', return_value=None):
                        if expect_error is None:
                            res = ls.run_arm(spec, host, work, admin)
                            self.assertEqual(res, {'passed': True})
                            issued = json.loads((work / spec['name'] / 'spec.json').read_text())['steps_issued']
                            self.assertEqual(len(issued), 1)
                            self.assertEqual(issued[0]['rate'], 15)
                        else:
                            with self.assertRaisesRegex(RuntimeError, expect_error):
                                ls.run_arm(spec, host, work, admin)

                    self.assertEqual(popen.call_args.kwargs['stdout'], ls.subprocess.PIPE)
                    self.assertEqual(popen.call_args.kwargs['stderr'], ls.subprocess.STDOUT)
                    self.assertIn('SHAPE_DONE:', ''.join(channel.stdin.written))
                    self.assertTrue(channel.stdin.closed)
                    self.assertTrue(channel.stdout.closed)
                    channel.wait.assert_called_once_with(timeout=10)
                    self.assertTrue(sampler_instance.stop_flag.is_set())
                    sampler_instance.join.assert_called_once_with(timeout=5)

    def test_hung_step_channel_kills_process_before_closing_stdout(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            profile = root / 'profile'
            (profile / 'record').mkdir(parents=True)
            (profile / 'logs').mkdir(parents=True)
            log_path = profile / 'logs' / 'butterpollo.log'
            log_path.write_text('')
            work = root / 'work'
            work.mkdir()

            host = mock.Mock(web='https://h:1', log=log_path, client_uuid='u')
            admin = mock.Mock()
            spec = dict(ls.arms()['r50-hevc-hi'], name='hung-step-test', seconds=1, steps=[(0, 15)])

            sampler_instance = mock.Mock()
            sampler_instance.first_live = 0.0
            sampler_instance.stop_flag = ls.threading.Event()

            proc = subprocess.Popen(
                [sys.executable, '-c', 'import sys, time; sys.stdout.write("READY\\n"); sys.stdout.flush(); time.sleep(60)'],
                text=True,
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                bufsize=1,
            )
            self.addCleanup(lambda: (proc.kill(), proc.wait()) if proc.poll() is None else None)

            events = []
            step_sent = ls.threading.Event()

            class TrackingStdin:
                def __init__(self, inner):
                    self._inner = inner

                @property
                def closed(self):
                    return self._inner.closed

                def write(self, s):
                    return self._inner.write(s)

                def flush(self):
                    self._inner.flush()
                    step_sent.set()

                def close(self):
                    events.append('stdin.close')
                    self._inner.close()

            orig_stdout_close = proc.stdout.close

            class HungChannel:
                def __init__(self, inner):
                    self._inner = inner
                    self.stdin = TrackingStdin(inner.stdin)
                    self.stdout = inner.stdout
                    self._killed = False

                def wait(self, timeout=None):
                    events.append(('wait', timeout))
                    if not self._killed:
                        raise subprocess.TimeoutExpired('ssh', timeout)
                    return self._inner.wait(timeout=timeout)

                def kill(self):
                    events.append('kill')
                    self._killed = True
                    self._inner.kill()

            def tracked_stdout_close():
                events.append('stdout.close')
                return orig_stdout_close()

            proc.stdout.close = tracked_stdout_close
            channel = HungChannel(proc)

            client = mock.Mock()
            client.poll.return_value = None

            def abort_after_step(*args, **kwargs):
                self.assertTrue(step_sent.wait(timeout=5), 'stepper never sent step command')
                # Allow stepper to block inside CPython's TextIOWrapper read on real proc.stdout.
                ls.time.sleep(0.05)
                raise RuntimeError('simulated abort')

            client.communicate.side_effect = abort_after_step

            with mock.patch.object(ls, 'PROFILE', profile), \
                    mock.patch.object(ls, 'Sampler', return_value=sampler_instance), \
                    mock.patch.object(ls, 'shape'), \
                    mock.patch.object(ls, 'start_client', return_value=client), \
                    mock.patch.object(ls.subprocess, 'Popen', return_value=channel), \
                    mock.patch.object(ls.subprocess, 'run'):
                with self.assertRaisesRegex(RuntimeError, 'simulated abort'):
                    ls.run_arm(spec, host, work, admin)

            self.assertIsNotNone(proc.poll(), 'hung channel process must be terminated')
            self.assertTrue(channel.stdin.closed)
            self.assertTrue(channel.stdout.closed)
            self.assertIn('kill', events)
            self.assertIn('stdout.close', events)
            self.assertLess(events.index('kill'), events.index('stdout.close'))


class LinkSpeedClient(unittest.TestCase):
    """What the NUC client asks for must match Nightjar: rlFecPercentage values and the probe's first bitrate."""

    def setUp(self):
        import linkspeed_client
        self.client = linkspeed_client

    def test_fec_choices(self):
        for value in ('host', 'auto', '0', '20', '255'):
            self.assertEqual(self.client.fec_choice(value), value)
        for value in (None, ''):
            self.assertIsNone(self.client.fec_choice(value))
        for value in ('256', '-1', 'Auto', '1e2', ' 5', '0020'):
            with self.assertRaises(SystemExit):
                self.client.fec_choice(value)

    def test_first_bitrate_is_a_share_of_the_probe_never_above_the_setting(self):
        self.assertEqual(self.client.first_bitrate_kbps(20000, 500.0), 20000)
        self.assertEqual(self.client.first_bitrate_kbps(75000, 50.0), 40000)
        self.assertEqual(self.client.first_bitrate_kbps(20000, 1.0), 2000)

    def test_probe_counts_a_body_the_host_cut_short(self):
        class Response:
            def __enter__(self): return self
            def __exit__(self, *a): return False
            def raise_for_status(self): pass
            def iter_content(self, size): return [b'x' * 65536] * 8
        session = mock.Mock()
        session.get.return_value = Response()
        measured = self.client.probe(session, 'https://h:1')
        self.assertEqual(measured['bytes'], 8 * 65536)
        self.assertGreater(measured['mbps'], 0)
        session.get.assert_called_once()
        self.assertEqual(session.get.call_args.kwargs['params'], {'bytes': 4 * 1024 * 1024})
        session.get.return_value.iter_content = lambda size: []
        with self.assertRaisesRegex(RuntimeError, 'returned 0 bytes'):
            self.client.probe(session, 'https://h:1')


if __name__ == '__main__':
    unittest.main()
