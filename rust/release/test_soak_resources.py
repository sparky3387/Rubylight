"""Replay settled resource counters without running a host or querying Windows."""
import json, unittest

from soak_result import normalize_gpu, resource_growth


MIB = 1024 * 1024
TARGET = 'luid_0x1_0xA_phys_2'
SIBLING = 'luid_0x1_0xA_phys_3'
OTHER = 'luid_0x2_0xA_phys_2'


def counter(name, dedicated, shared=0, committed=4096):
    return dict(Name=name, DedicatedUsage=dedicated, SharedUsage=shared, TotalCommitted=committed)


def snapshot(i):
    # A recreated surface can be counted on each launch and resume even
    # with a completely flat adapter and process commitment.
    return dict(pid=42, working_set=128 * MIB, handles=400, threads=30,
                gpu_memory=[counter('pid_42_' + TARGET, 387710976 + i * 258473984)],
                gpu_adapter_memory=[counter(OTHER, i * 128 * MIB), counter(SIBLING, 0),
                                    counter('LUID_0x00000001_0x0000000a_PHYS_2', 974114816, 293244928, 1419763712)],
                gpu_memory_error=None, gpu_adapter_error=None)


def timeline(count=26):
    indices = {}
    return [normalize_gpu(snapshot(i), 42, indices) for i in range(count)]


class SoakResources(unittest.TestCase):
    def test_accounting_staircase_is_visible_but_does_not_fail_the_soak(self):
        samples = timeline()
        result = resource_growth(samples, require_gpu=True)
        self.assertTrue(result['passed'], result['failures'])
        gpu = result['gpu_memory']
        self.assertEqual((gpu['status'], gpu['samples'], gpu['warmup']), ('within_budget', 26, 5))
        target, = gpu['targets']
        process = target['process']['DedicatedUsage']
        self.assertEqual(process['last'] - process['first'], 6461849600)
        self.assertEqual(process['per_cycle'], 258473984)
        self.assertEqual((process['first_median'], process['last_median']), (2197028864, 6332612608))
        self.assertTrue(process['diagnostic_only'])
        self.assertEqual(target['uncorroborated_process_growth'], ['DedicatedUsage'])
        self.assertEqual(target['process']['TotalCommitted']['delta'], 0)
        self.assertEqual(target['adapter']['DedicatedUsage']['first'], 974114816)
        self.assertTrue(all(m['delta'] == 0 for m in target['adapter'].values()))
        self.assertNotRegex(json.dumps([samples, result]).lower(), 'luid_|pid_|phys_|"name"')

    def test_retained_bytes_fail_independently_on_process_and_matched_adapter(self):
        for source, field in [('process', 'TotalCommitted'), ('adapter', 'TotalCommitted'),
                              ('adapter', 'SharedUsage'), ('adapter', 'DedicatedUsage')]:
            with self.subTest(source=source, field=field):
                samples = timeline()
                for i, sample in enumerate(samples):
                    sample['gpu_memory'][0][source][field] += i * 8 * MIB
                result = resource_growth(samples)
                self.assertFalse(result['passed'])
                self.assertEqual(result['gpu_memory']['status'], 'growth')
                self.assertNotIn('uncorroborated_process_growth', result['gpu_memory']['targets'][0])
                failure, = result['failures']
                self.assertIn(f'{source} {field}', failure)
                self.assertEqual('host attribution uncertain' in failure, source == 'adapter')

    def test_two_physical_targets_cannot_cancel_out_each_others_growth(self):
        indices, samples = {}, []
        for i in range(26):
            state = snapshot(i)
            state['gpu_memory'].append(counter('pid_42_' + SIBLING, 0))
            state['gpu_adapter_memory'][1]['DedicatedUsage'] = i * 8 * MIB
            state['gpu_adapter_memory'][2]['DedicatedUsage'] -= i * 8 * MIB
            if i % 2:
                state['gpu_adapter_memory'].reverse()
                state['gpu_memory'].reverse()
            samples.append(normalize_gpu(state, 42, indices))
        result = resource_growth(samples)
        self.assertFalse(result['passed'])
        self.assertEqual([t['adapter']['DedicatedUsage']['per_cycle'] for t in result['gpu_memory']['targets']],
                         [-8 * MIB, 8 * MIB])
        self.assertIn('target 1 adapter DedicatedUsage', result['failures'][0])

    def test_warmup_one_spike_and_exact_budget_are_tolerated(self):
        samples = timeline(15)
        for i, sample in enumerate(samples):
            adapter = sample['gpu_memory'][0]['adapter']
            adapter['TotalCommitted'] += (500 if i < 5 or i == 14 else 64 if i >= 10 else 0) * MIB
        self.assertTrue(resource_growth(samples)['passed'])
        for sample in samples[-5:]:
            sample['gpu_memory'][0]['adapter']['TotalCommitted'] += 1
        self.assertFalse(resource_growth(samples)['passed'])
        self.assertFalse(resource_growth(samples[:-1])['passed'])

    def test_growth_requires_both_median_change_and_positive_slope(self):
        samples = timeline()
        samples[5]['gpu_memory'][0]['adapter']['SharedUsage'] += 4096 * MIB
        for sample in samples[-5:]:
            sample['gpu_memory'][0]['adapter']['SharedUsage'] += 128 * MIB
        result = resource_growth(samples)
        trend = result['gpu_memory']['targets'][0]['adapter']['SharedUsage']
        self.assertEqual(trend['delta'], 128 * MIB)
        self.assertLess(trend['per_cycle'], 0)
        self.assertTrue(result['passed'])

    def test_process_commitment_and_adapter_growth_do_not_mask_cpu_growth(self):
        samples = timeline()
        for i, sample in enumerate(samples):
            sample['handles'] += i * 2
            for source in ('adapter', 'process'):
                sample['gpu_memory'][0][source]['TotalCommitted'] += i * 8 * MIB
        result = resource_growth(samples, require_gpu=True)
        self.assertFalse(result['passed'])
        self.assertEqual(len(result['failures']), 3)
        for reason in ('handles', 'process TotalCommitted', 'adapter TotalCommitted'):
            self.assertIn(reason, ' '.join(result['failures']))

    def test_bad_queries_and_ambiguous_raw_rows_do_not_emit_identifiers_or_zeroes(self):
        for mutation in (
                lambda s: s.update(gpu_adapter_error='private provider error'),
                lambda s: s.update(gpu_memory_error='private provider error'),
                lambda s: s.update(pid=43),
                lambda s: s.update(gpu_memory=[]),
                lambda s: s.pop('gpu_adapter_memory'),
                lambda s: s['gpu_memory'][0].update(Name='pid_420_' + TARGET),
                lambda s: s['gpu_adapter_memory'][-1].update(Name='malformed private name'),
                lambda s: s['gpu_memory'].append(s['gpu_memory'][0]),
                lambda s: s['gpu_adapter_memory'].append(counter(TARGET, 0)),
                lambda s: s['gpu_adapter_memory'].pop(),
                lambda s: s['gpu_memory'][0].pop('TotalCommitted'),
                lambda s: s['gpu_adapter_memory'][-1].update(SharedUsage=False)):
            with self.subTest(mutation=mutation):
                state = snapshot(1)
                mutation(state)
                normalize_gpu(state, 42, {})
                self.assertIsNone(state['gpu_memory'])
                self.assertTrue(state['gpu_memory_error'])
                self.assertNotRegex(json.dumps(state).lower(), 'private|luid_|pid_|phys_')
                samples = timeline()
                samples[1] = state
                self.assertEqual(resource_growth(samples)['gpu_memory']['status'], 'inconclusive')

    def test_missing_or_changed_target_even_during_warmup_invalidates_coverage(self):
        for mutation in (lambda s: s.update(pid=43), lambda s: s.pop('gpu_memory'),
                         lambda s: s.update(gpu_memory=[]), lambda s: s.update(gpu_memory_error='private error'),
                         lambda s: s['gpu_memory'][0].update(target=1),
                         lambda s: s['gpu_memory'].append(s['gpu_memory'][0]),
                         lambda s: s['gpu_memory'].append(s['gpu_memory'][0] | dict(target=1))):
            with self.subTest(mutation=mutation):
                samples = timeline()
                mutation(samples[2])
                result = resource_growth(samples)
                self.assertFalse(result['passed'])
                self.assertEqual(result['gpu_memory']['status'], 'inconclusive')
                self.assertNotIn('private', json.dumps(result))

    def test_byte_counts_must_be_unsigned_integers_for_both_sources(self):
        for source in ('adapter', 'process'):
            for value in (None, True, 1.0, '4096', float('nan'), -1, 2**64):
                with self.subTest(source=source, value=value):
                    samples = timeline()
                    samples[12]['gpu_memory'][0][source]['SharedUsage'] = value
                    result = resource_growth(samples)
                    self.assertFalse(result['passed'])
                    self.assertEqual(result['gpu_memory']['status'], 'inconclusive')

    def test_cpu_only_replay_and_strict_release_coverage(self):
        samples = [dict(working_set=128 * MIB, handles=400, threads=30) for _ in range(26)]
        legacy = resource_growth(samples)
        self.assertTrue(legacy['passed'])
        self.assertEqual(legacy['gpu_memory']['status'], 'skipped')
        self.assertFalse(resource_growth(samples, require_gpu=True)['passed'])
        for i, sample in enumerate(samples):
            sample.update(working_set=i * 8 * MIB, handles=i * 2, threads=i)
        result = resource_growth(samples, require_gpu=True)
        self.assertEqual(len(result['failures']), 4)
        self.assertEqual(set(result['measurements']), {'working_set', 'handles', 'threads'})


if __name__ == '__main__':
    unittest.main()
