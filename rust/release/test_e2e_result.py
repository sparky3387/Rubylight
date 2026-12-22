import io, json, pathlib, subprocess, sys, tempfile, unittest
from unittest.mock import patch
from e2e_result import active_clients, completed_motion_log, evaluate, host_frames, not_in_front, strip_behind
from e2e_result import LAUNCH_CHECKS, PAIRING_CHECKS, WORKSTATION_CHECKS, protocol_passed, release_protocol_passed


class ProtocolResults(unittest.TestCase):
    def test_partial_or_aborted_checks_cannot_pass(self):
        complete = dict.fromkeys(PAIRING_CHECKS | LAUNCH_CHECKS | WORKSTATION_CHECKS, True)
        self.assertTrue(protocol_passed(complete, completed=True, workstations=True))
        self.assertFalse(protocol_passed(complete, completed=False, workstations=True))
        for case in complete:
            missing = complete.copy()
            del missing[case]
            self.assertFalse(protocol_passed(missing, completed=True, workstations=True), case)
            for value in (False, 1, 'true', None):
                missing[case] = value
                self.assertFalse(protocol_passed(missing, completed=True, workstations=True), case)

    def test_pairing_only_is_useful_on_its_own_and_never_qualifies_as_release_evidence(self):
        checks = dict.fromkeys(PAIRING_CHECKS | WORKSTATION_CHECKS, True)
        self.assertFalse(protocol_passed(checks, completed=True, workstations=True, pairing_only=True))
        checks['paired client can read the app list'] = True
        self.assertTrue(protocol_passed(checks, completed=True, workstations=True, pairing_only=True))
        record = dict(passed=True, checks=checks, host_sha256='abc', pairing_only=True)
        self.assertFalse(release_protocol_passed(record, '8.0.0', 'abc'))
        checks.update(dict.fromkeys(LAUNCH_CHECKS, True))
        self.assertFalse(release_protocol_passed(record, '8.0.0', 'abc'))

    def test_checks_follow_the_release_version_and_exact_host(self):
        legacy = dict(passed=True, checks=dict.fromkeys(PAIRING_CHECKS | LAUNCH_CHECKS, True))
        self.assertTrue(release_protocol_passed(legacy, '7.9.5', 'abc'))
        self.assertFalse(release_protocol_passed(legacy, '8.0.0', 'abc'))
        current = dict(legacy, checks=legacy['checks'].copy(), pairing_only=False, host_sha256='abc')
        self.assertFalse(release_protocol_passed(current, '8.0.0', 'abc'))
        current['checks'].update(dict.fromkeys(WORKSTATION_CHECKS, True))
        self.assertTrue(release_protocol_passed(current, '8.0.0-rc.1', 'abc'))
        self.assertFalse(release_protocol_passed(current, '8.0.0', 'different'))
        self.assertFalse(release_protocol_passed(dict(current, passed=False), '8.0.0', 'abc'))
        del current['host_sha256']
        self.assertFalse(release_protocol_passed(current, '8.0.0', 'abc'))


GOOD = '''RESULT frames=1800 decoded_frames=1800 audio_packets=6000 failures=0
AUDIO_SIGNAL samples=2880000 peak=0.050000 rms=0.035000
AUDIO_TONE blocks=11000 min_rms=0.034000 max_rms=0.036000 continuous=1
STEADY warmup_seconds=3.000 seconds=27.000 frames=1621 fps=60.000 intervals_over_1_5_period=0
STEADY_HOST samples=1621 mean_ms=1.500 p50_ms=1.500 p95_ms=1.700 p99_ms=2.000 max_ms=2.500
ARRIVAL_INTERVAL samples=1621 mean_ms=16.667 p50_ms=16.667 p95_ms=17.000 p99_ms=18.000 max_ms=20.000
VISUAL frames=1621 unique=1621 repeats=0 skipped_render_frames=1620 unique_fps=60.000 coverage=1.000000
PERFORMANCE seconds=30.000 received_fps=60.00 decoded_fps=60.00 host_mean_ms=1.500 decoder_mean_ms=4.000
INTEROPERABILITY PASS
'''
# The strip moves at the stream rate here, so the receiver sees every frame.
RECOVERY = GOOD.replace('skipped_render_frames=1620', 'skipped_render_frames=0') + '''IDR_PROBE samples=16 mean_ms=12.000 p50_ms=11.000 p95_ms=20.000 max_ms=24.000 requested=16 sent=16 decoded=16
PICTURE_AGE samples=1621 mean_ms=12.000 p50_ms=11.000 p95_ms=18.000 p99_ms=22.000 max_ms=30.000
'''
# The host's per-claim trace (RUST_LOG=info,pacing=trace): new pictures only.
CLAIMS = ''.join(f'2026-10-09T10:00:00Z TRACE pacing: claim capture_id={i} presented={i * 16667} acquired={i * 16667 + 300} '
                 f'seen={i * 16667 + 400} claim={i * 16667 + 500} interval=16667 deadline=0 source_id=1 stream_id=e2e fresh=true\n'
                 for i in range(1, 700))
AGAIN = CLAIMS + (
    '2026-10-09T10:00:09Z TRACE pacing: claim capture_id=500 presented=8333500 acquired=8333800 seen=0 '
    'claim=8340000 interval=16667 deadline=0 source_id=1 stream_id=e2e fresh=false\n')
PYROWAVE = GOOD + '''PYROWAVE framing=records bitstream=186f0393 encrypted=1 record_frames=1800 partial_frames=0 hdr_frames=0
PICTURE_AGE samples=1621 mean_ms=12.000 p50_ms=11.000 p95_ms=18.000 p99_ms=22.000 max_ms=30.000
'''


class ReleaseMeasurements(unittest.TestCase):
    def test_virtual_display_focus_is_checked_through_receiver_exit(self):
        taken = 'MOTION stage=foreground taken=true\n'
        lost = 'MOTION stage=foreground taken=false holder=other.exe\n'
        for during_stream in (True, False):
            with self.subTest(during_stream=during_stream), tempfile.TemporaryDirectory() as tmp:
                case = pathlib.Path(tmp)
                (case / 'receiver').mkdir()
                log = case / 'motion.log'
                log.write_text(taken)
                self.assertIsNone(completed_motion_log(case))
                if during_stream:
                    log.write_text(taken + lost)
                (case / 'receiver' / 'moonlight-interop.log').touch()
                observed = completed_motion_log(case)
                log.write_text(taken + lost)
                self.assertEqual(bool(strip_behind(observed)), during_stream)
                self.assertEqual((case / 'motion-stream.log').read_text(), taken + (lost if during_stream else ''))
                self.assertIn('other.exe', strip_behind(log.read_text()))

    def test_source_refresh_query_uses_the_current_windows_mode_without_setting_it(self):
        from e2e_result import display_refresh
        def query(name, current, pointer):
            self.assertEqual((name, current), ('DISPLAY1', 0xffffffff))
            mode = pointer._obj
            self.assertEqual(mode.size, 220)
            self.assertEqual(type(mode).frequency.offset, 184)
            mode.frequency = 240
            return 1
        with patch('ctypes.windll', create=True) as native:
            native.user32.EnumDisplaySettingsW.side_effect = query
            self.assertEqual(display_refresh('DISPLAY1'), 240)
            native.user32.EnumDisplaySettingsW.assert_called_once()

    def test_capture_integrity_rejects_fallback_missing_and_changed_sources(self):
        source = dict(width=1968, height=2184, refresh_hz=240, pixel='RgbaF16')
        opened = 'INFO capture backend opened requested=wgc backend="wgc" output=DISPLAY1\n'
        configured = ('INFO stream configured width=1920 height=1080 requested_capture=wgc '
                      'source_width=1968 source_height=2184 source_refresh_hz=240 source_pixel=RgbaF16\n')
        check = lambda log: evaluate(GOOD, 0, 'hevc', '1920x1080x60', host_log=log,
                                     requested_capture='wgc', requested_source=source)
        matched = check(opened + configured)
        self.assertTrue(matched['passed'], matched['failures'])
        self.assertEqual(matched['comparison'], 'matched')
        self.assertEqual(matched['capture_sources'], [{k: str(v) for k, v in source.items()}])
        fallback = opened.replace('backend="wgc"', 'backend="ddx"')
        for log in (fallback + configured, opened + configured + fallback):
            result = check(log)
            self.assertFalse(result['passed'])
            self.assertEqual(result['comparison'], 'fallback')
            self.assertIn('ddx', result['capture_backends'])
        for log in ('', configured, opened, opened + configured.replace('source_pixel=RgbaF16', ''),
                    opened + configured + configured.replace('source_width=1968', 'source_width=1920')):
            self.assertFalse(check(log)['passed'])
        for key, wrong in [('width', '1920'), ('height', '1080'), ('refresh_hz', '120'), ('pixel', 'Bgra8')]:
            with self.subTest(key=key):
                self.assertFalse(check(opened + configured.replace(f'source_{key}={source[key]}', f'source_{key}={wrong}'))['passed'])
        for alias_name in ('dxgi', 'dda'):
            with self.subTest(requested_capture=alias_name):
                alias = evaluate(GOOD, 0, 'hevc', '1920x1080x60', host_log=fallback + configured,
                                 requested_capture=alias_name, requested_source=source)
                self.assertTrue(alias['passed'], alias['failures'])

    def test_picture_age_is_reported_for_every_codec(self):
        for codec in ('h264', 'hevc', 'av1', 'pyrowave'):
            result = evaluate(PYROWAVE, 0, codec, '1920x1080x60')
            self.assertTrue(result['passed'], result['failures'])
            self.assertEqual([result[f'picture_age_{key}_ms'] for key in ('mean', 'p95', 'p99')], [12, 18, 22])
        legacy = evaluate(GOOD, 0, 'hevc', '1920x1080x60')
        self.assertTrue(legacy['passed'])
        self.assertIsNone(legacy['picture_age_mean_ms'])
        self.assertEqual(legacy['comparison'], 'unverified')

    def test_one_disconnect_does_not_hide_another_active_client(self):
        log = ('INFO CLIENT CONNECTED client=phone\n'
               'INFO CLIENT CONNECTED client="living room"\n'
               'INFO CLIENT DISCONNECTED client="living room"\n')
        self.assertEqual(active_clients(log), ['phone'])
        self.assertEqual(active_clients(log + 'INFO CLIENT DISCONNECTED client=phone\n'), [])

    def test_repeated_names_and_log_rotation_do_not_hide_a_stream(self):
        log = ('INFO CLIENT DISCONNECTED client=phone\n'
               'INFO CLIENT CONNECTED client=phone\n'
               'INFO CLIENT CONNECTED client=phone\n'
               'INFO CLIENT DISCONNECTED client=phone\n')
        self.assertEqual(active_clients(log), ['phone'])

    def test_a_host_restart_ends_streams_it_never_logged_as_closed(self):
        log = ('INFO butterpollo::stream: CLIENT CONNECTED client=phone\n'
               'INFO butterpollo: Butterpollo Rust host started version="2.0.0"\n')
        self.assertEqual(active_clients(log), [])
        self.assertEqual(active_clients(log + 'INFO butterpollo::stream: CLIENT CONNECTED client=tv\n'), ['tv'])

    def test_validation_requires_1080p60_for_both_pyrowave_modes(self):
        with tempfile.TemporaryDirectory() as folder:
            root = pathlib.Path(folder)
            work, package = root / 'work', root / 'package'
            package.mkdir()
            (package / 'butterpollo.exe').write_bytes(b'host')
            protocol = work / 'protocol'
            protocol.mkdir(parents=True)
            checks = dict.fromkeys(PAIRING_CHECKS | LAUNCH_CHECKS, True)
            (protocol / 'result.json').write_text(json.dumps(dict(passed=True, checks=checks)))
            cases = [('h264', False, 0), ('hevc', False, 0), ('av1', False, 0), ('hevc', True, 0),
                     ('hevc', False, 16), ('pyrowave', False, 0), ('pyrowave-hdr-444', False, 0)]
            for codec, vrr, recovery in cases:
                name = codec + ('-vrr' if vrr else '-recovery' if recovery else '')
                case = work / f'e2e-{name}'
                case.mkdir()
                text = PYROWAVE.replace('hdr_frames=0', 'hdr_frames=1800') if '-hdr' in codec else PYROWAVE
                text = RECOVERY if recovery else text
                (case / 'result.json').write_text(json.dumps(
                    dict(case=name, **evaluate(text, 0, codec, '1920x1080x60', vrr, recovery=recovery, host_log=CLAIMS))))
            behind = work / 'e2e-hevc-behind'
            behind.mkdir()
            (behind / 'result.json').write_text(json.dumps(dict(
                case='hevc-behind', repainted='520:3:16', **evaluate(GOOD, 0, 'hevc', '1920x1080x60'))))
            # High-rate cases on a 60 Hz release monitor are recorded as display skips.
            for name in ('hevc-120', 'hevc-144', 'hevc-warp'):
                fps = 144 if name == 'hevc-144' else 120
                skipped = work / f'e2e-{name}'
                skipped.mkdir()
                (skipped / 'result.json').write_text(json.dumps(dict(
                    case=name, codec='hevc', mode=f'2560x1440x{fps}', vrr=False, passed=True,
                    skipped=f'the display refreshes at 60 Hz, below the requested {fps} FPS')))
            fast = work / 'e2e-hevc-120'
            script = pathlib.Path(__file__).with_name('validation.py')
            base_args = ['--version', '7.9.5', '--package', str(package), '--work', str(work),
                         '--out', str(root / 'VALIDATION.json')]
            command = [sys.executable, str(script), *base_args]
            compiled = compile(script.read_text(encoding='utf-8'), str(script), 'exec')

            def run_validation(extra=()):
                stdout, stderr = io.StringIO(), io.StringIO()
                code = 0
                with patch.object(sys, 'argv', [str(script), *base_args, *extra]), \
                        patch('sys.stdout', stdout), patch('sys.stderr', stderr):
                    try:
                        exec(compiled, {'__name__': '__main__', '__file__': str(script)})
                    except SystemExit as exc:
                        if isinstance(exc.code, int):
                            code = exc.code
                        elif exc.code is not None:
                            stderr.write(f'{exc.code}\n')
                            code = 1
                    except AssertionError as exc:
                        stderr.write(f'AssertionError: {exc}\n')
                        code = 1
                return subprocess.CompletedProcess(command + list(extra), code, stdout.getvalue(), stderr.getvalue())

            # Exercise one real subprocess invocation plus fast in-process runs for the matrix checks.
            result = subprocess.run(command, capture_output=True, text=True)
            self.assertEqual(result.returncode, 0, result.stderr)
            validation = json.loads((root / 'VALIDATION.json').read_text())['end_to_end']
            self.assertEqual([s['case'] for s in validation['skipped_for_display']], ['hevc-120', 'hevc-144', 'hevc-warp'])
            self.assertNotIn('hevc-120', [s.get('case') for s in validation['streams']])
            fast.rename(work / 'held-120')
            run = run_validation()
            self.assertNotEqual(run.returncode, 0)
            self.assertIn('120 FPS', run.stderr)
            run = run_validation(['--skipped', 'hevc-120'])
            self.assertEqual(run.returncode, 0, run.stderr)
            (work / 'held-120').rename(fast)
            warp = work / 'e2e-hevc-warp'
            warp.rename(work / 'held-warp')
            run = run_validation()
            self.assertNotEqual(run.returncode, 0)
            self.assertIn('Warp-style', run.stderr)
            (work / 'held-warp').rename(warp)
            # The keyframe-request stream is required unless skipped on purpose.
            # A stale -failed directory for a skipped stream is ignored rather than aborting validation.
            stale_failed = work / 'e2e-hevc-recovery-failed'
            stale_failed.mkdir()
            (stale_failed / 'result.json').write_text(json.dumps(dict(
                case='hevc-recovery', codec='hevc', mode='1920x1080x60', vrr=False, passed=False)))
            recovery = work / 'e2e-hevc-recovery'
            recovery.rename(work / 'held')
            run = run_validation()
            self.assertNotEqual(run.returncode, 0)
            self.assertIn('keyframe-request', run.stderr)
            run = run_validation(['--skipped', 'hevc-recovery'])
            self.assertEqual(run.returncode, 0, run.stderr)
            for p in stale_failed.iterdir():
                p.unlink()
            stale_failed.rmdir()
            (work / 'held').rename(recovery)
            # So is the stream with the strip behind a repainting window.
            behind.rename(work / 'held-behind')
            run = run_validation()
            self.assertNotEqual(run.returncode, 0)
            self.assertIn('repainting window', run.stderr)
            run = run_validation(['--skipped', 'hevc-behind'])
            self.assertEqual(run.returncode, 0, run.stderr)
            (work / 'held-behind').rename(behind)
            for codec in ('pyrowave', 'pyrowave-hdr-444'):
                path = work / f'e2e-{codec}' / 'result.json'
                original = path.read_text()
                for mode in ('1280x720x60', '1920x1080x30'):
                    with self.subTest(codec=codec, mode=mode):
                        result = json.loads(original)
                        result['mode'] = mode
                        path.write_text(json.dumps(result))
                        run = run_validation()
                        self.assertNotEqual(run.returncode, 0)
                        self.assertIn('1080p60', run.stderr)
                path.write_text(original)

    def test_continuous_fixed_rate_and_vrr_streams_pass(self):
        for vrr in (False, True):
            for codec in ('h264', 'hevc', 'av1'):
                with self.subTest(vrr=vrr, codec=codec):
                    self.assertTrue(evaluate(GOOD, 0, codec, '1280x720x60', vrr)['passed'])

    def test_sixty_fps_in_pairs_still_fails_smoothness(self):
        paired = GOOD.replace('intervals_over_1_5_period=0', 'intervals_over_1_5_period=810')
        paired = paired.replace('p99_ms=18.000 max_ms=20.000', 'p99_ms=33.333 max_ms=33.333')
        self.assertFalse(evaluate(paired, 0, 'hevc', '1280x720x60')['passed'])

    def test_overspeed_and_underspeed_fail(self):
        for rate in ('54.000', '120.000'):
            with self.subTest(rate=rate):
                self.assertFalse(evaluate(GOOD.replace('fps=60.000', f'fps={rate}'), 0, 'hevc', '1280x720x60', True)['passed'])

    def test_one_large_stall_fails_even_with_good_p99(self):
        stalled = GOOD.replace('max_ms=20.000', 'max_ms=100.000')
        self.assertFalse(evaluate(stalled, 0, 'hevc', '1280x720x60')['passed'])

    def test_repeated_pictures_fail_even_with_regular_packets(self):
        repeated = GOOD.replace('unique_fps=60.000', 'unique_fps=30.000')
        self.assertFalse(evaluate(repeated, 0, 'hevc', '1280x720x60')['passed'])

    def test_missing_measurements_and_unreadable_motion_fail(self):
        for text in ('INTEROPERABILITY PASS', GOOD.replace('coverage=1.000000', 'coverage=0.500000')):
            self.assertFalse(evaluate(text, 0, 'hevc', '1280x720x60')['passed'])

    def test_decoder_time_is_reported_and_required(self):
        self.assertEqual(evaluate(GOOD, 0, 'hevc', '1920x1080x60')['decoder_mean_ms'], 4)
        result = evaluate(GOOD.replace('decoder_mean_ms=4.000', ''), 0, 'hevc', '1920x1080x60')
        self.assertIn('missing measurements: decoder_mean_ms', result['failures'])

    def test_silence_and_audio_gaps_fail(self):
        for text in (GOOD.replace('peak=0.050000', 'peak=0.000000'), GOOD.replace('continuous=1', 'continuous=0')):
            self.assertFalse(evaluate(text, 0, 'hevc', '1280x720x60')['passed'])

    def test_receiver_and_decode_failures_fail(self):
        self.assertFalse(evaluate(GOOD, 1, 'hevc', '1280x720x60')['passed'])
        self.assertFalse(evaluate(GOOD.replace('failures=0', 'failures=1'), 0, 'hevc', '1280x720x60')['passed'])

    def test_source_underruns_explain_but_never_excuse_audio_gaps(self):
        tone = 'AUDIO_RENDER buffer_frames=4800 sample_rate=48000\n'
        interrupted = GOOD.replace('continuous=1', 'continuous=0')
        for log, count in (('', None), (tone, 0),
                           (tone + 'AUDIO_RENDER_UNDERRUN elapsed_seconds=8.500\n', 1)):
            with self.subTest(underruns=count):
                result = evaluate(interrupted, 0, 'hevc', '1280x720x60', tone_log=log)
                self.assertFalse(result['passed'])
                self.assertEqual(result['audio_source_underruns'], count)
                self.assertIn('the captured audio tone was silent or interrupted', result['failures'])
                self.assertEqual(any('source also ran dry' in s for s in result['failures']), count == 1)

    def test_source_startup_does_not_override_measured_continuity(self):
        tone = ('AUDIO_RENDER buffer_frames=4800 sample_rate=48000\n'
                'AUDIO_RENDER_UNDERRUN elapsed_seconds=0.100\n')
        result = evaluate(GOOD, 0, 'hevc', '1280x720x60', tone_log=tone)
        self.assertTrue(result['passed'])
        self.assertEqual(result['audio_source_underruns'], 1)

    def test_keyframe_requests_must_ride_the_next_new_frame(self):
        moving = RECOVERY
        check = lambda client, log=CLAIMS: evaluate(client, 0, 'hevc', '1280x720x60', recovery=16, host_log=log)
        result = check(moving)
        self.assertTrue(result['passed'], result['failures'])
        self.assertEqual((result['host_claims'], result['host_pictures_encoded_again']), (699, 0))
        # The strip at the stream rate repeats and skips pictures by itself:
        # the receiver's counts are reported, the host's trace is judged.
        noisy = check(moving.replace('repeats=0', 'repeats=28').replace('skipped_render_frames=0', 'skipped_render_frames=25'))
        self.assertTrue(noisy['passed'], noisy['failures'])
        self.assertEqual((noisy['pictures_sent_again'], noisy['pictures_skipped']), (28, 25))
        again = check(moving, AGAIN)
        self.assertEqual(again['host_pictures_encoded_again'], 1)
        self.assertTrue(any('unchanged picture again' in f for f in again['failures']), again['failures'])
        # A host that names its reason: a repeat for a pending request fails,
        # one keeping a still source alive (rc.4 under load) is only counted.
        named = lambda choice: AGAIN.replace('fresh=true\n', 'fresh=true choice="fresh"\n').replace(
            'fresh=false\n', f'fresh=false choice="{choice}" selected_is_latest=true\n')
        recovery_repeat = check(moving, named('recovery_repeat'))
        self.assertEqual((recovery_repeat['host_pictures_encoded_again'], recovery_repeat['host_static_repeats']), (1, 0))
        self.assertTrue(any('unchanged picture again' in f for f in recovery_repeat['failures']))
        static = check(moving, named('static_repeat'))
        self.assertTrue(static['passed'], static['failures'])
        self.assertEqual((static['host_pictures_encoded_again'], static['host_static_repeats']), (0, 1))
        untraced = check(moving, 'INFO stream timings fps=60\n')
        self.assertTrue(any('host_claims' in f for f in untraced['failures']), untraced['failures'])
        # A run whose RUST_LOG left out the trace is judged on the rest.
        unasked = evaluate(moving, 0, 'hevc', '1280x720x60', recovery=16,
                           host_log='INFO stream timings fps=60\n', claim_trace=False)
        self.assertTrue(unasked['passed'], unasked['failures'])
        self.assertIsNone(unasked['host_claims'])
        for before, after, failure in (
                ('samples=16 mean', 'samples=15 mean', 'no decoded keyframe'),
                ('decoded=16', 'decoded=15', 'no decoded keyframe'),
                ('p95_ms=20.000 max_ms=24.000', 'p95_ms=51.000 max_ms=60.000', 'three frame periods'),
                # One late frame per keyframe is allowed, beyond 1% of frames.
                ('intervals_over_1_5_period=0', 'intervals_over_1_5_period=32', None),
                ('p99_ms=18.000 max_ms=20.000', 'p99_ms=26.000 max_ms=34.000', None),
                ('intervals_over_1_5_period=0', 'intervals_over_1_5_period=33', 'excessive gaps'),
                ('p99_ms=18.000 max_ms=20.000', 'p99_ms=26.000 max_ms=51.000', 'excessive gaps'),
                ('IDR_PROBE', 'NO_PROBE', 'missing measurements')):
            with self.subTest(after=after):
                result = check(moving.replace(before, after))
                self.assertEqual(result['passed'], failure is None, result['failures'])
                if failure:
                    self.assertTrue(any(failure in f for f in result['failures']), result['failures'])
        # Without requests the gap rules are unchanged.
        self.assertFalse(evaluate(GOOD.replace('p99_ms=18.000 max_ms=20.000', 'p99_ms=26.000 max_ms=34.000'),
                                  0, 'hevc', '1280x720x60')['passed'])
        # Picture age is reported, not judged, and other streams ignore the probe.
        self.assertEqual(check(moving)['picture_age_p99_ms'], 22)
        self.assertNotIn('pictures_sent_again', evaluate(GOOD, 0, 'hevc', '1280x720x60'))

    def test_a_strip_that_ran_behind_another_window_is_named(self):
        stages = 'MOTION stage=display name=\\\\.\\DISPLAY1\nMOTION stage=window\n'
        taken = stages + 'MOTION stage=foreground taken=true\nMOTION stage=device\nMOTION_PROGRESS frames=300 seconds=5.000\n'
        self.assertIsNone(strip_behind(taken))
        # Windows refused, another window took the foreground mid-stream, or the probe is too old to say.
        refused = strip_behind(stages + 'MOTION stage=foreground taken=false holder=Orca.exe\nMOTION stage=device\n')
        self.assertIn('not the foreground window (Orca.exe was)', refused)
        self.assertIn('(game.exe was)', strip_behind(taken + 'MOTION stage=foreground taken=false holder=game.exe\r\n'))
        self.assertIn('not the foreground window:', strip_behind(stages + 'MOTION stage=device\n'))
        # The window repainted in front of the strip is judged by its own lines, not the strip's.
        repainted = stages + 'MOTION stage=repainted place=in-front\nMOTION stage=repainter taken=true\n'
        self.assertIsNone(not_in_front(repainted, 'repainter', 'the repainted window'))
        self.assertIn('the repainted window was not the foreground window (Orca.exe was)', not_in_front(
            repainted + 'MOTION stage=repainter taken=false holder=Orca.exe\n', 'repainter', 'the repainted window'))
        self.assertIn('not the foreground window:', not_in_front(taken, 'repainter', 'the repainted window'))

    def test_pyrowave_sdr_and_hdr_records_pass_with_picture_age(self):
        for codec, hdr in (('pyrowave', 0), ('pyrowave-hdr-444', 1800)):
            with self.subTest(codec=codec):
                result = evaluate(PYROWAVE.replace('hdr_frames=0', f'hdr_frames={hdr}'), 0, codec, '1920x1080x60')
                self.assertTrue(result['passed'], result['failures'])
                self.assertEqual(result['picture_age_mean_ms'], 12)

    def test_pyrowave_transport_only_or_codec_fallback_cannot_pass(self):
        for text in ('RESULT frames=1800 decoded_frames=1800 audio_packets=6000 failures=0\nINTEROPERABILITY PASS', GOOD):
            self.assertFalse(evaluate(text, 0, 'pyrowave', '1920x1080x60')['passed'])

    def test_pyrowave_requires_complete_encrypted_records_and_correct_hdr(self):
        for before, after in (('framing=records', 'framing=lengths'), ('bitstream=186f0393', 'bitstream=unknown'),
                              ('encrypted=1', 'encrypted=0'), ('record_frames=1800', 'record_frames=1799'),
                              ('partial_frames=0', 'partial_frames=1'), ('hdr_frames=0', 'hdr_frames=1800')):
            with self.subTest(after=after):
                self.assertFalse(evaluate(PYROWAVE.replace(before, after), 0, 'pyrowave', '1920x1080x60')['passed'])
        self.assertFalse(evaluate(PYROWAVE, 0, 'pyrowave-hdr-444', '1920x1080x60')['passed'])

    def test_pyrowave_requires_decoded_motion_tone_cadence_and_age(self):
        for before, after in (('unique_fps=60.000', 'unique_fps=30.000'), ('coverage=1.000000', 'coverage=0.500000'),
                              ('continuous=1', 'continuous=0'), ('decoded_frames=1800', 'decoded_frames=1799'),
                              ('p99_ms=18.000 max_ms=20.000', 'p99_ms=33.000 max_ms=100.000'),
                              ('PICTURE_AGE samples=1621', 'PICTURE_AGE samples=10'),
                              ('max_ms=30.000', 'max_ms=3001.000'), ('PICTURE_AGE', 'NO_PICTURE_AGE')):
            with self.subTest(after=after):
                self.assertFalse(evaluate(PYROWAVE.replace(before, after), 0, 'pyrowave', '1920x1080x60')['passed'])

    def test_pyrowave_fails_when_the_host_replaces_over_1_percent_of_frames(self):
        with tempfile.TemporaryDirectory() as folder:
            receiver = pathlib.Path(folder)
            self.assertEqual(host_frames(receiver), (None, None))
            samples = [dict(sessions=[]), dict(sessions=[dict(frames_sent=900, frames_replaced=3)]),
                       dict(sessions=[dict(frames_sent=1800, frames_replaced=18)])]
            (receiver / 'stream-pyrowave-1920-1080-60-threads4.json').write_text(json.dumps(dict(samples=samples)))
            self.assertEqual(host_frames(receiver), (1800, 18))
        for frames, passed in (((1800, 0), True), ((1800, 18), True), ((1800, 19), False), ((None, None), False)):
            with self.subTest(frames=frames):
                result = evaluate(PYROWAVE, 0, 'pyrowave', '1920x1080x60', host_frames=frames)
                self.assertEqual(result['passed'], passed, result['failures'])
        # Only e2e.py samples the host; soak runs and other codecs are unaffected.
        self.assertTrue(evaluate(PYROWAVE, 0, 'pyrowave', '1920x1080x60')['passed'])
        self.assertTrue(evaluate(GOOD, 0, 'hevc', '1280x720x60', host_frames=(None, None))['passed'])

    def test_e2e_receiver_timeout_with_unreadable_host_log_and_watchdog_dump_exits_3(self):
        import runpy
        from unittest.mock import Mock
        from gpu_hang import EXIT_GPU_HANG, Guard
        try:
            import requests
        except ModuleNotFoundError:
            self.skipTest('requires requests')
        with tempfile.TemporaryDirectory() as directory:
            root = pathlib.Path(directory).resolve()
            case = root / 'e2e-hevc'
            log = case / 'config/logs/butterpollo.log'
            reports = root / 'reports'
            (reports / 'WATCHDOG').mkdir(parents=True)
            argv = ['e2e.py', '--package', str(root), '--work', str(root), '--client', 'client.exe',
                    '--mode', '1920x1080x60', '--codec', 'hevc']
            deny_log = False
            real_open = pathlib.Path.open

            def prepare(*args, **kwargs):
                log.parent.mkdir(parents=True)
                (case / 'config/sunshine.conf').write_text('capture=wgc')
                log.write_text('encoder capability probe completed\n')
                return {}, dict(display_name='test', refresh_hz=60), dict(id='test', warning=None)

            def guarded_open(path_self, *args, **kwargs):
                if deny_log and path_self.resolve() == log:
                    raise PermissionError(13, 'permission denied reading host log', str(path_self))
                return real_open(path_self, *args, **kwargs)

            def spawn(command, **kwargs):
                process = Mock()
                process.poll.return_value = None
                if 'hevc' in command:
                    def timeout():
                        nonlocal deny_log
                        process.poll.side_effect = None
                        deny_log = True
                        (reports / 'WATCHDOG' / 'WATCHDOG-20261220-0404.dmp').write_bytes(b'wd')
                        raise subprocess.TimeoutExpired(command, 120)
                    process.poll.side_effect = timeout
                return process

            with (patch.dict(sys.modules, demo_content=Mock()), patch('sys.argv', argv),
                  patch('user_idle.mark_this_process'), patch('e2e_host.installed_idle'),
                  patch('e2e_host.prepare', side_effect=prepare), patch('e2e_host.receiver_environment', return_value={}),
                  patch('requests.Session'), patch('subprocess.Popen', side_effect=spawn),
                  patch('subprocess.CREATE_NO_WINDOW', 0, create=True), patch('time.sleep'),
                  patch('machine_load.snapshot'), patch('builtins.print'),
                  patch.object(pathlib.Path, 'open', guarded_open),
                  patch('gpu_hang.Guard', side_effect=lambda path: Guard(path, reports)),
                  self.assertRaises(SystemExit) as stopped):
                runpy.run_path(str(pathlib.Path(__file__).with_name('e2e.py')))
            self.assertEqual(stopped.exception.code, EXIT_GPU_HANG)
            result = json.loads((case / 'result.json').read_text())
            self.assertFalse(result['passed'])
            self.assertIn('WATCHDOG-20261220-0404.dmp', result['gpu_hang'])
            self.assertIn('PermissionError', result['host_log_error'])

    def test_e2e_broken_stdout_and_stderr_pipes_preserve_exit_code_3_in_subprocess(self):
        import os
        try:
            import requests  # noqa: F401
        except ModuleNotFoundError:
            self.skipTest('requires requests')
        release_dir = str(pathlib.Path(__file__).resolve().parent)
        e2e_path = str(pathlib.Path(__file__).with_name('e2e.py'))
        driver = (
            "import os, pathlib, runpy, subprocess, sys\n"
            "from unittest.mock import Mock, patch\n"
            f"sys.path.insert(0, {release_dir!r})\n"
            "from gpu_hang import Guard\n"
            "mode, directory = sys.argv[1], sys.argv[2]\n"
            "root = pathlib.Path(directory).resolve()\n"
            "case = root / 'e2e-hevc'\n"
            "log = case / 'config/logs/butterpollo.log'\n"
            "reports = root / 'reports'\n"
            "(reports / 'WATCHDOG').mkdir(parents=True, exist_ok=True)\n"
            "argv = ['e2e.py', '--package', str(root), '--work', str(root), '--client', 'client.exe',\n"
            "        '--mode', '1920x1080x60', '--codec', 'hevc']\n"
            "deny_log = [False]\n"
            "real_open = pathlib.Path.open\n"
            "def prepare(*a, **kw):\n"
            "    log.parent.mkdir(parents=True)\n"
            "    (case / 'config/sunshine.conf').write_text('capture=wgc')\n"
            "    log.write_text('encoder capability probe completed\\n')\n"
            "    return {}, dict(display_name='test', refresh_hz=60), dict(id='test', warning=None)\n"
            "def guarded_open(path_self, *a, **kw):\n"
            "    if deny_log[0] and path_self.resolve() == log:\n"
            "        raise PermissionError(13, 'denied', str(path_self))\n"
            "    return real_open(path_self, *a, **kw)\n"
            "def spawn(command, **kw):\n"
            "    p = Mock(); p.poll.return_value = None\n"
            "    if 'hevc' in command:\n"
            "        def timeout():\n"
            "            p.poll.side_effect = None; deny_log[0] = True\n"
            "            (reports / 'WATCHDOG' / 'WATCHDOG-20261220-0505.dmp').write_bytes(b'wd')\n"
            "            raise subprocess.TimeoutExpired(command, 120)\n"
            "        p.poll.side_effect = timeout\n"
            "    return p\n"
            "real_write = pathlib.Path.write_text\n"
            "def maybe_fail_report(path_self, *a, **kw):\n"
            "    if mode == 'stderr' and path_self.name == 'result.json':\n"
            "        raise OSError('disk full')\n"
            "    return real_write(path_self, *a, **kw)\n"
            "with (patch.dict(sys.modules, demo_content=Mock()), patch('sys.argv', argv),\n"
            "      patch('user_idle.mark_this_process'), patch('e2e_host.installed_idle'),\n"
            "      patch('e2e_host.prepare', side_effect=prepare), patch('e2e_host.receiver_environment', return_value={}),\n"
            "      patch('requests.Session'), patch('subprocess.Popen', side_effect=spawn),\n"
            "      patch('subprocess.CREATE_NO_WINDOW', 0, create=True), patch('time.sleep'),\n"
            "      patch('machine_load.snapshot'),\n"
            "      patch.object(pathlib.Path, 'open', guarded_open),\n"
            "      patch.object(pathlib.Path, 'write_text', maybe_fail_report),\n"
            "      patch('gpu_hang.Guard', side_effect=lambda path: Guard(path, reports))):\n"
            f"    runpy.run_path({e2e_path!r}, run_name='__main__')\n"
        )
        for mode in ('stdout', 'stderr'):
            with self.subTest(mode=mode), tempfile.TemporaryDirectory() as directory:
                read_fd, write_fd = os.pipe()
                os.close(read_fd)
                try:
                    kwargs = {'stdout': write_fd} if mode == 'stdout' else {'stderr': write_fd}
                    proc = subprocess.run(
                        [sys.executable, '-c', driver, mode, directory],
                        **kwargs,
                    )
                finally:
                    os.close(write_fd)
                self.assertEqual(proc.returncode, 3)


if __name__ == '__main__':
    unittest.main()
