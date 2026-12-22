"""Offline checks for the soak's complete receiver and resource timelines."""
import csv, math, re, statistics


CHURN_WARMUP = .5
# The short matrix runs at 60 FPS. Apply its three-frame freeze limit to
# decoded audio delivery, including the first and last steady intervals.
CHURN_AUDIO_GAP_MS = 50


def percentile(values, percent):
    values = sorted(values)
    return values[(len(values) - 1) * percent // 100] if values else None


def measurement_rows(path, fields):
    if not path.is_file():
        raise ValueError(f'{path.name} is missing; receiver did not emit time-series measurements')
    with path.open(newline='') as stream:
        reader = csv.DictReader(stream)
        missing = sorted(set(fields) - set(reader.fieldnames or []))
        if missing:
            raise ValueError(f'{path.name} missing time-series fields: {", ".join(missing)}; rebuild the receiver')
        if len(set(reader.fieldnames)) != len(reader.fieldnames):
            raise ValueError(f'{path.name} has duplicate time-series fields')
        for row in reader:
            yield {key: float(value) for key, value in row.items()}


def fresh_gap_ms(rows, observed_end_ms=None):
    """Longest wait for a new timestamped picture, including a frozen tail."""
    previous, sequence, longest = rows[0]['arrival_ms'], 0, 0
    for row in rows:
        longest = max(longest, row['arrival_ms'] - previous)
        # A missing barcode must not make the preceding picture fresh again.
        if row['render_frame'] > sequence and row['picture_age_ms'] >= 0:
            previous, sequence = row['arrival_ms'], row['render_frame']
    if observed_end_ms is not None:
        # Audio and video arrival_ms share the receiver's monotonic clock.
        # Continued audio also exposes a video stream that simply stops.
        longest = max(longest, observed_end_ms - previous)
    return longest


def video_windows(path, fps, warmup=3, *, observed_end_ms=None):
    windows = []
    bucket, start, previous, last_picture = [], None, None, 0

    def finish(rows, end_ms=None):
        ages = [r['picture_age_ms'] for r in rows if r['picture_age_ms'] >= 0]
        elapsed = (rows[-1]['arrival_ms'] - rows[0]['arrival_ms']) / 1000
        windows.append(dict(elapsed_seconds=(rows[0]['arrival_ms'] - start) / 1000,
                            seconds=elapsed, frames=len(rows),
                            decoder_mean_ms=statistics.mean(r['decode_ms'] for r in rows),
                            fresh_fps=sum(r['fresh'] for r in rows[1:]) / elapsed if elapsed else 0,
                            picture_age_p50_ms=percentile(ages, 50),
                            picture_age_p99_ms=percentile(ages, 99),
                            picture_coverage=len(ages) / len(rows),
                            arrival_stutters=sum(r['interval_ms'] > 2000 / fps for r in rows),
                            idr_frames=sum(r['frame_type'] == 1 for r in rows)))
        if observed_end_ms is not None:
            windows[-1]['fresh_gap_max_ms'] = fresh_gap_ms(rows, end_ms)

    for row in measurement_rows(path, ('arrival_ms', 'assembled_us', 'decode_ms', 'picture_age_ms', 'render_frame', 'frame_type')):
        if start is None:
            start = row['arrival_ms']
        row['interval_ms'] = (row['assembled_us'] - previous) / 1000 if previous is not None else 0
        previous = row['assembled_us']
        row['fresh'] = row['render_frame'] != 0 and row['render_frame'] != last_picture
        if row['render_frame'] != 0:
            last_picture = row['render_frame']
        if row['arrival_ms'] < start + warmup * 1000:
            continue
        if bucket and row['arrival_ms'] - bucket[0]['arrival_ms'] >= 10000:
            finish(bucket)
            bucket = []
        bucket.append(row)
    if bucket:
        finish(bucket, observed_end_ms)
    return windows


def churn_receiver(measured, log, fps, seconds):
    """Check the short receiver summary. churn_audio checks its decoded tone."""
    failures = []
    # Short sessions use different duration and audio thresholds. Keep the
    # full evaluator's backend and source requirements on every reconnect.
    if measured.get('comparison') != 'matched':
        failures.append('churn capture did not match the requested backend and physical display')
    if measured['client_exit'] != 0:
        failures.append(f"receiver exited with code {measured['client_exit']}")
    if re.search(r'^PICTURE_CONTENT frames_with_luma_contrast=0\s*$', log, re.M):
        failures.append('receiver found no frames with luma contrast')
    terminated = re.search(r'^TERMINATED error=(-?\d+)\s*$', log, re.M)
    if terminated and (terminated[1] != '0' or measured['client_exit'] != 0):
        failures.append(f'receiver reported stream termination (error {terminated[1]})')
    required = ('frames', 'decoded', 'decode_failures', 'audio_packets', 'audio_peak',
                'steady_seconds', 'steady_frames', 'unique_fps', 'motion_coverage', 'interval_max_ms')
    missing = [key for key in required if measured.get(key) is None or not math.isfinite(measured[key])]
    if missing:
        failures.append('missing churn measurements: ' + ', '.join(missing))
    else:
        if measured['decoded'] <= 30 or measured['decoded'] != measured['frames'] or measured['decode_failures']:
            failures.append(f"receiver decoded {measured['decoded']} of {measured['frames']} frames "
                            f"(errors={measured['decode_failures']}, need more than 30 frames and no errors)")
        if measured['audio_packets'] <= 0 or measured['audio_peak'] <= .001:
            failures.append('no audible audio (need decoded packets and peak above 0.001)')
        # The receiver duration starts at connection, but steady time starts
        # after warmup from the first arrival. Allow one warmup for startup.
        minimum = seconds - 2 * CHURN_WARMUP
        if measured['steady_seconds'] < minimum:
            failures.append(f"only {measured['steady_seconds']:g} s of steady video (need {minimum:g} s)")
        if measured['unique_fps'] < fps * .9 or measured['motion_coverage'] < .95:
            failures.append(f"motion strip delivered {measured['unique_fps']:g} fresh FPS at "
                            f"{measured['motion_coverage']:.1%} coverage (need {fps * .9:g} FPS and 95%)")
        if measured['interval_max_ms'] > 3000 / fps:
            failures.append(f"frame arrival gap of {measured['interval_max_ms']:g} ms exceeded three frame periods")
    return dict(measured, passed=not failures, failures=failures,
                not_applicable=['audio_tone_blocks', 'audio_continuous'])


def churn_video_failures(windows, measured, fps):
    """A three-second churn case fits in one post-warmup window."""
    if len(windows) != 1 or windows[0]['frames'] != measured.get('steady_frames'):
        return ['churn video timeline does not cover all steady frames reported by the receiver']
    window = windows[0]
    required = ('fresh_fps', 'picture_coverage', 'fresh_gap_max_ms')
    if any(window.get(key) is None or not math.isfinite(window[key]) for key in required):
        return ['missing churn video window measurements']
    failures = []
    if window['fresh_gap_max_ms'] > 3000 / fps:
        failures.append(f"no fresh picture for {window['fresh_gap_max_ms']:.1f} ms (over three frame periods)")
    if window['fresh_fps'] < fps * .9 or window['picture_coverage'] < .95:
        failures.append(f"churn video window delivered {window['fresh_fps']:.1f} fresh FPS with "
                        f"{window['picture_coverage']:.1%} picture coverage (need {fps * .9:g} FPS and 95%)")
    return failures


def churn_audio(path, measured, log, seconds, video_path):
    """Return one short audio window, the receiver stop time and any failures."""
    number = r'(\d+(?:\.\d+)?)'
    clocks = re.findall(rf'^RECEIVER_CLOCK start_ms={number} end_ms={number}\r?$', log, re.M)
    if len(clocks) != 1:
        return [], None, ['missing or ambiguous churn receiver clock']
    start, end = map(float, clocks[0])
    if not math.isfinite(end) or end - start < seconds * 1000:
        return [], None, ['invalid or truncated churn receiver clock']

    # This direct-submit receiver negotiates 5 ms stereo at 48 kHz. A CSV
    # sample count is per channel, AUDIO_SIGNAL counts interleaved samples.
    formats = re.findall(r'^AUDIO channels=(\d+) samples=(\d+)\r?$', log, re.M)
    signals = re.findall(rf'^AUDIO_SIGNAL samples=(\d+) peak={number} rms={number}\r?$', log, re.M)
    if formats != [('2', '240')] or len(signals) != 1:
        return [], end, ['missing churn audio signal summary or unexpected stereo Opus framing']
    total, peak, rms = signals[0]
    peak, rms = float(peak), float(rms)
    if not (0 <= rms <= peak and math.isfinite(peak)):
        return [], end, ['invalid churn audio signal summary']

    fields = ('arrival_ms', 'samples', 'min_rms', 'max_rms', 'min_channel_rms', 'max_channel_rms')
    try:
        first_video = next(measurement_rows(video_path, ('arrival_ms',)))['arrival_ms']
        rows = list(measurement_rows(path, fields))
    except (OSError, StopIteration, TypeError, ValueError, csv.Error):
        return [], end, ['missing or malformed churn audio or video timeline (need per-channel RMS)']
    # Moonlight drops 500 ms of audio to resync at startup. Anchor the
    # window to the video's warmup, never to the first audio that survived.
    steady_start = first_video + CHURN_WARMUP * 1000
    if not (0 <= first_video and start <= steady_start <= start + 2 * CHURN_WARMUP * 1000 and steady_start < end):
        return [], end, ['invalid churn video start on the receiver clock']
    if not rows or any(not all(math.isfinite(r[k]) for k in fields) or r['samples'] != 240
                       or not 0 <= r['min_channel_rms'] <= r['max_channel_rms'] for r in rows):
        return [], end, ['missing or invalid churn audio packets or per-channel RMS']
    if rows[0]['arrival_ms'] < 0 or any(b['arrival_ms'] <= a['arrival_ms'] for a, b in zip(rows, rows[1:])):
        return [], end, ['churn audio timestamps did not increase']

    failures = []
    samples = len(rows) * 240
    if len(rows) != measured.get('audio_packets') or total != str(samples * 2):
        failures.append('churn audio timeline does not match the receiver packet and sample counts')
    # Allow exactly 10 ms of decoded Opus priming once. Packets drained
    # during LiStopConnection count above but cannot cover a frozen tail.
    checked = [r for r in rows[2:] if steady_start <= r['arrival_ms'] <= end]
    low = min((r['min_channel_rms'] for r in checked), default=None)
    high = max((r['max_channel_rms'] for r in checked), default=None)
    if not checked or low <= .001 or low < high * .5:
        failures.append('churn audio tone was silent or interrupted on at least one channel')
    # AUDIO_SIGNAL rounds to six decimals, the CSV to nine.
    elif rms == 0 or high > peak + .000001:
        failures.append('churn audio levels do not match the receiver signal summary')

    times = [steady_start, *(r['arrival_ms'] for r in checked), end]
    gap = max(b - a for a, b in zip(times, times[1:]))
    if gap > CHURN_AUDIO_GAP_MS:
        failures.append(f'churn audio delivery gap of {gap:.1f} ms exceeded {CHURN_AUDIO_GAP_MS} ms')
    # Each packet adds 5 ms of samples. The range of clock offsets covers
    # every subinterval, catching slow losses even if a burst catches up.
    offsets = [0] + [t - steady_start - i * 5 for i, t in enumerate(times[1:])]
    drift = max(offsets) - min(offsets)
    if drift > CHURN_AUDIO_GAP_MS:
        failures.append(f'churn audio sample clock diverged by {drift:.1f} ms (limit {CHURN_AUDIO_GAP_MS} ms)')
    window = dict(elapsed_seconds=(steady_start - start) / 1000, seconds=(end - steady_start) / 1000,
                  packets=len(rows), decoded_samples=samples, checked_samples=len(checked) * 240,
                  arrival_gap_max_ms=gap, start_gap_ms=times[1] - steady_start, end_gap_ms=end - times[-2],
                  sample_clock_error_max_ms=drift, min_channel_rms=low, max_channel_rms=high,
                  continuous=not failures)
    return [window], end, failures


def audio_windows(path):
    return audio_timeline(path)[0]


def audio_timeline(path):
    """Audio windows and the last observed packet on the receiver clock, in ms."""
    windows, bucket = [], []
    start = None
    previous = None

    def finish(rows):
        checked = [r for r in rows if r['min_rms'] >= 0]
        low = min((r['min_rms'] for r in checked), default=None)
        high = max((r['max_rms'] for r in checked), default=None)
        windows.append(dict(elapsed_seconds=(rows[0]['arrival_ms'] - start) / 1000,
                            packets=len(rows), decoded_samples=sum(r['samples'] for r in rows),
                            arrival_gap_max_ms=max(r['gap'] for r in rows),
                            min_rms=low, max_rms=high,
                            continuous=bool(checked) and low >= high * .5 and high > .001))

    for row in measurement_rows(path, ('arrival_ms', 'samples', 'min_rms', 'max_rms')):
        if start is None:
            start = row['arrival_ms']
        row['gap'] = row['arrival_ms'] - previous if previous is not None else 0
        previous = row['arrival_ms']
        if bucket and row['arrival_ms'] - bucket[0]['arrival_ms'] >= 10000:
            finish(bucket)
            bucket = []
        bucket.append(row)
    if bucket:
        finish(bucket)
    return windows, previous


RESOURCE_WARMUP = 5
# Apply the working-set budget to retained GPU memory too. This is a
# release threshold, not an estimate of adapter-wide background noise.
MEMORY_GROWTH_BYTES = 64 * 1024 * 1024
GPU_FIELDS = ('DedicatedUsage', 'SharedUsage', 'TotalCommitted')
GPU_INSTANCE = re.compile(r'luid_0x([0-9a-f]{1,8})_0x([0-9a-f]{1,8})_phys_([0-9]{1,10})', re.I)


def _gpu_bytes(row):
    if not isinstance(row, dict) or any(type(row.get(k)) is not int or not 0 <= row[k] < 2**64 for k in GPU_FIELDS):
        raise ValueError('missing or invalid GPU byte counter')
    return {k: row[k] for k in GPU_FIELDS}


def _gpu_instances(rows, prefix=''):
    if not isinstance(rows, list) or not rows:
        raise ValueError('missing GPU counter rows')
    found = {}
    for row in rows:
        name = row.get('Name') if isinstance(row, dict) else None
        if not isinstance(name, str) or not name.lower().startswith(prefix):
            raise ValueError('invalid GPU counter owner')
        match = GPU_INSTANCE.fullmatch(name[len(prefix):])
        if not match:
            raise ValueError('invalid GPU adapter instance')
        key = (int(match[1], 16), int(match[2], 16), int(match[3]))
        if key in found:
            raise ValueError('duplicate GPU counter instance')
        found[key] = _gpu_bytes(row)
    return found


def normalize_gpu(state, pid, gpu_indices):
    """Pair settled CIM rows in memory. Persist only run-local target numbers."""
    process_rows = state.pop('gpu_memory', None)
    adapter_rows = state.pop('gpu_adapter_memory', None)
    adapter_error = state.pop('gpu_adapter_error', None)
    try:
        if type(state.get('pid')) is not int or state['pid'] != pid:
            raise ValueError('GPU counters sampled a different host')
        if state.get('gpu_memory_error') is not None:
            raise ValueError('GPU process counter query failed')
        if adapter_error is not None:
            raise ValueError('GPU adapter counter query failed')
        process = _gpu_instances(process_rows, f'pid_{pid}_')
        adapters = _gpu_instances(adapter_rows)
        if not process.keys() <= adapters.keys():
            raise ValueError('GPU process counter has no matching adapter')
        pairs = [dict(target=gpu_indices.setdefault(key, len(gpu_indices)),
                      process=process[key], adapter=adapters[key]) for key in sorted(process)]
        state.update(gpu_memory=pairs, gpu_memory_error=None)
    except ValueError as error:
        state.update(gpu_memory=None, gpu_memory_error=str(error))
    return state


def _trend(values, limit):
    first, last = statistics.median(values[:5]), statistics.median(values[-5:])
    xmean = (len(values) - 1) / 2
    slope = (sum((i - xmean) * (value - values[0]) for i, value in enumerate(values))
             / sum((i - xmean) ** 2 for i in range(len(values))))
    return dict(first_median=first, last_median=last, delta=last - first, per_cycle=slope, allowed_growth=limit)


def _grows(trend):
    return trend['delta'] > trend['allowed_growth'] and trend['per_cycle'] > 0


def _gpu_growth(samples):
    # Validate coverage even during warmup. A disappearing target or a
    # missing sample must never lower a median or count as a zero reading.
    series, expected_targets = {}, None
    for index, sample in enumerate(samples, 1):
        pid, rows = sample.get('pid'), sample.get('gpu_memory')
        if type(pid) is not int or pid <= 0 or pid != samples[0].get('pid'):
            raise ValueError(f'missing or changed GPU host at settled sample {index}')
        if (sample.get('gpu_memory_error') is not None or sample.get('gpu_adapter_error') is not None
                or not isinstance(rows, list) or not rows):
            raise ValueError(f'missing or invalid paired GPU counters at settled sample {index}')
        targets = set()
        for row in rows:
            target = row.get('target') if isinstance(row, dict) else None
            if type(target) is not int or target < 0 or target in targets:
                raise ValueError(f'invalid or duplicate GPU target at settled sample {index}')
            targets.add(target)
            series.setdefault(target, []).append(dict(process=_gpu_bytes(row.get('process')),
                                                       adapter=_gpu_bytes(row.get('adapter'))))
        if expected_targets is None:
            expected_targets = targets
        elif targets != expected_targets:
            raise ValueError(f'GPU target set changed at settled sample {index}')

    failures, measurements = [], []
    for target, points in sorted(series.items()):
        summary = dict(target=target, process={}, adapter={})
        usage_growth, target_failures = [], []
        for source in ('process', 'adapter'):
            for field in GPU_FIELDS:
                values = [point[source][field] for point in points]
                trend = _trend(values[RESOURCE_WARMUP:], MEMORY_GROWTH_BYTES)
                trend.update(first=values[0], last=values[-1])
                summary[source][field] = trend
                # Windows can accumulate process usage across recreations
                # while commitment and all matching adapter counters stay flat.
                if source == 'process' and field != 'TotalCommitted':
                    if _grows(trend):
                        usage_growth.append(field)
                    trend['diagnostic_only'] = True
                elif _grows(trend):
                    caveat = ' (adapter-wide, host attribution uncertain)' if source == 'adapter' else ''
                    target_failures.append(f"GPU target {target} {source} {field} grew by {trend['delta']} bytes "
                                           f"after warmup ({trend['per_cycle']:.2f}/cycle){caveat}")
        if usage_growth and not target_failures:
            summary['uncorroborated_process_growth'] = usage_growth
        failures.extend(target_failures)
        measurements.append(summary)
    return dict(status='growth' if failures else 'within_budget', samples=len(samples),
                warmup=RESOURCE_WARMUP, units='bytes', targets=measurements), failures


def resource_growth(samples, *, require_gpu=False):
    # Compare settled sessions after the first five warm the driver caches.
    if len(samples) < RESOURCE_WARMUP + 10:
        return dict(passed=False, failures=['fewer than 15 settled resource samples'])
    limits = dict(working_set=MEMORY_GROWTH_BYTES, handles=16, threads=4)
    growth, failures = {}, []
    for key, limit in limits.items():
        trend = growth[key] = _trend([s[key] for s in samples[RESOURCE_WARMUP:]], limit)
        if _grows(trend):
            failures.append(f"{key} grows after warmup: {trend['delta']:g} ({trend['per_cycle']:.2f}/cycle)")
    # Old CPU-only fixtures have no GPU fields. Release churn requires them.
    gpu = dict(status='skipped', reason='no GPU samples supplied')
    if require_gpu or any(key.startswith('gpu_') for sample in samples for key in sample):
        try:
            gpu, gpu_failures = _gpu_growth(samples)
            failures.extend(gpu_failures)
        except ValueError as error:
            gpu = dict(status='inconclusive', reason=str(error))
            failures.append(str(error))
    return dict(passed=not failures, failures=failures, measurements=growth, gpu_memory=gpu)


def load_limit(result):
    if not result.get('load') or not result['failures']:
        return None
    cadence_failures = {'steady frame rate is outside 97-103% of the requested rate',
                        'frame delivery has excessive gaps',
                        'moving pictures were missing or repeated too often',
                        'a video window lost fresh pictures'}
    if set(result['failures']) - cadence_failures:
        return None
    receiver = result['receiver']
    fps = float(result['mode'].split('x')[2])
    period = 1000 / fps
    if (receiver['client_exit'] != 0 or receiver['steady_seconds'] < 5 or receiver['motion_coverage'] < .95
            or not period < (receiver.get('decoder_mean_ms') or 0) < float('inf')):
        return None
    windows = result['video_windows']
    if not windows or any(w['picture_coverage'] < .95 or
            (w['fresh_fps'] < fps * .9 and not period < (w.get('decoder_mean_ms') or 0) < float('inf'))
            for w in windows if w['seconds'] >= 5):
        return None
    return 'same-GPU decoder starved by the load; measure with a separate client'


def fault_outcome(samples, injected_at, client_exit, log, windows, fps):
    before = [s for s in samples if s['elapsed_seconds'] <= injected_at and s.get('sessions')]
    if not before:
        return dict(passed=False, outcome='fault did not interrupt an established stream')
    warning = re.search(r'\bcode="(?:capture_recovery|encoder_recovery|encoder_compute_recovery)"', log)
    warning = warning or re.search(r'capture restarting|encoding failed', log, re.IGNORECASE)
    # The host allows 20 seconds to recover; a complete ten-second receiver
    # window must confirm fresh pictures by 30 seconds after the fault.
    for window in windows:
        observed = window['elapsed_seconds'] + window['seconds'] - injected_at
        if (warning and injected_at <= window['elapsed_seconds'] <= injected_at + 20
                and window['seconds'] >= 5 and observed <= 30
                and window['fresh_fps'] >= fps * .9 and window['picture_coverage'] >= .95):
            return dict(passed=True, outcome='recovered', recovery_observed_seconds=observed)
    if client_exit not in (None, 0) and 'session failed' in log and re.search(r'TERMINATED error=-?[1-9]\d*', log):
        return dict(passed=True, outcome='explicit stream error')
    return dict(passed=False, outcome='no bounded recovery or explicit stream error')
