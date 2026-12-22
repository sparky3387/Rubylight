import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { after, before, test } from 'node:test';
import { compile, parse } from 'svelte/compiler';
import ts from 'typescript';
import { installMiniDom } from './test-dom.mjs';
import { createTestServer } from './test-server.mjs';

globalThis.location = new URL('https://192.168.4.69:47991/play/');
globalThis.window = new EventTarget();

let server;
let render;
let playPicture;
let gamepadLoop;
let workLib;
let guestLib;
let mcpConfig;
let statsLib;
let PlayDock;
let PlayStatsCapsule;
let PrivacyCurtainControl;
let LiveCommandStage;
let AgentActiveOverlay;
let McpSetupCard;

before(async () => {
  server = await createTestServer();
  ({ render } = await server.ssrLoadModule('svelte/server'));
  playPicture = await server.ssrLoadModule('/src/play/play-picture.ts');
  gamepadLoop = await server.ssrLoadModule('/src/lib/webrtc/gamepad-loop.ts');
  workLib = await server.ssrLoadModule('/src/lib/webrtc/work.ts');
  guestLib = await server.ssrLoadModule('/src/lib/webrtc/guest.ts');
  mcpConfig = await server.ssrLoadModule('/src/components/settings/mcp-config.ts');
  statsLib = await server.ssrLoadModule('/src/lib/webrtc/stats.ts');
  PlayDock = (await server.ssrLoadModule('/src/play/PlayDock.svelte')).default;
  PlayStatsCapsule = (await server.ssrLoadModule('/src/play/PlayStatsCapsule.svelte')).default;
  PrivacyCurtainControl = (await server.ssrLoadModule('/src/components/overview/PrivacyCurtainControl.svelte')).default;
  LiveCommandStage = (await server.ssrLoadModule('/src/components/overview/LiveCommandStage.svelte')).default;
  AgentActiveOverlay = (await server.ssrLoadModule('/src/work/AgentActiveOverlay.svelte')).default;
  McpSetupCard = (await server.ssrLoadModule('/src/components/settings/McpSetupCard.svelte')).default;
});

after(() => server?.close());

const src = (rel) => readFileSync(new URL(rel, import.meta.url), 'utf8');

function memoryStorage() {
  const map = new Map();
  return {
    map,
    getItem: (k) => map.get(k) ?? null,
    setItem: (k, v) => map.set(k, String(v)),
    removeItem: (k) => map.delete(k),
  };
}

// ---------- 1. Live Privacy Curtain Control ----------

test('api.privacyCurtain exposes status, setMode and dismiss endpoints with live stage and DisplaysPanel UI', () => {
  const apiSrc = src('./src/lib/api.ts');
  assert.match(apiSrc, /privacyCurtain:\s*\{[\s\S]*?'\/api\/privacy-curtain'[\s\S]*?'\/api\/privacy-curtain\/mode'[\s\S]*?'\/api\/privacy-curtain\/dismiss'/);

  // Hidden when null or neither active nor toggleable.
  assert.equal(render(PrivacyCurtainControl, { props: { curtain: null } }).body.replace(/<!--[\s\S]*?-->/g, '').trim(), '');
  assert.equal(
    render(PrivacyCurtainControl, {
      props: {
        curtain: { status: true, mode: 'off', active: false, emergency_dismissed: false, can_toggle: false, monitors_covered: 0 },
      },
    }).body.replace(/<!--[\s\S]*?-->/g, '').trim(),
    '',
  );

  // Toggleable off state shows Off / Blank / Poster without emergency Dismiss.
  const idleHtml = render(PrivacyCurtainControl, {
    props: {
      curtain: { status: true, mode: 'off', active: false, emergency_dismissed: false, can_toggle: true, monitors_covered: 0 },
    },
  }).body;
  assert.match(idleHtml, /aria-label="Privacy curtain"/);
  for (const label of ['Off', 'Blank', 'Poster']) assert.ok(idleHtml.includes(`>${label}<`), label);
  assert.doesNotMatch(idleHtml, />Dismiss</);

  // Active state shows emergency Dismiss and covered display count.
  const activeCurtain = { status: true, mode: 'blank', active: true, emergency_dismissed: false, can_toggle: true, monitors_covered: 2 };
  const activeHtml = render(PrivacyCurtainControl, { props: { curtain: activeCurtain } }).body;
  assert.match(activeHtml, /2 displays/);
  assert.match(activeHtml, />Dismiss</);

  // LiveCommandStage mounts PrivacyCurtainControl with zero backdrop-filter.
  const stageStream = {
    uuid: 'pixel', device_name: 'Pixel 9', role: 'stream', state: 'RUNNING', encoder: 'amf', warnings: [],
    width: 1920, height: 1080, fps: 60, video_format: 1, hdr: false, vrr: false, encoder_bitrate_kbps: 20_000,
    pyrowave_minimum_kbps: null, pyrowave_recommended_kbps: null, audio_channels: 2, frames_sent: 10, bytes_sent: 10,
    idr_requests: 0, uptime_seconds: 60,
    performance: {
      fps: 60, bitrate_mbps: 18, encode_mean_ms: 2, encode_p95_ms: 2.5, encode_p99_ms: 3,
      host_processing_mean_ms: 3, host_processing_p95_ms: 4, host_processing_p99_ms: 5, host_processing_max_ms: 6,
      frame_age_mean_ms: 1, frame_age_p95_ms: 2, present_to_send_mean_ms: 3, send_interval_p99_ms: 8, sample_frames: 60,
      history: [],
    },
  };
  const stageHtml = render(LiveCommandStage, {
    props: { streams: [stageStream], curtain: activeCurtain, ondisconnect() {} },
  }).body;
  assert.match(stageHtml, /aria-label="Privacy curtain"/);
  assert.match(stageHtml, />Dismiss</);

  const curtainSrc = src('./src/components/overview/PrivacyCurtainControl.svelte');
  const curtainNoComments = curtainSrc.replace(/\/\*[\s\S]*?\*\/|<!--[\s\S]*?-->|^\s*\/\/.*$/gm, '');
  assert.doesNotMatch(curtainNoComments, /backdrop-filter|blur\(/i);
  assert.match(curtainSrc, /min-height:\s*var\(--control-height\)/);

  const displaysSrc = src('./src/components/maintenance/DisplaysPanel.svelte');
  assert.match(displaysSrc, /api\.privacyCurtain\.status\(\)/);
  assert.match(displaysSrc, /api\.privacyCurtain\.dismiss\(\)/);
  assert.match(displaysSrc, /Dismiss privacy curtain/);
});

// ---------- 2. /play Resolution & Frame Rate Picker + Volume & /guest Volume + Stats ----------

test('/play size/rate helpers derive 720p-4K & 30-120 fps options and persist to CHOICE_KEY', () => {
  const options = [
    { codec: 'hevc', width: 1280, height: 720, frameRates: [30, 60, 120], bitrateKbps: 10_000 },
    { codec: 'hevc', width: 1920, height: 1080, frameRates: [30, 60, 120], bitrateKbps: 20_000 },
    { codec: 'hevc', width: 2560, height: 1440, frameRates: [30, 60, 120], bitrateKbps: 35_000 },
    { codec: 'hevc', width: 3840, height: 2160, frameRates: [30, 60], bitrateKbps: 60_000 },
    { codec: 'h264', width: 1920, height: 1080, frameRates: [30, 60], bitrateKbps: 20_000 },
  ];

  const sizes = playPicture.sizeOptionsFor(options, 'hevc');
  assert.deepEqual(sizes.map((s) => s.label), ['720p', '1080p', '1440p', '4K']);
  assert.deepEqual(sizes.map((s) => s.id), ['1280x720', '1920x1080', '2560x1440', '3840x2160']);

  const rates1080 = playPicture.rateOptionsFor(options, { codec: 'hevc', width: 1920, height: 1080, fps: 60 });
  assert.deepEqual(rates1080, [
    { fps: 30, label: '30 fps' },
    { fps: 60, label: '60 fps' },
    { fps: 120, label: '120 fps' },
  ]);

  // Moving from 1080p120 to 4K drops cleanly to 4K60 (highest <= 120).
  const switched4k = playPicture.chooseSize(options, { codec: 'hevc', width: 1920, height: 1080, fps: 120 }, 3840, 2160);
  assert.deepEqual(switched4k, { codec: 'hevc', width: 3840, height: 2160, fps: 60 });

  // Rate switch keeps active resolution and codec.
  const switched120 = playPicture.chooseRate(options, { codec: 'hevc', width: 2560, height: 1440, fps: 60 }, 120);
  assert.deepEqual(switched120, { codec: 'hevc', width: 2560, height: 1440, fps: 120 });

  // Persistence round-trip to CHOICE_KEY and corrupt-entry rejection.
  const store = memoryStorage();
  assert.equal(playPicture.CHOICE_KEY, 'rubylight.play.picture');
  playPicture.saveChoice(switched120, store);
  assert.deepEqual(playPicture.loadSavedChoice(store), switched120);
  store.setItem(playPicture.CHOICE_KEY, '{invalid');
  assert.equal(playPicture.loadSavedChoice(store), null);
  store.setItem(playPicture.CHOICE_KEY, JSON.stringify({ codec: 'vp9', width: 1920, height: 1080, fps: 60 }));
  assert.equal(playPicture.loadSavedChoice(store), null);

  // Volume clamping & stepping.
  assert.equal(playPicture.stepVolume(0.5, 0.05), 0.55);
  assert.equal(playPicture.stepVolume(0.02, -0.05), 0);
  assert.equal(playPicture.stepVolume(0.98, 0.05), 1);

  // PlayDock renders TV/D-pad-navigable Resolution, Frame rate, Codec pills and Volume slider.
  const dockHtml = render(PlayDock, {
    props: {
      title: 'Skybound',
      picture: 'HEVC · 1440p120',
      codecs: [{ id: 'hevc', name: 'HEVC' }, { id: 'av1', name: 'AV1' }],
      codec: 'hevc',
      sizes,
      size: '2560x1440',
      rates: rates1080,
      rate: 120,
      muted: false,
      volume: 0.75,
      stats: true,
      fullscreen: false,
      canFullscreen: true,
      source: 'xbox',
      onresume() {},
      oncodec() {},
      onsize() {},
      onrate() {},
      onvolume() {},
      onfullscreen() {},
      onmute() {},
      onstats() {},
      ondisconnect() {},
      onquit() {},
    },
  }).body;
  assert.match(dockHtml, /aria-label="Resolution"/);
  assert.match(dockHtml, /aria-label="Frame rate"/);
  assert.match(dockHtml, />720p</);
  assert.match(dockHtml, />1080p</);
  assert.match(dockHtml, />1440p</);
  assert.match(dockHtml, />4K</);
  assert.match(dockHtml, />30 fps</);
  assert.match(dockHtml, />120 fps</);
  assert.match(dockHtml, /type="range"[^>]*data-nav[^>]*aria-label="Stream volume"/);
  assert.match(dockHtml, /75%/);
});

test('/guest exposes Volume slider synchronized with Mute, Stats toggle using PlayStatsCapsule, and GuestStream.stats()', async () => {
  const guestSrc = src('./src/guest/Guest.svelte');
  assert.match(guestSrc, /import PlayStatsCapsule from '\.\.\/play\/PlayStatsCapsule\.svelte'/);
  assert.match(guestSrc, /import \{[^}]*readStats[^}]*formatStreamDiagnostics|import \{[^}]*formatStreamDiagnostics[^}]*readStats/);
  assert.match(guestSrc, /<PlayStatsCapsule \{stats\} codec=\{codecLabel\}[^>]*\/>/);
  assert.match(guestSrc, /type="range"[\s\S]*?aria-label="Stream volume"/);
  assert.match(guestSrc, /onclick=\{toggleStats\}>Stats</);
  assert.match(guestSrc, /Copy diagnostics/);
  assert.doesNotMatch(guestSrc, /backdrop-filter/);

  // GuestStream.stats() delegates to pc.getStats() when live and returns null when closed.
  const fakeReport = new Map([['v', { type: 'inbound-rtp', kind: 'video' }]]);
  const stream = Object.create(guestLib.GuestStream.prototype);
  Object.assign(stream, { over: false, pc: { getStats: async () => fakeReport } });
  assert.equal(await stream.stats(), fakeReport);
  stream.over = true;
  assert.equal(await stream.stats(), null);
});

// ---------- 3. On-demand rAF Gamepad Polling & Idle Stop ----------

test('gamepad loop helpers and Play/Guest stop rAF cleanly when no pads (or Back key) are active', () => {
  assert.equal(gamepadLoop.countConnectedPads({ getGamepads: () => [] }), 0);
  assert.equal(gamepadLoop.countConnectedPads({ getGamepads: () => [null, null] }), 0);
  assert.equal(gamepadLoop.countConnectedPads({ getGamepads: () => [null, { index: 1 }, null, { index: 3 }] }), 2);
  assert.equal(gamepadLoop.countConnectedPads({ getGamepads: () => { throw new Error('blocked'); } }), 0);

  assert.equal(gamepadLoop.shouldPollGamepadLoop(0, false), false);
  assert.equal(gamepadLoop.shouldPollGamepadLoop(1, false), true);
  assert.equal(gamepadLoop.shouldPollGamepadLoop(0, true), true);

  // Play.svelte: no unconditional rAF in onMount; tracks gamepadconnected/disconnected + backKey.
  const playSrc = src('./src/play/Play.svelte');
  const playMount = playSrc.slice(playSrc.indexOf('onMount(() => {'), playSrc.indexOf('onDestroy(() => {'));
  assert.doesNotMatch(playMount, /requestAnimationFrame/, 'Play onMount must not start rAF unconditionally');
  assert.match(playMount, /connectedPads = countConnectedPads\(\);[\s\S]*?syncLoop\(\);/);
  assert.match(playSrc, /ongamepadconnected=\{onGamepadConnected\}/);
  assert.match(playSrc, /ongamepaddisconnected=\{onGamepadDisconnected\}/);
  assert.match(playSrc, /if \(gone \|\| !shouldPollGamepadLoop\(connectedPads, backKey\)\) return;/);
  const playDisconnect = playSrc.slice(playSrc.indexOf('function onGamepadDisconnected()'), playSrc.indexOf('function loop('));
  assert.match(playDisconnect, /pollPads\(pads, now/);
  assert.match(playDisconnect, /syncLoop\(\);/);

  // Guest.svelte: checks connectedPads before starting rAF and emits one release pass on disconnect.
  const guestSrc = src('./src/guest/Guest.svelte');
  assert.match(guestSrc, /ongamepadconnected=\{onGamepadConnected\}/);
  assert.match(guestSrc, /ongamepaddisconnected=\{onGamepadDisconnected\}/);
  assert.match(guestSrc, /if \(gone \|\| stream !== live \|\| connectedPads <= 0\) return;/);
  const guestDisconnect = guestSrc.slice(guestSrc.indexOf('function onGamepadDisconnected()'), guestSrc.indexOf('const syncPointerLock'));
  assert.match(guestDisconnect, /pollPads\(navigator\.getGamepads\?\.\(\) \?\? \[\]/);
  assert.match(guestDisconnect, /syncPadLoop\?\.\(\);/);
});

// ---------- 4. Web /work/ Bug Fixes ----------

test('/work panic shortcut matcher intercepts Ctrl+Alt+Esc and custom agentState.hotkey accurately', () => {
  const key = (overrides) => ({
    ctrlKey: false,
    altKey: false,
    shiftKey: false,
    metaKey: false,
    code: '',
    key: '',
    ...overrides,
  });

  // Default Ctrl+Alt+Esc matches both code='Escape' and key='Escape'.
  assert.equal(workLib.isAgentPanicShortcut(key({ ctrlKey: true, altKey: true, code: 'Escape', key: 'Escape' })), true);
  assert.equal(workLib.isAgentPanicShortcut(key({ ctrlKey: true, altKey: true, code: '', key: 'Escape' })), true);
  // Partial or mismatched modifiers do not match.
  assert.equal(workLib.isAgentPanicShortcut(key({ ctrlKey: true, code: 'Escape', key: 'Escape' })), false);
  assert.equal(workLib.isAgentPanicShortcut(key({ altKey: true, code: 'Escape', key: 'Escape' })), false);
  assert.equal(workLib.isAgentPanicShortcut(key({ ctrlKey: true, altKey: true, shiftKey: true, code: 'Escape', key: 'Escape' })), false);

  // Configured custom hotkey matches alongside default Ctrl+Alt+Esc.
  assert.equal(
    workLib.isAgentPanicShortcut(key({ ctrlKey: true, altKey: true, shiftKey: true, code: 'KeyK', key: 'K' }), 'Ctrl+Alt+Shift+K'),
    true,
  );
  assert.equal(
    workLib.isAgentPanicShortcut(key({ altKey: true, code: 'F12', key: 'F12' }), 'Alt+F12'),
    true,
  );
  assert.equal(
    workLib.isAgentPanicShortcut(key({ ctrlKey: true, altKey: true, code: 'Escape', key: 'Escape' }), 'Alt+F12'),
    true,
    'Ctrl+Alt+Esc always remains active as safety fallback',
  );
  assert.equal(workLib.parseAgentHotkey(''), null);
  assert.equal(workLib.parseAgentHotkey('Ctrl+Alt'), null);

  // Full alias parity with rust/host/stream/src/mcp_bridge.rs parser.
  const aliasCases = [
    ['Ctrl+Alt+Del', { ctrlKey: true, altKey: true, code: 'Delete', key: 'Delete' }],
    ['Ctrl+Alt+PgUp', { ctrlKey: true, altKey: true, code: 'PageUp', key: 'PageUp' }],
    ['Ctrl+Alt+PgDn', { ctrlKey: true, altKey: true, code: 'PageDown', key: 'PageDown' }],
    ['Ctrl+Alt+Ins', { ctrlKey: true, altKey: true, code: 'Insert', key: 'Insert' }],
    ['Ctrl+Alt+Return', { ctrlKey: true, altKey: true, code: 'Enter', key: 'Enter' }],
    ['Ctrl+Alt+Esc', { ctrlKey: true, altKey: true, code: 'Escape', key: 'Escape' }],
    ['Ctrl+Alt+Bksp', { ctrlKey: true, altKey: true, code: 'Backspace', key: 'Backspace' }],
    ['Ctrl+Alt+Left', { ctrlKey: true, altKey: true, code: 'ArrowLeft', key: 'ArrowLeft' }],
    ['Ctrl+Alt+Right', { ctrlKey: true, altKey: true, code: 'ArrowRight', key: 'ArrowRight' }],
    ['Ctrl+Alt+Up', { ctrlKey: true, altKey: true, code: 'ArrowUp', key: 'ArrowUp' }],
    ['Ctrl+Alt+Down', { ctrlKey: true, altKey: true, code: 'ArrowDown', key: 'ArrowDown' }],
    ['Ctrl+Alt+Space', { ctrlKey: true, altKey: true, code: 'Space', key: ' ' }],
    ['Ctrl+Alt+Space', { ctrlKey: true, altKey: true, code: '', key: ' ' }],
    ['Ctrl+Alt+Caps', { ctrlKey: true, altKey: true, code: 'CapsLock', key: 'CapsLock' }],
    ['Ctrl+Alt+PrtSc', { ctrlKey: true, altKey: true, code: 'PrintScreen', key: 'PrintScreen' }],
    ['Ctrl+Menu+Del', { ctrlKey: true, altKey: true, code: 'Delete', key: 'Delete' }],
    ['Win+Shift+F12', { metaKey: true, shiftKey: true, code: 'F12', key: 'F12' }],
  ];
  for (const [spec, ev] of aliasCases) {
    assert.equal(workLib.matchesHotkeySpec(key(ev), spec), true, `expected ${spec} to match ${JSON.stringify(ev)}`);
    assert.equal(workLib.isAgentPanicShortcut(key(ev), spec), true, `expected panic shortcut ${spec}`);
  }
});

test('/work gives takeover_agent independent priority and releases modifiers immediately before async CSRF/POST', () => {
  const workSrc = src('./src/work/Work.svelte');

  const takeoverBody = workSrc.slice(workSrc.indexOf('function handleTakeOverAgent()'), workSrc.indexOf('function handleApproveAgent('));
  assert.ok(
    takeoverBody.indexOf('releaseLocalInput(true);') >= 0 &&
      takeoverBody.indexOf('releaseLocalInput(true);') < takeoverBody.indexOf('sendAgentControlAction('),
    'handleTakeOverAgent must call releaseLocalInput(true) synchronously BEFORE async sendAgentControlAction',
  );

  const pauseBody = workSrc.slice(workSrc.indexOf('function handlePauseAgent()'), workSrc.indexOf('function handleTakeOverAgent()'));
  assert.ok(
    pauseBody.indexOf('releaseHeldInputOnly();') >= 0 &&
      pauseBody.indexOf('releaseHeldInputOnly();') < pauseBody.indexOf('sendAgentControlAction('),
    'handlePauseAgent must call releaseHeldInputOnly() synchronously BEFORE async sendAgentControlAction',
  );

  const denyBody = workSrc.slice(workSrc.indexOf('function handleDenyAgent()'), workSrc.indexOf('function handleResetAgent()'));
  assert.ok(
    denyBody.indexOf('releaseHeldInputOnly();') >= 0 &&
      denyBody.indexOf('releaseHeldInputOnly();') < denyBody.indexOf('sendAgentControlAction('),
    'handleDenyAgent must call releaseHeldInputOnly() synchronously BEFORE async sendAgentControlAction',
  );

  // Independent takeover priority, deduplication, stale-action sequence guard & aborting superseded non-takeover requests.
  const sendBody = workSrc.slice(workSrc.indexOf('async function sendAgentControlAction('), workSrc.indexOf('function startStatsPolling('));
  assert.match(sendBody, /const isTakeover = action === 'takeover_agent'/);
  assert.match(sendBody, /if \(agentTakeoverBusy\) return;/);
  assert.match(sendBody, /activeNonTakeoverController\?\.abort\('superseded-by-takeover'\)/);
  assert.match(sendBody, /const mySeq = \+\+agentActionSeq;/);
  assert.match(sendBody, /if \(!isStillCurrent\(\)\) return;/);
  const approveBody = workSrc.slice(workSrc.indexOf('function handleApproveAgent('), workSrc.indexOf('function handleDenyAgent()'));
  assert.match(approveBody, /function handleApproveAgent\(boundRequestId:\s*string\)/);
  assert.match(approveBody, /agentState\.pending_request_id\?\.trim\(\)\s*!==\s*requestId/);
  assert.match(approveBody, /if \(!requestId\)/);

  // AgentActiveOverlay keeps Take over enabled when busy=true and takeoverBusy=false.
  const busyNonTakeoverHtml = render(AgentActiveOverlay, {
    props: {
      agent: { active: true, paused: false, hotkey: 'Ctrl+Alt+Esc', recent_actions: [] },
      busy: true,
      takeoverBusy: false,
      onpause: () => {},
      ontakeover: () => {},
    },
  }).body;
  assert.match(busyNonTakeoverHtml, /<button[^>]*disabled[^>]*>[\s]*Pause[\s]*<\/button>/);
  assert.doesNotMatch(busyNonTakeoverHtml, /<button[^>]*takeover[^>]*disabled[^>]*>[\s]*Take over/);

  const busyTakeoverHtml = render(AgentActiveOverlay, {
    props: {
      agent: { active: true, paused: false, hotkey: 'Ctrl+Alt+Esc', recent_actions: [] },
      busy: true,
      takeoverBusy: true,
      onpause: () => {},
      ontakeover: () => {},
    },
  }).body;
  assert.match(busyTakeoverHtml, /<button[^>]*takeover[^>]*disabled[^>]*>[\s]*Take over/);
});

test('/work hides Fallback to HEVC, refreshes live stream softly via keyframe, intercepts panic shortcut, and shows Reset when killed', () => {
  const workSrc = src('./src/work/Work.svelte');
  assert.doesNotMatch(workSrc, /handleFallbackHevc|onfallbackhevc/);
  assert.match(workSrc, /canFallbackHevc=\{false\}/);

  // Retry stream uses live keyframe request and never replays a spent grant via attachWorkstation.
  const retryBody = workSrc.slice(workSrc.indexOf('function handleRetryStream()'), workSrc.indexOf('function handleResetDisplay()'));
  assert.match(retryBody, /stream\?\.isSignallingLive\(\)/);
  assert.match(retryBody, /stream\.requestKeyframe\(\)/);
  assert.doesNotMatch(retryBody, /attachWorkstation/);
  assert.match(retryBody, /Re-authorize/);

  // Both global capture keydown and surface key handler intercept panic shortcut before forwarding.
  assert.match(workSrc, /shouldInterceptAgentPanic\(event\)/);
  assert.match(workSrc, /if \(!event\.repeat\) handleTakeOverAgent\(\);/);

  // WorkStream.requestKeyframe sends {"type":"request-keyframe"} over open control channel without closing.
  const sent = [];
  const fakeStream = Object.create(workLib.WorkStream.prototype);
  Object.assign(fakeStream, {
    closed: false,
    sig: { closed: false },
    control: { readyState: 'open', send: (msg) => sent.push(JSON.parse(msg)) },
  });
  assert.equal(fakeStream.isSignallingLive(), true);
  assert.equal(fakeStream.requestKeyframe(), true);
  assert.deepEqual(sent, [{ type: 'request-keyframe' }]);
  fakeStream.sig.closed = true;
  assert.equal(fakeStream.isSignallingLive(), false);
  assert.equal(fakeStream.requestKeyframe(), false);

  // AgentActiveOverlay renders Reset button when agent.killed is true and Work wires reset_agent.
  const killedHtml = render(AgentActiveOverlay, {
    props: {
      agent: { active: false, paused: false, killed: true, hotkey: 'Ctrl+Alt+Esc', recent_actions: [] },
      onreset: () => {},
      ontakeover: () => {},
      onpause: () => {},
    },
  }).body;
  assert.match(killedHtml, />[\s]*Reset[\s]*</);
  assert.doesNotMatch(killedHtml, />[\s]*Take over[\s]*</);
  assert.doesNotMatch(killedHtml, />[\s]*Pause[\s]*</);
  assert.match(workSrc, /'reset_agent'/);
  assert.match(workSrc, /onreset=\{handleResetAgent\}/);
});

// ---------- 5. MCP Computer Use Setup Card ----------

test('McpSetupCard renders exact safe MCP JSON config without --dev or secrets, live status, and quick controls', () => {
  const snippet = mcpConfig.mcpConfigSnippet(true);
  assert.deepEqual(JSON.parse(snippet), {
    mcpServers: {
      rubylight: {
        command: 'rubylight-mcp',
        args: ['--target', 'auto'],
      },
    },
  });
  assert.equal(
    mcpConfig.mcpConfigSnippet(false),
    '{"mcpServers":{"rubylight":{"command":"rubylight-mcp","args":["--target","auto"]}}}',
  );
  assert.doesNotMatch(snippet, /--dev|token|secret|password|192\.168\./i);

  const activeHtml = render(McpSetupCard, {
    props: {
      initialAgent: {
        active: true,
        paused: false,
        awaiting_approval: false,
        killed: false,
        hotkey: 'Ctrl+Alt+Esc',
        recent_actions: [],
      },
    },
  }).body;
  assert.match(activeHtml, /Copy MCP JSON config/);
  assert.match(activeHtml, /rubylight-mcp/);
  assert.match(activeHtml, /--target/);
  assert.match(activeHtml, /Agent active/);
  assert.match(activeHtml, />[\s]*Pause[\s]*</);
  assert.match(activeHtml, />[\s]*Take over[\s]*</);
  assert.match(activeHtml, />[\s]*Reset[\s]*</);
  assert.match(activeHtml, /href="\/workstations"/);
  assert.doesNotMatch(activeHtml, /--dev/);

  const killedHtml = render(McpSetupCard, {
    props: {
      initialAgent: {
        active: false,
        paused: false,
        awaiting_approval: false,
        killed: true,
        hotkey: 'Ctrl+Alt+Esc',
        recent_actions: [],
      },
    },
  }).body;
  assert.match(killedHtml, /Stopped \(takeover\)/);

  const unsavedHtml = render(McpSetupCard, {
    props: { unsaved: true, initialAgent: null },
  }).body;
  assert.match(unsavedHtml, /Save to start bridge/);

  // Settings.svelte renders McpSetupCard inside mcp_computer_use_enabled when enabled.
  const settingsSrc = src('./src/pages/Settings.svelte');
  assert.match(settingsSrc, /import McpSetupCard from '\.\.\/components\/settings\/McpSetupCard\.svelte'/);
  assert.match(settingsSrc, /setting\.key === 'mcp_computer_use_enabled' && flagOn\(values, 'mcp_computer_use_enabled', false\)[\s\S]*?<McpSetupCard/);

  // 8.0 enhancements: Nightjar Desktop vs host bridge clarity, ready-to-copy doctor command, and live hotkey status.
  assert.equal(mcpConfig.MCP_DOCTOR_COMMAND, 'rubylight-mcp --doctor');
  assert.match(activeHtml, /Nightjar Desktop/);
  assert.match(activeHtml, /session, guard, and spectator control/);
  assert.match(activeHtml, /rubylight-mcp --doctor/);
  assert.match(activeHtml, /Copy doctor command/);
  assert.match(activeHtml, /Status unavailable/);

  const registeredHtml = render(McpSetupCard, {
    props: {
      initialAgent: {
        active: false,
        paused: false,
        hotkey: 'Ctrl+Alt+Esc',
        takeover_hotkey_registered: true,
        recent_actions: [],
      },
    },
  }).body;
  assert.match(registeredHtml, /Registered/);

  const unregisteredHtml = render(McpSetupCard, {
    props: {
      initialAgent: {
        active: true,
        paused: false,
        hotkey: 'Ctrl+Alt+Del',
        takeover_hotkey_registered: false,
        recent_actions: [],
      },
    },
  }).body;
  assert.match(unregisteredHtml, /Not registered/);
  assert.match(unregisteredHtml, /Ctrl\+Alt\+Del/);
});

// ---------- 6. /play Manual Mute vs Autoplay Mute Split, Recommended Quality Reset & 1-Click Copy Diagnostics ----------

test('/play splits userMuted vs autoMuted so manual mute survives renegotiation and never shows autoplay banner', () => {
  const initial = { userMuted: false, autoMuted: false, volume: 1, lastNonZeroVolume: 1 };

  // Browser autoplay block sets autoMuted=true and shows banner; key/click unmute clears it.
  const blocked = playPicture.resolveStartAudioState(initial, true);
  assert.equal(blocked.autoMuted, true);
  assert.equal(blocked.userMuted, false);
  assert.equal(playPicture.isEffectivelyMuted(blocked), true);
  assert.equal(playPicture.showAutoplayMutedBanner(blocked), true);

  const unmuted = playPicture.applyAutoplayUnmute(blocked);
  assert.equal(unmuted.autoMuted, false);
  assert.equal(playPicture.isEffectivelyMuted(unmuted), false);
  assert.equal(playPicture.showAutoplayMutedBanner(unmuted), false);

  // Manual toggleMute sets userMuted=true, clears autoMuted, hides autoplay banner, and ignores key/click unmute().
  const manuallyMuted = playPicture.applyToggleMute(unmuted);
  assert.equal(manuallyMuted.userMuted, true);
  assert.equal(manuallyMuted.autoMuted, false);
  assert.equal(playPicture.isEffectivelyMuted(manuallyMuted), true);
  assert.equal(playPicture.showAutoplayMutedBanner(manuallyMuted), false);
  assert.deepEqual(playPicture.applyAutoplayUnmute(manuallyMuted), manuallyMuted);

  // Renegotiating codec/resolution/FPS with gesture/activation preserves userMuted=true!
  const afterRenegotiate = playPicture.resolveStartAudioState(manuallyMuted, false);
  assert.equal(afterRenegotiate.userMuted, true);
  assert.equal(afterRenegotiate.autoMuted, false);
  assert.equal(playPicture.isEffectivelyMuted(afterRenegotiate), true);

  // Clicking Sound while autoplay-muted unmutes directly instead of turning into manual mute.
  const toggledFromAutoplay = playPicture.applyToggleMute(blocked);
  assert.equal(toggledFromAutoplay.userMuted, false);
  assert.equal(toggledFromAutoplay.autoMuted, false);

  // Adjusting volume always clears autoMuted; volume=0 sets userMuted=true and hides autoplay banner.
  const volZero = playPicture.applySetVolume(blocked, 0);
  assert.equal(volZero.userMuted, true);
  assert.equal(volZero.autoMuted, false);
  assert.equal(playPicture.showAutoplayMutedBanner(volZero), false);
  const volHalf = playPicture.applySetVolume(volZero, 0.5);
  assert.equal(volHalf.userMuted, false);
  assert.equal(volHalf.autoMuted, false);
  assert.equal(volHalf.volume, 0.5);

  const playSrc = src('./src/play/Play.svelte');
  assert.match(playSrc, /let userMuted = \$state\(false\);/);
  assert.match(playSrc, /let autoMuted = \$state\(false\);/);
  assert.match(playSrc, /opened\.onmuted = \(\) => \{[\s\S]*?autoMuted = true;/);
  assert.match(playSrc, /\{#if showAutoplayBanner\}[\s\S]*?Sound is off\. Press a key or click to hear it\./);
  assert.doesNotMatch(playSrc, /\{#if muted\}[\s\S]*?Sound is off\. Press a key or click to hear it\./);
});

test('/play Recommended quality reset clears saved override, recalculates default, and renegotiates', () => {
  const store = memoryStorage();
  const custom = { codec: 'h264', width: 1280, height: 720, fps: 30 };
  playPicture.saveChoice(custom, store);
  assert.deepEqual(playPicture.loadSavedChoice(store), custom);
  playPicture.clearSavedChoice(store);
  assert.equal(playPicture.loadSavedChoice(store), null);
  assert.equal(playPicture.choicesEqual(custom, { ...custom }), true);
  assert.equal(playPicture.choicesEqual(custom, { ...custom, fps: 60 }), false);

  const dockHtml = render(PlayDock, {
    props: {
      title: 'Skybound',
      picture: 'H.264 · 720p30',
      codecs: [{ id: 'av1', name: 'AV1' }, { id: 'h264', name: 'H.264' }],
      codec: 'h264',
      recommended: false,
      recommendedPicture: 'AV1 · 1080p60',
      muted: false,
      stats: false,
      fullscreen: false,
      canFullscreen: true,
      source: 'xbox',
      onresume() {},
      oncodec() {},
      onrecommended() {},
      oncopydiagnostics() {},
      onfullscreen() {},
      onmute() {},
      onstats() {},
      ondisconnect() {},
      onquit() {},
    },
  }).body;
  assert.match(dockHtml, /aria-label="Picture quality reset"/);
  assert.match(dockHtml, /Recommended \(AV1 · 1080p60\)/);
  assert.match(dockHtml, /Copy diagnostics/);

  const playSrc = src('./src/play/Play.svelte');
  const resetBody = playSrc.slice(playSrc.indexOf('async function resetToRecommended()'), playSrc.indexOf('async function switchCodec('));
  assert.match(resetBody, /clearSavedChoice\(\);/);
  assert.match(resetBody, /hardwareCodecs\(receivable\)/);
  assert.match(resetBody, /defaultChoice\(options, preferred\)/);
  assert.match(resetBody, /await renegotiate\(\);/);
});

test('1-click Copy diagnostics formats metrics cleanly with ZERO IDs, tokens, or credentials in /play and /guest', () => {
  const full = statsLib.formatStreamDiagnostics({
    stats: {
      fps: 59.9,
      mbps: 18.44,
      rttMs: 4.3,
      codec: 'H265',
      width: 1920,
      height: 1080,
      lossPercent: 0.2,
      jitterMs: 1.5,
      decodeMs: 3.1,
      framesDropped: 0,
      chroma: null,
      refreshHz: 60,
    },
    codec: 'HEVC',
    width: 1920,
    height: 1080,
    fps: 60,
  });
  assert.equal(
    full,
    'Rubylight stream diagnostics | Stream: HEVC 1920×1080 @ 60 fps | FPS: 60 | Bitrate: 18.4 Mbps | RTT: 4 ms | Loss: 0.2% | Decode: 3.1 ms | Dropped: 0',
  );
  assert.doesNotMatch(full, /token|secret|clientId|sessionId|192\.168|http/i);

  const sparse = statsLib.formatStreamDiagnostics({
    stats: null,
    codec: 'h264',
    width: 1280,
    height: 720,
    fps: 30,
  });
  assert.equal(
    sparse,
    'Rubylight stream diagnostics | Stream: H.264 1280×720 @ 30 fps | FPS: – | Bitrate: – Mbps | RTT: – ms',
  );

  const capsuleHtml = render(PlayStatsCapsule, {
    props: { stats: null, codec: 'HEVC · 1080p60', oncopy: () => true },
  }).body;
  assert.match(capsuleHtml, /Copy diagnostics/);
  const capsuleSrc = src('./src/play/PlayStatsCapsule.svelte');
  assert.doesNotMatch(capsuleSrc, /backdrop-filter/);

  const playSrc = src('./src/play/Play.svelte');
  const guestSrc = src('./src/guest/Guest.svelte');
  assert.match(playSrc, /formatStreamDiagnostics\(/);
  assert.match(playSrc, /<PlayStatsCapsule \{stats\} codec=\{picture\} oncopy=\{copyDiagnostics\} \/>/);
  assert.match(guestSrc, /formatStreamDiagnostics\(/);
  assert.match(guestSrc, /<PlayStatsCapsule \{stats\} codec=\{codecLabel\} oncopy=\{copyDiagnostics\} \/>/);
});

test('AgentActiveOverlay remounts Approve button across pending_request_id changes and Work.svelte binds approval strictly to that ID', async (t) => {
  const { doc, MiniElement } = installMiniDom(t);

  const rawOverlay = src('./src/work/AgentActiveOverlay.svelte');
  const internalUrl = new URL('./node_modules/svelte/src/internal/client/index.js', import.meta.url).href;
  const discloseUrl = new URL('./node_modules/svelte/src/internal/disclose-version.js', import.meta.url).href;
  const svelteUrl = new URL('./node_modules/svelte/src/index-client.js', import.meta.url).href;
  const compiledOverlay = compile(rawOverlay, { filename: 'AgentActiveOverlay.svelte', generate: 'client' }).js.code
    .replaceAll("'svelte/internal/client'", JSON.stringify(internalUrl))
    .replaceAll("'svelte/internal/disclose-version'", JSON.stringify(discloseUrl))
    .replaceAll("'svelte'", JSON.stringify(svelteUrl));
  const { default: ClientOverlay } = await import(`data:text/javascript;base64,${Buffer.from(compiledOverlay).toString('base64')}`);
  const svelte = await import(svelteUrl);
  const $ = await import(internalUrl);

  const host = new MiniElement('div');
  doc.body.appendChild(host);
  const receivedIds = [];
  const state = $.proxy({
    agent: {
      active: false,
      paused: false,
      awaiting_approval: true,
      pending_request_id: 'req-a',
      hotkey: 'Ctrl+Alt+Esc',
      recent_actions: [],
    },
  });
  const inst = svelte.mount(ClientOverlay, {
    target: host,
    props: {
      get agent() { return state.agent; },
      onapprove: (requestId) => receivedIds.push(requestId),
      ondeny: () => {},
    },
  });

  try {
    const findApproveBtn = () => host.querySelectorAll('button').find((b) => b.textContent.trim() === 'Approve');

    // 1. Requester A mounts an Approve button bound to req-a.
    const btnA = findApproveBtn();
    assert.ok(btnA, 'Approve button renders when pending_request_id is non-empty');
    assert.equal(btnA.getAttribute('data-request-id'), 'req-a');
    btnA.click();
    assert.deepEqual(receivedIds, ['req-a']);

    // 2. Polling updates pending_request_id from req-a -> req-b: Approve DOM button MUST remount.
    state.agent = { ...state.agent, pending_request_id: 'req-b' };
    svelte.flushSync();
    const btnB = findApproveBtn();
    assert.ok(btnB, 'Approve button renders for replacement requester B');
    assert.notEqual(btnA, btnB, 'Approve DOM button must remount when pending_request_id changes');
    assert.equal(btnA.isConnected, false, 'detached Approve button for req-a cancels in-flight pointer gesture');
    assert.equal(btnB.isConnected, true);
    assert.equal(btnB.getAttribute('data-request-id'), 'req-b');

    // Clicking detached btnA never bubbles to approve req-b, and even invoking btnA's raw
    // delegated handler directly still emits req-a (never mutating to req-b).
    btnA.click();
    assert.deepEqual(receivedIds, ['req-a']);
    const eventsSym = Object.getOwnPropertySymbols(btnA).find((s) => s.description === 'events');
    assert.ok(eventsSym && typeof btnA[eventsSym]?.click === 'function');
    btnA[eventsSym].click();
    assert.deepEqual(receivedIds, ['req-a', 'req-a']);

    // Clicking live btnB emits req-b.
    btnB.click();
    assert.deepEqual(receivedIds, ['req-a', 'req-a', 'req-b']);

    // 3. Missing/blank pending_request_id hides Approve (fail closed) while keeping Deny mounted.
    state.agent = { ...state.agent, pending_request_id: '   ' };
    svelte.flushSync();
    assert.equal(findApproveBtn(), undefined);
    assert.ok(host.querySelectorAll('button').find((b) => b.textContent.trim() === 'Deny'));
  } finally {
    svelte.unmount(inst);
  }

  // 4. Exercise Work.svelte's actual handleApproveAgent: rejects stale req-a after poll moves to req-b.
  const workSrc = src('./src/work/Work.svelte');
  const approveDecl = parse(workSrc, { modern: true }).instance.content.body.find(
    (n) => n.type === 'FunctionDeclaration' && n.id?.name === 'handleApproveAgent',
  );
  assert.ok(approveDecl, 'handleApproveAgent found in Work.svelte');
  const approveJs = ts.transpileModule(workSrc.slice(approveDecl.start, approveDecl.end), {
    compilerOptions: { target: ts.ScriptTarget.ES2022 },
  }).outputText;
  const sentActions = [];
  let currentAgentState = { awaiting_approval: true, pending_request_id: 'req-a' };
  let lastNotice = '';
  const runWorkApprove = Function(
    'getAgentState',
    'setNotice',
    'sendAgentControlAction',
    `let notice = '';
     const run = (boundRequestId) => {
       const agentState = getAgentState();
       ${approveJs}
       handleApproveAgent(boundRequestId);
       setNotice(notice);
     };
     return run;`,
  )(
    () => currentAgentState,
    (msg) => { lastNotice = msg; },
    (action, _ok, _err, reqId) => sentActions.push({ action, reqId }),
  );

  runWorkApprove('req-a');
  assert.deepEqual(sentActions, [{ action: 'approve_agent', reqId: 'req-a' }]);

  // Poll refreshes agentState to req-b: stale req-a fails closed and NEVER substitutes req-b!
  currentAgentState = { awaiting_approval: true, pending_request_id: 'req-b' };
  runWorkApprove('req-a');
  assert.deepEqual(sentActions, [{ action: 'approve_agent', reqId: 'req-a' }]);
  assert.match(lastNotice, /changed before confirmation/i);

  runWorkApprove('req-b');
  assert.deepEqual(sentActions, [
    { action: 'approve_agent', reqId: 'req-a' },
    { action: 'approve_agent', reqId: 'req-b' },
  ]);
});
