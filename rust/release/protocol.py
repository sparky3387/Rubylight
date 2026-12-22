"""Protocol checks against a packaged host, isolated profile on port 48523.

1. A pairing abandoned after serverchallengeresp (what Moonlight does after a
   wrong PIN) does not block the next pairing from the same unique ID.
2. Pairing the same certificate again keeps one device entry and renames it.
3. An odd launch size (1279x719) is accepted.
4. /launch on the Resume tile answers <gamesession>, not <resume>.

5. With --workstations, pairing a device for games gives it no Work permissions.
   Turning the device off and back on invalidates the old edit even if the
   journal has never been written. A fresh view-only grant can be revoked.

usage: protocol.py --package DIR --work DIR [--workstations] [--pairing-only]
Writes WORK/protocol/result.json. The display-independent pairing check writes
WORK/pairing-only/result.json and can never stand in for launch verification.
"""
import argparse, concurrent.futures, hashlib, json, os, pathlib, shutil, subprocess, sys, time
import xml.etree.ElementTree as ET
from datetime import datetime, timedelta, timezone
import requests, urllib3
from cryptography import x509
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import padding, rsa
from cryptography.hazmat.primitives.ciphers import Cipher, algorithms, modes
from cryptography.x509.oid import NameOID
from e2e_result import protocol_passed
urllib3.disable_warnings(urllib3.exceptions.InsecureRequestWarning)

def check_workstations(console, web, device, checks):
    """Only the disposable device and profile created by this probe."""
    url = web + '/api/workstations'

    def status():
        response = console.get(url, timeout=20)
        response.raise_for_status()
        assert response.headers.get('Cache-Control') == 'no-store', 'Work setup response may be cached'
        return response.json()

    def row(access):
        [current] = access['devices']
        assert current['name'] == device['name'], 'Work device does not match the paired fixture'
        return current

    def enable(value):
        console.post(web + '/api/clients/update', json={'uuid': device['uuid'], 'enabled': value},
                     timeout=10).raise_for_status()

    first = status()
    initial = first['access']
    original = row(initial)
    denied = original['grant']
    checks['gaming permissions leave Work off'] = (
        first['enabled'] is False and first['background_mode'] == 'workstation'
        and original['enabled'] is True and bool(denied) and all(v is False for v in denied.values()))
    view = dict(denied, view=True, require_approval=True)
    request = dict(op='grant', expected_revision=initial['revision'], id=original['id'], grant=view)
    enable(False)
    disabled = console.post(url, json=request, timeout=10)
    enable(True)
    replaced = console.post(url, json=request, timeout=10)
    current = status()['access']
    fresh = row(current)
    checks['first Work edit refreshes on device disable and replacement'] = (
        disabled.status_code == replaced.status_code == 409 and fresh['id'] != original['id']
        and fresh['enabled'] is True and fresh['grant'] == denied and current['activity'] == initial['activity'])
    request.update(expected_revision=current['revision'], id=fresh['id'])
    saved = console.post(url, json=request, timeout=10)
    saved.raise_for_status()
    stale = console.post(url, json=request, timeout=10)
    active = status()['access']
    checks['view-only Work permission requires the current revision'] = (
        row(saved.json())['grant'] == row(active)['grant'] == view
        and active['revision'] == current['revision'] + 1 and stale.status_code == 409
        and [entry['kind'] for entry in active['activity']] == ['access_saved'])
    revoke = dict(op='revoke_all', expected_revision=active['revision'])
    console.post(url, json=revoke, timeout=10).raise_for_status()
    cleared = status()['access']
    checks['Work revocation leaves ordinary gaming available'] = (
        row(cleared)['grant'] == denied and row(cleared)['enabled'] is True
        and cleared['revision'] == active['revision'] + 1
        and [entry['kind'] for entry in cleared['activity']] == ['revoked_all', 'access_saved'])


parser = argparse.ArgumentParser()
parser.add_argument('--workstations', action='store_true', help='also check Workstation setup and grant lifetime')
parser.add_argument('--pairing-only', action='store_true', help='check pairing and the app list without a display or launch')
parser.add_argument('--package', required=True, type=pathlib.Path)
parser.add_argument('--work', required=True, type=pathlib.Path)
args = parser.parse_args()
build = args.package

from e2e_host import installed_idle
installed_idle()
plain = requests.Session(); plain.trust_env = False

case = args.work / ('pairing-only' if args.pairing_only else 'protocol')
if case.exists():
    shutil.rmtree(case)
profile = case / 'config'; (profile / 'logs').mkdir(parents=True)
env = os.environ.copy(); env.update(PATH=str(build) + ';' + env['PATH'], RUST_LOG='info', NO_PROXY='*')
output = []
if not args.pairing_only:
    diag = json.loads(subprocess.check_output([str(build / 'butterpollo.exe'), '--diagnostics'], env=env, text=True))
    monitor = next(m for m in diag['monitors'] if m['primary'])
    output.append(f"output_name = {monitor['device_id']}")
(profile / 'sunshine.conf').write_text('\n'.join([
    'port = 48523', 'encoder = amf', 'capture = wgc', *output,
    'virtual_display_mode = disabled', 'dd_configuration_option = disabled', 'dd_resolution_option = disabled',
    'dd_refresh_rate_option = disabled', 'dd_hdr_option = disabled', 'dd_always_restore_from_golden = false',
    'frame_limiter_enable = false', 'stream_audio = false', 'upnp = false', 'enable_discovery = false',
    'vulkan_hdr_layer = false', 'system_tray = false', 'updates = off', 'pyrowave = false', '']))
(profile / 'apps.json').write_text(json.dumps({'apps': [{'name': 'Desktop', 'cmd': '', 'virtual-display': False}]}))
# The test fixture's account (rust/tests/interop.py), in the previous host's format.
salt = os.urandom(8).hex()
(profile / 'sunshine_state.json').write_text(json.dumps({'username': 'test', 'salt': salt, 'password': hashlib.sha256(('rust-smoke-only' + salt).encode()).digest()[::-1].hex().upper()}))

log_file = (case / 'host.stdout.log').open('w')
host = subprocess.Popen([str(build / 'butterpollo.exe'), '--config-dir', str(profile), '--assets', str(build / 'assets' / 'web'), '--bind', '127.0.0.1', '--no-tray'],
                        stdout=log_file, stderr=subprocess.STDOUT, env=env, cwd=case, creationflags=subprocess.CREATE_NO_WINDOW)
http, https, web = 'http://127.0.0.1:48523', 'https://127.0.0.1:48518', 'https://127.0.0.1:48524'
checks = {}
completed = False
try:
    log = profile / 'logs' / 'butterpollo.log'
    deadline = time.monotonic() + 60
    ready = 'Butterpollo Rust host started' if args.pairing_only else 'encoder capability probe completed'
    while not (log.exists() and ready in log.read_text(errors='replace')):
        assert host.poll() is None and time.monotonic() < deadline, 'host not ready'
        time.sleep(.2)
    session = requests.Session(); session.verify = False; session.trust_env = False
    anon = session.get(web + '/api/csrf-token', timeout=10); anon.raise_for_status()
    session.headers['X-CSRF-Token'] = anon.json()['csrf_token']
    login = session.post(web + '/api/auth/login', json={'username': 'test', 'password': 'rust-smoke-only'}, timeout=10)
    login.raise_for_status(); session.headers['X-CSRF-Token'] = login.json()['csrf_token']

    key = rsa.generate_private_key(public_exponent=65537, key_size=2048)
    name = x509.Name([x509.NameAttribute(NameOID.COMMON_NAME, 'Protocol probe')])
    now = datetime.now(timezone.utc)
    cert = (x509.CertificateBuilder().subject_name(name).issuer_name(name).public_key(key.public_key())
            .serial_number(x509.random_serial_number()).not_valid_before(now - timedelta(days=1))
            .not_valid_after(now + timedelta(days=30)).sign(key, hashes.SHA256()))
    cert_pem = cert.public_bytes(serialization.Encoding.PEM)
    (case / 'client.pem').write_bytes(cert_pem)
    (case / 'client-key.pem').write_bytes(key.private_bytes(serialization.Encoding.PEM, serialization.PrivateFormat.PKCS8, serialization.NoEncryption()))
    uid = '0123456789ABCDEF'  # Moonlight's fixed unique ID

    def pair(device, abandon=False):
        salt = os.urandom(16); pin = '%04d' % (int.from_bytes(os.urandom(2), 'big') % 10000)
        aes = hashlib.sha256(salt + pin.encode()).digest()[:16]
        def ecb(data, encrypt=True):
            c = Cipher(algorithms.AES(aes), modes.ECB()); op = c.encryptor() if encrypt else c.decryptor(); return op.update(data) + op.finalize()
        def step(params):
            r = plain.get(http + '/pair', params={'uniqueid': uid, **params}, timeout=20)
            root = ET.fromstring(r.text)
            assert root.attrib.get('status_code') == '200' and root.findtext('paired') == '1', 'host declined fixture pairing'
            return root
        with concurrent.futures.ThreadPoolExecutor() as ex:
            future = ex.submit(step, {'phrase': 'getservercert', 'salt': salt.hex(), 'clientcert': cert_pem.hex(), 'devicename': device})
            deadline = time.monotonic() + 10
            while True:
                pending = session.get(web + '/api/clients/pending', timeout=3)
                pending.raise_for_status()
                matches = [p for p in pending.json()['requests'] if p['name'] == device]
                assert len(matches) <= 1, 'multiple pairing requests match the fixture'
                if matches: break
                if future.done(): future.result()
                assert time.monotonic() < deadline, 'fixture pairing request did not arrive'
                time.sleep(.1)
            session.post(web + '/api/pin', json={'pin': pin, 'name': device, 'uniqueid': matches[0]['uniqueid']}, timeout=10).raise_for_status()
            root = future.result(timeout=20)
        challenge = os.urandom(16)
        root = step({'clientchallenge': ecb(challenge).hex()}); response = ecb(bytes.fromhex(root.findtext('challengeresponse')), False)
        secret = os.urandom(16); proof = hashlib.sha256(response[32:] + cert.signature + secret).digest()
        step({'serverchallengeresp': ecb(proof).hex()})
        if not abandon:
            step({'clientpairingsecret': (secret + key.sign(secret, padding.PKCS1v15(), hashes.SHA256())).hex()})

    pair('Abandoned', abandon=True)
    try:
        pair('Phone')
        checks['pairing after an abandoned attempt'] = True
    except AssertionError as error:
        checks['pairing after an abandoned attempt'] = False
        print('pairing refused:', str(error)[:200])
        raise
    pair('Phone again')
    devices = [c for c in session.get(web + '/api/clients/list', timeout=10).json()['clients'] if c['name'] in ('Phone', 'Phone again', 'Abandoned')]
    checks['re-pairing keeps one renamed entry'] = [c['name'] for c in devices] == ['Phone again']
    paired = devices[0]
    session.post(web + '/api/clients/update', json={'uuid': paired['uuid'], 'perm': 0x071f1f00}, timeout=10).raise_for_status()
    if args.workstations:
        check_workstations(session, web, paired, checks)

    client = requests.Session(); client.verify = False; client.trust_env = False
    client.cert = (str(case / 'client.pem'), str(case / 'client-key.pem'))
    apps = ET.fromstring(client.get(https + '/applist', timeout=10).text)
    desktop = next(a.findtext('ID') for a in apps.findall('App') if a.findtext('AppTitle').endswith('Desktop'))
    if args.pairing_only:
        checks['paired client can read the app list'] = bool(desktop) and apps.attrib.get('status_code') == '200'
    else:
        # Windows counts connecting the host's virtual input devices as activity. Mark only
        # the launch through teardown so later stream checks retain the user's idle time.
        import user_idle
        user_idle.mark_this_process()
        common = {'rikey': bytes(range(16)).hex(), 'rikeyid': '123', 'corever': '1'}
        first = ET.fromstring(client.get(https + '/launch', params={'appid': desktop, 'mode': '1279x719x60', **common}, timeout=20).text)
        checks['odd size launch accepted'] = first.attrib.get('status_code') == '200' and first.findtext('gamesession') == '1'
        resumed = ET.fromstring(client.get(https + '/launch', params={'appid': '2147483501', **common}, timeout=20).text)
        checks['/launch on the Resume tile replies gamesession'] = resumed.find('gamesession') is not None and resumed.find('resume') is None
        client.get(https + '/cancel', timeout=10).raise_for_status()
    session.post(web + '/api/clients/unpair', json={'uuid': paired['uuid']}, timeout=10).raise_for_status()
    completed = True
finally:
    host.terminate()
    try: host.wait(timeout=10)
    except subprocess.TimeoutExpired: host.kill(); host.wait()
    log_file.close()
    passed = protocol_passed(checks, completed=completed, workstations=args.workstations, pairing_only=args.pairing_only)
    result = dict(passed=passed, checks=checks, pairing_only=args.pairing_only,
                  host_sha256=hashlib.sha256((build / 'butterpollo.exe').read_bytes()).hexdigest())
    (case / 'result.json').write_text(json.dumps(result, indent=2))
for k, v in checks.items():
    print(('PASS ' if v else 'FAIL ') + k)
sys.exit(0 if passed else 1)
