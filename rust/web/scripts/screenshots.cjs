// Console screenshots against fixture data, for design review. Never contacts a host.
//   PLAYWRIGHT_MODULE=<path to playwright> node scripts/screenshots.cjs <out-dir> [label]
// Writes <label>-<page>-<theme>-<form>.png for each page, theme and form factor.
// SHOT_PAGES=/,/devices picks pages (/design.html is the component gallery);
// SHOT_FULL=1 captures the full page on desktop too (phones always are).
// SHOT_CLICK=Select,"Select all" clicks those buttons, in order, before each shot.
// SHOT_OPEN="Per device" then opens the folds whose summary holds that text.
// SHOT_KEYS=Control+k presses those keys, in order, after the clicks; SHOT_TYPE=text then types it
// (Control+k and SHOT_TYPE=po show the quick switcher with results).
// SHOT_AUTH=signed-out shows the sign-in page, SHOT_AUTH=setup first-run setup
// (the fixture is signed in otherwise); either one shoots that page by default.
// SHOT_COOP=missing, failed, blocked or notice sets the Co-op helper folder state (/troubleshoot, /library/steam-620).
// SHOT_LOCALE=de-DE sets the browser locale; SHOT_STRESS=de|cjk injects German compound or CJK fixture strings.
// SHOT_CONFIG='{"amd_usage":"auto"}' adds saved settings to the fixture's configuration.
// SHOT_HOME sets Home's state: fresh (nothing paired), fresh-off (and pairing off), warning (paired, audio and
// wake need a look), ready, streaming, or paired-now (a device pairs a few seconds in; with SHOT_WAIT=7000).
// Each gives Skybound a last-played time and the home art as its cover. SHOT_WAIT=ms waits before each shot.
// For matched live sessions, SHOT_COVER=/path/to/local.png overrides the fixture's cover.
// SHOT_GAME, SHOT_DEVICE and SHOT_HOST set the game, streaming device and PC names.
// SHOT_STREAM shows the play and guest pages (SHOT_PAGES=/play/ or /guest/#<32 hex digits>) against a fake
// host (scripts/fake-stream.cjs lists the states); SHOT_PAD=xbox, playstation or nintendo holds that pad,
// and SHOT_HOLD=Escape holds a key for the second that opens the play dock, after the clicks.
// SHOT_SETTLE=ms waits once more right before the shot (the stats capsule's second look).
// SHOT_CLIPS sets the Clips page (SHOT_PAGES=/clips): full (saved clips, replay armed), empty, near-full (quota),
// recording, off (Instant replay turned off) or pyrowave (a PyroWave stream cannot be clipped).
// SHOT_DOCTOR=late (with SHOT_HOME=streaming) gives the live stage a Stream Doctor finding; SHOT_RELAY=on or off fills
// the away wake relay panel (SHOT_PAGES=/settings/network).
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');
const path = require('node:path');
const fs = require('node:fs');
const fakeStream = require('./fake-stream.cjs');

const out = path.resolve(process.argv[2] || 'shots');
const label = process.argv[3] || 'shot';
const cover = process.env.SHOT_COVER ? path.resolve(process.env.SHOT_COVER) : path.join(__dirname, '..', 'src', 'assets', 'home-landscape.webp');
if (process.env.SHOT_COVER && (!/\.(?:jpe?g|png|webp)$/i.test(cover) || !fs.existsSync(cover))) {
  throw new Error('SHOT_COVER must point to a local JPEG, PNG or WebP file.');
}
const auth = process.env.SHOT_AUTH || '';
if (auth && !['signed-out', 'setup'].includes(auth)) throw new Error(`SHOT_AUTH is signed-out or setup, not ${auth}`);
const pages = (process.env.SHOT_PAGES || { 'signed-out': '/login', setup: '/setup' }[auth] || '/,/devices,/settings,/help').split(',');
// SHOT_THEMES=dark picks themes; SHOT_FORMS=360,768,1440 picks viewport widths instead of desktop and phone
// (a width under 900 px is shot as a full page, like the phone).
const themes = (process.env.SHOT_THEMES || 'light,dark').split(',');
const locale = process.env.SHOT_LOCALE || '';
const stress = process.env.SHOT_STRESS || '';
if (stress && !['de', 'cjk'].includes(stress)) throw new Error(`SHOT_STRESS is de or cjk, not ${stress}`);
const forms = process.env.SHOT_FORMS
  ? Object.fromEntries(process.env.SHOT_FORMS.split(',').map(width => [width, { width: Number(width), height: Number(width) < 900 ? 844 : 900 }]))
  : { desktop: { width: 1440, height: 900 }, phone: { width: 390, height: 844 } };

const metadata = {
  version: '3.0.0-rc.3', host_name: 'Gaming PC', pc_address: '192.168.4.20', pc_addresses: ['192.168.4.20'],
  paired_devices: 2, enable_pairing: false, warnings: [],
  encoder_status: { state: 'ready', h264: true, hevc: true, av1: true, pyrowave: true },
  capture_status: { displays: [{ display_name: 'DISPLAY1', adapter: 'AMD Radeon RX 7900 XT' }], virtual_display_configured: true },
  gpus: [{ name: 'AMD Radeon RX 7900 XT', vendor: 0x1002, dedicated_memory: 20 << 30, luid: [1, 0], pnp_id: null }],
  virtual_display: { capable: true, ready: true }, audio_enabled: true, features: {},
};
const replies = {
  '/api/auth/status': {
    status: true, credentials_configured: auth !== 'setup', authenticated: !auth,
    ...(auth === 'signed-out' ? { creds_program: 'C:\\Program Files\\Rubylight\\butterpollo.exe' } : {}),
  },
  '/api/csrf-token': { csrf_token: 'fixture-token' },
  '/api/config': { sunshine_name: 'Gaming PC', enable_pairing: false, ...JSON.parse(process.env.SHOT_CONFIG || '{}') },
  '/api/metadata': metadata,
  '/api/clients/pending': { requests: [] },
  '/api/clients/list': { clients: [
    { uuid: 'phone', name: 'Pixel 9', enabled: true, connected: true, perm: 0x071f1f00 },
    { uuid: 'tv', name: 'Living room TV', enabled: true, connected: false, perm: 0x071f1f00, output_name_override: '{d1}',
      config_overrides: { max_bitrate: 40000, dd_hdr_option: 'force_off' } },
  ] },
  '/api/workstations': {
    enabled: false,
    background_mode: 'workstation',
    checks: [
      { id: 'os', state: 'pass', title: 'Windows edition', detail: 'Windows 11 Pro detected.' },
      { id: 'audio', state: 'blocked', title: 'Audio isolation', detail: 'Separate audio for each desktop could not be verified.' },
      { id: 'input', state: 'pending', title: 'Controller isolation', detail: 'Waiting for an isolated controller.' },
    ],
    access: {
      revision: 1, profile: 'balanced', activity: [],
      devices: [{ id: 'a'.repeat(64), name: 'Work laptop', enabled: true, grant: {
        view: false, control: false, wan: false, terminal: false, clipboard_read: false, clipboard_write: false,
        files_read: false, files_write: false, playback: false, microphone: false, webcam: false, printer: false,
        usb: false, tablet: false, notifications: false, require_approval: false,
      } }],
    },
  },
  '/api/clients/hdr-profiles': { profiles: [] },
  // Three displays as Windows would arrange them: a portrait monitor left of the primary, a virtual display right of it.
  '/api/display-devices': [
    { device_id: '{d1}', display_name: '\\\\.\\DISPLAY1', friendly_name: 'LG UltraGear 27GP950', hdr_supported: true, hdr_enabled: true, primary: true, x: 0, y: 0, width: 3840, height: 2160, refresh: 144, scale: 150, virtual: false },
    { device_id: '{d2}', display_name: '\\\\.\\DISPLAY2', friendly_name: 'Dell U2415', hdr_supported: false, hdr_enabled: false, primary: false, x: -1200, y: -220, width: 1200, height: 1920, refresh: 60, scale: 100, virtual: false },
    { device_id: '{d3}', display_name: '\\\\.\\DISPLAY3', friendly_name: 'Rubylight Virtual Display', hdr_supported: true, hdr_enabled: false, primary: false, x: 3840, y: 0, width: 2560, height: 1600, refresh: 120, scale: 200, virtual: true },
  ],
  '/api/apps': { apps: [
    { uuid: 'desktop', name: 'Desktop' }, { uuid: 'steam', name: 'Steam Big Picture', cmd: 'steam://open/bigpicture' },
    { uuid: 'steam-620', name: 'Skybound', 'steam-id': '620', 'synced-by': 'steam', 'config-overrides': { fec_percentage: 10 },
      'device-overrides': { tv: { 'config-overrides': { max_bitrate: 80000, hevc_mode: '2', frame_limiter_fps_limit: 60 } } } },
    { uuid: 'ashen', name: 'Ashen Crown', 'launcher-source': 'ubisoft', 'launcher-id': '13504', 'synced-by': 'launcher' },
    { uuid: 'frostline', name: 'Frostline', 'launcher-source': 'epic', 'launcher-id': 'Frostline', 'synced-by': 'launcher' },
    { uuid: 'tidebreaker', name: 'Tidebreaker', 'launcher-source': 'microsoft', 'launcher-id': 'Studio.Tidebreaker', 'synced-by': 'launcher' },
    { uuid: 'hollow', name: 'Hollow Peak', 'launcher-source': 'battlenet', 'launcher-id': 'Peak', 'synced-by': 'launcher' },
    { uuid: 'starfall', name: 'Starfall Vanguard', 'playnite-id': 'b7c1', 'synced-by': 'playnite' },
    { uuid: 'courier', name: 'Night Courier', 'launcher-source': 'gog', 'launcher-id': '1207664663', 'synced-by': 'launcher' },
    { uuid: 'jade', name: 'Jade Circuit', 'launcher-source': 'gog', 'launcher-id': '1207664664', 'synced-by': 'launcher', 'not-installed': true },
  ], 'launcher-dismissed': ['steam:546560', 'steam:617830'] },
  '/api/library/discovery': { status: true,
    sources: [['steam', 'Steam', 'available'], ['epic', 'Epic Games', 'available'], ['battlenet', 'Battle.net', 'available'],
      ['microsoft', 'Microsoft Store and Xbox', 'available'], ['ea', 'EA app', 'unavailable'], ['ubisoft', 'Ubisoft Connect', 'available'],
      ['gog', 'GOG', 'error'], ['local', 'Game folders', 'disabled'], ['rom', 'ROM folders', 'disabled']]
      .map(([source, name, state]) => ({ source, name, state, errors: state === 'error' ? ['GOG Galaxy’s game list could not be read.'] : [] })),
    games: [
      ['steam', '620', 'Skybound', true], ['steam', '546560', 'Starfall Vanguard', false], ['steam', '617830', 'Night Courier', false],
      ['steam', '1145360', 'Jade Circuit', false], ['ubisoft', '13504', 'Ashen Crown', true], ['epic', 'Frostline', 'Frostline', true],
      ['epic', 'Hollow', 'Hollow Peak', false], ['microsoft', 'Studio.Tidebreaker', 'Tidebreaker', true],
    ].map(([source, id, name, already_added]) => ({ source, id, uuid: `${source}-${id}`, name, install_dir: '', already_added,
      unavailable_reason: null, has_cover: false })) },
  '/api/playnite/status': { status: true, enabled: true, active: true, available: true, installed: true, installed_version: '1.4.0',
    packaged_version: '1.4.0', update_available: false, auto_sync: true, game_count: 42, synced_seconds_ago: 30 },
  '/api/session/status': { activeSessions: 0, appRunning: false },
  '/api/rtsp/sessions': { status: true, sessions: [] },
  '/api/logs/tail': { offset: 0, text: '', reset: false },
  '/api/updates': { releases: [], checked_at: 0, auto_update: true, update_check_interval: 0,
    install_supported: true, update_available: false, phase: 'idle' },
  '/api/auth/sessions': { sessions: [] },
  '/api/tokens': { tokens: [] },
  '/api/token/routes': { status: true, routes: [
    { path: '/api/apps', methods: ['GET', 'POST'] }, { path: '/api/session/status', methods: ['GET'] },
    { path: '/api/clients/list', methods: ['GET'] }, { path: '/api/logs/tail', methods: ['GET'] },
  ] },
  '/api/usb': { status: true, devices: [] },
  '/api/webhooks': { status: true, max: 8, error: null,
    events: ['pairing.paired', 'pairing.unpaired', 'app.started', 'app.stopped', 'session.started', 'session.ended'],
    hooks: [{ url: 'https://home.example/hooks/rubylight', events: ['app.started', 'app.stopped'],
      last: { event: 'app.started', delivery: 'fixture', time_unix_ms: Date.now() - 12 * 60_000, ok: true, http_status: 200, error: null, attempts: 1 } }] },
  // Co-op helper in the folder the user chose;
  // SHOT_COOP=missing shows it not set up yet, SHOT_COOP=failed a folder with another release, SHOT_COOP=blocked
  // one Windows still marks as downloaded, SHOT_COOP=notice another release kept, so the earlier install runs.
  '/api/coop': { mode: { setting: 'nucleus', mode: 'nucleus', label: 'Co-op helper', reason: '' },
    install: { release: { version: '2.4.2', page: 'https://github.com/SplitScreen-Me/splitscreenme-nucleus/releases/tag/v2.4.2' }, ...{
      configured: { state: 'configured', path: 'C:\\Program Files\\Co-op helper', chosen: 'C:\\Program Files\\Co-op helper',
        version: '2.4.2', problem: null, error: null },
      missing: { state: 'missing', path: null, chosen: '', version: null, problem: null, error: null },
      failed: { state: 'failed', path: null, chosen: 'C:\\Program Files\\Co-op helper', version: null, problem: 'version',
        error: 'The CoopHelper.exe in C:\\Program Files\\Co-op helper isn\'t Co-op helper 2.4.2\'s: download 2.4.2 from its release page and choose its folder' },
      blocked: { state: 'failed', path: null, chosen: 'C:\\Program Files\\Co-op helper', version: null, problem: 'blocked',
        error: 'C:\\Program Files\\Co-op helper\\CoopHelper.exe is marked as downloaded from the internet. Unblock the zip before extracting: right-click CoopHelper.zip, choose Properties, tick Unblock, then unpack it again into a new folder' },
      notice: { state: 'configured', path: 'C:\\ProgramData\\Butterpollo\\coop\\2.4.2', chosen: 'C:\\Program Files\\Co-op helper',
        version: '2.4.2', problem: null, error: null,
        notice: 'The CoopHelper.exe in C:\\Program Files\\Co-op helper isn\'t Co-op helper 2.4.2\'s: download 2.4.2 from its release page and choose its folder. Until then Rubylight runs the Co-op helper 2.4.2 an earlier Rubylight installed, in C:\\ProgramData\\Butterpollo\\coop\\2.4.2' },
    }[process.env.SHOT_COOP || 'configured'] },
    available: true, reason: null, elevates: true, admin_protection: false, open_refusal: null, opened: false,
    games: [{ app: 'steam-620', name: 'Skybound', status: 'unknown', reason: null, handler: null, players: null, entry: 'Skybound (Co-op)' }],
    catalog_error: null, sessions: [] },
  '/api/logs/analysis': { status: true, findings: [], since: '2026-10-31T08:02:11Z', until: '2026-10-31T09:41:57Z', read_bytes: 812_544 },
  '/api/session/console': { status: true, recovery: { session_id: 1, console_session_id: 1, can_reattach: false,
    reason: 'Rubylight already runs on the physical console.' } },
  '/api/display/golden_status': { status: true, exists: true, comparison_available: true, current_mismatch_reason: '' },
  '/api/privacy-curtain': { status: true, mode: 'off', active: false, emergency_dismissed: false, can_toggle: false, monitors_covered: 0 },
  '/api/frame-limiter/status': { enabled: false, configured_provider: 'none', active_provider: 'none', resolved_path: '' },
  '/api/power': power(),
};

// SHOT_HOME: Home's states, on top of the fixture above.
const home = process.env.SHOT_HOME || '';
const HOMES = ['fresh', 'fresh-off', 'warning', 'ready', 'streaming', 'paired-now'];
if (home && !HOMES.includes(home)) throw new Error(`SHOT_HOME is one of ${HOMES.join(', ')}, not ${home}`);
// SHOT_SESSIONS: the Sessions page's state: full (history, nothing live), live (a stream
// running) or empty.
const sessionsState = process.env.SHOT_SESSIONS || 'full';
if (!['full', 'live', 'empty'].includes(sessionsState)) throw new Error(`SHOT_SESSIONS is full, live or empty, not ${sessionsState}`);
/** One running stream, as `/api/rtsp/sessions` reports it. */
function liveStream() {
  const history = Array.from({ length: 90 }, (_, second) => ({ fps: 119 + (second % 3 === 0 ? 1 : 0) - (second % 29 === 0 ? 3 : 0),
    bitrate_mbps: 44 + 6 * Math.sin(second / 7) + (second % 11 === 0 ? 5 : 0), encode_mean_ms: 2.9, encode_max_ms: 4.1,
    host_processing_mean_ms: 3.2 + 0.3 * Math.sin(second / 4) + (second % 17 === 0 ? 0.6 : 0), host_processing_max_ms: 4.4, frame_age_mean_ms: 0.8,
    rtt_ms: 3.4 + 0.45 * Math.sin(second / 5) + (second % 19 === 0 ? 0.9 : 0), jitter_ms: 0.55 + 0.15 * Math.cos(second / 6) }));
  const timed = (mean_ms) => ({ mean_ms, p95_ms: mean_ms * 1.3, p99_ms: mean_ms * 1.6 });
  const stages = { frames: 1190, window_seconds: 10, delivery: timed(0.12), capture: timed(0.30), hold: timed(0.08), claim: timed(0.05), convert: timed(0.31),
    encode_hw: timed(1.6), collect: timed(0.24), queue: timed(0.06), packetize: timed(0.12), send_queue: timed(0.09), send: timed(0.23),
    present_to_sent: timed(3.2), moonlight_host: timed(2.9) };
  return {
    uuid: 'phone', device_name: 'Pixel 9', role: 'stream', state: 'RUNNING', width: 2400, height: 1080, fps: 120,
    video_format: 1, hdr: false, vrr: false, chroma: '420', bit_depth: 8, encoder: 'amf', capture_backend: 'idd-push', rtt_ms: 3.8, jitter_ms: 0.6,
    encoder_bitrate_kbps: 50_000, pyrowave_minimum_kbps: null,
    pyrowave_recommended_kbps: null, audio_channels: 2, frames_sent: 10_800, bytes_sent: 0, idr_requests: 1,
    uptime_seconds: 754, warnings: [],
    performance: { fps: 120, bitrate_mbps: 47.6, encode_mean_ms: 2.9, encode_p95_ms: 3.4, encode_p99_ms: 3.8,
      host_processing_mean_ms: 3.2, host_processing_p95_ms: 3.7, host_processing_p99_ms: 4.1, host_processing_max_ms: 4.4,
      frame_age_mean_ms: 0.8, frame_age_p95_ms: 1.2, present_to_send_mean_ms: 4.1, send_interval_p99_ms: 9, sample_frames: 240, history, stages },
  };
}
/** The ended sessions `/api/sessions/history` lists, newest first. */
const ended = (seconds) => Math.floor(Date.now() / 1000) - seconds;
const sessionHistory = [
  { id: 'stream-1', device: 'phone', device_name: 'Pixel 9', app_id: 3, app: 'Skybound', role: 'stream', transport: 'moonlight',
    codec: 'hevc', width: 2400, height: 1080, fps: 120, hdr: false, bitrate_kbps: 50_000, requested_bitrate_kbps: 50_000, mean_bitrate_kbps: 47_600,
    mean_fps: 119.4, p95_fps: 117.8, loss_percent: 0.04, end_reason: 'ended', end_detail: '', end_category: null,
    started_unix_ms: (ended(120) - 3_720) * 1000, ended_unix_ms: ended(120) * 1000, duration_ms: 3_720_000 },
  { id: 'stream-2', device: 'tv', device_name: 'Living room TV', app_id: 7, app: 'Jade Circuit', role: 'stream', transport: 'moonlight',
    codec: 'av1', width: 3840, height: 2160, fps: 60, hdr: true, bitrate_kbps: 80_000, requested_bitrate_kbps: 120_000, mean_bitrate_kbps: 76_900,
    mean_fps: 59.8, p95_fps: 58.1, loss_percent: 1.84, end_reason: 'failed', end_category: 'encoder',
    end_detail: 'Stream ended: AMF error AMF_ENCODER_NOT_PRESENT (24)', started_unix_ms: (ended(14_400) - 2_640) * 1000,
    ended_unix_ms: ended(14_400) * 1000, duration_ms: 2_640_000 },
  { id: 'stream-3', device: 'deck', device_name: 'Handheld', app_id: 12, app: 'Starfall Vanguard', role: 'stream', transport: 'moonlight',
    codec: 'h264', width: 0, height: 0, fps: 0, hdr: false, bitrate_kbps: 0, requested_bitrate_kbps: 0, mean_bitrate_kbps: 0,
    mean_fps: 0, p95_fps: 0, loss_percent: null, end_reason: 'start_failed', end_category: null,
    end_detail: 'the stream could not start: the app exited before its first frame', started_unix_ms: ended(90_000) * 1000,
    ended_unix_ms: ended(90_000) * 1000, duration_ms: 0 },
  { id: 'stream-4', device: 'phone', device_name: 'Pixel 9', app_id: 3, app: 'Skybound', role: 'stream', transport: 'webrtc',
    codec: 'pyrowave', width: 2560, height: 1440, fps: 90, hdr: false, bitrate_kbps: 60_000, requested_bitrate_kbps: 60_000, mean_bitrate_kbps: 58_200,
    mean_fps: 89.1, p95_fps: 86.4, loss_percent: null, end_reason: 'interrupted', end_category: null,
    end_detail: 'The host stopped during the session; its duration ends at the host\'s last minute, so the last part is not counted.',
    started_unix_ms: (ended(259_200) - 1_500) * 1000, ended_unix_ms: ended(259_200) * 1000, duration_ms: 1_500_000 },
];
replies['/api/sessions/history'] = { status: true, limit: 200, days: 90, bytes: 262_144, sessions: sessionsState === 'empty' ? [] : sessionHistory };
if (sessionsState === 'live') {
  replies['/api/rtsp/sessions'] = { status: true, sessions: [liveStream()] };
  replies['/api/session/status'] = { activeSessions: 1, appRunning: true, appName: 'Skybound', paused: false, running: true,
    app: { name: 'Skybound', id: 3, uuid: 'steam-620' } };
}
// SHOT_CLIPS: Stream DVR on the Clips page (/api/dvr and /api/dvr/clips).
const clipsState = process.env.SHOT_CLIPS || 'full';
const CLIPS = ['full', 'empty', 'near-full', 'recording', 'off', 'pyrowave'];
if (!CLIPS.includes(clipsState)) throw new Error(`SHOT_CLIPS is one of ${CLIPS.join(', ')}, not ${clipsState}`);
const GiB = 1024 ** 3;
const clipUsed = { 'near-full': 19.2 * GiB, empty: 0 }[clipsState] ?? 4.2 * GiB;
const savedAgo = (minutes) => Date.now() - minutes * 60_000;
const clipFixture = [
  ['clip_skybound_01', 'Skybound', 4, 60_000, 2400, 1080, 120, 'hevc', false, 92 * 1024 ** 2, 'replay', false],
  ['clip_jade_rec', 'Jade Circuit', 95, 754_000, 3840, 2160, 60, 'av1', true, 2.4 * GiB, 'manual', false],
  ['clip_starfall_002', 'Starfall Vanguard', 1_500, 30_000, 1920, 1080, 60, 'h264', false, 41 * 1024 ** 2, 'replay', false],
  ['clip_ashen_rec', 'Ashen Crown', 4_400, 1_312_000, 2560, 1440, 60, 'hevc', true, 1.7 * GiB, 'manual', true],
].map(([id, app_title, minutes, duration_ms, width, height, fps, codec, hdr, size_bytes, kind, recovered]) => ({
  id, app_title, created_unix_ms: savedAgo(minutes), duration_ms, width, height, fps, codec, hdr, container: 'mp4', size_bytes, kind, recovered }));
replies['/api/dvr'] = {
  state: { recording: 'recording', off: 'off', pyrowave: 'unsupported' }[clipsState] ?? 'armed',
  reason: { off: 'disabled', pyrowave: 'pyrowave' }[clipsState] ?? 'none',
  ring_buffered_secs: clipsState === 'off' ? 0 : 48, ring_capacity_secs: 60, recording: clipsState === 'recording',
  recording_elapsed_secs: clipsState === 'recording' ? 134 : 0, quota_used_bytes: clipUsed, quota_limit_bytes: 20 * GiB,
  clips_dir_available: true, container: 'mp4', enabled: clipsState !== 'off', clips_dir: 'D:\\Clips\\Rubylight',
};
replies['/api/dvr/clips'] = { clips: clipsState === 'empty' ? [] : clipFixture, next_cursor: null,
  quota_used_bytes: clipUsed, quota_limit_bytes: 20 * GiB };
/** Requests for the device list so far: paired-now pairs Pixel 9 after the first. */
let clientLists = 0;
const pixel = { uuid: 'phone', name: 'Pixel 9', enabled: true, connected: false, perm: 0x071f1f00 };
if (home || sessionsState === 'live') {
  const skybound = replies['/api/apps'].apps.find(app => app.uuid === 'steam-620');
  Object.assign(skybound, { 'image-path': 'covers/skybound.png', 'last-played': Math.floor(Date.now() / 1000) - 2 * 86400 });
}
if (home.startsWith('fresh') || home === 'paired-now') {
  Object.assign(metadata, { paired_devices: 0, enable_pairing: home !== 'fresh-off' });
  replies['/api/clients/list'] = { clients: [] };
}
if (['ready', 'streaming', 'paired-now'].includes(home)) {
  metadata.audio_sinks = [{ id: 'speakers', name: 'Speakers', description: 'Realtek Audio', adapter: '', default: true, virtual_sink: false }];
  replies['/api/power'] = power(true);
}
if (home === 'streaming') {
  replies['/api/session/status'] = { activeSessions: 1, appRunning: true, appName: 'Skybound', paused: false, running: true,
    app: { name: 'Skybound', id: 3, uuid: 'steam-620' } };
  replies['/api/rtsp/sessions'] = { status: true, sessions: [liveStream()] };
  replies['/api/privacy-curtain'] = { status: true, mode: 'blank', active: true, emergency_dismissed: false, can_toggle: true, monitors_covered: 1 };
}
if (replies['/api/config'].mcp_computer_use_enabled) {
  replies['/api/workstations'].agent = {
    active: false, paused: false, awaiting_approval: false, killed: false,
    hotkey: 'Ctrl+Alt+Esc', takeover_hotkey_registered: true, cooldown_remaining_ms: 0, recent_actions: [],
  };
}
// SHOT_DOCTOR=late (with SHOT_HOME=streaming): the last 30 seconds had late pictures, as Stream Doctor reports them.
if (process.env.SHOT_DOCTOR === 'late') {
  const stream = { ...liveStream(), stutter_recent: { windows: 6, pictures: 3540, late_pictures: 212, lost_ms: 418, dominant: 'encode',
    stages: [{ id: 'encode', lost_ms: 301, percent: 72 }, { id: 'capture', lost_ms: 117, percent: 28 }], not_measured: ['game', 'network', 'decode', 'present'] } };
  replies['/api/rtsp/sessions'] = { status: true, sessions: [stream] };
}
// SHOT_RELAY: the away wake relay panel on /settings/network: on (two relays, one not refreshing) or off.
const relayState = process.env.SHOT_RELAY || '';
if (relayState && !['on', 'off'].includes(relayState)) throw new Error(`SHOT_RELAY is on or off, not ${relayState}`);
{
  const now = Math.floor(Date.now() / 1000);
  replies['/api/wake-relay'] = { enabled: relayState === 'on', epoch: 2, relays: relayState ? [
    { id: 'a'.repeat(64), name: 'Living room Shield', enrolled_unix: now - 9 * 86400, last_seen_unix: now - 180 },
    { id: 'b'.repeat(64), name: '', enrolled_unix: now - 30 * 86400, last_seen_unix: now - 3 * 3600 },
  ] : [] };
}
// SHOT_PAIR: pairing on /devices, with two devices paired already: on (a code shows), pin (a device
// waits for its PIN) or now (a third device pairs a few seconds in; with SHOT_WAIT=7000).
const pair = process.env.SHOT_PAIR || '';
if (pair && !['on', 'pin', 'now'].includes(pair)) throw new Error(`SHOT_PAIR is on, pin or now, not ${pair}`);
if (pair) {
  metadata.enable_pairing = true;
  replies['/api/config'].enable_pairing = true;
}
if (pair === 'pin') {
  replies['/api/clients/pending'] = { requests: [{
    uniqueid: 'deck', request_id: 'db87018a-e058-444e-b279-dd98dd2eb900',
    name: stress === 'de' ? 'Wohnzimmer-Fernseher (Bildschirmeinstellungen)' : stress === 'cjk' ? 'リビング有機ELテレビ4K' : 'Steam Deck',
    address: '192.0.2.31', age_seconds: 12,
  }] };
}
replies['/api/session-guests'] = { guests: [], waiting: [], policy: 'ask', default_permission: 'controller',
  owner: null, owner_name: null, max_guests: 4, version: 1, keyboard_mouse: null };
// Home's invites: one link not used yet and one friend's device paired from a link (Unix seconds).
replies['/api/session-guests/invites'] = {
  links: [{ id: 1, permission: 'controller', created: Math.floor(Date.now() / 1000) - 3600, expires: Math.floor(Date.now() / 1000) + 23 * 3600 }],
  friends: [{ uuid: 'friend-1', name: 'Sam’s Pixel', permission: 'controller', until: Math.floor(Date.now() / 1000) + 3 * 86400 }],
  max_links: 8,
  default_seconds: 86400,
};
/** Answers that change while a page is open. */
// Home polls the co-op sessions alone.
replies['/api/coop/sessions'] = { sessions: replies['/api/coop'].sessions };

function dynamic(pathname) {
  if (pair === 'now') {
    const deck = { uuid: 'deck', name: 'Steam Deck', enabled: true, connected: false, perm: 0x07001f00 };
    const before = replies['/api/clients/list'].clients;
    if (pathname === '/api/clients/list') return { clients: ++clientLists > 1 ? [...before, deck] : before };
    if (pathname === '/api/metadata') return { ...metadata, paired_devices: before.length + (clientLists > 1 ? 1 : 0) };
    return undefined;
  }
  if (home !== 'paired-now') return undefined;
  if (pathname === '/api/clients/list') return { clients: ++clientLists > 1 ? [pixel] : [] };
  if (pathname === '/api/metadata') return { ...metadata, paired_devices: clientLists > 1 ? 1 : 0 };
  return undefined;
}
/** A pairing QR code's picture that encodes nothing: three finder squares and a fixed fill. */
function sampleQr(size = 29) {
  let seed = 7, cells = '';
  const finder = (x, y) => x >= 0 && y >= 0 && x < 7 && y < 7 && (x % 6 === 0 || y % 6 === 0 || (x > 1 && x < 5 && y > 1 && y < 5));
  for (let y = 0; y < size; y++) {
    for (let x = 0; x < size; x++) {
      seed = (Math.imul(seed, 1103515245) + 12345) & 0x7fffffff;
      const corner = [[0, 0], [size - 7, 0], [0, size - 7]].find(([cx, cy]) => x - cx >= -1 && x - cx < 8 && y - cy >= -1 && y - cy < 8);
      if (corner ? finder(x - corner[0], y - corner[1]) : (seed >>> 16) % 2) cells += `M${x} ${y}h1v1h-1z`;
    }
  }
  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="-2 -2 ${size + 4} ${size + 4}" shape-rendering="crispEdges"><path d="${cells}"/></svg>`;
}
/** The wake status: an adapter that needs a setting turned on, or (`ready`) one that wakes the PC. */
function power(ready = false) {
  return {
    status: true,
    wake: { revision: 1, primary: '9c:6b:00:12:34:56', targets: [
      { mac: '9c:6b:00:12:34:56', kind: 'ethernet', connected: true, route: true, broadcasts: ['192.168.4.255'], state: ready ? 'ready' : 'needs_setup',
        checks: [{ id: 'wake_enabled', state: ready ? 'ok' : 'error' }, { id: 'magic_packet', state: 'ok' }, { id: 'magic_packet_only', state: ready ? 'ok' : 'warning' }] },
      { mac: '9c:6b:00:ab:cd:ef', kind: 'wifi', connected: false, route: false, broadcasts: [], state: 'experimental', checks: [] },
    ], system: { sleep: 's3', modern_standby: false, hibernate: true, fast_startup: 'active', shutdown_wake: 'firmware_unknown' } },
    idle_sleep: { state: 'armed', minutes: 30, reason: 'waiting for console activity', remaining_seconds: 1260 },
    last_sleep: null,
    fix: { running: false, changes: ready ? [] : ['Realtek PCIe 2.5GbE: allow this device to wake the computer',
      'Realtek PCIe 2.5GbE: only allow a magic packet to wake the computer'], skipped: [], error: null,
    fast_startup_off_offered: true, last: null },
  };
}

if (stress === 'de') {
  metadata.host_name = 'Wohnzimmer-Streamingrechner';
  replies['/api/config'].sunshine_name = metadata.host_name;
  if (replies['/api/clients/list'].clients[0]) replies['/api/clients/list'].clients[0].name = 'Tragbares Handheld-Gerät';
  if (replies['/api/clients/list'].clients[1]) replies['/api/clients/list'].clients[1].name = 'Wohnzimmer-Fernseher (Bildschirmeinstellungen)';
  replies['/api/apps'].apps[2].name = 'Himmelsstürmer: Überarbeitete Gesamtausgabe';
  replies['/api/apps'].apps[3].name = 'Schattenkrone-Chroniken';
  replies['/api/apps'].apps[7].name = 'Sternenfall-Vorhut';
  replies['/api/apps'].apps[8].name = 'Nachtkurier-Geschwindigkeitsrausch';
  sessionHistory[0].device_name = 'Tragbares Handheld-Gerät';
  sessionHistory[0].app = 'Himmelsstürmer: Überarbeitete Gesamtausgabe';
  sessionHistory[1].device_name = 'Wohnzimmer-Fernseher (Bildschirmeinstellungen)';
  sessionHistory[1].app = 'Jadeschaltkreis-Erweiterung';
  sessionHistory[1].end_detail = 'Netzwerkverbindungsunterbrechungsprotokoll: Übertragungsrate überschritten';
  clipFixture[0].app_title = 'Himmelsstürmer: Überarbeitete Gesamtausgabe';
  clipFixture[1].app_title = 'Jadeschaltkreis-Erweiterung';
  clipFixture[2].app_title = 'Sternenfall-Vorhut';
  clipFixture[3].app_title = 'Schattenkrone-Chroniken';
} else if (stress === 'cjk') {
  metadata.host_name = 'リビングゲーム配信サーバー';
  replies['/api/config'].sunshine_name = metadata.host_name;
  if (replies['/api/clients/list'].clients[0]) replies['/api/clients/list'].clients[0].name = '携帯ゲーム端末・黒';
  if (replies['/api/clients/list'].clients[1]) replies['/api/clients/list'].clients[1].name = 'リビング有機ELテレビ4K';
  replies['/api/apps'].apps[2].name = '蒼穹の境界：完全版エディション';
  replies['/api/apps'].apps[3].name = '灰燼の王冠・特別収録版';
  replies['/api/apps'].apps[7].name = '星降る前衛戦記';
  replies['/api/apps'].apps[8].name = '夜明けの宅配人DX';
  sessionHistory[0].device_name = '携帯ゲーム端末・黒';
  sessionHistory[0].app = '蒼穹の境界：完全版エディション';
  sessionHistory[1].device_name = 'リビング有機ELテレビ4K';
  sessionHistory[1].app = '翡翠回路リマスター';
  sessionHistory[1].end_detail = 'ストリーム終了：帯域幅制限およびエンコーダ再初期化タイムアウト';
  clipFixture[0].app_title = '蒼穹の境界：完全版エディション';
  clipFixture[1].app_title = '翡翠回路リマスター';
  clipFixture[2].app_title = '星降る前衛戦記';
  clipFixture[3].app_title = '灰燼の王冠・特別収録版';
}

// Match the live session to its local library entry and device after stress strings
// and diagnostic cases have been applied. Overrides affect fixtures only.
if (process.env.SHOT_HOST) {
  metadata.host_name = process.env.SHOT_HOST;
  replies['/api/config'].sunshine_name = process.env.SHOT_HOST;
}
const featured = replies['/api/apps'].apps.find(app => app.uuid === 'steam-620');
if (process.env.SHOT_GAME) featured.name = process.env.SHOT_GAME;
const current = replies['/api/session/status'];
if (current.app?.uuid === featured.uuid) current.appName = current.app.name = featured.name;
const phone = replies['/api/clients/list'].clients.find(client => client.uuid === 'phone') || pixel;
if (process.env.SHOT_DEVICE) phone.name = process.env.SHOT_DEVICE;
for (const stream of replies['/api/rtsp/sessions'].sessions) {
  if (stream.uuid === phone.uuid) stream.device_name = phone.name;
}

(async () => {
  fs.mkdirSync(out, { recursive: true });
  const { createServer } = await import('vite');
  const { svelte } = await import('@sveltejs/vite-plugin-svelte');
  const server = await createServer({ root: path.join(__dirname, '..'), configFile: false, plugins: [svelte()],
    server: { host: '127.0.0.1', port: 0, hmr: false } });
  await server.listen();
  const base = `http://127.0.0.1:${server.httpServer.address().port}`;
  const browser = await chromium.launch({ headless: true,
    ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}) });
  try {
    for (const [form, viewport] of Object.entries(forms)) {
      for (const theme of themes) {
        const page = await browser.newPage({ viewport, colorScheme: theme, ...(locale ? { locale } : {}) });
        await page.route('**/*', async route => {
          const url = new URL(route.request().url());
          if (url.origin !== base) return route.abort();
          if (!url.pathname.startsWith('/api/')) return route.continue();
          if (route.request().method() === 'POST' && url.pathname === '/api/pairing/qr') {
            return route.fulfill({ json: { status: true, codes: [{ address: metadata.pc_address, svg: sampleQr(), uri: 'rubylight://pair?fixture' }],
              name: metadata.host_name, expires_in_seconds: 180 } });
          }
          if (route.request().method() !== 'GET') return route.fulfill({ json: { status: true } });
          if ((home || sessionsState === 'live') && url.pathname === '/api/apps/steam-620/cover') {
            return route.fulfill({ path: cover });
          }
          return route.fulfill({ json: dynamic(url.pathname) ?? replies[url.pathname] ?? { status: true, available: false, enabled: false } });
        });
        if (process.env.SHOT_STREAM) await page.addInitScript(fakeStream.install, { state: process.env.SHOT_STREAM, pad: process.env.SHOT_PAD || '', stress });
        for (const where of pages) {
          clientLists = 0;
          await page.goto(base + where);
          await page.waitForLoadState('networkidle');
          await page.waitForTimeout(Number(process.env.SHOT_WAIT || 300));
          for (const button of (process.env.SHOT_CLICK || '').split(',').filter(Boolean)) {
            await page.getByRole('button', { name: button, exact: true }).first().click();
            await page.waitForTimeout(300);
          }
          for (const fold of (process.env.SHOT_OPEN || '').split(',').filter(Boolean)) {
            await page.locator('summary', { hasText: fold }).first().click();
            await page.waitForTimeout(300);
          }
          if (process.env.SHOT_HOLD) {
            await page.keyboard.down(process.env.SHOT_HOLD);
            await page.waitForTimeout(1300);
            await page.keyboard.up(process.env.SHOT_HOLD);
            await page.waitForTimeout(300);
          }
          for (const key of (process.env.SHOT_KEYS || '').split(',').filter(Boolean)) {
            await page.keyboard.press(key);
            await page.waitForTimeout(300);
          }
          if (process.env.SHOT_TYPE) {
            await page.keyboard.type(process.env.SHOT_TYPE);
            await page.waitForTimeout(300);
          }
          // SHOT_SCROLL=<selector> brings that element to the top of a desktop shot.
          if (process.env.SHOT_SCROLL) await page.locator(process.env.SHOT_SCROLL).first().evaluate(el => el.scrollIntoView({ block: "start" }));
          if (process.env.SHOT_SETTLE) await page.waitForTimeout(Number(process.env.SHOT_SETTLE));
          const name = where === '/' ? 'home' : where.slice(1).replace(/[?#].*$/, '').replace(/\/$/, '').replace(/\.html$/, '').replace(/\//g, '-') || 'home';
          const file = path.join(out, `${label}-${name}-${theme}-${form}.png`);
          await page.screenshot({ path: file, fullPage: viewport.width < 900 || !!process.env.SHOT_FULL });
          console.log(file);
        }
        await page.close();
      }
    }
  } finally {
    await browser.close();
    await server.close();
  }
})().catch(error => { console.error(error); process.exit(1); });
