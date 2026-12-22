import pathlib, tempfile, unittest
from gpu_hang import EXIT_GPU_HANG, Guard, Scanner, hang_result, watch

# Lines from the RX 7900 XT hangs: 2026-10-10 08:20Z (test host),
# 2026-10-14 06:41Z and 2026-10-10 12:00Z (installed host).
QUERY_3000 = ('2026-10-10T08:20:43.020429Z  WARN butterpollo_windows::amf: slow encoder call '
              'call="AMF QueryOutput" elapsed_ms=3000')
CONVERSION_2950 = ('2026-10-10T12:00:12.988691Z  WARN butterpollo_windows::amf: slow encoder call '
                   'call="compute conversion" elapsed_ms=2950')
STALLED = ('2026-10-14T06:41:46.016053Z  WARN butterpollo::stall_watch: stream thread stopped making progress '
           'thread="session" stream_id=f2462b79-5aab-46d4-b08b-baf13ffdb8d7 phase="encoding" stalled_ms=521 '
           'gpu_query_outstanding_ms=507 gpu_query_last_ms=1')
RESUMED = ('2026-10-14T06:41:48.495195Z  WARN butterpollo::stall_watch: stream thread resumed after a stall '
           'thread="session" stream_id=f2462b79-5aab-46d4-b08b-baf13ffdb8d7 phase="encoding" stalled_ms=3000 '
           'gpu_query_outstanding_ms=2987 gpu_query_last_ms=1')
# Seen in healthy streams.
CONVERSION_201 = ('2026-10-11T15:40:02.330024Z  WARN butterpollo_windows::amf: slow encoder call '
                  'call="compute conversion" elapsed_ms=201')
CAPTURE_STALL = ('2026-10-14T06:41:57.042776Z  WARN butterpollo::stall_watch: stream thread stopped making progress '
                 'thread="capture" stream_id=\\\\.\\DISPLAY16 phase="capturing" stalled_ms=544')
CREATE_STALL = ('2026-10-12T10:00:00.000000Z  WARN butterpollo::stall_watch: stream thread stopped making progress '
                'thread="session" stream_id=e2e phase="creating the encoder" stalled_ms=505 gpu_query_last_ms=1')
# A healthy AV1 1440p120 stream on 2026-10-15 waited 3.6 s for its first frame, then ran without a reset.
FIRST_FRAME_STALL = ('2026-10-15T06:44:32.670519Z  WARN butterpollo::stall_watch: stream thread stopped making progress '
                     'thread="session" stream_id=4631f1af-9d50-4ff5-964b-09e5225a1f34 phase="encoding" stalled_ms=523 '
                     'gpu_query_last_ms=1')
FIRST_FRAME_RESUMED = ('2026-10-15T06:44:35.789306Z  WARN butterpollo::stall_watch: stream thread resumed after a stall '
                       'thread="session" stream_id=4631f1af-9d50-4ff5-964b-09e5225a1f34 phase="encoding" stalled_ms=3639 '
                       'gpu_query_last_ms=1')


class Clock:
    def __init__(self):
        self.now = 100.0

    def __call__(self):
        return self.now


class GpuHangEvidence(unittest.TestCase):
    def test_an_encoder_call_of_a_second_or_more_is_a_hang(self):
        for line in (QUERY_3000, CONVERSION_2950):
            with self.subTest(line=line):
                scanner = Scanner()
                scanner.feed(line, 0)
                self.assertIn('took', scanner.check(0))

    def test_slow_calls_of_healthy_streams_are_not_a_hang(self):
        scanner = Scanner()
        scanner.feed(CONVERSION_201, 0)
        scanner.feed(CONVERSION_201.replace('compute conversion', 'AMF Init').replace('=201', '=1999'), 0)
        self.assertIsNone(scanner.check(60))

    def test_an_encoding_stall_without_resume_is_a_hang_after_the_grace(self):
        scanner = Scanner()
        scanner.feed(STALLED, 10)
        self.assertIsNone(scanner.check(14.4))
        self.assertIn('did not resume', scanner.check(14.5))

    def test_a_resumed_encoding_stall_is_not_a_hang(self):
        scanner = Scanner()
        scanner.feed(STALLED, 10)
        scanner.feed(RESUMED, 12.5)
        self.assertIsNone(scanner.check(30))

    def test_a_slow_first_frame_that_resumes_is_not_a_hang(self):
        scanner = Scanner()
        scanner.feed(FIRST_FRAME_STALL, 32.67)
        self.assertIsNone(scanner.check(35.0))
        scanner.feed(FIRST_FRAME_RESUMED, 35.79)
        self.assertIsNone(scanner.check(60))

    def test_capture_and_encoder_creation_stalls_are_not_encoder_hangs(self):
        scanner = Scanner()
        scanner.feed(CAPTURE_STALL, 0)
        scanner.feed(CREATE_STALL, 0)
        self.assertIsNone(scanner.check(30))

    def test_the_first_evidence_is_kept(self):
        scanner = Scanner()
        scanner.feed(CONVERSION_2950, 0)
        scanner.feed(QUERY_3000, 1)
        self.assertIn('compute conversion', scanner.check(2))


class GpuHangGuard(unittest.TestCase):
    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.directory.name)
        self.log = self.root / 'butterpollo.log'
        self.reports = self.root / 'LiveKernelReports'
        (self.reports / 'WATCHDOG').mkdir(parents=True)
        (self.reports / 'WHEA').mkdir()
        (self.reports / 'WATCHDOG' / 'WATCHDOG-20261014-0841.dmp').write_bytes(b'old')

    def tearDown(self):
        self.directory.cleanup()

    def test_only_log_lines_written_after_the_start_count(self):
        # The soak's host log keeps earlier cases.
        self.log.write_text(QUERY_3000 + '\n')
        guard = Guard(self.log, self.reports)
        self.assertIsNone(guard.check())
        with self.log.open('a') as log:
            log.write(CONVERSION_2950 + '\n')
        self.assertIn('compute conversion', guard.check())

    def test_a_line_split_across_polls_is_read_once_whole(self):
        guard = Guard(self.log, self.reports)
        self.log.write_text(QUERY_3000[:60])
        self.assertIsNone(guard.check())
        with self.log.open('a') as log:
            log.write(QUERY_3000[60:] + '\n')
        self.assertIn('AMF QueryOutput took 3000 ms', guard.check())

    def test_a_rotated_log_is_read_to_its_end_and_the_new_one_from_its_start(self):
        # logfile.rs renames the full log to butterpollo.log.1 and starts a new one.
        self.log.write_text(CONVERSION_201 + '\n' * 50)
        guard = Guard(self.log, self.reports)
        with self.log.open('a') as log:
            log.write(CONVERSION_201 + '\n')
        self.assertIsNone(guard.check())
        with self.log.open('a') as log:
            log.write(CONVERSION_2950 + '\n')
        self.log.rename(self.root / 'butterpollo.log.1')
        self.log.write_text('')
        self.assertIn('compute conversion took 2950 ms', guard.check())
        fresh = Guard(self.root / 'fresh.log', self.reports)
        (self.root / 'fresh.log').write_text(CONVERSION_201 + '\n' * 50)
        self.assertIsNone(fresh.check())
        (self.root / 'fresh.log').write_text(QUERY_3000 + '\n')
        self.assertIn('AMF QueryOutput took 3000 ms', fresh.check())

    def test_the_stall_grace_runs_on_the_guards_clock(self):
        clock = Clock()
        guard = Guard(self.log, self.reports, clock)
        self.log.write_text(STALLED + '\n')
        self.assertIsNone(guard.check())
        clock.now += 4.4
        self.assertIsNone(guard.check())
        clock.now += .1
        self.assertIn('did not resume', guard.check())

    def test_a_new_or_rewritten_watchdog_report_is_a_hang(self):
        guard = Guard(self.log, self.reports)
        (self.reports / 'WHEA' / 'WHEA-20261015-0100.dmp').write_bytes(b'cpu')
        self.assertIsNone(guard.check())
        (self.reports / 'WATCHDOG' / 'WATCHDOG-20261015-0101.dmp').write_bytes(b'new')
        self.assertIn('WATCHDOG-20261015-0101.dmp', guard.check())
        rewritten = Guard(self.log, self.reports)
        (self.reports / 'WATCHDOG' / 'WATCHDOG-20261014-0841.dmp').write_bytes(b'rewritten')
        self.assertIn('WATCHDOG-20261014-0841.dmp', rewritten.check())

    def test_an_unreadable_reports_folder_leaves_the_log_checks(self):
        guard = Guard(self.log, self.root / 'missing')
        self.assertIsNone(guard.check())
        self.log.write_text(QUERY_3000 + '\n')
        self.assertIn('took 3000 ms', guard.check())

    def test_unreadable_host_log_preserves_watchdog_dump_and_scanner_evidence(self):
        from unittest.mock import patch
        # 1) Unreadable host log on open must not suppress a newly written watchdog dump.
        self.log.write_text(CONVERSION_201 + '\n')
        guard = Guard(self.log, self.reports)
        self.assertIsNone(guard.check())
        (self.reports / 'WATCHDOG' / 'WATCHDOG-20261220-0101.dmp').write_bytes(b'dump')
        real_open = pathlib.Path.open

        def deny_log_open(path_self, *args, **kwargs):
            if path_self == self.log:
                raise PermissionError(13, 'access denied', str(path_self))
            return real_open(path_self, *args, **kwargs)

        with patch.object(pathlib.Path, 'open', deny_log_open):
            evidence = guard.check()
        self.assertIn('WATCHDOG-20261220-0101.dmp', evidence)
        self.assertIn('PermissionError', guard.log_error)

        # 2) Unreadable host log must not suppress an active scanner stall reaching STALL_GRACE.
        clock = Clock()
        stall_log = self.root / 'stall.log'
        stall_guard = Guard(stall_log, self.reports, clock)
        stall_log.write_text(STALLED + '\n')
        self.assertIsNone(stall_guard.check())
        clock.now += 4.5
        real_stat = pathlib.Path.stat

        def deny_stall_stat(path_self, *args, **kwargs):
            if path_self == stall_log:
                raise PermissionError(13, 'stat denied', str(path_self))
            return real_stat(path_self, *args, **kwargs)

        with patch.object(pathlib.Path, 'stat', deny_stall_stat):
            stall_evidence = stall_guard.check()
        self.assertIn('did not resume', stall_evidence)
        self.assertIn('PermissionError', stall_guard.log_error)

        # 3) Unreadable host log even at Guard.__init__ still detects later watchdog dumps.
        init_log = self.root / 'locked-init.log'
        init_log.write_text('started\n')

        def deny_init_stat(path_self, *args, **kwargs):
            if path_self == init_log:
                raise PermissionError(13, 'init denied', str(path_self))
            return real_stat(path_self, *args, **kwargs)

        with patch.object(pathlib.Path, 'stat', deny_init_stat):
            init_guard = Guard(init_log, self.reports)
            self.assertIn('PermissionError', init_guard.log_error)
            (self.reports / 'WATCHDOG' / 'WATCHDOG-20261220-0102.dmp').write_bytes(b'dump2')
            self.assertIn('WATCHDOG-20261220-0102.dmp', init_guard.check())
            self.assertIn('PermissionError', init_guard.log_error)

    def test_the_result_names_the_hang_and_forbids_a_retry(self):
        result = hang_result('hevc-120', 'hevc', '2560x1440x120', False, 'encoder call AMF QueryOutput took 3000 ms')
        self.assertFalse(result['passed'])
        self.assertEqual(result['gpu_hang'], 'encoder call AMF QueryOutput took 3000 ms')
        self.assertIn('Do not retry', result['failures'][0])
        self.assertEqual(EXIT_GPU_HANG, 3)


class E2eHangExit(unittest.TestCase):
    def test_receiver_exception_and_failed_report_cannot_mask_late_hang(self):
        import runpy, subprocess, sys
        from unittest.mock import Mock, patch
        try:
            import requests
        except ModuleNotFoundError:
            self.skipTest('requires requests')
        for writable in (True, False):
            with self.subTest(writable=writable), tempfile.TemporaryDirectory() as directory:
                root = pathlib.Path(directory)
                case = root / 'e2e-hevc'
                log = case / 'config/logs/butterpollo.log'
                argv = ['e2e.py', '--package', directory, '--work', directory, '--client', 'client.exe',
                        '--mode', '1920x1080x60', '--codec', 'hevc']

                def prepare(*args, **kwargs):
                    log.parent.mkdir(parents=True)
                    (case / 'config/sunshine.conf').write_text('capture=wgc')
                    log.write_text('encoder capability probe completed\n')
                    if not writable:
                        (case / 'result.json').mkdir()
                    return {}, dict(display_name='test', refresh_hz=60), dict(id='test', warning=None)

                def spawn(command, **kwargs):
                    process = Mock()
                    process.poll.return_value = None
                    if 'hevc' in command:
                        def timeout():
                            process.poll.side_effect = None
                            with log.open('a') as output:
                                output.write(QUERY_3000 + '\n')
                            raise subprocess.TimeoutExpired(command, 120)
                        process.poll.side_effect = timeout
                    return process

                with (patch.dict(sys.modules, demo_content=Mock()), patch('sys.argv', argv), patch('user_idle.mark_this_process'), patch('e2e_host.installed_idle'),
                      patch('e2e_host.prepare', side_effect=prepare), patch('e2e_host.receiver_environment', return_value={}),
                      patch('requests.Session'), patch('subprocess.Popen', side_effect=spawn),
                      patch('subprocess.CREATE_NO_WINDOW', 0, create=True), patch('time.sleep'),
                      patch('machine_load.snapshot'), patch('builtins.print'),
                      patch('gpu_hang.Guard', side_effect=lambda path: Guard(path, root / 'reports')),
                      self.assertRaises(SystemExit) as stopped):
                    runpy.run_path(str(pathlib.Path(__file__).with_name('e2e.py')))
                self.assertEqual(stopped.exception.code, EXIT_GPU_HANG)
                if writable:
                    self.assertIn('AMF QueryOutput', (case / 'result.json').read_text())

    def test_receiver_timeout_with_unreadable_host_log_and_watchdog_dump_exits_3(self):
        import runpy, subprocess, sys
        from unittest.mock import Mock, patch
        try:
            import requests
        except ModuleNotFoundError:
            self.skipTest('requires requests')
        for broken_output in (False, True):
            with self.subTest(broken_output=broken_output), tempfile.TemporaryDirectory() as directory:
                root = pathlib.Path(directory).resolve()
                case = root / 'e2e-hevc'
                log = case / 'config/logs/butterpollo.log'
                reports = root / 'reports'
                (reports / 'WATCHDOG').mkdir(parents=True)
                argv = ['e2e.py', '--package', str(root), '--work', str(root), '--client', 'client.exe',
                        '--mode', '1920x1080x60', '--codec', 'hevc']
                lock_log = False
                real_open = pathlib.Path.open

                def prepare(*args, **kwargs):
                    log.parent.mkdir(parents=True)
                    (case / 'config/sunshine.conf').write_text('capture=wgc')
                    log.write_text('encoder capability probe completed\n')
                    if broken_output:
                        (case / 'result.json').mkdir()
                    return {}, dict(display_name='test', refresh_hz=60), dict(id='test', warning=None)

                def guarded_open(path_self, *args, **kwargs):
                    if lock_log and path_self.resolve() == log:
                        raise PermissionError(13, 'host log locked', str(path_self))
                    return real_open(path_self, *args, **kwargs)

                def spawn(command, **kwargs):
                    process = Mock()
                    process.poll.return_value = None
                    if 'hevc' in command:
                        def timeout():
                            nonlocal lock_log
                            process.poll.side_effect = None
                            lock_log = True
                            (reports / 'WATCHDOG' / 'WATCHDOG-20261220-0202.dmp').write_bytes(b'dump')
                            raise subprocess.TimeoutExpired(command, 120)
                        process.poll.side_effect = timeout
                    return process

                def maybe_fail_print(*args, **kwargs):
                    if broken_output:
                        raise OSError('broken stderr')

                with (patch.dict(sys.modules, demo_content=Mock()), patch('sys.argv', argv),
                      patch('user_idle.mark_this_process'), patch('e2e_host.installed_idle'),
                      patch('e2e_host.prepare', side_effect=prepare), patch('e2e_host.receiver_environment', return_value={}),
                      patch('requests.Session'), patch('subprocess.Popen', side_effect=spawn),
                      patch('subprocess.CREATE_NO_WINDOW', 0, create=True), patch('time.sleep'),
                      patch('machine_load.snapshot'), patch('builtins.print', side_effect=maybe_fail_print),
                      patch.object(pathlib.Path, 'open', guarded_open),
                      patch('gpu_hang.Guard', side_effect=lambda path: Guard(path, reports)),
                      self.assertRaises(SystemExit) as stopped):
                    runpy.run_path(str(pathlib.Path(__file__).with_name('e2e.py')))
                self.assertEqual(stopped.exception.code, EXIT_GPU_HANG)
                if not broken_output:
                    saved = (case / 'result.json').read_text()
                    self.assertIn('WATCHDOG-20261220-0202.dmp', saved)
                    self.assertIn('PermissionError', saved)


class GpuHangWatch(unittest.TestCase):
    """watch(), as nuc-gamescope.ps1 runs it beside a batch: `events` maps a poll number to what
    the batch does before that poll (log lines, the stop file)."""

    def setUp(self):
        self.directory = tempfile.TemporaryDirectory()
        self.root = pathlib.Path(self.directory.name)
        self.log = self.root / 'butterpollo.log'
        self.evidence = self.root / 'gpu-hang.txt'
        self.stop = self.root / 'stop'
        self.ready = self.root / 'ready'

    def tearDown(self):
        self.directory.cleanup()

    def run_watch(self, events, before=''):
        self.log.write_text(before)
        for left in (self.evidence, self.stop, self.ready):
            left.unlink(missing_ok=True)
        clock = Clock()
        polls = []

        def sleep(seconds):
            clock.now += seconds
            polls.append(clock.now)
            self.assertTrue(self.ready.exists())
            self.assertLess(len(polls), 100, 'the watch did not end')
            for event in events.get(len(polls), ()):
                if event == 'stop':
                    self.stop.write_text('')
                else:
                    with self.log.open('a') as log:
                        log.write(event + '\n')

        return watch(self.log, self.evidence, self.stop, self.ready, self.root / 'reports', clock=clock, sleep=sleep), polls

    def test_a_hang_mid_batch_stops_the_watch_with_its_evidence(self):
        code, polls = self.run_watch({3: [CONVERSION_201], 5: [QUERY_3000], 20: ['stop']})
        self.assertEqual(code, EXIT_GPU_HANG)
        self.assertEqual(len(polls), 5)
        self.assertIn('AMF QueryOutput took 3000 ms', self.evidence.read_text())

    def test_a_clean_batch_ends_at_the_stop_file(self):
        code, polls = self.run_watch({2: [CONVERSION_201], 4: ['stop']}, before=QUERY_3000 + '\n')
        self.assertEqual(code, 0)
        self.assertEqual(len(polls), 4)
        self.assertFalse(self.evidence.exists())

    def test_a_stall_open_at_the_stop_gets_its_grace(self):
        code, _ = self.run_watch({1: [STALLED, 'stop']})
        self.assertEqual(code, EXIT_GPU_HANG)
        self.assertIn('did not resume', self.evidence.read_text())
        code, polls = self.run_watch({1: [STALLED, 'stop'], 3: [RESUMED]})
        self.assertEqual(code, 0)
        self.assertEqual(len(polls), 10)


if __name__ == '__main__':
    unittest.main()
