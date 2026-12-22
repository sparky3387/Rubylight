import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { after, before, test } from 'node:test';
import { createTestServer } from './test-server.mjs';

// Rubylight 7.0's override cascade (#140): override-cascade.ts resolves, OverrideCascadeCards draws,
// the game page and the device page write their own layer. Also the game page's cover-lit header.
globalThis.location = new URL('http://localhost/');
globalThis.window = new EventTarget();
let server, render, lib, Cards, Header, DeviceEditor, DeviceOverrides, AppDraft, studio, allowed;
before(async () => {
  server = await createTestServer();
  ({ render } = await server.ssrLoadModule('svelte/server'));
  lib = await server.ssrLoadModule('/src/components/library/override-cascade.ts');
  ({ default: Cards } = await server.ssrLoadModule('/src/components/library/OverrideCascadeCards.svelte'));
  ({ default: Header } = await server.ssrLoadModule('/src/components/library/GameStudioHeader.svelte'));
  ({ default: DeviceEditor } = await server.ssrLoadModule('/src/components/devices/DeviceEditor.svelte'));
  ({ default: DeviceOverrides } = await server.ssrLoadModule('/src/components/library/DeviceOverrides.svelte'));
  ({ AppDraft } = await server.ssrLoadModule('/src/components/library/draft.svelte.ts'));
  studio = await server.ssrLoadModule('/src/components/library/game-studio.ts');
  ({ OVERRIDE_ALLOWED: allowed } = await server.ssrLoadModule('/src/lib/schema/overrides.gen.ts'));
});
after(() => server?.close());

const read = path => readFileSync(new URL(path, import.meta.url), 'utf8');
const source = name => read(`./src/components/${name}`);
const layers = ({ pair, app, device, host = {} } = {}) => [
  { id: 'pair', name: 'This game, this device', values: pair },
  { id: 'app', name: 'This game', values: app },
  { id: 'device', name: 'Living room TV', values: device },
  { id: 'host', name: 'Host', values: host },
];

test('every card is a setting the catalog lets a layer override, and the #140 keys are all there', () => {
  const catalog = read('../core/config/settings.toml');
  assert.ok(allowed.length > 90);
  for (const key of lib.CASCADE_KEYS) {
    assert.ok(allowed.includes(key), `${key} is override_allowed`);
    assert.ok(lib.cascadeSetting(key), `${key} has a catalog entry`);
    assert.match(catalog, new RegExp(`key = "${key}"`));
  }
  assert.equal(new Set(lib.CASCADE_KEYS).size, lib.CASCADE_KEYS.length);
  assert.deepEqual(lib.CASCADE_GROUPS.map(group => group.title), ['Display', 'HDR and RTX HDR', 'Stream and codec', 'Sound', 'Input']);
  for (const key of ['dd_resolution_option', 'dd_refresh_rate_option', 'dd_hdr_option', 'virtual_display_refresh', 'dd_activate_virtual_display',
    'hdr_peak_brightness', 'rtx_hdr', 'rtx_hdr_sdr_brightness', 'rtx_hdr_contrast', 'rtx_hdr_saturation', 'rtx_hdr_middle_gray',
    'max_bitrate', 'fec_percentage', 'hevc_mode', 'av1_mode', 'phase_lock', 'frame_limiter_enable', 'frame_limiter_fps_limit',
    'virtual_sink', 'audio_capture_mode', 'stream_mic', 'mouse_mode', 'controller', 'sdl_gamepad_compatibility']) {
    assert.ok(lib.CASCADE_KEYS.includes(key), key);
  }
  // A host-wide key gets no card, whatever a page asks for.
  assert.equal(lib.cascadeSetting('sunshine_name'), undefined);
  assert.equal(allowed.includes('sunshine_name'), false);
});

test('Desktop on one TV can set a still-picture rate or return to automatic pacing', () => {
  const key = 'minimum_fps_target';
  assert.ok(lib.CASCADE_GROUPS.find(group => group.id === 'stream').keys.includes(key));
  const rate = lib.cascadeSetting(key);
  const effective = text => lib.resolve(rate, layers({ pair: { [key]: lib.storedValue(rate, text) }, app: { [key]: 20 } }));
  assert.equal(lib.shown(rate, lib.resolve(rate, layers()).value), 'Automatic');
  assert.equal(lib.rangeError(rate, '48'), '');
  assert.equal(lib.shown(rate, effective('48').value), '48 fps');
  assert.equal(lib.shown(rate, effective('0').value), 'Automatic');
  assert.equal(effective('').owner, 'app');
  assert.equal(effective('').value, 20);
});

test('the deciding layer is the first that sets a value: game on device, game, device, then the host', () => {
  const bitrate = lib.cascadeSetting('max_bitrate');
  const owner = values => lib.resolve(bitrate, layers(values)).owner;
  assert.equal(owner({ pair: { max_bitrate: 80000 }, app: { max_bitrate: 60000 }, device: { max_bitrate: 40000 } }), 'pair');
  assert.equal(owner({ app: { max_bitrate: 60000 }, device: { max_bitrate: 40000 } }), 'app');
  assert.equal(owner({ device: { max_bitrate: 40000 } }), 'device');
  assert.equal(owner({}), 'host');
  // As the host merges: an empty or null override is not one.
  assert.equal(owner({ pair: { max_bitrate: '' }, app: { max_bitrate: null }, device: { max_bitrate: 40000 } }), 'device');
  const resolved = lib.resolve(bitrate, layers({ pair: { max_bitrate: 80000 }, device: { max_bitrate: 40000 }, host: { max_bitrate: 20000 } }));
  assert.equal(resolved.value, 80000);
  assert.deepEqual(resolved.steps.map(step => [step.layer.id, step.set, step.wins]),
    [['pair', true, true], ['app', false, false], ['device', true, false], ['host', true, false]]);
  // The host always has a value: its own, else the catalog's default.
  assert.equal(lib.resolve(bitrate, layers({})).value, bitrate.default);
  assert.equal(lib.resolve(bitrate, layers({ host: null })).unknown, true);
  assert.equal(lib.resolve(bitrate, layers({ device: { max_bitrate: 1 }, host: null })).unknown, false);
  assert.deepEqual(lib.OWNER_TAG, { pair: 'Custom for this device', app: 'App override', device: 'From Device', host: 'Inherited from Host' });
});

test('values read in words, and a control stores what the host reads', () => {
  const hdr = lib.cascadeSetting('dd_hdr_option');
  const lock = lib.cascadeSetting('phase_lock');
  const bitrate = lib.cascadeSetting('max_bitrate');
  const fec = lib.cascadeSetting('fec_percentage');
  assert.equal(lib.shown(hdr, 'force_off'), 'Always off');
  assert.equal(lib.shown(lock, true), 'On');
  assert.equal(lib.shown(lock, 'false'), 'Off');
  assert.equal(lib.shown(bitrate, 40000), '40000 Kbps');
  assert.equal(lib.shown(fec, 10), '10%');
  assert.equal(lib.shown(lib.cascadeSetting('hevc_mode'), 1), 'Off');
  assert.equal(lib.shown(lib.cascadeSetting('hevc_mode'), 2), 'Enabled');
  assert.equal(lib.shown(lib.cascadeSetting('dd_manual_resolution'), ''), 'Not set');
  assert.equal(lib.controlText(lock, false), 'off');
  assert.equal(lib.controlText(lock, undefined), '');
  assert.equal(lib.controlText(bitrate, 40000), '40000');
  assert.equal(lib.storedValue(lock, 'on'), true);
  assert.equal(lib.storedValue(lock, 'off'), false);
  assert.equal(lib.storedValue(bitrate, ' 40000 '), 40000);
  assert.equal(lib.storedValue(hdr, 'force_on'), 'force_on');
  assert.equal(lib.storedValue(hdr, ''), undefined, 'empty clears the layer');
  assert.equal(lib.rangeError(fec, '250'), 'Enter a number from 0 to 80.');
  assert.equal(lib.rangeError(fec, '-1'), 'Enter a number from 0 to 80.');
  assert.equal(lib.rangeError(fec, '15.5'), 'Enter a whole number.');
  assert.equal(lib.rangeError(fec, 'abc'), 'Enter a valid number.');
  assert.equal(lib.rangeError(fec, ''), '');
  const rate = lib.cascadeSetting('dd_manual_refresh_rate');
  assert.equal(lib.rangeError(rate, '59.9401'), 'Enter at most three decimal places.');
  assert.equal(lib.rangeError(rate, '59.94'), '');
  const resolution = lib.cascadeSetting('dd_manual_resolution');
  assert.equal(lib.rangeError(resolution, '1920*1080'), 'Enter WIDTHxHEIGHT, for example 2560x1440.');
  assert.equal(lib.rangeError(resolution, '100x100'), 'Enter a width from 320 to 7680 and a height from 200 to 4320.');
  assert.equal(lib.rangeError(resolution, '2560x1440'), '');
  assert.equal(lib.setCount(['max_bitrate', 'hevc_mode', 'av1_mode'], { max_bitrate: 1, hevc_mode: '', av1_mode: '0' }), 2);
});

test('a card names who decides, shows every layer, and offers Reset to inherited only for its own value', () => {
  const out = render(Cards, { props: {
    id: 'c',
    layers: layers({ pair: { max_bitrate: 80000 }, app: { fec_percentage: 10 }, device: { max_bitrate: 40000, dd_hdr_option: 'force_off' }, host: { fec_percentage: 20 } }),
    groups: [{ id: 'stream', title: 'Stream and codec', keys: ['max_bitrate', 'fec_percentage', 'dd_hdr_option', 'phase_lock'] }],
    onset: () => {},
  } }).body;
  assert.equal((out.match(/<article class="card[^"]*"/g) ?? []).length, 4);
  for (const tag of ['Custom for this device', 'App override', 'From Device', 'Inherited from Host']) assert.match(out, new RegExp(tag));
  assert.equal((out.match(/Reset to inherited/g) ?? []).length, 1);
  assert.equal((out.match(/class="[^"]*\bwins\b/g) ?? []).length, 4, 'one deciding layer per card');
  assert.equal((out.match(/<li[^>]*>/g) ?? []).length, 16, 'four layers on each card');
  assert.match(out, /80000 Kbps/);
  assert.match(out, /Always off/);
  // The control of this layer: empty follows the next layer, named with what it would give.
  assert.match(out, /<option value=""[^>]*>Inherit: 40000 Kbps<\/option>|placeholder="Inherit: 40000 Kbps"/);
  assert.match(out, /<label class="visually-hidden[^"]*" for="c-max_bitrate">Maximum bitrate for This game, this device<\/label>/);
  assert.match(out, /Stream and codec[\s\S]*?4 settings, 1 set here/);
});

test('the cards skip what a page already offers, and say so when the host cannot be read', () => {
  const props = { id: 'c', layers: layers({ host: null }), onset: () => {} };
  const all = render(Cards, { props }).body;
  assert.equal((all.match(/<article class="card/g) ?? []).length, lib.CASCADE_KEYS.length);
  assert.match(all, /Reading…/);
  const skipped = render(Cards, { props: { ...props, skip: ['frame_limiter_fps_limit'] } }).body;
  assert.equal((skipped.match(/<article class="card/g) ?? []).length, lib.CASCADE_KEYS.length - 1);
  const failed = render(Cards, { props: { ...props, hostError: 'timeout' } }).body;
  assert.match(failed, /The host’s settings could not be read/);
  assert.match(failed, /Overrides can still be set\./);
  assert.doesNotMatch(failed, /Reading…/);
});

test('each page writes only its own layer, through its own save', () => {
  const game = source('library/DeviceOverrides.svelte');
  assert.match(game, /onset=\{\(key, value\) => draft\.setDeviceSetting\(device, key, value\)\}/);
  assert.match(game, /skip=\{\[FRAME_LIMIT\]\}/);
  assert.match(game, /\{ id: 'pair', name: 'This game, this device',[^}]*\},\s*\{ id: 'app', name: 'This game',[^}]*\},\s*\{ id: 'device',[^}]*\},\s*\{ id: 'host', name: 'Host', values: host \}/);
  // What the cards show is no longer listed as "also kept".
  assert.match(game, /!CASCADE_KEYS\.includes\(key\)/);
  const device = source('devices/DeviceEditor.svelte');
  assert.match(device, /\{ id: 'device', name: draft\.name\.trim\(\) \|\| 'This device', values: draft\.other_overrides \},\s*\{ id: 'host', name: 'Host', values: hostConfig \}/);
  assert.match(device, /if \(value === undefined\) delete draft\.other_overrides\[key\];\s*else draft\.other_overrides\[key\] = value;/);
  // No write of their own: the cards call back and nothing else.
  const cards = source('library/OverrideCascadeCards.svelte');
  assert.doesNotMatch(cards, /api\.|fetch\(/);
  // Out-of-range typed text survives blur and disables Save in both DeviceEditor and AppEditor.
  assert.match(cards, /invalid = \$bindable\(false\)/);
  assert.match(cards, /if \(text !== undefined && !rangeError\(setting, text\)\) delete typing\[setting\.key\];/);
  assert.match(device, /bind:invalid=\{cascadeInvalid\}/);
  assert.match(device, /couchInvalid \|\| cascadeInvalid/);
  assert.match(game, /draft\.setCascadeInvalid\(device, bad\)/);
  // DeviceEditor owns play_audio_on_pc in its Sound section and skips it in the cascade cards.
  assert.match(device, /DEVICE_CASCADE_SKIP = \['play_audio_on_pc'\]/);
  assert.match(device, /skip=\{DEVICE_CASCADE_SKIP\}/);
});

test('DeviceEditor does not duplicate play_audio_on_pc and DeviceOverrides surfaces app play-audio-on-pc', () => {
  const deviceHtml = render(DeviceEditor, {
    props: {
      client: { uuid: 'u', name: 'TV', perm: 0x071f1f00, enabled: true, connected: false, config_overrides: { play_audio_on_pc: true } },
      sleepUnavailable: null,
    },
  }).body;
  // Rendered once in Sound, never duplicated as a cascade card in Stream settings.
  assert.equal((deviceHtml.match(/Keep PC audio playing/g) ?? []).length, 1);
  assert.doesNotMatch(deviceHtml, /id="[^"]*-cascade-play_audio_on_pc"/);

  // App-level top-level keys (play-audio-on-pc, rtx-hdr, phase-lock) appear under "This game"
  // in Per-device overrides cascade preview.
  const draft = new AppDraft({
    name: 'Game',
    cmd: 'game.exe',
    'working-dir': '',
    'prep-cmd': [],
    uuid: 'a',
    'play-audio-on-pc': true,
    'rtx-hdr': true,
    'phase-lock': true,
    'device-overrides': { tv: {} },
  });
  const overridesHtml = render(DeviceOverrides, { props: { draft } }).body;
  assert.match(overridesHtml, /Keep PC audio playing[\s\S]*?App override[\s\S]*?This game[\s\S]*?On/);
  assert.match(overridesHtml, /RTX HDR[\s\S]*?App override[\s\S]*?This game[\s\S]*?On/);
  assert.match(overridesHtml, /Display phase lock[\s\S]*?App override[\s\S]*?This game[\s\S]*?On/);
});

test('the game page opens with a cover-lit header: launcher, name, state, stream profile and quick actions', () => {
  const facts = studio.studioFacts({ name: 'Portal 2', 'device-overrides': { tv: {}, deck: {} }, 'capture-window': 'window', 'not-installed': true });
  assert.deepEqual(facts.map(fact => fact.text), ['Not installed', 'Streams its window', '2 device profiles']);
  assert.equal(facts[0].tone, 'warn');
  assert.deepEqual(studio.studioFacts({ name: 'Desktop' }).map(fact => fact.text), ['Host stream settings']);
  assert.deepEqual(studio.studioFacts({ name: 'A', 'device-overrides': { tv: {} } }).map(fact => fact.text), ['1 device profile']);
  const out = render(Header, { props: { name: 'Portal 2', uuid: 'steam-620', launcher: 'Steam', status: 'running', facts } }).body;
  assert.match(out, /<h1[^>]*>Portal 2<\/h1>/);
  assert.match(out, /Steam/);
  assert.match(out, /Running/);
  assert.match(out, /<ul class="facts[^"]*" aria-label="Stream profile">/);
  // One thumbnail for the router to morph, with no second cover behind the controls.
  assert.equal((out.match(/data-cover="steam-620"/g) ?? []).length, 1);
  assert.doesNotMatch(out, /class="wash/);
  assert.match(render(Header, { props: { name: 'Notepad' } }).body, /Your own app/);
  const page = source('library/AppEditor.svelte');
  assert.match(page, /\{#if isNew\}\s*<PageHeader title="New app"/);
  assert.match(page, /<GameStudioHeader[\s\S]*?facts=\{studioFacts\(draft\.saved\)\}/);
  assert.match(page, /<Button icon="image" onclick=\{editCover\}>Edit cover<\/Button>/);
  assert.match(page, /<Panel id="cover" title="Cover">/);
  assert.doesNotMatch(source('library/GameStudioHeader.svelte'), /backdrop-filter/);
});
