import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { createTestServer } from './test-server.mjs';

globalThis.location = new URL('http://localhost/');
globalThis.window = new EventTarget();

const server = await createTestServer();
const { render } = await server.ssrLoadModule('svelte/server');
const statsLib = await server.ssrLoadModule('/src/lib/webrtc/stats.ts');
const AgentActiveOverlay = (await server.ssrLoadModule('/src/work/AgentActiveOverlay.svelte')).default;
const WorkDiagnosticsCard = (await server.ssrLoadModule('/src/work/WorkDiagnosticsCard.svelte')).default;
const ActiveSessionPanel = (await server.ssrLoadModule('/src/components/workstations/ActiveSessionPanel.svelte')).default;

const AGENT_TOKENS = [
  '--agent-active-border',
  '--agent-active-fill',
  '--agent-active-rim',
  '--agent-active-ink',
  '--agent-paused-border',
  '--agent-paused-fill',
  '--agent-paused-rim',
  '--agent-paused-ink',
];

test('zero-blur AI Agent Active tokens exist in light, dark, system-dark and high-contrast blocks', () => {
  const tokensCss = readFileSync(new URL('./src/styles/tokens.css', import.meta.url), 'utf8');
  for (const token of AGENT_TOKENS) {
    assert.match(tokensCss, new RegExp(`${token}:\\s*#[0-9a-f]{6};`, 'i'), `${token} must be an opaque #rrggbb color`);
  }
  assert.match(tokensCss, /@media \(prefers-contrast: more\)[\s\S]*--agent-active-fill:\s*#000000/);
  assert.match(tokensCss, /@media \(prefers-contrast: more\)[\s\S]*--agent-paused-fill:\s*#000000/);
});

test('AgentActiveOverlay renders zero-blur perimeter border, non-auto-hiding mount, and caps mini-feed at last 5', () => {
  // Hidden when null or neither active nor paused.
  assert.equal(render(AgentActiveOverlay, { props: { agent: null } }).body.replace(/<!--[\s\S]*?-->/g, '').trim(), '');
  assert.equal(
    render(AgentActiveOverlay, {
      props: { agent: { active: false, paused: false, hotkey: 'Ctrl+Alt+Shift+A', recent_actions: [] } },
    }).body.replace(/<!--[\s\S]*?-->/g, '').trim(),
    '',
  );

  const actions = Array.from({ length: 8 }, (_, idx) => ({
    timestamp_ms: Date.UTC(2026, 11, 19, 12, 0, idx),
    tool: `mcp_${idx}`,
    summary: `Step ${idx}`,
    outcome: idx === 7 ? 'ok' : 'done',
  }));

  const activeHtml = render(AgentActiveOverlay, {
    props: {
      agent: { active: true, paused: false, hotkey: 'Ctrl+Alt+K', recent_actions: actions },
      onpause: () => {},
      ontakeover: () => {},
    },
  }).body;
  assert.match(activeHtml, /agent-perimeter/);
  assert.match(activeHtml, /AI AGENT ACTIVE — Press Ctrl\+Alt\+K to take over/);
  assert.match(activeHtml, />[\s]*Pause[\s]*</);
  assert.match(activeHtml, />[\s]*Take over[\s]*</);
  assert.match(activeHtml, /Last 5/);

  const pausedHtml = render(AgentActiveOverlay, {
    props: {
      agent: { active: false, paused: true, hotkey: 'Ctrl+Alt+K', recent_actions: actions.slice(-2) },
      onpause: () => {},
      ontakeover: () => {},
    },
  }).body;
  assert.match(pausedHtml, /agent-perimeter[^>]*paused/);
  assert.match(pausedHtml, /AI AGENT PAUSED — Press Ctrl\+Alt\+K to take over/);
  assert.doesNotMatch(pausedHtml, />[\s]*Pause[\s]*</);
  assert.match(pausedHtml, />[\s]*Take over[\s]*</);
  assert.match(pausedHtml, /Last 2/);

  // Source guards: zero blur, pointer-events: none on perimeter, mounted independently of barVisible in Work.svelte.
  const overlaySrc = readFileSync(new URL('./src/work/AgentActiveOverlay.svelte', import.meta.url), 'utf8');
  assert.match(overlaySrc, /\.agent-perimeter\s*\{[^}]*pointer-events:\s*none;[^}]*border:\s*2px solid var\(--agent-active-border\);/);
  assert.doesNotMatch(overlaySrc, /backdrop-filter\s*:/i);
  assert.match(overlaySrc, /\.slice\(-5\)/);

  const workSrc = readFileSync(new URL('./src/work/Work.svelte', import.meta.url), 'utf8');
  const stageSlice = workSrc.slice(workSrc.indexOf('class="stream-stage"'), workSrc.indexOf('<WorkToolbar'));
  assert.match(stageSlice, /<AgentActiveOverlay/, 'AgentActiveOverlay must mount inside .stream-stage before/outside WorkToolbar');
  assert.doesNotMatch(stageSlice, /barVisible/, 'AgentActiveOverlay must never depend on barVisible auto-hide');
});

test('webrtc stats computes delta lossPercent, jitterMs, decodeMs, framesDropped, chroma, refreshHz and null fallbacks', () => {
  const mkReport = ({
    bytes = 0,
    frames = 0,
    lost = 0,
    received = 0,
    dropped = 0,
    decodeTime = 0,
    jitter = undefined,
    fps = undefined,
    fmtp = '',
    rtt = 0.008,
    chroma = undefined,
    refreshHz = undefined,
  }) =>
    new Map([
      [
        'v',
        {
          type: 'inbound-rtp',
          kind: 'video',
          codecId: 'c',
          bytesReceived: bytes,
          framesDecoded: frames,
          frameWidth: 2560,
          frameHeight: 1440,
          packetsLost: lost,
          packetsReceived: received,
          framesDropped: dropped,
          totalDecodeTime: decodeTime,
          ...(jitter !== undefined ? { jitter } : {}),
          ...(fps !== undefined ? { framesPerSecond: fps } : {}),
          ...(chroma !== undefined ? { chroma } : {}),
          ...(refreshHz !== undefined ? { refreshHz } : {}),
        },
      ],
      ['c', { type: 'codec', id: 'c', mimeType: 'video/AV1', sdpFmtpLine: fmtp }],
      ['p', { type: 'candidate-pair', state: 'succeeded', nominated: true, currentRoundTripTime: rtt }],
    ]);

  const first = statsLib.readStats(
    mkReport({
      bytes: 1_000_000,
      frames: 100,
      lost: 2,
      received: 98,
      dropped: 1,
      decodeTime: 0.5,
      jitter: 0.0035,
      fmtp: 'profile-id=1; chroma=444',
      refreshHz: 120,
    }),
    null,
    1000,
  );
  assert.equal(first.stats.lossPercent, null);
  assert.equal(first.stats.decodeMs, null);
  assert.equal(first.stats.framesDropped, null);
  assert.equal(first.stats.jitterMs, 3.5);
  assert.equal(first.stats.chroma, '4:4:4');
  assert.equal(first.stats.refreshHz, 120);

  // 1s later: 5 lost + 95 received = 5.0% loss, 3 dropped, 0.24s decode / 60 frames = 4.0ms/frame.
  const second = statsLib.readStats(
    mkReport({
      bytes: 3_500_000,
      frames: 160,
      lost: 7,
      received: 193,
      dropped: 4,
      decodeTime: 0.74,
      jitter: 0.002,
      fmtp: 'profile-id=1; chroma=444',
      refreshHz: 120,
    }),
    first.look,
    2000,
  );
  assert.equal(second.stats.fps, 60);
  assert.equal(second.stats.mbps, 20);
  assert.equal(second.stats.lossPercent, 5);
  assert.equal(second.stats.framesDropped, 3);
  assert.ok(Math.abs(second.stats.decodeMs - 4.0) < 1e-6);
  assert.equal(second.stats.jitterMs, 2);
  assert.equal(second.stats.chroma, '4:4:4');
  assert.equal(second.stats.refreshHz, 120);

  // Counter reset (stream restart) yields null deltas instead of negative numbers.
  const reset = statsLib.readStats(
    mkReport({ bytes: 1000, frames: 2, lost: 0, received: 5, dropped: 0, decodeTime: 0.01 }),
    second.look,
    3000,
  );
  assert.equal(reset.stats.lossPercent, null);
  assert.equal(reset.stats.decodeMs, null);
  assert.equal(reset.stats.framesDropped, null);

  // Browser omitting optional stats falls back cleanly to null.
  const sparse = new Map([
    ['v', { type: 'inbound-rtp', kind: 'video', codecId: 'c', bytesReceived: 500, framesDecoded: 10 }],
    ['c', { type: 'codec', id: 'c', mimeType: 'video/VP9' }],
  ]);
  const sparseRes = statsLib.readStats(sparse, null, 4000);
  assert.equal(sparseRes.stats.lossPercent, null);
  assert.equal(sparseRes.stats.jitterMs, null);
  assert.equal(sparseRes.stats.decodeMs, null);
  assert.equal(sparseRes.stats.framesDropped, null);
  assert.equal(sparseRes.stats.chroma, null);
  assert.equal(sparseRes.stats.refreshHz, null);
});

test('WorkDiagnosticsCard renders expanded metrics, null dashes, and capability-gated recovery buttons', () => {
  const fullHtml = render(WorkDiagnosticsCard, {
    props: {
      items: [],
      stats: {
        fps: 60,
        mbps: 18.4,
        rttMs: 9,
        codec: 'AV1',
        width: 1920,
        height: 1080,
        lossPercent: 1.2,
        jitterMs: 2.3,
        decodeMs: 4.5,
        framesDropped: 2,
        chroma: '4:4:4',
        refreshHz: 120,
      },
      onclose: () => {},
      onretrystream: () => {},
      onfallbackhevc: () => {},
      canFallbackHevc: true,
      onresetdisplay: () => {},
      canResetDisplay: true,
    },
  }).body;
  for (const label of ['Loss %', 'Decode/Render', 'Chroma', 'Hz', '1.2%', '4.5 ms', '4:4:4', '120 Hz', '2.3 ms jitter', '2 dropped']) {
    assert.ok(fullHtml.includes(label), `expected ${label}`);
  }
  for (const btn of ['Retry stream', 'Fallback to HEVC', 'Reset virtual display']) {
    assert.ok(fullHtml.includes(btn), `expected button ${btn}`);
  }

  const gatedHtml = render(WorkDiagnosticsCard, {
    props: {
      items: [],
      stats: {
        fps: null,
        mbps: null,
        rttMs: null,
        codec: 'H265',
        width: 0,
        height: 0,
        lossPercent: null,
        jitterMs: null,
        decodeMs: null,
        framesDropped: null,
        chroma: null,
        refreshHz: null,
      },
      onclose: () => {},
      onretrystream: () => {},
      onfallbackhevc: () => {},
      canFallbackHevc: false,
      onresetdisplay: () => {},
      canResetDisplay: false,
    },
  }).body;
  assert.match(gatedHtml, /Retry stream/);
  assert.doesNotMatch(gatedHtml, /Fallback to HEVC/);
  assert.doesNotMatch(gatedHtml, /Reset virtual display/);
  assert.ok((gatedHtml.match(/–/g) ?? []).length >= 6);
});

test('ActiveSessionPanel renders paused agent state cleanly without pause button and Overview exposes 1-click Open Work CTA', () => {
  const pausedHtml = render(ActiveSessionPanel, {
    props: {
      session: {
        generation: 9,
        phase: 'active',
        presentation: 'desktop',
        controller: { id: 'c1', name: 'Desk', role: 'controller', path: 'lan' },
        viewers: [],
        affected_apps: [],
        agent: {
          active: false,
          paused: true,
          hotkey: 'Ctrl+Alt+Shift+A',
          recent_actions: [
            { timestamp_ms: 1734360000000, tool: 'click', summary: 'Clicked Apply', outcome: 'paused' },
          ],
        },
      },
      ondisconnectcontroller: () => {},
      onremoveviewer: () => {},
      onrevokeviewer: () => {},
      onemergencydisconnect: () => {},
      onrestart: () => {},
      onend: () => {},
      onpauseagent: () => {},
      ontakeoveragent: () => {},
    },
  }).body;
  assert.match(pausedHtml, /AI Agent Paused/);
  assert.doesNotMatch(pausedHtml, /Pause agent/);
  assert.match(pausedHtml, /Take over/);
  assert.match(pausedHtml, /Clicked Apply/);

  const overviewSrc = readFileSync(new URL('./src/pages/Overview.svelte', import.meta.url), 'utf8');
  assert.match(overviewSrc, /href="\/work"/);
  assert.match(overviewSrc, /Open Work/);
  assert.match(overviewSrc, /workOverview\.readiness === 'ready'/);
  assert.match(overviewSrc, /workOverview\.phase === 'active'/);
  assert.match(overviewSrc, /workOverview\.phase === 'detached'/);
  assert.match(overviewSrc, /workOverview\.agent\.awaiting_approval/);
  assert.match(overviewSrc, /AI Agent Awaiting Approval/);
  assert.match(overviewSrc, /Approve \/ Deny/);
  assert.match(overviewSrc, /AI Agent Active/);
  assert.match(overviewSrc, /Pause \/ Take over/);
});

test('Overview renders AI Agent Awaiting Approval status and Approve / Deny link when awaiting_approval is true', async () => {
  const sessionMod = await server.ssrLoadModule('/src/lib/session.svelte.ts');
  const Overview = (await server.ssrLoadModule('/src/pages/Overview.svelte')).default;
  const previous = sessionMod.session.metadata;
  try {
    sessionMod.session.metadata = {
      version: '8.0.0',
      host_name: 'Studio PC',
      pc_address: '127.0.0.1',
      pc_addresses: [],
      paired_devices: 1,
      enable_pairing: false,
      warnings: [],
      encoder_status: { state: 'ready', h264: true },
      capture_status: { displays: [{ display_name: 'DISPLAY1' }], virtual_display_configured: true },
      virtual_display: { capable: true, ready: true },
      audio_enabled: true,
      features: {},
      workstation: {
        enabled: true,
        readiness: 'ready',
        phase: 'active',
        controller: 'Work Laptop',
        viewers: [],
        viewer_count: 0,
        agent: {
          active: false,
          paused: false,
          awaiting_approval: true,
          killed: false,
          hotkey: 'Ctrl+Alt+Esc',
          takeover_hotkey_registered: true,
          recent_actions: [],
        },
      },
    };
    const html = render(Overview).body;
    assert.match(html, /AI Agent Awaiting Approval/);
    assert.match(html, /Approve \/ Deny/);
    assert.match(html, /agent-pill[^>]*paused/);
  } finally {
    sessionMod.session.metadata = previous;
  }
});
