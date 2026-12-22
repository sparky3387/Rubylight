import argparse, contextlib, functools, io, pathlib, re, subprocess, sys, tempfile, textwrap, unittest
from unittest import mock

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent / 'hw'))
import run  # noqa: E402

CASE = '''
  - id: {id}
    device: {device}
    title: t
    command: '{command}'
    preconditions: {pre}
    pass: p
    output: o
'''


def catalog(*cases, variables='vars: {a: x}\n'):
    cases = cases or ({},)
    return variables + 'cases:\n' + ''.join(CASE.format(**dict(dict(id='c', device='desktop', command='exit 0',
                                                                       pre='[]'), **c)) for c in cases)


class Catalog(unittest.TestCase):
    def test_the_catalog_loads_with_the_seeded_cases(self):
        values, cases = run.load(run.CATALOG.read_text(encoding='utf-8'))
        ids = {c.id for c in cases}
        for expected in ('e2e-hevc', 'e2e-hevc-1440p144', 'e2e-av1-1440p144', 'e2e-pyrowave-950m',
                         'e2e-hevc-poc-rollover', 'vdd-hevc-1440p120-idd-push', 'vdd-hevc-1440p120-wgc',
                         'vdd-hevc-1440p144-idd-push', 'release-check', 'smoke-laptop', 'soak-short', 'soak-30min',
                         'browser-e2e', 'browser-e2e-off', 'issue56-exclusive-layout', 'sleep-evidence',
                         'couch-audio-71', 'audio-bench', 'encoder-focus-amf-quality', 'encoder-focus-ab',
                         'couch-menu-stream', 'audio-passthrough-tv', 'audio-passthrough-desktop-pcm',
                         'audio-passthrough-retroid'):
            self.assertIn(expected, ids)
        self.assertEqual(values['release'], 'local')
        self.assertIn(r'local\release\butterpollo-rust-release', run.expand('{{package}}', values, 'test'))
        overridden, _ = run.load(run.CATALOG.read_text(encoding='utf-8'), {'release': '7.1.2'})
        self.assertIn(r'7.1.2\release\butterpollo-rust-release', run.expand('{{package}}', overridden, 'test'))
        probe_script = (run.ROOT / 'tools/hw/probe-on-new-display.ps1').read_text(encoding='utf-8')
        self.assertIn('-ArgumentList $name, $probeSeconds, $json, $Hz, 128', probe_script)
        for case in cases:
            with self.subTest(case=case.id):
                self.assertTrue(case.passes and case.output and case.title)

    def test_vars_nest_and_overrides_win(self):
        text = 'vars: {release: 1.0, package: "C:\\\\r\\\\{{release}}"}\ncases: []\n'
        values, _ = run.load(text, {'release': '2.0'})
        self.assertEqual(run.expand('{{package}}', values, 'x'), 'C:\\r\\2.0')
        self.assertEqual(values['repo'], str(run.ROOT))

    def test_mistakes_fail_when_the_catalog_loads(self):
        bad = {
            'unknown {{nope}}': catalog(dict(command='run {{nope}}')),
            'duplicate id': catalog({}, {}),
            "device 'phone'": catalog(dict(device='phone')),
            'unknown preconditions': catalog(dict(pre='[idle, sober]')),
            'needs a cases list': 'vars: {}\n',
        }
        for message, text in bad.items():
            with self.subTest(message=message), self.assertRaisesRegex(run.CatalogError, message):
                run.load(text)
        with self.assertRaisesRegex(run.CatalogError, 'missing command'):
            run.load('cases:\n  - {id: c, device: desktop, title: t, preconditions: [], pass: p, output: o}\n')
        with self.assertRaisesRegex(run.CatalogError, 'unknown fields colour'):
            run.load(catalog() + '    colour: red\n')

    def test_batches_skip_pending_and_manual_cases(self):
        text = (catalog(dict(id='ready'), dict(id='later'), dict(id='phone', device='user'),
                        dict(id='lap', device='laptop')))
        text = text.replace("id: later\n    device: desktop\n", "id: later\n    device: desktop\n    status: pending\n")
        _, cases = run.load(text)
        todo, skipped = run.select(cases, 'desktop')
        self.assertEqual([c.id for c in todo], ['ready'])
        self.assertEqual([(c.id, r) for c, r, _ in skipped], [('later', 'PENDING')])
        todo, _ = run.select(cases, 'desktop', ['later'])
        self.assertEqual([c.id for c in todo], ['later'])
        todo, skipped = run.select(cases, 'user')
        self.assertEqual((todo, [(c.id, r) for c, r, _ in skipped]), ([], [('phone', 'MANUAL')]))
        with self.assertRaisesRegex(run.CatalogError, 'no case typo'):
            run.select(cases, 'desktop', ['typo'])

    def test_the_laptop_host_rig_is_a_device_and_only_its_scripted_case_runs(self):
        _, cases = run.load(catalog(dict(id='lh', device='laptop-host')))
        self.assertEqual(cases[0].device, 'laptop-host')
        _, cases = run.load(run.CATALOG.read_text(encoding='utf-8'))
        (case,) = [c for c in cases if c.id == 'laptop-host-desktop']
        self.assertEqual((case.device, case.status, case.verdict, case.preconditions, case.manages_locks),
                         ('laptop-host', 'ready', 'review', ['idle'], True))
        self.assertIn(r'tools\hw\laptop-host.ps1', case.command)
        # The NUC and the Retroid as its clients have no script yet: a batch leaves them out.
        todo, skipped = run.select(cases, 'laptop-host')
        self.assertEqual([c.id for c in todo], ['laptop-host-desktop'])
        self.assertEqual(sorted((c.id, r) for c, r, _ in skipped), [('laptop-host-nuc', 'PENDING'), ('laptop-host-retroid', 'PENDING')])
        self.assertEqual([c.id for c in run.select(cases, 'desktop')[0] if c.device != 'desktop'], [])
        # run.ps1 offers the same devices as run.py.
        wrapper = (run.ROOT / 'tools/hw/run.ps1').read_text(encoding='utf-8')
        self.assertIn("ValidateSet(%s)" % ', '.join(repr(d) for d in run.DEVICES), wrapper)


class LaptopHostScripts(unittest.TestCase):
    """Static checks of the laptop-host rig; its behaviour needs the laptop."""
    HW = pathlib.Path(__file__).resolve().parent / 'hw'
    SCRIPTS = ('laptop-host.ps1', 'laptop-host/start.ps1', 'laptop-host/host.ps1')

    def read(self, name):
        return (self.HW / name).read_text(encoding='utf-8')

    def test_no_variable_is_assigned_over_a_typed_parameter(self):
        # PowerShell names ignore case: `$info = ...` beside `[switch]$Info` threw, and the
        # installed host's sessions were never checked.
        for name in self.SCRIPTS:
            text = self.read(name)
            body = text[text.index('\nparam(') :]
            params = re.findall(r'\[(switch|int|hashtable|string\[\])\]\$(\w+)', body[: body.index('\n)\n')])
            self.assertTrue(params, name)
            for kind, param in params:
                with self.subTest(script=name, param=param):
                    self.assertIsNone(re.search(r'(?im)^\s*\$%s\s*=[^=]' % param, body), f'${param} is a [{kind}] parameter')

    def test_the_laptop_lock_and_the_package_stay_with_their_run(self):
        pc, start, host = (self.read(n) for n in self.SCRIPTS)
        # -Stop is sent whenever the start may have taken the lock, and touches only this run's rig.
        self.assertLess(pc.index('$rigTaken = $true'), pc.index('$start = Invoke-Start $startArgs'))
        self.assertIn('$runOwner = "$Owner-$PID"', pc)
        stop = start[start.index('if ($Stop) {'):start.index('# --- Lock')]
        self.assertLess(stop.index('Test-OurRig'), stop.index('Set-Content "$Root\\stop"'))
        # The host's end frees the lock, only while it is still this run's.
        self.assertIn('Remove-OurLock\n}', host)
        self.assertIn('-like "$Owner *"', host)
        # Staging is per run; a failed rename puts the old package back.
        self.assertIn('$staging = "$Package.new-$Owner"', start)
        self.assertIn('.new-$runOwner', pc)
        swap = start[start.index('if ($Swap) {'):start.index('Write-Host "host version')]
        self.assertIn('Rename-Item "$Package.old" $leaf', swap)
        # The installed host must answer, or its service must be stopped.
        self.assertIn('Get-Service ApolloService', start)
        # Idle: user_idle.py on both machines, never Windows' own idle time on the laptop.
        self.assertIn('user_idle.idle()', host)
        self.assertNotIn('GetLastInputInfo', host)
        self.assertIn('user_idle.idle()', pc)

    def test_a_failed_leg_looks_for_a_hang_before_the_next_codec(self):
        pc = self.read('laptop-host.ps1')
        at = pc.index('if ($legCode -ne 0) {')
        failed = pc[at:pc.index('timing_breakdown.py', at)]
        self.assertIn('Test-LaptopHang $mark', failed)
        self.assertIn('return 3', failed)
        self.assertIn("'unknown'", failed)

    def test_each_leg_rechecks_this_pc_and_the_rig_and_a_running_task_holds_the_laptop(self):
        pc, start, host = (self.read(n) for n in self.SCRIPTS)
        at = pc.index('foreach ($codec in $Codecs) {')
        before_leg = pc[at:pc.index('pyrowave-loopback.ps1', at)]
        self.assertIn('Test-PcIdle', before_leg)
        self.assertIn('rig-ours=yes', before_leg)
        self.assertIn('rig-ours=', start)
        # The last run's task still running is the lock held, checked before anything is changed.
        self.assertLess(start.index("-eq 'Running') {"), start.index('$users = Get-PackageUsers'))
        self.assertLess(start.index("-eq 'Running') {"), start.index(r'Set-Content "$Root\owner" $Owner'))
        # Stale staging: only <leaf>.new-<owner> folders, never this run's.
        self.assertIn('-Filter "$leaf.new-*"', start)
        self.assertIn('$_.FullName -ne $staging', start)
        # Python's stderr cannot throw under 'Stop' in Windows PowerShell or reach the parsed value.
        self.assertIn("$ErrorActionPreference = 'Continue'", host)
        self.assertNotIn('2>&1', host)


class Preconditions(unittest.TestCase):
    def test_every_probe_of_a_precondition_runs_and_a_broken_probe_fails(self):
        def broken():
            raise OSError('no')
        fake = {'idle': (lambda: (True, 'sessions 0'), lambda: (False, 'input 2 min ago')),
                'isolated-ports': (broken,), 'system': (), 'gpu-lock': (lambda: (True, 'free'),)}
        results = run.check(['gpu-lock', 'idle', 'isolated-ports'], fake)
        self.assertEqual([(n, ok) for n, ok, _ in results],
                         [('gpu-lock', True), ('idle', True), ('idle', False), ('isolated-ports', False)])
        self.assertIn('probe failed', results[-1][2])

    def test_gpu_lock_is_free_held_or_ours(self):
        with tempfile.TemporaryDirectory() as t:
            lock = pathlib.Path(t) / 'GPU-LOCK'
            self.assertTrue(run.probe_gpu_lock(lock)[0])
            lock.write_text('another agent', encoding='utf-8')
            ok, detail = run.probe_gpu_lock(lock, ours='me')
            self.assertFalse(ok)
            self.assertIn('another agent', detail)
            lock.write_text('me', encoding='utf-8')
            self.assertTrue(run.probe_gpu_lock(lock, ours='me')[0])

    def test_serverinfo_counts_must_be_zero(self):
        def serve(xml):
            response = mock.MagicMock()
            response.__enter__.return_value.read.return_value = xml.encode()
            return mock.patch.object(run.urllib.request, 'urlopen', return_value=response)
        with serve('<root><RustHostSessionCount>0</RustHostSessionCount>'
                   '<RustHostPendingSessionCount>0</RustHostPendingSessionCount></root>'):
            self.assertTrue(run.probe_serverinfo()[0])
        with serve('<root><RustHostSessionCount>1</RustHostSessionCount>'
                   '<RustHostPendingSessionCount>0</RustHostPendingSessionCount></root>'):
            self.assertFalse(run.probe_serverinfo()[0])
        with serve('<root/>'):
            self.assertFalse(run.probe_serverinfo()[0])
        with mock.patch.object(run.urllib.request, 'urlopen', side_effect=ConnectionRefusedError()):
            ok, detail = run.probe_serverinfo()
            self.assertTrue(ok)
            self.assertIn('not reachable', detail)

    def test_ports_come_from_listeners_and_udp_sockets(self):
        netstat = textwrap.dedent('''\
            Aktive Verbindungen

              Proto  Lokale Adresse         Remoteadresse          Status           PID
              TCP    127.0.0.1:48123        0.0.0.0:0              ABHÖREN          100
              TCP    127.0.0.1:50000        127.0.0.1:48530        HERGESTELLT      101
              TCP    [::]:48989             [::]:0                 ABHÖREN          102
              UDP    127.0.0.1:48530        *:*                                     103
            ''')
        self.assertEqual(run.bound_ports(netstat), {48123, 48989, 48530})

    @unittest.skipUnless(sys.platform == 'win32', 'live input, fullscreen and netstat probes need Windows')
    def test_live_probes_answer(self):
        for probe in (run.probe_input_idle, run.probe_fullscreen, run.probe_ports):
            ok, detail = probe()
            self.assertIsInstance(ok, bool)
            self.assertTrue(detail)


class Batch(unittest.TestCase):
    def setUp(self):
        # Keep test marks out of the user's idle history and restore the real functions afterwards.
        stack = contextlib.ExitStack()
        self.addCleanup(stack.close)
        path = pathlib.Path(stack.enter_context(tempfile.TemporaryDirectory())) / 'USER-IDLE.json'
        for name in ('begin', 'end'):
            mark = functools.partial(getattr(run.user_idle, name), path=path)
            stack.enter_context(mock.patch.object(run.user_idle, name, mark))
        if sys.platform != 'win32':
            # Run the fixture commands in a real subprocess on both platforms.
            stack.enter_context(mock.patch.object(run.user_idle, 'system_last_input', return_value=0))
            runner = stack.enter_context(mock.patch.object(run, 'subprocess', STDOUT=subprocess.STDOUT))
            runner.run.side_effect = lambda args, **kw: subprocess.run(['sh', '-c', args[-1]], **kw)

    def test_verdicts(self):
        _, (case,) = run.load(catalog())
        self.assertEqual(run.verdict(case, 0, ''), 'PASS')
        self.assertEqual(run.verdict(case, 1, ''), 'FAIL')
        self.assertEqual(run.verdict(case, 3, ''), 'HANG')
        case.pass_regex = r'(?m)^EXITCODE 0$'
        self.assertEqual(run.verdict(case, 0, 'EXITCODE 1\n'), 'FAIL')
        self.assertEqual(run.verdict(case, 0, 'x\nEXITCODE 0\n'), 'PASS')
        case.verdict = 'review'
        self.assertEqual(run.verdict(case, 0, 'EXITCODE 1\n'), 'REVIEW')
        # A review case whose run failed (the laptop rig did not start, the laptop was busy) fails.
        for code in (1, 2, 4):
            self.assertEqual(run.verdict(case, code, ''), 'FAIL')
        self.assertEqual(run.verdict(case, 3, ''), 'HANG')

    def test_stream_timings_come_from_the_part_written_during_the_case(self):
        with tempfile.TemporaryDirectory() as t:
            log = pathlib.Path(t) / 'butterpollo.log'
            log.write_text('old stream timings\n', encoding='utf-8')
            start = run.log_mark(log)
            with open(log, 'a', encoding='utf-8') as f:
                f.write('x\nnew stream timings encode 2 ms\n')
            self.assertEqual(run.timing_lines(log, start), ['new stream timings encode 2 ms'])
            log.write_text('rotated stream timings\n', encoding='utf-8')
            self.assertEqual(run.timing_lines(log, start), ['rotated stream timings'])
            self.assertEqual(run.timing_lines(pathlib.Path(t) / 'missing.log'), [])

    def test_a_hang_stops_the_batch_and_everything_is_collected(self):
        ok = ("New-Item -ItemType Directory -Force {{out}}\\e2e\\config\\logs | Out-Null; "
              "Set-Content {{out}}\\e2e\\result.json '{\"passed\": true}'; "
              "Set-Content {{out}}\\e2e\\config\\logs\\butterpollo.log 'stream timings capture 1 ms'; "
              "Set-Content {{out}}\\shot.png 'png'; if (Test-Path {{lock}}) { exit 0 } else { exit 1 }")
        if sys.platform != 'win32':
            ok = ('mkdir -p "{{out}}/e2e/config/logs" && '
                  'echo \'{"passed": true}\' > "{{out}}/e2e/result.json" && '
                  'echo "stream timings capture 1 ms" > "{{out}}/e2e/config/logs/butterpollo.log" && '
                  'echo png > "{{out}}/shot.png" && test -f "{{lock}}"')
        text = catalog(dict(id='first', command=ok.replace("'", "''"), pre='[gpu-lock]'),
                       dict(id='hang', command='exit 3'), dict(id='after'),
                       variables='vars: {lock: "%LOCK%"}\n')
        with tempfile.TemporaryDirectory() as t:
            root = pathlib.Path(t)
            lock = root / 'GPU-LOCK'
            (root / 'catalog.yaml').write_text(text.replace('%LOCK%', str(lock).replace('\\', '\\\\')),
                                               encoding='utf-8')
            with mock.patch.object(run, 'GPU_LOCK', lock), mock.patch.object(run, 'HOST_LOG', root / 'none.log'), \
                    contextlib.redirect_stdout(io.StringIO()):
                code = run.main(['--batch', 'desktop', '--catalog', str(root / 'catalog.yaml'),
                                 '--out-root', str(root / 'hw')])
            self.assertEqual(code, run.EXIT_GPU_HANG)
            self.assertFalse(lock.exists(), 'the batch releases the GPU lock')
            batch, = (root / 'hw').glob('*/desktop')
            summary = (batch / 'summary.md').read_text(encoding='utf-8')
            self.assertIn('| first | PASS | 0 |', summary)
            self.assertIn(f'{pathlib.Path("e2e/result.json")} (True)', summary)
            self.assertIn('| hang | HANG | 3 |', summary)
            self.assertIn('| after | NOT RUN |', summary)
            self.assertIn('encoder hang', summary)
            self.assertIn('stream timings capture 1 ms', (batch / 'first/stream-timings.txt').read_text(encoding='utf-8'))
            self.assertFalse((batch / 'after').exists())

    def test_a_failed_precondition_stops_before_running(self):
        text = catalog(dict(id='first', command='exit 0', pre='[gpu-lock]'))
        with tempfile.TemporaryDirectory() as t:
            root = pathlib.Path(t)
            lock = root / 'GPU-LOCK'
            lock.write_text('someone else', encoding='utf-8')
            (root / 'catalog.yaml').write_text(text, encoding='utf-8')
            with mock.patch.object(run, 'GPU_LOCK', lock), contextlib.redirect_stdout(io.StringIO()):
                code = run.main(['--batch', 'desktop', '--catalog', str(root / 'catalog.yaml'),
                                 '--out-root', str(root / 'hw')])
            self.assertEqual(code, 1)
            self.assertEqual(lock.read_text(encoding='utf-8'), 'someone else')
            summary, = (root / 'hw').glob('*/desktop/summary.md')
            self.assertIn('someone else', summary.read_text(encoding='utf-8'))

    def test_a_case_that_manages_its_locks_runs_without_the_batchs_gpu_lock(self):
        # Each case's exit code says whether it ran under the batch's GPU lock.
        held = 'if (Test-Path {{lock}}) { exit 0 } else { exit 1 }'
        free = 'if (Test-Path {{lock}}) { exit 1 } else { exit 0 }'
        if sys.platform != 'win32':
            held, free = 'test -f "{{lock}}"', 'test ! -f "{{lock}}"'
        text = catalog(dict(id='first', command=held, pre='[gpu-lock]'), dict(id='check', command=free),
                       dict(id='after', command=held, pre='[gpu-lock]'), variables='vars: {lock: "%LOCK%"}\n')
        text = text.replace('id: check\n    device: desktop\n', 'id: check\n    device: desktop\n    manages_locks: true\n')
        with tempfile.TemporaryDirectory() as t:
            root = pathlib.Path(t)
            lock = root / 'GPU-LOCK'
            (root / 'catalog.yaml').write_text(text.replace('%LOCK%', str(lock).replace('\\', '\\\\')), encoding='utf-8')
            self.assertTrue(run.load((root / 'catalog.yaml').read_text(encoding='utf-8'))[1][1].manages_locks)
            with mock.patch.object(run, 'GPU_LOCK', lock), mock.patch.object(run, 'HOST_LOG', root / 'none.log'), \
                    contextlib.redirect_stdout(io.StringIO()):
                code = run.main(['--batch', 'desktop', '--catalog', str(root / 'catalog.yaml'),
                                 '--out-root', str(root / 'hw')])
            summary, = (root / 'hw').glob('*/desktop/summary.md')
            text = summary.read_text(encoding='utf-8')
            self.assertEqual(code, 0, text)
            for case in ('first', 'check', 'after'):
                self.assertIn(f'| {case} | PASS | 0 |', text)
            self.assertFalse(lock.exists())
        with self.assertRaisesRegex(run.CatalogError, 'cannot need gpu-lock'):
            run.load(catalog(dict(pre='[gpu-lock]')) + '    manages_locks: true\n')
        with self.assertRaisesRegex(run.CatalogError, 'not true or false'):
            run.load(catalog() + '    manages_locks: yes please\n')

    def test_the_gpu_lock_is_waited_for_never_broken(self):
        with tempfile.TemporaryDirectory() as t:
            lock = pathlib.Path(t) / 'GPU-LOCK'
            lock.write_text('rc4 pass tv t6 4242', encoding='utf-8')
            now = [0.0]
            def sleep(seconds):
                now[0] += seconds
                if now[0] >= 30:
                    lock.unlink(missing_ok=True)
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(run.take_gpu_lock('me', lock, clock=lambda: now[0], sleep=sleep), (True, 'taken'))
            self.assertEqual(lock.read_text(encoding='utf-8'), 'me')
            self.assertIn('rc4 pass tv t6 4242', out.getvalue())
            lock.write_text('rc4 pass tv t6 4242', encoding='utf-8')
            # A holder that never lets go: said at 0 and 60 s, given up on at 120 s.
            with contextlib.redirect_stdout(io.StringIO()) as out:
                ok, detail = run.take_gpu_lock('me', lock, deadline=120, clock=lambda: now[0],
                                               sleep=lambda s: now.__setitem__(0, now[0] + s))
            self.assertFalse(ok)
            self.assertIn('rc4 pass tv t6 4242', detail)
            self.assertEqual(lock.read_text(encoding='utf-8'), 'rc4 pass tv t6 4242')
            self.assertEqual(out.getvalue().count('waiting for the GPU lock'), 2)

    def test_a_gpu_lock_taken_after_preconditions_is_not_overwritten(self):
        text = catalog(dict(id='first', command='exit 0', pre='[gpu-lock]'))
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory)
            lock = root / 'GPU-LOCK'
            source = root / 'catalog.yaml'
            source.write_text(text)
            def checked(*args):
                lock.write_text('other runner won the race')
                return []
            with mock.patch.object(run, 'GPU_LOCK', lock), mock.patch.object(run, 'check', side_effect=checked), \
                    mock.patch.object(run, 'run_case') as execute, contextlib.redirect_stdout(io.StringIO()):
                code = run.main(['--batch', 'desktop', '--catalog', str(source), '--out-root', str(root / 'out')])
            self.assertEqual(code, 1)
            execute.assert_not_called()
            self.assertEqual(lock.read_text(), 'other runner won the race')

    def test_the_gpu_lock_is_released_past_a_reader(self):
        with tempfile.TemporaryDirectory() as t:
            lock = pathlib.Path(t) / 'GPU-LOCK'
            lock.write_text('me', encoding='utf-8')
            unlink, calls = pathlib.Path.unlink, []
            def busy_once(path, *args, **kwargs):
                calls.append(path)
                if len(calls) == 1:
                    raise PermissionError(32, 'The process cannot access the file because it is being used')
                return unlink(path, *args, **kwargs)
            with mock.patch.object(pathlib.Path, 'unlink', busy_once):
                run.release_gpu_lock('me', lock, sleep=lambda s: None)
            self.assertEqual(len(calls), 2)
            self.assertFalse(lock.exists())
            lock.write_text('me', encoding='utf-8')
            with mock.patch.object(pathlib.Path, 'unlink', side_effect=PermissionError(32, 'in use')), \
                    self.assertRaises(PermissionError):
                run.release_gpu_lock('me', lock, sleep=lambda s: None)
            lock.write_text('someone else', encoding='utf-8')
            run.release_gpu_lock('me', lock)
            self.assertEqual(lock.read_text(encoding='utf-8'), 'someone else')

    def test_dry_run_runs_nothing(self):
        out = io.StringIO()
        with tempfile.TemporaryDirectory() as t, contextlib.redirect_stdout(out):
            code = run.main(['--batch', 'desktop', '--dry-run', '--out-root', t])
            self.assertEqual(list(pathlib.Path(t).iterdir()), [])
        self.assertEqual(code, 0)
        self.assertIn('[e2e-hevc]', out.getvalue())
        self.assertIn('PENDING  encoder-focus-ab', out.getvalue())


class AbScriptsCleanup(unittest.TestCase):
    def test_stop_process_terminates_waits_and_kills_on_timeout(self):
        import fec_wifi_ab

        clean = mock.Mock()
        clean.poll.return_value = None
        clean.wait.return_value = 0
        fec_wifi_ab.stop_process(clean)
        clean.terminate.assert_called_once_with()
        clean.kill.assert_not_called()
        clean.wait.assert_called_once_with(timeout=5)

        hung = mock.Mock()
        hung.poll.return_value = None
        hung.wait.side_effect = [subprocess.TimeoutExpired('p', 5), 0]
        fec_wifi_ab.stop_process(hung)
        hung.terminate.assert_called_once_with()
        hung.kill.assert_called_once_with()
        self.assertEqual(hung.wait.call_count, 2)
        fec_wifi_ab.stop_process(None)

    def test_temp_files_are_unlinked_when_adb_push_fails(self):
        import fec_wifi_ab, settings_ab, smoothest_ab

        pushed = []

        def failing_adb(*args, **kwargs):
            if args and args[0] == 'push':
                pushed.append(pathlib.Path(args[1]))
                raise SystemExit('adb push failed')
            return ''

        with mock.patch.object(fec_wifi_ab, 'run_as', return_value='<map>\n</map>\n'), \
                mock.patch.object(fec_wifi_ab, 'adb', side_effect=failing_adb):
            with self.assertRaises(SystemExit):
                fec_wifi_ab.set_prefs('auto', 50000)
            with self.assertRaises(SystemExit):
                settings_ab.set_prefs('fps', 'on', False)
            with self.assertRaises(SystemExit):
                smoothest_ab.set_prefs('on')

        self.assertEqual(len(pushed), 3)
        for temp in pushed:
            self.assertFalse(temp.exists(), f'leaked temporary file {temp}')

        with tempfile.TemporaryDirectory() as d:
            root = pathlib.Path(d)
            profile = root / 'profile'
            with mock.patch.object(fec_wifi_ab, 'PROFILE', profile), \
                    mock.patch.object(fec_wifi_ab, 'sh'), \
                    mock.patch.object(fec_wifi_ab, 'run_as', side_effect=['[]', '{"certificate_pem": "PEM"}']), \
                    mock.patch.object(fec_wifi_ab, 'write_profile'), \
                    mock.patch.object(fec_wifi_ab, 'profile_server_pem', return_value='SRV'), \
                    mock.patch.object(fec_wifi_ab, 'adb', side_effect=failing_adb):
                with self.assertRaises(SystemExit):
                    fec_wifi_ab.setup_store(argparse.Namespace(computer='njrf', force=True))
                # setup_store raises earlier on empty hosts; verify temp unlink when hosts exist:
                with mock.patch.object(fec_wifi_ab, 'run_as',
                                       side_effect=['[{"name":"njrf","unique_id":"U1"}]', '{"certificate_pem": "PEM"}']):
                    with self.assertRaises(SystemExit):
                        fec_wifi_ab.setup_store(argparse.Namespace(computer='njrf', force=True))
        self.assertEqual(len(pushed), 4)
        self.assertFalse(pushed[-1].exists())

    def test_settings_ab_kills_load_loops_closes_log_and_stops_motion_on_failure(self):
        import fec_wifi_ab, settings_ab

        with tempfile.TemporaryDirectory() as d:
            out_dir = pathlib.Path(d) / 'out'
            sh_calls = []
            opened_handles = []
            motion = mock.Mock()
            motion.poll.return_value = None
            motion.wait.return_value = 0

            def fake_popen(*args, **kwargs):
                opened_handles.append(kwargs['stdout'])
                return motion

            args = argparse.Namespace(setting='fps', arm='on', load=True, defaults=False, rep=1,
                                      lock_wait=1, apk=pathlib.Path('app.apk'), seconds=10)
            with mock.patch.object(settings_ab, 'OUT', out_dir), \
                    mock.patch.object(fec_wifi_ab, 'installed_host_idle'), \
                    mock.patch.object(fec_wifi_ab, 'take_locks'), \
                    mock.patch.object(fec_wifi_ab, 'release_locks') as release_locks, \
                    mock.patch.object(fec_wifi_ab, 'start_host', return_value='HOST'), \
                    mock.patch.object(fec_wifi_ab, 'stop_host') as stop_host, \
                    mock.patch.object(fec_wifi_ab, 'primary_monitor', return_value={'display_name': '\\\\.\\DISPLAY1'}), \
                    mock.patch.object(fec_wifi_ab, 'sh', side_effect=lambda cmd, **kw: sh_calls.append(cmd) or ''), \
                    mock.patch.object(fec_wifi_ab, 'adb'), \
                    mock.patch.object(fec_wifi_ab, 'run_as', return_value=''), \
                    mock.patch.object(fec_wifi_ab, 'log'), \
                    mock.patch.object(settings_ab, 'set_prefs'), \
                    mock.patch.object(settings_ab, 'check_load', side_effect=SystemExit('load failed')), \
                    mock.patch.object(settings_ab.subprocess, 'Popen', side_effect=fake_popen), \
                    mock.patch.object(settings_ab.time, 'sleep', return_value=None):
                with self.assertRaisesRegex(SystemExit, 'load failed'):
                    settings_ab.run(args)

            self.assertEqual(len(opened_handles), 1)
            self.assertTrue(opened_handles[0].closed)
            self.assertIn('pkill -f "while :" ; true', sh_calls)
            motion.terminate.assert_called_once_with()
            motion.wait.assert_called_once_with(timeout=5)
            stop_host.assert_called_once_with('HOST')
            release_locks.assert_called_once_with()

    def test_settings_ab_compositor_uses_debug_property_without_retired_pref(self):
        import fec_wifi_ab, settings_ab

        self.assertEqual(settings_ab.resolve_compositor_mode('compositor', 'sc10'), 'sc10')
        self.assertEqual(settings_ab.resolve_compositor_mode('tv', 'on'), 'sc1')
        self.assertEqual(settings_ab.resolve_compositor_mode('tv', 'off'), 'off')
        self.assertEqual(settings_ab.resolve_compositor_mode('submit', 'on'), '')
        with self.assertRaises(SystemExit):
            settings_ab.resolve_compositor_mode('submit', 'sc10')

        pushed_xml = []

        def capture_push(*args, **kwargs):
            if args and args[0] == 'push':
                pushed_xml.append(pathlib.Path(args[1]).read_text())
            return ''

        stored = {'xml': '<map>\n</map>\n'}

        def fake_run_as(cmd, **kwargs):
            if cmd.startswith('cp '):
                stored['xml'] = pushed_xml[-1]
            return stored['xml']

        with mock.patch.object(fec_wifi_ab, 'set_prefs'), \
                mock.patch.object(fec_wifi_ab, 'adb', side_effect=capture_push), \
                mock.patch.object(fec_wifi_ab, 'run_as', side_effect=fake_run_as), \
                mock.patch.object(fec_wifi_ab, 'sh'):
            settings_ab.set_prefs('compositor', 'sc10', True)

        self.assertNotIn('checkbox_tv_display_compatibility', stored['xml'])

        # Property readback mismatch must fail loudly.
        with mock.patch.object(fec_wifi_ab, 'sh', side_effect=['', 'off']):
            with self.assertRaisesRegex(SystemExit, 'did not take'):
                settings_ab.set_compositor_prop('sc10')

        # Logcat verification enforces effective layer/interval and rejects silent view_alpha fallback.
        self.assertEqual(
            settings_ab.verify_compositor_log(
                'sc10',
                'I LimeLog: Compositor keepalive active: layer=surface_control_clear (100 ms), trigger=debug:sc10\n',
            ),
            'layer=surface_control_clear (100 ms), trigger=debug:sc10',
        )
        with self.assertRaisesRegex(SystemExit, 'view_alpha'):
            settings_ab.verify_compositor_log(
                'sc10',
                'W LimeLog: Compositor keepalive falling back to view_alpha after SurfaceControl start failure\n'
                'I LimeLog: Compositor keepalive active: layer=view_alpha (100 ms), trigger=debug:sc10\n',
            )
        with self.assertRaisesRegex(SystemExit, 'still activated'):
            settings_ab.verify_compositor_log(
                'off',
                'I LimeLog: Compositor keepalive active: layer=view_black (100 ms), trigger=auto:keep_on\n',
            )

    def test_host_gone_closes_handle_and_waits_for_logcat_before_reading(self):
        import fec_wifi_ab, host_gone

        with tempfile.TemporaryDirectory() as d:
            root = pathlib.Path(d)
            out_dir = root / 'out'
            profile = root / 'profile'
            (profile / 'logs').mkdir(parents=True)
            (profile / 'logs' / 'butterpollo.log').write_text('host log')
            opened_handles = []
            logcat = mock.Mock()
            logcat.poll.return_value = None
            logcat_path = out_dir / 'kill-1-logcat.txt'

            def fake_popen(*args, **kwargs):
                opened_handles.append(kwargs['stdout'])
                return logcat

            def flush_on_wait(timeout=None):
                logcat_path.write_text('FLUSHED_LOGCAT\n', encoding='utf-8')
                return 0

            logcat.wait.side_effect = flush_on_wait
            seen_texts = []

            args = argparse.Namespace(event='kill', hold=0, warmup=0, watch=0, rep=1, tag='kill-1',
                                      lock_wait=1, apk=None, computer='njrf')
            with mock.patch.object(host_gone, 'OUT', out_dir), \
                    mock.patch.object(fec_wifi_ab, 'PROFILE', profile), \
                    mock.patch.object(fec_wifi_ab, 'installed_host_idle'), \
                    mock.patch.object(fec_wifi_ab, 'take_locks'), \
                    mock.patch.object(fec_wifi_ab, 'release_locks'), \
                    mock.patch.object(fec_wifi_ab, 'start_host', return_value='HOST'), \
                    mock.patch.object(fec_wifi_ab, 'stop_host'), \
                    mock.patch.object(fec_wifi_ab, 'sh', return_value=''), \
                    mock.patch.object(fec_wifi_ab, 'adb', return_value=b'png'), \
                    mock.patch.object(host_gone, 'set_prefs'), \
                    mock.patch.object(host_gone, 'focus', return_value='com.limelight.Game'), \
                    mock.patch.object(host_gone, 'device_time_offset', return_value=0.0), \
                    mock.patch.object(host_gone, 'host_pid', return_value=999), \
                    mock.patch.object(host_gone.subprocess, 'Popen', side_effect=fake_popen), \
                    mock.patch.object(host_gone.subprocess, 'run'), \
                    mock.patch.object(host_gone, 'analyse', side_effect=lambda t, *a: seen_texts.append(t) or ({}, [])), \
                    mock.patch.object(host_gone, 'verdict', return_value=True), \
                    mock.patch.object(host_gone.time, 'sleep', return_value=None), \
                    contextlib.redirect_stdout(io.StringIO()):
                host_gone.run(args)

            self.assertEqual(len(opened_handles), 1)
            self.assertTrue(opened_handles[0].closed)
            logcat.terminate.assert_called_once_with()
            logcat.wait.assert_called_once_with(timeout=5)
            self.assertEqual(seen_texts, ['FLUSHED_LOGCAT\n'])

    def test_fec_wifi_and_smoothest_close_log_handles_and_stop_motion(self):
        import fec_wifi_ab, smoothest_ab

        with tempfile.TemporaryDirectory() as d:
            root = pathlib.Path(d)
            out_dir = root / 'out'
            profile = root / 'profile'
            (profile / 'logs').mkdir(parents=True)
            (profile / 'sunshine.conf').write_text('output_name = old\n')
            host_handles = []
            proc = mock.Mock()
            proc.poll.return_value = None

            with mock.patch.object(fec_wifi_ab, 'OUT', out_dir), \
                    mock.patch.object(fec_wifi_ab, 'PROFILE', profile), \
                    mock.patch.object(fec_wifi_ab, 'our_hosts', return_value=[]), \
                    mock.patch.object(fec_wifi_ab, 'primary_monitor', return_value={'device_id': 'DEV1', 'display_name': 'D1'}), \
                    mock.patch.object(fec_wifi_ab.subprocess, 'Popen',
                                      side_effect=lambda *a, **kw: host_handles.append(kw['stdout']) or proc), \
                    mock.patch.object(fec_wifi_ab.time, 'sleep', return_value=None):
                self.assertIs(fec_wifi_ab.start_host('t1'), proc)
            self.assertTrue(host_handles[0].closed)

            motion_handles = []
            motion = mock.Mock()
            motion.poll.return_value = None
            motion.wait.return_value = 0
            args = argparse.Namespace(arm='on', pacing='smooth', rep=1, lock_wait=1, apk=pathlib.Path('app.apk'), seconds=10)
            with mock.patch.object(smoothest_ab, 'OUT', out_dir), \
                    mock.patch.object(fec_wifi_ab, 'installed_host_idle'), \
                    mock.patch.object(fec_wifi_ab, 'take_locks'), \
                    mock.patch.object(fec_wifi_ab, 'release_locks'), \
                    mock.patch.object(fec_wifi_ab, 'start_host', return_value='HOST'), \
                    mock.patch.object(fec_wifi_ab, 'stop_host'), \
                    mock.patch.object(fec_wifi_ab, 'primary_monitor', return_value={'display_name': 'D1'}), \
                    mock.patch.object(fec_wifi_ab, 'sh', side_effect=['', '', '', '', SystemExit('mid abort'), '']), \
                    mock.patch.object(fec_wifi_ab, 'adb'), \
                    mock.patch.object(fec_wifi_ab, 'run_as', return_value=''), \
                    mock.patch.object(fec_wifi_ab, 'log'), \
                    mock.patch.object(smoothest_ab, 'set_prefs'), \
                    mock.patch.object(smoothest_ab.subprocess, 'Popen',
                                      side_effect=lambda *a, **kw: motion_handles.append(kw['stdout']) or motion), \
                    mock.patch.object(smoothest_ab.time, 'sleep', return_value=None):
                with self.assertRaises(SystemExit):
                    smoothest_ab.run(args)
            self.assertTrue(motion_handles[0].closed)
            motion.terminate.assert_called_once_with()
            motion.wait.assert_called_once_with(timeout=5)


if __name__ == '__main__':
    unittest.main()
