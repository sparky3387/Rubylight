import assert from 'node:assert/strict';
import { createHash } from 'node:crypto';
import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { test } from 'node:test';
import { createTestServer } from './test-server.mjs';

globalThis.location = new URL('https://workstation.local/work/');
globalThis.window = new EventTarget();

const server = await createTestServer();
const { render } = await server.ssrLoadModule('svelte/server');
const work = await server.ssrLoadModule('/src/lib/webrtc/work.ts');
const workMod = await server.ssrLoadModule('/src/work/Work.svelte');
const WorkPage = workMod.default;
const WorkAuthCard = (await server.ssrLoadModule('/src/work/WorkAuthCard.svelte')).default;
const WorkToolbar = (await server.ssrLoadModule('/src/work/WorkToolbar.svelte')).default;
const WorkAudiencePanel = (await server.ssrLoadModule('/src/work/WorkAudiencePanel.svelte')).default;
const WorkClipboardPanel = (await server.ssrLoadModule('/src/work/WorkClipboardPanel.svelte')).default;
const WorkFilesPanel = (await server.ssrLoadModule('/src/work/WorkFilesPanel.svelte')).default;
const WorkDiagnosticsCard = (await server.ssrLoadModule('/src/work/WorkDiagnosticsCard.svelte')).default;

const workDir = fileURLToPath(new URL('./src/work/', import.meta.url));
const workLibPath = fileURLToPath(new URL('./src/lib/webrtc/work.ts', import.meta.url));

test('standalone /work/ bundle strictly excludes admin console, /play/, /guest/ and stream-time blur', () => {
  const files = [
    ...readdirSync(workDir).map((name) => join(workDir, name)),
    workLibPath,
  ];
  assert.ok(files.length >= 6);
  const forbiddenImport = /from\s+['"][^'"]*(?:\/pages\/|\/play\/|\/guest\/|lib\/api|lib\/router|lib\/session|components\/Button\.svelte)/;
  const forbiddenBlur = /backdrop-filter\s*:/i;

  for (const file of files) {
    const source = readFileSync(file, 'utf8');
    assert.equal(forbiddenImport.test(source), false, `${file} must not import console, /play/, /guest/ or admin auth/router modules`);
    assert.equal(forbiddenBlur.test(source), false, `${file} must not apply stream-time backdrop-filter blur`);
    assert.equal(/document\.cookie/.test(source), false, `${file} must never read admin-console cookies`);
    assert.equal(/\/guest\b/.test(source) && /inviteToken/.test(source), false, `${file} must never accept /guest invite links`);
  }
});

const VALID_64B_CODE = 'a'.repeat(64);
// Valid 1x1 PNG (67 bytes, valid PNG signature + IHDR chunk).
const VALID_PNG_B64 = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII=';

test('authorizeWorkSession posts to /work/auth with credentials: omit and rejects expired grants', async () => {
  const requests = [];
  const fakeFetch = async (url, init) => {
    requests.push({ url: String(url), init });
    return new Response(
      JSON.stringify({
        grant_token: 'work-grant-opaque-1',
        expires_at_ms: Date.now() + 300_000,
        host_name: 'Office PC',
        generation: 5,
        role: 'controller',
        device_name: 'Work Laptop Browser',
        path: 'lan',
        permissions: {
          control: true,
          clipboard_read: true,
          clipboard_write: false,
          clipboard_image: true,
          files_read: true,
          files_write: true,
          playback: true,
          microphone: false,
          handoff: true,
          manage_audience: true,
          restart_workstation: true,
          end_workstation: true,
        },
        displays: [{ id: 'd1', label: 'Primary Work', width: 2560, height: 1440, primary: true }],
        presentations: [{ id: 'p1', kind: 'desktop', label: 'Full workstation desktop' }],
        affected_apps: ['VS Code', 'Terminal'],
      }),
      { status: 200, headers: { 'Content-Type': 'application/json' } },
    );
  };

  const grant = await work.authorizeWorkSession(
    { code: VALID_64B_CODE, deviceName: 'Work Laptop Browser', requestedRole: 'controller' },
    fakeFetch,
  );
  assert.equal(requests.length, 1);
  assert.equal(requests[0].url, '/work/auth');
  assert.equal(requests[0].init.method, 'POST');
  assert.equal(requests[0].init.credentials, 'omit');
  assert.equal(grant.hostName, 'Office PC');
  assert.equal(grant.generation, 5);
  assert.equal(grant.role, 'controller');
  assert.equal(work.isGrantExpired(grant), false);
  assert.deepEqual(grant.affectedApps, ['VS Code', 'Terminal']);

  // M8: Reject non-64-byte authorization code and >96 UTF-8 byte device names before calling fetch.
  await assert.rejects(
    () => work.authorizeWorkSession({ code: 'ABCD-1234', deviceName: 'Laptop', requestedRole: 'controller' }, fakeFetch),
    (err) => err?.code === 'invalid-code',
  );
  await assert.rejects(
    () => work.authorizeWorkSession({ code: VALID_64B_CODE, deviceName: 'あ'.repeat(33), requestedRole: 'controller' }, fakeFetch),
    (err) => err?.code === 'invalid-name',
  );
  assert.equal(requests.length, 1, 'invalid code/name must not POST to /work/auth');
  assert.equal(work.validateWorkAuthInput(VALID_64B_CODE, 'あ'.repeat(32)).valid, true, '96 UTF-8 bytes allowed');
  assert.equal(work.validateWorkAuthInput(VALID_64B_CODE, 'あ'.repeat(33)).valid, false, '99 UTF-8 bytes rejected');

  // Expired grants must be rejected at parse time.
  assert.throws(
    () =>
      work.normalizeWorkAuthGrant({
        grant_token: 'expired-token',
        expires_at_ms: Date.now() - 1000,
        generation: 5,
        role: 'controller',
      }),
    /expired/i,
  );

  assert.equal(work.workSignalUrl({ protocol: 'https:', host: 'pc.local:47991' }), 'wss://pc.local:47991/work/signal');
  assert.equal(work.workSignalUrl({ protocol: 'http:', host: 'pc.local:47991' }), 'ws://pc.local:47991/work/signal');
});

test('effectiveWorkCapabilities requires BOTH host grant AND browser support and clamps view-only roles', () => {
  const allHostPerms = {
    control: true,
    clipboardRead: true,
    clipboardWrite: true,
    filesRead: true,
    filesWrite: true,
    playback: true,
    microphone: true,
    handoff: true,
    manageAudience: true,
    restartWorkstation: true,
    endWorkstation: true,
  };
  const partialBrowser = {
    secureContext: false,
    clipboardRead: false,
    clipboardWrite: false,
    filePicker: true,
    audioOutput: true,
    microphone: false,
    fullscreen: true,
    pointerLock: true,
  };

  const controllerCaps = work.effectiveWorkCapabilities('controller', allHostPerms, partialBrowser);
  assert.equal(controllerCaps.control, true);
  assert.equal(controllerCaps.playback, true);
  assert.equal(controllerCaps.filesRead, true);
  assert.equal(controllerCaps.clipboardRead, false, 'clipboard requires browser support too');
  assert.equal(controllerCaps.clipboardWrite, false);
  assert.equal(controllerCaps.microphone, false, 'microphone requires browser support too');

  // View-only role clamps all control, clipboard, files, playback, mic, and management rights even if host object had true.
  const fullBrowser = {
    secureContext: true,
    clipboardRead: true,
    clipboardWrite: true,
    filePicker: true,
    audioOutput: true,
    microphone: true,
    fullscreen: true,
    pointerLock: true,
  };
  const viewerCaps = work.effectiveWorkCapabilities('viewer', allHostPerms, fullBrowser);
  assert.equal(viewerCaps.control, false);
  assert.equal(viewerCaps.clipboardRead, false);
  assert.equal(viewerCaps.clipboardWrite, false);
  assert.equal(viewerCaps.filesRead, false);
  assert.equal(viewerCaps.filesWrite, false);
  assert.equal(viewerCaps.playback, false);
  assert.equal(viewerCaps.microphone, false);
  assert.equal(viewerCaps.manageAudience, false);
  assert.equal(viewerCaps.restartWorkstation, false);
  assert.equal(viewerCaps.endWorkstation, false);
  assert.equal(viewerCaps.handoff, true, 'viewer with handoff grant may request Continue here');
});

test('isInputReleaseShortcut matches Ctrl+Alt+Shift+R and Ctrl+Alt+Shift+Z', () => {
  assert.equal(work.isInputReleaseShortcut({ ctrlKey: true, altKey: true, shiftKey: true, code: 'KeyR' }), true);
  assert.equal(work.isInputReleaseShortcut({ ctrlKey: true, altKey: true, shiftKey: true, code: 'KeyZ' }), true);
  assert.equal(work.isInputReleaseShortcut({ ctrlKey: true, altKey: false, shiftKey: true, code: 'KeyR' }), false);
  assert.equal(work.isInputReleaseShortcut({ ctrlKey: true, altKey: true, shiftKey: true, code: 'KeyA' }), false);
});

test('WorkAuthCard renders explicit workstation auth without console cookies or guest links', () => {
  const { body } = render(WorkAuthCard, {
    props: {
      phase: 'auth',
      onsubmit: () => {},
      oncancel: () => {},
      onretry: () => {},
      onthemechange: () => {},
      onopendiagnostics: () => {},
    },
  });
  assert.match(body, /Authorize browser workstation/);
  assert.match(body, /Workstation authorization code/);
  assert.match(body, /never reuse admin-console cookies or guest links/i);
  assert.match(body, /Controller/);
  assert.match(body, /View only/);
  assert.match(body, /Authorize and attach/);
});

test('WorkToolbar gates optional controls by effective capabilities and exposes release, switchers, handoff and lifecycle actions', () => {
  const baseProps = {
    hostName: 'Studio PC',
    role: 'controller',
    generation: 4,
    remainingGrantSec: 600,
    displays: [
      { id: 'd1', label: 'Primary Work', width: 2560, height: 1440, primary: true },
      { id: 'd2', label: 'Side Display', width: 1920, height: 1080, primary: false },
    ],
    presentations: [
      { id: 'p1', kind: 'desktop', label: 'Full workstation desktop' },
      { id: 'p2', kind: 'apps', label: 'Shared app windows' },
    ],
    indicators: {
      microphoneActive: true,
      recordingActive: true,
      sharingDesktop: true,
      viewerCount: 2,
      inputCaptured: true,
    },
    onreleaseinput: () => {},
    onswitchdisplay: () => {},
    onswitchpresentation: () => {},
    ontogglemute: () => {},
    ontogglemic: () => {},
    onclipboardpaste: () => {},
    onclipboardcopy: () => {},
    onfiletransfer: () => {},
    onhandoff: () => {},
    ontoggleaudience: () => {},
    ontogglediagnostics: () => {},
    ontogglefullscreen: () => {},
    ontogglepin: () => {},
    onthemechange: () => {},
    ondisconnect: () => {},
    onrestart: () => {},
    onend: () => {},
  };

  // Restricted capabilities: clipboard, files, playback, mic must NOT appear.
  const restricted = render(WorkToolbar, {
    props: {
      ...baseProps,
      capabilities: {
        control: true,
        clipboardRead: false,
        clipboardWrite: false,
        filesRead: false,
        filesWrite: false,
        playback: false,
        microphone: false,
        handoff: false,
        manageAudience: true,
        restartWorkstation: true,
        endWorkstation: true,
      },
    },
  }).body;
  assert.match(restricted, /Release input/);
  assert.match(restricted, /Ctrl\+Alt\+Shift\+R/);
  assert.match(restricted, /Primary Work/);
  assert.match(restricted, /Full workstation desktop/);
  assert.match(restricted, /Recording/);
  assert.match(restricted, /Mic live/);
  assert.match(restricted, /Sharing desktop/);
  assert.match(restricted, /2 viewers/);
  assert.match(restricted, /Disconnect/);
  assert.match(restricted, /Restart workstation/);
  assert.match(restricted, /End workstation/);
  assert.doesNotMatch(restricted, /Paste to Work|Get clipboard|Files|Stop mic|Microphone|Audio/);

  // Viewer with handoff sees Continue here and does not see controller-only actions.
  const viewerHtml = render(WorkToolbar, {
    props: {
      ...baseProps,
      role: 'viewer',
      capabilities: {
        control: false,
        clipboardRead: false,
        clipboardWrite: false,
        filesRead: false,
        filesWrite: false,
        playback: false,
        microphone: false,
        handoff: true,
        manageAudience: false,
        restartWorkstation: false,
        endWorkstation: false,
      },
    },
  }).body;
  assert.match(viewerHtml, /View only/);
  assert.match(viewerHtml, /Continue here/);
  assert.doesNotMatch(viewerHtml, /Restart workstation|End workstation/);
});

test('WorkAudiencePanel, WorkDiagnosticsCard and Work root render cleanly without taskbar emulation', () => {
  const audienceHtml = render(WorkAudiencePanel, {
    props: {
      audience: [
        { id: 'm1', name: 'Work Laptop', role: 'controller', path: 'lan' },
        { id: 'm2', name: 'Review iPad', role: 'viewer', path: 'wan', presentationLabel: 'Design Window' },
      ],
      canManage: true,
      sharingDesktop: true,
      onremove: () => {},
      onrevoke: () => {},
      onclose: () => {},
    },
  }).body;
  assert.match(audienceHtml, /Work Laptop/);
  assert.match(audienceHtml, /Review iPad/);
  assert.match(audienceHtml, /Remove/);
  assert.match(audienceHtml, /Revoke/);
  assert.match(audienceHtml, /Full workstation desktop is currently shared/);

  const diagItems = work.buildWorkDiagnostics(
    null,
    {
      secureContext: false,
      clipboardRead: false,
      clipboardWrite: false,
      filePicker: true,
      audioOutput: true,
      microphone: false,
      fullscreen: true,
      pointerLock: true,
    },
    null,
    'disconnected',
  );
  const diagHtml = render(WorkDiagnosticsCard, {
    props: {
      items: diagItems,
      onclose: () => {},
    },
  }).body;
  assert.match(diagHtml, /Workstation diagnostics/);
  assert.match(diagHtml, /Open \/work\/ over HTTPS/);
  assert.match(diagHtml, /without emulating a native taskbar/);

  const rootHtml = render(WorkPage).body;
  assert.match(rootHtml, /Authorize browser workstation/);
});

class FakeWorkSocket {
  static instances = [];
  constructor(url, protocols) {
    this.url = url;
    this.protocols = protocols;
    this.protocol = '';
    this.sent = [];
    this.closed = false;
    FakeWorkSocket.instances.push(this);
  }
  send(data) {
    this.sent.push(JSON.parse(data));
  }
  close(reason = '') {
    if (this.closed) return;
    this.closed = true;
    this.onclose?.({ reason });
  }
  open(protocol = work.WORK_PROTOCOL) {
    this.protocol = protocol;
    this.onopen?.();
  }
  receive(message) {
    this.onmessage?.({ data: JSON.stringify({ version: 2, ...message }) });
  }
}

class FakeDataChannel extends EventTarget {
  constructor(label, options = {}) {
    super();
    this.label = label;
    this.options = options;
    this.ordered = options?.ordered ?? true;
    this.maxRetransmits = options?.maxRetransmits ?? null;
    this.maxPacketLifeTime = options?.maxPacketLifeTime ?? null;
    this.readyState = 'open';
    this.bufferedAmount = 0;
    this.bufferedAmountLowThreshold = 0;
    this.sent = [];
    this.onmessage = null;
    this.onclose = null;
    this.onerror = null;
    this.closed = false;
  }
  send(data) {
    this.sent.push(typeof data === 'string' ? JSON.parse(data) : data);
  }
  close() {
    if (this.closed) return;
    this.closed = true;
    this.readyState = 'closed';
    this.onclose?.();
    this.dispatchEvent(new Event('close'));
  }
  deliver(payload) {
    this.onmessage?.({ data: typeof payload === 'string' ? payload : JSON.stringify(payload) });
  }
}

class FakePeerConnection {
  static instances = [];
  constructor(config) {
    this.config = config;
    this.connectionState = 'new';
    this.iceConnectionState = 'new';
    this.channels = [];
    this.remoteDescription = null;
    this.localDescription = null;
    this.closed = false;
    FakePeerConnection.instances.push(this);
  }
  createDataChannel(label, options) {
    const ch = new FakeDataChannel(label, options);
    this.channels.push(ch);
    return ch;
  }
  async setRemoteDescription(desc) {
    this.remoteDescription = desc;
  }
  async createAnswer() {
    return { type: 'answer', sdp: 'v=0\r\ns=work-answer\r\n' };
  }
  async setLocalDescription(desc) {
    this.localDescription = desc;
  }
  async addIceCandidate() {}
  async getStats() {
    return new Map();
  }
  close() {
    this.closed = true;
    this.connectionState = 'closed';
    this.iceConnectionState = 'closed';
  }
}

function attachHostControl(pc, ready = true, options = {}) {
  const hostControl = new FakeDataChannel(work.WORK_CONTROL_LABEL, options);
  pc.ondatachannel?.({ channel: hostControl });
  if (ready) hostControl.deliver({ type: 'work-ready' });
  return hostControl;
}

class FakeMediaStream {
  constructor() {
    this.tracks = [];
  }
  addTrack(track) {
    this.tracks.push(track);
  }
}

async function withMockWebRtc(fn) {
  const prevWs = globalThis.WebSocket;
  const prevPc = globalThis.RTCPeerConnection;
  const prevMedia = globalThis.MediaStream;
  FakeWorkSocket.instances = [];
  FakePeerConnection.instances = [];
  globalThis.WebSocket = FakeWorkSocket;
  globalThis.RTCPeerConnection = FakePeerConnection;
  globalThis.MediaStream = FakeMediaStream;
  try {
    return await fn();
  } finally {
    globalThis.WebSocket = prevWs;
    globalThis.RTCPeerConnection = prevPc;
    globalThis.MediaStream = prevMedia;
  }
}

async function connectAuthenticatedWorkStream({
  grant = makeGrant(),
  callbacks = {},
  url = 'wss://workstation.local/work/signal',
  options,
  generation = grant.generation,
  visit,
  audience = [],
  offerSdp = 'v=0\r\ns=host-offer\r\n',
  includeOfferGeneration = false,
  attachControl = true,
  controlReady = true,
} = {}) {
  const connectPromise = work.WorkStream.connect(
    grant,
    { onMedia: () => {}, ...callbacks },
    url,
    options,
  );
  const ws = FakeWorkSocket.instances.at(-1);
  ws.open();
  await new Promise((r) => setTimeout(r, 0));
  ws.receive({ type: 'work-authenticated', generation, visit, audience });
  await new Promise((r) => setTimeout(r, 0));
  ws.receive(includeOfferGeneration ? { type: 'offer', generation, sdp: offerSdp } : { type: 'offer', sdp: offerSdp });
  const live = await connectPromise;
  const pc = FakePeerConnection.instances.at(-1);
  const control = attachControl ? attachHostControl(pc, controlReady) : null;
  return { live, ws, pc, control };
}

function makeGrant(overrides = {}) {
  const now = Date.now();
  return work.normalizeWorkAuthGrant(
    {
      grant_token: 'work-grant-token-64',
      expires_at_ms: now + 300_000,
      host_name: 'Office PC',
      generation: 5,
      role: 'controller',
      device_name: 'Browser Workstation',
      path: 'lan',
      permissions: {
        control: true,
        clipboard_read: true,
        clipboard_write: true,
        clipboard_image: true,
        files_read: true,
        files_write: true,
        playback: true,
        microphone: false,
        handoff: true,
        manage_audience: true,
        restart_workstation: true,
        end_workstation: true,
      },
      displays: [{ id: 'd1', label: 'Primary Work', width: 1920, height: 1080, primary: true }],
      presentations: [{ id: 'apps', kind: 'apps', label: 'Shared applications' }],
      active_display_id: 'd1',
      active_presentation_id: 'apps',
      ...overrides,
    },
    now,
  );
}

test('generation === 0 and non-positive generations are rejected cleanly by work.ts', async () => {
  const future = Date.now() + 300_000;
  for (const badGen of [0, -1, 1.5, NaN, undefined, null, '5']) {
    assert.throws(
      () =>
        work.normalizeWorkAuthGrant({
          grant_token: 'valid-token',
          expires_at_ms: future,
          generation: badGen,
          role: 'controller',
        }),
      (err) => err?.code === 'invalid-generation',
      `generation ${String(badGen)} must be rejected with invalid-generation`,
    );
  }

  const valid = makeGrant({ generation: 7 });
  assert.equal(valid.generation, 7);

  await assert.rejects(
    () =>
      work.WorkStream.connect(
        { ...valid, generation: 0 },
        { onMedia: () => {} },
        'wss://workstation.local/work/signal',
      ),
    (err) => err?.code === 'invalid-generation',
  );
});

test('approving phase watches both approvalExpiresAtMs and expiresAtMs and transitions on work-authenticated or revoked', async () => {
  const t0 = 1_700_000_000_000;
  const approvingGrant = work.normalizeWorkAuthGrant(
    {
      grant_token: 'approve-token-1',
      expires_at_ms: t0 + 120_000,
      generation: 3,
      role: 'controller',
      approval_required: true,
      approval_pending: true,
      approval_expires_at_ms: t0 + 30_000,
      permissions: { control: true },
    },
    t0,
  );

  // Track both approvalExpiresAtMs and expiresAtMs across approving and streaming phases.
  assert.equal(work.remainingApprovalSeconds(approvingGrant, t0), 30);
  assert.equal(work.checkWorkGrantExpiry('approving', approvingGrant, t0 + 10_000), null);
  assert.equal(work.checkWorkGrantExpiry('approving', approvingGrant, t0 + 30_000), 'approval-expired');
  assert.equal(work.checkWorkGrantExpiry('streaming', approvingGrant, t0 + 30_000), null);
  assert.equal(work.checkWorkGrantExpiry('streaming', approvingGrant, t0 + 120_000), 'expired-grant');

  // When approvalExpiresAtMs is absent or later than expiresAtMs, grant expiry still triggers during approving.
  const noApprovalDeadlineGrant = { ...approvingGrant, approvalExpiresAtMs: null };
  assert.equal(work.checkWorkGrantExpiry('approving', noApprovalDeadlineGrant, t0 + 120_000), 'expired-grant');
  assert.equal(work.checkWorkGrantExpiry('auth', approvingGrant, t0 + 200_000), null);

  // 1) Allow path: opens /work/signal while approving, transitions on work-authenticated -> offer -> answer.
  await withMockWebRtc(async () => {
    const approvedPatches = [];
    const grant = makeGrant({
      approval_required: true,
      approval_pending: true,
      approval_expires_at_ms: Date.now() + 60_000,
    });
    const connectPromise = work.WorkStream.connect(
      grant,
      {
        onMedia: () => {},
        onApproved: (patch) => approvedPatches.push(patch),
      },
      'wss://workstation.local/work/signal',
    );

    const ws = FakeWorkSocket.instances[0];
    assert.ok(ws, 'must open /work/signal immediately during approvalPending');
    assert.deepEqual(ws.protocols, [work.WORK_PROTOCOL]);
    ws.open();

    await new Promise((r) => setTimeout(r, 0));
    assert.equal(ws.sent[0].type, 'work-authenticate');
    assert.equal(ws.sent[0].generation, 5);
    assert.equal(approvedPatches.length, 0, 'not approved until host confirms');

    ws.receive({ type: 'work-authenticated', generation: 5, visit: 11, audience: [] });
    await new Promise((r) => setTimeout(r, 0));
    assert.deepEqual(approvedPatches, [{ approvalPending: false, approvalExpiresAtMs: null }]);
    assert.equal(ws.sent[1].type, 'work-attach');

    ws.receive({ type: 'offer', sdp: 'v=0\r\ns=host-offer\r\n' });
    const live = await connectPromise;
    assert.equal(ws.sent[2].type, 'answer');
    live.teardown();
  });

  // 2) Deny path: host sends revoked during approval -> rejects cleanly with code 'revoked'.
  await withMockWebRtc(async () => {
    let approved = false;
    const grant = makeGrant({
      approval_required: true,
      approval_pending: true,
      approval_expires_at_ms: Date.now() + 60_000,
    });
    const connectPromise = work.WorkStream.connect(
      grant,
      {
        onMedia: () => {},
        onApproved: () => {
          approved = true;
        },
      },
      'wss://workstation.local/work/signal',
    );

    const ws = FakeWorkSocket.instances[0];
    ws.open();
    await new Promise((r) => setTimeout(r, 0));
    ws.receive({ type: 'revoked', message: 'Denied by PC owner.' });

    await assert.rejects(
      () => connectPromise,
      (err) => err?.code === 'revoked' && /Denied by PC owner/.test(err.message),
    );
    assert.equal(approved, false);
    assert.equal(ws.closed, true);
  });

  // 3) Workstation ended during approval -> rejects with code 'workstation-ended'.
  await withMockWebRtc(async () => {
    const grant = makeGrant({
      approval_required: true,
      approval_pending: true,
      approval_expires_at_ms: Date.now() + 60_000,
    });
    const connectPromise = work.WorkStream.connect(
      grant,
      { onMedia: () => {} },
      'wss://workstation.local/work/signal',
    );
    const ws = FakeWorkSocket.instances[0];
    ws.open();
    await new Promise((r) => setTimeout(r, 0));
    ws.receive({ type: 'workstation-ended' });

    await assert.rejects(
      () => connectPromise,
      (err) => err?.code === 'workstation-ended',
    );
    assert.equal(work.describeWorkEnding('workstation-ended').workstationPreserved, false);
  });

  // 4) Approval timer expiry via AbortSignal closes the socket cleanly with 'approval-expired'.
  await withMockWebRtc(async () => {
    const controller = new AbortController();
    const grant = makeGrant({
      approval_required: true,
      approval_pending: true,
      approval_expires_at_ms: Date.now() + 60_000,
    });
    const connectPromise = work.WorkStream.connect(
      grant,
      { onMedia: () => {} },
      'wss://workstation.local/work/signal',
      { signal: controller.signal },
    );
    const ws = FakeWorkSocket.instances[0];
    ws.open();
    await new Promise((r) => setTimeout(r, 0));
    controller.abort('approval-expired');

    await assert.rejects(
      () => connectPromise,
      (err) => err?.code === 'approval-expired',
    );
    assert.equal(ws.closed, true);
  });

  // Work.svelte attaches during approvalPending and tracks expiry via checkWorkGrantExpiry.
  const workSvelteSource = readFileSync(join(workDir, 'Work.svelte'), 'utf8');
  assert.match(workSvelteSource, /checkWorkGrantExpiry\(phase,\s*grant,\s*currentTime\)/);
  assert.match(workSvelteSource, /onApproved:/);
  assert.match(workSvelteSource, /async function handleFileSelected/);
  assert.match(workSvelteSource, /activeStream\.sendFile\(/);
});

test('work-control datachannel pins single host channel, requires work-ready, verifies file_transfer_complete, and enforces permissions', async () => {
  await withMockWebRtc(async () => {
    const clipboardReplies = [];
    const fileOffers = [];
    const transferUpdates = [];
    const grant = makeGrant();

    const { live, pc } = await connectAuthenticatedWorkStream({
      grant,
      callbacks: {
        onClipboardText: (text) => clipboardReplies.push(text),
        onFileOffer: (offer) => fileOffers.push(offer),
        onFileTransferUpdate: (update) => transferUpdates.push(update),
      },
      visit: 22,
      attachControl: false,
    });
    // H5: Client must NOT create a duplicate work-control channel; host opens it via pc.ondatachannel.
    assert.equal(
      pc.channels.some((c) => c.label === work.WORK_CONTROL_LABEL),
      false,
      'client must not open duplicate work-control channel',
    );
    // Reject unreliable or pre-work-ready channels.
    const unreliable = new FakeDataChannel(work.WORK_CONTROL_LABEL, { ordered: false });
    pc.ondatachannel({ channel: unreliable });
    assert.equal(unreliable.closed, true, 'unreliable work-control must be rejected and closed');

    const hostControl = attachHostControl(pc, false);
    assert.equal(live.isControlReady(), false, 'must wait for work-ready before allowing integrations');
    await assert.rejects(() => live.requestClipboardText(), (err) => err?.code === 'control-channel-not-ready');
    hostControl.deliver({ type: 'work-ready' });
    assert.equal(live.isControlReady(), true);

    // Duplicate work-control channel must be closed and ignored.
    const dupControl = new FakeDataChannel(work.WORK_CONTROL_LABEL);
    pc.ondatachannel({ channel: dupControl });
    assert.equal(dupControl.closed, true, 'duplicate work-control channel must be closed');

    // Clipboard read resolves with real host reply.
    const clipPromise = live.requestClipboardText();
    assert.deepEqual(hostControl.sent[0], { type: 'clipboard_read' });
    hostControl.deliver({ type: 'clipboard-text', text: 'copied on workstation' });
    assert.equal(await clipPromise, 'copied on workstation');
    assert.deepEqual(clipboardReplies, ['copied on workstation']);

    // Host file offer + transfer status update.
    hostControl.deliver({
      type: 'file-offer',
      transfer_id: 'host-dl-1',
      files: [{ name: 'design.png', size: 12345, mime: 'image/png' }],
    });
    assert.deepEqual(fileOffers, [
      {
        transferId: 'host-dl-1',
        files: [{ name: 'design.png', size: 12345, mime: 'image/png' }],
        totalBytes: 12345,
      },
    ]);

    // H1: Generic file-transfer-update must NEVER forge `completed` (only verified file_transfer_complete can),
    // while non-terminal progress updates still pass through.
    hostControl.deliver({
      type: 'file-transfer-update',
      transfer_id: 'wf-5-1',
      state: 'completed',
      name: 'upload.bin',
      bytes_transferred: 2500,
      total_bytes: 2500,
    });
    assert.deepEqual(transferUpdates, [], 'generic file-transfer-update must not emit completed');
    hostControl.deliver({
      type: 'file-transfer-update',
      transfer_id: 'wf-5-1',
      state: 'in_progress',
      name: 'upload.bin',
      bytes_transferred: 1024,
      total_bytes: 2500,
    });
    assert.deepEqual(transferUpdates, [
      {
        transferId: 'wf-5-1',
        state: 'in_progress',
        name: 'upload.bin',
        bytesTransferred: 1024,
        totalBytes: 2500,
        message: undefined,
      },
    ]);

    // H1: Chunked/framed file upload stays verifying until host sends file_transfer_complete with matching sha256 & size.
    const payload = new Uint8Array(2500);
    for (let i = 0; i < payload.length; i += 1) payload[i] = i & 0xff;
    const expectedSha = createHash('sha256').update(payload).digest('hex');
    const progressStates = [];
    const sentOffset = hostControl.sent.length;
    let resolved = false;
    const sendPromise = live
      .sendFile(
        {
          name: 'upload.bin',
          size: payload.byteLength,
          type: 'application/octet-stream',
          arrayBuffer: async () => payload.buffer,
        },
        (p) => progressStates.push(`${p.state}:${p.bytesTransferred}`),
        1024,
      )
      .then((res) => {
        resolved = true;
        return res;
      });

    await new Promise((r) => setTimeout(r, 10));
    assert.equal(resolved, false, 'upload must remain verifying until host sends file_transfer_complete');
    assert.deepEqual(progressStates, ['in_progress:1024', 'in_progress:2048', 'in_progress:2500', 'verifying:2500']);

    const uploadFrames = hostControl.sent.slice(sentOffset);
    assert.equal(uploadFrames.length, 5);
    assert.equal(uploadFrames[0].type, 'file_transfer_start');
    const tid = uploadFrames[0].transfer_id;
    assert.equal(uploadFrames[0].generation, 5);
    assert.equal(uploadFrames[0].total_chunks, 3);
    assert.equal(uploadFrames[0].size, 2500);

    // Reassemble chunks from base64 and verify byte-exact integrity.
    const reassembled = [];
    for (let seq = 0; seq < 3; seq += 1) {
      const frame = uploadFrames[seq + 1];
      assert.equal(frame.type, 'file_transfer_chunk');
      assert.equal(frame.seq, seq);
      assert.equal(frame.transfer_id, tid);
      const bin = atob(frame.data);
      for (let j = 0; j < bin.length; j += 1) reassembled.push(bin.charCodeAt(j));
    }
    assert.deepEqual(new Uint8Array(reassembled), payload);
    assert.deepEqual(uploadFrames[4], {
      type: 'file_transfer_end',
      transfer_id: tid,
      total_chunks: 3,
      total_bytes: 2500,
      sha256: expectedSha,
    });

    // Authoritative host completion resolves sendFile.
    hostControl.deliver({
      type: 'file_transfer_complete',
      transfer_id: tid,
      total_bytes: 2500,
      sha256: expectedSha,
    });
    const sendResult = await sendPromise;
    assert.equal(resolved, true);
    assert.equal(sendResult.totalBytes, 2500);
    assert.equal(sendResult.totalChunks, 3);
    assert.equal(sendResult.sha256, expectedSha);

    live.teardown();
  });

  // Permission enforcement: viewer or missing files_write/clipboard_read must block sendFile & drop clipboard replies.
  await withMockWebRtc(async () => {
    const clipboardReplies = [];
    const restrictedGrant = makeGrant({
      permissions: {
        control: true,
        clipboard_read: false,
        clipboard_write: false,
        clipboard_image: false,
        files_read: false,
        files_write: false,
      },
    });
    const { live, control } = await connectAuthenticatedWorkStream({
      grant: restrictedGrant,
      callbacks: { onClipboardText: (text) => clipboardReplies.push(text) },
      visit: 23,
    });
    control.deliver({ type: 'clipboard-text', text: 'must be ignored' });
    assert.deepEqual(clipboardReplies, []);

    await assert.rejects(
      () =>
        live.sendFile({
          name: 'blocked.txt',
          size: 4,
          type: 'text/plain',
          arrayBuffer: async () => new Uint8Array([1, 2, 3, 4]).buffer,
        }),
      (err) => err?.code === 'files-write-denied',
    );
    assert.equal(control.sent.length, 0);
    live.teardown();
  });
});

test('WorkStream wires work-audio track mute/enable, clipboard images, shared folders, downloads and cancel', async () => {
  await withMockWebRtc(async () => {
    const audioTracksSeen = [];
    const clipboardImages = [];
    const sharedFoldersUpdates = [];
    const folderListings = [];
    const downloadedFiles = [];
    const grant = makeGrant({
      shared_folders: [{ id: 1, name: 'Projects', read_only: false }],
    });
    assert.deepEqual(grant.sharedFolders, [{ id: 1, name: 'Projects', readOnly: false }]);

    const { live, pc, control } = await connectAuthenticatedWorkStream({
      grant,
      callbacks: {
        onAudioStream: (_stream, track) => audioTracksSeen.push(track),
        onClipboardImage: (img) => clipboardImages.push(img),
        onSharedFoldersUpdated: (folders) => sharedFoldersUpdates.push(folders),
        onFolderListing: (listing) => folderListings.push(listing),
        onFileDownloaded: (file) => downloadedFiles.push(file),
      },
      visit: 31,
    });

    // B1: Only dedicated work-audio track is accepted; random audio track IDs are stopped & rejected.
    let wrongStopped = false;
    const wrongAudioTrack = { id: 'unexpected-audio', kind: 'audio', enabled: true, stop() { wrongStopped = true; } };
    pc.ontrack({ track: wrongAudioTrack, streams: [] });
    assert.equal(audioTracksSeen.length, 0, 'non-work-audio track must be rejected');
    assert.equal(wrongAudioTrack.enabled, false);
    assert.equal(wrongStopped, true);

    let stopped = false;
    const fakeAudioTrack = {
      id: work.WORK_AUDIO_TRACK_ID,
      kind: 'audio',
      enabled: true,
      stop() { stopped = true; },
    };
    pc.ontrack({ track: fakeAudioTrack, streams: [{ id: work.WORK_AUDIO_TRACK_ID }] });
    assert.equal(audioTracksSeen.length, 1);
    assert.equal(live.hasAudioTrack(), true);
    assert.equal(fakeAudioTrack.enabled, true);
    live.setPlaybackEnabled(false);
    assert.equal(fakeAudioTrack.enabled, false);
    live.setPlaybackEnabled(true);
    assert.equal(fakeAudioTrack.enabled, true);

    // H2 & H3: Clipboard image send/receive over work-control (PNG only on wire; JPEG/SVG rejected; acked by clipboard_written).
    const pngBytes = work.base64ToBytes(VALID_PNG_B64);
    const sendImgPromise = live.sendClipboardImage('image/png', pngBytes);
    assert.equal(control.sent[0].type, 'clipboard_write_image');
    assert.equal(control.sent[0].mime, 'image/png');
    assert.equal(control.sent[0].byte_length, pngBytes.byteLength);
    control.deliver({ type: 'clipboard_written' });
    assert.equal(await sendImgPromise, true);

    await assert.rejects(
      () => live.sendClipboardImage('image/svg+xml', pngBytes),
      (err) => err?.code === 'unsupported-image-mime',
    );
    await assert.rejects(
      () => live.sendClipboardImage('image/jpeg', pngBytes),
      (err) => err?.code === 'unsupported-image-mime',
    );

    const readImgPromise = live.requestClipboardImage();
    assert.deepEqual(control.sent[1], { type: 'clipboard_read_image' });
    control.deliver({ type: 'clipboard-image', mime: 'image/png', data: VALID_PNG_B64, byte_length: pngBytes.byteLength });
    const receivedImg = await readImgPromise;
    assert.equal(receivedImg.byteLength, pngBytes.byteLength);
    assert.deepEqual(receivedImg.bytes, pngBytes);
    assert.equal(clipboardImages.length, 1);

    // Shared folder browsing, cursor pagination, and path safety.
    const sharesPromise = live.listSharedFolders();
    assert.deepEqual(control.sent[2], { type: 'files_list_shares', generation: 5 });
    control.deliver({
      type: 'files-shares',
      policy_revision: 4,
      shared_folders: [
        { id: 1, name: 'Projects', read_only: false },
        { id: 2, name: 'Reports', read_only: true },
      ],
    });
    const sharesRes = await sharesPromise;
    assert.equal(sharesRes.policyRevision, 4);
    assert.equal(sharedFoldersUpdates[0].length, 2);
    assert.equal(sharedFoldersUpdates[0][1].readOnly, true);

    await assert.rejects(
      () => live.browseSharedFolder(1, '../escape'),
      (err) => err?.code === 'invalid-file-path',
    );
    assert.equal(control.sent.length, 3, 'traversal path must be rejected');

    const browsePromise = live.browseSharedFolder(1, 'src/docs');
    assert.deepEqual(control.sent[3], { type: 'files_list', generation: 5, share_id: 1, path: 'src/docs' });
    control.deliver({
      type: 'files-list',
      share_id: 1,
      path: 'src/docs',
      next_cursor: 'page-2',
      entries: [
        { name: 'notes.txt', path: 'src/docs/notes.txt', kind: 'file', size: 12 },
        { name: '..', path: '..', kind: 'directory', size: 0 },
      ],
    });
    const page1 = await browsePromise;
    assert.equal(page1.entries.length, 1);
    assert.equal(page1.entries[0].name, 'notes.txt');
    assert.equal(page1.nextCursor, 'page-2');

    // M4: Send continuation cursor back in `cursor` field.
    const page2Promise = live.browseSharedFolder(1, 'src/docs', 'page-2');
    assert.deepEqual(control.sent[4], {
      type: 'files_list',
      generation: 5,
      share_id: 1,
      path: 'src/docs',
      cursor: 'page-2',
    });
    control.deliver({ type: 'files-list', share_id: 1, path: 'src/docs', entries: [] });
    await page2Promise;

    // B3: File download chunk reassembly with strict header, chunk metadata & SHA-256 verification (2 chunks at 1024B).
    const dlId = live.requestFileDownload(1, 'src/docs/notes.txt', 'notes.txt');
    const dlBytes = new Uint8Array(1500);
    for (let i = 0; i < dlBytes.length; i += 1) dlBytes[i] = (i * 13) & 0xff;
    const dlSha = createHash('sha256').update(dlBytes).digest('hex');
    control.deliver({
      type: 'file_download_start',
      transfer_id: dlId,
      name: 'notes.txt',
      mime: 'application/octet-stream',
      size: dlBytes.byteLength,
      chunk_size: 1024,
      sha256: dlSha,
    });
    control.deliver({
      type: 'file_download_chunk',
      transfer_id: dlId,
      seq: 0,
      offset: 0,
      byte_length: 1024,
      data: work.bytesToBase64(dlBytes.subarray(0, 1024)),
    });
    control.deliver({
      type: 'file_download_chunk',
      transfer_id: dlId,
      seq: 1,
      offset: 1024,
      byte_length: 476,
      data: work.bytesToBase64(dlBytes.subarray(1024)),
    });
    control.deliver({
      type: 'file_download_end',
      transfer_id: dlId,
      total_bytes: dlBytes.byteLength,
      total_chunks: 2,
      sha256: dlSha,
    });
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(downloadedFiles.length, 1);
    assert.deepEqual(downloadedFiles[0].bytes, dlBytes);

    // Tampered SHA-256 on file_download_end must be rejected visibly and never published.
    const badUpdates = [];
    const { live: badLive, control: badControl } = await connectAuthenticatedWorkStream({
      callbacks: {
        onFileDownloaded: () => {
          throw new Error('corrupt download must never publish');
        },
        onFileTransferUpdate: (u) => badUpdates.push(u),
      },
      visit: 32,
    });
    const badDlId = badLive.requestFileDownload(1, 'tampered.bin', 'tampered.bin');
    badControl.deliver({
      type: 'file_download_start',
      transfer_id: badDlId,
      name: 'tampered.bin',
      mime: 'application/octet-stream',
      size: 4,
      chunk_size: 16384,
    });
    badControl.deliver({
      type: 'file_download_chunk',
      transfer_id: badDlId,
      seq: 0,
      offset: 0,
      byte_length: 4,
      data: work.bytesToBase64(new Uint8Array([1, 2, 3, 4])),
    });
    badControl.deliver({
      type: 'file_download_end',
      transfer_id: badDlId,
      total_bytes: 4,
      total_chunks: 1,
      sha256: '0'.repeat(64),
    });
    await new Promise((r) => setTimeout(r, 15));
    assert.ok(badUpdates.some((u) => u.transferId === badDlId && u.state === 'failed' && /SHA-256/i.test(u.message)));
    badLive.teardown();

    // Large clipboard (>48 KiB) uses work_fragment (<=32 KiB raw UTF-8 per slice, seq starting at 0) and reassembles cleanly.
    const bigText = 'A'.repeat(70 * 1024);
    const sentBeforeFrag = control.sent.length;
    const bigSendPromise = live.sendClipboardText(bigText);
    const fragments = control.sent.slice(sentBeforeFrag);
    assert.ok(fragments.length >= 3, '70 KiB clipboard text must split into >=3 work_fragment frames');
    for (let i = 0; i < fragments.length; i += 1) {
      assert.equal(fragments[i].type, 'work_fragment');
      assert.equal(fragments[i].seq, i);
      assert.equal(fragments[i].total, fragments.length);
      const rawChunk = work.base64ToBytes(fragments[i].data);
      assert.ok(rawChunk.byteLength > 0 && rawChunk.byteLength <= 32 * 1024);
    }
    control.deliver({ type: 'clipboard_written' });
    await bigSendPromise;

    // Reassemble incoming large clipboard text via work_fragment.
    const receivedBig = [];
    const { live: fragLive, ws: fragWs, control: fragControl } = await connectAuthenticatedWorkStream({
      callbacks: { onClipboardText: (t) => receivedBig.push(t) },
      visit: 33,
    });
    const bigPayloadBytes = new TextEncoder().encode(JSON.stringify({ type: 'clipboard-text', text: bigText }));
    const chunkSize = 32 * 1024;
    const totalFrags = Math.ceil(bigPayloadBytes.byteLength / chunkSize);
    for (let seq = 0; seq < totalFrags; seq += 1) {
      const slice = bigPayloadBytes.subarray(seq * chunkSize, (seq + 1) * chunkSize);
      fragControl.deliver({
        type: 'work_fragment',
        id: 'host-frag-1',
        seq,
        total: totalFrags,
        data: work.bytesToBase64(slice),
      });
    }
    assert.deepEqual(receivedBig, [bigText]);

    // H7 & H8: Presentation switch & single-panel display config await authoritative host replies.
    const presPromise = fragLive.switchPresentation('desktop', { disconnectViewers: true });
    assert.equal(fragWs.sent[fragWs.sent.length - 1].type, 'work-switch-presentation');
    assert.equal(fragWs.sent[fragWs.sent.length - 1].presentation_id, 'desktop');
    assert.equal(fragWs.sent[fragWs.sent.length - 1].disconnect_viewers, true);
    // Stale generation must be ignored.
    fragWs.receive({ type: 'presentation-changed', generation: 4, presentation_id: 'apps' });
    fragWs.receive({ type: 'presentation-changed', generation: 5, presentation_id: 'desktop' });
    assert.equal(await presPromise, 'desktop');

    // Portrait 90° requires height >= width (`displays.rs`).
    await assert.rejects(
      () => fragLive.configureDisplay({ displayId: 'd1', width: 2560, height: 1440, scalePercent: 150, orientation: 90 }),
      (err) => err?.code === 'invalid-display-config',
    );
    const dispPromise = fragLive.configureDisplay({
      displayId: 'd1',
      width: 1440,
      height: 2560,
      scalePercent: 133,
      orientation: 90,
    });
    assert.equal(fragWs.sent[fragWs.sent.length - 1].type, 'work-configure-display');
    assert.equal(fragWs.sent[fragWs.sent.length - 1].scale_percent, 133);
    assert.equal(fragWs.sent[fragWs.sent.length - 1].orientation, 90);
    fragWs.receive({
      type: 'display-changed',
      display_id: 'd1',
      displays: [{ id: 'd1', label: 'Primary Work', width: 1440, height: 2560, scale_percent: 133, orientation: 90, primary: true }],
    });
    const confirmedDisp = await dispPromise;
    assert.equal(confirmedDisp.displays[0].scalePercent, 133);
    fragLive.teardown();

    // Upload cancellation via AbortSignal / cancelFileTransfer.
    const abortCtrl = new AbortController();
    abortCtrl.abort();
    await assert.rejects(
      () =>
        live.sendFile(
          {
            name: 'cancelled.bin',
            size: 16,
            type: 'application/octet-stream',
            arrayBuffer: async () => new Uint8Array(16).buffer,
          },
          undefined,
          undefined,
          { signal: abortCtrl.signal },
        ),
      (err) => err?.code === 'transfer-cancelled',
    );

    live.teardown();
    assert.equal(fakeAudioTrack.enabled, false);
    assert.equal(stopped, true);
  });
});

test('WorkToolbar, WorkClipboardPanel and WorkFilesPanel render complete granted controls and hide ungranted ones', () => {
  const fullCaps = {
    control: true,
    clipboardRead: true,
    clipboardWrite: true,
    clipboardImage: true,
    filesRead: true,
    filesWrite: true,
    playback: true,
    microphone: true,
    handoff: true,
    manageAudience: true,
    restartWorkstation: true,
    endWorkstation: true,
  };
  const toolbarHtml = render(WorkToolbar, {
    props: {
      hostName: 'Studio PC',
      role: 'controller',
      generation: 4,
      remainingGrantSec: 600,
      capabilities: fullCaps,
      indicators: {
        microphoneActive: false,
        recordingActive: false,
        sharingDesktop: false,
        viewerCount: 1,
        inputCaptured: true,
      },
      volume: 0.75,
      clipboardUnread: true,
      activeTransferCount: 2,
      onreleaseinput: () => {},
      onswitchdisplay: () => {},
      onswitchpresentation: () => {},
      ontogglemute: () => {},
      onvolumechange: () => {},
      ontogglemic: () => {},
      ontoggleclipboard: () => {},
      ontogglefiles: () => {},
      onhandoff: () => {},
      ontoggleaudience: () => {},
      ontogglediagnostics: () => {},
      ontogglefullscreen: () => {},
      ontogglepin: () => {},
      onthemechange: () => {},
      ondisconnect: () => {},
      onrestart: () => {},
      onend: () => {},
    },
  }).body;
  assert.match(toolbarHtml, /Input captured/);
  assert.match(toolbarHtml, /Workstation audio volume/);
  assert.match(toolbarHtml, /75%/);
  assert.match(toolbarHtml, /Clipboard/);
  assert.match(toolbarHtml, /Files/);

  const clipHtml = render(WorkClipboardPanel, {
    props: {
      capabilities: fullCaps,
      browserCaps: {
        secureContext: true,
        clipboardRead: true,
        clipboardWrite: true,
        clipboardImageRead: true,
        clipboardImageWrite: true,
        filePicker: true,
        audioOutput: true,
        microphone: true,
        fullscreen: true,
        pointerLock: true,
      },
      receivedText: 'build output',
      onsendtext: () => {},
      onsendimage: () => {},
      onrequesttext: () => {},
      onrequestimage: () => {},
      onclose: () => {},
    },
  }).body;
  assert.match(clipHtml, /Explicit gesture only/);
  assert.match(clipHtml, /Send text/);
  assert.match(clipHtml, /Paste image/);
  assert.match(clipHtml, /Get workstation image/);
  assert.match(clipHtml, /build output/);

  const filesHtml = render(WorkFilesPanel, {
    props: {
      capabilities: fullCaps,
      sharedFolders: [
        { id: 1, name: 'Projects', readOnly: false },
        { id: 2, name: 'Archive', readOnly: true },
      ],
      activeShareId: 1,
      listing: {
        shareId: 1,
        path: 'reports',
        entries: [
          { name: 'drafts', path: 'reports/drafts', kind: 'directory', size: 0 },
          { name: 'summary.pdf', path: 'reports/summary.pdf', kind: 'file', size: 2048 },
        ],
      },
      transfers: [
        {
          transferId: 'wf-4-1',
          direction: 'upload',
          name: 'design.png',
          state: 'in_progress',
          bytesTransferred: 512,
          totalBytes: 1024,
        },
      ],
      onselectshare: () => {},
      onbrowse: () => {},
      onrefresh: () => {},
      ondownload: () => {},
      onacceptoffer: () => {},
      ondeclineoffer: () => {},
      onuploadfiles: () => {},
      oncanceltransfer: () => {},
      onclose: () => {},
    },
  }).body;
  assert.match(filesHtml, /Files &amp; shared folders/);
  assert.match(filesHtml, /Projects/);
  assert.match(filesHtml, /Archive/);
  assert.match(filesHtml, /Read-only/);
  assert.match(filesHtml, /summary\.pdf/);
  assert.match(filesHtml, /Download/);
  assert.match(filesHtml, /Drag and drop files here/);
  assert.match(filesHtml, /design\.png/);
  assert.match(filesHtml, /50%/);
  assert.match(filesHtml, /Cancel/);
});


test('Wave 19B-Fix B3: unsolicited, duplicate, out-of-bounds, and empty download chunks are rejected and slot is held during SHA-256', async () => {
  await withMockWebRtc(async () => {
    const updates = [];
    const downloaded = [];
    const { live, control } = await connectAuthenticatedWorkStream({
      callbacks: {
        onFileTransferUpdate: (u) => updates.push(u),
        onFileDownloaded: (f) => downloaded.push(f),
      },
      visit: 41,
    });

    // 1) Unsolicited file_download_start is ignored completely.
    const bytes = new TextEncoder().encode('sneaky');
    const sha = createHash('sha256').update(bytes).digest('hex');
    control.deliver({ type: 'file_download_start', transfer_id: 'unsolicited-1', name: 'evil.exe', size: 6, chunk_size: 16384 });
    control.deliver({ type: 'file_download_chunk', transfer_id: 'unsolicited-1', seq: 0, offset: 0, byte_length: 6, data: work.bytesToBase64(bytes) });
    control.deliver({ type: 'file_download_end', transfer_id: 'unsolicited-1', total_bytes: 6, total_chunks: 1, sha256: sha });
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(downloaded.length, 0);
    assert.equal(live.getActiveDownloadCount(), 0);

    // 2) Duplicate file_download_start fails the download.
    const dupId = live.requestFileDownload(1, 'dup.txt', 'dup.txt');
    control.deliver({ type: 'file_download_start', transfer_id: dupId, name: 'dup.txt', size: 6, chunk_size: 16384 });
    control.deliver({ type: 'file_download_start', transfer_id: dupId, name: 'dup.txt', size: 6, chunk_size: 16384 });
    assert.ok(updates.some((u) => u.transferId === dupId && u.state === 'failed' && /duplicate/i.test(u.message)));
    assert.equal(live.getActiveDownloadCount(), 0);

    // 3) Empty chunk and offset mismatch fail immediately.
    const emptyId = live.requestFileDownload(1, 'empty.txt', 'empty.txt');
    control.deliver({ type: 'file_download_start', transfer_id: emptyId, name: 'empty.txt', size: 6, chunk_size: 16384 });
    control.deliver({ type: 'file_download_chunk', transfer_id: emptyId, seq: 0, offset: 0, byte_length: 0, data: '' });
    assert.ok(updates.some((u) => u.transferId === emptyId && u.state === 'failed'));

    const badOffsetId = live.requestFileDownload(1, 'off.txt', 'off.txt');
    control.deliver({ type: 'file_download_start', transfer_id: badOffsetId, name: 'off.txt', size: 6, chunk_size: 16384 });
    control.deliver({ type: 'file_download_chunk', transfer_id: badOffsetId, seq: 0, offset: 2, byte_length: 6, data: work.bytesToBase64(bytes) });
    assert.ok(updates.some((u) => u.transferId === badOffsetId && u.state === 'failed'));

    // 4) Concurrency slot (MAX_CONCURRENT_DOWNLOADS = 4) is held while async SHA-256 verification runs.
    const ids = [];
    for (let i = 0; i < work.MAX_CONCURRENT_DOWNLOADS; i += 1) {
      const id = live.requestFileDownload(1, `f${i}.txt`, `f${i}.txt`);
      ids.push(id);
      control.deliver({ type: 'file_download_start', transfer_id: id, name: `f${i}.txt`, size: 6, chunk_size: 16384 });
      control.deliver({ type: 'file_download_chunk', transfer_id: id, seq: 0, offset: 0, byte_length: 6, data: work.bytesToBase64(bytes) });
      control.deliver({ type: 'file_download_end', transfer_id: id, total_bytes: 6, total_chunks: 1, sha256: sha });
    }
    // Immediately after file_download_end, verification is async so all 4 slots are still held!
    assert.equal(live.getActiveDownloadCount(), work.MAX_CONCURRENT_DOWNLOADS);
    assert.throws(
      () => live.requestFileDownload(1, 'fifth.txt', 'fifth.txt'),
      (err) => err?.code === 'download-limit-reached',
    );
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(live.getActiveDownloadCount(), 0);
    assert.equal(downloaded.length, work.MAX_CONCURRENT_DOWNLOADS);
    live.teardown();
  });
});

test('Wave 19B-Fix H1, H2, H3, H4, H5, H9, M4, M5, M6 protocol contracts', async () => {
  await withMockWebRtc(async () => {
    let fakeNow = 1_700_000_000_000;
    const endedEvents = [];
    const suspendedEvents = [];
    const workErrors = [];

    // M5: 34 presentations (apps + desktop + 32 apps) preserved & audience `presentation` mapped.
    const manyPresentations = [
      { id: 'apps', kind: 'apps', label: 'Shared applications' },
      { id: 'desktop', kind: 'desktop', label: 'Full workstation desktop' },
      ...Array.from({ length: 32 }, (_, i) => ({ id: `app-${i + 1}`, kind: 'single_app', label: `App ${i + 1}` })),
    ];
    const grant = work.normalizeWorkAuthGrant(
      {
        grant_token: 'tok-m5',
        expires_at_ms: fakeNow + 600_000,
        host_name: 'Office PC',
        generation: 9,
        role: 'controller',
        permissions: {
          control: true,
          clipboard_read: true,
          clipboard_write: true,
          clipboard_image: false, // H3: explicit false must block image ops even though clipboard read/write are true
          files_read: true,
          files_write: true,
          playback: true,
          handoff: true,
          restart_workstation: true,
          end_workstation: true,
        },
        displays: [{ id: 'd1', label: 'Primary', width: 1920, height: 1080, primary: true }],
        presentations: manyPresentations,
        active_display_id: 'd1',
        active_presentation_id: 'apps',
        audience: [
          { id: 'v1', name: 'Viewer Pad', role: 'viewer', path: 'lan', presentation: 'app-32' },
        ],
      },
      fakeNow,
    );
    assert.equal(grant.presentations.length, 34, 'all 34 presentations must be retained');
    assert.equal(grant.audience[0].presentationLabel, 'App 32', 'authoritative `presentation` field must map to label');
    assert.equal(grant.permissions.clipboardImage, false, 'clipboard_image must never be inferred from clipboard_read/write');

    // H3: verify WorkClipboardPanel.svelte never uses fetch(data:...)
    const clipSource = readFileSync(join(workDir, 'WorkClipboardPanel.svelte'), 'utf8');
    assert.equal(/fetch\s*\(\s*receivedImageUrl|fetch\s*\(\s*[`'"]data:/i.test(clipSource), false);

    const { live, pc, control } = await connectAuthenticatedWorkStream({
      grant,
      callbacks: {
        onEnded: (e) => endedEvents.push(e),
        onTransportSuspended: (s) => suspendedEvents.push(s),
        onWorkError: (e) => workErrors.push(e),
      },
      options: { now: () => fakeNow },
      visit: 50,
    });
    const input = pc.channels.find((c) => c.label === 'input');

    // H3: clipboard image denied when clipboard_image !== true.
    await assert.rejects(
      () => live.sendClipboardImage('image/png', work.base64ToBytes(VALID_PNG_B64)),
      (err) => err?.code === 'clipboard-write-denied',
    );
    await assert.rejects(
      () => live.requestClipboardImage(),
      (err) => err?.code === 'clipboard-read-denied',
    );

    // H2: Serialized FIFO RPC queue + real work-error refusal propagation.
    const firstWrite = live.sendClipboardText('first');
    const secondWrite = live.sendClipboardText('second');
    assert.equal(control.sent.length, 1, 'second non-correlated RPC must queue behind first');
    control.deliver({ type: 'work_error', message: 'Clipboard quota exceeded' });
    await assert.rejects(() => firstWrite, /Clipboard quota exceeded/);
    assert.equal(control.sent.length, 2, 'second RPC dispatches after first settles');
    control.deliver({ type: 'clipboard_written' });
    assert.equal(await secondWrite, true);
    assert.ok(workErrors.some((e) => /Clipboard quota exceeded/.test(e.message)));

    // H1: Upload rejects on mismatched SHA-256 in file_transfer_complete.
    const upBytes = new TextEncoder().encode('hello upload');
    const badUploadPromise = live.sendFile({
      name: 'bad.txt',
      size: upBytes.byteLength,
      type: 'text/plain',
      arrayBuffer: async () => upBytes.buffer,
    });
    await new Promise((r) => setTimeout(r, 10));
    const startFrame = control.sent.find((m) => m.type === 'file_transfer_start');
    control.deliver({
      type: 'file_transfer_complete',
      transfer_id: startFrame.transfer_id,
      total_bytes: upBytes.byteLength,
      sha256: 'f'.repeat(64),
    });
    await assert.rejects(() => badUploadPromise, (err) => err?.code === 'upload-verification-failed');

    // H4: releaseAll sends held key-up on input channel AND release-input on work-control.
    live.send({ type: 'key', code: 0x41, down: true });
    const controlBeforeRel = control.sent.length;
    live.releaseAll();
    assert.ok(input.sent.some((m) => m.type === 'key' && m.code === 0x41 && m.down === false));
    assert.deepEqual(control.sent[controlBeforeRel], { type: 'release-input' });

    // H9: Fragment >128B ID is rejected & 3-part message at 0s / 14s / 28s exceeds hard 15s createdAt TTL and is evicted!
    const receivedClipAfterFrag = [];
    const { live: fragCheckLive, control: fragCheckControl } = await connectAuthenticatedWorkStream({
      callbacks: { onClipboardText: (t) => receivedClipAfterFrag.push(t) },
      options: { now: () => fakeNow },
      visit: 55,
    });

    fragCheckControl.deliver({
      type: 'work_fragment',
      id: 'x'.repeat(129),
      seq: 0,
      total: 1,
      data: work.bytesToBase64(new TextEncoder().encode('{"type":"clipboard-text","text":"bad"}')),
    });
    assert.equal(fragCheckLive.getPendingFragmentCount(), 0);

    // 0s: seq 0 arrives
    fragCheckControl.deliver({
      type: 'work_fragment',
      id: 'sliding-ttl-test',
      seq: 0,
      total: 3,
      data: work.bytesToBase64(new TextEncoder().encode('{"type":"clipboard-text",')),
    });
    assert.equal(fragCheckLive.getPendingFragmentCount(), 1);
    // 14s: seq 1 arrives (must NOT refresh createdAt!)
    fakeNow += 14_000;
    fragCheckControl.deliver({
      type: 'work_fragment',
      id: 'sliding-ttl-test',
      seq: 1,
      total: 3,
      data: work.bytesToBase64(new TextEncoder().encode('"text":')),
    });
    assert.equal(fragCheckLive.getPendingFragmentCount(), 1);
    // 28s (14s after seq 1, 28s after seq 0 > 15s hard deadline): seq 2 must be REJECTED and entry evicted!
    fakeNow += 14_000;
    fragCheckControl.deliver({
      type: 'work_fragment',
      id: 'sliding-ttl-test',
      seq: 2,
      total: 3,
      data: work.bytesToBase64(new TextEncoder().encode('"should-not-reassemble"}')),
    });
    assert.deepEqual(receivedClipAfterFrag, [], '0s/14s/28s fragmented message must be rejected by hard createdAt TTL');
    assert.equal(fragCheckLive.getPendingFragmentCount(), 0, 'expired fragment entry must be evicted');
    assert.equal(fragCheckLive.getPendingFragmentBytes(), 0, 'expired fragment bytes must be freed');
    fragCheckLive.teardown();

    // H9: Cancellable backpressure drain wakes immediately on AbortSignal.
    control.bufferedAmount = 512 * 1024;
    const drainAbort = new AbortController();
    const drainUpload = live.sendFile(
      {
        name: 'big.bin',
        size: 1024,
        type: 'application/octet-stream',
        arrayBuffer: async () => new Uint8Array(1024).buffer,
      },
      undefined,
      1024,
      { signal: drainAbort.signal },
    );
    await new Promise((r) => setTimeout(r, 5));
    drainAbort.abort();
    await assert.rejects(() => drainUpload, (err) => err?.code === 'transfer-cancelled');
    control.bufferedAmount = 0;

    // H5: iceConnectionState disconnected immediately suspends media & input, and control close terminates.
    pc.iceConnectionState = 'disconnected';
    pc.oniceconnectionstatechange?.();
    assert.deepEqual(suspendedEvents, [true]);
    pc.iceConnectionState = 'connected';
    pc.connectionState = 'connected';
    pc.oniceconnectionstatechange?.();
    assert.deepEqual(suspendedEvents, [true, false]);

    control.close();
    assert.equal(endedEvents.length, 1, 'control channel close must terminate session consistently');
  });

  // M6: Terminal lifecycle confirmation honesty (confirmed vs unconfirmed socket close).
  await withMockWebRtc(async () => {
    const { live: live1, ws: ws1 } = await connectAuthenticatedWorkStream({ visit: 61, attachControl: false });
    const endPromise = live1.endWorkstation(500);
    ws1.receive({ type: 'workstation-ended' });
    assert.equal((await endPromise).confirmed, true, 'explicit host ack resolves confirmed: true');

    const { live: live2, ws: ws2 } = await connectAuthenticatedWorkStream({ visit: 62, attachControl: false });
    const unackedPromise = live2.restartWorkstation(500);
    ws2.close('network drop');
    assert.equal((await unackedPromise).confirmed, false, 'socket close without ack must report confirmed: false');
  });

  // M4: Write-only share renders upload-only panel without directory browse controls and rejects browseSharedFolder.
  const writeOnlyHtml = render(WorkFilesPanel, {
    props: {
      capabilities: {
        control: true,
        clipboardRead: false,
        clipboardWrite: false,
        clipboardImage: false,
        filesRead: false,
        filesWrite: true,
        playback: false,
        microphone: false,
        handoff: false,
        manageAudience: false,
        restartWorkstation: false,
        endWorkstation: false,
      },
      sharedFolders: [{ id: 1, name: 'Dropzone', readOnly: false }],
      activeShareId: 1,
      offers: [],
      transfers: [],
      onselectshare: () => {},
      onbrowse: () => {},
      onrefresh: () => {},
      ondownload: () => {},
      onacceptoffer: () => {},
      ondeclineoffer: () => {},
      onuploadfiles: () => {},
      oncanceltransfer: () => {},
      onclose: () => {},
    },
  }).body;
  assert.match(writeOnlyHtml, /Upload-only permission/);
  assert.doesNotMatch(writeOnlyHtml, /Incoming host offers/);
  assert.doesNotMatch(writeOnlyHtml, /Choose a shared folder to browse/);
});

test('Wave 19B-Fix H7: validateWorkDisplayConfig enforces exact displays.rs bounds, even width, orientation and 1% scale', () => {
  assert.equal(work.validateWorkDisplayConfig({ displayId: 'd1', width: 200, height: 200, scalePercent: 100, orientation: 0 }).valid, true);
  assert.equal(work.validateWorkDisplayConfig({ displayId: 'd1', width: 8192, height: 4320, scalePercent: 500, orientation: 180 }).valid, true);
  assert.equal(work.validateWorkDisplayConfig({ displayId: 'd1', width: 1080, height: 1920, scalePercent: 133, orientation: 90 }).valid, true);
  assert.equal(work.validateWorkDisplayConfig({ displayId: 'd1', width: 199, height: 200, scalePercent: 100, orientation: 0 }).valid, false);
  assert.equal(work.validateWorkDisplayConfig({ displayId: 'd1', width: 1921, height: 1080, scalePercent: 100, orientation: 0 }).valid, false, 'odd width rejected');
  assert.equal(work.validateWorkDisplayConfig({ displayId: 'd1', width: 1920, height: 1080, scalePercent: 100, orientation: 90 }).valid, false, 'landscape dims on portrait rejected');
  assert.equal(work.validateWorkDisplayConfig({ displayId: 'd1', width: 1080, height: 1920, scalePercent: 100, orientation: 0 }).valid, false, 'portrait dims on landscape rejected');
  assert.equal(work.validateWorkDisplayConfig({ displayId: 'd1', width: 1920, height: 1080, scalePercent: 501, orientation: 0 }).valid, false);
  assert.equal(work.validateWorkDisplayConfig({ displayId: 'd1', width: 1920, height: 1080, scalePercent: 125.5, orientation: 0 }).valid, false);
});

test('Wave 19B-Fix2 B3: duplicate file_download_start during async SHA-256 verification keeps all 4 slots reserved until verifier settles', async () => {
  await withMockWebRtc(async () => {
    const updates = [];
    const downloaded = [];
    const { live, control } = await connectAuthenticatedWorkStream({
      callbacks: {
        onFileTransferUpdate: (u) => updates.push(u),
        onFileDownloaded: (f) => downloaded.push(f),
      },
      visit: 71,
    });

    const bytes = new TextEncoder().encode('verify-slot-hold');
    const sha = createHash('sha256').update(bytes).digest('hex');

    // Fill all 4 concurrent slots into async `verifying` state.
    const ids = [];
    for (let i = 0; i < work.MAX_CONCURRENT_DOWNLOADS; i += 1) {
      const id = live.requestFileDownload(1, `hold-${i}.txt`, `hold-${i}.txt`);
      ids.push(id);
      control.deliver({ type: 'file_download_start', transfer_id: id, name: `hold-${i}.txt`, size: bytes.byteLength, chunk_size: 16384, sha256: sha });
      control.deliver({ type: 'file_download_chunk', transfer_id: id, seq: 0, offset: 0, byte_length: bytes.byteLength, data: work.bytesToBase64(bytes) });
      control.deliver({ type: 'file_download_end', transfer_id: id, total_bytes: bytes.byteLength, total_chunks: 1, sha256: sha });
    }
    assert.equal(live.getActiveDownloadCount(), work.MAX_CONCURRENT_DOWNLOADS);

    // Send duplicate file_download_start on slot 0 while it is actively verifying!
    control.deliver({ type: 'file_download_start', transfer_id: ids[0], name: 'hold-0.txt', size: bytes.byteLength, chunk_size: 16384, sha256: sha });

    // Slot 0 MUST remain reserved until its in-flight verifier settles — 5th download MUST still be rejected!
    assert.equal(live.getActiveDownloadCount(), work.MAX_CONCURRENT_DOWNLOADS, 'duplicate start during verifying must NOT release concurrency slot early');
    assert.throws(
      () => live.requestFileDownload(1, 'fifth-sneak.txt', 'fifth-sneak.txt'),
      (err) => err?.code === 'download-limit-reached',
      '5th download must be rejected while 4 verifiers are still in flight',
    );
    assert.ok(updates.some((u) => u.transferId === ids[0] && u.state === 'failed' && /duplicate/i.test(u.message)));

    // Once verifiers settle, slot 0 is discarded (never published) and slots return to 0.
    await new Promise((r) => setTimeout(r, 25));
    assert.equal(live.getActiveDownloadCount(), 0);
    assert.equal(downloaded.length, work.MAX_CONCURRENT_DOWNLOADS - 1);
    assert.equal(downloaded.some((f) => f.transferId === ids[0]), false, 'aborted verifying download must never publish');
    // Now a 5th download can start cleanly.
    const fifthId = live.requestFileDownload(1, 'fifth-ok.txt', 'fifth-ok.txt');
    assert.ok(fifthId);
    live.teardown();
  });
});

test('Wave 19B-Fix2 H1: late mismatched file_transfer_complete and generic updates after upload timeout keep upload failed', async () => {
  await withMockWebRtc(async () => {
    const updates = [];
    const { live, control } = await connectAuthenticatedWorkStream({
      callbacks: { onFileTransferUpdate: (u) => updates.push(u) },
      visit: 72,
    });

    const payload = new TextEncoder().encode('timed-out upload payload');
    await assert.rejects(
      () =>
        live.sendFile(
          {
            name: 'timeout.txt',
            size: payload.byteLength,
            type: 'text/plain',
            arrayBuffer: async () => payload.buffer,
          },
          undefined,
          undefined,
          { transferId: 'wf-5-timeout', ackTimeoutMs: 25 },
        ),
      (err) => err?.code === 'upload-timeout',
    );
    assert.ok(updates.some((u) => u.transferId === 'wf-5-timeout' && u.state === 'failed'));

    // Late file_transfer_complete with wrong digest & size (and even matching digest/size) must be strictly ignored.
    control.deliver({
      type: 'file_transfer_complete',
      transfer_id: 'wf-5-timeout',
      total_bytes: 999999,
      sha256: '0'.repeat(64),
    });
    control.deliver({
      type: 'file_transfer_complete',
      transfer_id: 'wf-5-timeout',
      total_bytes: payload.byteLength,
      sha256: createHash('sha256').update(payload).digest('hex'),
    });
    control.deliver({
      type: 'file_transfer_status',
      transfer_id: 'wf-5-timeout',
      status: 'completed',
    });

    assert.equal(
      updates.some((u) => u.transferId === 'wf-5-timeout' && u.state === 'completed'),
      false,
      'timed-out upload must never transition to completed',
    );
    live.teardown();
  });
});

test('Wave 19B-Fix2 H2: uncorrelated RPC A timeout desyncs control pipe so late A reply can never complete RPC B', async () => {
  await withMockWebRtc(async () => {
    const controlReadyEvents = [];
    const { live, control } = await connectAuthenticatedWorkStream({
      callbacks: { onControlReady: (r) => controlReadyEvents.push(r) },
      visit: 73,
    });

    const reqA = live.sendClipboardText('request-A', { timeoutMs: 25 });
    const reqB = live.sendClipboardText('request-B');
    assert.equal(control.sent.length, 1, 'only request A should be transmitted before settling');

    await assert.rejects(() => reqA, (err) => err?.code === 'control-timeout');
    await assert.rejects(() => reqB, (err) => err?.code === 'control-channel-desynced');
    assert.equal(control.sent.length, 1, 'request B must NEVER be transmitted on a desynchronized channel');
    assert.equal(live.isControlReady(), false);
    assert.deepEqual(controlReadyEvents, [true, false]);

    // Late clipboard_written from A arrives — must be ignored and must not re-enable or resolve new RPC C.
    control.deliver({ type: 'clipboard_written' });
    await assert.rejects(
      () => live.sendClipboardText('request-C'),
      (err) => err?.code === 'control-channel-desynced',
    );
    assert.equal(control.sent.length, 1);
    live.teardown();
  });
});

test('Wave 19B-Fix2 H3: synthetic oversized PNG/JPEG/WebP headers are rejected BEFORE createImageBitmap is called', async (t) => {
  let bitmapCalls = 0;
  const prevCreateImageBitmap = globalThis.createImageBitmap;
  globalThis.createImageBitmap = async () => {
    bitmapCalls += 1;
    throw new Error('createImageBitmap must not be invoked for oversized or invalid headers');
  };
  t.after(() => {
    globalThis.createImageBitmap = prevCreateImageBitmap;
  });

  const makeBlob = (bytes, type) => ({
    size: bytes.byteLength,
    type,
    slice: (start, end) => ({
      arrayBuffer: async () => bytes.slice(start, end).buffer,
    }),
    arrayBuffer: async () => bytes.buffer.slice(bytes.byteOffset, bytes.byteOffset + bytes.byteLength),
  });

  // 1) Oversized PNG (4096x4096 = 16,777,216 pixels > 8 MiB pixel budget).
  const bigPng = new Uint8Array(24);
  bigPng.set([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52], 0);
  new DataView(bigPng.buffer).setUint32(16, 4096, false);
  new DataView(bigPng.buffer).setUint32(20, 4096, false);
  await assert.rejects(() => work.transcodeClipboardImageToPng(makeBlob(bigPng, 'image/png')), (err) => err?.code === 'image-too-large');

  // 2) Oversized JPEG SOF0 (4096x4096) and SOF2 progressive (5000x3000).
  const makeJpeg = (sofMarker, width, height) => {
    const out = new Uint8Array([
      0xff, 0xd8, // SOI
      0xff, 0xe0, 0x00, 0x04, 0x00, 0x00, // dummy APP0
      0xff, sofMarker, 0x00, 0x0b, 0x08, // SOF len=11, precision=8
      (height >> 8) & 0xff, height & 0xff,
      (width >> 8) & 0xff, width & 0xff,
      0x01, 0x01, 0x11, 0x00,
      0xff, 0xd9, // EOI
    ]);
    return out;
  };
  await assert.rejects(() => work.transcodeClipboardImageToPng(makeBlob(makeJpeg(0xc0, 4096, 4096), 'image/jpeg')), (err) => err?.code === 'image-too-large');
  await assert.rejects(() => work.transcodeClipboardImageToPng(makeBlob(makeJpeg(0xc2, 5000, 3000), 'image/jpeg')), (err) => err?.code === 'image-too-large');
  assert.deepEqual(work.parseClipboardImageHeaderDimensions('image/jpeg', makeJpeg(0xc1, 640, 480)), { ok: true, width: 640, height: 480 });

  // 3) Oversized WebP VP8 (4096x4096), VP8L (4096x4096), and VP8X (9000x1000).
  const makeWebpVp8 = (width, height) => {
    const out = new Uint8Array(30);
    out.set([0x52, 0x49, 0x46, 0x46, 22, 0, 0, 0, 0x57, 0x45, 0x42, 0x50], 0); // RIFF..WEBP
    out.set([0x56, 0x50, 0x38, 0x20, 10, 0, 0, 0], 12); // "VP8 "
    out.set([0x00, 0x00, 0x00, 0x9d, 0x01, 0x2a], 20); // keyframe + start code
    new DataView(out.buffer).setUint16(26, width & 0x3fff, true);
    new DataView(out.buffer).setUint16(28, height & 0x3fff, true);
    return out;
  };
  const makeWebpVp8L = (width, height) => {
    const out = new Uint8Array(25);
    out.set([0x52, 0x49, 0x46, 0x46, 17, 0, 0, 0, 0x57, 0x45, 0x42, 0x50], 0);
    out.set([0x56, 0x50, 0x38, 0x4c, 5, 0, 0, 0], 12); // "VP8L"
    out[20] = 0x2f;
    const packed = ((width - 1) & 0x3fff) | (((height - 1) & 0x3fff) << 14);
    new DataView(out.buffer).setUint32(21, packed >>> 0, true);
    return out;
  };
  const makeWebpVp8X = (width, height) => {
    const out = new Uint8Array(30);
    out.set([0x52, 0x49, 0x46, 0x46, 22, 0, 0, 0, 0x57, 0x45, 0x42, 0x50], 0);
    out.set([0x56, 0x50, 0x38, 0x58, 10, 0, 0, 0], 12); // "VP8X"
    const w = width - 1;
    const h = height - 1;
    out[24] = w & 0xff; out[25] = (w >> 8) & 0xff; out[26] = (w >> 16) & 0xff;
    out[27] = h & 0xff; out[28] = (h >> 8) & 0xff; out[29] = (h >> 16) & 0xff;
    return out;
  };
  await assert.rejects(() => work.transcodeClipboardImageToPng(makeBlob(makeWebpVp8(4096, 4096), 'image/webp')), (err) => err?.code === 'image-too-large');
  await assert.rejects(() => work.transcodeClipboardImageToPng(makeBlob(makeWebpVp8L(4096, 4096), 'image/webp')), (err) => err?.code === 'image-too-large');
  await assert.rejects(() => work.transcodeClipboardImageToPng(makeBlob(makeWebpVp8X(9000, 1000), 'image/webp')), (err) => err?.code === 'image-too-large');
  assert.deepEqual(work.parseClipboardImageHeaderDimensions('image/webp', makeWebpVp8(320, 240)), { ok: true, width: 320, height: 240 });
  assert.deepEqual(work.parseClipboardImageHeaderDimensions('image/webp', makeWebpVp8L(128, 64)), { ok: true, width: 128, height: 64 });
  assert.deepEqual(work.parseClipboardImageHeaderDimensions('image/webp', makeWebpVp8X(1920, 1080)), { ok: true, width: 1920, height: 1080 });

  // 4) Unrecognized / corrupt header rejected before createImageBitmap.
  await assert.rejects(
    () => work.transcodeClipboardImageToPng(makeBlob(new Uint8Array([1, 2, 3, 4, 5, 6, 7, 8]), 'image/webp')),
    (err) => err?.code === 'invalid-clipboard-image',
  );
  assert.equal(bitmapCalls, 0, 'createImageBitmap must NEVER be called for oversized or unrecognized headers');
});

test('Wave 19B-Fix2 H5 & H9 timer: input blocked before work-ready, input close tears down cleanly, idle fragments expire via timer', async () => {
  await withMockWebRtc(async () => {
    const endedEvents = [];
    const suspendedEvents = [];
    const controlReadyEvents = [];
    const { live, pc } = await connectAuthenticatedWorkStream({
      callbacks: {
        onEnded: (e) => endedEvents.push(e),
        onTransportSuspended: (s) => suspendedEvents.push(s),
        onControlReady: (r) => controlReadyEvents.push(r),
      },
      options: { fragmentTtlMs: 30 },
      visit: 74,
      attachControl: false,
    });
    const input = pc.channels.find((c) => c.label === 'input');
    const control = attachHostControl(pc, false);

    // H5: Input must be blocked BEFORE work-ready!
    live.send({ type: 'key', code: 0x41, down: true });
    assert.equal(input.sent.length, 0, 'input must not be sent before work-ready');

    control.deliver({ type: 'work-ready' });
    live.send({ type: 'key', code: 0x41, down: true });
    assert.equal(input.sent.length, 1, 'input must send once work-ready is received');

    // H9: Scheduled timer proactively evicts idle partial fragments without any further ingress!
    control.deliver({
      type: 'work_fragment',
      id: 'idle-expire',
      seq: 0,
      total: 2,
      data: work.bytesToBase64(new TextEncoder().encode('{"type":"clipboard-text",')),
    });
    assert.equal(live.getPendingFragmentCount(), 1);
    await new Promise((r) => setTimeout(r, 55));
    assert.equal(live.getPendingFragmentCount(), 0, 'idle fragment must be evicted by scheduled timer');
    assert.equal(live.getPendingFragmentBytes(), 0);

    // H5: Closing input DataChannel alone immediately suspends input, clears controlReady, and tears down cleanly.
    input.close();
    assert.equal(live.isControlReady(), false);
    assert.equal(control.closed, true, 'control channel must close when input channel tears down attachment');
    assert.equal(endedEvents.length, 1, 'closing input channel alone must end the attachment cleanly');
    assert.ok(suspendedEvents.includes(true));
    assert.deepEqual(controlReadyEvents, [true, false]);
  });
});

test('Wave 19B-Fix2 H8: strict numeric generation rejects string "4", stale 3, and missing generation on presentation-changed and display-changed', async () => {
  await withMockWebRtc(async () => {
    const grantUpdates = [];
    const clipboardTexts = [];
    const { live, ws, control } = await connectAuthenticatedWorkStream({
      grant: makeGrant({ generation: 5 }),
      callbacks: {
        onGrantUpdated: (patch) => grantUpdates.push(patch),
        onClipboardText: (t) => clipboardTexts.push(t),
      },
      visit: 75,
    });

    // String generation "4", "5", stale numeric 3, and missing generation must all be rejected!
    ws.receive({ type: 'presentation-changed', generation: '4', presentation_id: 'desktop' });
    ws.receive({ type: 'presentation-changed', generation: '5', presentation_id: 'desktop' });
    ws.receive({ type: 'presentation-changed', generation: 3, presentation_id: 'desktop' });
    ws.receive({ type: 'presentation-changed', presentation_id: 'desktop' });

    ws.receive({ type: 'display-changed', generation: '4', display_id: 'd2', displays: [{ id: 'd2', label: 'Bad', width: 1280, height: 720, primary: true }] });
    ws.receive({ type: 'display-changed', generation: 3, display_id: 'd2', displays: [{ id: 'd2', label: 'Stale', width: 1280, height: 720, primary: true }] });
    ws.receive({ type: 'display-changed', display_id: 'd2', displays: [{ id: 'd2', label: 'Unsolicited', width: 1280, height: 720, primary: true }] });

    // Control event with mismatched or string generation must also be rejected!
    control.deliver({ type: 'clipboard-text', generation: '4', text: 'wrong-gen-str' });
    control.deliver({ type: 'clipboard-text', generation: 3, text: 'wrong-gen-num' });

    assert.deepEqual(grantUpdates, [], 'string/stale/missing generation events must never update active generation 5');
    assert.deepEqual(clipboardTexts, [], 'control events with wrong/string generation must be ignored');

    // In-flight presentation & display RPCs must also ignore string "4" and stale 3 until exact numeric 5 arrives!
    const presPromise = live.switchPresentation('desktop');
    ws.receive({ type: 'presentation-changed', generation: '4', presentation_id: 'apps' });
    ws.receive({ type: 'presentation-changed', generation: 3, presentation_id: 'apps' });
    ws.receive({ type: 'presentation-changed', generation: 5, presentation_id: 'desktop' });
    assert.equal(await presPromise, 'desktop');

    const dispPromise = live.switchDisplay('d1');
    ws.receive({ type: 'display-changed', generation: '4', display_id: 'd9', displays: [] });
    ws.receive({ type: 'display-changed', generation: 3, display_id: 'd9', displays: [] });
    ws.receive({ type: 'display-changed', generation: 5, display_id: 'd1', displays: [{ id: 'd1', label: 'Primary', width: 1920, height: 1080, primary: true }] });
    const dispRes = await dispPromise;
    assert.equal(dispRes.displayId, 'd1');
    live.teardown();
  });
});

test('Wave 19B-Fix2 M4, M5, M6: real host file_offer downloads end-to-end, unsolicited files_entries ignored, single_app mapped, audience-updated never confirms End', async () => {
  // M5: host audience `presentation: "single_app"` maps cleanly to human-readable "Single app".
  const mappedAudience = work.normalizeAudience([
    { id: 'v1', name: 'Viewer', role: 'viewer', path: 'lan', presentation: 'single_app' },
  ]);
  assert.equal(mappedAudience[0].presentationLabel, 'Single app');

  // M6: WorkAuthCard displays unconfirmed copy (never "Workstation session ended" or "Session closed").
  const unconfirmedEnding = work.describeWorkEnding('end-unconfirmed');
  assert.equal(unconfirmedEnding.unconfirmed, true);
  const unconfirmedHtml = render(WorkAuthCard, {
    props: {
      phase: 'disconnected',
      ending: unconfirmedEnding,
      onsubmit: () => {},
      oncancel: () => {},
      onretry: () => {},
      onthemechange: () => {},
      onopendiagnostics: () => {},
    },
  }).body;
  assert.match(unconfirmedHtml, /Requested — disconnected locally \(awaiting host confirmation\)/);
  assert.doesNotMatch(unconfirmedHtml, /Workstation session ended/);
  assert.doesNotMatch(unconfirmedHtml, /Session closed/);

  await withMockWebRtc(async () => {
    const offers = [];
    const downloaded = [];
    const listings = [];
    const { live, ws, control } = await connectAuthenticatedWorkStream({
      callbacks: {
        onFileOffer: (o) => offers.push(o),
        onFileDownloaded: (f) => downloaded.push(f),
        onFolderListing: (l) => listings.push(l),
      },
      visit: 76,
    });

    // M4-A: Real host-format file_offer (`files/browser.rs:153`) -> acceptFileOffer -> file_download_start -> verified download!
    const offerPayload = new TextEncoder().encode('offered file data');
    const offerSha = createHash('sha256').update(offerPayload).digest('hex');
    control.deliver({
      type: 'file_offer',
      transfer_id: 'host-offer-tok-1',
      total_bytes: offerPayload.byteLength,
      files: [{ name: 'contract.txt', size: offerPayload.byteLength }],
    });
    assert.equal(offers.length, 1);

    live.acceptFileOffer('host-offer-tok-1');
    assert.deepEqual(control.sent[control.sent.length - 1], {
      type: 'file_offer_accept',
      generation: 5,
      transfer_id: 'host-offer-tok-1',
    });
    assert.equal(live.getActiveDownloadCount(), 1, 'acceptFileOffer must reserve local download slot');

    control.deliver({
      type: 'file_download_start',
      transfer_id: 'host-offer-tok-1',
      name: 'contract.txt',
      size: offerPayload.byteLength,
      sha256: offerSha,
      chunk_size: 16384,
    });
    control.deliver({
      type: 'file_download_chunk',
      transfer_id: 'host-offer-tok-1',
      seq: 0,
      offset: 0,
      byte_length: offerPayload.byteLength,
      data: work.bytesToBase64(offerPayload),
    });
    control.deliver({
      type: 'file_download_end',
      transfer_id: 'host-offer-tok-1',
      total_bytes: offerPayload.byteLength,
      total_chunks: 1,
      sha256: offerSha,
    });
    await new Promise((r) => setTimeout(r, 20));
    assert.equal(downloaded.length, 1, 'accepted real host file_offer must download and verify end-to-end');
    assert.equal(downloaded[0].name, 'contract.txt');
    assert.deepEqual(downloaded[0].bytes, offerPayload);

    // M4-B: Unsolicited files_entries is ignored, and mismatched share/path/policy_revision is ignored!
    control.deliver({
      type: 'files_entries',
      share_id: 2,
      path: 'evil',
      entries: [{ name: 'unsolicited.txt', path: 'evil/unsolicited.txt', kind: 'file', size: 10 }],
    });
    assert.equal(listings.length, 0, 'unsolicited files_entries must be ignored');

    const sharesP = live.listSharedFolders();
    control.deliver({ type: 'files_shares', policy_revision: 7, shared_folders: [{ id: 1, name: 'Work', read_only: false }] });
    await sharesP;

    const listP = live.browseSharedFolder(1, 'docs');
    // Wrong share_id, wrong path, and wrong policy_revision must all be ignored!
    control.deliver({ type: 'files_entries', share_id: 2, path: 'docs', entries: [{ name: 'wrong-share.txt', path: 'docs/wrong-share.txt', kind: 'file', size: 1 }] });
    control.deliver({ type: 'files_entries', share_id: 1, path: 'other', entries: [{ name: 'wrong-path.txt', path: 'other/wrong-path.txt', kind: 'file', size: 1 }] });
    control.deliver({ type: 'files_entries', share_id: 1, path: 'docs', policy_revision: 6, entries: [{ name: 'stale-rev.txt', path: 'docs/stale-rev.txt', kind: 'file', size: 1 }] });
    assert.equal(listings.length, 0, 'mismatched files_entries must not resolve active browse');

    control.deliver({ type: 'files_list', share_id: 1, path: 'docs', entries: [{ name: 'real.txt', path: 'docs/real.txt', kind: 'file', size: 5 }] });
    const listRes = await listP;
    assert.equal(listRes.entries.length, 1);
    assert.equal(listRes.entries[0].name, 'real.txt');

    // M6: Unrelated `audience-updated` must NEVER confirm pending endWorkstation!
    const endPromise = live.endWorkstation(80);
    ws.receive({ type: 'audience-updated', audience: [] });
    const endResult = await endPromise;
    assert.equal(endResult.confirmed, false, 'audience-updated must NEVER confirm an End command');
  });
});

test('Wave 19B-Fix3 H2/H8/M4 sign-off: desync releases held keys, strict gen on offer/end/display, duplicate offer & clipboardRead gate', async () => {
  await withMockWebRtc(async () => {
    // H8-A: Generation 5 must ignore stale gen-4 terminal signal during auth AND stale gen-4 offer.
    const connectGen5 = work.WorkStream.connect(
      makeGrant({ generation: 5 }),
      { onMedia: () => {} },
      'wss://workstation.local/work/signal',
    );
    const ws = FakeWorkSocket.instances[0];
    ws.open();
    await new Promise((r) => setTimeout(r, 0));
    ws.receive({ type: 'revoked', generation: 4 });
    await new Promise((r) => setTimeout(r, 10));
    ws.receive({ type: 'work-authenticated', generation: 5, visit: 73, audience: [] });
    await new Promise((r) => setTimeout(r, 0));
    ws.receive({ type: 'offer', generation: 4, sdp: 'v=0\r\ns=wrong-gen\r\n' });
    await new Promise((r) => setTimeout(r, 15));
    assert.equal(FakePeerConnection.instances[0].remote ?? null, null, 'gen-4 offer must be ignored on gen-5 attach');
    ws.receive({ type: 'offer', generation: 5, sdp: 'v=0\r\ns=right-gen\r\n' });
    const live = await connectGen5;
    const pc = FakePeerConnection.instances[0];
    const control = attachHostControl(pc);
    const input = pc.channels.find((ch) => ch.label === 'work-input' || ch.label === 'input');
    input.readyState = 'open';
    input.onopen?.();

    // H8-B: Generationless display-changed for d2 must NOT satisfy pending switchDisplay('d1'),
    // and a stale gen-4 matching-requestType error must NOT reject a gen-5 command.
    const swP = live.switchDisplay('d1', 120);
    ws.receive({ type: 'error', requestType: 'work-switch-display', generation: 4, code: 'stale', message: 'old gen' });
    ws.receive({ type: 'display-changed', display_id: 'd2', displays: [{ id: 'd2', name: 'Other', width: 1280, height: 720 }] });
    await new Promise((r) => setTimeout(r, 15));
    ws.receive({ type: 'display-changed', display_id: 'd1', displays: [{ id: 'd1', name: 'Work 1', width: 1920, height: 1080 }] });
    const swRes = await swP;
    assert.equal(swRes.displayId, 'd1');

    // M4-A: Duplicate offer ID must NOT overwrite consented offer metadata (first.txt vs other.txt).
    const firstBytes = new TextEncoder().encode('first');
    const firstSha = createHash('sha256').update(firstBytes).digest('hex');
    control.deliver({
      type: 'file_offer',
      transfer_id: 'dup-offer-1',
      total_bytes: firstBytes.byteLength,
      files: [{ name: 'first.txt', size: firstBytes.byteLength }],
    });
    control.deliver({
      type: 'file_offer',
      transfer_id: 'dup-offer-1',
      total_bytes: 99,
      files: [{ name: 'other.txt', size: 99 }],
    });
    live.acceptFileOffer('dup-offer-1');
    // Host attempting to send other.txt must be rejected against original first.txt consent!
    control.deliver({
      type: 'file_download_start',
      transfer_id: 'dup-offer-1',
      name: 'other.txt',
      size: 99,
      sha256: firstSha,
      chunk_size: 16384,
    });
    assert.equal(live.getActiveDownloadCount(), 0, 'duplicate offer metadata swap must fail validation');

    // H2: Held key MUST be released on input channel BEFORE desyncControlChannel clears controlReady!
    input.sent.length = 0;
    live.send({ type: 'key', code: 'KeyA', down: true });
    await new Promise((r) => setTimeout(r, 20));
    await assert.rejects(() => live.sendClipboardText('stall', { timeoutMs: 30 }), (err) => err?.code === 'control-timeout');
    const keyUps = input.sent
      .map((raw) => (typeof raw === 'string' ? JSON.parse(raw) : raw))
      .filter((m) => m.type === 'key' && m.code === 'KeyA' && m.down === false);
    assert.ok(keyUps.length >= 1, 'desyncControlChannel must release held keys before disabling control');

    // H8-C: Generation 4 workstation-ended must NOT confirm gen-5 endWorkstation!
    const endP = live.endWorkstation(60);
    ws.receive({ type: 'workstation-ended', generation: 4 });
    const endRes = await endP;
    assert.equal(endRes.confirmed, false, 'gen-4 workstation-ended must not confirm gen-5 End');

    // M4-B: Offer acceptance requires BOTH filesRead AND clipboardRead (matching host browser.rs:577).
    const offersNoClip = [];
    const noClipGrant = makeGrant({
      generation: 6,
      permissions: {
        control: true,
        clipboardRead: false,
        clipboardWrite: true,
        filesRead: true,
        filesWrite: true,
        playback: true,
      },
    });
    const { live: liveNoClip, control: ctrl2 } = await connectAuthenticatedWorkStream({
      grant: noClipGrant,
      callbacks: { onFileOffer: (o) => offersNoClip.push(o) },
      visit: 74,
      offerSdp: 'v=0\r\ns=ok\r\n',
      includeOfferGeneration: true,
    });
    ctrl2.deliver({
      type: 'file_offer',
      transfer_id: 'no-clip-offer',
      total_bytes: 5,
      files: [{ name: 'secret.txt', size: 5 }],
    });
    assert.equal(offersNoClip.length, 0, 'file_offer must be ignored when clipboardRead is false');
    assert.throws(() => liveNoClip.acceptFileOffer('no-clip-offer'), /clipboard read/i);
    liveNoClip.teardown();
  });
});

test('viewer requestHandoff keeps video/audio live without suspend blackout while controller requestHandoff suspends and tears down', async () => {
  await withMockWebRtc(async () => {
    // 1. Viewer: Continue here must NEVER call suspendMediaAndInput() or disable video tracks.
    const viewerSuspends = [];
    const viewerGrant = makeGrant({
      role: 'viewer',
      generation: 11,
      permissions: {
        control: false,
        handoff: true,
        playback: false,
      },
    });
    const { live: viewerLive, ws: viewerWs, pc: viewerPc } = await connectAuthenticatedWorkStream({
      grant: viewerGrant,
      callbacks: { onTransportSuspended: (s) => viewerSuspends.push(s) },
      visit: 90,
      offerSdp: 'v=0\r\ns=viewer-offer\r\n',
      includeOfferGeneration: true,
      attachControl: false,
    });
    const videoTrack = { id: 'work-video', kind: 'video', enabled: true, stop() {} };
    viewerPc.ontrack({ track: videoTrack, streams: [] });
    assert.equal(videoTrack.enabled, true);

    // Confirmed handoff keeps viewer video track enabled and never fires suspend.
    const handoffOk = viewerLive.requestHandoff(200);
    assert.equal(videoTrack.enabled, true, 'viewer video track must remain enabled while awaiting handoff');
    assert.deepEqual(viewerSuspends, [], 'viewer handoff must never suspend media/input');
    viewerWs.receive({ type: 'handoff-complete', generation: 11 });
    assert.deepEqual(await handoffOk, { confirmed: true });
    assert.equal(videoTrack.enabled, true, 'viewer video track must stay enabled after handoff-complete');
    assert.deepEqual(viewerSuspends, []);

    // Refused handoff also keeps viewer video track enabled and stream open.
    const handoffRefused = viewerLive.requestHandoff(200);
    viewerWs.receive({ type: 'work-error', generation: 11, message: 'Controller declined handoff.' });
    const refusedRes = await handoffRefused;
    assert.equal(refusedRes.confirmed, false);
    assert.equal(refusedRes.rejected, true);
    assert.equal(videoTrack.enabled, true, 'viewer video track must remain live after handoff refusal');
    assert.deepEqual(viewerSuspends, []);

    // Timed-out handoff also keeps viewer video track enabled.
    const handoffTimeout = await viewerLive.requestHandoff(25);
    assert.equal(handoffTimeout.confirmed, false);
    assert.equal(videoTrack.enabled, true, 'viewer video track must remain live after handoff timeout');
    assert.deepEqual(viewerSuspends, []);
    viewerLive.teardown();

    // 2. Controller: requestHandoff suspends media & input immediately and tears down after host reply.
    const ctrlSuspends = [];
    const ctrlGrant = makeGrant({
      role: 'controller',
      generation: 12,
      permissions: { control: true, handoff: true, playback: true },
    });
    const { live: ctrlLive, ws: ctrlWs, pc: ctrlPc } = await connectAuthenticatedWorkStream({
      grant: ctrlGrant,
      callbacks: { onTransportSuspended: (s) => ctrlSuspends.push(s) },
      visit: 91,
      offerSdp: 'v=0\r\ns=ctrl-offer\r\n',
      includeOfferGeneration: true,
      attachControl: false,
    });
    const ctrlVideoTrack = { id: 'work-video', kind: 'video', enabled: true, stop() {} };
    ctrlPc.ontrack({ track: ctrlVideoTrack, streams: [] });
    const ctrlHandoff = ctrlLive.requestHandoff(200);
    assert.equal(ctrlVideoTrack.enabled, false, 'controller handoff suspends video track immediately');
    assert.deepEqual(ctrlSuspends, [true]);
    ctrlWs.receive({ type: 'handoff-complete', generation: 12 });
    assert.deepEqual(await ctrlHandoff, { confirmed: true });
    assert.equal(ctrlPc.closed, true, 'controller handoff tears down peer connection');
  });
});

test('WorkFilesPanel and WorkStream.sendFile enforce destination-specific upload capabilities matching host browser.rs', async () => {
  // Pure destination resolver covers every combination of filesWrite, clipboardWrite and activeShare.
  assert.equal(
    work.resolveWorkUploadDestination({
      filesWrite: false,
      clipboardWrite: true,
      activeShare: { id: 1, name: 'Projects', readOnly: false },
    }).allowed,
    false,
  );
  assert.deepEqual(
    work.resolveWorkUploadDestination({
      filesWrite: true,
      clipboardWrite: false,
      activeShare: { id: 1, name: 'Projects', readOnly: false },
      path: 'docs',
    }),
    { allowed: true, target: 'share', shareId: 1, shareName: 'Projects', path: 'docs' },
  );
  const noShareNoClip = work.resolveWorkUploadDestination({
    filesWrite: true,
    clipboardWrite: false,
    activeShare: null,
  });
  assert.equal(noShareNoClip.allowed, false);
  assert.equal(noShareNoClip.code, 'clipboard-write-denied');

  const noShareWithClip = work.resolveWorkUploadDestination({
    filesWrite: true,
    clipboardWrite: true,
    activeShare: null,
    path: 'ignored',
  });
  assert.deepEqual(noShareWithClip, { allowed: true, target: 'clipboard', shareId: null, path: '' });

  const readOnlyShare = work.resolveWorkUploadDestination({
    filesWrite: true,
    clipboardWrite: false,
    activeShare: { id: 2, name: 'Reports', readOnly: true },
    hasWritableShare: false,
  });
  assert.equal(readOnlyShare.allowed, false);
  assert.equal(readOnlyShare.code, 'share-read-only');

  const baseFilesProps = {
    onselectshare: () => {},
    onbrowse: () => {},
    onrefresh: () => {},
    ondownload: () => {},
    onacceptoffer: () => {},
    ondeclineoffer: () => {},
    onuploadfiles: () => {},
    oncanceltransfer: () => {},
    onclose: () => {},
  };
  const baseCaps = {
    control: true,
    clipboardRead: false,
    clipboardWrite: false,
    clipboardImage: false,
    filesRead: true,
    filesWrite: true,
    playback: false,
    microphone: false,
    handoff: false,
    manageAudience: false,
    restartWorkstation: false,
    endWorkstation: false,
  };

  // No shared folders + clipboardWrite=false -> picker and dropzone MUST NOT be offered!
  const unavailableHtml = render(WorkFilesPanel, {
    props: { ...baseFilesProps, capabilities: baseCaps, sharedFolders: [], activeShareId: null },
  }).body;
  assert.doesNotMatch(unavailableHtml, /Choose files…|class="dropzone"|type="file"/);
  assert.match(unavailableHtml, /Write clipboard permission/);

  // No shared folders + clipboardWrite=true -> clipboard upload dropzone & picker ARE offered cleanly.
  const clipboardUploadHtml = render(WorkFilesPanel, {
    props: {
      ...baseFilesProps,
      capabilities: { ...baseCaps, clipboardWrite: true },
      sharedFolders: [],
      activeShareId: null,
    },
  }).body;
  assert.match(clipboardUploadHtml, /Choose files…/);
  assert.match(clipboardUploadHtml, /workstation clipboard/);

  // Writable share active + clipboardWrite=false -> share upload dropzone & picker ARE offered.
  const writableShareHtml = render(WorkFilesPanel, {
    props: {
      ...baseFilesProps,
      capabilities: baseCaps,
      sharedFolders: [{ id: 1, name: 'Projects', readOnly: false }],
      activeShareId: 1,
    },
  }).body;
  assert.match(writableShareHtml, /Choose files…/);
  assert.match(writableShareHtml, /upload to Projects/);

  // Read-only share active + clipboardWrite=false -> picker & dropzone hidden with clear explanation.
  const readOnlyHtml = render(WorkFilesPanel, {
    props: {
      ...baseFilesProps,
      capabilities: baseCaps,
      sharedFolders: [{ id: 2, name: 'Reports', readOnly: true }],
      activeShareId: 2,
    },
  }).body;
  assert.doesNotMatch(readOnlyHtml, /Choose files…|class="dropzone"|type="file"/);
  assert.match(readOnlyHtml, /Reports<\/strong> is read-only/);
  assert.match(readOnlyHtml, /Write clipboard permission/);

  // Transport preflight in WorkStream.sendFile rejects clipboard upload when clipboardWrite is false
  // BEFORE sending any wire frame, while allowing writable shareId upload!
  await withMockWebRtc(async () => {
    const grantNoClipWrite = makeGrant({
      generation: 13,
      permissions: {
        control: true,
        files_write: true,
        clipboard_write: false,
      },
    });
    const { live, control } = await connectAuthenticatedWorkStream({
      grant: grantNoClipWrite,
      visit: 95,
      offerSdp: 'v=0\r\ns=ok\r\n',
      includeOfferGeneration: true,
    });

    const sampleBytes = new TextEncoder().encode('hello');
    await assert.rejects(
      () =>
        live.sendFile({
          name: 'notes.txt',
          size: sampleBytes.byteLength,
          type: 'text/plain',
          arrayBuffer: async () => sampleBytes.buffer,
        }),
      (err) => err?.code === 'clipboard-write-denied',
    );
    assert.equal(control.sent.length, 0, 'blocked clipboard upload must send zero control frames');

    // Uploading to an explicit shareId still succeeds when clipboardWrite is false.
    const sha = createHash('sha256').update(sampleBytes).digest('hex');
    const shareUpload = live.sendFile(
      {
        name: 'notes.txt',
        size: sampleBytes.byteLength,
        type: 'text/plain',
        arrayBuffer: async () => sampleBytes.buffer,
      },
      undefined,
      undefined,
      { shareId: 1, path: 'docs' },
    );
    await new Promise((r) => setTimeout(r, 10));
    const startMsg = control.sent.find((m) => m.type === 'file_transfer_start');
    assert.ok(startMsg);
    assert.equal(startMsg.share_id, 1);
    assert.equal(startMsg.path, 'docs');
    control.deliver({
      type: 'file_transfer_complete',
      transfer_id: startMsg.transfer_id,
      total_bytes: sampleBytes.byteLength,
      sha256: sha,
    });
    const uploaded = await shareUpload;
    assert.equal(uploaded.totalBytes, sampleBytes.byteLength);
    live.teardown();
  });
});

test('Work emergency takeover bounds hung fetch/auth refresh with a timeout, clears busy guard, and allows immediate retry', async () => {
  assert.ok(
    workMod.AGENT_CONTROL_TIMEOUT_MS > 0 && workMod.AGENT_CONTROL_TIMEOUT_MS <= 10_000,
    `expected bounded takeover timeout, got ${workMod.AGENT_CONTROL_TIMEOUT_MS}`,
  );

  // 1. Stalled POST fetch times out cleanly, aborts signal, releases busy guard, and retry succeeds.
  let takeoverBusy = false;
  let csrf = 'csrf-initial';
  let abortedCount = 0;
  let callIndex = 0;
  const mockFetch = async (url, init) => {
    callIndex += 1;
    if (callIndex === 1) {
      // First takeover POST stalls indefinitely until aborted by timeout.
      return await new Promise((_, reject) => {
        init.signal.addEventListener(
          'abort',
          () => {
            abortedCount += 1;
            reject(new DOMException('Aborted', 'AbortError'));
          },
          { once: true },
        );
      });
    }
    return new Response(JSON.stringify({ agent: { active: false, killed: true } }), {
      status: 200,
      headers: { 'Content-Type': 'application/json' },
    });
  };

  const runTakeover = async (timeoutMs) => {
    if (takeoverBusy) return { skipped: true };
    takeoverBusy = true;
    const bounded = workMod.createBoundedRequestController(null, timeoutMs);
    try {
      const result = await workMod.executeAgentControlRequest({
        action: 'takeover_agent',
        signal: bounded.controller.signal,
        didTimeout: bounded.didTimeout,
        getCsrfToken: () => csrf,
        setCsrfToken: (token) => {
          csrf = token;
        },
        refreshAuth: (sig) =>
          workMod.runAgentAuthRefresh({
            signal: sig,
            getCsrfToken: () => csrf,
            setCsrfToken: (token) => {
              csrf = token;
            },
            fetchImpl: mockFetch,
            timeoutMs,
          }),
        isStillCurrent: () => true,
        fetchImpl: mockFetch,
      });
      return { ok: true, result, timedOut: bounded.didTimeout() };
    } catch (error) {
      return { ok: false, error, timedOut: bounded.didTimeout(), aborted: bounded.controller.signal.aborted };
    } finally {
      bounded.cleanup();
      takeoverBusy = false;
    }
  };

  const firstAttempt = runTakeover(35);
  // While pending, duplicate trigger is suppressed.
  assert.deepEqual(await runTakeover(35), { skipped: true });
  const timedOutResult = await firstAttempt;
  assert.equal(timedOutResult.ok, false);
  assert.equal(timedOutResult.timedOut, true);
  assert.equal(timedOutResult.aborted, true);
  assert.equal(abortedCount, 1);
  assert.equal(takeoverBusy, false, 'busy guard must clear after timeout');

  // Immediate retry succeeds cleanly once network responds.
  const retryResult = await runTakeover(500);
  assert.equal(retryResult.ok, true);
  assert.equal(retryResult.result.applied, true);
  assert.deepEqual(retryResult.result.payload, { agent: { active: false, killed: true } });
  assert.equal(takeoverBusy, false);

  // 2. Stalled auth refresh (even behind a deadlocked Web Lock) also aborts at the deadline.
  let lockStarted = false;
  const hungLock = {
    request: () => {
      lockStarted = true;
      return new Promise(() => {});
    },
  };
  const authStallFetch = async (url) => {
    if (url === '/api/workstations') {
      return new Response('unauthorized', { status: 401 });
    }
    throw new Error(`unexpected fetch ${url}`);
  };
  const boundedRefresh = workMod.createBoundedRequestController(null, 35);
  try {
    await assert.rejects(
      () =>
        workMod.executeAgentControlRequest({
          action: 'takeover_agent',
          signal: boundedRefresh.controller.signal,
          didTimeout: boundedRefresh.didTimeout,
          getCsrfToken: () => 'tok',
          setCsrfToken: () => {},
          refreshAuth: (sig) =>
            workMod.runAgentAuthRefresh({
              signal: sig,
              getCsrfToken: () => 'tok',
              setCsrfToken: () => {},
              fetchImpl: authStallFetch,
              locks: hungLock,
              timeoutMs: 35,
            }),
          isStillCurrent: () => true,
          fetchImpl: authStallFetch,
        }),
      /Request timed out/,
    );
    assert.equal(lockStarted, true);
    assert.equal(boundedRefresh.didTimeout(), true);
  } finally {
    boundedRefresh.cleanup();
  }

  // Source guard: Work.svelte wires bounded timeout controller + cleanup in sendAgentControlAction.
  const workSrc = readFileSync(join(workDir, 'Work.svelte'), 'utf8');
  const sendBody = workSrc.slice(
    workSrc.indexOf('async function sendAgentControlAction('),
    workSrc.indexOf('function startStatsPolling('),
  );
  assert.match(sendBody, /createBoundedRequestController\(myAttachmentSignal, AGENT_CONTROL_TIMEOUT_MS\)/);
  assert.match(sendBody, /finally\s*\{[\s\S]*?bounded\.cleanup\(\);[\s\S]*?agentTakeoverBusy = false;/);
});

test('Work agent polling reschedules on transient auth refresh failures and stops on definitive 401/403', async () => {
  const controller = new AbortController();

  // 1. Transient transport exception during /api/auth/refresh -> poll continues instead of stopping.
  let csrf = 'tok-1';
  const transportFailFetch = async (url) => {
    if (url === '/api/workstations') return new Response('', { status: 401 });
    if (url === '/api/auth/refresh') throw new TypeError('Failed to fetch');
    throw new Error(`unexpected url ${url}`);
  };
  const refreshTransport = await workMod.runAgentAuthRefresh({
    signal: controller.signal,
    getCsrfToken: () => csrf,
    setCsrfToken: (token) => {
      csrf = token;
    },
    fetchImpl: transportFailFetch,
    timeoutMs: 200,
  });
  assert.equal(refreshTransport, 'transient');

  const received = [];
  const transientPoll = await workMod.runAgentPollCycle({
    signal: controller.signal,
    refreshAuth: (sig) =>
      workMod.runAgentAuthRefresh({
        signal: sig,
        getCsrfToken: () => csrf,
        setCsrfToken: (token) => {
          csrf = token;
        },
        fetchImpl: transportFailFetch,
        timeoutMs: 200,
      }),
    onData: (data) => received.push(data),
    fetchImpl: transportFailFetch,
    timeoutMs: 200,
  });
  assert.equal(transientPoll, 'continue', 'transient refresh failure must reschedule polling');
  assert.equal(received.length, 0);

  // 2. Transient 503 during /api/auth/refresh also continues polling.
  const server503Fetch = async (url) => {
    if (url === '/api/workstations') return new Response('', { status: 401 });
    if (url === '/api/auth/refresh') return new Response('unavailable', { status: 503 });
    throw new Error(`unexpected url ${url}`);
  };
  const server503Poll = await workMod.runAgentPollCycle({
    signal: controller.signal,
    refreshAuth: (sig) =>
      workMod.runAgentAuthRefresh({
        signal: sig,
        getCsrfToken: () => csrf,
        setCsrfToken: (token) => {
          csrf = token;
        },
        fetchImpl: server503Fetch,
        timeoutMs: 200,
      }),
    onData: (data) => received.push(data),
    fetchImpl: server503Fetch,
    timeoutMs: 200,
  });
  assert.equal(server503Poll, 'continue', '5xx during auth refresh must reschedule polling');

  // 3. Connectivity recovers -> next poll refreshes session and delivers updated agent HUD payload.
  let workstationsCalls = 0;
  const recoveryFetch = async (url) => {
    if (url === '/api/workstations') {
      workstationsCalls += 1;
      if (workstationsCalls === 1) return new Response('', { status: 401 });
      return new Response(JSON.stringify({ agent: { active: true, paused: false } }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    }
    if (url === '/api/auth/refresh') {
      return new Response(JSON.stringify({ csrf_token: 'tok-2' }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    }
    throw new Error(`unexpected url ${url}`);
  };
  const recoveredPoll = await workMod.runAgentPollCycle({
    signal: controller.signal,
    refreshAuth: (sig) =>
      workMod.runAgentAuthRefresh({
        signal: sig,
        getCsrfToken: () => csrf,
        setCsrfToken: (token) => {
          csrf = token;
        },
        fetchImpl: recoveryFetch,
        timeoutMs: 200,
      }),
    onData: (data) => received.push(data),
    fetchImpl: recoveryFetch,
    timeoutMs: 200,
  });
  assert.equal(recoveredPoll, 'continue');
  assert.equal(csrf, 'tok-2');
  assert.deepEqual(received, [{ agent: { active: true, paused: false } }]);

  // 4. Definitive 401 or 403 from /api/auth/refresh stops polling permanently.
  for (const status of [401, 403]) {
    const revokedFetch = async (url) => {
      if (url === '/api/workstations') return new Response('', { status: 401 });
      if (url === '/api/auth/refresh') return new Response('revoked', { status });
      throw new Error(`unexpected url ${url}`);
    };
    const refreshOutcome = await workMod.runAgentAuthRefresh({
      signal: controller.signal,
      getCsrfToken: () => csrf,
      setCsrfToken: () => {},
      fetchImpl: revokedFetch,
      timeoutMs: 200,
    });
    assert.equal(refreshOutcome, 'unauthorized', `HTTP ${status} must classify as unauthorized`);
    const pollOutcome = await workMod.runAgentPollCycle({
      signal: controller.signal,
      refreshAuth: (sig) =>
        workMod.runAgentAuthRefresh({
          signal: sig,
          getCsrfToken: () => csrf,
          setCsrfToken: () => {},
          fetchImpl: revokedFetch,
          timeoutMs: 200,
        }),
      onData: () => {
        throw new Error('unauthorized poll must not deliver data');
      },
      fetchImpl: revokedFetch,
      timeoutMs: 200,
    });
    assert.equal(pollOutcome, 'stop', `definitive HTTP ${status} must stop polling`);
  }

  // Source guard: startAgentPolling stops only when runAgentPollCycle returns 'stop'.
  const workSrc = readFileSync(join(workDir, 'Work.svelte'), 'utf8');
  const pollBody = workSrc.slice(
    workSrc.indexOf('function startAgentPolling('),
    workSrc.indexOf('async function sendAgentControlAction('),
  );
  assert.match(pollBody, /const outcome = await runAgentPollCycle\(/);
  assert.match(pollBody, /if \(outcome === 'stop'\) return;/);
});

test('runAgentAuthRefresh passes { signal } to navigator.locks.request so timeouts and unmounts abort and remove queued lock requests', async (t) => {
  const unhandled = [];
  const onUnhandled = (reason) => unhandled.push(reason);
  process.on('unhandledRejection', onUnhandled);
  t.after(() => process.off('unhandledRejection', onUnhandled));

  // Realistic Web Locks queue supporting 3-arg `{ signal }` abort removal.
  let held = false;
  const pending = [];
  const seenSignals = [];
  let totalRequests = 0;
  let abortedRequests = 0;
  let grantedCallbacks = 0;

  const grantNext = () => {
    while (!held && pending.length > 0) {
      const next = pending.shift();
      if (next.signal && next.onAbort) {
        next.signal.removeEventListener('abort', next.onAbort);
      }
      if (next.signal?.aborted) continue;
      held = true;
      grantedCallbacks += 1;
      Promise.resolve()
        .then(() => next.callback({ name: next.name, mode: 'exclusive' }))
        .then(
          (val) => {
            held = false;
            next.resolve(val);
            grantNext();
          },
          (err) => {
            held = false;
            next.reject(err);
            grantNext();
          },
        );
    }
  };

  const queuedLocks = {
    request(name, optionsOrCallback, maybeCallback) {
      totalRequests += 1;
      const hasOptions = typeof optionsOrCallback === 'object' && optionsOrCallback !== null;
      const options = hasOptions ? optionsOrCallback : {};
      const callback = hasOptions ? maybeCallback : optionsOrCallback;
      const signal = options.signal;
      seenSignals.push(signal ?? null);

      if (signal?.aborted) {
        abortedRequests += 1;
        return Promise.reject(new DOMException('The lock request is aborted.', 'AbortError'));
      }

      return new Promise((resolve, reject) => {
        const entry = { name, callback, signal, resolve, reject, onAbort: null };
        if (signal) {
          entry.onAbort = () => {
            const idx = pending.indexOf(entry);
            if (idx !== -1) {
              pending.splice(idx, 1);
              abortedRequests += 1;
              reject(new DOMException('The lock request is aborted.', 'AbortError'));
            }
          };
          signal.addEventListener('abort', entry.onAbort, { once: true });
        }
        pending.push(entry);
        grantNext();
      });
    },
  };

  // Acquire and hold 'rubylight-auth-refresh' from another tab/caller.
  let releaseHolder;
  const holderPromise = queuedLocks.request(
    'rubylight-auth-refresh',
    () =>
      new Promise((resolve) => {
        releaseHolder = resolve;
      }),
  );
  assert.equal(held, true);
  assert.equal(pending.length, 0);
  const requestsBefore = totalRequests;
  const callbacksBefore = grantedCallbacks;

  let fetchCalls = 0;
  const refreshFetch = async (url) => {
    fetchCalls += 1;
    if (url === '/api/auth/refresh') {
      return new Response(JSON.stringify({ csrf_token: 'tok-fresh' }), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      });
    }
    throw new Error(`unexpected fetch ${url}`);
  };

  // 1. Repeated timeouts while lock is held: every queued lock request is aborted and removed (0 leaked).
  const parent = new AbortController();
  for (let i = 0; i < 3; i += 1) {
    const res = await workMod.runAgentAuthRefresh({
      signal: parent.signal,
      getCsrfToken: () => 'tok-1',
      setCsrfToken: () => {},
      fetchImpl: refreshFetch,
      locks: queuedLocks,
      timeoutMs: 25,
    });
    assert.equal(res, 'transient');
    assert.equal(pending.length, 0, `timeout #${i + 1} must remove queued lock request immediately`);
  }
  assert.equal(totalRequests - requestsBefore, 3);
  assert.equal(abortedRequests, 3);
  assert.equal(seenSignals.slice(-3).every((s) => s instanceof AbortSignal), true);

  // 2. Unmount / attachment close aborts a waiting lock request before timeout and removes it cleanly.
  const unmountController = new AbortController();
  const unmountRefresh = workMod.runAgentAuthRefresh({
    signal: unmountController.signal,
    getCsrfToken: () => 'tok-1',
    setCsrfToken: () => {},
    fetchImpl: refreshFetch,
    locks: queuedLocks,
    timeoutMs: 5000,
  });
  await new Promise((r) => setTimeout(r, 5));
  assert.equal(pending.length, 1, 'waiting request should be queued while lock is held');
  unmountController.abort('unmount');
  assert.equal(await unmountRefresh, 'transient');
  assert.equal(pending.length, 0, 'unmount abort must remove queued lock request immediately');
  assert.equal(abortedRequests, 4);

  // 3. Already-aborted signal returns immediately without enqueueing any lock request.
  const alreadyAborted = new AbortController();
  alreadyAborted.abort('already-closed');
  const countBeforeAborted = totalRequests;
  assert.equal(
    await workMod.runAgentAuthRefresh({
      signal: alreadyAborted.signal,
      getCsrfToken: () => 'tok-1',
      setCsrfToken: () => {},
      fetchImpl: refreshFetch,
      locks: queuedLocks,
      timeoutMs: 500,
    }),
    'transient',
  );
  assert.equal(totalRequests, countBeforeAborted, 'already-aborted signal must not enqueue a lock request');

  // Release holder: none of the 4 aborted callbacks may execute, and queue remains empty.
  releaseHolder();
  await holderPromise;
  await new Promise((r) => setTimeout(r, 10));
  assert.equal(pending.length, 0);
  assert.equal(grantedCallbacks, callbacksBefore, 'aborted lock requests must never run after holder releases');
  assert.equal(fetchCalls, 0);

  // 4. Subsequent refresh acquires lock cleanly once free.
  let updatedCsrf = 'tok-1';
  const okRes = await workMod.runAgentAuthRefresh({
    signal: parent.signal,
    getCsrfToken: () => updatedCsrf,
    setCsrfToken: (tok) => {
      updatedCsrf = tok;
    },
    fetchImpl: refreshFetch,
    locks: queuedLocks,
    timeoutMs: 500,
  });
  assert.equal(okRes, 'refreshed');
  assert.equal(updatedCsrf, 'tok-fresh');
  assert.equal(pending.length, 0);
  assert.equal(fetchCalls, 1);

  // 5. Legacy 2-arg-only lock mock (`request(name, callback)`) still works via safe fallback.
  let twoArgCsrf = 'tok-legacy';
  const twoArgLocks = {
    request(_name, callback) {
      return callback({ name: _name, mode: 'exclusive' });
    },
  };
  const twoArgRes = await workMod.runAgentAuthRefresh({
    signal: parent.signal,
    getCsrfToken: () => twoArgCsrf,
    setCsrfToken: (tok) => {
      twoArgCsrf = tok;
    },
    fetchImpl: refreshFetch,
    locks: twoArgLocks,
    timeoutMs: 500,
  });
  assert.equal(twoArgRes, 'refreshed');
  assert.equal(twoArgCsrf, 'tok-fresh');
  assert.deepEqual(unhandled, [], 'no unhandled rejections may occur on lock abort');
});
