// The README's console pictures, browser /play & /guest captures, and animated tours,
// rendered from rust/web with every /api (and WebRTC) request answered here: no host is contacted.
//
// cd rust/web && npm ci && cd ../..
// node docs/media/capture_readme.cjs <outdir> [stills|browser|tour|mcp-demo|mcp|all]
//
// Needs Playwright and Chromium, as capture_console.cjs does (PLAYWRIGHT_MODULE,
// CHROMIUM_EXECUTABLE), and takes the made-up host, devices, games and covers from
// it. Writes <outdir>/stills/<page>-<theme>.png, light and dark at twice the pixels,
// <outdir>/browser/browser-{play,guest}.png, <outdir>/tour/frame-*.jpg + frames.txt,
// and <outdir>/mcp-demo/frame-*.jpg + frames.txt. build_readme_media.py turns them
// into the files the README shows.
//
// No picture shows an address, a MAC, a PIN or a pairing code, and the build version
// is left out so the pictures stay current across releases.
const fs = require('node:fs');
const path = require('node:path');
const film = require('./capture_console.cjs');

const out = path.resolve(process.argv[2] || 'readme-media');
const what = process.argv[3] || 'all';
const now = Math.floor(Date.now() / 1000);

// The library with the launcher each game came from, so Games shows its store filters.
const sources = ['steam', 'epic', 'steam', 'gog', 'ubisoft', 'steam', 'battlenet', 'ea', 'steam', 'microsoft', 'gog', 'steam', 'epic', 'battlenet'];
const library = film.library.map((game, i) => ({
  ...game,
  ...(game.uuid === 'redline-avenue' ? { name: 'Redline' } : {}),
  'launcher-source': sources[i],
  'launcher-id': game.uuid,
  'synced-by': 'launcher',
  'last-played': now - (i + 1) * 43_200,
  ...(i === 0 ? { 'config-overrides': { max_bitrate: 60000, frame_limiter_fps_limit: 120 } } : {}),
}));

// Streams that ended, newest first.
const ended = (ago, ran, device, name, app, extra) => ({
  id: `stream-${ago}`, device, device_name: name, app_id: 1, app, role: 'stream', transport: 'moonlight', codec: 'hevc',
  width: 1920, height: 1080, fps: 120, hdr: false, bitrate_kbps: 50_000, requested_bitrate_kbps: 50_000, mean_bitrate_kbps: 48_400,
  mean_fps: 119.6, p95_fps: 118.2, loss_percent: 0.02, end_reason: 'ended', end_detail: '', end_category: null,
  started_unix_ms: (now - ago - ran) * 1000, ended_unix_ms: (now - ago) * 1000, duration_ms: ran * 1000, ...extra,
});
const sessionHistory = [
  ended(900, 5_400, 'deck', 'Handheld', 'Ashen Crown', { width: 1280, height: 800, fps: 90, mean_fps: 89.8, p95_fps: 88.9,
    bitrate_kbps: 30_000, requested_bitrate_kbps: 30_000, mean_bitrate_kbps: 28_900 }),
  ended(22_000, 7_800, 'tv', 'Living room TV', 'Starfall Vanguard', { codec: 'av1', width: 3840, height: 2160, fps: 120, hdr: true,
    mean_fps: 119.9, p95_fps: 119.1, bitrate_kbps: 80_000, requested_bitrate_kbps: 80_000, mean_bitrate_kbps: 77_300, loss_percent: 0 }),
  ended(95_000, 2_700, 'laptop', 'Laptop', 'Redline', { codec: 'pyrowave', width: 2560, height: 1440, fps: 120,
    bitrate_kbps: 400_000, requested_bitrate_kbps: 400_000, mean_bitrate_kbps: 391_000, loss_percent: 0 }),
  ended(180_000, 4_100, 'deck', 'Handheld', 'Pip & Bloom', { width: 1280, height: 800, fps: 90, mean_fps: 89.7, p95_fps: 88.4,
    bitrate_kbps: 30_000, requested_bitrate_kbps: 30_000, mean_bitrate_kbps: 27_800, loss_percent: 0.11 }),
  ended(270_000, 9_300, 'tv', 'Living room TV', 'Tidebound', { codec: 'av1', width: 3840, height: 2160, fps: 60, hdr: true,
    mean_fps: 59.8, p95_fps: 58.9, bitrate_kbps: 80_000, requested_bitrate_kbps: 80_000, mean_bitrate_kbps: 76_100, loss_percent: 0.03 }),
  ended(360_000, 3_300, 'laptop', 'Laptop', 'Chrome Syndicate', { width: 2560, height: 1440, fps: 120, hdr: true,
    bitrate_kbps: 60_000, requested_bitrate_kbps: 60_000, mean_bitrate_kbps: 57_200, loss_percent: 0.05 }),
];

// The running stream, with live pipeline rates and telemetry history.
const stream = {
  ...film.streamOf('deck', 'Handheld', {
    capture_backend: 'idd-push',
    chroma: '420',
    bit_depth: 10,
    rtt_ms: 2.5,
    jitter_ms: 0.37,
  }),
  pipeline_rates: {
    source_mhz: 120_000,
    capture_mhz: 119_900,
    submit_mhz: 119_900,
    output_mhz: 119_900,
    repeat_mhz: 0,
    window_ms: 5_000,
  },
  stutter: { windows: 507, pictures: 304_200, late_pictures: 0, lost_ms: 0, dominant: null,
    stages: [], not_measured: ['game', 'network', 'decode', 'present'] },
};

// Wake-on-LAN set up, as Settings reports it, with no adapter address to show.
const power = {
  status: true,
  wake: { revision: 1, primary: '', targets: [
    { mac: '', kind: 'ethernet', connected: true, route: true, broadcasts: [], state: 'ready',
      checks: [{ id: 'wake_enabled', state: 'ok' }, { id: 'magic_packet', state: 'ok' }, { id: 'magic_packet_only', state: 'ok' }] },
  ], system: { sleep: 's3', modern_standby: false, hibernate: true, fast_startup: 'active', shutdown_wake: 'firmware_unknown' } },
  idle_sleep: { state: 'off', minutes: 0, reason: '', remaining_seconds: 0 },
  last_sleep: null,
  fix: { running: false, changes: [], skipped: [], error: null, fast_startup_off_offered: false, last: null },
};

// Stream DVR: the replay buffer of the running stream and the clips saved from earlier ones, newest first.
const GB = 1024 ** 3;
const clip = (ago, app_title, seconds, kind, extra = {}) => ({
  id: `clip-${String(ago).padStart(8, '0')}`, app_title, created_unix_ms: (now - ago) * 1000, duration_ms: seconds * 1000,
  width: 2560, height: 1440, fps: 120, codec: 'hevc', hdr: true, container: 'mp4', size_bytes: Math.round(seconds * 7_300_000),
  kind, recovered: false, ...extra,
});
const clips = [
  clip(420, 'Redline', 60, 'replay', { codec: 'av1' }),
  clip(2_700, 'Ashen Crown', 30, 'replay'),
  clip(23_400, 'Starfall Vanguard', 312, 'manual', { width: 3840, height: 2160, fps: 60, codec: 'av1', size_bytes: 1_610_000_000 }),
  clip(97_000, 'Chrome Syndicate', 90, 'replay', { hdr: true, codec: 'hevc' }),
  clip(183_000, 'Pip & Bloom', 45, 'replay', { width: 1280, height: 800, fps: 90, hdr: false }),
];
const clipBytes = clips.reduce((sum, c) => sum + c.size_bytes, 0);
const dvr = (streaming) => ({
  enabled: true, state: streaming ? 'armed' : 'off', reason: streaming ? 'none' : 'not_streaming',
  ring_buffered_secs: streaming ? 120 : 0, ring_capacity_secs: 120, recording: false, recording_elapsed_secs: 0,
  quota_used_bytes: clipBytes, quota_limit_bytes: 20 * GB, clips_dir_available: true, container: 'mp4',
  clips_dir: 'D:\\Clips',
});

// Displays as Windows arranges them: desk monitor, portrait side monitor, and virtual stream display.
const displays = [
  { device_id: 'desk', display_name: 'DISPLAY1', friendly_name: 'Desk monitor', hdr_supported: true, hdr_enabled: true, primary: true,
    x: 0, y: 0, width: 2560, height: 1440, refresh: 165, scale: 100, virtual: false, notes: [] },
  { device_id: 'side', display_name: 'DISPLAY2', friendly_name: 'Side monitor', hdr_supported: false, hdr_enabled: false, primary: false,
    x: -1080, y: -240, width: 1080, height: 1920, refresh: 60, scale: 100, virtual: false, notes: [] },
  { device_id: 'virtual', display_name: 'DISPLAY3', friendly_name: 'Rubylight virtual display', hdr_supported: true, hdr_enabled: true,
    primary: false, x: 2560, y: 0, width: 2560, height: 1600, refresh: 120, scale: 150, virtual: true, notes: [] },
];

// Sample MCP agent lease and recent redacted actions for the README demonstration stills & tours.
const mcpAgentActions = [
  { timestamp_ms: (now - 18) * 1000, tool: 'session_status', summary: '1280x720 @ 1.0x spectator', outcome: 'allowed' },
  { timestamp_ms: (now - 14) * 1000, tool: 'screen_capture', summary: '1280x720 webp (diff 100%)', outcome: 'allowed' },
  { timestamp_ms: (now - 9) * 1000, tool: 'mouse_action', summary: 'click search (842, 42)', outcome: 'allowed' },
  { timestamp_ms: (now - 5) * 1000, tool: 'keyboard_type', summary: '"Redline"', outcome: 'allowed' },
  { timestamp_ms: (now - 2) * 1000, tool: 'wait_for_visual_change', summary: 'diff 34.2% in 180 ms', outcome: 'allowed' },
];
const mcpAgentReady = {
  active: false, paused: false, awaiting_approval: false, killed: false,
  hotkey: 'Ctrl+Alt+Esc', takeover_hotkey_registered: true, cooldown_remaining_ms: 0, recent_actions: [],
};
const mcpAgentApproval = {
  active: false, paused: false, awaiting_approval: true, killed: false,
  hotkey: 'Ctrl+Alt+Esc', takeover_hotkey_registered: true, cooldown_remaining_ms: 0, recent_actions: [],
};
const mcpAgentActive = {
  active: true, paused: false, awaiting_approval: false, killed: false,
  hotkey: 'Ctrl+Alt+Esc', takeover_hotkey_registered: true, cooldown_remaining_ms: 0, recent_actions: mcpAgentActions,
};
const mcpSettingsConfig = {
  mcp_computer_use_enabled: true,
  mcp_require_session_approval: true,
  mcp_panic_hotkey: 'Ctrl+Alt+Esc',
  mcp_human_takeover_cooldown_ms: 5000,
  mcp_max_actions_per_sec: 10,
  mcp_spectator_virtual_display: true,
};

// Work access is independent of permission to play. All IDs, readings and sessions are fixtures.
function workstations(active, agent = null) {
  const none = {
    view: false, control: false, wan: false, terminal: false, clipboard_read: false, clipboard_write: false,
    files_read: false, files_write: false, playback: false, microphone: false, webcam: false, printer: false,
    usb: false, tablet: false, notifications: false, require_approval: false, security_key: false,
  };
  const grant = { ...none, view: true, control: true, terminal: true, clipboard_read: true, clipboard_write: true,
    files_read: true, files_write: true, playback: true, notifications: true };
  return {
    enabled: true, background_mode: 'workstation',
    setup_state: 'ready',
    setup_message: 'Workstation Mode is ready on port 55421.',
    provisioning_revision: 3,
    capabilities: {
      security_key: false, wheel_input: true, pen_input: false, clipboard_image: true,
      files_download: true, multi_app: true, microphone: true, desktop_presentation: true,
    },
    provisioning: {
      enabled: true, port: 55421, playback: true, microphone: false, presentation_default: 'apps',
      applications: [
        { id: 1, name: 'Code Studio', path: 'C:\\Program Files\\Code Studio\\CodeStudio.exe' },
        { id: 2, name: 'Vector Pro', path: 'C:\\Program Files\\Vector Pro\\VectorPro.exe' },
        { id: 3, name: 'Notes', path: 'C:\\Program Files\\Notes\\Notes.exe' },
      ],
      shared_folders: [
        { id: 1, name: 'Project Files', path: 'D:\\Projects', read_only: false },
        { id: 2, name: 'Reference Assets', path: 'D:\\Assets', read_only: true },
      ],
    },
    checks: [
      { id: 'os', state: 'pass', title: 'Windows edition', detail: 'Windows 11 Pro verified.' },
      { id: 'child_sessions', state: 'pass', title: 'Child sessions', detail: 'Isolated child session ready.' },
      { id: 'audio', state: 'pass', title: 'Audio isolation', detail: 'Separate virtual speakers verified.' },
      { id: 'input', state: 'pass', title: 'Input & clipboard', detail: 'Pinned input and private clipboard verified.' },
    ],
    access: { revision: 1, profile: 'balanced', activity: [], devices: [
      { id: 'a'.repeat(64), name: 'Laptop', enabled: true, grant },
      { id: 'b'.repeat(64), name: 'Studio tablet', enabled: true, grant: { ...none, view: true } },
      { id: 'c'.repeat(64), name: 'Handheld', enabled: true, grant: none },
    ] },
    ...(agent ? { agent } : {}),
    session: active ? {
      generation: 1, phase: 'active', started_at_ms: (now - 820) * 1000,
      presentation: 'apps', presentation_label: 'Editor and Terminal',
      controller: { id: 'laptop', name: 'Laptop', role: 'controller', path: 'lan', connected_at_ms: (now - 800) * 1000 },
      viewers: [{ id: 'tablet', name: 'Studio tablet', role: 'viewer', path: 'lan', presentation: 'single_app',
        presentation_label: 'Editor', connected_at_ms: (now - 315) * 1000 }],
      affected_apps: ['Editor', 'Terminal'],
      telemetry: { cpu: { value: 12, unit: '%', scope: 'Work session' },
        gpu: { value: 8, unit: '%', scope: 'Work encoder' },
        ram: { value: 2048, unit: 'MiB', scope: 'Work apps' },
        bandwidth: { value: 18, unit: 'Mbps', scope: 'Work stream' } },
      ...(agent ? { agent } : {}),
    } : null,
  };
}

function privacyCurtainFor(scene, streaming) {
  if (scene.curtain) return scene.curtain;
  if (!streaming) {
    return { status: true, mode: 'off', active: false, emergency_dismissed: false, can_toggle: false, monitors_covered: 0 };
  }
  const mode = scene.curtainMode ?? 'blank';
  return {
    status: true,
    mode,
    active: mode !== 'off',
    emergency_dismissed: false,
    can_toggle: true,
    monitors_covered: mode !== 'off' ? 1 : 0,
  };
}

/** `film.answer` plus the replies the README's pages read. `state` is read on every request, so a tour can change it. */
function answer(state) {
  return (url) => {
    const scene = state.scene;
    const streaming = !!(scene.streams && scene.streams.length);
    if (url.pathname === '/api/workstations') return workstations(scene.activeWork, scene.agent ?? null);
    if (url.pathname === '/api/privacy-curtain') return privacyCurtainFor(scene, streaming);
    if (url.pathname === '/api/display/golden_status') {
      return { status: true, exists: true, comparison_available: true, current_mismatch_reason: '' };
    }
    if (url.pathname === '/api/dvr') return dvr(streaming);
    if (url.pathname === '/api/dvr/clips') {
      return { clips, next_cursor: null, quota_used_bytes: clipBytes, quota_limit_bytes: 20 * GB };
    }
    if (url.pathname === '/api/session/suspend') {
      return streaming
        ? { status: true, state: 'ready', reason: 'none', message: null, app_title: scene.app, suspended_count: 0 }
        : { status: true, state: 'unavailable', reason: 'no_game', message: null, app_title: null, suspended_count: 0 };
    }
    // Away wake relay on, with one always-on computer that checked in a few minutes ago.
    if (url.pathname === '/api/wake-relay') {
      return { enabled: true, epoch: 1, relays: [{ id: 'a'.repeat(64), name: 'Mini PC', enrolled_unix: now - 9 * 86_400, last_seen_unix: now - 160 }] };
    }
    if (url.pathname === '/api/display-devices') return displays;
    if (url.pathname === '/api/sessions/history') return { status: true, limit: 200, days: 90, bytes: 262_144, sessions: sessionHistory };
    if (url.pathname === '/api/logs/analysis') {
      return { status: true, findings: [], since: new Date((now - 5_400) * 1000).toISOString(), until: new Date(now * 1000).toISOString(), read_bytes: 812_544 };
    }
    if (url.pathname === '/api/config') return { sunshine_name: 'Studio PC', ...(scene.config || {}) };
    if (url.pathname === '/api/clients/list') {
      return { status: true, clients: [
        { ...film.clients[0], name: 'Handheld' }, { ...film.clients[1], name: 'Studio tablet' }, film.clients[2],
      ] };
    }
    if (url.pathname === '/api/metadata') {
      const workActive = Boolean(scene.activeWork || streaming);
      return {
        ...film.metadata,
        host_name: 'Studio PC',
        workstation: {
          enabled: true,
          readiness: 'ready',
          phase: workActive ? 'active' : 'idle',
          ...(workActive ? { controller: 'Laptop', viewers: ['Studio tablet'], viewer_count: 1 } : {}),
          ...(scene.agent ? { agent: scene.agent } : {}),
        },
        pc_address: '',
        pc_addresses: [],
        audio_sinks: [{ id: 'speakers', name: 'Speakers', description: '', adapter: '', default: true, virtual_sink: false }],
      };
    }
    if (url.pathname === '/api/power') return power;
    const reply = film.answer(scene)(url);
    // README_ROUTES=1 lists the routes no fixture answers, so a new console page shows what it still needs.
    if (process.env.README_ROUTES && reply.available === false && Object.keys(reply).length === 3) console.log(`  fallback ${url.pathname}`);
    return reply;
  };
}

const coopEntry = { ...library.find((game) => game.name === film.coopGame), uuid: 'turbo-critters-coop', name: `${film.coopGame} (Co-op)` };
const idle = { apps: library };
const streaming = { apps: library, streams: [stream], app: 'Redline', activeWork: true, curtainMode: 'blank', agent: mcpAgentActive };
const streamingDetails = { apps: library, streams: [stream], app: 'Redline', activeWork: true, curtainMode: 'blank' };
// A second paired device joined the running game as a guest, and a third asks to.
const guests = { ...streamingDetails, guests: {
  guests: [{ id: 1, name: 'Laptop', permission: 'controller', streaming: true, since: now - 1_260, expires: null }],
  waiting: [{ id: 2, name: 'Pixel 9 Pro', seconds_left: 48 }],
} };
const openPanel = (title) => async (page) => {
  await page.locator(`details:has(> summary .title:text-is("${title}")) > summary`).click();
};

// Each still: the console page, the mocked state and what to open before the picture.
const stills = {
  home: { path: '/', scene: idle },
  // Home while a device streams: the 8.0 live stage with Privacy Curtain + Workstations + AI Agent badge.
  stream: { path: '/', scene: streaming },
  details: { path: '/', scene: streamingDetails,
    act: (page) => page.getByRole('button', { name: /Stream details/ }).first().click() },
  games: { path: '/library', scene: idle },
  game: {
    path: '/library/ashen-crown', scene: idle,
    act: async (page) => {
      await openPanel('Stream overrides')(page);
      await page.evaluate(() => window.scrollTo(0, 0));
    },
  },
  'add-games': {
    path: '/library/import', scene: idle,
    act: async (page) => {
      for (const name of ['Redline', 'Skyline Strikers', 'Tidebound']) {
        const box = page.getByRole('checkbox', { name: new RegExp(`^Add ${name} from`) });
        if (await box.count()) await box.check();
      }
      await page.evaluate(() => window.scrollTo(0, 0));
    },
  },
  workstations: { path: '/workstations', scene: idle },
  access: { path: '/workstations', scene: idle, top: '#device-access', margin: 86,
    act: (page) => page.getByRole('button', { name: 'Edit access for Laptop' }).click() },
  active: { path: '/workstations', scene: { ...idle, activeWork: true }, top: '.session-panel', margin: 86 },
  'mcp-settings': {
    path: '/settings/advanced?setting=mcp_computer_use_enabled',
    scene: { ...idle, config: mcpSettingsConfig, agent: mcpAgentReady },
    top: '#mcp-computer-use, section:has([data-mcp-setup])',
    margin: 76,
    act: async (page) => {
      await page.locator('[data-mcp-setup]').waitFor({ state: 'visible' });
      // Wait for McpSetupCard status fetch to settle to "Bridge ready" + "Registered".
      await page.locator('[data-mcp-setup] :text("Bridge ready")').waitFor({ state: 'visible' });
      await page.evaluate(() => document.activeElement?.blur());
    },
  },
  'mcp-active': {
    path: '/workstations',
    scene: { ...idle, activeWork: true, agent: mcpAgentActive },
    top: '.session-panel',
    margin: 76,
    act: async (page) => {
      const details = page.locator('.agent-actions-details > summary').first();
      await details.waitFor({ state: 'visible' });
      await details.click();
    },
  },
  settings: {
    path: '/settings',
    scene: { ...idle, config: { virtual_display_layout: 'extended_primary_isolated' } },
  },
  devices: { path: '/devices', scene: { ...idle, pending: [{ uniqueid: 'phone', name: 'Phone', age_seconds: 6 }] } },
  sessions: { path: '/sessions', scene: idle },
  guests: { path: '/', scene: guests },
  clips: { path: '/clips', scene: streamingDetails },
  displays: {
    path: '/troubleshoot',
    scene: { ...idle, curtain: { status: true, mode: 'blank', active: true, emergency_dismissed: false, can_toggle: true, monitors_covered: 1 } },
    top: '#displays',
    margin: 72,
  },
  coop: {
    path: '/',
    scene: { apps: [...library, coopEntry], streams: film.coopStreams, app: coopEntry.name, coop: film.coop },
    top: 'section.panel:has(ul.seats)',
  },
};

async function open(browser, base, { width, height, scale, theme }, state) {
  // English dates and numbers, whatever the capturing PC's language.
  const context = await browser.newContext({ viewport: { width, height }, deviceScaleFactor: scale, colorScheme: theme, locale: 'en-US' });
  await context.addInitScript((value) => {
    try { localStorage.setItem('butterpollo.theme', value); } catch { /* the console falls back to system */ }
  }, theme);
  const page = await context.newPage();
  // Vite compiles a page's modules on first use, which can take a while under parallel build load.
  page.setDefaultTimeout(90000);
  const errors = [];
  page.on('pageerror', (error) => errors.push(process.env.TOUR_DEBUG ? error.stack : error.message));
  const reply = answer(state);
  await page.route('**/*', async (route) => {
    const url = new URL(route.request().url());
    if (url.origin !== base) {
      errors.push(`blocked a request outside the console: ${url.origin}`);
      return route.abort();
    }
    if (!url.pathname.startsWith('/api/')) return route.continue();
    if (route.request().method() !== 'GET') {
      // Devices asks for a pairing code as it opens: the film's pattern, which encodes nothing and has no address.
      if (url.pathname === '/api/pairing/qr') {
        return route.fulfill({ json: { ...film.pairingCodes, name: 'Studio PC', codes: film.pairingCodes.codes.map((code) => ({ ...code, address: '' })) } });
      }
      if (url.pathname === '/api/privacy-curtain/mode') {
        let body = {};
        try { body = route.request().postDataJSON() || {}; } catch { /* ignore */ }
        const mode = body.mode || 'off';
        state.scene = {
          ...state.scene,
          curtainMode: mode,
          curtain: { status: true, mode, active: mode !== 'off', emergency_dismissed: false, can_toggle: true, monitors_covered: mode !== 'off' ? 1 : 0 },
        };
        return route.fulfill({ json: state.scene.curtain });
      }
      if (url.pathname === '/api/privacy-curtain/dismiss') {
        state.scene = {
          ...state.scene,
          curtainMode: 'off',
          curtain: { status: true, mode: 'off', active: false, emergency_dismissed: true, can_toggle: true, monitors_covered: 0 },
        };
        return route.fulfill({ json: state.scene.curtain });
      }
      if (url.pathname === '/api/workstations') {
        let body = {};
        try { body = route.request().postDataJSON() || {}; } catch { /* ignore */ }
        const current = state.scene.agent || { ...mcpAgentReady };
        let nextAgent = current;
        if (body.action === 'approve_agent') {
          nextAgent = { ...mcpAgentActive };
        } else if (body.action === 'pause_agent') {
          nextAgent = { ...current, active: false, paused: true, awaiting_approval: false, killed: false };
        } else if (body.action === 'takeover_agent') {
          nextAgent = { ...current, active: false, paused: false, awaiting_approval: false, killed: true };
        } else if (body.action === 'deny_agent') {
          nextAgent = { ...current, active: false, paused: false, awaiting_approval: false, killed: false, recent_actions: [] };
        } else if (body.action === 'reset_agent') {
          nextAgent = { ...mcpAgentReady };
        }
        state.scene = { ...state.scene, agent: nextAgent };
        return route.fulfill({ json: { status: true, agent: nextAgent } });
      }
      return route.fulfill({ json: { status: true } });
    }
    const cover = /^\/api\/apps\/([a-z0-9-]+)\/cover$/.exec(url.pathname);
    if (cover) {
      const file = cover[1] === 'redline-avenue'
        ? path.join(film.repo, 'client/site/assets/redline.webp')
        : path.join(film.covers, `${cover[1].replace(/-coop$/, '')}.webp`);
      if (!fs.existsSync(file)) return route.fulfill({ status: 404, body: '' });
      return route.fulfill({ contentType: 'image/webp', body: fs.readFileSync(file) });
    }
    return route.fulfill({ json: reply(url) });
  });
  return { context, page, errors };
}

async function shootStills(browser, base) {
  const dir = path.join(out, 'stills');
  fs.mkdirSync(dir, { recursive: true });
  const pages = process.env.README_STILLS?.split(',') ?? [
    'home', 'stream', 'details', 'games', 'game', 'displays', 'settings',
    'workstations', 'access', 'active', 'mcp-settings', 'mcp-active',
    'devices', 'clips', 'coop', 'sessions',
  ];
  for (const theme of ['dark', 'light']) {
    for (const [name, still] of Object.entries(stills)) {
      // README_STILLS=home,games takes only those again.
      if (!pages.includes(name)) continue;
      const state = { scene: still.scene };
      const { context, page, errors } = await open(browser, base, { width: 1440, height: 900, scale: 2, theme }, state);
      await page.goto(base + still.path);
      await page.waitForLoadState('networkidle');
      await page.addStyleTag({ content: film.HIDE_VERSION });
      if (still.act) await still.act(page);
      // `top` names what the picture starts at, `margin` pixels below the window's edge (28 unless set).
      if (still.top) {
        await page.locator(still.top).first().evaluate((node, margin) => scrollTo(0, node.getBoundingClientRect().top + scrollY - margin), still.margin ?? 28);
      }
      // Park the pointer in the top-left corner outside any nav link so nothing shows a hover ring.
      await page.mouse.move(4, 4);
      await page.waitForTimeout(900);
      const file = path.join(dir, `${name}-${theme}.png`);
      await page.screenshot({ path: file, fullPage: !!process.env.README_FULL });
      await context.close();
      if (errors.length) throw new Error(`${name}: ${errors.join('; ')}`);
      console.log(`Wrote ${file}`);
    }
  }
}

// Browser /play & /guest fake WebRTC host using the real Redline alpine artwork as the video canvas.
function installBrowserFake({ mode, backdropUrl }) {
  const later = (run, ms = 0) => setTimeout(run, ms);
  const GAMES = [
    { id: 'redline', title: 'Redline', artworkAvailable: true, running: true },
    { id: 'ashen', title: 'Ashen Crown', artworkAvailable: true, running: false },
    { id: 'starfall', title: 'Starfall Vanguard', artworkAvailable: true, running: false },
    { id: 'tidebound', title: 'Tidebound', artworkAvailable: true, running: false },
  ];
  const CAPABILITIES = {
    videoModes: [
      { width: 1280, height: 720, frameRates: [60, 120], codecs: ['h264', 'hevc', 'av1'], defaultBitrateKbps: 12000 },
      { width: 1920, height: 1080, frameRates: [60, 120], codecs: ['h264', 'hevc', 'av1'], defaultBitrateKbps: 38000 },
      { width: 2560, height: 1440, frameRates: [60, 120], codecs: ['hevc', 'av1'], defaultBitrateKbps: 55000 },
      { width: 3840, height: 2160, frameRates: [60], codecs: ['hevc', 'av1'], defaultBitrateKbps: 80000 },
    ],
    extensions: { input: { label: 'input', version: 1, keyboard: true, mouse: true } },
  };
  const isGuest = mode === 'guest';
  const targetFps = isGuest ? 60 : 120;
  const targetBytesPerSec = isGuest ? 2_800_000 : 4_800_000;
  const startTime = performance.now();

  class FakeSocket {
    constructor(url, protocols) {
      this.url = String(url);
      this.protocol = [].concat(protocols)[0] ?? '';
      this.readyState = 0;
      this.guest = this.url.includes('/guest/');
      later(() => {
        this.readyState = 1;
        this.onopen?.({});
        if (!this.guest) this.say({ type: 'auth-required', nonce: 'a0'.repeat(32) });
      });
    }
    say(message) {
      later(() => this.onmessage?.({ data: JSON.stringify({ version: 2, ...message }) }));
    }
    signedIn() {
      this.say({ type: 'gateway-status', gatewayName: 'Studio PC' });
      this.say({ type: 'capabilities', ...CAPABILITIES });
    }
    send(text) {
      const message = JSON.parse(text);
      switch (message.type) {
        case 'authenticate':
          this.say({ type: 'authenticated' });
          return this.signedIn();
        case 'get-apps':
          return this.say({ type: 'apps', apps: GAMES });
        case 'get-app-artwork':
          return this.say({ type: 'app-artwork', appId: message.appId, available: false, mimeType: 'image/png', data: '' });
        case 'start-session':
          return this.say({ type: 'offer', sessionId: 'demo', sdp: 'v=0\r\n' });
        case 'join':
          return this.say({
            type: 'offer', sdp: 'v=0\r\n', name: message.name || 'Sam',
            permission: 'controller-keyboard-mouse', codec: 'AV1', width: 1920, height: 1080, fps: 60,
          });
        case 'answer':
          if (this.guest) this.say({ type: 'streaming' });
          return;
        default:
      }
    }
    close() { this.readyState = 3; }
  }

  class FakeChannel {
    constructor(label) {
      this.label = label;
      this.readyState = 'open';
      later(() => this.onopen?.({}));
    }
    send() {}
    close() {}
  }

  class FakePeer {
    constructor() {
      this.connectionState = 'new';
      this.localDescription = null;
    }
    async setRemoteDescription() {
      const canvas = document.createElement('canvas');
      canvas.width = 1920;
      canvas.height = 1080;
      const ctx = canvas.getContext('2d');
      const img = new Image();
      await new Promise((resolve) => {
        img.onload = resolve;
        img.onerror = resolve;
        img.src = backdropUrl;
      });
      const draw = () => {
        if (img.naturalWidth > 0) {
          // Cover-crop 1536x1024 alpine racing artwork cleanly to 16:9 1920x1080.
          const scale = Math.max(canvas.width / img.naturalWidth, canvas.height / img.naturalHeight);
          const sw = canvas.width / scale;
          const sh = canvas.height / scale;
          const sx = (img.naturalWidth - sw) / 2;
          const sy = (img.naturalHeight - sh) * 0.42;
          ctx.drawImage(img, sx, sy, sw, sh, 0, 0, canvas.width, canvas.height);
        } else {
          ctx.fillStyle = '#12151e';
          ctx.fillRect(0, 0, canvas.width, canvas.height);
        }
      };
      draw();
      // Keep redrawing periodically so MediaStream emits fresh frames.
      const timer = setInterval(draw, 250);
      this._timer = timer;
      const track = canvas.captureStream(10).getVideoTracks()[0];
      later(() => this.ontrack?.({ track, receiver: {} }));
    }
    async createAnswer() {
      return { type: 'answer', sdp: 'v=0\r\na=rtpmap:111 opus/48000/2\r\n' };
    }
    async setLocalDescription(description) {
      this.localDescription = description;
      later(() => {
        this.connectionState = 'connected';
        this.onconnectionstatechange?.({});
      }, 20);
    }
    createDataChannel(label) { return new FakeChannel(label); }
    async getStats() {
      const seconds = Math.max(0.1, (performance.now() - startTime) / 1000);
      return new Map([
        ['v', {
          type: 'inbound-rtp', kind: 'video', codecId: 'c',
          bytesReceived: Math.round(seconds * targetBytesPerSec),
          framesDecoded: Math.round(seconds * targetFps),
          frameWidth: 1920, frameHeight: 1080,
          packetsReceived: Math.round(seconds * 1200),
          packetsLost: 0,
        }],
        ['c', { type: 'codec', id: 'c', mimeType: isGuest ? 'video/AV1' : 'video/H265' }],
        ['p', { type: 'candidate-pair', state: 'succeeded', nominated: true, currentRoundTripTime: 0.004, responsesReceived: 4 }],
      ]);
    }
    close() {
      clearInterval(this._timer);
      this.connectionState = 'closed';
    }
  }

  window.WebSocket = FakeSocket;
  window.RTCPeerConnection = FakePeer;
  // Advertise HEVC + AV1 + H.264 capability cleanly in headless Chromium.
  const origGetCaps = RTCRtpReceiver?.getCapabilities;
  if (typeof RTCRtpReceiver !== 'undefined') {
    RTCRtpReceiver.getCapabilities = (kind) => {
      if (kind === 'video') {
        return {
          codecs: [
            { mimeType: 'video/H265' },
            { mimeType: 'video/AV1' },
            { mimeType: 'video/H264' },
          ],
          headerExtensions: [],
        };
      }
      return origGetCaps ? origGetCaps.call(RTCRtpReceiver, kind) : null;
    };
  }
  localStorage.setItem('rubylight.play.device', JSON.stringify({ clientId: '00112233445566778899aabbccddeeff', secret: '0f'.repeat(32) }));
  localStorage.setItem('rubylight.play.stats', '1');
  localStorage.setItem('rubylight.guest.stats', '1');
  localStorage.setItem('rubylight.guest.name', 'Sam');
}

async function shootBrowser(browser, base) {
  const dir = path.join(out, 'browser');
  fs.mkdirSync(dir, { recursive: true });
  const redlinePath = path.join(film.repo, 'client/site/assets/redline.webp');
  const backdropUrl = `data:image/webp;base64,${fs.readFileSync(redlinePath).toString('base64')}`;

  // 1. /play/ with live Redline stream + Play Dock open + live Stats Capsule.
  {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2, colorScheme: 'dark', locale: 'en-US' });
    await context.addInitScript(installBrowserFake, { mode: 'play', backdropUrl });
    const page = await context.newPage();
    page.setDefaultTimeout(90000);
    await page.goto(`${base}/play/`);
    await page.waitForLoadState('networkidle');
    // Start Redline from the library tile.
    await page.getByRole('button', { name: /Redline/ }).first().click();
    // Wait for two stats ticks so FPS/Mbps/RTT populate cleanly.
    await page.waitForTimeout(2600);
    // Open the Play Dock via the top handle button (or holding Escape for 1.1s).
    const handle = page.locator('button.handle, button[aria-label*="controls"], button[aria-label*="menu"], button[aria-label*="Open"]').first();
    if (await handle.count()) {
      await handle.click({ force: true });
    } else {
      await page.keyboard.down('Escape');
      await page.waitForTimeout(1200);
      await page.keyboard.up('Escape');
    }
    await page.locator('dialog[open]').first().waitFor({ state: 'visible' });
    await page.evaluate(() => document.activeElement?.blur());
    await page.mouse.move(4, 4);
    await page.waitForTimeout(500);
    const file = path.join(dir, 'browser-play.png');
    await page.screenshot({ path: file });
    await context.close();
    console.log(`Wrote ${file}`);
  }

  // 2. /guest/ with live Redline stream + floating Guest bar + live AV1 Stats Capsule.
  {
    const context = await browser.newContext({ viewport: { width: 1440, height: 900 }, deviceScaleFactor: 2, colorScheme: 'dark', locale: 'en-US' });
    await context.addInitScript(installBrowserFake, { mode: 'guest', backdropUrl });
    const page = await context.newPage();
    page.setDefaultTimeout(90000);
    await page.goto(`${base}/guest/#0123456789abcdef0123456789abcdef`);
    await page.waitForLoadState('networkidle');
    await page.getByRole('button', { name: /^Join/ }).first().click();
    // Wait for two stats ticks so FPS/Mbps/RTT populate cleanly, then hover top edge so bar stays awake.
    await page.waitForTimeout(2600);
    await page.mouse.move(720, 24);
    await page.waitForTimeout(450);
    const file = path.join(dir, 'browser-guest.png');
    await page.screenshot({ path: file });
    await context.close();
    console.log(`Wrote ${file}`);
  }
}

// A pointer drawn into the page: a headless browser has none, and the tour is easier to follow with one.
const POINTER = () => {
  const dot = document.createElement('div');
  dot.id = 'tour-pointer';
  dot.style.cssText = 'position:fixed;left:0;top:0;width:22px;height:22px;margin:-11px 0 0 -11px;border-radius:50%;'
    + 'background:rgba(255,255,255,.28);border:2px solid rgba(255,255,255,.9);box-shadow:0 1px 6px rgba(0,0,0,.5);'
    + 'pointer-events:none;z-index:2147483647;transition:transform .12s ease;will-change:left,top';
  const place = () => document.body && !dot.isConnected && document.body.append(dot);
  document.addEventListener('DOMContentLoaded', place);
  place();
  addEventListener('mousemove', (event) => { place(); dot.style.left = `${event.clientX}px`; dot.style.top = `${event.clientY}px`; }, true);
  addEventListener('mousedown', () => { dot.style.transform = 'scale(.7)'; }, true);
  addEventListener('mouseup', () => { dot.style.transform = ''; }, true);
};

async function recordScreencast(browser, base, subdir, initialScene, script) {
  const dir = path.join(out, subdir);
  fs.rmSync(dir, { recursive: true, force: true });
  fs.mkdirSync(dir, { recursive: true });
  const size = { width: 1280, height: 800 };
  const state = { scene: initialScene };
  const { context, page, errors } = await open(browser, base, { ...size, scale: 1, theme: 'dark' }, state);
  await context.addInitScript(POINTER);

  let at = { x: 640, y: 520 };
  const pause = (ms) => page.waitForTimeout(ms);
  const glide = async (x, y, ms = 480) => {
    const steps = Math.max(1, Math.round(ms / 16));
    for (let i = 1; i <= steps; i++) {
      const p = i / steps;
      const e = p * p * (3 - 2 * p);
      await page.mouse.move(at.x + (x - at.x) * e, at.y + (y - at.y) * e);
      await pause(16);
    }
    at = { x, y };
  };
  const click = async (locator, wait = 1400) => {
    const target = locator.first();
    await target.scrollIntoViewIfNeeded();
    await pause(160);
    const box = await target.boundingBox();
    if (!box) throw new Error(`${subdir}: lost an element to click`);
    await glide(box.x + box.width / 2, box.y + box.height / 2);
    await pause(130);
    await page.mouse.down();
    await pause(80);
    await page.mouse.up();
    await pause(wait);
  };
  const scroll = async (top, ms = 800) => {
    await page.evaluate(([y]) => (document.scrollingElement || document.documentElement).scrollTo({ top: y, behavior: 'smooth' }), [top]);
    await pause(ms);
  };
  const scrollToNode = async (selector, margin, ms = 800) => {
    const top = await page.locator(selector).first().evaluate((node, m) => node.getBoundingClientRect().top + scrollY - m, margin);
    await scroll(Math.max(0, top), ms);
  };
  const nav = (name) => page.locator('aside').getByRole('link', { name, exact: true });

  const frames = [];
  const cdp = await context.newCDPSession(page);
  cdp.on('Page.screencastFrame', async (frame) => {
    const name = `frame-${String(frames.length).padStart(5, '0')}.jpg`;
    frames.push({ name, time: frame.metadata.timestamp });
    fs.writeFileSync(path.join(dir, name), Buffer.from(frame.data, 'base64'));
    await cdp.send('Page.screencastFrameAck', { sessionId: frame.sessionId }).catch(() => {});
  });
  const start = async () => {
    await page.mouse.move(at.x, at.y);
    await pause(300);
    await cdp.send('Page.startScreencast', { format: 'jpeg', quality: 96, maxWidth: size.width, maxHeight: size.height, everyNthFrame: 1 });
  };

  await script({ page, state, pause, glide, click, scroll, scrollToNode, nav, start });

  await cdp.send('Page.stopScreencast');
  await pause(200);
  const end = frames.length ? frames[frames.length - 1].time + 0.45 : 0;
  const list = frames.map((frame, i) => {
    const next = i + 1 < frames.length ? frames[i + 1].time : end;
    return `file '${frame.name}'\nduration ${Math.max(0.001, next - frame.time).toFixed(4)}`;
  });
  if (frames.length) list.push(`file '${frames[frames.length - 1].name}'`);
  fs.writeFileSync(path.join(dir, 'frames.txt'), `${list.join('\n')}\n`);
  await context.close();
  if (errors.length) throw new Error(`${subdir}: ${errors.join('; ')}`);
  console.log(`Wrote ${frames.length} frames to ${dir}`);
}

async function shootTour(browser, base) {
  const initialScene = {
    ...streaming,
    config: { virtual_display_layout: 'extended_primary_isolated' },
  };
  await recordScreencast(browser, base, 'tour', initialScene, async ({ page, pause, click, scrollToNode, nav, start }) => {
    await page.goto(`${base}/`);
    await page.waitForLoadState('networkidle');
    await page.addStyleTag({ content: film.HIDE_VERSION });
    await pause(600);
    await start();

    // 1. Live Command Stage: toggle Privacy Curtain live + reveal Stream details sparklines.
    await pause(1500);
    await click(page.locator('.curtain-pill', { hasText: 'Poster' }), 1100);
    await click(page.getByRole('button', { name: /Stream details/ }), 2200);

    // 2. Game Library & Per-Game Override Studio.
    await click(nav('Games'), 1300);
    await click(page.getByRole('link', { name: /Ashen Crown/ }), 1000);
    await click(page.locator('#game-overrides > summary'), 1800);

    // 3. Blanket Host Defaults & interactive DisplayLayoutPreview.
    await click(nav('Settings'), 900);
    await click(page.locator('.stage .chip', { hasText: 'Cursor isolated' }), 950);
    await click(page.locator('.stage .chip', { hasText: 'Cursor shared' }), 1100);

    // 4. Devices & instant QR pairing.
    await click(nav('Devices'), 1500);

    // 5. Display Topology Visualizer + DVR Clips under Advanced.
    await click(page.locator('aside details.advanced > summary'), 500);
    await click(nav('Troubleshoot'), 700);
    await scrollToNode('#displays', 72, 1800);
    await click(nav('Clips'), 1900);
  });
}

async function shootMcpDemo(browser, base) {
  const initialScene = {
    ...idle,
    activeWork: true,
    config: mcpSettingsConfig,
    agent: { ...mcpAgentApproval },
  };
  await recordScreencast(browser, base, 'mcp-demo', initialScene, async ({ page, pause, click, scrollToNode, nav, start }) => {
    await page.goto(`${base}/settings/advanced?setting=mcp_computer_use_enabled`);
    await page.waitForLoadState('networkidle');
    await page.addStyleTag({ content: film.HIDE_VERSION });
    await page.locator('[data-mcp-setup]').waitFor({ state: 'visible' });
    await scrollToNode('#mcp-computer-use, section:has([data-mcp-setup])', 74, 250);
    await pause(600);
    await start();

    // 1. Show MCP Computer Use settings + live McpSetupCard (Bridge status, --doctor, Ctrl+Alt+Esc Registered).
    await pause(2100);

    // 2. Jump to Workstations where an incoming MCP agent requests explicit human approval.
    await click(nav('Workstations'), 900);
    await scrollToNode('.session-panel', 74, 1500);

    // 3. Human clicks Approve -> instant teal AI Agent Active panel over isolated Spectator display.
    await click(page.locator('.agent-live-panel').getByRole('button', { name: 'Approve', exact: true }), 1400);

    // 4. Expand the 5-row redacted audit feed.
    await click(page.locator('.agent-actions-details > summary'), 2300);

    // 5. Human clicks Take over -> instant amber emergency kill switch + held inputs released.
    await click(page.locator('.agent-live-panel').getByRole('button', { name: 'Take over', exact: true }), 2200);
  });
}

async function shootMcp(browser, base) {
  const size = { width: 1280, height: 720 };
  for (const theme of ['dark', 'light']) {
    const dir = path.join(out, 'mcp', theme);
    fs.rmSync(dir, { recursive: true, force: true });
    fs.mkdirSync(dir, { recursive: true });
    const state = { scene: idle };
    const { context, page, errors } = await open(browser, base, { ...size, scale: 1, theme }, state);
    // Subtle crisp pointer rendered into the captured library so both agent & human motion read clearly.
    await context.addInitScript(() => {
      const dot = document.createElement('div');
      dot.id = 'mcp-demo-pointer';
      dot.style.cssText = 'position:fixed;left:-40px;top:-40px;width:20px;height:20px;margin:-10px 0 0 -10px;border-radius:50%;'
        + 'background:rgba(45,212,191,.30);border:2px solid #2dd4bf;box-shadow:0 1px 6px rgba(0,0,0,.45);'
        + 'pointer-events:none;z-index:2147483647;will-change:left,top,transform,border-color,background';
      const place = () => document.body && !dot.isConnected && document.body.append(dot);
      window.__mcpSetPointer = (x, y, mode = 'agent', down = false) => {
        place();
        dot.style.left = `${x}px`;
        dot.style.top = `${y}px`;
        if (mode === 'human') {
          dot.style.borderColor = '#fbbf24';
          dot.style.background = 'rgba(251,191,36,.34)';
        } else {
          dot.style.borderColor = '#2dd4bf';
          dot.style.background = 'rgba(45,212,191,.30)';
        }
        dot.style.transform = down ? 'scale(.72)' : 'scale(1)';
      };
      document.addEventListener('DOMContentLoaded', place);
      place();
    });
    await page.goto(`${base}/library`);
    await page.waitForLoadState('networkidle');
    await page.addStyleTag({ content: film.HIDE_VERSION });
    await page.waitForTimeout(500);

    const search = page.locator('input[type="search"]').first();
    await search.waitFor({ state: 'visible' });
    const searchBox = await search.boundingBox();
    if (!searchBox) throw new Error('mcp: library search box not found');
    const searchPt = { x: searchBox.x + searchBox.width * 0.42, y: searchBox.y + searchBox.height / 2 };

    const entries = [];
    const snap = async (phase, durationMs) => {
      const name = `frame-${String(entries.length).padStart(4, '0')}.png`;
      await page.screenshot({ path: path.join(dir, name), type: 'png' });
      entries.push({ file: name, phase, duration_ms: durationMs });
    };
    const setPtr = async (x, y, mode = 'agent', down = false) => {
      await page.evaluate(([px, py, m, d]) => window.__mcpSetPointer(px, py, m, d), [x, y, mode, down]);
    };

    // 1. Idle / agent active on full 14-game library.
    await setPtr(260, 440, 'agent', false);
    await snap('active_idle', 400);
    await snap('active_idle', 400);

    // 2. Agent pointer glides to the search box (smooth cubic ease).
    const startPt = { x: 260, y: 440 };
    const glideSteps = 10;
    for (let i = 1; i <= glideSteps; i++) {
      const t = i / glideSteps;
      const e = t * t * (3 - 2 * t);
      await setPtr(startPt.x + (searchPt.x - startPt.x) * e, startPt.y + (searchPt.y - startPt.y) * e, 'agent', false);
      await snap('agent_glide_search', 100);
    }

    // 3. Click search box.
    await setPtr(searchPt.x, searchPt.y, 'agent', true);
    await search.click();
    await snap('agent_click_search', 150);
    await setPtr(searchPt.x, searchPt.y, 'agent', false);
    await snap('agent_focus_search', 200);

    // 4. Type "Redline" one character at a time.
    for (const ch of 'Redline') {
      await page.keyboard.type(ch);
      await page.waitForTimeout(90);
      await snap(`agent_type_${ch.toLowerCase()}`, 140);
    }
    await page.waitForTimeout(300);
    await snap('agent_filtered', 450);

    // Locate filtered Redline card for the human takeover glide.
    const redlineCard = page.locator('a:has-text("Redline"), button:has-text("Redline"), [href*="redline"]').first();
    const cardBox = await redlineCard.boundingBox();
    const targetPt = cardBox
      ? { x: cardBox.x + cardBox.width / 2, y: cardBox.y + cardBox.height * 0.48 }
      : { x: 460, y: 310 };

    // 5. Hold while agent opens the Actions feed (composited in desktop-ui).
    await snap('agent_actions_open', 450);
    await snap('agent_actions_open', 450);
    await snap('agent_actions_open', 450);

    // 6. Human moves pointer -> immediate amber preemption!
    const preSteps = 8;
    for (let i = 1; i <= preSteps; i++) {
      const t = i / preSteps;
      const e = t * t * (3 - 2 * t);
      await setPtr(searchPt.x + (targetPt.x - searchPt.x) * e, searchPt.y + (targetPt.y - searchPt.y) * e, 'human', false);
      await snap(i === 1 ? 'human_takeover_start' : 'human_glide_redline', 120);
    }

    // 7. Human rests over Redline while paused countdown ticks down.
    for (let i = 0; i < 6; i++) {
      await snap('human_paused_hold', 420);
    }

    fs.writeFileSync(path.join(dir, 'timeline.json'), `${JSON.stringify({ width: size.width, height: size.height, theme, frames: entries }, null, 2)}\n`);
    await context.close();
    if (errors.length) throw new Error(`mcp (${theme}): ${errors.join('; ')}`);
    console.log(`Wrote ${entries.length} MCP frames to ${dir}`);
  }
}

(async () => {
  const { base, browser, close } = await film.serve();
  try {
    if (what === 'all' || what === 'stills') await shootStills(browser, base);
    if (what === 'all' || what === 'browser') await shootBrowser(browser, base);
    if (what === 'all' || what === 'tour') await shootTour(browser, base);
    if (what === 'all' || what === 'mcp-demo') await shootMcpDemo(browser, base);
    if (what === 'mcp') await shootMcp(browser, base);
  } finally {
    await close();
  }
})().catch((error) => {
  console.error(error);
  process.exit(1);
});
