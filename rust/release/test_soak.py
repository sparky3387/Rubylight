import copy, csv, json, pathlib, tempfile, unittest
from unittest.mock import Mock, patch
from soak_result import audio_windows, fault_outcome, load_limit, resource_growth, video_windows
try:
    from soak import cases, gpu_load_command, hdr_skip_reason, login_host, main, soak_status
    from e2e_host import stage_fault_host
    import requests
except ModuleNotFoundError as exc:
    # A missing module under test is an error, never a skip; only a missing
    # third-party dependency (requests/urllib3, via soak/e2e_host) skips.
    if exc.name in ('soak', 'e2e_host'):
        raise
    raise unittest.SkipTest(f'requires optional dependency ({exc.name})')


class SoakMeasurements(unittest.TestCase):
    def test_only_a_gpu_hang_stops_the_hardware_batch(self):
        self.assertEqual(soak_status(dict(passed=False, gpu_hang='encoder stalled')), ('HANG', 3))
        self.assertEqual(soak_status(dict(passed=False)), ('FAIL', 1))
        self.assertEqual(soak_status(dict(passed=False, limited='decoder starved')), ('LIMITED', 0))
        self.assertEqual(soak_status(dict(passed=True)), ('PASS', 0))

    def test_restarted_host_uses_fresh_session_and_tokens(self):
        with requests.Session() as admin:
            admin.trust_env = False
            admin.cookies.set('session', 'old')
            admin.headers.update({'X-CSRF-Token': 'stale', 'Accept': 'application/json'})
            responses = [Mock(), Mock()]
            responses[0].json.return_value = {'csrf_token': 'anonymous'}
            responses[1].json.return_value = {'csrf_token': 'authenticated'}
            with patch.object(admin, 'send', side_effect=responses) as send:
                login_host(admin, 'https://127.0.0.1')
            token, login = [call.args[0] for call in send.call_args_list]
            self.assertNotIn('X-CSRF-Token', token.headers)
            self.assertNotIn('Cookie', token.headers)
            self.assertNotIn('Cookie', login.headers)
            self.assertEqual(login.headers['X-CSRF-Token'], 'anonymous')
            self.assertEqual(admin.headers['X-CSRF-Token'], 'authenticated')
            self.assertEqual(admin.headers['Accept'], 'application/json')

    def test_startup_failure_preserves_original_error_in_report(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            for name in ('butterpollo.exe', 'client.exe', 'gpu_load.exe', 'audio_probe.exe', 'motion_probe.exe'):
                (root / name).touch()
            argv = ['soak.py', '--package', directory, '--client', str(root / 'client.exe'),
                    '--gpu-load', str(root / 'gpu_load.exe'), '--work', str(root / 'work')]
            with (patch('sys.argv', argv), patch('soak.wait_idle'), patch('soak.socket.socket'),
                  patch('soak.prepare', return_value=({}, {}, {'warning': None})),
                  patch('soak.create_job', return_value=(Mock(), 1)), patch('soak.subprocess') as processes,
                  patch('builtins.print')):
                processes.Popen.return_value.poll.return_value = 1
                self.assertEqual(main(), 1)
            report = json.loads(next((root / 'work').glob('*/result.json')).read_text())
            self.assertFalse(report['passed'])
            self.assertIn('isolated host did not become ready', report['fatal'])

    def test_one_guard_catches_startup_pairing_and_http_failures_before_another_case(self):
        from gpu_hang import Guard
        for phase in ('startup', 'pairing', 'http', 'between'):
            with self.subTest(phase=phase), tempfile.TemporaryDirectory() as directory:
                root = pathlib.Path(directory)
                for name in ('butterpollo.exe', 'client.exe', 'gpu_load.exe', 'audio_probe.exe', 'motion_probe.exe'):
                    (root / name).touch()
                argv = ['soak.py', '--package', directory, '--client', str(root / 'client.exe'),
                        '--gpu-load', str(root / 'gpu_load.exe'), '--work', str(root / 'work')]
                display = dict(display_name='test', width=1920, height=1080, refresh_hz=60, hdr=False)
                log = None
                attempts = []

                def prepare(args, run, port):
                    nonlocal log
                    log = run / 'config/logs/butterpollo.log'
                    log.parent.mkdir(parents=True)
                    (run / 'config/sunshine.conf').write_text('capture=wgc')
                    return {}, display, dict(id='test', warning=None)

                def hang():
                    with log.open('a') as output:
                        output.write('slow encoder call call="AMF QueryOutput" elapsed_ms=3000\n')

                def spawn(command, **kwargs):
                    process = Mock(_handle=1, pid=1, returncode=0)
                    process.poll.return_value = None
                    if command[0].endswith('butterpollo.exe'):
                        log.write_text('encoder capability probe completed\n')
                        if phase == 'startup':
                            hang()
                    if 'hevc' in command:
                        process.poll.return_value = 0
                        if phase == 'pairing':
                            hang()
                            process.returncode = 1
                        else:
                            (kwargs['cwd'] / 'pair/pairing.json').write_text('{"appid":1,"uuid":"test"}')
                    return process

                def patch_config(*args, **kwargs):
                    attempts.append(1)
                    if phase == 'http':
                        hang()
                    raise requests.Timeout('HTTP timeout')

                def idle(*args, **kwargs):
                    if phase == 'between' and attempts:
                        hang()

                with (patch('sys.argv', argv), patch('soak.wait_idle', side_effect=idle), patch('soak.socket.socket'),
                      patch('soak.prepare', side_effect=prepare), patch('soak.create_job', return_value=(Mock(), 1)),
                      patch('soak.subprocess.Popen', side_effect=spawn), patch('soak.subprocess.CREATE_NO_WINDOW', 0, create=True),
                      patch('soak.Guard', side_effect=lambda path: Guard(path, root / 'reports')) as guard,
                      patch('soak.login_host'), patch('soak.snapshot', return_value={}), patch('soak.time.sleep'),
                      patch('soak.receiver_environment', return_value={}), patch('soak.INSTALLED_LOG', root / 'client.exe'),
                      patch('soak.requests.Session') as session, patch('soak.session_request'), patch('builtins.print')):
                    session.return_value.get.return_value.json.return_value = {}
                    session.return_value.patch.side_effect = patch_config
                    self.assertEqual(main(), 3)
                    guard.assert_called_once_with(log)
                report = json.loads(next((root / 'work').glob('*/result.json')).read_text())
                self.assertIn('AMF QueryOutput', report['gpu_hang'])
                self.assertFalse(report['passed'])
                self.assertEqual(len(attempts), int(phase in ('http', 'between')))
                if phase == 'http':
                    self.assertEqual(report['results'][0]['gpu_hang'], report['gpu_hang'])

    def test_diagnostic_output_and_report_failures_cannot_override_gpu_hang_exit_code(self):
        from gpu_hang import Guard
        for report_writable in (True, False):
            with self.subTest(report_writable=report_writable), tempfile.TemporaryDirectory() as directory:
                root = pathlib.Path(directory)
                for name in ('butterpollo.exe', 'client.exe', 'gpu_load.exe', 'audio_probe.exe', 'motion_probe.exe'):
                    (root / name).touch()
                argv = ['soak.py', '--package', directory, '--client', str(root / 'client.exe'),
                        '--gpu-load', str(root / 'gpu_load.exe'), '--work', str(root / 'work')]
                display = dict(display_name='test', width=1920, height=1080, refresh_hz=60, hdr=False)
                log = None
                hang_triggered = False

                def prepare(args, run, port):
                    nonlocal log
                    log = run / 'config/logs/butterpollo.log'
                    log.parent.mkdir(parents=True)
                    (run / 'config/sunshine.conf').write_text('capture=wgc')
                    return {}, display, dict(id='test', warning=None)

                def spawn(command, **kwargs):
                    nonlocal hang_triggered
                    process = Mock(_handle=1, pid=1, returncode=0)
                    process.poll.return_value = None
                    if command[0].endswith('butterpollo.exe'):
                        log.write_text('encoder capability probe completed\n'
                                       'slow encoder call call="AMF QueryOutput" elapsed_ms=3000\n')
                        hang_triggered = True
                    return process

                real_write = None
                import soak as soak_mod
                real_write = soak_mod.write

                def maybe_fail_write(path, value):
                    if not report_writable and hang_triggered and path.name == 'result.json':
                        raise OSError('disk full')
                    return real_write(path, value)

                def failing_print(*args, **kwargs):
                    if hang_triggered:
                        raise OSError('broken pipe on diagnostic output')

                with (patch('sys.argv', argv), patch('soak.wait_idle'), patch('soak.socket.socket'),
                      patch('soak.prepare', side_effect=prepare), patch('soak.create_job', return_value=(Mock(), 1)),
                      patch('soak.subprocess.Popen', side_effect=spawn), patch('soak.subprocess.CREATE_NO_WINDOW', 0, create=True),
                      patch('soak.Guard', side_effect=lambda path: Guard(path, root / 'reports')),
                      patch('soak.login_host'), patch('soak.snapshot', return_value={}), patch('soak.time.sleep'),
                      patch('soak.write', side_effect=maybe_fail_write), patch('builtins.print', side_effect=failing_print)):
                    self.assertEqual(main(), 3)
                if report_writable:
                    report = json.loads(next((root / 'work').glob('*/result.json')).read_text())
                    self.assertIn('AMF QueryOutput', report['gpu_hang'])
                    self.assertFalse(report['passed'])

    def test_unreadable_host_log_does_not_suppress_watchdog_hang_exit_3(self):
        from gpu_hang import Guard
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory).resolve()
            for name in ('butterpollo.exe', 'client.exe', 'gpu_load.exe', 'audio_probe.exe', 'motion_probe.exe'):
                (root / name).touch()
            reports = root / 'reports'
            (reports / 'WATCHDOG').mkdir(parents=True)
            argv = ['soak.py', '--package', str(root), '--client', str(root / 'client.exe'),
                    '--gpu-load', str(root / 'gpu_load.exe'), '--work', str(root / 'work')]
            display = dict(display_name='test', width=1920, height=1080, refresh_hz=60, hdr=False)
            log = None
            block_log_open = False
            real_open = pathlib.Path.open

            def prepare(args, run, port):
                nonlocal log
                log = (run / 'config/logs/butterpollo.log').resolve()
                log.parent.mkdir(parents=True)
                (run / 'config/sunshine.conf').write_text('capture=wgc')
                return {}, display, dict(id='test', warning=None)

            def guarded_open(path_self, *args, **kwargs):
                if block_log_open and log is not None and path_self.resolve() == log:
                    raise PermissionError(13, 'host log locked', str(path_self))
                return real_open(path_self, *args, **kwargs)

            def spawn(command, **kwargs):
                process = Mock(_handle=1, pid=1, returncode=0)
                process.poll.return_value = None
                if command[0].endswith('butterpollo.exe'):
                    log.write_text('encoder capability probe completed\n')
                if 'hevc' in command:
                    process.poll.return_value = 0
                    (kwargs['cwd'] / 'pair/pairing.json').write_text('{"appid":1,"uuid":"test"}')
                return process

            def fail_http(*args, **kwargs):
                nonlocal block_log_open
                block_log_open = True
                (reports / 'WATCHDOG' / 'WATCHDOG-20261220-0303.dmp').write_bytes(b'dump')
                raise requests.Timeout('HTTP timeout')

            with (patch('sys.argv', argv), patch('soak.wait_idle'), patch('soak.socket.socket'),
                  patch('soak.prepare', side_effect=prepare), patch('soak.create_job', return_value=(Mock(), 1)),
                  patch('soak.subprocess.Popen', side_effect=spawn), patch('soak.subprocess.CREATE_NO_WINDOW', 0, create=True),
                  patch('soak.Guard', side_effect=lambda path: Guard(path, reports)),
                  patch('soak.login_host'), patch('soak.snapshot', return_value={}), patch('soak.time.sleep'),
                  patch('soak.receiver_environment', return_value={}), patch('soak.INSTALLED_LOG', root / 'client.exe'),
                  patch('soak.requests.Session') as session, patch('soak.session_request'),
                  patch.object(pathlib.Path, 'open', guarded_open), patch('builtins.print')):
                session.return_value.get.return_value.json.return_value = {}
                session.return_value.patch.side_effect = fail_http
                self.assertEqual(main(), 3)
            report = json.loads(next((root / 'work').glob('*/result.json')).read_text())
            self.assertIn('WATCHDOG-20261220-0303.dmp', report['gpu_hang'])
            self.assertIn('PermissionError', report['host_log_error'])
            self.assertFalse(report['passed'])

    def test_broken_stdout_and_stderr_pipes_preserve_exit_code_3_in_subprocess(self):
        import os
        import subprocess
        import sys
        release_dir = str(pathlib.Path(__file__).resolve().parent)
        driver = (
            "import pathlib, sys\n"
            "from unittest.mock import Mock, patch\n"
            f"sys.path.insert(0, {release_dir!r})\n"
            "import soak\n"
            "from gpu_hang import Guard\n"
            "def run():\n"
            "    mode, directory = sys.argv[1], sys.argv[2]\n"
            "    root = pathlib.Path(directory)\n"
            "    for n in ('butterpollo.exe', 'client.exe', 'gpu_load.exe', 'audio_probe.exe', 'motion_probe.exe'):\n"
            "        (root / n).touch()\n"
            "    reports = root / 'reports'\n"
            "    (reports / 'WATCHDOG').mkdir(parents=True, exist_ok=True)\n"
            "    argv = ['soak.py', '--package', directory, '--client', str(root / 'client.exe'),\n"
            "            '--gpu-load', str(root / 'gpu_load.exe'), '--work', str(root / 'work')]\n"
            "    display = dict(display_name='test', width=1920, height=1080, refresh_hz=60, hdr=False)\n"
            "    log = None\n"
            "    hang_triggered = False\n"
            "    def prepare(args, run_dir, port):\n"
            "        nonlocal log\n"
            "        log = run_dir / 'config/logs/butterpollo.log'\n"
            "        log.parent.mkdir(parents=True)\n"
            "        (run_dir / 'config/sunshine.conf').write_text('capture=wgc')\n"
            "        return {}, display, dict(id='test', warning=None)\n"
            "    def spawn(command, **kw):\n"
            "        nonlocal hang_triggered\n"
            "        p = Mock(_handle=1, pid=1, returncode=0); p.poll.return_value = None\n"
            "        if str(command[0]).endswith('butterpollo.exe'):\n"
            "            log.write_text('encoder capability probe completed\\n'\n"
            "                           'slow encoder call call=\"AMF QueryOutput\" elapsed_ms=3000\\n')\n"
            "            hang_triggered = True\n"
            "        return p\n"
            "    real_write = soak.write\n"
            "    def maybe_fail_report(path, value):\n"
            "        if mode == 'stderr' and hang_triggered and path.name == 'result.json':\n"
            "            raise OSError('disk full')\n"
            "        return real_write(path, value)\n"
            "    with (patch('sys.argv', argv), patch('soak.wait_idle'), patch('soak.socket.socket'),\n"
            "          patch('soak.prepare', side_effect=prepare), patch('soak.create_job', return_value=(Mock(), 1)),\n"
            "          patch('soak.subprocess.Popen', side_effect=spawn), patch('soak.subprocess.CREATE_NO_WINDOW', 0, create=True),\n"
            "          patch('soak.Guard', side_effect=lambda path: Guard(path, reports)),\n"
            "          patch('soak.login_host'), patch('soak.snapshot', return_value={}), patch('soak.time.sleep'),\n"
            "          patch('soak.write', side_effect=maybe_fail_report)):\n"
            "        soak._cli()\n"
            "run()\n"
        )
        for mode in ('stdout', 'stderr'):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as directory:
                read_fd, write_fd = os.pipe()
                os.close(read_fd)
                try:
                    kwargs = {'stdout': write_fd} if mode == 'stdout' else {'stderr': write_fd}
                    proc = subprocess.run(
                        [sys.executable, '-c', driver, mode, directory],
                        timeout=15,
                        **kwargs,
                    )
                finally:
                    os.close(write_fd)
                self.assertEqual(proc.returncode, 3)

    def test_fault_host_stages_packaged_audio_runtime_without_changing_sources(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            package, debug = root / 'package', root / 'debug'
            package.mkdir(); debug.mkdir()
            (package / 'butterpollo.exe').write_bytes(b'release')
            (package / 'libopus-0.dll').write_bytes(b'opus')
            (package / 'dependency.dll').write_bytes(b'dependency')
            (package / 'other.txt').write_text('unrelated')
            binary = debug / 'butterpollo.exe'
            binary.write_bytes(b'debug')
            staged = stage_fault_host(package, binary, root / 'fault-host')
            self.assertEqual(staged.read_bytes(), b'debug')
            self.assertEqual((staged.parent / 'libopus-0.dll').read_bytes(), b'opus')
            self.assertEqual((staged.parent / 'dependency.dll').read_bytes(), b'dependency')
            self.assertEqual(len(list(staged.parent.iterdir())), 3)
            self.assertEqual(list(debug.iterdir()), [binary])
            self.assertEqual((package / 'butterpollo.exe').read_bytes(), b'release')

    def test_missing_csv_schema_differs_from_no_decoded_samples(self):
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            for name, read, header in (
                    ('video.csv', lambda p: video_windows(p, 60),
                     'wire_frame,arrival_ms,host_ms,decode_ms,render_frame,render_qpc,picture_age_ms,first_packet_us,assembled_us,presentation_us,frame_type\n'),
                    ('audio.csv', audio_windows, 'arrival_ms,samples,min_rms,max_rms\n')):
                with self.subTest(channel=name):
                    path = root / name
                    with self.assertRaisesRegex(ValueError, 'receiver did not emit time-series'):
                        read(path)
                    path.write_text(header.replace('arrival_ms,', ''))
                    with self.assertRaisesRegex(ValueError, 'missing time-series fields: arrival_ms; rebuild'):
                        read(path)
                    path.write_text(header)
                    self.assertEqual(read(path), [])

    def test_long_cases_retain_all_codecs_and_alternate_load(self):
        streams = cases('long')[:6]
        self.assertEqual([s['load'] for s in streams], [False, True, True, False, False, True])
        self.assertTrue(all(1200 <= s['seconds'] <= 1800 for s in streams))
        self.assertEqual(sum(s.get('churn', False) for s in cases('short')), 52)
        self.assertTrue(any(s.get('resume') for s in cases('short')))
        persistent = next(s for s in cases('short') if s.get('fault') == 'encoder failure.persistent')
        self.assertEqual(persistent['seconds'], 40)

    def test_only_keeps_named_cases_at_their_normal_length(self):
        subset = cases('short', ['hevc-120-load', 'hevc-60-load'])
        self.assertEqual([s['name'] for s in subset], ['hevc-60-load', 'hevc-120-load'])
        self.assertEqual(subset, [s for s in cases('short') if s['name'] in ('hevc-60-load', 'hevc-120-load')])
        with self.assertRaisesRegex(ValueError, 'hevc-61-load'):
            cases('short', ['hevc-61-load'])

    def test_windows_detect_a_late_freeze_beyond_the_old_receiver_limit(self):
        with tempfile.TemporaryDirectory() as directory:
            path = pathlib.Path(directory) / 'frames.csv'
            lines = ['arrival_ms,assembled_us,picture_age_ms,render_frame,frame_type,decode_ms\n']
            for i in range(108001):
                lines.append(
                    f'{i * 1000 / 60},{i * 1e6 / 60},{12 if i < 107000 else 200},'
                    f'{min(i + 1, 107000)},{1 if i == 0 else 2},4\n'
                )
            path.write_text(''.join(lines), encoding='utf-8')
            windows = video_windows(path, 60)
            self.assertGreater(windows[-1]['elapsed_seconds'], 1700)
            self.assertLess(windows[-1]['fresh_fps'], 1)
            self.assertEqual(windows[-1]['picture_age_p99_ms'], 200)
            self.assertEqual(windows[-1]['decoder_mean_ms'], 4)

    def test_two_period_arrival_gaps_are_counted_without_calling_them_send_gaps(self):
        with tempfile.TemporaryDirectory() as directory:
            path = pathlib.Path(directory) / 'frames.csv'
            path.write_text('arrival_ms,assembled_us,picture_age_ms,render_frame,frame_type,decode_ms\n'
                            '0,0,10,1,1,4\n20,20000,12,2,2,6\n60,60000,14,3,2,5\n')
            window = video_windows(path, 60, 0)[0]
            self.assertEqual(window['arrival_stutters'], 1)
            self.assertEqual(window['idr_frames'], 1)
            self.assertEqual(window['decoder_mean_ms'], 5)

    def test_only_decoder_starvation_limits_same_gpu_load(self):
        result = dict(load=True, mode='1920x1080x60', passed=False,
                      failures=['steady frame rate is outside 97-103% of the requested rate',
                                'moving pictures were missing or repeated too often',
                                'a video window lost fresh pictures'],
                      receiver=dict(client_exit=0, steady_seconds=21.6, motion_coverage=1,
                                    decoder_mean_ms=20),
                      video_windows=[dict(elapsed_seconds=3, seconds=10, picture_coverage=1,
                                          fresh_fps=49, decoder_mean_ms=20)])
        self.assertEqual(load_limit(result), 'same-GPU decoder starved by the load; measure with a separate client')
        for failure in ('receiver interoperability failed', 'video was not fully decoded',
                        'the captured audio tone was silent or interrupted', 'missing measurements: decoder_mean_ms',
                        'host logged an error', 'devices or capture helpers remained after teardown', 'cancel: failed'):
            with self.subTest(failure=failure):
                self.assertIsNone(load_limit(result | dict(failures=result['failures'] + [failure])))
        self.assertIsNone(load_limit(result | dict(load=False)))
        self.assertIsNone(load_limit(result | dict(passed=True, failures=[])))
        for change in (dict(client_exit=1), dict(steady_seconds=2), dict(motion_coverage=.9),
                       dict(decoder_mean_ms=None), dict(decoder_mean_ms=1000 / 60),
                       dict(decoder_mean_ms=6.942), dict(decoder_mean_ms=float('inf'))):
            with self.subTest(change=change):
                self.assertIsNone(load_limit(result | dict(receiver=result['receiver'] | change)))
        for change in (dict(picture_coverage=.9), dict(decoder_mean_ms=4), dict(decoder_mean_ms=None)):
            with self.subTest(window=change):
                mixed = copy.deepcopy(result)
                mixed['video_windows'].append(mixed['video_windows'][0] | change)
                self.assertIsNone(load_limit(mixed))

    def test_audio_silence_is_not_hidden_by_later_good_blocks(self):
        with tempfile.TemporaryDirectory() as directory:
            path = pathlib.Path(directory) / 'audio.csv'
            path.write_text('arrival_ms,samples,min_rms,max_rms\n0,240,-1,0\n'
                            '3000,240,0.03,0.032\n4000,240,0,0\n10001,240,0.03,0.032\n')
            windows = audio_windows(path)
            self.assertFalse(windows[0]['continuous'])
            self.assertTrue(windows[1]['continuous'])

    def test_resource_warmup_plateau_passes_but_per_cycle_leaks_fail(self):
        warmup = [dict(working_set=i * 2**20, handles=i * 100, threads=i * 5) for i in range(5)]
        stable = [dict(working_set=128 * 2**20, handles=500, threads=30) for _ in range(26)]
        self.assertTrue(resource_growth(warmup + stable)['passed'])
        leaking = [dict(working_set=(128 + i * 5) * 2**20, handles=500 + i * 2, threads=30 + i) for i in range(26)]
        result = resource_growth(warmup + leaking)
        self.assertFalse(result['passed'])
        self.assertEqual(len(result['failures']), 3)
        self.assertFalse(resource_growth(stable[:5])['passed'])

    def test_fault_requires_fresh_pictures_or_explicit_error(self):
        def sample(seconds, frames):
            return dict(elapsed_seconds=seconds, sessions=[dict(frames_sent=frames)])
        before = [sample(5, 300)]
        good = before + [sample(12, 600), sample(17, 900)]
        window = dict(elapsed_seconds=12, seconds=5, fresh_fps=60, picture_coverage=1)
        self.assertFalse(fault_outcome(good, 7, 0, 'capture restarting', [], 60)['passed'])
        self.assertTrue(fault_outcome(good, 7, 0, 'capture restarting', [window], 60)['passed'])
        self.assertFalse(fault_outcome(good, 7, 0, '', [window], 60)['passed'])
        for change in (dict(fresh_fps=0), dict(picture_coverage=.9), dict(seconds=1),
                       dict(elapsed_seconds=3), dict(elapsed_seconds=28), dict(seconds=26)):
            with self.subTest(change=change):
                self.assertFalse(fault_outcome(good, 7, 0, 'capture restarting', [window | change], 60)['passed'])
        self.assertTrue(fault_outcome(before, 7, 1, 'session failed\nTERMINATED error=-1', [], 60)['passed'])
        self.assertFalse(fault_outcome(before, 7, 1, 'session failed\nTERMINATED error=0', [], 60)['passed'])

    def test_rc23_recovery_warning_and_next_video_window_pass(self):
        samples = [dict(elapsed_seconds=3.8371067, sessions=[dict(frames_sent=201, warnings=[])]),
                   dict(elapsed_seconds=12.8325853, sessions=[dict(frames_sent=726, warnings=[])]),
                   dict(elapsed_seconds=16.6674114, sessions=[dict(frames_sent=956, warnings=[])])]
        windows = [dict(elapsed_seconds=3.002728, seconds=9.9840329, frames=584,
                        fresh_fps=58.1929172, picture_coverage=1.0, arrival_stutters=1, idr_frames=1),
                   dict(elapsed_seconds=13.0033206, seconds=6.6929036, frames=406,
                        fresh_fps=60.5118532, picture_coverage=1.0, arrival_stutters=0, idr_frames=0)]
        for code in ('capture_recovery', 'encoder_recovery', 'encoder_compute_recovery'):
            with self.subTest(code=code):
                log = f'2026-10-08T12:04:34.039415Z  WARN butterpollo_core::session: Capture interrupted; reopening capture. code="{code}"'
                result = fault_outcome(samples, 8.5164757, 0, log, windows, 60)
                self.assertTrue(result['passed'])
                self.assertEqual(result['outcome'], 'recovered')
                self.assertAlmostEqual(result['recovery_observed_seconds'], 11.1797485)
                self.assertFalse(fault_outcome(samples, 8.5164757, 0, log, windows[:1], 60)['passed'])
                self.assertFalse(fault_outcome(samples, 8.5164757, 0, log, windows, 120)['passed'])
        self.assertFalse(fault_outcome(samples, 8.5164757, 0, 'code="audio_stopped"', windows, 60)['passed'])
        self.assertFalse(fault_outcome([], 8.5164757, 0, 'code="capture_recovery"', windows, 60)['passed'])

    def test_missing_barcode_does_not_make_repeated_picture_fresh_again(self):
        with tempfile.TemporaryDirectory() as directory:
            path = pathlib.Path(directory) / 'frames.csv'
            path.write_text(
                'arrival_ms,assembled_us,picture_age_ms,render_frame,frame_type,decode_ms\n'
                '0,0,10,1,1,4\n100,100000,12,2,2,4\n200,200000,-1,0,2,4\n300,300000,14,2,2,4\n1000,1000000,16,3,2,4\n'
            )
            window = video_windows(path, 60, 0)[0]
            # Fresh frames after frame 1 are only frame 2 (once) and frame 3 (once).
            self.assertAlmostEqual(window['fresh_fps'], 2.0)

    def test_gpu_load_is_fps_capped_and_hdr_switch_cases_skip_on_sdr_display(self):
        cmd = gpu_load_command('gpu_load.exe', 25)
        self.assertEqual(cmd, ['gpu_load.exe', 55, 1000, 60, 200])
        self.assertGreater(cmd[3], 0)

        sdr = dict(display_name=r'\\.\DISPLAY1', hdr=False)
        hdr = dict(display_name=r'\\.\DISPLAY1', hdr=True)
        for case in cases('short'):
            if '-hdr' in case['codec']:
                self.assertIsNotNone(hdr_skip_reason(case, sdr), case['name'])
                self.assertIsNone(hdr_skip_reason(case, hdr), case['name'])
            else:
                self.assertIsNone(hdr_skip_reason(case, sdr), case['name'])
                self.assertIsNone(hdr_skip_reason(case, hdr), case['name'])


if __name__ == '__main__':
    unittest.main()
