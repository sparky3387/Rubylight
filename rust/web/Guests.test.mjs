import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { after, test } from 'node:test';
import { createTestServer } from './test-server.mjs';
import { WebIdlGamepad } from './test-gamepad.mjs';

// Guests of the Stream page (docs/browser-guests.md): the owner's links and the guest page's client.
globalThis.location = new URL('https://192.168.4.69:47990/guest/');
globalThis.window = new EventTarget();
const server = await createTestServer();
const guests = await server.ssrLoadModule('/src/lib/guests.ts');
const guest = await server.ssrLoadModule('/src/lib/webrtc/guest.ts');
const gamepad = await server.ssrLoadModule('/src/lib/webrtc/gamepad.ts');
const { default: GuestPanel } = await server.ssrLoadModule('/src/components/stream/GuestPanel.svelte');
const guestMod = await server.ssrLoadModule('/src/guest/Guest.svelte');
const Guest = guestMod.default;
const { default: JoinCard, PERMISSION_TEXT } = await server.ssrLoadModule('/src/guest/GuestJoinCard.svelte');
const { render } = await server.ssrLoadModule('svelte/server');

const TOKEN = '0123456789abcdef0123456789abcdef';

test('a link lasts one hour, a day, or five minutes to seven days', () => {
  assert.equal(guests.lifetime('1h', 0, 0), 3600);
  assert.equal(guests.lifetime('24h', 0, 0), 86_400);
  assert.equal(guests.lifetime('custom', 2, 3600), 7200);
  assert.equal(guests.lifetime('custom', 5, 60), 300);
  assert.equal(guests.lifetime('custom', 4, 60), null);
  assert.equal(guests.lifetime('custom', 7, 86_400), 7 * 86_400);
  assert.equal(guests.lifetime('custom', 8, 86_400), null);
  assert.equal(guests.lifetime('custom', Number(''), 60), null);
  assert.equal(guests.lifetime('custom', Number('x'), 60), null);
});

test('the link carries the token in its fragment, at an address a guest can open', () => {
  assert.equal(guests.guestLink('192.168.4.69:47990', TOKEN), `https://192.168.4.69:47990/guest/#${TOKEN}`);
  // A console opened on this PC gives the PC's LAN address instead of localhost.
  const page = (host) => {
    const url = new URL(`https://${host}/`);
    return { hostname: url.hostname, host: url.host, port: url.port };
  };
  // The link goes to the guest page's own port, never the console's.
  assert.equal(guests.linkAddress(page('localhost:47990'), ['192.168.4.69'], 47991), '192.168.4.69:47991');
  assert.equal(guests.linkAddress(page('127.0.0.1:47990'), ['192.168.4.69'], 47991), '192.168.4.69:47991');
  assert.equal(guests.linkAddress(page('[::1]:47990'), ['192.168.4.69'], 47991), '192.168.4.69:47991');
  assert.equal(guests.linkAddress(page('pc.local:47990'), ['192.168.4.69'], 47991), 'pc.local:47991');
  assert.equal(guests.linkAddress(page('localhost:47990'), [], 47991), 'localhost:47991');
  // An address the owner typed without a port gets the guest port; one with a port keeps it.
  assert.equal(guests.withPort('home.example.org', 47991), 'home.example.org:47991');
  assert.equal(guests.withPort(' home.example.org:443 ', 47991), 'home.example.org:443');
  assert.equal(guests.withPort('[2001:db8::1]', 47991), '[2001:db8::1]:47991');
  assert.equal(guests.withPort('[2001:db8::1]:8443', 47991), '[2001:db8::1]:8443');
  for (const good of ['192.168.4.69:47990', 'home.example.org', '[2001:db8::1]:47990']) assert.ok(guests.validAddress(good), good);
  for (const bad of ['', 'a b', 'host/path', 'https://host', 'host:port', 'host#x']) assert.ok(!guests.validAddress(bad), bad);
  assert.equal(guests.addressProblem('192.168.4.69:47990'), undefined);
  assert.equal(guests.addressProblem('host/path'), 'A host name or IP address, with an optional port');
  for (const local of ['localhost:47990', '127.0.0.1', '[::1]:47990', 'pc.localhost'])
    assert.equal(guests.addressProblem(local), 'Only this PC opens this address', local);
});

test('expiry reads in minutes, hours or days', () => {
  assert.equal(guests.expiresIn(1000 + 59 * 60, 1000), 'in 59 min');
  assert.equal(guests.expiresIn(1000 + 10, 1000), 'in 1 min');
  assert.equal(guests.expiresIn(1000 + 23 * 3600, 1000), 'in 23 h');
  assert.equal(guests.expiresIn(1000 + 6 * 86_400, 1000), 'in 6 days');
  assert.equal(guests.expiresIn(1000, 1000), 'expired');
  assert.equal(guests.expiresIn(900, 1000), 'expired');
  assert.equal(guests.permissionLabel('controller-keyboard-mouse'), 'Controller, keyboard and mouse');
});

test('the guest page takes the token from the fragment only in its exact form', () => {
  assert.equal(guest.inviteToken(`#${TOKEN}`), TOKEN);
  assert.equal(guest.inviteToken(`#${TOKEN.toUpperCase()}`), TOKEN);
  for (const bad of ['', '#', `#${TOKEN.slice(1)}`, `#${TOKEN}0`, `#${TOKEN.slice(1)}g`]) assert.equal(guest.inviteToken(bad), null, bad);
  assert.equal(guest.guestSignalUrl({ protocol: 'https:', host: 'pc:47990' }), 'wss://pc:47990/guest/signal');
});

test('only a link that still works waits, and a withdrawn or wrong one is final', () => {
  const wait = guest.ending({ type: 'error', code: 'not-streaming', message: 'The host is not streaming right now.' });
  assert.deepEqual(wait, { code: 'not-streaming', message: 'The host is not streaming right now.', wait: true, final: false });
  assert.equal(guest.ending({ type: 'ended', reason: 'ended', message: 'x' }).wait, true);
  assert.equal(guest.ending({ type: 'ended', reason: 'revoked', message: 'x' }).final, true);
  assert.equal(guest.ending({ type: 'error', code: 'invalid-link', message: 'x' }).final, true);
  const kicked = guest.ending({ type: 'ended', reason: 'kicked', message: 'The host removed you from the stream.' });
  assert.equal(kicked.wait || kicked.final, false);
  assert.equal(guest.ending({ type: 'error', code: 'full', message: 'x' }).final, false);
  // A lost connection waits too: the page rejoins with backoff while the token still works.
  assert.deepEqual(guest.ending({}), { code: 'connection-lost', message: 'The connection to the PC was lost. Check your network and join again.', wait: true, final: false });
  assert.equal(guest.ending({ type: 'error', code: 'timeout', message: 'x' }).wait, true);
  assert.equal(guest.ending({ type: 'error', code: 'unsupported-codec', message: 'x' }).wait, false);
  assert.ok(!guest.gamepads('view') && !guest.keyboardMouse('view'));
  assert.ok(guest.gamepads('controller') && !guest.keyboardMouse('controller'));
  assert.ok(guest.gamepads('controller-keyboard-mouse') && guest.keyboardMouse('controller-keyboard-mouse'));
});

/** A WebSocket the test drives. */
class FakeSocket {
  constructor(url, protocols) {
    this.url = url;
    this.protocols = protocols;
    this.protocol = '';
    this.sent = [];
    this.closed = false;
  }
  send(data) {
    this.sent.push(JSON.parse(data));
  }
  close() {
    this.closed = true;
  }
  open(protocol = guest.GUEST_PROTOCOL) {
    this.protocol = protocol;
    this.onopen?.();
  }
  say(message) {
    this.onmessage?.({ data: JSON.stringify(message) });
  }
}

const activeStreams = [];
after(() => {
  for (const stream of activeStreams) {
    clearTimeout(stream.joinTimer);
    clearTimeout(stream.inputTimer);
  }
});

function joining(probe = async () => 200) {
  let socket;
  const endings = [];
  const stream = guest.GuestStream.join(TOKEN, 'Sam', {}, () => assert.fail('no stream'), 'wss://pc/guest/signal', (url, protocols) => (socket = new FakeSocket(url, protocols)), probe);
  stream.onended = (why) => endings.push(why);
  activeStreams.push(stream);
  return { stream, socket, endings };
}

test('the page sends its token and name first, on the guest subprotocol', () => {
  const { socket, endings } = joining();
  assert.deepEqual(socket.protocols, ['rubylight.guest.v1']);
  assert.deepEqual(socket.sent, []);
  socket.open();
  assert.deepEqual(socket.sent, [{ type: 'join', token: TOKEN, name: 'Sam' }]);
  socket.say({ type: 'error', code: 'not-streaming', message: 'The host is not streaming right now.' });
  assert.equal(endings.length, 1);
  assert.equal(endings[0].wait, true);
  assert.ok(socket.closed);
  // The close after the message says nothing more.
  socket.onclose?.({});
  assert.equal(endings.length, 1);
});

test('a host that answers with another subprotocol gets no token', () => {
  const { socket, endings } = joining();
  socket.open('rubylight.signal.v2');
  assert.deepEqual(socket.sent, []);
  assert.equal(endings[0].code, 'protocol');
});

test('a refused socket, a revoked link and a lost connection each say so once', async () => {
  let probes = 0;
  let run = joining(async () => (probes++, 200));
  run.socket.onerror?.({});
  run.socket.onclose?.({});
  await new Promise((resolve) => setTimeout(resolve));
  assert.deepEqual(run.endings.map((e) => e.code), ['refused']);
  assert.equal(probes, 1);
  run = joining();
  run.socket.open();
  run.socket.say({ type: 'ended', reason: 'revoked', message: 'The host withdrew this invite link.' });
  assert.deepEqual(run.endings.map((e) => [e.code, e.final]), [['revoked', true]]);
  run = joining();
  run.socket.open();
  run.socket.onclose?.({});
  assert.deepEqual(run.endings.map((e) => e.code), ['connection-lost']);
});

test('a browser that cannot decode the owner’s codec refuses before answering, naming the codec', () => {
  const caps = (...codecs) => ({ codecs: codecs.map((c) => (typeof c === 'string' ? { mimeType: c } : c)), headerExtensions: [] });
  assert.equal(guest.guestCodecSupported('AV1', caps('video/av1')), true);
  assert.equal(guest.guestCodecSupported('AV1', caps('video/h264')), false);
  assert.equal(guest.guestCodecSupported('HEVC', caps('video/h265')), true);
  assert.equal(guest.guestCodecSupported('H.264', caps({ mimeType: 'video/h264', sdpFmtpLine: 'profile-level-id=42e01f' })), true);
  assert.equal(guest.guestCodecSupported('H.264', caps({ mimeType: 'video/h264', sdpFmtpLine: 'profile-level-id=640032' })), false);
  // No capability list: attempt the stream and let negotiation decide, as before.
  assert.equal(guest.guestCodecSupported('AV1', null), true);
  assert.equal(guest.guestCodecSupported('AV1', undefined), true);
  const ending = guest.unsupportedCodecEnding('AV1');
  assert.equal(ending.code, 'unsupported-codec');
  assert.match(ending.message, /AV1/);
  assert.match(ending.message, /switch the stream to H\.264/);
  assert.equal(ending.wait, false);
});

test('the guest join and input open are timed, and joining can be cancelled', async () => {
  const { socket, endings } = joining();
  socket.open();
  // The offer path preflights and answers only with a decodable codec; with no capability
  // list in Node the attempt goes ahead — here the fake pc proves candidates trickle.
  const fakePc = {
    localDescription: { sdp: 'v=0' },
    onicecandidate: null,
    ontrack: null,
    ondatachannel: null,
    async setRemoteDescription() {},
    async createAnswer() {
      return { type: 'answer', sdp: ['v=0', 'm=audio 9 UDP/TLS/RTP/SAVPF 111', 'a=rtpmap:111 opus/48000/2', ''].join('\r\n') };
    },
    async setLocalDescription() {},
    createDataChannel() {
      const channel = { readyState: 'open', onopen: null, onclose: null, send() {} };
      queueMicrotask(() => channel.onopen?.());
      return channel;
    },
    close() {},
  };
  globalThis.RTCPeerConnection = class {
    constructor() {
      return fakePc;
    }
  };
  try {
    socket.say({ type: 'offer', sdp: 'v=0', name: 'Host', permission: 'controller-keyboard-mouse', codec: 'H.264', width: 1920, height: 1080, fps: 60 });
    await new Promise((resolve) => setTimeout(resolve, 10));
    assert.equal(endings.length, 0, JSON.stringify(endings));
    assert.ok(socket.sent.some((m) => m.type === 'answer'), JSON.stringify(socket.sent));
    assert.equal(typeof fakePc.onicecandidate, 'function', 'trickle wiring installed');
    fakePc.onicecandidate({ candidate: { candidate: 'candidate:1 1 udp 1 192.168.1.2 50000 typ host', sdpMid: '0' } });
    assert.ok(socket.sent.some((m) => m.type === 'candidate' && m.candidate.startsWith('candidate:1')), JSON.stringify(socket.sent));
    fakePc.onicecandidate({ candidate: null });
    assert.equal(socket.sent.filter((m) => m.type === 'candidate').length, 1, 'end-of-candidates sends nothing');
    // Mark connected so the connection watch stops instead of ticking on in the test.
    fakePc.connectionState = 'connected';
    fakePc.onconnectionstatechange?.();
    } finally {
    delete globalThis.RTCPeerConnection;
  }
  // The joining card offers Cancel while a join is in flight.
  const card = (props) => render(JoinCard, { props: { name: 'Sam', onjoin() {}, onleave() {}, ...props } }).body;
  assert.match(card({ phase: 'joining' }), />Cancel</);
  const guestSrc = readFileSync(new URL('./src/lib/webrtc/guest.ts', import.meta.url), 'utf8');
  assert.match(guestSrc, /JOIN_TIMEOUT_MS = 15_000/);
  assert.match(guestSrc, /INPUT_OPEN_TIMEOUT_MS = 10_000/);
  assert.match(guestSrc, /input channel did not open in time/);
});

test('leaving tells the host and ends without a message', () => {
  const { stream, socket, endings } = joining();
  socket.open();
  stream.leave();
  assert.deepEqual(socket.sent.at(-1), { type: 'leave' });
  assert.ok(socket.closed);
  assert.deepEqual(endings, []);
});

/** A data channel that is open and keeps what it was sent. */
const channel = () => ({ readyState: 'open', sent: [], send(data) { this.sent.push(JSON.parse(data)); } });

test('pads go out only with a controller permission, keys only with keyboard and mouse', async () => {
  for (const [permission, pads, keys] of [
    ['view', false, false],
    ['controller', true, false],
    ['controller-keyboard-mouse', true, true],
  ]) {
    const { stream, socket } = joining();
    socket.open();
    const [control, gamepads] = [channel(), channel()];
    let opened = 0;
    // The host's two channels are there for every guest; the page's `input` channel is not.
    Object.assign(stream, {
      joined: { name: 'Sam', permission, codec: 'AV1', width: 1920, height: 1080, fps: 60 },
      control,
      pad: gamepads,
      pc: {
        createDataChannel(label, options) {
          opened++;
          assert.equal(label, 'input');
          assert.equal(options.ordered, true);
          const input = channel();
          queueMicrotask(() => input.onopen());
          return input;
        },
      },
    });
    await stream.streaming();
    assert.equal(opened, keys ? 1 : 0, permission);
    stream.pollPads([pad()], 0);
    assert.equal(control.sent.length + gamepads.sent.length > 0, pads, permission);
    stream.send({ v: 1, type: 'key', code: 'KeyA', down: true });
    assert.equal(stream.input?.sent.length ?? 0, keys ? 1 : 0, permission);
  }
});

function pad(overrides = {}) {
  const buttons = Array.from({ length: 17 }, () => ({ pressed: false, value: 0 }));
  return { index: 0, id: 'Xbox 360 Controller (STANDARD GAMEPAD)', mapping: 'standard', buttons, axes: [0, 0, 0, 0], ...overrides };
}

test('pad buttons map to the host’s bits, triggers and sticks as the Gamepad API reads them', () => {
  // Gamepad API index and the bit rust/core/src/webrtc/gamepad.rs expects.
  const bits = { 0: 0, 1: 1, 2: 2, 3: 3, 4: 4, 5: 5, 8: 6, 9: 7, 10: 8, 11: 9, 12: 10, 13: 11, 14: 12, 15: 13, 16: 14 };
  for (const [index, bit] of Object.entries(bits)) {
    const buttons = pad().buttons;
    buttons[index] = { pressed: true, value: 1 };
    assert.equal(gamepad.stateMessage(pad({ buttons }), 1).buttons, 1 << bit, `button ${index}`);
  }
  const buttons = pad().buttons;
  buttons[6] = { pressed: true, value: 0.25 };
  buttons[7] = { pressed: false, value: 0.5 };
  const state = gamepad.stateMessage(pad({ buttons, axes: [0.5, -1, 0.25, 1] }), 7);
  assert.deepEqual(state, {
    v: 2,
    type: 'gamepad-state',
    controllerId: 0,
    seq: 7,
    buttons: 0,
    leftTrigger: 0.25,
    rightTrigger: 0.5,
    leftStickX: 0.5,
    leftStickY: -1,
    rightStickX: 0.25,
    rightStickY: 1,
  });
});

test('pads are announced once, sent on change or every 250 ms, and unplugged when gone', () => {
  const pads = new gamepad.Pads();
  let out = pads.poll([pad()], 0);
  assert.deepEqual(out.control.map((m) => m.type), ['gamepad-connected']);
  assert.equal(out.control[0].buttons, 17);
  assert.equal(out.gamepad.length, 1);
  assert.equal(pads.poll([pad()], 100).gamepad.length, 0, 'unchanged and not due');
  const buttons = pad().buttons;
  buttons[0] = { pressed: true, value: 1 };
  out = pads.poll([pad({ buttons })], 120);
  assert.deepEqual(out.control, []);
  assert.equal(out.gamepad[0].buttons, 1);
  assert.equal(out.gamepad[0].seq, 2);
  assert.equal(pads.poll([pad({ buttons })], 370).gamepad.length, 1, 'kept alive');
  // Another pad in the same slot is a new controller.
  out = pads.poll([pad({ id: 'Other' })], 380);
  assert.deepEqual(out.control.map((m) => m.type), ['gamepad-disconnected', 'gamepad-connected']);
  out = pads.poll([null], 400);
  assert.deepEqual(out.control, [{ v: 2, type: 'gamepad-disconnected', controllerId: 0 }]);
  pads.poll([pad({ index: 3 })], 500);
  assert.deepEqual(pads.release(), [{ v: 2, type: 'gamepad-disconnected', controllerId: 3 }]);
  assert.deepEqual(pads.release(), []);
});

test('the owner’s panel offers one Invite button and no Experimental label', () => {
  const { body } = render(GuestPanel);
  assert.match(body, />Invite</);
  assert.doesNotMatch(body, /experiment/i);
});

test('the guest page asks for a name with a link, and says when the link is cut short', () => {
  location.hash = `#${TOKEN}`;
  let { body } = render(Guest);
  assert.match(body, /Your name/);
  assert.match(body, />Join</);
  assert.match(body, /id="guest-video"/);
  location.hash = `#${TOKEN.slice(4)}`;
  ({ body } = render(Guest));
  assert.match(body, /This invite link is incomplete/);
  assert.doesNotMatch(body, /Your name/);
});

// Rubylight 7.0: the join card on its dark stage and the stream's bar.

test('the join card says what the host said, and keeps a browser’s own error under Details', () => {
  const card = (props) => render(JoinCard, { props: { name: 'Sam', onjoin() {}, onleave() {}, ...props } }).body;
  let body = card({ phase: 'name' });
  assert.match(body, /Join the stream/);
  assert.match(body, /The host sees the name you pick/);
  assert.match(body, /maxlength="32"/);
  body = card({ phase: 'joining' });
  assert.match(body, /role="status"[^>]*>Joining…/);
  // Waiting: the host's own sentence, or the page's when the host sent none.
  body = card({ phase: 'waiting', waiting: 'The host has not started a game yet.' });
  assert.match(body, /Waiting for the host/);
  assert.match(body, /The host has not started a game yet\./);
  assert.match(body, />Leave</);
  assert.doesNotMatch(body, /View only|Controller/, 'the permission is unknown before the first offer');
  body = card({ phase: 'waiting', permission: 'controller' });
  assert.match(body, /This page joins when the stream starts\./);
  assert.match(body, />Controller</);
  assert.deepEqual(Object.keys(PERMISSION_TEXT), ['view', 'controller', 'controller-keyboard-mouse']);
  // The three endings, and who may join again.
  body = card({ phase: 'ended', ended: { code: 'left', message: 'You left the stream.', final: false } });
  assert.match(body, /You left/);
  assert.match(body, />Join again</);
  body = card({ phase: 'ended', ended: { code: 'host-ended', message: 'The host stopped the stream.', final: false } });
  assert.match(body, /The stream stopped/);
  assert.match(body, /role="alert"[^>]*>The host stopped the stream\./);
  body = card({ phase: 'ended', ended: { code: 'invalid-link', message: 'This invite link does not work any more.', final: true } });
  assert.match(body, /This link no longer works/);
  assert.doesNotMatch(body, /Join again/);
  // A browser's WebRTC error is no sentence for a guest: it folds under Details.
  body = card({ phase: 'ended', ended: { code: 'browser', message: 'This browser could not play the stream: InvalidAccessError: Failed to set remote answer sdp', final: false } });
  assert.match(body, /role="alert"[^>]*>This browser could not play the stream\. Try another browser, or update this one\./);
  assert.match(body, /<details[^>]*><summary[^>]*>Details<\/summary>[\s\S]*InvalidAccessError: Failed to set remote answer sdp/);
  assert.doesNotMatch(body.slice(0, body.indexOf('<details')), /InvalidAccessError/);
});

test('the stream’s bar hides itself, leaves a mouse-and-keyboard guest’s pointer alone, and the page lets go on leaving', () => {
  const page = readFileSync(new URL('./src/guest/Guest.svelte', import.meta.url), 'utf8');
  // The page is a dark stage in either theme, and the bar a toolbar beside the picture, not in it.
  assert.match(page, /<main class="media-plane"/);
  const surface = page.slice(page.indexOf('class="surface"'), page.indexOf('</video>'));
  assert.doesNotMatch(surface, /class="bar"/);
  assert.match(page, /class="bar"\s+class:shown=\{barShown \|\| paused\}\s+role="toolbar"\s+aria-label="Stream controls"/);
  for (const control of ["{fullscreen ? 'Exit full screen' : 'Full screen'}", "{muted ? 'Unmute' : 'Mute'}", 'onclick={leave}>Leave<']) assert.ok(page.includes(control), control);
  // Four seconds without a reach for it; held while the pointer or the focus is on it.
  assert.match(page, /const BAR_MS = 4000;/);
  assert.match(page, /barTimer = setTimeout\(\(\) => \(barShown = barHeld\), BAR_MS\);/);
  assert.match(page, /onfocusin=\{\(\) => hold\(true\)\}/);
  assert.match(page, /onpointerenter=\{\(\) => hold\(true\)\}/);
  // A guest whose pointer plays or types wakes the bar only from the top wake band; view-only wakes anywhere.
  assert.match(page, /const WAKE_BAND_PX = 96;/);
  assert.match(page, /if \(event\.pointerType === 'mouse' \? inWakeBand\(event\) : touchStartedInWakeBand && inWakeBand\(event\)\) wake\(\);/);
  // Leaving the page tells the host and lets go of the tracks.
  assert.match(page, /onpagehide=\{\(\) => \{\s+stream\?\.leave\(\);\s+stopped\(\);\s+\}\}/);
  // The bar's motion stops with reduced motion.
  assert.match(page, /@media \(prefers-reduced-motion: reduce\)/);
  // The join card shares the page's build: nothing of the console's API.
  assert.doesNotMatch(readFileSync(new URL('./src/guest/GuestJoinCard.svelte', import.meta.url), 'utf8'), /lib\/api|lib\/session|router/);
});

test('the guest build is its own: base /guest/, its own entry, nothing of the console imported', () => {
  const config = readFileSync(new URL('./vite.guest.config.ts', import.meta.url), 'utf8');
  assert.match(config, /base: '\/guest\/'/);
  assert.match(config, /dist\/guest/);
  const html = readFileSync(new URL('./guest/index.html', import.meta.url), 'utf8');
  assert.match(html, /src\/guest\/main\.ts/);
  const page = readFileSync(new URL('./src/guest/Guest.svelte', import.meta.url), 'utf8');
  assert.doesNotMatch(page, /lib\/api|lib\/session|router/);
  const scripts = JSON.parse(readFileSync(new URL('./package.json', import.meta.url), 'utf8')).scripts;
  assert.match(scripts.build, /vite build && vite build --config vite\.guest\.config\.ts/);
});

test('a waiting page whose link expired says the link does not work, not that it was refused', async () => {
  // The guest port answers 404 once no link works: the socket fails, and so does the page's own address.
  let run = joining(async () => 404);
  run.socket.onclose?.({});
  await new Promise((resolve) => setTimeout(resolve));
  assert.deepEqual(run.endings.map((e) => [e.code, e.final]), [['invalid-link', true]]);
  assert.match(run.endings[0].message, /does not work/);
  // A host that cannot be reached at all is still a refusal.
  run = joining(async () => {
    throw new TypeError('Failed to fetch');
  });
  run.socket.onerror?.({});
  await new Promise((resolve) => setTimeout(resolve));
  assert.deepEqual(run.endings.map((e) => [e.code, e.final]), [['refused', false]]);
});

// "On the internet" in the invite dialog: the guest ports the router forwarded, the address the
// link takes, and what works instead when nothing reaches the PC.
const { default: InternetReach } = await server.ssrLoadModule('/src/components/stream/InternetReach.svelte');

const reachFixture = (over = {}) => ({
  checking: false,
  runs: true,
  method: 'UPnP',
  error: null,
  ports: [
    { protocol: 'TCP', port: 47991, external: 47991, reason: null },
    ...[8002, 8003, 8004, 8005].map((port) => ({ protocol: 'UDP', port, external: port, reason: null })),
  ],
  publicIpv4: '203.0.113.5',
  routerIpv4: '203.0.113.5',
  ipv6: null,
  address: '203.0.113.5:47991',
  notes: [],
  internetPlay: false,
  ipv6Listening: false,
  guestJoin: 'ask',
  ...over,
});

test('an internet invite names the guest ports and takes the address the host found', () => {
  assert.equal(guests.guestPorts(47991, [8005, 8002, 8003, 8004]), 'TCP 47991, UDP 8002-8005');
  assert.equal(guests.guestPorts(47991, [8002, 8009]), 'TCP 47991, UDP 8002, UDP 8009');
  assert.equal(guests.guestPorts(47991, []), 'TCP 47991');
  assert.deepEqual(guests.AUDIENCES.map((a) => a.value), ['local', 'internet']);
  // The local choice keeps the console's address; the internet one takes the host's, or none.
  assert.equal(guests.suggestedAddress('local', '192.168.4.69:47991', reachFixture()), '192.168.4.69:47991');
  assert.equal(guests.suggestedAddress('internet', '192.168.4.69:47991', reachFixture()), '203.0.113.5:47991');
  assert.equal(guests.suggestedAddress('internet', '192.168.4.69:47991', reachFixture({ address: null })), '');
  assert.equal(guests.suggestedAddress('internet', '192.168.4.69:47991', null), '');
  assert.deepEqual(
    guests.portLines([
      { protocol: 'TCP', port: 47991, external: 47991, reason: null },
      { protocol: 'UDP', port: 8002, external: 18002, reason: null },
      { protocol: 'UDP', port: 8003, external: null, reason: 'the router is out of mappings' },
    ]),
    [
      { label: 'TCP 47991', ok: true, detail: 'forwarded' },
      { label: 'UDP 8002', ok: true, detail: "forwarded as 18002, which guests can't use" },
      { label: 'UDP 8003', ok: false, detail: 'the router is out of mappings' },
    ],
  );
});

test('the dialog says whether the internet reaches the PC before the link is sent', () => {
  assert.equal(guests.reachVerdict(null).tone, 'neutral');
  assert.equal(guests.reachVerdict(reachFixture({ checking: true })).tone, 'neutral');
  assert.deepEqual(guests.reachVerdict(reachFixture()), { tone: 'ok', text: 'Guests on the internet reach this PC at 203.0.113.5:47991.' });
  assert.match(guests.reachVerdict(reachFixture({ address: '[2001:db8::7]:47991' })).text, /over IPv6 .* They need IPv6 too/);
  assert.equal(guests.reachVerdict(reachFixture({ address: null })).tone, 'warn');
  assert.match(guests.reachVerdict(reachFixture({ runs: false, address: null })).text, /listens on this PC only/);
  // Nothing reaches it: say plainly what works instead.
  const instead = guests.reachAlternatives(reachFixture({ address: null }), 'TCP 47991, UDP 8002-8005');
  assert.match(instead[0], /Tailscale or another VPN/);
  assert.match(instead[1], /IPv6, if you both have it: set IP versions to IPv4 and IPv6/);
  assert.match(instead[2], /forward TCP 47991, UDP 8002-8005 on your router by hand/);
  assert.equal(instead.length, 3);
  assert.match(
    guests.reachAlternatives(reachFixture({ address: null, ipv6Listening: true }), 'TCP 47991')[1],
    /allow TCP 47991 in to this PC in your router's IPv6 firewall/,
  );
  const nightjar = guests.reachAlternatives(reachFixture({ address: null, internetPlay: true }), '')[3];
  assert.match(nightjar, /Nightjar .* Play over the internet/);
  // Ask the player or Let in without asking already let a guest in: no setting to name.
  assert.doesNotMatch(nightjar, /When another device joins/);
  assert.match(
    guests.reachAlternatives(reachFixture({ address: null, internetPlay: true, guestJoin: 'off' }), '')[3],
    /When another device joins the running game set to Ask the player or Let in without asking/,
  );
});

test('the reach panel shows each port, the public address and the carrier-grade NAT note', () => {
  let { body } = render(InternetReach, { props: { reach: reachFixture(), ports: 'TCP 47991, UDP 8002-8005' } });
  assert.match(body, /Reachable/);
  assert.match(body, /203\.0\.113\.5:47991/);
  assert.match(body, /UDP 8005/);
  assert.match(body, /forwards only TCP 47991, UDP 8002-8005 on your router/);
  assert.match(body, /also with automatic port forwarding off/);
  assert.doesNotMatch(body, /Tailscale/);
  assert.doesNotMatch(body, /experiment/i);

  const cgnat = reachFixture({
    address: null,
    publicIpv4: null,
    routerIpv4: '100.72.0.1',
    notes: ["The router's own internet address (100.72.0.1) is not public: your internet provider shares one address among its customers (carrier-grade NAT), so nothing on the internet can open a port on it."],
  });
  ({ body } = render(InternetReach, { props: { reach: cgnat, ports: 'TCP 47991, UDP 8002-8005' } }));
  assert.match(body, /Not reachable/);
  assert.match(body, /100\.72\.0\.1 \(not public\)/);
  assert.match(body, /carrier-grade NAT/);
  assert.match(body, /Tailscale or another VPN/);

  const refused = reachFixture({
    address: null,
    method: null,
    error: 'the router answers none of UPnP, PCP and NAT-PMP: turn UPnP on in the router, or forward the ports by hand (no UPnP router found)',
    ports: [{ protocol: 'TCP', port: 47991, external: null, reason: 'the router refused the mapping' }],
  });
  ({ body } = render(InternetReach, { props: { reach: refused, ports: 'TCP 47991' } }));
  assert.match(body, /Not forwarded/);
  assert.match(body, /answers none of UPnP, PCP and NAT-PMP/);

  ({ body } = render(InternetReach, { props: { reach: null, ports: 'TCP 47991' } }));
  assert.match(body, /Asking the router to forward the guest ports/);
});

test('Guest.svelte closes any prior stream and ignores duplicate joins while joining', () => {
  const guest = readFileSync(new URL('./src/guest/Guest.svelte', import.meta.url), 'utf8');
  const joinBody = guest.slice(guest.indexOf('function join()'), guest.indexOf('function streaming('));
  assert.match(joinBody, /if \(!token \|\| !video \|\| phase === 'joining'\) return;/);
  assert.match(joinBody, /prior\?\.leave\(\)/);
});

test('GuestStream answers host-initiated ICE restart offers without replacing the peer connection', async () => {
  const { stream, socket, endings } = joining();
  socket.open();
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
      return {
        type: 'answer',
        sdp: ['v=0', 'm=audio 9 UDP/TLS/RTP/SAVPF 111', 'a=rtpmap:111 opus/48000/2', ''].join('\r\n'),
      };
    },
    async setLocalDescription(desc) {
      this.localDescription = desc;
    },
    close() {},
  };
  Object.assign(stream, { pc: fakePc });
  socket.say({ type: 'offer', sdp: 'v=0\r\na=ice-ufrag:guestrestart\r\n' });
  await new Promise((resolve) => setTimeout(resolve, 10));
  assert.equal(endings.length, 0);
  assert.equal(stream.pc, fakePc);
  assert.equal(remoteOffers.length, 1);
  assert.match(remoteOffers[0].sdp, /a=ice-ufrag:guestrestart/);
  const sent = socket.sent.at(-1);
  assert.equal(sent.type, 'answer');
  assert.match(sent.sdp, /stereo=1;sprop-stereo=1/);
});

test('a failed guest ICE restart ends as a lost connection the page rejoins', async () => {
  const { stream, socket, endings } = joining();
  socket.open();
  const fakePc = {
    localDescription: null,
    onicecandidate: null,
    ontrack: null,
    ondatachannel: null,
    async setRemoteDescription() {
      throw new Error('Failed to set remote offer');
    },
    async createAnswer() {
      return { type: 'answer', sdp: 'v=0' };
    },
    async setLocalDescription() {},
    close() {},
  };
  Object.assign(stream, { pc: fakePc });
  socket.say({ type: 'offer', sdp: 'v=0\r\na=ice-ufrag:guestrestart\r\n' });
  await new Promise((resolve) => setTimeout(resolve, 10));
  assert.equal(endings.length, 1);
  assert.equal(endings[0].code, 'connection-lost');
  assert.equal(endings[0].wait, true, 'the page rejoins with backoff while the token works');
  assert.match(endings[0].message, /could not be restored/);
});

test('the guest page asks Xbox Edge for gamepad input like the play page does', () => {
  const guest = readFileSync(new URL('./src/guest/Guest.svelte', import.meta.url), 'utf8');
  assert.match(guest, /gamepadInputEmulation = 'gamepad'/);
  const play = readFileSync(new URL('./src/play/Play.svelte', import.meta.url), 'utf8');
  assert.match(play, /gamepadInputEmulation = 'gamepad'/);
});

test('releasedPad() and GuestStream.pollPads preserve prototype-getter WebIDL Gamepad attributes on blur/hide', () => {
  const actuator = { playEffect() {}, reset() {} };
  const live = new WebIdlGamepad({ index: 3, pressed: [0, 1], axes: [0.5, -1, 0.25, 0.75], vibrationActuator: actuator });
  assert.deepEqual(Object.keys(live), [], 'WebIDL Gamepad exposes no own enumerable properties');

  const idle = gamepad.releasedPad(live);
  assert.equal(idle.index, 3);
  assert.equal(idle.id, live.id);
  assert.equal(idle.mapping, 'standard');
  assert.equal(idle.vibrationActuator, actuator);
  assert.equal(idle.buttons.length, 17);
  assert.ok(idle.buttons.every((b) => !b.pressed && b.value === 0));
  assert.deepEqual(idle.axes, [0, 0, 0, 0]);

  const { stream, socket } = joining();
  socket.open();
  const [control, gamepads] = [channel(), channel()];
  Object.assign(stream, {
    joined: { name: 'Sam', permission: 'controller', codec: 'H.264', width: 1920, height: 1080, fps: 60 },
    control,
    pad: gamepads,
  });

  // Active poll, then idle poll (tab hide / blur): no TypeError, no bogus disconnect, neutral state sent.
  stream.pollPads([live], 0, false);
  assert.equal(control.sent.length, 1);
  assert.equal(control.sent[0].type, 'gamepad-connected');
  assert.equal(control.sent[0].controllerId, 3);
  assert.equal(control.sent[0].id, live.id);
  assert.equal(control.sent[0].dualRumble, true);
  assert.equal(gamepads.sent.length, 1);
  assert.equal(gamepads.sent[0].buttons, 0b11);
  assert.equal(gamepads.sent[0].leftStickX, 0.5);

  stream.pollPads([live], 16, true);
  assert.equal(control.sent.length, 1, 'controller stays connected while released');
  assert.equal(gamepads.sent.length, 2);
  assert.equal(gamepads.sent[1].controllerId, 3);
  assert.equal(gamepads.sent[1].buttons, 0);
  assert.equal(gamepads.sent[1].leftStickX, 0);
  assert.equal(gamepads.sent[1].leftStickY, 0);
  assert.equal(gamepads.sent[1].rightStickX, 0);
  assert.equal(gamepads.sent[1].rightStickY, 0);

  // Cold idle poll (blur before first active poll) announces cleanly without throwing.
  const { stream: cold, socket: coldSocket } = joining();
  coldSocket.open();
  const [coldControl, coldPads] = [channel(), channel()];
  Object.assign(cold, {
    joined: { name: 'Sam', permission: 'controller', codec: 'H.264', width: 1920, height: 1080, fps: 60 },
    control: coldControl,
    pad: coldPads,
  });
  cold.pollPads([new WebIdlGamepad({ index: 1, pressed: [0], vibrationActuator: null })], 0, true);
  assert.equal(coldControl.sent.length, 1);
  assert.equal(coldControl.sent[0].controllerId, 1);
  assert.equal(coldControl.sent[0].dualRumble, false);
  assert.equal(coldPads.sent.length, 1);
  assert.equal(coldPads.sent[0].buttons, 0);
});

test('Guest.svelte schedules rAF before pollPads with error isolation and clears buttons in blurred()', () => {
  const page = readFileSync(new URL('./src/guest/Guest.svelte', import.meta.url), 'utf8');
  const streamingBody = page.slice(page.indexOf('function streaming('), page.indexOf('function stopped()'));
  const pollStart = streamingBody.indexOf('const poll = (now: number)');
  assert.ok(pollStart >= 0, streamingBody);
  const pollBody = streamingBody.slice(pollStart);
  assert.ok(
    pollBody.indexOf('frame = requestAnimationFrame(poll);') >= 0 &&
      pollBody.indexOf('frame = requestAnimationFrame(poll);') < pollBody.indexOf('pollPads'),
    pollBody,
  );
  assert.match(pollBody, /try\s*\{[\s\S]*?pollPads[\s\S]*?\}\s*catch/);

  const blurredBody = page.slice(page.indexOf('function blurred()'), page.indexOf('onMount(() =>'));
  assert.ok(
    blurredBody.indexOf('surfaceInput.resetButtons();') >= 0 &&
      blurredBody.indexOf('surfaceInput.resetButtons();') < blurredBody.indexOf('pollPads'),
    blurredBody,
  );
  assert.match(blurredBody, /try\s*\{[\s\S]*?pollPads[\s\S]*?\}\s*catch/);
});

test('Pads.poll detects numeric field changes without JSON.stringify', () => {
  const gamepadSrc = readFileSync(new URL('./src/lib/webrtc/gamepad.ts', import.meta.url), 'utf8');
  assert.doesNotMatch(gamepadSrc, /JSON\.stringify/);

  const pads = new gamepad.Pads();
  assert.equal(pads.poll([pad()], 0).gamepad.length, 1);
  // -0 vs 0 and NaN axes do not trigger spurious sends before keepalive.
  assert.equal(pads.poll([pad({ axes: [-0, 0, 0, 0] })], 50).gamepad.length, 0);
  const nanPad = pad({ axes: [NaN, 0, 0, 0] });
  assert.equal(pads.poll([nanPad], 60).gamepad.length, 1);
  assert.equal(pads.poll([nanPad], 80).gamepad.length, 0);
  // Trigger value change without button press still emits.
  const buttons = pad().buttons;
  buttons[7] = { pressed: false, value: 0.4 };
  const trig = pads.poll([pad({ buttons, axes: [NaN, 0, 0, 0] })], 100);
  assert.equal(trig.gamepad.length, 1);
  assert.equal(trig.gamepad[0].rightTrigger, 0.4);
});

test('Guest.svelte keeps gamepad input neutral while window is unfocused-but-visible until refocused', () => {
  assert.equal(guestMod.isGuestGamepadPaused(false, true), false);
  assert.equal(guestMod.isGuestGamepadPaused(false, false), true, 'unfocused-but-visible must pause guest gamepad');
  assert.equal(guestMod.isGuestGamepadPaused(true, true), true, 'hidden tab must pause guest gamepad');
  assert.equal(guestMod.shouldResumeGuestGamepadLoop(1, false, false), false);
  assert.equal(guestMod.shouldResumeGuestGamepadLoop(1, false, true), true);
  assert.equal(guestMod.shouldResumeGuestGamepadLoop(0, false, true), false);

  const channel = () => {
    const sent = [];
    return { sent, readyState: 'open', send: (text) => sent.push(JSON.parse(text)) };
  };
  const makePad = (index, pressed) => ({
    index,
    connected: true,
    id: 'Xbox Wireless Controller',
    buttons: Array.from({ length: 17 }, (_, i) => ({ pressed: pressed.includes(i), value: pressed.includes(i) ? 1 : 0 })),
    axes: [0.5, 0, 0, 0],
    vibrationActuator: null,
  });
  const [control, gamepads] = [channel(), channel()];
  const stream = Object.create(guest.GuestStream.prototype);
  Object.assign(stream, {
    joined: { permission: 'controller', width: 1920, height: 1080, fps: 60, codec: 'H.264' },
    control,
    pad: gamepads,
    pads: new gamepad.Pads(),
  });
  const pad0 = makePad(0, [0]);
  const pad1 = makePad(1, [1]);

  // 1. Focused & visible: sends live input.
  let hidden = false;
  let windowFocused = true;
  stream.pollPads([pad0, pad1], 0, guestMod.isGuestGamepadPaused(hidden, windowFocused));
  assert.equal(gamepads.sent.length, 2);
  assert.notEqual(gamepads.sent[0].buttons, 0);

  // 2. Window blurs while visible (`hidden === false`, `windowFocused === false`).
  windowFocused = false;
  assert.equal(guestMod.shouldResumeGuestGamepadLoop(2, hidden, windowFocused), false);
  stream.pollPads([pad0, pad1], 16, true); // blurred() releases to neutral
  assert.equal(gamepads.sent.length, 4);
  assert.equal(gamepads.sent[2].buttons, 0);
  assert.equal(gamepads.sent[3].buttons, 0);

  // 3. Unfocused poll or disconnect stays neutral — never overrides blur release.
  stream.pollPads([pad0], 32, guestMod.isGuestGamepadPaused(hidden, windowFocused));
  assert.equal(
    gamepads.sent.slice(4).some((msg) => msg.buttons !== 0 || msg.leftStickX !== 0),
    false,
    'unfocused-but-visible guest window must not send live gamepad input',
  );

  // 4. Window regains focus: resumes live gamepad input.
  windowFocused = true;
  assert.equal(guestMod.shouldResumeGuestGamepadLoop(1, hidden, windowFocused), true);
  stream.pollPads([pad0], 48, guestMod.isGuestGamepadPaused(hidden, windowFocused));
  assert.notEqual(gamepads.sent.at(-1).buttons, 0);

  // Source guards: Guest.svelte tracks windowFocused on window blur/focus and gates poll + disconnect.
  const page = readFileSync(new URL('./src/guest/Guest.svelte', import.meta.url), 'utf8');
  assert.match(page, /<svelte:window[\s\S]*?onblur=\{blurred\}[\s\S]*?onfocus=\{focused\}/);
  const blurredBody = page.slice(page.indexOf('function blurred()'), page.indexOf('onMount(() =>'));
  assert.match(blurredBody, /windowFocused = false;/);
  assert.match(blurredBody, /syncPadLoop\?\.\(\);/);
  const streamingBody = page.slice(page.indexOf('function streaming('), page.indexOf('function stopped()'));
  assert.match(streamingBody, /const paused = isGuestGamepadPaused\(document\.hidden, windowFocused\);/);
  assert.match(streamingBody, /if \(paused\) return;/);
  assert.match(streamingBody, /shouldResumeGuestGamepadLoop\(connectedPads, document\.hidden, windowFocused\)/);
  const disconnectBody = page.slice(page.indexOf('function onGamepadDisconnected()'), page.indexOf('const syncPointerLock'));
  assert.match(disconnectBody, /isGuestGamepadPaused\(document\.hidden, windowFocused\)/);
});
