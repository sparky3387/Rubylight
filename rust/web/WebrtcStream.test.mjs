import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { createTestServer } from './test-server.mjs';

globalThis.location = new URL('http://localhost/');
globalThis.window = new EventTarget();
const server = await createTestServer();
const input = await server.ssrLoadModule('/src/lib/webrtc/input.ts');
const { createSurfaceInput } = await server.ssrLoadModule('/src/lib/webrtc/surface-input.ts');
const client = await server.ssrLoadModule('/src/lib/webrtc/client.ts');
const signalling = await server.ssrLoadModule('/src/lib/webrtc/signalling.ts');
const { default: Stream } = await server.ssrLoadModule('/src/pages/Stream.svelte');
const { render } = await server.ssrLoadModule('svelte/server');

/** A WebSocket the test drives: it opens, answers and closes on demand. */
class FakeSocket {
  static last = null;
  constructor(url, protocols) {
    this.url = url;
    this.protocols = protocols;
    this.protocol = '';
    this.sent = [];
    FakeSocket.last = this;
  }
  send(data) {
    this.sent.push(JSON.parse(data));
  }
  close() {}
  open(protocol = signalling.PROTOCOL) {
    this.protocol = protocol;
    this.onopen?.();
  }
  receive(message) {
    this.onmessage?.({ data: JSON.stringify({ version: 2, ...message }) });
  }
  hangUp(reason = '') {
    this.onclose?.({ reason });
  }
}
globalThis.WebSocket = FakeSocket;

const CAPABILITIES = {
  type: 'capabilities',
  videoModes: [
    { width: 1280, height: 720, frameRates: [30, 60], codecs: ['h264'], defaultBitrateKbps: 10000 },
    { width: 1920, height: 1080, frameRates: [30, 60, 120], codecs: ['h264', 'hevc'], defaultBitrateKbps: 20000 },
  ],
  extensions: {
    input: { label: 'input', version: 1, keyboard: true, mouse: true },
    codecFrameRates: [{ width: 1920, height: 1080, codec: 'h264', frameRates: [30, 60] }],
  },
};

test('the socket is the console host’s, with the CSRF token as a subprotocol', () => {
  assert.equal(signalling.signalUrl({ protocol: 'https:', host: '192.168.1.5:47990' }), 'wss://192.168.1.5:47990/api/webrtc/signal');
  assert.equal(signalling.signalUrl({ protocol: 'http:', host: 'localhost:5173' }), 'ws://localhost:5173/api/webrtc/signal');
  assert.deepEqual(signalling.subprotocols('abc'), ['rubylight.signal.v2', 'csrf.abc']);
});

test('keys travel by DOM code and buttons 0 to 4 only', () => {
  assert.deepEqual(input.keyMessage('KeyA', true), { v: 1, type: 'key', code: 'KeyA', down: true });
  assert.deepEqual(input.keyMessage('F24', false), { v: 1, type: 'key', code: 'F24', down: false });
  assert.equal(input.keyMessage('', true), null);
  assert.deepEqual(input.buttonMessage(2, true), { v: 1, type: 'mouse-button', button: 2, down: true });
  assert.deepEqual(input.buttonMessage(4, false), { v: 1, type: 'mouse-button', button: 4, down: false });
  for (const button of [-1, 5, 1.5, NaN]) assert.equal(input.buttonMessage(button, true), null, String(button));
});

test('the pointer position leaves out the letterbox bars', () => {
  // 1920×1080 in a 1000×1000 box at (100, 50): 1000×562.5, with 218.75 px bars above and below.
  const box = { left: 100, top: 50, width: 1000, height: 1000 };
  const video = { width: 1920, height: 1080 };
  const at = (x, y) => input.positionMessage(x, y, box, video);
  assert.deepEqual(at(600, 550), { v: 1, type: 'mouse-position', x: 0.5, y: 0.5 });
  const quarter = at(350, 50 + 218.75 + 562.5 / 4);
  assert.ok(Math.abs(quarter.x - 0.25) < 1e-9 && Math.abs(quarter.y - 0.25) < 1e-9, JSON.stringify(quarter));
  // On a bar or outside the box: clamped to the picture's edge.
  assert.deepEqual(at(90, 60), { v: 1, type: 'mouse-position', x: 0, y: 0 });
  assert.deepEqual(at(2000, 2000), { v: 1, type: 'mouse-position', x: 1, y: 1 });
  // Pillarbox: 4:3 in a 16:9 box.
  const pillar = input.positionMessage(240, 0, { left: 0, top: 0, width: 1920, height: 1080 }, { width: 1440, height: 1080 });
  assert.deepEqual(pillar, { v: 1, type: 'mouse-position', x: 0, y: 0 });
  // No frame yet, or a hidden element.
  assert.equal(input.positionMessage(10, 10, box, { width: 0, height: 0 }), null);
  assert.equal(input.positionMessage(10, 10, { left: 0, top: 0, width: 0, height: 0 }, video), null);
});

test('the padding AMD adds to AV1 is neither shown nor counted in the pointer position', () => {
  const padded = { width: 1920, height: 1082 };
  const wanted = { width: 1920, height: 1080 };
  const shown = input.shownSize(padded, wanted);
  assert.deepEqual(shown, wanted);
  // Columns too (1968×2184 encodes as 1984×2186).
  assert.deepEqual(input.shownSize({ width: 1984, height: 2186 }, { width: 1968, height: 2184 }), { width: 1968, height: 2184 });
  // A size the padding can't explain is the picture.
  const other = { width: 1280, height: 720 };
  assert.deepEqual(input.shownSize(other, wanted), other);
  assert.deepEqual(input.shownSize({ width: 2560, height: 1440 }, wanted), { width: 2560, height: 1440 });
  // The last picture row is the bottom of the PC's screen; the padding clamps to it.
  const box = { left: 0, top: 0, width: 1920, height: 1082 };
  assert.deepEqual(input.positionMessage(960, 1080, box, padded, shown), { v: 1, type: 'mouse-position', x: 0.5, y: 1 });
  assert.deepEqual(input.positionMessage(960, 1081, box, padded, shown), { v: 1, type: 'mouse-position', x: 0.5, y: 1 });
  assert.deepEqual(input.positionMessage(960, 540, box, padded, shown), { v: 1, type: 'mouse-position', x: 0.5, y: 0.5 });
});

test('the picture, not its padding, fits the box: 1:1, centred, the pointer on it', () => {
  const padded = { width: 1920, height: 1082 };
  const wanted = { width: 1920, height: 1080 };
  // Full screen on 1080p: every picture pixel is one screen pixel, no bars, no gap.
  assert.deepEqual(input.pictureFit(wanted, padded, wanted), { left: 0, top: 0, width: 1920, height: 1082, right: 0, bottom: 2 });
  // Scaled up on 1440p: the picture fills the screen.
  const large = input.pictureFit({ width: 2560, height: 1440 }, padded, wanted);
  assert.equal(large.left, 0);
  assert.equal(large.top, 0);
  assert.equal(large.width, 2560);
  assert.ok(Math.abs(large.height - large.bottom - 1440) < 1e-9);
  // Letterboxed both ways, the bars are even around the picture.
  assert.deepEqual(input.pictureFit({ width: 2560, height: 1080 }, padded, wanted), { left: 320, top: 0, width: 1920, height: 1082, right: 0, bottom: 2 });
  assert.deepEqual(input.pictureFit({ width: 1920, height: 1200 }, padded, wanted), { left: 0, top: 60, width: 1920, height: 1082, right: 0, bottom: 2 });
  // Portrait, padded in columns, in a square box.
  const tall = { width: 1088, height: 1920 };
  const tallWanted = { width: 1080, height: 1920 };
  assert.deepEqual(input.shownSize(tall, tallWanted), tallWanted);
  assert.deepEqual(input.pictureFit({ width: 1920, height: 1920 }, tall, tallWanted), { left: 420, top: 0, width: 1088, height: 1920, right: 8, bottom: 0 });
  // Nothing padded: H.264, HEVC, a real other size, no frame yet. The CSS stays in charge.
  assert.equal(input.pictureFit(wanted, wanted, wanted), null);
  const other = { width: 1280, height: 720 };
  assert.equal(input.pictureFit(wanted, other, input.shownSize(other, wanted)), null);
  assert.equal(input.pictureFit(wanted, { width: 0, height: 0 }, wanted), null);
  assert.equal(input.pictureFit({ width: 0, height: 0 }, padded, wanted), null);
  // The pointer, through the rectangle the element ends up with: corners and middle of the picture.
  for (const parent of [wanted, { width: 2560, height: 1440 }, { width: 2560, height: 1080 }, { width: 1920, height: 1200 }]) {
    const fit = input.pictureFit(parent, padded, wanted);
    const box = { left: 100 + fit.left, top: 50 + fit.top, width: fit.width, height: fit.height };
    for (const [x, y] of [[0, 0], [1, 1], [0.5, 0.5], [0.25, 0.75]]) {
      const message = input.positionMessage(box.left + x * (fit.width - fit.right), box.top + y * (fit.height - fit.bottom), box, padded, wanted);
      assert.ok(Math.abs(message.x - x) < 1e-9 && Math.abs(message.y - y) < 1e-9, `${JSON.stringify(parent)} ${x},${y}: ${JSON.stringify(message)}`);
    }
  }
});

test('the element is placed while padded, follows its size, and is left alone otherwise', () => {
  const listeners = new Map();
  const video = {
    videoWidth: 0,
    videoHeight: 0,
    parentElement: { getBoundingClientRect: () => ({ width: 1920, height: 1080 }) },
    style: {},
    addEventListener: (name, listener) => listeners.set(name, listener),
    removeEventListener: (name) => listeners.delete(name),
  };
  const untouched = () => Object.values(video.style).every((value) => value === '');
  const stop = input.cropPadding(video, { width: 1920, height: 1080 });
  assert.ok(untouched(), 'no frame yet');
  Object.assign(video, { videoWidth: 1920, videoHeight: 1082 });
  listeners.get('resize')();
  assert.equal(video.style.position, 'absolute');
  assert.equal(video.style.width, '1920px');
  assert.equal(video.style.height, '1082px');
  assert.equal(video.style.left, '0px');
  assert.equal(video.style.top, '0px');
  assert.equal(video.style.clipPath, 'inset(0 0px 2px 0)');
  // The next stream, or a new size from the host, isn't padded.
  Object.assign(video, { videoWidth: 1920, videoHeight: 1080 });
  listeners.get('resize')();
  assert.ok(untouched(), 'not padded');
  Object.assign(video, { videoWidth: 1920, videoHeight: 1082 });
  listeners.get('resize')();
  stop();
  assert.ok(untouched(), 'stopped');
  assert.equal(listeners.size, 0);
});

test('every page that shows a stream crops the padding and maps the pointer to the picture using cached rects', () => {
  const surfaceInputSrc = readFileSync(new URL('./src/lib/webrtc/surface-input.ts', import.meta.url), 'utf8');
  assert.match(surfaceInputSrc, /positionMessage\(event\.clientX, event\.clientY, box, size, shown\)/);
  assert.doesNotMatch(surfaceInputSrc, /video\.getBoundingClientRect\(\)/);
  for (const file of ['./src/play/Play.svelte', './src/pages/Stream.svelte', './src/guest/Guest.svelte']) {
    const page = readFileSync(new URL(file, import.meta.url), 'utf8');
    assert.match(page, /cropPadding\(video, /, file);
    assert.match(page, /createSurfaceInput\(/, file);
    assert.doesNotMatch(page, /video\.getBoundingClientRect\(\)/, file);
  }
});

test('CachedRect reuses measured bounds across reads and invalidates on resize, scroll, and fullscreenchange', () => {
  const listeners = new Map();
  const docListeners = new Map();
  const prevDoc = globalThis.document;
  const prevAdd = globalThis.window.addEventListener.bind(globalThis.window);
  const prevRem = globalThis.window.removeEventListener.bind(globalThis.window);
  globalThis.window.addEventListener = (type, fn, opts) => {
    listeners.set(type, fn);
    prevAdd(type, fn, opts);
  };
  globalThis.window.removeEventListener = (type, fn, opts) => {
    listeners.delete(type);
    prevRem(type, fn, opts);
  };
  globalThis.document = {
    addEventListener: (type, fn) => docListeners.set(type, fn),
    removeEventListener: (type) => docListeners.delete(type),
  };
  try {
    let calls = 0;
    let rect = { left: 10, top: 20, width: 1280, height: 720 };
    const el = {
      getBoundingClientRect() {
        calls++;
        return rect;
      },
    };
    const cache = new input.CachedRect();
    cache.setElement(el);
    assert.deepEqual(cache.read(), rect);
    assert.deepEqual(cache.read(), rect);
    assert.equal(calls, 1, 'repeated reads do not reflow');

    rect = { left: 0, top: 50, width: 1920, height: 1080 };
    listeners.get('resize')();
    assert.deepEqual(cache.read(), rect);
    assert.equal(calls, 2);

    rect = { left: 0, top: 10, width: 1920, height: 1080 };
    listeners.get('scroll')();
    assert.deepEqual(cache.read(), rect);
    assert.equal(calls, 3);

    rect = { left: 0, top: 0, width: 2560, height: 1440 };
    docListeners.get('fullscreenchange')();
    assert.deepEqual(cache.read(), rect);
    assert.equal(calls, 4);

    // A hidden 0x0 element is not cached permanently before layout settles.
    cache.invalidate();
    rect = { left: 0, top: 0, width: 0, height: 0 };
    assert.deepEqual(cache.read(), rect);
    rect = { left: 5, top: 5, width: 800, height: 600 };
    assert.deepEqual(cache.read(), rect);
    assert.equal(calls, 6);

    cache.destroy();
    assert.equal(listeners.size, 0);
    assert.equal(docListeners.size, 0);
  } finally {
    globalThis.window.addEventListener = prevAdd;
    globalThis.window.removeEventListener = prevRem;
    globalThis.document = prevDoc;
  }
});

test('a second button pressed or released while one is held is not lost', () => {
  const button = (button, down) => ({ v: 1, type: 'mouse-button', button, down });
  // Left down, then right while left is held: the browser reports the right one as a move.
  assert.deepEqual(input.buttonChanges(0, 1), [button(0, true)]);
  assert.deepEqual(input.buttonChanges(1, 3), [button(2, true)]);
  assert.deepEqual(input.buttonChanges(3, 2), [button(0, false)]);
  assert.deepEqual(input.buttonChanges(2, 0), [button(2, false)]);
  // The mask's middle and right bits are swapped against the DOM button numbers.
  assert.deepEqual(input.buttonChanges(0, 4), [button(1, true)]);
  assert.deepEqual(input.buttonChanges(0, 8 | 16), [button(3, true), button(4, true)]);
  // A cancelled pointer lets go of everything still down.
  assert.deepEqual(input.buttonChanges(31, 0), [0, 1, 2, 3, 4].map((b) => button(b, false)));
  assert.deepEqual(input.buttonChanges(5, 5), []);
});

test('one wheel notch is 120 units in every delta mode, with DOM signs', () => {
  const once = (...args) => new input.Wheel().message(...args);
  assert.deepEqual(once(0, 100, 0), { v: 1, type: 'wheel', dx: 0, dy: 120 });
  assert.deepEqual(once(0, -3, 1), { v: 1, type: 'wheel', dx: 0, dy: -120 });
  assert.deepEqual(once(1, 0, 2), { v: 1, type: 'wheel', dx: 360, dy: 0 });
  assert.deepEqual(once(-50, 25, 0), { v: 1, type: 'wheel', dx: -60, dy: 30 });
  assert.equal(once(0, 0, 0), null);
  assert.equal(once(0.1, 0.2, 0), null);
});

test('a touchpad’s small wheel deltas add up instead of vanishing', () => {
  const wheel = new input.Wheel();
  // 0.5 px is 0.6 units: nothing until a whole unit has built up, and nothing is lost.
  const sent = [];
  for (let i = 0; i < 200; i++) {
    const message = wheel.message(-0.25, 0.5, 0);
    if (message) sent.push(message);
  }
  assert.equal(sent.reduce((sum, m) => sum + m.dy, 0), 120);
  assert.equal(sent.reduce((sum, m) => sum + m.dx, 0), -60);
  assert.ok(sent.every((m) => Number.isInteger(m.dx) && Number.isInteger(m.dy)));
  // Ten tenths of a line are one line, 40 units.
  const lines = new input.Wheel();
  let dy = 0;
  for (let i = 0; i < 10; i++) dy += lines.message(0, 0.1, 1)?.dy ?? 0;
  assert.equal(dy, 40);
});

test('releasing everything lets go of exactly what is still down, once', () => {
  const held = new input.Held();
  for (const message of [
    input.keyMessage('KeyW', true),
    input.keyMessage('ShiftLeft', true),
    input.buttonMessage(0, true),
    input.buttonMessage(2, true),
    input.keyMessage('ShiftLeft', false),
    input.buttonMessage(2, false),
    new input.Wheel().message(0, 100, 0),
  ]) held.track(message);
  assert.deepEqual(held.releaseAll(), [
    { v: 1, type: 'key', code: 'KeyW', down: false },
    { v: 1, type: 'mouse-button', button: 0, down: false },
  ]);
  assert.deepEqual(held.releaseAll(), []);
});

const ANSWER = [
  'v=0',
  'm=audio 9 UDP/TLS/RTP/SAVPF 111 0',
  'a=rtpmap:111 opus/48000/2',
  'a=fmtp:111 minptime=10;useinbandfec=1',
  'a=rtpmap:0 PCMU/8000',
  'm=video 9 UDP/TLS/RTP/SAVPF 96',
  'a=rtpmap:96 H264/90000',
  'a=fmtp:96 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f',
  '',
].join('\r\n');

test('the answer asks for stereo Opus on the Opus format only', () => {
  const munged = client.stereoAnswer(ANSWER);
  assert.match(munged, /^a=fmtp:111 minptime=10;useinbandfec=1;stereo=1;sprop-stereo=1\r$/m);
  assert.match(munged, /^a=fmtp:96 level-asymmetry-allowed=1;packetization-mode=1;profile-level-id=42e01f\r$/m);
  assert.equal(client.stereoAnswer(munged), munged, 'munging twice changes nothing');
  // Another payload type, and no fmtp line at all.
  const bare = ANSWER.replaceAll('111', '109').replace('a=fmtp:109 minptime=10;useinbandfec=1\r\n', '');
  assert.match(client.stereoAnswer(bare), /a=rtpmap:109 opus\/48000\/2\r\na=fmtp:109 stereo=1;sprop-stereo=1\r\na=rtpmap:0 /);
  assert.throws(() => client.stereoAnswer(ANSWER.replace('opus/48000/2', 'opus/48000/1')), /without stereo Opus/);
  assert.throws(() => client.stereoAnswer(''), /without stereo Opus/);
});

test('the options are what the host offers and the browser receives, or say why not', () => {
  const all = ['av1', 'hevc', 'h264'];
  // codecFrameRates decides H.264 at 1080p; HEVC there falls back to the mode's own rates.
  assert.deepEqual(client.streamOptions(CAPABILITIES, all), [
    { codec: 'h264', width: 1280, height: 720, frameRates: [30, 60], bitrateKbps: 10000 },
    { codec: 'hevc', width: 1920, height: 1080, frameRates: [30, 60, 120], bitrateKbps: 20000 },
    { codec: 'h264', width: 1920, height: 1080, frameRates: [30, 60], bitrateKbps: 20000 },
  ]);
  assert.deepEqual(client.streamOptions(CAPABILITIES, ['h264']).map((o) => o.codec), ['h264', 'h264']);
  // A codec only codecFrameRates lists is offered at that mode.
  const listed = structuredClone(CAPABILITIES);
  listed.extensions.codecFrameRates.push({ width: 1280, height: 720, codec: 'av1', frameRates: [60, 30] });
  assert.deepEqual(client.streamOptions(listed, ['av1']), [{ codec: 'av1', width: 1280, height: 720, frameRates: [30, 60], bitrateKbps: 10000 }]);
  assert.throws(() => client.streamOptions({ videoModes: CAPABILITIES.videoModes }, all), /keyboard and mouse/);
  const noMouse = structuredClone(CAPABILITIES);
  noMouse.extensions.input.mouse = false;
  assert.throws(() => client.streamOptions(noMouse, all), /keyboard and mouse/);

  const caps = (...types) => ({ codecs: types.map((mimeType) => ({ mimeType })), headerExtensions: [] });
  assert.deepEqual(client.receivableCodecs(caps('video/VP8', 'video/H264', 'video/AV1', 'video/H265')), ['av1', 'hevc', 'h264']);
  assert.deepEqual(client.receivableCodecs(caps('video/VP8')), []);
  // No getCapabilities at all: H.264 is assumed, so the page reaches the host's offer instead
  // of a dead end with an empty option list.
  assert.deepEqual(client.receivableCodecs(null), ['h264']);
  assert.deepEqual(client.receivableCodecs(undefined), ['h264']);
  // Profiles count: the host answers only Constrained Baseline H.264 and Main/High HEVC.
  const withFmtp = (mimeType, sdpFmtpLine) => ({ codecs: [{ mimeType, sdpFmtpLine }], headerExtensions: [] });
  assert.deepEqual(client.receivableCodecs(withFmtp('video/h264', 'level-asymmetry-allowed=1;profile-level-id=42e01f')), ['h264']);
  assert.deepEqual(client.receivableCodecs(withFmtp('video/h264', 'profile-level-id=640032')), [], 'High-only H.264 is not receivable');
  assert.deepEqual(client.receivableCodecs(withFmtp('video/h265', 'profile-id=1;level-id=93')), ['hevc']);
  assert.deepEqual(client.receivableCodecs(withFmtp('video/h265', 'profile-id=4;level-id=93')), [], 'profile-id 4 is not offered');
  // A codec listed without fmtp still counts.
  assert.deepEqual(
    client.receivableCodecs({ codecs: [{ mimeType: 'video/h264' }, { mimeType: 'video/h264', sdpFmtpLine: 'profile-level-id=640032' }], headerExtensions: [] }),
    ['h264'],
  );
});

test('motion sums relative deltas, coalesces absolute positions, respects backpressure, and flushes before keys', () => {
  let frame = null;
  const sent = [];
  let buffered = 0;
  const queue = new input.MoveQueue(
    (message) => sent.push(message),
    () => buffered,
    (callback) => ((frame = callback), 1),
  );
  const move = (dx, dy = 0) => ({ v: 1, type: 'mouse-move', dx, dy });
  const pos = (x, y = 0) => ({ v: 1, type: 'mouse-position', x, y });

  // 16 high-polling-rate relative mouse events in one animation frame sum cleanly without dropping deltas.
  for (let i = 1; i <= 16; i++) {
    queue.push(move(i, -0.5));
  }
  assert.deepEqual(sent, [], 'nothing goes before the frame');
  frame();
  assert.deepEqual(sent, [move(136, -8)], 'all relative deltas sum into one packet');

  // Consecutive absolute positions still coalesce to the latest sample only.
  sent.length = 0;
  frame = null;
  queue.push(pos(0.1, 0.2));
  queue.push(pos(0.4, 0.5));
  queue.push(pos(0.75, 0.9));
  assert.deepEqual(sent, [], 'nothing goes before the frame');
  frame();
  assert.deepEqual(sent, [pos(0.75, 0.9)], 'absolute motion coalesces to latest');

  // Switching between relative and absolute motion preserves both kinds in causal order.
  sent.length = 0;
  frame = null;
  queue.push(move(1, 2));
  queue.push(move(2, -1));
  queue.push(pos(0.75, 0.25));
  queue.push(pos(0.8, 0.5));
  queue.push(move(4, 3));
  assert.deepEqual(sent, [], 'mixed frame motion waits for rAF');
  frame();
  assert.deepEqual(sent, [move(3, 1), pos(0.8, 0.5), move(4, 3)]);

  // Zero-sum relative deltas cancel cleanly without emitting a zero move (and preserve prior absolute state).
  sent.length = 0;
  frame = null;
  queue.push(pos(0.2, 0.3));
  queue.push(move(5, -3));
  queue.push(move(-5, 3));
  queue.push(pos(0.6, 0.7));
  frame();
  assert.deepEqual(sent, [pos(0.6, 0.7)]);

  // A key flushes the pending motion first, preserving order.
  sent.length = 0;
  frame = null;
  queue.push(move(5, 1));
  queue.push(move(3, 2));
  queue.push({ v: 1, type: 'key', code: 'KeyA', down: true });
  assert.deepEqual(sent, [move(8, 3), { v: 1, type: 'key', code: 'KeyA', down: true }]);
  frame();
  assert.deepEqual(sent, [move(8, 3), { v: 1, type: 'key', code: 'KeyA', down: true }]);

  // Past the buffered bound motion waits and keeps summing deltas; when the channel drains it goes.
  sent.length = 0;
  frame = null;
  buffered = input.MAX_BUFFERED_AMOUNT + 1;
  queue.push(move(9, -2));
  queue.push(move(4, 5));
  frame();
  assert.deepEqual(sent, [], 'held while buffered past the bound');
  queue.push(move(2, 1));
  buffered = 0;
  frame();
  assert.deepEqual(sent, [move(15, 4)]);

  // Even while over the buffered bound, a click/key flushes pending motion first so it never reorders ahead.
  sent.length = 0;
  frame = null;
  buffered = input.MAX_BUFFERED_AMOUNT + 1;
  queue.push(move(7, -1));
  queue.push(move(3, 4));
  const click = { v: 1, type: 'mouse-button', button: 0, down: true };
  queue.push(click);
  assert.deepEqual(sent, [move(10, 3), click], 'click must never precede prior motion under backpressure');
  buffered = 0;
  frame();
  assert.deepEqual(sent, [move(10, 3), click], 'no duplicate flush on subsequent frame');

  // Clearing forgets the pending motion (teardown).
  sent.length = 0;
  frame = null;
  queue.push(move(3, 1));
  queue.clear();
  frame();
  assert.deepEqual(sent, []);
});

test('the default is a hardware codec at 1080p60, a saved choice that still works, or the nearest', () => {
  const options = client.streamOptions(CAPABILITIES, ['av1', 'hevc', 'h264']);
  assert.deepEqual(client.defaultChoice(options, []), { codec: 'hevc', width: 1920, height: 1080, fps: 60 });
  assert.deepEqual(client.defaultChoice(options, ['h264']), { codec: 'h264', width: 1920, height: 1080, fps: 60 });
  const saved = { codec: 'h264', width: 1280, height: 720, fps: 30 };
  assert.deepEqual(client.defaultChoice(options, ['hevc'], saved), saved);
  // A saved choice the host no longer takes falls back to the default.
  assert.deepEqual(client.defaultChoice(options, [], { ...saved, fps: 120 }), { codec: 'hevc', width: 1920, height: 1080, fps: 60 });
  assert.equal(client.defaultChoice([], ['h264']), null);

  // Switching codec keeps the nearest resolution and the fastest rate at most the old one.
  assert.deepEqual(client.fitChoice(options, { codec: 'h264', width: 1920, height: 1080, fps: 120 }), { codec: 'h264', width: 1920, height: 1080, fps: 60 });
  assert.deepEqual(client.fitChoice(options, { codec: 'hevc', width: 1280, height: 720, fps: 30 }), { codec: 'hevc', width: 1920, height: 1080, fps: 30 });
  assert.deepEqual(client.fitChoice(options, { codec: 'hevc', width: 1920, height: 1080, fps: 24 }), { codec: 'hevc', width: 1920, height: 1080, fps: 30 });
  assert.equal(client.fitChoice(options, { codec: 'av1', width: 1920, height: 1080, fps: 60 }), null);
  assert.ok(client.optionFor(options, { codec: 'hevc', width: 1920, height: 1080, fps: 120 }));
  assert.equal(client.optionFor(options, { codec: 'h264', width: 1920, height: 1080, fps: 120 }), undefined);
});

test('the offer reaches the browser without Samsung’s imageattr, which Firefox refuses (issue 66)', () => {
  const sdp = (...lines) => lines.map((l) => `${l}\r\n`).join('');
  const head = ['v=0', 'm=video 9 UDP/TLS/RTP/SAVPF 96', 'a=rtpmap:96 H264/90000'];
  const offer = sdp(...head, 'a=imageattr:96 send [x=[1920:1920],y=[1080:1080],fps=[60:60]]', 'a=rtcp-fb:96 nack pli');
  assert.equal(client.browserOffer(offer), sdp(...head, 'a=rtcp-fb:96 nack pli'));
  assert.equal(client.browserOffer(client.browserOffer(offer)), client.browserOffer(offer));
});

test('a refused socket is told apart from a host error', async () => {
  const refused = signalling.Signalling.open('wss://host/api/webrtc/signal', 'token');
  FakeSocket.last.onerror();
  FakeSocket.last.hangUp();
  await assert.rejects(refused, signalling.RefusedError);

  const wrong = signalling.Signalling.open('wss://host/api/webrtc/signal', 'token');
  FakeSocket.last.open('');
  await assert.rejects(wrong, (error) => !(error instanceof signalling.RefusedError) && /subprotocol/.test(error.message));
});

async function openStream() {
  const opening = client.ConsoleStream.connect('token', 'wss://host/api/webrtc/signal');
  const socket = FakeSocket.last;
  socket.open();
  socket.receive({ type: 'authenticated' });
  socket.receive(CAPABILITIES);
  return { stream: await opening, socket };
}

test('the console socket lists apps, and a stale error does not answer the next request', async () => {
  const { stream, socket } = await openStream();
  assert.deepEqual(socket.protocols, ['rubylight.signal.v2', 'csrf.token']);
  assert.equal(stream.capabilities.videoModes.length, 2);

  // An error nobody waited for, such as one about an earlier request.
  socket.receive({ type: 'error', requestType: 'get-apps', code: 'internal', message: 'Stale' });
  const listing = stream.apps();
  assert.deepEqual(socket.sent.at(-1), { version: 2, type: 'get-apps' });
  // An error about another request, while this one waits, is not its answer either.
  socket.receive({ type: 'error', requestType: 'answer', code: 'session-not-found', message: 'No session' });
  socket.receive({ type: 'apps', apps: [{ id: '1', title: 'Desktop', artworkAvailable: false, running: false }] });
  assert.deepEqual((await listing).map((app) => app.title), ['Desktop']);

  // A host error for the request itself still rejects it.
  const failing = stream.apps();
  socket.receive({ type: 'error', requestType: 'get-apps', code: 'internal', message: 'Library unavailable' });
  await assert.rejects(failing, /Library unavailable/);

  // Another tab takes the socket over, or the user signs out: the page hears why, and that the socket is gone.
  const ended = new Promise((resolve) => (stream.onended = (...args) => resolve(args)));
  socket.hangUp('Opened in another tab or browser');
  assert.deepEqual(await ended, ['The host closed the stream connection: Opened in another tab or browser.', true]);
  assert.equal(stream.closed, true);
  await assert.rejects(stream.apps(), /another tab/);
  assert.equal(client.closedMessage(''), 'The host closed the stream connection.');
});

test('quitting the app waits for the host to say it stopped, and says why it did not', async () => {
  const { stream, socket } = await openStream();
  const quitting = stream.quit();
  assert.deepEqual(socket.sent.at(-1), { version: 2, type: 'stop-host-session' });
  let done = false;
  quitting.then(() => (done = true));
  socket.receive({ type: 'host-session-status', state: 'stopping' });
  await new Promise((resolve) => setTimeout(resolve, 0));
  assert.equal(done, false, 'stopping is not stopped');
  socket.receive({ type: 'host-session-status', state: 'stopped' });
  await quitting;

  const failed = stream.quit();
  socket.receive({ type: 'host-session-status', state: 'stopping' });
  socket.receive({ type: 'host-session-status', state: 'failed', message: 'A stream did not stop in time' });
  await assert.rejects(failed, /The host did not quit the app: A stream did not stop in time\./);

  const refused = stream.quit();
  socket.receive({ type: 'error', requestType: 'stop-host-session', code: 'forbidden', message: 'Another client started the app' });
  await assert.rejects(refused, /Another client started the app/);
});

test('a lapsed sign-in’s anonymous token does not replace the session’s', async () => {
  const api = await server.ssrLoadModule('/src/lib/api.ts');
  const realFetch = globalThis.fetch;
  const headers = [];
  globalThis.fetch = async (url, init = {}) => {
    headers.push([String(url), new Headers(init.headers).get('X-CSRF-Token')]);
    const body = String(url).endsWith('/api/csrf-token') ? { csrf_token: 'anonymous' } : { status: true };
    return new Response(JSON.stringify(body), { status: 200, headers: { 'Content-Type': 'application/json' } });
  };
  try {
    api.setCsrfToken('session');
    assert.equal(await api.sessionCsrfToken(), 'anonymous');
    await api.api.auth.logout();
    assert.deepEqual(headers.at(-1), ['/api/auth/logout', 'session']);
  } finally {
    globalThis.fetch = realFetch;
  }
});

test('the page carries no Experimental badge and has the stream video the e2e probe finds', () => {
  const { body } = render(Stream);
  assert.doesNotMatch(body, />Experimental</);
  assert.match(body, /<video id="stream-video"/);
  // The socket opens on Connect, not with the page.
  assert.match(body, /Checking this PC/);
});

test('concurrent signalling requests preserve each other’s waiters and correlate artwork by appId', async () => {
  const playMod = await server.ssrLoadModule('/src/lib/webrtc/play.ts');
  const { socket } = await openStream();
  const sigMod = await server.ssrLoadModule('/src/lib/webrtc/signalling.ts');
  // Open a fresh PlayStream-compatible socket and test Signalling directly.
  const opening = sigMod.Signalling.openWith('wss://host/play/signal', [sigMod.PROTOCOL]);
  const s = FakeSocket.last;
  s.open(sigMod.PROTOCOL);
  const sig = await opening;

  // Start two concurrent requests: the second must NOT clear the first's reply.
  const reqA = sig.request('get-apps', {}, 'apps');
  const reqB = sig.request('get-app-artwork', { appId: 'b' }, 'app-artwork', 15000, (m) => m.appId === 'b');
  // Deliver an out-of-order artwork reply for another appId first: must NOT satisfy reqB.
  s.receive({ type: 'app-artwork', appId: 'a', available: true, mimeType: 'image/png', data: 'QUFB' });
  s.receive({ type: 'apps', apps: [{ id: 'b', title: 'B', artworkAvailable: true, running: false }] });
  s.receive({ type: 'app-artwork', appId: 'b', available: true, mimeType: 'image/png', data: 'QkJC' });
  const [appsReply, artReply] = await Promise.all([reqA, reqB]);
  assert.equal(appsReply.apps[0].id, 'b');
  assert.equal(artReply.appId, 'b');
  assert.equal(artReply.data, 'QkJC');

  // Stream.svelte refreshes auth status before fetching the WebSocket CSRF token.
  const { readFileSync } = await import('node:fs');
  const streamSource = readFileSync(new URL('./src/pages/Stream.svelte', import.meta.url), 'utf8');
  assert.match(streamSource, /const auth = await api\.auth\.status\(\);[\s\S]*?ConsoleStream\.connect\(await sessionCsrfToken\(\)\)/);
  assert.ok(playMod.PlayStream);
  void socket;
});

test('browser stream pages gate pointer moves and wheel events on surface focus after Ctrl+Alt+Shift+Z', async () => {
  const { readFileSync } = await import('node:fs');
  const shared = readFileSync(new URL('./src/lib/webrtc/surface-input.ts', import.meta.url), 'utf8');
  assert.match(shared, /event\.code === 'KeyZ'[\s\S]*?event\.preventDefault\(\);[\s\S]*?\.blur\(\);/, 'surface-input.ts releases focus on Ctrl+Alt+Shift+Z');
  assert.match(shared, /else if \(document\.activeElement !== surface\)\s*\{\s*return;\s*\}/, 'surface-input.ts ignores pointer moves when surface is unfocused');
  assert.match(shared, /function wheel\(event: WheelEvent\)\s*\{[\s\S]*?document\.activeElement !== surface/, 'surface-input.ts ignores wheel events when surface is unfocused');
  for (const file of ['./src/pages/Stream.svelte', './src/guest/Guest.svelte', './src/play/Play.svelte']) {
    const src = readFileSync(new URL(file, import.meta.url), 'utf8');
    assert.match(src, /createSurfaceInput\(/, `${file} uses shared createSurfaceInput`);
  }
});

test('ConsoleStream answers host-initiated ICE restart offers on the existing peer connection', async () => {
  const { stream, socket } = await openStream();
  const remoteOffers = [];
  const fakePc = {
    localDescription: null,
    onicecandidate: null,
    ontrack: null,
    ondatachannel: null,
    async setRemoteDescription(desc) {
      remoteOffers.push(desc);
    },
    async createAnswer() {
      return { type: 'answer', sdp: ANSWER };
    },
    async setLocalDescription(desc) {
      this.localDescription = desc;
    },
    close() {},
  };
  Object.assign(stream, { pc: fakePc, sessionId: 42 });
  await stream.renegotiate(fakePc, 42, 'v=0\r\na=ice-ufrag:newufrag\r\na=imageattr:96 send [x=[1920:1920]]\r\n');
  assert.equal(remoteOffers.length, 1);
  assert.doesNotMatch(remoteOffers[0].sdp, /imageattr/);
  assert.match(remoteOffers[0].sdp, /a=ice-ufrag:newufrag/);
  const sent = socket.sent.at(-1);
  assert.equal(sent.type, 'answer');
  assert.equal(sent.sessionId, 42);
  assert.match(sent.sdp, /stereo=1;sprop-stereo=1/);
});

test('a failed ICE restart renegotiation is logged to the host and ends the stream for a rejoin', async () => {
  const { stream, socket } = await openStream();
  const ended = new Promise((resolve) => (stream.onended = (...args) => resolve(args)));
  const fakePc = {
    localDescription: null,
    onicecandidate: null,
    ontrack: null,
    ondatachannel: null,
    async setRemoteDescription() {
      throw new Error('Failed to set remote offer: bad ufrag');
    },
    async createAnswer() {
      return { type: 'answer', sdp: ANSWER };
    },
    async setLocalDescription() {},
    close() {},
  };
  Object.assign(stream, { pc: fakePc, sessionId: 42 });
  await stream.renegotiate(fakePc, 42, 'v=0\r\na=ice-ufrag:newufrag\r\n');
  const [reason, closed] = await ended;
  assert.match(reason, /could not be restored/);
  assert.equal(closed, false, 'the signalling socket is still open; the page rejoins over it');
  const types = socket.sent.map((m) => m.type);
  assert.ok(types.includes('client-log'), `client-log sent: ${types}`);
  assert.deepEqual(socket.sent.at(-1).type, 'stop-session');
  assert.match(socket.sent.find((m) => m.type === 'client-log').lines[0], /ICE restart renegotiation failed: Failed to set remote offer/);
});

test('the console and guest clients trickle ICE candidates over signalling', () => {
  const clientSrc = readFileSync(new URL('./src/lib/webrtc/client.ts', import.meta.url), 'utf8');
  assert.match(clientSrc, /pc\.onicecandidate = \(event\) => \{[\s\S]*?this\.sig\.send\('candidate', \{ sessionId, candidate: candidate\.candidate, mid:/);
  const guestSrc = readFileSync(new URL('./src/lib/webrtc/guest.ts', import.meta.url), 'utf8');
  assert.match(guestSrc, /pc\.onicecandidate = \(event\) => \{[\s\S]*?type: 'candidate', candidate: candidate\.candidate/);
});

test('moveMessage emits relative mouse deltas and drops zero or non-finite values', () => {
  assert.deepEqual(input.moveMessage(5, -3), { v: 1, type: 'mouse-move', dx: 5, dy: -3 });
  assert.deepEqual(input.moveMessage(0.25, 0), { v: 1, type: 'mouse-move', dx: 0.25, dy: 0 });
  assert.deepEqual(input.moveMessage(-0, 4), { v: 1, type: 'mouse-move', dx: 0, dy: 4 });
  assert.equal(input.moveMessage(0, 0), null);
  assert.equal(input.moveMessage(-0, -0), null);
  for (const [dx, dy] of [
    [NaN, 1],
    [1, NaN],
    [Infinity, 0],
    [0, -Infinity],
  ]) {
    assert.equal(input.moveMessage(dx, dy), null, `${dx},${dy}`);
  }
});

test('requestPointerLock tries unadjustedMovement first and falls back across sync throws and async rejections', async () => {
  // Void return (older browsers) succeeds on the first call with `this === el`.
  {
    const calls = [];
    const el = {
      requestPointerLock(...args) {
        assert.equal(this, el);
        calls.push(args);
      },
    };
    assert.equal(await input.requestPointerLock(el), true);
    assert.deepEqual(calls, [[{ unadjustedMovement: true }]]);
  }

  // Resolved Promise return succeeds on the first call.
  {
    const calls = [];
    const el = {
      requestPointerLock(...args) {
        calls.push(args);
        return Promise.resolve();
      },
    };
    assert.equal(await input.requestPointerLock(el), true);
    assert.deepEqual(calls, [[{ unadjustedMovement: true }]]);
  }

  // Synchronous throw on options bag falls back to no-arg requestPointerLock() (both void and Promise).
  for (const fallbackReturn of [undefined, Promise.resolve()]) {
    const calls = [];
    const el = {
      requestPointerLock(...args) {
        calls.push(args);
        if (args.length > 0) throw new TypeError('options unsupported');
        return fallbackReturn;
      },
    };
    assert.equal(await input.requestPointerLock(el), true);
    assert.deepEqual(calls, [[{ unadjustedMovement: true }], []]);
  }

  // Async NotSupportedError rejection (Safari / older Firefox / Linux) falls back to no-arg call.
  for (const fallbackReturn of [undefined, Promise.resolve()]) {
    const calls = [];
    const el = {
      requestPointerLock(...args) {
        calls.push(args);
        if (args.length > 0) {
          return Promise.reject(Object.assign(new Error('unadjustedMovement unsupported'), { name: 'NotSupportedError' }));
        }
        return fallbackReturn;
      },
    };
    assert.equal(await input.requestPointerLock(el), true);
    assert.deepEqual(calls, [[{ unadjustedMovement: true }], []]);
  }

  // Denied / aborted lock does not spam a second request.
  for (const name of ['NotAllowedError', 'SecurityError', 'AbortError']) {
    const calls = [];
    const el = {
      requestPointerLock(...args) {
        calls.push(args);
        return Promise.reject(Object.assign(new Error(name), { name }));
      },
    };
    assert.equal(await input.requestPointerLock(el), false);
    assert.equal(calls.length, 1, name);
  }

  // Fallback failure and missing API return false cleanly.
  assert.equal(
    await input.requestPointerLock({
      requestPointerLock() {
        return Promise.reject(new Error('failed'));
      },
    }),
    false,
  );
  assert.equal(await input.requestPointerLock({}), false);
  assert.equal(await input.requestPointerLock(null), false);
});

test('exitPointerLock exits only when a pointer lock element is active', () => {
  let exited = 0;
  const unlocked = { pointerLockElement: null, exitPointerLock: () => exited++ };
  input.exitPointerLock(unlocked);
  assert.equal(exited, 0);

  const locked = { pointerLockElement: {}, exitPointerLock: () => exited++ };
  input.exitPointerLock(locked);
  assert.equal(exited, 1);

  assert.doesNotThrow(() =>
    input.exitPointerLock({
      pointerLockElement: {},
      exitPointerLock() {
        throw new Error('detached');
      },
    }),
  );
  assert.doesNotThrow(() => input.exitPointerLock(undefined));
});

test('routePointer separates locked relative motion, unlocked absolute motion, and touch/pen bypass', () => {
  const evt = (overrides) => ({ type: 'pointermove', pointerType: 'mouse', movementX: 0, movementY: 0, buttons: 0, ...overrides });

  // Unlocked with preference off: absolute path with capture on pointerdown.
  assert.deepEqual(
    input.routePointer(evt({ type: 'pointerdown', buttons: 1 }), 0, { pointerLockPref: false, pointerLocked: false }),
    { kind: 'absolute', capture: true },
  );
  assert.deepEqual(
    input.routePointer(evt({ movementX: 10, movementY: -5 }), 0, { pointerLockPref: false, pointerLocked: false }),
    { kind: 'absolute', capture: false },
  );

  // Unlocked with preference on: mouse pointerdown requests lock (no capture), touch/pen stays absolute.
  assert.deepEqual(
    input.routePointer(evt({ type: 'pointerdown', buttons: 1 }), 0, { pointerLockPref: true, pointerLocked: false }),
    { kind: 'request-lock' },
  );
  for (const pointerType of ['touch', 'pen']) {
    assert.deepEqual(
      input.routePointer(evt({ type: 'pointerdown', pointerType, buttons: 1 }), 0, { pointerLockPref: true, pointerLocked: false }),
      { kind: 'absolute', capture: true },
      `${pointerType} never requests pointer lock`,
    );
  }

  // Locked: mouse pointermove sends relative deltas even without buttons held, plus button transitions.
  assert.deepEqual(
    input.routePointer(evt({ movementX: 12, movementY: -4, buttons: 0 }), 0, { pointerLockPref: true, pointerLocked: true }),
    { kind: 'relative', move: { v: 1, type: 'mouse-move', dx: 12, dy: -4 }, buttons: [], mask: 0 },
  );
  assert.deepEqual(
    input.routePointer(evt({ movementX: 0, movementY: 0, buttons: 3 }), 1, { pointerLockPref: true, pointerLocked: true }),
    { kind: 'relative', move: null, buttons: [{ v: 1, type: 'mouse-button', button: 2, down: true }], mask: 3 },
  );
  // Locked mouse pointerdown/pointerup emit button changes only, never absolute position or movement.
  assert.deepEqual(
    input.routePointer(evt({ type: 'pointerdown', movementX: 5, movementY: 5, buttons: 1 }), 0, { pointerLockPref: true, pointerLocked: true }),
    { kind: 'relative', move: null, buttons: [{ v: 1, type: 'mouse-button', button: 0, down: true }], mask: 1 },
  );
  assert.deepEqual(
    input.routePointer(evt({ type: 'pointerup', buttons: 0 }), 1, { pointerLockPref: true, pointerLocked: true }),
    { kind: 'relative', move: null, buttons: [{ v: 1, type: 'mouse-button', button: 0, down: false }], mask: 0 },
  );

  // Locked: touch and pen still bypass relative mode and keep absolute coordinates without pointer capture.
  for (const pointerType of ['touch', 'pen']) {
    assert.deepEqual(
      input.routePointer(evt({ type: 'pointerdown', pointerType, movementX: 8, buttons: 1 }), 0, { pointerLockPref: true, pointerLocked: true }),
      { kind: 'absolute', capture: false },
      `${pointerType} pointerdown stays absolute while locked`,
    );
    assert.deepEqual(
      input.routePointer(evt({ type: 'pointermove', pointerType, movementX: 8, buttons: 1 }), 1, { pointerLockPref: true, pointerLocked: true }),
      { kind: 'absolute', capture: false },
      `${pointerType} pointermove stays absolute while locked`,
    );
  }
});

test('createSurfaceInput handles pointer lock, Ctrl+Alt+Shift+Z escape, relative motion, and touch/pen guards', () => {
  const prevDoc = globalThis.document;
  const sent = [];
  let released = 0;
  let focused = 0;
  let blurred = 0;
  let escaped = 0;
  let unlocked = 0;
  let exited = 0;
  let requested = 0;
  let captured = 0;
  let pointerLocked = false;
  let pointerLockPref = false;
  let active = true;
  let canLock = true;
  const surface = {
    focus() {
      focused += 1;
      globalThis.document.activeElement = surface;
    },
    blur() {
      blurred += 1;
      globalThis.document.activeElement = null;
    },
    setPointerCapture() {
      captured += 1;
    },
    requestPointerLock() {
      requested += 1;
      return Promise.resolve();
    },
  };
  globalThis.document = {
    activeElement: null,
    pointerLockElement: null,
    exitPointerLock() {
      exited += 1;
      globalThis.document.pointerLockElement = null;
    },
  };
  try {
    const ctrl = createSurfaceInput({
      isActive: () => active,
      getSurface: () => surface,
      getVideo: () => ({ videoWidth: 1920, videoHeight: 1080 }),
      getStream: () => ({
        send: (m) => m && sent.push(m),
        releaseAll: () => (released += 1),
      }),
      getVideoRect: () => ({ read: () => ({ left: 0, top: 0, width: 1920, height: 1080 }) }),
      getTargetSize: () => null,
      getPointerLockPref: () => pointerLockPref,
      setPointerLockPref: (v) => (pointerLockPref = v),
      getPointerLocked: () => pointerLocked,
      setPointerLocked: (v) => (pointerLocked = v),
      canLock: () => canLock,
      onUnlocked: () => (unlocked += 1),
      onEscape: () => (escaped += 1),
    });

    // Respects canLock gate and ignores touch/pen toggle clicks.
    canLock = false;
    ctrl.togglePointerLock({ pointerType: 'mouse' });
    assert.equal(pointerLockPref, false);
    canLock = true;
    ctrl.togglePointerLock({ pointerType: 'touch' });
    ctrl.togglePointerLock({ pointerType: 'pen' });
    assert.equal(pointerLockPref, false);
    assert.equal(requested, 0);

    // Enabling lock focuses surface and requests pointer lock.
    ctrl.togglePointerLock({ pointerType: 'mouse' });
    assert.equal(pointerLockPref, true);
    assert.equal(requested, 1);
    assert.equal(focused, 1);

    // Acquiring lock updates state; relative mouse motion skips setPointerCapture.
    globalThis.document.pointerLockElement = surface;
    ctrl.syncPointerLock();
    assert.equal(pointerLocked, true);
    ctrl.pointer({
      type: 'pointermove',
      pointerType: 'mouse',
      pointerId: 1,
      movementX: 12,
      movementY: -4,
      buttons: 1,
      preventDefault() {},
    });
    assert.equal(captured, 0);
    assert.deepEqual(sent[0], { v: 1, type: 'mouse-move', dx: 12, dy: -4 });
    assert.deepEqual(sent[1], { v: 1, type: 'mouse-button', button: 0, down: true });

    // Losing lock calls releaseAll(), resets buttons, and triggers onUnlocked.
    globalThis.document.pointerLockElement = null;
    ctrl.syncPointerLock();
    assert.equal(pointerLocked, false);
    assert.equal(released, 1);
    assert.equal(unlocked, 1);

    // Ctrl+Alt+Shift+Z exits pointer lock, blurs surface, and invokes onEscape.
    globalThis.document.pointerLockElement = surface;
    ctrl.key({ ctrlKey: true, altKey: true, shiftKey: true, code: 'KeyZ', preventDefault() {} }, true);
    assert.equal(exited, 1);
    assert.equal(blurred, 1);
    assert.equal(escaped, 1);
  } finally {
    globalThis.document = prevDoc;
  }
});

test('all three stream pages wire createSurfaceInput, pointer lock, cursor suppression, and cleanup invariants', () => {
  for (const file of ['./src/play/Play.svelte', './src/pages/Stream.svelte', './src/guest/Guest.svelte']) {
    const src = readFileSync(new URL(file, import.meta.url), 'utf8');
    assert.match(src, /createSurfaceInput\(/, `${file} delegates input handling to createSurfaceInput`);
    assert.match(src, /onpointerlockchange=\{syncPointerLock\}/, `${file} listens to pointerlockchange`);
    assert.match(src, /onpointerlockerror=\{onPointerLockError\}/, `${file} listens to pointerlockerror`);
    assert.match(src, /pointerLocked \? 'none' :/, `${file} hides cursor on surface while locked`);
    const blurBody = src.slice(src.indexOf('function blurred()'), src.indexOf('onDestroy('));
    assert.match(blurBody, /exitPointerLock\(\);/, `${file} exits pointer lock on blur`);
    const destroyBody = src.slice(src.indexOf('onDestroy('), src.indexOf('</script>'));
    assert.match(destroyBody, /exitPointerLock\(\);/, `${file} exits pointer lock on destroy`);
  }

  const guestSrc = readFileSync(new URL('./src/guest/Guest.svelte', import.meta.url), 'utf8');
  assert.match(guestSrc, /\{#if typing && canPointerLock\}/, 'Guest.svelte gates Lock mouse button on typing permission');
  assert.match(guestSrc, /canLock:\s*\(\)\s*=>\s*typing/, 'Guest.svelte guards togglePointerLock on typing');
  assert.match(guestSrc, /overlayCursor && phase === 'streaming' && !pointerLocked/, 'Guest.svelte suppresses overlay cursor while locked');
  assert.match(guestSrc, /function stagePointerMove[\s\S]*?if \(pointerLocked\) return;/, 'Guest.svelte keeps floating bar hidden while locked');
  const stoppedBody = guestSrc.slice(guestSrc.indexOf('function stopped()'), guestSrc.indexOf('function over('));
  assert.match(stoppedBody, /exitPointerLock\(\);/, 'Guest.svelte exits pointer lock on stop/leave');

  const streamSrc = readFileSync(new URL('./src/pages/Stream.svelte', import.meta.url), 'utf8');
  const leaveBody = streamSrc.slice(streamSrc.indexOf('function leave()'), streamSrc.indexOf('function disconnect()'));
  assert.match(leaveBody, /exitPointerLock\(\);/, 'Stream.svelte exits pointer lock on disconnect/quit');
  const endedBody = streamSrc.slice(streamSrc.indexOf('function ended('), streamSrc.indexOf('async function refreshApps()'));
  assert.match(endedBody, /exitPointerLock\(\);/, 'Stream.svelte exits pointer lock on stream end');
});

test('Stream.svelte invalidates CachedRect when flow bar or notices above video shift vertical offset', () => {
  const streamSrc = readFileSync(new URL('./src/pages/Stream.svelte', import.meta.url), 'utf8');
  assert.match(streamSrc, /<div class="page" bind:this=\{page\}>/, 'Stream.svelte binds flow page container');
  assert.match(streamSrc, /<div class="bar" bind:this=\{bar\}>/, 'Stream.svelte binds stream toolbar');
  assert.match(
    streamSrc,
    /new ResizeObserver\(\(\) => videoRect\.invalidate\(\)\)[\s\S]*?ro\.observe\(page\)[\s\S]*?ro\.observe\(page\.parentElement\)[\s\S]*?ro\.observe\(bar\)[\s\S]*?ro\.disconnect\(\)/,
    'Stream.svelte observes flow layout containers above video and disconnects observer',
  );
  assert.match(
    streamSrc,
    /\$effect\(\(\) => \{[\s\S]*?void phase;[\s\S]*?void status;[\s\S]*?void error;[\s\S]*?void quitting;[\s\S]*?void muted;[\s\S]*?void anyNetwork;[\s\S]*?videoRect\.invalidate\(\);/,
    'Stream.svelte invalidates videoRect when conditional banner/bar state changes',
  );
  assert.match(
    streamSrc,
    /onPointerDown:\s*\(\)\s*=>\s*\{[\s\S]*?videoRect\.invalidate\(\);[\s\S]*?unmute\(\);[\s\S]*?\}/,
    'Stream.svelte invalidates videoRect on pointerdown before mapping pointer coordinates',
  );

  // Verify CachedRect refreshes shifted top offset (e.g. bar unwrapping after Unmute hides) once invalidated.
  const prevDoc = globalThis.document;
  const prevRo = globalThis.ResizeObserver;
  const observed = [];
  let roCallback = null;
  globalThis.document = { addEventListener() {}, removeEventListener() {} };
  globalThis.ResizeObserver = class {
    constructor(cb) {
      roCallback = cb;
    }
    observe(target) {
      observed.push(target);
    }
    disconnect() {}
  };
  try {
    let rect = { left: 40, top: 180, width: 1280, height: 720 };
    const video = { getBoundingClientRect: () => rect };
    const bar = { id: 'bar' };
    const videoRect = new input.CachedRect();
    videoRect.setElement(video);
    const flowObserver = new globalThis.ResizeObserver(() => videoRect.invalidate());
    flowObserver.observe(bar);

    assert.deepEqual(videoRect.read(), { left: 40, top: 180, width: 1280, height: 720 });
    // Banner/bar shrinks without changing video width/height: only top shifts from 180 -> 132.
    rect = { left: 40, top: 132, width: 1280, height: 720 };
    roCallback();
    assert.deepEqual(videoRect.read(), { left: 40, top: 132, width: 1280, height: 720 });
    assert.deepEqual(observed, [video, bar]);
    videoRect.destroy();
    flowObserver.disconnect();
  } finally {
    globalThis.document = prevDoc;
    globalThis.ResizeObserver = prevRo;
  }
});
