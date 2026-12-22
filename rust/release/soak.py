"""Repeatable, bounded soak against one test-owned host. See soak.ps1."""
import argparse, concurrent.futures, ctypes, hashlib, json, os, pathlib, re
import socket, subprocess, sys, time
import xml.etree.ElementTree as ET
from datetime import datetime, timezone
from types import SimpleNamespace
import requests, urllib3
from e2e_host import INSTALLED_LOG, installed_idle, prepare, receiver_environment, stage_fault_host
from e2e_result import capture_integrity, evaluate
from gpu_hang import EXIT_GPU_HANG, Guard, exit_hang_process
from soak_result import (CHURN_WARMUP, audio_timeline, churn_audio, churn_receiver, churn_video_failures,
                         fault_outcome, load_limit, measurement_rows, normalize_gpu, resource_growth, video_windows)

ROOT = pathlib.Path(__file__).resolve().parent
PORT = 48723
GPU_LOAD_FPS = 60
RECONNECT_LIMIT_MS = 2000
urllib3.disable_warnings(urllib3.exceptions.InsecureRequestWarning)


def gpu_load_command(executable, seconds):
    return [executable, seconds + 30, 1000, GPU_LOAD_FPS, 200]


def first_motion_ms(log, video_path, spawned_ms, end_ms, exited_ms):
    """Match the first decoded motion stamp to the local receiver and CSV."""
    events = re.findall(r'^FIRST_MOTION decoded_ms=([\d.]+) wire_frame=(\d+) render_frame=(\d+)\r?$', log, re.M)
    if len(events) != 1 or end_ms is None:
        raise ValueError('missing or ambiguous first decoded motion stamp')
    decoded, wire, picture = events[0]
    decoded = float(decoded)
    # QPC is shared by the Windows receiver and this loopback driver. A stale
    # log, a different epoch or a late teardown frame must never shorten the gap.
    if not 0 <= spawned_ms <= decoded <= end_ms <= exited_ms:
        raise ValueError('first motion outside the local receiver interval')
    fields = ('wire_frame', 'render_frame', 'picture_age_ms', 'arrival_ms', 'decode_ms')
    first = next((row for row in measurement_rows(video_path, fields)
                  if row['render_frame'] > 0 and row['picture_age_ms'] >= 0), None)
    if (not first or first['wire_frame'] != int(wire) or first['render_frame'] != int(picture)
            or not spawned_ms <= first['arrival_ms'] <= decoded or not 0 <= first['picture_age_ms'] <= 3000
            or not 0 <= first['decode_ms'] <= decoded - first['arrival_ms'] + .001):
        raise ValueError('first decoded motion does not match the video timeline')
    return decoded


def hdr_skip_reason(case, display):
    if '-hdr' in case['codec'] and not display.get('hdr'):
        return 'physical capture display is SDR (HDR is not enabled)'
    return None


class GpuHang(RuntimeError):
    """The video engine hung (gpu_hang.py): the soak stops instead of running
    its remaining cases on a GPU that Windows is resetting."""


def soak_status(report):
    # tools/hw/run.py stops the whole batch only on the dedicated hang code.
    if report.get('gpu_hang'):
        return 'HANG', EXIT_GPU_HANG
    if report['passed']:
        return 'PASS', 0
    if report.get('limited'):
        return 'LIMITED', 0
    return 'FAIL', 1


def write(path, value):
    path.write_text(json.dumps(value, indent=2), encoding='utf-8')


def _safe_print(*args, **kwargs):
    """Best-effort diagnostic output that never overrides a GPU hang exit code."""
    try:
        print(*args, **kwargs)
    except OSError:
        pass


def wait_idle(host_pid=None, overlap_log=None):
    while True:
        try:
            installed_idle()
            state = snapshot(os.getpid(), processes_only=True)
            overlap = [p for p in state['processes'] if p['ProcessId'] != host_pid and p['ParentProcessId'] != host_pid
                       and ((p['Name'] == 'butterpollo.exe' and '--config-dir' in (p['CommandLine'] or '')
                             # The installed host and its display watcher (rc.23+).
                             and '--service-stop-source' not in p['CommandLine']
                             and '--display-watch' not in p['CommandLine'])
                            or re.search(r'(gpu_load|_probe)\.exe$', p['Name']))]
            if overlap:
                if overlap_log:
                    with overlap_log.open('a') as output:
                        output.write(json.dumps(dict(utc=state['utc'], processes=overlap)) + '\n')
                raise AssertionError('another isolated stream test is running')
            return
        except (AssertionError, requests.RequestException) as error:
            _safe_print(f'PAUSED: installed host is not confirmed idle: {error}', flush=True)
            time.sleep(5)


def snapshot(pid, processes_only=False, *, gpu_indices=None):
    command = ['pwsh', '-NoProfile', '-File', str(ROOT / 'soak_sample.ps1'), '-HostId', str(pid)]
    if processes_only:
        command.append('-ProcessesOnly')
    elif gpu_indices is not None:
        command.append('-GpuAdapters')
    result = subprocess.run(command,
                            capture_output=True, text=True, timeout=20, creationflags=subprocess.CREATE_NO_WINDOW)
    if result.returncode:
        raise RuntimeError(result.stderr)
    state = json.loads(result.stdout)
    if not processes_only:
        if gpu_indices is not None:
            normalize_gpu(state, pid, gpu_indices)
        xinput = ctypes.WinDLL('xinput1_4').XInputGetState
        state['xinput_slots'] = [slot for slot in range(4) if xinput(slot, ctypes.create_string_buffer(32)) == 0]
    return state


def create_job():
    # Closing this handle also stops capture helpers and receivers if the host
    # or pairing script crashes before it can clean up its own children.
    from ctypes import wintypes as w
    class Basic(ctypes.Structure):
        _fields_ = [('process_time', ctypes.c_int64), ('job_time', ctypes.c_int64), ('flags', w.DWORD),
                    ('minimum', ctypes.c_size_t), ('maximum', ctypes.c_size_t), ('active', w.DWORD),
                    ('affinity', ctypes.c_size_t), ('priority', w.DWORD), ('scheduling', w.DWORD)]
    class Extended(ctypes.Structure):
        _fields_ = [('basic', Basic), ('io', ctypes.c_uint64 * 6),
                    ('process_memory', ctypes.c_size_t), ('job_memory', ctypes.c_size_t),
                    ('peak_process', ctypes.c_size_t), ('peak_job', ctypes.c_size_t)]
    kernel = ctypes.WinDLL('kernel32', use_last_error=True)
    kernel.CreateJobObjectW.restype = w.HANDLE
    kernel.SetInformationJobObject.argtypes = [w.HANDLE, ctypes.c_int, ctypes.c_void_p, w.DWORD]
    kernel.AssignProcessToJobObject.argtypes = [w.HANDLE, w.HANDLE]
    kernel.CloseHandle.argtypes = [w.HANDLE]
    handle = kernel.CreateJobObjectW(None, None)
    if not handle:
        raise ctypes.WinError(ctypes.get_last_error())
    info = Extended(); info.basic.flags = 0x2000
    if not kernel.SetInformationJobObject(handle, 9, ctypes.byref(info), ctypes.sizeof(info)):
        kernel.CloseHandle(handle)
        raise ctypes.WinError(ctypes.get_last_error())
    return kernel, handle


def cases(mode, only=None):
    duration = 1200 if mode == 'long' else 25
    rows = []
    for index, (codec, fps, vrr) in enumerate([('hevc', 60, False), ('av1', 60, False), ('hevc', 120, True)]):
        for load in ([False, True] if index % 2 == 0 else [True, False]):
            rows.append(dict(name=f'{codec}-{fps}-' + ('load' if load else 'idle'), codec=codec,
                             mode=f'1920x1080x{fps}', seconds=duration, vrr=vrr, load=load))
    for index, (codec, size) in enumerate([('h264', '1920x1080'), ('hevc', '1920x1080'),
            ('av1', '1920x1080'), ('pyrowave', '1920x1080'), ('hevc-hdr', '1920x1080'),
            ('hevc', '1280x720'), ('pyrowave-hdr-444', '1920x1080'), ('h264', '1920x1080')]):
        rows.append(dict(name=f'switch-{index + 1}-{codec}', codec=codec, mode=size + 'x60', seconds=10))
    for index in range(52):
        rows.append(dict(name=f'churn-{index + 1:02}', codec='hevc', mode='1920x1080x60', seconds=3,
                         churn=True, resume=index % 2 == 1))
        if rows[-1]['resume']:
            rows[-1]['requires_launch'] = rows[-2]['name']
    for fault in ('wgc-helper', 'DXGI_ERROR_ACCESS_LOST', 'encoder failure', 'encoder failure.persistent'):
        rows.append(dict(name='fault-' + fault.replace(' ', '-'), codec='hevc', mode='1920x1080x60',
                         seconds=40 if fault.endswith('.persistent') else 20, fault=fault))
    if only:
        unknown = set(only) - {row['name'] for row in rows}
        if unknown:
            raise ValueError('unknown soak cases: ' + ', '.join(sorted(unknown)))
        rows = [row for row in rows if row['name'] in only]
    return rows


def session_request(client, https, endpoint, timeout, params=None):
    # Neither a request URL with stream keys nor the server's XML belongs
    # in the failure summary.
    try:
        response = client.get(https + endpoint, params=params, timeout=timeout)
    except requests.RequestException as error:
        raise RuntimeError(f'{endpoint} request failed ({type(error).__name__})') from None
    if response.status_code != 200:
        raise RuntimeError(f'{endpoint} returned HTTP {response.status_code}')
    try:
        reply = ET.fromstring(response.text)
    except ET.ParseError:
        raise RuntimeError(f'{endpoint} returned invalid XML') from None
    code = reply.get('status_code', '')
    if code != '200':
        status = code if re.fullmatch(r'[0-9]{3}', code) else 'missing or invalid'
        raise RuntimeError(f'{endpoint} failed (status {status})')
    return reply


def login_host(admin, web):
    # The debug process starts a new session even when it reuses the release
    # host's profile and URL. Get its own token before logging in.
    admin.cookies.clear()
    admin.headers.pop('X-CSRF-Token', None)
    anon = admin.get(web + '/api/csrf-token', timeout=10)
    anon.raise_for_status()
    admin.headers['X-CSRF-Token'] = anon.json()['csrf_token']
    login = admin.post(web + '/api/auth/login', json={'username': 'test', 'password': 'rust-smoke-only'}, timeout=10)
    login.raise_for_status()
    admin.headers['X-CSRF-Token'] = login.json()['csrf_token']


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--mode', choices=['short', 'long'], default='short')
    parser.add_argument('--package', required=True, type=pathlib.Path)
    parser.add_argument('--client', required=True, type=pathlib.Path)
    parser.add_argument('--gpu-load', required=True, type=pathlib.Path)
    parser.add_argument('--debug-host', type=pathlib.Path, help='debug butterpollo.exe to stage for fault cases')
    parser.add_argument('--work', required=True, type=pathlib.Path)
    # A/B runs of a few cases at their normal length, e.g. --only hevc-60-load,hevc-120-load.
    parser.add_argument('--only', type=lambda text: [name for name in text.split(',') if name])
    # A host setting for an A/B arm, e.g. --config amd_ltr_frames=0 (repeatable).
    parser.add_argument('--config', action='append', default=[])
    args = parser.parse_args()
    try:
        selected = cases(args.mode, args.only)
    except ValueError as error:
        parser.error(str(error))
    for name in ('package', 'client', 'gpu_load', 'work'):
        setattr(args, name, getattr(args, name).resolve())
    if args.debug_host is not None and not args.debug_host.is_file():
        parser.error(f'missing debug host: {args.debug_host}')
    for path in (args.package / 'butterpollo.exe', args.client, args.gpu_load,
                 args.client.parent / 'audio_probe.exe', args.client.parent / 'motion_probe.exe'):
        if not path.is_file():
            parser.error(f'missing fixture: {path}')
    args.work.mkdir(parents=True, exist_ok=True)
    run = args.work / datetime.now(timezone.utc).strftime('%Y%m%dT%H%M%S-%fZ')
    run.mkdir()
    report = dict(mode=args.mode, started_utc=datetime.now(timezone.utc).isoformat(), results=[],
                  package=str(args.package), only=args.only, config=args.config, host_sha256=hashlib.sha256((args.package / 'butterpollo.exe').read_bytes()).hexdigest(),
                  limits={'fresh_fps_minimum_fraction': .9, 'window_seconds': 10},
                  skipped=[dict(name='controllers-vhf', reason='receiver fixture has no controller sender'),
                           dict(name='secure-desktop', reason='no Windows desktop or security changes; isolated debug host injects access-lost instead')])
    write(run / 'result.json', report)
    _safe_print(f'Artifacts: {run}', flush=True)
    wait_idle(overlap_log=run / 'overlap.jsonl')
    # e2e uses 48523. Refuse a collision instead of talking to another runner.
    for port in (PORT - 5, PORT, PORT + 1, PORT + 21):
        with socket.socket() as check:
            check.bind(('127.0.0.1', port))
    fixture = SimpleNamespace(package=args.package, client=args.client, mode='1920x1080x60', codec='hevc',
                              config=['wgc_user_helper=true', 'pyrowave=true', 'lan_encryption_mode=2', *args.config])
    env, display, sink = prepare(fixture, run, PORT)
    write(run / 'display.json', display)
    report.update(audio_sink=sink, warnings=[sink['warning']] if sink['warning'] else [])
    # One baseline covers startup, pairing, host restarts and the gaps between cases.
    host_log = run / 'config/logs/butterpollo.log'
    guard = Guard(host_log)
    kernel, job = create_job()
    owned = []

    def spawn(command, path, environment=env):
        output = path.open('w', encoding='utf-8')
        process = subprocess.Popen([str(p) for p in command], env=environment, cwd=run, stdout=output,
                                   stderr=subprocess.STDOUT, creationflags=subprocess.CREATE_NO_WINDOW)
        owned.append((process, output))
        if not kernel.AssignProcessToJobObject(job, int(process._handle)):
            process.kill(); process.wait(timeout=10)
            raise ctypes.WinError(ctypes.get_last_error())
        return process

    def stop(process, must_exit=False):
        if process is not None and process.poll() is None:
            process.terminate()
            # One held in the GPU driver during a hang does not exit: the case's
            # cancel, drain and result still have to run. A host that stays would
            # share its config directory and ports with the one started next.
            try: process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                if must_exit: raise

    admin = requests.Session(); admin.verify = False; admin.trust_env = False
    client = requests.Session(); client.verify = False; client.trust_env = False
    web, https = f'https://127.0.0.1:{PORT + 1}', f'https://127.0.0.1:{PORT - 5}'
    paired = None
    resources = []
    gpu_indices = {}
    skipped_cases = 0

    def observe_hang():
        evidence = report.get('gpu_hang') or guard.check()
        log_error = getattr(guard, 'log_error', None)
        if isinstance(log_error, str) and log_error:
            report['host_log_error'] = log_error
        if evidence:
            report['gpu_hang'] = evidence
        return evidence

    def watch():
        if evidence := observe_hang():
            raise GpuHang(evidence)

    pending_error = None
    try:
        def start_host(binary, environment, name):
            watch()
            offset = host_log.stat().st_size if host_log.exists() else 0
            process = spawn([binary, '--config-dir', run / 'config', '--assets',
                            args.package / 'assets/web', '--bind', '127.0.0.1', '--no-tray'], run / name, environment)
            deadline = time.monotonic() + 90
            while not (host_log.exists() and b'encoder capability probe completed' in host_log.read_bytes()[offset:]):
                watch()
                if process.poll() is not None or time.monotonic() >= deadline:
                    raise RuntimeError('isolated host did not become ready within 90 seconds')
                time.sleep(.2)
            watch()
            login_host(admin, web)
            return process

        host = start_host(args.package / 'butterpollo.exe', env, 'host.stdout.log')
        # The driver's frame caps (Frame Rate Target, Chill) change every rate this soak measures.
        try:
            radeon = admin.get(web + '/api/radeon', timeout=30)
            write(run / 'radeon.json', radeon.json() if radeon.ok else dict(status=radeon.status_code, text=radeon.text))
        except (requests.RequestException, ValueError) as error:
            write(run / 'radeon.json', dict(error=str(error)))
        baseline = snapshot(host.pid)
        write(run / 'baseline.json', baseline)

        def probes(folder, seconds, fps):
            tone = spawn([args.client.parent / 'audio_probe.exe', seconds + 60, sink['id'], '--render-only'], folder / 'tone.log')
            motion = spawn([args.client.parent / 'motion_probe.exe', display['display_name'], seconds + 60,
                            folder / 'motion.json', fps * 2, 128], folder / 'motion.log')
            time.sleep(.4)
            if tone.poll() is not None or motion.poll() is not None:
                raise RuntimeError('audio or motion fixture failed to start')
            return tone, motion

        prime = run / 'pair'; prime.mkdir()
        tone, motion = probes(prime, 10, 60)
        client_env = receiver_environment(env, display, fixture.mode, args.client, port=PORT)
        client_env['BUTTERPOLLO_TEST_KEEP_PAIRED'] = '1'
        watch()
        pairing = spawn([sys.executable, ROOT.parent / 'tests/interop.py', prime, 'hevc', '1920', '1080', '60', '8', '20000', '4'],
                        prime / 'client.log', client_env)
        try:
            deadline = time.monotonic() + 75
            while pairing.poll() is None:
                watch()
                if time.monotonic() >= deadline:
                    raise subprocess.TimeoutExpired(pairing.args, 75)
                time.sleep(.25)
            code = pairing.returncode
            if code:
                raise RuntimeError(f"pairing exited with code {code}, see {prime / 'client.log'}")
            paired = json.loads((prime / 'pairing.json').read_text())
        finally:
            stop(pairing); stop(motion); stop(tone)
            watch()
        client.cert = (str(prime / 'client.pem'), str(prime / 'client-key.pem'))
        common = dict(appid=paired['appid'], rikey=bytes(range(16)).hex(), rikeyid='123', corever='1')

        def record(result):
            report['results'].append(result)
            try:
                write(run / result['name'] / 'result.json', result)
                write(run / 'result.json', report)
            except OSError as error:
                hang = result.get('gpu_hang') or report.get('gpu_hang')
                if not hang:
                    raise
                _safe_print(f"GPU hang: {hang}. Cannot save case report: {error}", file=sys.stderr)
            status = 'PASS ' if result['passed'] else 'LIMITED ' if result.get('limited') else 'FAIL '
            _safe_print(status + result['name'] + ': ' + (result.get('limited') or '; '.join(result['failures'])), flush=True)

        def cancel(result):
            try:
                session_request(client, https, '/cancel', timeout=10)
            except Exception as error:
                result['passed'] = False; result['failures'].append(f'cancel: {error}')

        # A resume can only consume its own launch, even in an --only subset.
        # Publish the disconnect time only after the launch clears teardown.
        disconnects = {case['requires_launch']: None for case in selected if case.get('resume')}
        settled_baseline = snapshot(host.pid)
        # The motion strip lives on the selected physical monitor. A receiver's
        # requested size (especially after a downscale) is not its source size.
        # Pin the initial capture request once, before the per-case config writes.
        config = dict(line.split('=', 1) for line in (run / 'config/sunshine.conf').read_text().splitlines() if '=' in line)
        capture = {key.strip(): value.strip() for key, value in config.items()}['capture']
        if not capture:
            raise ValueError('missing capture backend setting')
        source = dict(width=display['width'], height=display['height'], refresh_hz=display['refresh_hz'],
                      pixel='RgbaF16' if display['hdr'] else 'Bgra8')
        fault_dir = run / 'faults'
        for case in selected:
            watch()
            if case.get('resume'):
                prerequisite = case['requires_launch']
                last_disconnect = disconnects.pop(prerequisite)
                if last_disconnect is None:
                    reason = 'failed' if any(r['name'] == prerequisite for r in report['results']) else 'did not run'
                    (run / case['name']).mkdir()
                    record(dict(case, passed=False, attempted=False,
                                failures=[f'/resume not attempted because prerequisite {prerequisite} {reason}']))
                    continue
                installed_idle()
            else:
                wait_idle(host.pid, run / 'overlap.jsonl')
            if case.get('fault') and case['fault'] != 'wgc-helper' and not fault_dir.exists():
                debug_host = args.debug_host or ROOT.parents[1] / 'target/qa/debug/butterpollo.exe'
                if not debug_host.is_file():
                    report['skipped'].append(dict(name=case['name'], reason='build the debug host for isolated fault injection'))
                    write(run / 'result.json', report)
                    skipped_cases += 1
                    continue
                debug_host = stage_fault_host(args.package, debug_host, run / 'fault-host')
                stop(host, must_exit=True)
                fault_dir.mkdir()
                host = start_host(debug_host, dict(env, BUTTERPOLLO_TEST_FAULT_DIR=str(fault_dir)), 'fault-host.stdout.log')
                report['fault_host_sha256'] = hashlib.sha256(debug_host.read_bytes()).hexdigest()
            skip = hdr_skip_reason(case, display)
            if skip:
                report['skipped'].append(dict(name=case['name'], reason=skip))
                write(run / 'result.json', report)
                _safe_print(f"SKIP {case['name']}: {skip}", flush=True)
                skipped_cases += 1
                continue
            folder = run / case['name']; folder.mkdir()
            write(folder / 'installed-before.json', dict(utc=datetime.now(timezone.utc).isoformat(),
                  log_tail=INSTALLED_LOG.read_text(errors='replace').splitlines()[-5:]))
            _safe_print(f"START {case['name']} ({case['seconds']} seconds)", flush=True)
            codec = case['codec']; width, height, fps = map(int, case['mode'].split('x'))
            executable = args.client.parent / 'moonlight-pyrowave-client.exe' if codec.startswith('pyrowave') else args.client
            if not executable.is_file():
                report['skipped'].append(dict(name=case['name'], reason=f'missing {executable.name}'))
                write(run / 'result.json', report)
                skipped_cases += 1
                continue
            result = dict(case, passed=False, failures=[])
            if case.get('churn'):
                result['attempted'] = True
            receiver = tone = motion = load = None
            samples = []
            injected_at = None
            repeated_fault = False
            log_start = host_log.stat().st_size
            watch()
            try:
                response = admin.patch(web + '/api/config', json={'minimum_fps_target': str(fps)}, timeout=10)
                response.raise_for_status()
                tone, motion = probes(folder, case['seconds'], fps)
                client_env = receiver_environment(env, display, case['mode'], executable, case.get('vrr', False), PORT)
                client_env.update(BUTTERPOLLO_TEST_TIMING_CSV=str(folder / 'video.csv'),
                                  BUTTERPOLLO_TEST_AUDIO_CSV=str(folder / 'audio.csv'),
                                  BUTTERPOLLO_TEST_EXPECT_HDR_CONTROL='auto')
                if case.get('churn'):
                    client_env['BUTTERPOLLO_TEST_WARMUP_SECONDS'] = str(CHURN_WARMUP)
                    client_env['BUTTERPOLLO_TEST_CHURN_AUDIO'] = '1'
                    client_env.pop('BUTTERPOLLO_TEST_AUDIO_TONE', None)
                if case.get('churn') or case.get('load'):
                    # The evaluator keeps rate failures separate from receiver
                    # errors when the local load starves the decoding fixture.
                    client_env.pop('BUTTERPOLLO_TEST_MIN_FPS', None)
                endpoint = '/resume' if case.get('resume') else '/launch'
                launched_ms = time.perf_counter() * 1000
                watch()
                launch = session_request(client, https, endpoint, timeout=15, params={**common, 'mode': case['mode'],
                    'hdrMode': '1' if '-hdr' in codec else '0', 'clientVrrRequested': '1' if case.get('vrr') else '0'})
                if case.get('resume'):
                    result['resume_dispatch_seconds'] = (launched_ms - last_disconnect) / 1000
                url = launch.findtext('sessionUrl0')
                if not url:
                    raise RuntimeError(f'{endpoint} returned no session URL')
                if case.get('load'):
                    load = spawn(gpu_load_command(args.gpu_load, case['seconds']), folder / 'gpu-load.log')
                started = time.monotonic()
                spawned_ms = time.perf_counter() * 1000
                receiver = spawn([executable, url, codec, width, height, fps, case['seconds'],
                                  400000 if codec.startswith('pyrowave') else 20000, 4], folder / 'client.log', client_env)
                next_sample = next_idle = 0
                with concurrent.futures.ThreadPoolExecutor(max_workers=1) as sampler, (folder / 'samples.jsonl').open('w') as output:
                    pending = None
                    while receiver.poll() is None:
                        elapsed = time.monotonic() - started
                        if elapsed > case['seconds'] + 30:
                            raise TimeoutError('receiver exceeded its stream and teardown deadline')
                        if elapsed >= next_idle:
                            installed_idle(); next_idle = elapsed + 2
                        stats = admin.get(web + '/api/rtsp/sessions', timeout=3)
                        stats.raise_for_status()
                        sample = dict(elapsed_seconds=elapsed, **stats.json())
                        for stream in sample.get('sessions', []):
                            stream.get('performance', {}).pop('history', None)
                        if pending is not None and pending.done():
                            sample['resources'] = pending.result(); pending = None
                        if not case.get('churn') and elapsed >= next_sample and pending is None:
                            pending = sampler.submit(snapshot, host.pid); next_sample = elapsed + 5
                        samples.append(sample); output.write(json.dumps(sample) + '\n'); output.flush()
                        if case.get('fault') and injected_at is None and elapsed >= 7:
                            installed_idle()
                            state = snapshot(host.pid)
                            if case['fault'] == 'wgc-helper':
                                helpers = [p for p in state['processes'] if p['ParentProcessId'] == host.pid and '--wgc-worker' in (p['CommandLine'] or '')]
                                if len(helpers) != 1:
                                    raise RuntimeError(f'expected one owned WGC helper, found {len(helpers)}')
                                subprocess.run(['taskkill', '/PID', str(helpers[0]['ProcessId']), '/F'], check=True,
                                               capture_output=True, timeout=10, creationflags=subprocess.CREATE_NO_WINDOW)
                            else:
                                (fault_dir / case['fault']).touch()
                            injected_at = time.monotonic() - started
                            result['injection'] = dict(elapsed_seconds=injected_at, fault=case['fault'])
                        if case.get('fault') == 'encoder failure' and injected_at is not None and elapsed >= injected_at + 4 and not repeated_fault:
                            (fault_dir / case['fault']).touch()
                            repeated_fault = True
                        watch()
                        if host.poll() is not None:
                            raise RuntimeError('isolated host exited during the stream')
                        if tone.poll() is not None or motion.poll() is not None or (load is not None and load.poll() is not None):
                            raise RuntimeError('a source or GPU load fixture exited during the stream')
                        time.sleep(.25)
                    if pending is not None:
                        samples.append(dict(elapsed_seconds=time.monotonic() - started, resources=pending.result()))
                # A watchdog report can land after the receiver gave up on a frozen stream.
                watch()
                exited_ms = time.perf_counter() * 1000
                text = (folder / 'client.log').read_text(errors='replace')
                host_text = host_log.read_bytes()[log_start:].decode(errors='replace')
                result['host_messages'] = [line for line in host_text.splitlines() if re.search(r'\b(WARN|ERROR)\b', line)]
                if not case.get('fault'):
                    measured = evaluate(text + ('\nINTEROPERABILITY PASS\n' if receiver.returncode == 0 else ''),
                                        receiver.returncode, codec, case['mode'], case.get('vrr', False),
                                        tone_log=(folder / 'tone.log').read_text(errors='replace'),
                                        host_log=host_text, requested_capture=capture, requested_source=source)
                    if case.get('churn'):
                        measured = churn_receiver(measured, text, fps, case['seconds'])
                    result['receiver'] = measured
                    result['passed'] = measured['passed']
                    result['failures'].extend(measured['failures'])
                    if any('ERROR' in line for line in result['host_messages']):
                        result['passed'] = False; result['failures'].append('host logged an error')
                if case.get('churn'):
                    # Measure every resume from the previous receiver starting
                    # disconnect through HTTP, RTSP and the first decoded picture.
                    result['audio_windows'], disconnected, audio_failures = churn_audio(
                        folder / 'audio.csv', measured, text, case['seconds'], folder / 'video.csv')
                    result['failures'].extend(audio_failures)
                    first = first_motion_ms(text, folder / 'video.csv', spawned_ms, disconnected, exited_ms)
                    result['first_picture_seconds'] = (first - launched_ms) / 1000
                    if case.get('resume'):
                        if not last_disconnect <= launched_ms <= spawned_ms:
                            raise ValueError('out-of-order reconnect clocks')
                        result['reconnect_seconds'] = (first - last_disconnect) / 1000
                        if first - last_disconnect > RECONNECT_LIMIT_MS:
                            result['failures'].append('first motion after disconnect took longer than two seconds')
                    result['passed'] = not result['failures']
                else:
                    result['audio_windows'], _ = audio_timeline(folder / 'audio.csv')
                result['video_windows'] = video_windows(folder / 'video.csv', fps, CHURN_WARMUP if case.get('churn') else 3,
                                                       observed_end_ms=disconnected if case.get('churn') else None)
                if case.get('fault'):
                    if injected_at is None:
                        raise RuntimeError('receiver ended before fault injection')
                    result.update(fault_outcome(samples, injected_at, receiver.returncode, host_text + '\n' + text,
                                                result['video_windows'], fps))
                    if not result['passed']:
                        result['failures'].append(result['outcome'])
                    # Check all opens, including recovery after an injected fault.
                    result['capture'], capture_errors = capture_integrity(host_text, capture, source)
                    if capture_errors:
                        result['passed'] = False
                        result['failures'].extend(capture_errors)
                    if case['fault'] == 'encoder failure' and not any(w['code'] == 'encoder_compute_recovery'
                            for sample in samples for s in sample.get('sessions', []) for w in s.get('warnings', [])):
                        result['passed'] = False; result['failures'].append('repeated encoder fallback was not surfaced to the console')
                for channel in ('video', 'audio'):
                    if not result[channel + '_windows']:
                        result['passed'] = False
                        result['failures'].append(f'no decoded {channel} samples; check receiver and host logs')
                if case.get('churn'):
                    if result['video_windows'] and result['audio_windows']:
                        result['failures'].extend(churn_video_failures(result['video_windows'], result['receiver'], fps))
                        result['passed'] = not result['failures']
                elif not case.get('fault'):
                    for window in result['video_windows']:
                        if window['seconds'] >= 5 and (window['fresh_fps'] < fps * .9 or window['picture_coverage'] < .95):
                            result['passed'] = False; result['failures'].append('a video window lost fresh pictures')
                            break
            except Exception as error:
                result['passed'] = False; result['failures'].append(f'{type(error).__name__}: {error}')
            finally:
                stop(receiver); stop(load); stop(motion); stop(tone)
                if case.get('fault'):
                    (fault_dir / case['fault']).unlink(missing_ok=True)
                # Keep the application for /resume; cancel after every second
                # churn session to exercise both teardown paths on one host.
                # After a hang the host's session thread is blocked in the
                # driver: skip the teardown checks, the soak stops below.
                hung = observe_hang()
                keep_running = result['passed'] and case['name'] in disconnects
                if not hung and not keep_running:
                    cancel(result)
                try:
                    deadline = time.monotonic() + 10
                    while not hung and admin.get(web + '/api/rtsp/sessions', timeout=3).json().get('sessions'):
                        if time.monotonic() > deadline:
                            raise TimeoutError('session did not drain within 10 seconds')
                        time.sleep(.1)
                    # Do not put inventory queries between disconnect and the
                    # immediate resume; those queries can take several seconds.
                    if not hung and (not case.get('churn') or case.get('resume')):
                        state = snapshot(host.pid, gpu_indices=gpu_indices if case.get('churn') else None)
                        result['settled'] = state
                        if case.get('churn'):
                            resources.append(state)
                        old_devices = {d['DeviceID'] for d in settled_baseline['devices']}
                        extra = [d for d in state['devices'] if d['DeviceID'] not in old_devices]
                        helpers = [p for p in state['processes'] if p['ParentProcessId'] == host.pid and '--wgc-worker' in (p['CommandLine'] or '')]
                        orphaned_slots = sorted(set(state['xinput_slots']) - set(settled_baseline['xinput_slots']))
                        if extra or helpers or orphaned_slots:
                            result['passed'] = False; result['failures'].append('devices or capture helpers remained after teardown')
                            result['leftover_devices'] = extra; result['leftover_helpers'] = helpers
                            result['orphaned_slots'] = orphaned_slots
                except Exception as error:
                    result['passed'] = False; result['failures'].append(f'teardown: {error}')
                if keep_running:
                    if result['passed']:
                        disconnects[case['name']] = disconnected
                    else:
                        cancel(result)
                if evidence := observe_hang():
                    result.update(passed=False, gpu_hang=evidence)
                    if not any(evidence in failure for failure in result['failures']):
                        result['failures'].append(f'GpuHang: {evidence}')
                limitation = None if result.get('gpu_hang') else load_limit(result)
                if limitation:
                    result.update(limited=limitation, failures=[])
                record(result)
            if result.get('gpu_hang'):
                raise GpuHang(f"{case['name']}: {result['gpu_hang']}. The remaining cases did not run; reboot if "
                              'Device Manager shows the Radeon with Code 31')
        report['resource_growth'] = (resource_growth(resources, require_gpu=True) if any(case.get('churn') for case in selected)
                                     else dict(passed=True, skipped='no churn cases selected'))
        reconnects = [r['reconnect_seconds'] for r in report['results'] if 'reconnect_seconds' in r]
        expected = sum(1 for case in selected if case.get('resume'))
        report['quick_reconnect'] = dict(passed=(len(reconnects) == expected
                                                 and all(0 <= gap <= RECONNECT_LIMIT_MS / 1000 for gap in reconnects)),
                                         seconds=reconnects, expected=expected,
                                         measurement='receiver disconnect to first decoded motion on resume',
                                         first_picture_measured=bool(reconnects) and len(reconnects) == expected)
    except BaseException as error:
        report['fatal'] = f'{type(error).__name__}: {error}'
        _safe_print(report['fatal'], flush=True)
    finally:
        try:
            try:
                if paired:
                    try:
                        client.get(https + '/cancel', timeout=5)
                        admin.post(web + '/api/clients/unpair', json={'uuid': paired['uuid']}, timeout=5).raise_for_status()
                    except Exception as error:
                        report['cleanup_error'] = str(error)
                kernel.CloseHandle(job)
                for process, output in reversed(owned):
                    try:
                        # A host blocked in the driver exits once the GPU reset returns its call.
                        process.wait(timeout=120 if report.get('gpu_hang') else 10)
                    except subprocess.TimeoutExpired:
                        report.setdefault('stuck_processes', []).append(process.pid)
                    finally:
                        try:
                            output.close()
                        except OSError as error:
                            report.setdefault('cleanup_error', str(error))
            except Exception as error:
                report['cleanup_error'] = str(error)
            finally:
                # Late evidence outranks startup, receiver, HTTP and teardown failures.
                observe_hang()
            report['finished_utc'] = datetime.now(timezone.utc).isoformat()
            complete = (len(report['results']) + skipped_cases == len(selected)
                        and report.get('resource_growth', {}).get('passed', False)
                        and report.get('quick_reconnect', {}).get('passed', False)
                        and not report.get('gpu_hang') and not report.get('fatal') and not report.get('cleanup_error')
                        and not report.get('stuck_processes'))
            report['passed'] = complete and all(r['passed'] for r in report['results'])
            if complete and not report['passed'] and all(r['passed'] or r.get('limited') for r in report['results']):
                report['limited'] = next(r['limited'] for r in report['results'] if r.get('limited'))
            try:
                write(run / 'result.json', report)
            except Exception as error:
                if not report.get('gpu_hang'):
                    raise
                _safe_print(f"GPU hang: {report['gpu_hang']}. Cannot save report: {error}", file=sys.stderr)
        except BaseException as error:
            pending_error = error
    had_hang = bool(report.get('gpu_hang'))
    if observe_hang():
        if not had_hang:
            report['passed'] = False
            report.pop('limited', None)
            try:
                write(run / 'result.json', report)
            except Exception as error:
                _safe_print(f"GPU hang: {report['gpu_hang']}. Cannot save report: {error}", file=sys.stderr)
        status, code = soak_status(report)
        _safe_print(f"{status}: {run / 'result.json'}", flush=True)
        return code
    if pending_error is not None:
        raise pending_error
    status, code = soak_status(report)
    _safe_print(f"{status}: {run / 'result.json'}", flush=True)
    return code


def _cli():
    code = main()
    if code == EXIT_GPU_HANG:
        exit_hang_process(code, hard_exit=True)
    sys.exit(code)


if __name__ == '__main__':
    _cli()
