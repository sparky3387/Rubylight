import contextlib, io, json, pathlib, sys, unittest
from unittest import mock

sys.path.insert(0, str(pathlib.Path(__file__).resolve().parent))
import ci  # noqa: E402


def _run_item(run_id, workflow, status='completed', conclusion='success', event='push'):
    return {
        'databaseId': run_id,
        'workflowName': workflow,
        'headSha': 'abcdef1234567890',
        'status': status,
        'conclusion': conclusion,
        'event': event,
        'url': f'https://github.com/RamazanKara/Rubylight/actions/runs/{run_id}',
        'createdAt': '2026-12-01T10:00:00Z',
        'updatedAt': '2026-12-01T10:05:30Z',
    }


class CiJsonAndDigest(unittest.TestCase):
    def _invoke(self, argv, *, runs_seq=None, jobs_by_id=None, logs_by_id=None,
                sha='abcdef1234567890', files=('rust/core/session/src/lib.rs',)):
        runs_seq = list(runs_seq or ['[]'])
        jobs_by_id = jobs_by_id or {}
        logs_by_id = logs_by_id or {}
        calls = []

        def fake_gh(*args, check=True):
            calls.append(args)
            if args[:2] == ('run', 'list'):
                return runs_seq.pop(0) if len(runs_seq) > 1 else runs_seq[0]
            if args[:2] == ('run', 'view'):
                run_id = int(args[2])
                if '--log-failed' in args:
                    return logs_by_id.get(run_id, '')
                if '--json' in args:
                    return json.dumps({'jobs': jobs_by_id.get(run_id, [])})
            return ''

        out = io.StringIO()
        with mock.patch.object(ci, 'gh', side_effect=fake_gh), \
                mock.patch.object(ci, 'remote_head', return_value=sha), \
                mock.patch.object(ci, 'branch_files', return_value=list(files)), \
                mock.patch.object(ci.time, 'sleep'), \
                contextlib.redirect_stdout(out):
            code = ci.main(['wip/test', '--poll', '0', '--settle', '0', *argv])
        return code, out.getvalue(), calls

    def test_json_pass_emits_pure_json_summary(self):
        runs = json.dumps([
            _run_item(101, 'Rubylight Windows', 'completed', 'success'),
            _run_item(102, 'Developer workflow checks', 'completed', 'success'),
        ])
        code, out, calls = self._invoke(['--json'], runs_seq=[runs])
        self.assertEqual(code, 0, out)
        payload = json.loads(out)
        self.assertEqual(payload['branch'], 'wip/test')
        self.assertEqual(payload['sha'], 'abcdef1234567890')
        self.assertEqual(payload['status'], 'passed')
        self.assertEqual(payload['exit_code'], 0)
        self.assertEqual(payload['missing'], [])
        self.assertEqual(payload['failure_digest'], [])
        self.assertEqual(len(payload['runs']), 2)
        self.assertEqual(payload['runs'][0]['seconds'], 330)
        self.assertFalse(any('--log-failed' in c for c in calls))

    def test_json_failure_fetches_failed_logs_and_builds_structured_digest(self):
        runs = json.dumps([
            _run_item(201, 'Rubylight Windows', 'completed', 'failure'),
            _run_item(202, 'Developer workflow checks', 'completed', 'success'),
        ])
        jobs = {
            201: [
                {
                    'name': 'lint',
                    'conclusion': 'failure',
                    'steps': [
                        {'name': 'Checkout', 'conclusion': 'success'},
                        {'name': 'Run clippy', 'conclusion': 'failure'},
                    ],
                },
                {'name': 'test', 'conclusion': 'success', 'steps': []},
            ],
        }
        logs = {
            201: '\n'.join([
                'lint\tRun clippy\t2026-12-01T10:04:00.123Z ##[group]Running clippy',
                'lint\tRun clippy\t2026-12-01T10:04:01.000Z \x1b[31merror[E0308]: mismatched types\x1b[0m',
                'lint\tRun clippy\t2026-12-01T10:04:01.001Z  --> rust/core/session/src/lib.rs:42:9',
                'lint\tRun clippy\t2026-12-01T10:04:01.002Z ##[error]Process completed with exit code 101.',
            ]),
        }
        code, out, calls = self._invoke(['--json'], runs_seq=[runs], jobs_by_id=jobs, logs_by_id=logs)
        self.assertEqual(code, 1, out)
        payload = json.loads(out)
        self.assertEqual(payload['status'], 'failed')
        self.assertEqual(payload['exit_code'], 1)
        win_run = next(r for r in payload['runs'] if r['workflow'] == 'Rubylight Windows')
        self.assertEqual(win_run['failed_jobs'], [{
            'name': 'lint',
            'conclusion': 'failure',
            'failed_steps': ['Run clippy'],
        }])
        digest = payload['failure_digest']
        self.assertLessEqual(len(digest), ci.DIGEST_MAX_LINES)
        self.assertIn('FAIL Rubylight Windows / lint', digest[0])
        self.assertIn('rust/core/session/src/lib.rs:42:9: error[E0308]: mismatched types', '\n'.join(digest))
        self.assertTrue(any('--log-failed' in c for c in calls))

    def test_human_mode_prints_failure_digest_and_digest_lines_zero_skips_log_fetch(self):
        runs = json.dumps([
            _run_item(301, 'Nightjar Android', 'completed', 'failure'),
        ])
        jobs = {301: [{'name': 'unit-tests', 'conclusion': 'failure', 'steps': []}]}
        logs = {
            301: '\n'.join([
                'unit-tests\tGradle\t2026-12-01T10:04:00Z com.limelight.GameQualityTest > testScale FAILED',
                'unit-tests\tGradle\t2026-12-01T10:04:01Z client/app/src/main/java/A.java:15: error: cannot find symbol',
            ]),
        }
        code, out, calls = self._invoke(
            [], runs_seq=[runs], jobs_by_id=jobs, logs_by_id=logs,
            files=('client/app/src/main/java/A.java',),
        )
        self.assertEqual(code, 1)
        self.assertIn('failed job: unit-tests', out)
        self.assertIn('com.limelight.GameQualityTest > testScale FAILED', out)
        self.assertIn('client/app/src/main/java/A.java:15:1: error: cannot find symbol', out)
        self.assertTrue(any('--log-failed' in c for c in calls))

        code0, out0, calls0 = self._invoke(
            ['--json', '--digest-lines', '0'], runs_seq=[runs], jobs_by_id=jobs, logs_by_id=logs,
            files=('client/app/src/main/java/A.java',),
        )
        self.assertEqual(code0, 1)
        self.assertEqual(json.loads(out0)['failure_digest'], [])
        self.assertFalse(any('--log-failed' in c for c in calls0))

    def test_failure_digest_caps_strictly_at_40_lines_for_single_and_multi_job_failures(self):
        noisy_lines = []
        for idx in range(1, 70):
            noisy_lines.append(f'error[E0425]: missing item {idx}')
            noisy_lines.append(f'  --> rust/core/src/f.rs:{idx}:1')
        digest_single = ci.format_failure_digest([
            ('Rubylight Windows', 'https://x/1', [{'name': 'test', 'conclusion': 'failure', 'failed_steps': []}],
             {'test': noisy_lines}),
        ])
        self.assertEqual(len(digest_single), 40)
        self.assertIn('more diagnostic lines', digest_single[-1])

        digest_multi = ci.format_failure_digest([
            ('Rubylight Windows', 'https://x/1',
             [{'name': 'lint', 'conclusion': 'failure', 'failed_steps': []},
              {'name': 'test', 'conclusion': 'failure', 'failed_steps': []}],
             {'lint': noisy_lines, 'test': noisy_lines}),
            ('Nightjar Android', 'https://x/2',
             [{'name': 'android', 'conclusion': 'failure', 'failed_steps': []}],
             {'android': [f'FAIL: test_case_{i} (suite.Test)' for i in range(30)]}),
        ])
        self.assertEqual(len(digest_multi), 40)
        joined = '\n'.join(digest_multi)
        self.assertIn('FAIL Rubylight Windows / lint', joined)
        self.assertIn('FAIL Rubylight Windows / test', joined)
        self.assertIn('FAIL Nightjar Android / android', joined)
        self.assertIn('more diagnostic lines', digest_multi[-1])

    def test_parse_failed_log_and_tail_fallback_handle_noise_and_json_mocks(self):
        self.assertEqual(ci.parse_failed_log('{"jobs": [{"name": "lint"}]}'), {})
        parsed = ci.parse_failed_log('jobA\tstep1\t2026-12-01T00:00:00Z \x1b[32mplain output line\x1b[0m\n')
        self.assertEqual(parsed, {'jobA': ['plain output line']})

        unstructured = [f'##[group]g{i}' for i in range(3)] + [f'step line {i}' for i in range(15)]
        tail = ci.extract_log_diagnostics(unstructured, tail_fallback=6)
        self.assertEqual(tail, [f'step line {i}' for i in range(9, 15)])

        only_exit = ['##[error]Process completed with exit code 1.']
        self.assertEqual(ci.extract_log_diagnostics(only_exit), ['Process completed with exit code 1.'])

        empty_logs_digest = ci.format_failure_digest([
            ('Rubylight Windows', 'https://x/9',
             [{'name': 'lint', 'conclusion': 'failure', 'failed_steps': ['Run clippy']}],
             {}),
        ])
        self.assertEqual(empty_logs_digest, [
            'FAIL Rubylight Windows / lint (https://x/9):',
            '  failed step: Run clippy',
        ])

    def test_json_edge_exit_paths_no_branch_no_runs_missing_in_progress_timeout(self):
        code, out, _ = self._invoke(['--json'], sha=None)
        self.assertEqual(code, 2)
        self.assertEqual(json.loads(out)['status'], 'no_branch')

        code, out, _ = self._invoke(['--json'], runs_seq=['[]'])
        self.assertEqual(code, 2)
        self.assertEqual(json.loads(out)['status'], 'no_runs')

        partial = json.dumps([_run_item(401, 'Developer workflow checks', 'completed', 'success')])
        code, out, _ = self._invoke(['--json'], runs_seq=[partial])
        self.assertEqual(code, 2)
        data = json.loads(out)
        self.assertEqual(data['status'], 'missing')
        self.assertEqual(data['missing'], ['Rubylight Windows'])

        running = json.dumps([_run_item(402, 'Rubylight Windows', 'in_progress', '')])
        code, out, _ = self._invoke(['--json', '--no-wait'], runs_seq=[running])
        self.assertEqual(code, 0)
        self.assertEqual(json.loads(out)['status'], 'in_progress')

        with mock.patch.object(ci.time, 'monotonic', side_effect=[0.0, 0.0, 10.0]):
            code, out, _ = self._invoke(['--json', '--timeout', '5', '--settle', '100'], runs_seq=[running])
        self.assertEqual(code, 3)
        self.assertEqual(json.loads(out)['status'], 'timeout')

    def test_default_branch_and_main_read_only_status(self):
        runs = json.dumps([
            _run_item(501, 'Rubylight Windows', 'completed', 'success'),
            _run_item(502, 'Developer workflow checks', 'completed', 'success'),
        ])
        out = io.StringIO()
        with mock.patch.object(ci, 'current_branch', return_value='main'), \
                mock.patch.object(ci, 'remote_head', return_value='abcdef1234567890'), \
                mock.patch.object(ci, 'gh', return_value=runs), \
                contextlib.redirect_stdout(out):
            code = ci.main(['--json', '--no-wait'])
        self.assertEqual(code, 0, out.getvalue())
        payload = json.loads(out.getvalue())
        self.assertEqual(payload['branch'], 'main')
        self.assertEqual(payload['status'], 'passed')
        with self.assertRaises(SystemExit), contextlib.redirect_stderr(io.StringIO()):
            ci.main(['main', '--dispatch', 'host'])


if __name__ == '__main__':
    unittest.main()
