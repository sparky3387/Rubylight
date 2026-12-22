// Zero-defect second-pass regression tests (Z8) covering WebRTC races/leaks,
// /work/ input & 401 agent recovery, auth logout handling, and console race/perf guards.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { after, before, test } from 'node:test';
import { createTestServer } from './test-server.mjs';

globalThis.location = new URL('https://workstation.local/');
globalThis.window = new EventTarget();

let server;
let clientMod;
let playMod;
let guestMod;
let workMod;
let signallingMod;
let apiMod;

before(async () => {
  server = await createTestServer();
  clientMod = await server.ssrLoadModule('/src/lib/webrtc/client.ts');
  playMod = await server.ssrLoadModule('/src/lib/webrtc/play.ts');
  guestMod = await server.ssrLoadModule('/src/lib/webrtc/guest.ts');
  workMod = await server.ssrLoadModule('/src/lib/webrtc/work.ts');
  signallingMod = await server.ssrLoadModule('/src/lib/webrtc/signalling.ts');
  apiMod = await server.ssrLoadModule('/src/lib/api.ts');
});

after(() => server?.close());

const readSrc = (rel) => readFileSync(new URL(`./src/${rel}`, import.meta.url), 'utf8');

const ANSWER_SDP = [
  'v=0',
  'm=audio 9 UDP/TLS/RTP/SAVPF 111',
  'a=rtpmap:111 opus/48000/2',
  'a=fmtp:111 minptime=10;useinbandfec=1',
  'm=video 9 UDP/TLS/RTP/SAVPF 96',
  'a=rtpmap:96 H264/90000',
  '',
].join('\r\n');

class FakeSignalSocket {
  static last = null;
  constructor(url, protocols) {
    this.url = url;
    this.protocols = protocols;
    this.protocol = '';
    this.sent = [];
    this.closed = false;
    FakeSignalSocket.last = this;
  }
  send(data) {
    this.sent.push(JSON.parse(data));
  }
  close() {
    this.closed = true;
  }
  open(protocol) {
    this.protocol = protocol;
    this.onopen?.();
  }
  receive(message) {
    this.onmessage?.({ data: JSON.stringify({ version: 2, ...message }) });
  }
  receiveRaw(message) {
    this.onmessage?.({ data: JSON.stringify(message) });
  }
}

class FakeMediaStream {
  constructor() {
    this.tracks = [];
  }
  addTrack(track) {
    this.tracks.push(track);
  }
}

const CAPABILITIES = {
  type: 'capabilities',
  videoModes: [{ width: 1920, height: 1080, frameRates: [60], codecs: ['h264'], defaultBitrateKbps: 20000 }],
  extensions: { input: { label: 'input', version: 1, keyboard: true, mouse: true } },
};

test('ConsoleStream rejects cleanly on disconnect during SDP negotiation without sending a late answer and clears held keys on teardown', async (t) => {
  const prevWs = globalThis.WebSocket;
  const prevPc = globalThis.RTCPeerConnection;
  const prevRtp = globalThis.RTCRtpReceiver;
  const prevMs = globalThis.MediaStream;
  t.after(() => {
    globalThis.WebSocket = prevWs;
    globalThis.RTCPeerConnection = prevPc;
    globalThis.RTCRtpReceiver = prevRtp;
    globalThis.MediaStream = prevMs;
  });

  globalThis.WebSocket = FakeSignalSocket;
  globalThis.MediaStream = FakeMediaStream;
  globalThis.RTCRtpReceiver = { getCapabilities: () => ({ codecs: [{ mimeType: 'video/H264' }], headerExtensions: [] }) };

  let releaseRemoteDesc;
  let closedPc = false;
  globalThis.RTCPeerConnection = class {
    constructor() {
      this.localDescription = null;
      this.connectionState = 'new';
      this.iceConnectionState = 'new';
    }
    setRemoteDescription() {
      return new Promise((resolve) => {
        releaseRemoteDesc = resolve;
      });
    }
    async createAnswer() {
      return { type: 'answer', sdp: ANSWER_SDP };
    }
    async setLocalDescription(desc) {
      this.localDescription = desc;
    }
    close() {
      closedPc = true;
    }
  };

  const connecting = clientMod.ConsoleStream.connect('csrf-1', 'wss://host/api/webrtc/signal');
  const sock = FakeSignalSocket.last;
  sock.open(signallingMod.PROTOCOL);
  sock.receive({ type: 'authenticated' });
  sock.receive(CAPABILITIES);
  const stream = await connecting;

  const video = { srcObject: null, muted: false, play: () => Promise.resolve() };
  const starting = stream.start('1', { codec: 'h264', width: 1920, height: 1080, fps: 60 }, video, () => {});
  // Wait for start-session message to be sent, then send offer.
  await new Promise((r) => setTimeout(r, 0));
  sock.receive({ type: 'offer', sessionId: 7, sdp: 'v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\n' });
  await new Promise((r) => setTimeout(r, 0));
  assert.equal(typeof releaseRemoteDesc, 'function', 'negotiation paused in setRemoteDescription');

  // Disconnect mid-negotiation, then resolve setRemoteDescription.
  stream.disconnect();
  releaseRemoteDesc();
  await assert.rejects(starting, /stopped/i);
  assert.equal(closedPc, true);
  assert.equal(
    sock.sent.some((m) => m.type === 'answer'),
    false,
    'must never send a late WebRTC answer after disconnect',
  );

  // Verify teardown clears Held keys so an unexpected end does not leak into the next stream.
  const sentInputs = [];
  const fakeChannel = { readyState: 'open', bufferedAmount: 0, onclose: null, onopen: null, send: (d) => sentInputs.push(JSON.parse(d)), close() {} };
  Object.assign(stream, {
    pc: { close() {}, onicecandidate: null, ontrack: null, ondatachannel: null },
    input: fakeChannel,
  });
  stream.send({ v: 1, type: 'key', code: 'KeyW', down: true });
  assert.equal(sentInputs.length, 1);
  // Unexpected host end calls teardown() without releaseAll(): held state must still be cleared.
  stream.end('host stopped', false);
  // Attach a new open channel and call releaseAll(): stale KeyW must not be emitted.
  const nextInputs = [];
  Object.assign(stream, {
    input: { readyState: 'open', bufferedAmount: 0, onclose: null, send: (d) => nextInputs.push(JSON.parse(d)), close() {} },
  });
  stream.releaseAll();
  assert.deepEqual(nextInputs, [], 'held keys from prior stream must not leak across teardown');
});

test('PlayStream.disconnect releases attached virtual gamepads before tearing down', async (t) => {
  const prevWs = globalThis.WebSocket;
  t.after(() => {
    globalThis.WebSocket = prevWs;
  });
  globalThis.WebSocket = FakeSignalSocket;

  const opening = signallingMod.Signalling.openWith('wss://host/play/signal', [playMod.PLAY_PROTOCOL]);
  const sock = FakeSignalSocket.last;
  sock.open(playMod.PLAY_PROTOCOL);
  const sig = await opening;

  const stream = new playMod.PlayStream(sig);
  const controlSent = [];
  const padSent = [];
  const control = { label: 'control', readyState: 'open', binaryType: '', onopen: null, onmessage: null, send: (d) => controlSent.push(JSON.parse(d)) };
  const padCh = { label: 'gamepad', readyState: 'open', send: (d) => padSent.push(JSON.parse(d)) };
  const fakePc = { ondatachannel: null, onicecandidate: null, ontrack: null, close() {} };
  Object.assign(stream, { pc: fakePc });
  stream.opened(fakePc);
  fakePc.ondatachannel({ channel: control });
  fakePc.ondatachannel({ channel: padCh });

  const padSnapshot = {
    index: 0,
    id: 'Xbox Wireless Controller (STANDARD GAMEPAD)',
    mapping: 'standard',
    buttons: Array.from({ length: 17 }, () => ({ pressed: false, value: 0 })),
    axes: [0, 0, 0, 0],
  };
  stream.pollPads([padSnapshot], 10);
  assert.ok(controlSent.some((m) => m.type === 'gamepad-connected'), 'pad 0 attached');
  controlSent.length = 0;

  stream.disconnect();
  assert.ok(
    controlSent.some((m) => m.type === 'gamepad-disconnected' && m.controllerId === 0),
    'disconnect must release attached gamepads over control channel before teardown',
  );
});

test('GuestStream deduplicates repeated streaming signals and closes socket before join-timeout probe', async () => {
  // 1. Repeated streaming signal must not open a second input channel.
  let sock;
  const open = (url, protos) => (sock = new FakeSignalSocket(url, protos));
  const stream = guestMod.GuestStream.join('tok', 'Guest', new FakeMediaStream(), () => {}, 'wss://host/guest/signal', open, async () => 200);
  sock.open(guestMod.GUEST_PROTOCOL);

  let created = 0;
  Object.assign(stream, {
    joined: { name: 'Guest', permission: 'controller-keyboard-mouse', codec: 'H264', width: 1920, height: 1080, fps: 60 },
    pc: {
      createDataChannel() {
        created++;
        const ch = { readyState: 'open', onopen: null, onclose: null, send() {}, close() {} };
        queueMicrotask(() => ch.onopen?.());
        return ch;
      },
      close() {},
    },
  });
  await Promise.all([stream.streaming(), stream.streaming()]);
  assert.equal(created, 1, 'duplicate streaming signal must not create a second input channel');
  stream.leave();

  // 2. Join timeout while !opened closes ws and detaches handlers BEFORE probe() resolves.
  const realSetTimeout = globalThis.setTimeout;
  let capturedTimeoutCb = null;
  globalThis.setTimeout = (cb, ms) => {
    if (ms === 15_000) {
      capturedTimeoutCb = cb;
      return 12345;
    }
    return realSetTimeout(cb, ms);
  };
  let resolveProbe;
  const probe = () => new Promise((r) => (resolveProbe = r));
  let timedSock;
  const ended = [];
  try {
    const timed = guestMod.GuestStream.join(
      'tok',
      'Guest',
      new FakeMediaStream(),
      () => {},
      'wss://host/guest/signal',
      (url, protos) => (timedSock = new FakeSignalSocket(url, protos)),
      probe,
    );
    timed.onended = (why) => ended.push(why);
    assert.equal(typeof capturedTimeoutCb, 'function');
    capturedTimeoutCb();
    assert.equal(timedSock.closed, true, 'timed-out unopened socket must close immediately before probe');
    assert.equal(timedSock.onopen, null, 'onopen must be detached before probe');
    // Late open must NOT send join.
    timedSock.open(guestMod.GUEST_PROTOCOL);
    assert.equal(timedSock.sent.length, 0);
    resolveProbe(200);
    await new Promise((r) => realSetTimeout(r, 0));
    assert.equal(ended.length, 1);
    assert.equal(ended[0].code, 'refused');
  } finally {
    globalThis.setTimeout = realSetTimeout;
  }
});

test('WorkStream preserves terminal revocation during startWebRtc, rejects unsafe share upload paths, and cleans up cursor channel', async (t) => {
  const prevWs = globalThis.WebSocket;
  const prevPc = globalThis.RTCPeerConnection;
  const prevMs = globalThis.MediaStream;
  t.after(() => {
    globalThis.WebSocket = prevWs;
    globalThis.RTCPeerConnection = prevPc;
    globalThis.MediaStream = prevMs;
  });

  // 1. Host revokes mid-setRemoteDescription -> connect() rejects with 'revoked', never TypeError or late answer.
  globalThis.WebSocket = FakeSignalSocket;
  globalThis.MediaStream = FakeMediaStream;
  let finishRemoteDesc;
  let lastPc = null;
  globalThis.RTCPeerConnection = class {
    constructor() {
      this.localDescription = null;
      this.connectionState = 'new';
      this.iceConnectionState = 'new';
      lastPc = this;
    }
    createDataChannel(label) {
      return { label, readyState: 'open', bufferedAmount: 0, onclose: null, onerror: null, send() {}, close() {} };
    }
    setRemoteDescription() {
      return new Promise((resolve) => {
        finishRemoteDesc = resolve;
      });
    }
    async createAnswer() {
      return { type: 'answer', sdp: ANSWER_SDP };
    }
    async setLocalDescription(desc) {
      this.localDescription = desc;
    }
    close() {}
  };

  const grant = {
    grantToken: 'grant-1',
    expiresAtMs: Date.now() + 300_000,
    hostName: 'Work PC',
    generation: 9,
    role: 'controller',
    deviceName: 'Browser',
    path: 'lan',
    approvalPending: false,
    approvalExpiresAtMs: null,
    permissions: {
      control: true,
      clipboardRead: true,
      clipboardWrite: true,
      clipboardImage: true,
      filesRead: true,
      filesWrite: true,
      playback: true,
      microphone: false,
      handoff: true,
      manageAudience: true,
      restartWorkstation: true,
      endWorkstation: true,
    },
    displays: [{ id: 'd1', label: 'Primary', width: 1920, height: 1080, primary: true }],
    activeDisplayId: 'd1',
    presentations: [{ id: 'desktop', kind: 'desktop', label: 'Desktop' }],
    activePresentationId: 'desktop',
    affectedApps: [],
    audience: [],
  };

  const connecting = workMod.WorkStream.connect(grant, { onMedia: () => {} }, 'wss://host/work/signal');
  const sock = FakeSignalSocket.last;
  sock.open(workMod.WORK_PROTOCOL);
  await new Promise((r) => setTimeout(r, 0));
  sock.receive({ type: 'offer', generation: 9, sdp: 'v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\n' });
  await new Promise((r) => setTimeout(r, 0));
  assert.equal(typeof finishRemoteDesc, 'function');

  // Host revokes while setRemoteDescription is pending.
  sock.receive({ type: 'revoked', generation: 9, reason: 'Access revoked by host' });
  finishRemoteDesc();
  await assert.rejects(connecting, (err) => err instanceof signallingMod.SignallingError && err.code === 'revoked');
  assert.equal(sock.sent.some((m) => m.type === 'answer'), false);

  // 2. Connect cleanly to test cursor channel (ArrayBufferView + teardown cleanup) and unsafe sendFile path rejection.
  globalThis.RTCPeerConnection = class {
    constructor() {
      this.localDescription = null;
      this.connectionState = 'connected';
      this.iceConnectionState = 'connected';
      lastPc = this;
    }
    createDataChannel(label) {
      return { label, readyState: 'open', bufferedAmount: 0, onclose: null, onerror: null, send() {}, close() {} };
    }
    async setRemoteDescription() {}
    async createAnswer() {
      return { type: 'answer', sdp: ANSWER_SDP };
    }
    async setLocalDescription(desc) {
      this.localDescription = desc;
    }
    close() {}
  };

  const cursorFrames = [];
  const connecting2 = workMod.WorkStream.connect(
    grant,
    { onMedia: () => {}, onCursor: (buf) => cursorFrames.push(new Uint8Array(buf)) },
    'wss://host/work/signal',
  );
  const sock2 = FakeSignalSocket.last;
  sock2.open(workMod.WORK_PROTOCOL);
  await new Promise((r) => setTimeout(r, 0));
  sock2.receive({ type: 'offer', generation: 9, sdp: 'v=0\r\nm=video 9 UDP/TLS/RTP/SAVPF 96\r\n' });
  const live = await connecting2;

  // Open work-control & cursor channels.
  const controlCh = { label: workMod.WORK_CONTROL_LABEL, readyState: 'open', bufferedAmount: 0, onopen: null, onmessage: null, onclose: null, onerror: null, send() {}, close() {} };
  lastPc.ondatachannel({ channel: controlCh });
  controlCh.onopen?.();

  let cursorClosed = false;
  const cursorCh = {
    label: 'cursor',
    readyState: 'open',
    binaryType: '',
    onmessage: null,
    close() {
      cursorClosed = true;
    },
  };
  lastPc.ondatachannel({ channel: cursorCh });
  cursorCh.onmessage({ data: new Uint8Array([0x55, 0x41, 1, 2]) });
  assert.equal(cursorFrames.length, 1);
  assert.deepEqual([...cursorFrames[0]], [0x55, 0x41, 1, 2]);

  // Unsafe share path must reject with invalid-file-path instead of silently uploading to share root.
  await assert.rejects(
    live.sendFile(
      { name: 'doc.txt', size: 4, type: 'text/plain', arrayBuffer: async () => new Uint8Array([1, 2, 3, 4]).buffer },
      undefined,
      undefined,
      { shareId: 1, path: '../escape' },
    ),
    (err) => err instanceof signallingMod.SignallingError && err.code === 'invalid-file-path',
  );

  live.teardown();
  assert.equal(cursorClosed, true, 'cursor channel must be closed on teardown');
  assert.equal(cursorCh.onmessage, null, 'cursor channel handler must be detached on teardown');
});

test('api.auth.logout treats an already-expired 401 session as cleanly signed out while still propagating 500 errors', async (t) => {
  const prevFetch = globalThis.fetch;
  t.after(() => {
    globalThis.fetch = prevFetch;
    apiMod.setSignedOutHandler(() => {});
    apiMod.forgetSession();
  });

  apiMod.setCsrfToken('expired-token');
  globalThis.fetch = async (path) => {
    if (String(path) === '/api/auth/logout') {
      return new Response(JSON.stringify({ error: 'Unauthorized' }), { status: 401, headers: { 'Content-Type': 'application/json' } });
    }
    if (String(path) === '/api/auth/refresh') {
      return new Response(JSON.stringify({ error: 'Refresh expired' }), { status: 401, headers: { 'Content-Type': 'application/json' } });
    }
    return new Response(JSON.stringify({ csrf_token: 'anon' }), { status: 200, headers: { 'Content-Type': 'application/json' } });
  };
  const reply = await apiMod.api.auth.logout();
  assert.deepEqual(reply, { status: true });

  // Server 500 must still reject.
  apiMod.setCsrfToken('live-token');
  globalThis.fetch = async () =>
    new Response(JSON.stringify({ error: 'Internal failure' }), { status: 500, headers: { 'Content-Type': 'application/json' } });
  await assert.rejects(apiMod.api.auth.logout(), (err) => err instanceof apiMod.ApiError && err.status === 500);
});

test('Work.svelte preserves held keys across pointer clicks, refreshes 401 agent sessions, marks/visibility-gates polls, untracks media effects, and cleans up timers on unmount', () => {
  const src = readSrc('work/Work.svelte');
  assert.match(src, /onpointercancel=\{\(\) => surfaceInput\.pressed\(0\)\}/);
  assert.match(src, /onlostpointercapture=\{\(\) => surfaceInput\.pressed\(0\)\}/);
  assert.doesNotMatch(src, /onlostpointercapture=\{\(\) => releaseHeldInputOnly\(\)\}/);
  assert.match(src, /locks\.request\('rubylight-auth-refresh', run\)/);
  assert.match(src, /'X-Rubylight-Poll': '1'/);
  assert.match(src, /document\.visibilityState !== 'visible'/);
  assert.match(src, /if \(res\.status === 401 && !refreshedAuth\)/);
  assert.match(src, /if \(typeof document !== 'undefined' && document\.hidden\)\s*\{\s*statsLook = null;/);
  assert.match(src, /untrack\(\(\) => syncAudioElements\(\)\)/);
  assert.match(src, /onDestroy\(\(\) => \{[\s\S]*?clearTimeout\(agentPollTimer\)[\s\S]*?activeNonTakeoverController\?\.abort\('unmount'\)/);
});

test('Play.svelte, Guest.svelte, and Stream.svelte guard async races, hidden-tab stats, and timer leaks', () => {
  const play = readSrc('play/Play.svelte');
  assert.match(play, /async function resetToRecommended\(\) \{[\s\S]*?const startStream = stream;[\s\S]*?if \(gone \|\| stream !== startStream\) return;/);
  assert.match(play, /let closeMenuTimer:/);
  assert.match(play, /if \(gone \|\| menu \|\| phase !== 'stream'\) return;/);
  assert.match(play, /if \(document\.hidden\) \{\s*last = null;\s*timer = setTimeout\(look, STATS_MS\);/);

  const guest = readSrc('guest/Guest.svelte');
  assert.match(guest, /function stopped\(\) \{\s*clearTimeout\(retry\);/);
  assert.match(guest, /if \(document\.hidden\) \{\s*last = null;\s*timer = setTimeout\(look, STATS_MS\);/);

  const streamPage = readSrc('pages/Stream.svelte');
  assert.match(streamPage, /let checkSeq = 0;[\s\S]*?if \(gone \|\| seq !== checkSeq\) return;/);
  assert.match(streamPage, /if \(!\(await confirmClose\(title \|\| 'the running game'\)\)\) return;\s*if \(gone \|\| stream !== current \|\| current\.closed\) return;/);
});

test('Console pages and components guard stale polls, HTTP clipboard fallback, hidden-tab polling, and O(1) import lookup', () => {
  const stage = readSrc('components/overview/LiveCommandStage.svelte');
  assert.match(stage, /import \{ copyText \} from '\.\.\/\.\.\/lib\/clipboard'/);
  assert.doesNotMatch(stage, /navigator\.clipboard\.writeText/);

  const workstations = readSrc('pages/Workstations.svelte');
  assert.match(workstations, /void marked\(\(\) => load\(false, \{ preserveDirty: true, background: true \}\)\)/);
  assert.match(workstations, /document\.addEventListener\('visibilitychange', onVisibility\)/);
  assert.match(workstations, /let agentActionSeq = 0;[\s\S]*?if \(unmounted \|\| seq !== agentActionSeq\) return;/);

  const mcpCard = readSrc('components/settings/McpSetupCard.svelte');
  assert.match(mcpCard, /let reqSeq = 0;/);
  assert.match(mcpCard, /disabled=\{takeoverBusy \|\| !canTakeOver\}/);
  assert.match(mcpCard, /onDestroy\(\(\) => \{\s*alive = false;\s*\}\)/);

  const importPage = readSrc('pages/LibraryImport.svelte');
  assert.match(importPage, /const selectedSet = \$derived\(new Set\(selected\)\)/);
  assert.match(importPage, /const sourceNames = \$derived\(new Map/);
  assert.match(importPage, /let scanSeq = 0;/);

  const sessions = readSrc('pages/Sessions.svelte');
  assert.match(sessions, /let latestHistory = 0;[\s\S]*?if \(!alive \|\| id !== latestHistory\) return;/);

  const guestPanel = readSrc('components/stream/GuestPanel.svelte');
  assert.match(guestPanel, /let latestLoad = 0;[\s\S]*?if \(!alive \|\| id !== latestLoad\) return;/);

  const quick = readSrc('components/QuickSwitcher.svelte');
  assert.match(quick, /let latestLoad = 0;[\s\S]*?if \(!alive \|\| id !== latestLoad\) return;/);

  const wake = readSrc('components/network/WakeRelayPanel.svelte');
  assert.match(wake, /let latestReq = 0;[\s\S]*?if \(!alive \|\| id !== latestReq\) return;/);

  const qr = readSrc('components/devices/QrPairing.svelte');
  assert.match(qr, /onDestroy\(\(\) => \{\s*alive = false;/);

  const displays = readSrc('components/maintenance/DisplaysPanel.svelte');
  assert.match(displays, /let latestGolden = 0;\s*let latestDisplays = 0;\s*let latestCurtain = 0;/);
  assert.match(displays, /async function save\(\) \{\s*if \(running !== null\) return;/);

  const webhooks = readSrc('pages/Webhooks.svelte');
  assert.match(webhooks, /let latestLoad = 0;[\s\S]*?if \(!alive \|\| id !== latestLoad\) return;/);
  assert.match(webhooks, /async function rotate\(hook: WebhookEntry\) \{\s*if \(busy\) return;/);

  const nvidia = readSrc('components/maintenance/NvidiaPanel.svelte');
  assert.match(nvidia, /if \(asPoll && typeof document !== 'undefined' && document\.visibilityState !== 'visible'\) return;/);
  assert.match(nvidia, /document\.addEventListener\('visibilitychange', onVisibility\)/);
});
