"""Synthetic receiver evidence for three-second launch and resume audio."""
import csv, json, pathlib, tempfile, unittest

from soak_result import churn_audio


HEADER = 'arrival_ms,samples,min_rms,max_rms,min_channel_rms,max_channel_rms'
CLOCK = 'RECEIVER_CLOCK start_ms=1000.000000 end_ms=4000.000000'
FORMAT = 'AUDIO channels=2 samples=240'


class ChurnAudio(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.path = pathlib.Path(directory.name) / 'audio.csv'
        self.video = self.path.with_name('video.csv')
        self.video.write_text('arrival_ms\n1330\n')
        self.rows = [[t, 240, -1, 0, .030, .035] for t in range(1835, 4001, 5)]

    def evaluate(self, rows=None, *, clock=CLOCK, framing=FORMAT, header=HEADER, packets=None, samples=None,
                 levels='peak=0.050099 rms=0.03'):
        if rows is None:
            rows = self.rows
        if packets is None:
            packets = len(rows)
        if samples is None:
            samples = len(rows) * 480
        log = f'{clock}\n{framing}\nAUDIO_SIGNAL samples={samples} {levels}\n'
        with self.path.open('w', newline='') as stream:
            stream.write(header + '\n')
            csv.writer(stream).writerows(rows)
        windows, end, failures = churn_audio(self.path, dict(audio_packets=packets), log, 3, self.video)
        if windows:
            self.assertEqual(len(windows), 1)
            self.assertEqual(windows[0]['continuous'], not failures)
            json.dumps(windows, allow_nan=False)
        return windows, end, failures

    def test_only_first_ten_ms_of_decoded_samples_allow_opus_priming(self):
        for row in self.rows[:2]:
            row[-2:] = [0, 0]
        windows, end, failures = self.evaluate()
        self.assertEqual(failures, [])
        self.assertEqual(end, 4000)
        window = windows[0]
        self.assertEqual(window['packets'], 434)
        self.assertEqual(window['decoded_samples'], 434 * 240)
        self.assertEqual(window['checked_samples'], 432 * 240)
        self.assertEqual((window['min_channel_rms'], window['max_channel_rms']), (.030, .035))
        self.assertEqual((window['start_gap_ms'], window['end_gap_ms']), (15, 0))
        self.rows[2][-2:] = [0, 0]
        self.assertIn('tone', self.evaluate()[2][0])

    def test_no_second_priming_allowance_after_video_warmup(self):
        rows = [[t, 240, -1, 0, 0, 0] for t in range(1815, 1830, 5)] + self.rows
        self.assertEqual(self.evaluate(rows)[2], [])
        self.rows[0][-2] = 0
        self.assertIn('tone', self.evaluate(rows)[2][0])

    def test_a_single_quiet_channel_or_block_fails_even_with_a_healthy_peak(self):
        self.rows[-1][-2] = .0175  # Exactly half the loudest block.
        self.assertEqual(self.evaluate()[2], [])
        for low in (0, .017499):
            with self.subTest(low=low):
                self.rows[-1][-2] = low
                self.assertIn('tone', self.evaluate()[2][0])
        for row in self.rows:
            row[-2:] = [.001, .001]
        self.assertIn('tone', self.evaluate()[2][0])

    def test_gap_limit_includes_startup_and_the_last_wait_before_stop(self):
        rows = self.rows[7:]  # First checked packet at warmup + 50 ms.
        self.assertEqual(self.evaluate(rows)[2], [])
        rows[2][0] += .001
        self.assertIn('delivery gap', self.evaluate(rows)[2][0])
        # A callback during teardown must not fill a 55 ms tail.
        rows = self.rows[:-11] + [[4001, 240, -1, 0, .030, .035]]
        windows, _, failures = self.evaluate(rows)
        self.assertEqual(windows[0]['end_gap_ms'], 55)
        self.assertIn('delivery gap', failures[0])

    def test_interruption_and_missing_duration_fail_with_matching_totals(self):
        for rows in (self.rows[:100] + self.rows[110:], self.rows[:1], self.rows[-20:]):
            with self.subTest(packets=len(rows)):
                self.assertIn('delivery gap', ' '.join(self.evaluate(rows)[2]))

    def test_short_gaps_that_accumulate_then_catch_up_still_fail(self):
        for i in range(120):
            self.rows[100 + i][0] += min(i, 120 - i)
        windows, _, failures = self.evaluate()
        self.assertIn('sample clock', failures[0])
        self.assertLess(windows[0]['arrival_gap_max_ms'], 50)
        self.assertGreater(windows[0]['sample_clock_error_max_ms'], 50)

    def test_report_and_csv_must_agree_on_packets_and_interleaved_samples(self):
        for change in (dict(packets=433), dict(samples=434 * 240), dict(samples='private')):
            with self.subTest(change=change):
                self.assertTrue(self.evaluate(**change)[2])
        for framing in ('', 'AUDIO channels=1 samples=240', 'AUDIO channels=2 samples=480'):
            with self.subTest(framing=framing):
                self.assertTrue(self.evaluate(framing=framing)[2])

    def test_signal_summary_must_be_valid_and_cover_the_loudest_block(self):
        for levels in ('peak=0.05 rms=0..03', 'peak=0.030 rms=0.035', 'peak=0.033 rms=0.031',
                       'peak=0.050 rms=0.000'):
            with self.subTest(levels=levels):
                self.assertTrue(self.evaluate(levels=levels)[2])

    def test_clock_and_video_origin_are_required_even_if_audio_looks_good(self):
        for clock in ('', CLOCK + '\n' + CLOCK, CLOCK.replace('4000', '3999'), CLOCK.replace('4000.000000', 'inf')):
            with self.subTest(clock=clock):
                windows, end, failures = self.evaluate(clock=clock)
                self.assertTrue(failures)
                self.assertEqual((windows, end), ([], None))
        for first in ('', 'nan', '9999'):
            with self.subTest(first=first):
                self.video.write_text(f'arrival_ms\n{first}\n')
                self.assertTrue(self.evaluate()[2])

    def test_invalid_or_unchecked_data_never_counts_as_silence_free(self):
        for field, value in ((0, float('nan')), (0, 1835), (1, 0), (1, 120), (1, 5760),
                             (4, -1), (4, .04), (4, 'private'), (5, float('inf')), (5, None)):
            with self.subTest(field=field, value=value):
                rows = self.rows.copy()
                rows[10] = rows[10].copy()
                rows[10][field] = value
                windows, _, failures = self.evaluate(rows)
                self.assertTrue(failures)
                self.assertNotIn('private', json.dumps([windows, failures]))
        self.assertTrue(self.evaluate([r[:4] for r in self.rows], header=HEADER.split(',min_channel')[0])[2])
        self.assertTrue(self.evaluate([r + [.035] for r in self.rows], header=HEADER + ',max_channel_rms')[2])
        self.assertTrue(self.evaluate([])[2])


if __name__ == '__main__':
    unittest.main()
