"""Acceptance checks for the independent receiver's release-test measurements."""
import json
import re
from collections import Counter


PAIRING_CHECKS = {
    'pairing after an abandoned attempt',
    're-pairing keeps one renamed entry',
}
LAUNCH_CHECKS = {
    'odd size launch accepted',
    '/launch on the Resume tile replies gamesession',
}
WORKSTATION_CHECKS = {
    'gaming permissions leave Work off',
    'first Work edit refreshes on device disable and replacement',
    'view-only Work permission requires the current revision',
    'Work revocation leaves ordinary gaming available',
}


def protocol_passed(checks, *, completed, workstations, pairing_only=False):
    """A successful prefix of a failed run is never release evidence."""
    required = set(PAIRING_CHECKS)
    if workstations:
        required.update(WORKSTATION_CHECKS)
    if pairing_only:
        required.add('paired client can read the app list')
    else:
        required.update(LAUNCH_CHECKS)
    return (completed is True and isinstance(checks, dict) and required <= checks.keys()
            and all(value is True for value in checks.values()))


def release_protocol_passed(result, version, host_sha256):
    with_work = int(version.removeprefix('v').split('.')[0]) >= 8
    # Older result files have no scope or host digest. They still have to
    # contain all pairing and launch cases, including Resume.
    if with_work and not {'pairing_only', 'host_sha256'} <= result.keys():
        return False
    if result.get('pairing_only', False) is not False or result.get('host_sha256', host_sha256) != host_sha256:
        return False
    return protocol_passed(result.get('checks'), completed=result.get('passed'), workstations=with_work)


def display_refresh(display_name):
    import ctypes
    # DEVMODEW from wingdi.h; retain the unused printer/colour fields so the
    # read-only query has the same layout as Windows' structure.
    class Mode(ctypes.Structure):
        _fields_ = [('device', ctypes.c_uint16 * 32), ('version', ctypes.c_uint16 * 2),
                    ('size', ctypes.c_uint16), ('extra', ctypes.c_uint16),
                    ('fields', ctypes.c_uint32), ('position', ctypes.c_int32 * 2),
                    ('orientation', ctypes.c_uint32), ('fixed_output', ctypes.c_uint32),
                    ('printer', ctypes.c_int16 * 5), ('form', ctypes.c_uint16 * 32),
                    ('log_pixels', ctypes.c_uint16), ('bits', ctypes.c_uint32),
                    ('width', ctypes.c_uint32), ('height', ctypes.c_uint32),
                    ('flags', ctypes.c_uint32), ('frequency', ctypes.c_uint32),
                    ('colour_and_panning', ctypes.c_uint32 * 8)]
    mode = Mode(size=ctypes.sizeof(Mode))
    query = ctypes.windll.user32.EnumDisplaySettingsW
    query.argtypes = [ctypes.c_wchar_p, ctypes.c_uint32, ctypes.POINTER(Mode)]
    query.restype = ctypes.c_int
    assert query(display_name, 0xffffffff, ctypes.byref(mode)), 'cannot read source refresh'
    return mode.frequency


def active_clients(log):
    active = Counter()
    for line in log.splitlines():
        # The log outlives the host: a stream it never closed ended with it.
        if 'Butterpollo Rust host started' in line:
            active.clear()
            continue
        event = re.search(r'CLIENT (CONNECTED|DISCONNECTED)\b.*?\bclient=(.*)', line)
        if event:
            action, client = event.groups()
            if action == 'CONNECTED':
                active[client] += 1
            elif active[client]:
                active[client] -= 1
    return sorted(client for client, count in active.items() if count)


def host_frames(receiver):
    """Frames the host sent and replaced unsent, from interop.py's last session sample."""
    for report in sorted(receiver.glob('stream-*.json')):
        sessions = [session for sample in json.loads(report.read_text()).get('samples', [])
                    for session in sample.get('sessions', [])]
        if sessions:
            return sessions[-1].get('frames_sent'), sessions[-1].get('frames_replaced')
    return None, None


def completed_motion_log(case):
    """Snapshot foreground evidence after the receiver exits, before VDD removal.

    interop.py creates moonlight-interop.log only after the receiver process
    has finished. Its subsequent /cancel removes the virtual display and can
    put another window in front while motion_probe is still running.
    """
    if not (case / 'receiver' / 'moonlight-interop.log').is_file():
        return None
    raw = (case / 'motion.log').read_bytes()
    (case / 'motion-stream.log').write_bytes(raw)
    return raw.decode(errors='replace')


def not_in_front(motion_log, stage='foreground', what='the motion strip'):
    """Why a window of motion_probe that was to be the foreground window cannot be judged, or None: Windows refused it
    the foreground, the probe saw another window in front at some time it ran, or it is too old to say. Stage
    foreground is the strip (BUTTERPOLLO_TEST_MOTION_FOREGROUND), stage repainter the window repainted in bursts in
    front of it (BUTTERPOLLO_TEST_MOTION_REPAINTER). The host paces a stream by the foreground window while that
    window animates, and holds other windows' updates for its next picture then."""
    states = re.findall(rf'^MOTION stage={stage} taken=(true|false)(?: holder=([^\r\n]*))?\r?$', motion_log, re.M)
    if states and all(taken == 'true' for taken, _ in states):
        return None
    holder = next((holder.strip() for taken, holder in states if taken == 'false' and holder.strip()), None)
    return (f'{what} was not the foreground window' + (f' ({holder} was)' if holder else '')
            + ': the host paces a stream by the window in front')


def strip_behind(motion_log):
    """not_in_front for the strip that was to be the foreground window."""
    return not_in_front(motion_log)


def claims(log):
    """(claim, presented in microseconds since the stream began, new picture, choice) per encode, from a host log
    with RUST_LOG=info,pacing=trace. choice is the host's reason: fresh, recovery_repeat (the unchanged picture
    for a keyframe request, an invalidation or a menu change) or static_repeat (the source had no new picture
    for the static period); None from hosts that did not log it."""
    found = []
    for line in log.splitlines():
        if 'pacing' not in line or ' claim' not in line:
            continue
        fields = dict(re.findall(r'(\w+)=(\S+)', line))
        if 'claim' in fields and 'presented' in fields and 'fresh' in fields:
            found.append((int(fields['claim']), int(fields['presented']), fields['fresh'] == 'true',
                          fields['choice'].strip('"') if 'choice' in fields else None))
    return found


def virtual_display_refresh_hz(stream_fps, setting='legacy'):
    """Expected virtual display refresh Hz matching framegen::display_rate."""
    fps = round(float(stream_fps))
    norm = re.sub(r'[^a-z0-9]', '', (setting or 'legacy').lower())
    if norm in ('', 'legacy', '2x', 'fixed2x'):
        return min(fps * 2, 1000)
    if norm in ('enabled', 'enable', 'true', 'yes', 'on', '1', 'smooth', 'smoother'):
        return min(fps * 4, 1000)
    if norm in ('480hz', '480', 'fixed480hz', '8x'):
        return 480
    if norm in ('vrr', '1000hz', '1000', 'fixed1000hz'):
        return 1000
    if norm in ('false', 'no', 'disable', 'disabled', 'off', '0'):
        return fps
    return min(fps * 2, 1000)


def capture_integrity(log, requested_capture=None, requested_source=None,
                      virtual_display=False, virtual_display_refresh=None, stream_fps=None):
    """Keep fallback/changed-source runs out of matched benchmark comparisons."""
    backends, sources = [], []
    for line in log.splitlines():
        fields = dict((key, value.strip('"')) for key, value in re.findall(r'(\w+)=("[^"]*"|\S+)', line))
        if 'capture backend opened' in line and 'backend' in fields:
            backends.append(fields['backend'])
        if 'stream configured' in line:
            sources.append({key: fields.get('source_' + key) for key in ('width', 'height', 'refresh_hz', 'pixel')})
    failures = []
    requested_capture = 'ddx' if requested_capture in ('dxgi', 'dda') else requested_capture
    fallback = bool(requested_capture not in (None, '', 'auto') and backends
                    and any(backend != requested_capture for backend in backends))
    if requested_capture is not None and not backends:
        failures.append('missing actual capture backend')
    if fallback:
        failures.append(f'capture fallback: requested {requested_capture}, opened {", ".join(sorted(set(backends)))}')
    expected_source = dict(requested_source) if requested_source is not None else None
    if expected_source is not None and (virtual_display or virtual_display_refresh is not None):
        base_fps = stream_fps if stream_fps is not None else expected_source.get('refresh_hz')
        if base_fps is not None:
            expected_source['refresh_hz'] = virtual_display_refresh_hz(base_fps, virtual_display_refresh or 'legacy')
    if expected_source is not None:
        if not sources or any(value is None for source in sources for value in source.values()):
            failures.append('missing actual capture source measurements')
        for key, expected in expected_source.items():
            if sources and any(source.get(key) != str(expected) for source in sources):
                failures.append(f'capture source {key} differs from requested {expected}')
    return dict(capture_backends=backends, capture_sources=sources,
                requested_capture=requested_capture, requested_source=expected_source,
                comparison='fallback' if fallback else 'unmatched' if failures else 'matched'
                if requested_capture is not None and expected_source is not None else 'unverified'), failures


CONTENT_MAX_GAP_MS = 200


def evaluate(client, rc, codec, mode, vrr=False, tone_log='', host_frames=None, recovery=0, host_log='',
             requested_capture=None, requested_source=None, claim_trace=True, content=None,
             virtual_display=False, virtual_display_refresh=None):
    """claim_trace: the host ran with pacing=trace. Without it (a diagnostic
    run's own RUST_LOG) the claim check is reported as not measured instead of
    failing as missing.

    content: the player's record of a game clip streamed instead of the motion
    strip (e2e.py --content). A game picture carries no strip or barcode, so
    unique_fps, motion_coverage and picture age cannot be measured: they are
    listed in not_applicable instead of failing as missing or passing unseen,
    and PyroWave, which requires picture age, is refused. The long-interval
    and p99 gap limits are not applicable either (frame_gap_limits): the
    clip's player adds jitter of its own, so content runs compare A/B arms and
    the gap numbers stay in the result; a gap over CONTENT_MAX_GAP_MS still
    fails as a freeze. A player that fell behind the clip fails the case."""
    def find(pattern, cast=float):
        match = re.search(pattern, client, re.MULTILINE)
        return cast(match.group(1)) if match else None

    fps = float(mode.split('x')[2])
    result = dict(
        codec=codec, mode=mode, vrr=vrr, client_exit=rc,
        frames=find(r'RESULT frames=(\d+)', int),
        decoded=find(r'decoded_frames=(\d+)', int),
        audio_packets=find(r'audio_packets=(\d+)', int),
        decode_failures=find(r'failures=(\d+)', int),
        steady_seconds=find(r'STEADY warmup_seconds=\S+ seconds=([0-9.]+)'),
        steady_frames=find(r'STEADY .*? frames=(\d+)', int),
        steady_fps=find(r'STEADY .*? fps=([0-9.]+)'),
        long_intervals=find(r'intervals_over_1_5_period=(\d+)', int),
        interval_p99_ms=find(r'ARRIVAL_INTERVAL .*?p99_ms=([0-9.]+)'),
        interval_max_ms=find(r'ARRIVAL_INTERVAL .*?max_ms=([0-9.]+)'),
        unique_fps=find(r'VISUAL .*?unique_fps=([0-9.]+)'),
        motion_coverage=find(r'VISUAL .*?coverage=([0-9.]+)'),
        audio_peak=find(r'AUDIO_SIGNAL .*?peak=([0-9.]+)'),
        audio_tone_blocks=find(r'AUDIO_TONE blocks=(\d+)', int),
        audio_continuous=find(r'AUDIO_TONE .*?continuous=(\d+)', int),
        host_mean_ms=find(r'STEADY_HOST .*?mean_ms=([0-9.]+)'),
        host_p99_ms=find(r'STEADY_HOST .*?p99_ms=([0-9.]+)'),
        decoder_mean_ms=find(r'PERFORMANCE .*?decoder_mean_ms=([0-9.]+)'),
    )
    pyrowave = codec.startswith('pyrowave')
    if pyrowave:
        result.update(
            record_frames=find(r'^PYROWAVE framing=records bitstream=186f0393 encrypted=1 record_frames=(\d+)', int),
            partial_frames=find(r'^PYROWAVE .*?partial_frames=(\d+)', int),
            hdr_frames=find(r'^PYROWAVE .*?hdr_frames=(\d+)', int),
            picture_age_samples=find(r'^PICTURE_AGE samples=(\d+)', int),
            picture_age_mean_ms=find(r'^PICTURE_AGE .*?mean_ms=([0-9.]+)'),
            picture_age_p95_ms=find(r'^PICTURE_AGE .*?p95_ms=([0-9.]+)'),
            picture_age_p99_ms=find(r'^PICTURE_AGE .*?p99_ms=([0-9.]+)'),
            picture_age_max_ms=find(r'^PICTURE_AGE .*?max_ms=([0-9.]+)'),
        )
        if host_frames is not None:
            result.update(host_frames_sent=host_frames[0], host_frames_replaced=host_frames[1])
    if recovery:
        result.update(
            recovery_requests=recovery,
            recovery_keyframes=find(r'^IDR_PROBE samples=(\d+)', int),
            recovery_decoded=find(r'^IDR_PROBE .*?decoded=(\d+)', int),
            recovery_mean_ms=find(r'^IDR_PROBE .*?mean_ms=([0-9.]+)'),
            recovery_p95_ms=find(r'^IDR_PROBE .*?p95_ms=([0-9.]+)'),
            recovery_max_ms=find(r'^IDR_PROBE .*?max_ms=([0-9.]+)'),
        )
        if claim_trace:
            encodes = claims(host_log)
            # A static repeat is the host keeping a still source alive. Counted
            # apart; a stall it fills shows in the delivery gaps. The host reads
            # its pending requests for the choice before it takes them
            # (stream.rs), so a request landing in between is logged
            # static_repeat too and is missed here.
            result.update(host_claims=len(encodes) or None,
                          host_pictures_encoded_again=sum(not new and choice != 'static_repeat'
                                                          for *_, new, choice in encodes) if encodes else None,
                          host_static_repeats=sum(choice == 'static_repeat' for *_, choice in encodes)
                          if encodes else None)
    failures = []
    not_applicable = []
    if content is not None:
        # The player's own presents add delivery jitter the strip has not: 30 s HEVC arms
        # alternating with the strip had 18-22 long intervals and p99 25.0-25.4 ms against the
        # strip's 0 and 18.1-20.9 ms. The gaps are reported for A/B comparisons, not judged.
        not_applicable = ['unique_fps', 'motion_coverage', 'picture_age', 'frame_gap_limits']
        for key in ('unique_fps', 'motion_coverage'):
            result.pop(key)
        result['content'] = content
        if pyrowave or recovery:
            failures.append('a game clip cannot measure PyroWave picture age or keyframe requests; use the motion strip')
        if not content.get('passed'):
            failures.append(f"the clip's player did not keep up: {content.get('error') or content}")
    missing = [key for key, value in result.items() if value is None]
    if recovery and not claim_trace:
        result.update(host_claims=None, host_pictures_encoded_again=None, host_static_repeats=None)
    # Older conventional-codec fixtures lack picture age; report it without
    # changing their acceptance rules. PyroWave still requires it above.
    result.update({f'picture_age_{key}': find(r'^PICTURE_AGE .*?' + key + r'=([0-9.]+)', cast)
                   for key, cast in [('samples', int), ('mean_ms', float), ('p95_ms', float),
                                     ('p99_ms', float), ('max_ms', float)]})
    integrity, integrity_failures = capture_integrity(
        host_log, requested_capture, requested_source,
        virtual_display=virtual_display, virtual_display_refresh=virtual_display_refresh, stream_fps=fps)
    result.update(integrity, virtual_display=virtual_display)
    failures.extend(integrity_failures)
    if recovery:
        # Reported for comparison between releases, not judged here. With the
        # strip at the stream rate the fixture alone repeats and skips 5-28
        # pictures in 12 s without any request (rc.28 and the fix, host
        # 2026-10-09), so the receiver cannot tell the host's doing apart.
        result.update(picture_age_p95_ms=find(r'^PICTURE_AGE .*?p95_ms=([0-9.]+)'),
                      picture_age_p99_ms=find(r'^PICTURE_AGE .*?p99_ms=([0-9.]+)'),
                      pictures_sent_again=find(r'^VISUAL .*?repeats=(\d+)', int),
                      pictures_skipped=find(r'^VISUAL .*?skipped_render_frames=(\d+)', int))
    if missing:
        failures.append('missing measurements: ' + ', '.join(missing))
    if rc != 0 or 'INTEROPERABILITY PASS' not in client:
        failures.append('receiver interoperability failed')
    if not missing:
        if result['frames'] < 30 or result['decoded'] != result['frames'] or result['decode_failures']:
            failures.append('video was not fully decoded')
        if result['steady_seconds'] < 5 or not fps * .97 <= result['steady_fps'] <= fps * 1.03:
            failures.append('steady frame rate is outside 97-103% of the requested rate')
        # A requested keyframe is several frames' worth of data and encode
        # time; one late frame per request is the keyframe's own cost.
        if content is None and (result['long_intervals'] > result['steady_frames'] * .01 + recovery
                or (not recovery and result['interval_p99_ms'] > 1500 / fps)
                or result['interval_max_ms'] > 3000 / fps):
            failures.append('frame delivery has excessive gaps')
        # The player's jitter stayed under 30 ms (max 29.7 ms at 60 FPS); a frozen stream does not.
        if content is not None and result['interval_max_ms'] > CONTENT_MAX_GAP_MS:
            failures.append(f'frame delivery froze: a gap over {CONTENT_MAX_GAP_MS} ms')
        if content is None and (result['motion_coverage'] < .95 or result['unique_fps'] < fps * .9):
            failures.append('moving pictures were missing or repeated too often')
        if (not result['audio_packets'] or not result['audio_tone_blocks']
                or result['audio_peak'] <= .01 or result['audio_continuous'] != 1):
            failures.append('the captured audio tone was silent or interrupted')
        if pyrowave:
            if (result['record_frames'] != result['frames'] or result['partial_frames']
                    or result['hdr_frames'] != (result['frames'] if '-hdr' in codec else 0)):
                failures.append('PyroWave records were incomplete or the HDR mode was wrong')
            if (result['picture_age_samples'] < result['steady_frames'] * .95
                    or not 0 <= result['picture_age_mean_ms'] <= result['picture_age_max_ms'] <= 3000
                    or not 0 <= result['picture_age_p95_ms'] <= result['picture_age_p99_ms'] <= result['picture_age_max_ms']):
                failures.append('PyroWave picture age was missing or invalid')
            # A replaced frame was still unsent when a newer one arrived.
            if host_frames is not None and result['host_frames_replaced'] > result['host_frames_sent'] * .01:
                failures.append('the host replaced more than 1% of PyroWave frames before sending them')
    if recovery and not missing:
        if result['recovery_keyframes'] != recovery or result['recovery_decoded'] != recovery:
            failures.append('a keyframe request got no decoded keyframe')
        # The motion strip moves every frame at the stream rate, so a request
        # rides the next new frame. rc.28 encoded the unchanged picture again
        # at once and let it take that frame's slot (10 of 16 requests); the
        # host's own claim trace shows it, the receiver's picture count does not.
        # Static repeats are left out: rc.4's check under 25-100 % CPU had one
        # or two after the source sent nothing for 50 ms (see above for the
        # request that can land between the host's choice and its trace).
        if result['host_pictures_encoded_again']:
            failures.append('the host encoded an unchanged picture again for a keyframe request')
        if result['recovery_p95_ms'] > 3000 / fps:
            failures.append('requested keyframes took longer than three frame periods')
    # Older fixtures cannot distinguish a starving tone source from host loss.
    underruns = (len(re.findall(r'^AUDIO_RENDER_UNDERRUN\b', tone_log, re.MULTILINE))
                 if re.search(r'^AUDIO_RENDER\b', tone_log, re.MULTILINE) else None)
    if result['audio_continuous'] == 0 and underruns:
        failures.append(f'test tone source also ran dry {underruns} time(s); CPU contention can interrupt the fixture')
    if not_applicable:
        result['not_applicable'] = not_applicable
    result.update(audio_source_underruns=underruns, passed=not failures, failures=failures)
    return result
