import assert from 'node:assert/strict';
import { test } from 'node:test';
import { readFileSync } from 'node:fs';
import { createTestServer } from './test-server.mjs';

globalThis.location = new URL('http://localhost/');
globalThis.window = new EventTarget();
const server = await createTestServer();
const { playTogether, pollsView, nucleusRelease, folderTitle, megabytes, COOP_LIMITS, AWAY_FROM_PC } = await server.ssrLoadModule('/src/lib/coop-view.ts');
const { render } = await server.ssrLoadModule('svelte/server');
const PlayTogether = (await server.ssrLoadModule('/src/components/library/PlayTogether.svelte')).default;
const { AppDraft } = await server.ssrLoadModule('/src/components/library/draft.svelte.ts');
const home = await server.ssrLoadModule('/src/lib/coop-view.ts');
const CoopCard = (await server.ssrLoadModule('/src/components/overview/CoopCard.svelte')).default;
const DeviceEditor = (await server.ssrLoadModule('/src/components/devices/DeviceEditor.svelte')).default;
const { api, PERM } = await server.ssrLoadModule('/src/lib/api.ts');
const { cardActions } = await server.ssrLoadModule('/src/components/overview/card-actions.ts');
const { dialog } = await server.ssrLoadModule('/src/lib/feedback.svelte.ts');
const access = await server.ssrLoadModule('/src/components/devices/access.ts');
const { ACCESS_PERM } = access;

const PAGE = 'https://github.com/SplitScreen-Me/splitscreenme-nucleus/releases/tag/v2.4.2';
/** `GET /api/coop` as the host answers it: Nucleus Co-op available, set up, Portal 2 ready. */
const status = (overrides = {}, game = {}) => ({
  mode: { setting: 'coop_helper', mode: 'nucleus', label: 'Background streaming (Nucleus Co-op)', reason: 'Nucleus Co-op runs background streams' },
  install: {
    state: 'installed',
    path: 'C:\\ProgramData\\Butterpollo\\nucleus\\2.4.2',
    chosen: '',
    version: '2.4.2',
    problem: null,
    error: null,
    release: { version: '2.4.2', page: PAGE },
  },
  available: true,
  reason: null,
  games: [
    { app: 'portal', name: 'Portal 2', status: 'ready', reason: null, handler: 'Portal 2', players: 2, entry: 'Portal 2 (Co-op)', ...game },
    { app: 'other', name: 'Other', status: 'no_handler', reason: 'No Nucleus Co-op handler for other.exe: add one in Nucleus Co-op\'s handler hub', handler: null, players: null, entry: 'Other (Co-op)' },
  ],
  catalog_error: null,
  sessions: [],
  ...overrides,
});
const install = (fields) => ({ ...status().install, path: null, version: null, ...fields });
const fixtures = {
  hidden: status({}, { app: 'elsewhere' }),
  unavailable: status({ available: false, reason: 'Nucleus Co-op sessions need the host to run as the Rubylight Windows service, which starts Nucleus Co-op as the signed-in user' }),
  setup: status({ install: install({ state: 'missing' }) }, { status: 'unknown', handler: null, players: null }),
  failed: status(
    {
      install: install({
        state: 'failed',
        chosen: 'D:\\Nucleus',
        problem: 'version',
        error: 'The NucleusCoop.exe in D:\\Nucleus isn\'t Nucleus Co-op 2.4.2\'s: download 2.4.2 from its release page and choose its folder',
      }),
    },
    { status: 'unknown' },
  ),
  broken: status({ catalog_error: 'finding the signed-in user\'s AppData folder failed' }, { status: 'unknown' }),
  checking: status({}, { status: 'unknown', handler: null, players: null }),
  handler: status({}, { status: 'no_handler', handler: null, players: null }),
  added: status({}, { status: 'not_added', handler: null, players: null }),
  ready: status(),
  launcher: status({ install: install({ state: 'missing' }) }, { name: 'Counter-Strike 2', status: 'launcher', handler: null, players: null }),
  antiCheat: status({}, {
    status: 'anti_cheat',
    reason: 'Shooter.exe uses Easy Anti-Cheat, and Rubylight never hooks a game with anti-cheat',
    handler: null,
    players: null,
  }),
  taken: status({}, {
    status: 'taken',
    reason: 'Another app already lists as "Portal 2 (Co-op)", so the library can\'t show this one: rename one of them',
    handler: null,
    players: null,
  }),
};
const expected = {
  hidden: 'hidden',
  unavailable: 'unavailable',
  setup: 'setup',
  failed: 'failed',
  broken: 'broken',
  checking: 'checking',
  handler: 'handler',
  added: 'handler',
  ready: 'ready',
  launcher: 'launcher',
  antiCheat: 'anti_cheat',
  taken: 'taken',
};
const html = (value, app = 'portal') => render(PlayTogether, { props: { uuid: app, draft: new AppDraft({ name: 'Portal 2', uuid: app }), initial: value } }).body;

test('each /api/coop fixture is one state of the Play together panel', () => {
  for (const [name, fixture] of Object.entries(fixtures)) assert.equal(playTogether(fixture, 'portal').kind, expected[name], name);
});

test('not set up: a link to the release’s page and its folder to choose, nothing downloaded', () => {
  const view = playTogether(fixtures.setup, 'portal');
  assert.equal(view.text, 'Play this game together, or play it while someone uses this PC.');
  const out = html(fixtures.setup);
  assert.match(out, /Play together/);
  // The release page opens in a new tab; Rubylight downloads nothing itself.
  assert.ok(out.includes(`href="${PAGE}" target="_blank" rel="noreferrer">Download the co-op helper 2.4.2`), out);
  assert.match(out, /Unpacked in a folder under C:\\Program Files, which only administrators can change\./);
  assert.match(out, /aria-label="Co-op helper folder"/);
  assert.match(out, /Use this folder/);
  assert.doesNotMatch(out, /Set up co-op|progressbar|\u00a0MB/);
  // A host that doesn't name the page links the same release.
  assert.deepEqual(nucleusRelease({ install: { state: 'missing' } }), { version: '2.4.2', page: PAGE });
  assert.equal(megabytes(97_396_862), '97\u00a0MB');
});

test('a folder chosen earlier fills the field', () => {
  const out = html(status({ install: install({ state: 'missing', chosen: 'D:\\Tools\\Nucleus' }) }, { status: 'unknown' }));
  assert.match(out, /value="D:\\Tools\\Nucleus"/);
});

test('the folder Nucleus Co-op already runs from offers Forget, not a second Use; another offers Use', async () => {
  const NucleusFolder = (await server.ssrLoadModule('/src/components/library/NucleusFolder.svelte')).default;
  const folder = (fields) => render(NucleusFolder, { props: { status: status({ install: install(fields) }), onchosen: () => {} } }).body;
  const inUse = folder({ state: 'configured', path: 'C:\\Program Files\\Nucleus Co-op', chosen: 'C:\\Program Files\\Nucleus Co-op', version: '2.4.2' });
  assert.match(inUse, /Forget this folder/);
  assert.doesNotMatch(inUse, /Use this folder/);
  assert.doesNotMatch(inUse, /class="button primary/);
  // Forget is the field's own button then, not a second row indented under it.
  assert.doesNotMatch(inUse, /class="forget/);
  // A kept folder that can't run: Use checks it (or another) again, and Forget sits under it, flush right.
  const broken = folder({ state: 'failed', chosen: 'D:\\Nucleus', problem: 'version', error: 'why' });
  assert.match(broken, /class="button primary[^"]*"[^>]*>(?:<!--[^>]*-->|\s)*Use this folder/);
  assert.match(broken, /class="forget[^"]*"[\s\S]*Forget this folder/);
  // Nothing kept: nothing to forget.
  assert.doesNotMatch(folder({ state: 'missing', chosen: '' }), /Forget this folder/);
});

test('a folder Nucleus Co-op can’t run from is loud, says why, and another can be chosen', () => {
  const view = playTogether(fixtures.failed, 'portal');
  assert.equal(view.title, 'The folder chosen holds another version of the co-op helper');
  assert.match(view.error, /isn't the co-op helper 2\.4\.2's: download 2\.4\.2 from its release page and choose its folder\.$/);
  const out = html(fixtures.failed);
  assert.match(out, /The folder chosen holds another version of the co-op helper/);
  assert.match(out, /role="alert"/);
  assert.match(out, /value="D:\\Nucleus"/);
  assert.match(out, /Use this folder/);
  // Each reason has its title; one the host couldn't check still shows.
  assert.equal(folderTitle('missing'), 'The co-op helper isn’t in the folder chosen');
  assert.equal(folderTitle('untrusted'), 'Rubylight won’t run the co-op helper from the folder chosen');
  assert.equal(folderTitle(null), 'The co-op helper can’t run');
  const unchecked = playTogether(status({ install: install({ state: 'failed', error: null }) }), 'portal');
  assert.equal(unchecked.error, 'The co-op helper’s folder could not be checked.');
  // A folder chosen and kept can be forgotten from the same card.
  assert.match(out, /Forget this folder/);
  assert.doesNotMatch(html(fixtures.setup), /Forget this folder/);
});

test('files Windows still marks as downloaded say to unblock the zip', () => {
  const blocked = status({
    install: install({
      state: 'failed',
      chosen: 'C:\\Program Files\\Nucleus Co-op',
      problem: 'blocked',
      error: 'C:\\Program Files\\Nucleus Co-op\\NucleusCoop.exe is marked as downloaded from the internet. Unblock the zip before extracting',
    }),
  }, { status: 'unknown' });
  const view = playTogether(blocked, 'portal');
  assert.equal(view.kind, 'failed');
  assert.equal(view.title, 'Windows still blocks the folder chosen');
  const out = html(blocked);
  assert.match(out, /Windows still blocks the folder chosen/);
  assert.match(out, /Unblock the zip before extracting\./);
});

test('a kept folder that isn’t 2.4.2 runs the earlier copy, says why, and keeps games where they were added', () => {
  const notice = 'The NucleusCoop.exe in D:\\Old isn\'t Nucleus Co-op 2.4.2\'s: download 2.4.2 from its release page and choose its folder. Until then Rubylight runs the Nucleus Co-op 2.4.2 an earlier Rubylight installed, in C:\\Nucleus';
  const fallback = status({ install: { ...status().install, state: 'configured', path: 'C:\\Nucleus', chosen: 'D:\\Old', notice } });
  assert.equal(playTogether(fallback, 'portal').kind, 'ready');
  const out = html(fallback);
  assert.match(out, /Rubylight runs the earlier copy/);
  assert.match(out, /an earlier Rubylight installed, in C:\\Nucleus\./);
  assert.match(out, /Games added in the earlier copy stay in it; this folder starts without them\./);
  assert.match(out, /value="D:\\Old"/);
  assert.match(out, /Forget this folder/);
  // Without a notice the ready card has no folder picker and no note.
  const ready = html(fixtures.ready);
  assert.doesNotMatch(ready, /earlier copy|Use this folder|Forget this folder/);
  // A folder that isn't kept never shows the note.
  assert.doesNotMatch(html(fixtures.setup), /earlier copy/);
});

test('a change refused while a session runs, or a # in the path, shows the host’s reason under its own title', () => {
  assert.equal(home.refusalTitle(409, false), 'The co-op helper is in use');
  assert.equal(home.refusalTitle(409, true), 'The co-op helper is in use');
  assert.equal(home.refusalTitle(400, false), 'This folder can’t run the co-op helper');
  assert.equal(home.refusalTitle(400, true), 'The folder wasn’t forgotten');
  assert.equal(home.earlierCopyRuns({ state: 'installed' }), true);
  assert.equal(home.earlierCopyRuns({ state: 'configured', notice: null }), false);
});

test('forgetting the folder posts an empty path, and a 409 carries the host’s reason', async () => {
  const sent = [];
  const realFetch = globalThis.fetch;
  globalThis.fetch = async (url, init) => {
    if (String(url).endsWith('/api/csrf-token')) return new Response('{"csrf_token":"t"}', { status: 200 });
    sent.push([String(url), init?.body]);
    return new Response(JSON.stringify({ error: 'A co-op session is running: end it before changing Nucleus Co-op’s folder' }), {
      status: 409,
      headers: { 'Content-Type': 'application/json' },
    });
  };
  try {
    await assert.rejects(api.coop.folder(''), (error) => error.status === 409 && /co-op session is running/.test(error.message));
  } finally {
    globalThis.fetch = realFetch;
  }
  assert.deepEqual(JSON.parse(sent[0][1]), { path: '' });
});

test('choosing a folder posts it, and a refusal carries the host’s reason', async () => {
  const sent = [];
  const realFetch = globalThis.fetch;
  globalThis.fetch = async (url, init) => {
    // The console fetches its CSRF token first.
    if (String(url).endsWith('/api/csrf-token')) return new Response('{"csrf_token":"t"}', { status: 200 });
    sent.push([String(url), init?.method, init?.body]);
    return new Response(JSON.stringify({ error: 'D:\\Downloads holds no NucleusCoop.exe: choose the folder you unpacked Nucleus Co-op 2.4.2 into' }), {
      status: 400,
      headers: { 'Content-Type': 'application/json' },
    });
  };
  try {
    await assert.rejects(api.coop.folder('D:\\Downloads'), /holds no co-op helper program/);
  } finally {
    globalThis.fetch = realFetch;
  }
  assert.equal(sent.length, 1);
  assert.match(sent[0][0], /\/api\/coop\/folder$/);
  assert.equal(sent[0][1], 'POST');
  assert.deepEqual(JSON.parse(sent[0][2]), { path: 'D:\\Downloads' });
});

test('no handler: what is missing, the button that opens Nucleus Co-op on the PC, and the steps from a phone', () => {
  const view = playTogether(fixtures.handler, 'portal');
  assert.equal(view.text, 'Portal 2 streams in the background without a handler. To play it together, the co-op helper needs one.');
  assert.match(view.steps, /search its handler hub for Portal 2/);
  const out = html(fixtures.handler);
  assert.match(out, /Open the co-op helper on this PC/);
  assert.match(out, /Using this console away from the PC\?/);
  assert.ok(out.includes(AWAY_FROM_PC));
  const added = playTogether(fixtures.added, 'portal');
  assert.equal(added.text, 'The co-op helper has a handler for Portal 2, but the game isn’t added yet.');
  assert.match(added.steps, /add Portal 2 once/);
});

test('the window the console opened can be closed from the panel, and Open waits for it', () => {
  // Closed (or an older host): Open only.
  assert.doesNotMatch(html(fixtures.handler), /Close the co-op helper/);
  assert.doesNotMatch(html(fixtures.ready), /Close the co-op helper/);
  const open = html({ ...fixtures.handler, opened: true });
  assert.match(open, /Close the co-op helper/);
  // A second Open would be refused while it runs.
  assert.match(open, /<button[^>]*disabled[^>]*>(<!--[^>]*-->|\s|<[^>]+>)*Open the co-op helper on this PC/);
  // Once the handler is in, the window may still be open: say so, and offer Close there too.
  const ready = html({ ...fixtures.ready, opened: true });
  assert.match(ready, /Close the co-op helper/);
  assert.ok(ready.includes(home.OPEN_ON_PC));
});

test('ready: the players, how to start it, the library switch on by default, and the limits', () => {
  const view = playTogether(fixtures.ready, 'portal');
  assert.equal(view.players, 'Up to 2 players.');
  assert.equal(view.entry, 'Portal 2 (Co-op)');
  assert.match(view.start, /Start “Portal 2 \(Co-op\)” from Nightjar or Moonlight/);
  assert.equal(playTogether(status({}, { players: 1 }), 'portal').players, 'Up to 1 player.');
  const out = html(fixtures.ready);
  assert.match(out, /Show “Portal 2 \(Co-op\)” in the library/);
  assert.match(out, /role="switch"[^>]*checked/);
  assert.ok(out.includes(COOP_LIMITS));
  // Turned off, the app saves coop-entry false; back on, the key goes again.
  const draft = new AppDraft({ name: 'Portal 2', uuid: 'portal' });
  assert.equal(draft.flag('coop-entry'), true);
  draft.setFlag('coop-entry', false);
  assert.equal(draft.record()['coop-entry'], false);
  draft.setFlag('coop-entry', true);
  assert.equal('coop-entry' in draft.record(), false);
  // The switch reads a stored value as the host lists the entry (nucleus::entry_shown's test has the same table).
  for (const hidden of [false, 'false', '0', 'off', 'TRUE']) {
    assert.equal(new AppDraft({ name: 'Portal 2', 'coop-entry': hidden }).flag('coop-entry'), false, String(hidden));
  }
  for (const shown of [true, 'true', '1', 'yes', 0, null]) {
    assert.equal(new AppDraft({ name: 'Portal 2', 'coop-entry': shown }).flag('coop-entry'), true, String(shown));
  }
});

test('a second app of the same name is not shown as ready: the library lists only the first one’s entry', () => {
  const view = playTogether(fixtures.taken, 'portal');
  assert.equal(view.reason, 'Another app already lists as "Portal 2 (Co-op)", so the library can\'t show this one: rename one of them.');
  const out = html(fixtures.taken);
  assert.match(out, /Co-op isn’t in the library/);
  assert.doesNotMatch(out, /Up to 2 players|Show “Portal 2 \(Co-op\)” in the library/);
});

test('a game with anti-cheat says so in the host’s words, with nothing to open or download', () => {
  const view = playTogether(fixtures.antiCheat, 'portal');
  assert.equal(view.reason, 'Shooter.exe uses Easy Anti-Cheat, and Rubylight never hooks a game with anti-cheat.');
  const out = html(fixtures.antiCheat);
  assert.match(out, /No co-op or background streams for this game/);
  assert.match(out, /Easy Anti-Cheat/);
  assert.doesNotMatch(out, /Set up co-op|Open the co-op helper|in the library/);
  // An older reason-less answer still says why.
  assert.match(playTogether(status({}, { status: 'anti_cheat' }), 'portal').reason, /never hooks a game with anti-cheat\.$/);
});

test('a game Rubylight never starts says why in the host’s words', () => {
  // A program in the Windows folder showed as streaming in the background, then was refused.
  const refused = status({}, {
    status: 'refused',
    reason: 'C:\\Windows\\notepad.exe is part of Windows, not a game',
    handler: null,
    players: null,
  });
  assert.equal(playTogether(refused, 'portal').reason, 'C:\\Windows\\notepad.exe is part of Windows, not a game.');
  const out = html(refused);
  assert.match(out, /No co-op or background streams for this game/);
  assert.doesNotMatch(out, /streams in the background without a handler/);
});

test('the panel says how a background stream runs: as the signed-in user, or as administrator', () => {
  const user = 'A background stream runs it without administrator rights.';
  const admin = 'A background stream runs it as administrator.';
  // Rubylight's own handler, without a hub handler or with the game not added yet.
  for (const fixture of [fixtures.handler, fixtures.added]) {
    const name = fixture.games[0].status;
    const runsUser = { ...fixture, games: [{ ...fixture.games[0], runs: 'user' }] };
    assert.equal(playTogether(runsUser, 'portal').runs, user, name);
    assert.ok(html(runsUser).includes(user), name);
    const runsAdmin = { ...fixture, games: [{ ...fixture.games[0], runs: 'elevated' }] };
    assert.equal(playTogether(runsAdmin, 'portal').runs, admin, name);
    assert.ok(html(runsAdmin).includes(admin), name);
    assert.doesNotMatch(html(runsAdmin), /without administrator rights/, name);
    // An older host doesn't say: no line rather than a guess.
    assert.equal(playTogether(fixture, 'portal').runs, null, name);
    assert.doesNotMatch(html(fixture), /A background stream runs it/, name);
  }
  // A hub handler always runs elevated, whatever the host's runs says.
  assert.equal(playTogether(fixtures.ready, 'portal').runs, admin);
  assert.ok(html(fixtures.ready).includes(admin));
  assert.equal(playTogether(status({}, { runs: null }), 'portal').runs, admin);
});

test('a game that needs administrator rights on an account Windows doesn’t elevate is refused before launch', () => {
  // The host's own refusal (elevation::choose) under Windows' Administrator protection, as a launch would
  // answer it: shown as it is.
  const refused = status({}, {
    status: 'refused',
    reason: 'The game needs administrator rights (its manifest asks for them), so Nucleus Co-op runs elevated, and Windows\' Administrator protection keeps them from Rubylight, so Nucleus Co-op can\'t run this game on this PC; games Rubylight adds itself still stream if they need no administrator rights',
    handler: null,
    players: null,
    runs: null,
  });
  const view = playTogether(refused, 'portal');
  assert.equal(view.kind, 'anti_cheat');
  assert.match(view.reason, /keeps them from Rubylight, so the co-op helper can't run this game on this PC; games Rubylight adds itself still stream if they need no administrator rights\.$/);
  const out = html(refused);
  assert.match(out, /No co-op or background streams for this game/);
  assert.match(out, /Administrator protection/);
  assert.doesNotMatch(out, /A background stream runs it|Open the co-op helper/);
});

test('on an account Windows doesn’t elevate, a hub handler’s game says so before launch, and what to do', () => {
  const words = 'Nucleus Co-op needs administrator rights for a hub handler, and Windows doesn\'t give this account any: sign in to Windows on this PC as an administrator';
  const refused = status({ elevates: false }, { reason: words });
  const view = playTogether(refused, 'portal');
  assert.equal(view.kind, 'ready');
  // One plain sentence with what to do, not the host's words.
  assert.equal(
    view.refusal,
    'Portal 2’s handler needs administrator rights, and Windows doesn’t give this account any: sign in to Windows on this PC as an administrator.',
  );
  assert.equal(view.runs, null);
  const out = html(refused);
  assert.match(out, /No co-op or background streams on this account/);
  assert.match(out, /sign in to Windows on this PC as an administrator\./);
  assert.doesNotMatch(out, /hub handler|Administrator protection/);
  // An administrator under Windows' Administrator protection: signing in as one doesn't help, and Rubylight
  // never asks for a Windows security feature to be turned off. What still runs is named.
  const shielded = status(
    { elevates: false, admin_protection: true },
    { reason: 'Nucleus Co-op needs administrator rights for a hub handler, and Windows\' Administrator protection keeps them from Rubylight' },
  );
  assert.equal(
    playTogether(shielded, 'portal').refusal,
    'Portal 2’s handler needs administrator rights, and Windows’ Administrator protection keeps them from Rubylight, so the co-op helper can’t run this game on this PC; games Rubylight adds itself still stream if they need no administrator rights.',
  );
  assert.doesNotMatch(html(shielded), /sign in|turn it off|restart/i);
  assert.doesNotMatch(out, /Start “Portal 2 \(Co-op\)” from Nightjar|A background stream runs it as administrator/);
  // An account that elevates, one the host can't tell, or an older host: nothing new.
  for (const elevates of [true, null, undefined]) {
    const fixture = status({ elevates }, { reason: elevates === true ? null : words });
    const ready = playTogether(fixture, 'portal');
    assert.equal(ready.refusal, null, String(elevates));
    assert.equal(ready.runs, 'A background stream runs it as administrator.', String(elevates));
    assert.doesNotMatch(html(fixture), /on this account/, String(elevates));
  }
  // A game that runs as the user stays as it is.
  const user = status({ elevates: false }, { status: 'no_handler', handler: null, players: null, runs: 'user' });
  const own = playTogether(user, 'portal');
  assert.equal(own.kind, 'handler');
  assert.equal(own.runs, 'A background stream runs it without administrator rights.');
  assert.doesNotMatch(html(user), /on this account|Administrator protection/);
});

test('on an account Windows doesn’t elevate, Open Nucleus Co-op says why before it is pressed and stays off', () => {
  const words = 'Nucleus Co-op needs administrator rights, and Windows doesn\'t give this account any: sign in to Windows on this PC as an administrator';
  const openButton = /<button[^>]*disabled[^>]*>(<!--[^>]*-->|\s|<[^>]+>)*Open the co-op helper on this PC/;
  for (const fixture of [fixtures.handler, fixtures.added]) {
    const name = fixture.games[0].status;
    const refused = { ...fixture, elevates: false, open_refusal: words };
    assert.equal(
      playTogether(refused, 'portal').openRefusal,
      'The co-op helper needs administrator rights, and Windows doesn’t give this account any: sign in to Windows on this PC as an administrator.',
      name,
    );
    const out = html(refused);
    assert.match(out, /The co-op helper can’t open on this account/, name);
    assert.doesNotMatch(out, /Administrator protection/, name);
    // The host's words under Windows' Administrator protection: what still runs, never to turn it off.
    const shielded = { ...refused, admin_protection: true };
    assert.equal(
      playTogether(shielded, 'portal').openRefusal,
      'The co-op helper needs administrator rights, and Windows’ Administrator protection keeps them from Rubylight, so the co-op helper can’t open on this PC; games Rubylight adds itself still stream if they need no administrator rights.',
      name,
    );
    assert.doesNotMatch(html(shielded), /sign in|turn it off|restart/i, name);
    assert.match(html(shielded), openButton, name);
    assert.match(out, openButton, name);
    // An account that elevates, one the host can't tell, or an older host: nothing new.
    for (const [elevates, open_refusal] of [[true, null], [null, null], [undefined, undefined], [true, words]]) {
      const fixtureNow = { ...fixture, elevates, open_refusal };
      assert.equal(playTogether(fixtureNow, 'portal').openRefusal, null, `${name} ${elevates}`);
      const now = html(fixtureNow);
      assert.doesNotMatch(now, /can’t open on this account/, `${name} ${elevates}`);
      assert.doesNotMatch(now, openButton, `${name} ${elevates}`);
    }
  }
});

test('a game a launcher starts says how to make co-op possible, with nothing to download or open', () => {
  const view = playTogether(fixtures.launcher, 'portal');
  assert.equal(view.text, 'Co-op finds a game by its .exe, and Counter-Strike 2 starts through a launcher. To play it together, set the command above to the game’s .exe.');
  const out = html(fixtures.launcher);
  assert.doesNotMatch(out, /Set up co-op|Open the co-op helper/);
});

test('a PC that can’t run co-op says why and offers no download', () => {
  const out = html(fixtures.unavailable);
  assert.match(out, /Co-op can’t run on this PC/);
  assert.match(out, /Rubylight Windows service/);
  assert.doesNotMatch(out, /Set up co-op/);
  // The host's reason is a clause; the panel ends it as a sentence, once.
  assert.match(playTogether(fixtures.unavailable, 'portal').reason, /signed-in user\.$/);
  assert.equal(playTogether(status({ available: false, reason: 'No service.' }), 'portal').reason, 'No service.');
});

test('an app without an .exe, or an older host, shows no panel', () => {
  assert.equal(html(fixtures.hidden).trim().replace(/<!--[^>]*-->/g, ''), '');
  assert.equal(playTogether(status({ games: undefined }), 'portal').kind, 'hidden');
  assert.equal(playTogether(status({}, { status: 'no_executable' }), 'portal').kind, 'hidden');
});

test('the panel polls only while something changes on its own', () => {
  const polling = Object.entries(fixtures).filter(([, fixture]) => pollsView(playTogether(fixture, 'portal'))).map(([name]) => name);
  assert.deepEqual(polling, ['checking', 'handler', 'added']);
});

test('no panel text says Experimental or names a child session', () => {
  for (const fixture of Object.values(fixtures)) {
    const out = html(fixture);
    assert.doesNotMatch(out, /Experimental|untested|child session/i);
  }
});

// ---------- Home: the live co-op card ----------


const PLAY = ACCESS_PERM.play;
const coopSession = (players, overrides = {}) => ({
  id: 7,
  kind: 'coop',
  app_id: 242170942,
  title: 'Portal 2',
  game: 'guid',
  phase: 'running',
  end: null,
  players,
  ...overrides,
});
const seat = (slot, device, name, away = false, rejoin_in = null) => ({ slot, device, name, away, rejoin_in });
const device = (uuid, name, perm = PLAY, extra = {}) => ({ uuid, name, perm, enabled: true, connected: false, ...extra });
const running = coopSession([seat(0, 'fold', 'Fold7'), seat(1, 'tv', 'Living room TV', true, 105), seat(2, null, null), seat(3, null, null)]);
const paired = [
  device('fold', 'Fold7'),
  device('tv', 'Living room TV'),
  device('retroid', 'Retroid'),
  device('laptop', 'Laptop', ACCESS_PERM.view),
  device('deck', 'Steam Deck', PLAY, { coop_join: false }),
  device('old', 'Old phone', PLAY, { enabled: false }),
];
const card = (session = running, clients = paired, extra = {}) =>
  render(CoopCard, { props: { session, clients, at: Date.now(), ...extra } }).body;

test('Home shows a card per running co-op game and background stream, never for an ended one', () => {
  const sessions = [running, coopSession([], { id: 8, kind: 'background' }), coopSession([], { id: 9, phase: 'ended' })];
  assert.deepEqual(home.homeSessions(status({ sessions })).map((session) => session.id), [7, 8]);
  // Only co-op games invite players.
  assert.deepEqual(home.liveCoop(status({ sessions })).map((session) => session.id), [7]);
  assert.deepEqual(home.homeSessions(null), []);
  assert.deepEqual(home.liveCoop(null), []);
});

test('a background stream’s card offers End only: no Remove, no invites', async () => {
  const background = coopSession([seat(0, 'fold', 'Fold7')], { id: 8, kind: 'background' });
  const out = card(background);
  assert.match(out, /Background stream · Fold7/);
  assert.match(out, /End stream/);
  assert.doesNotMatch(out, />Remove</);
  assert.doesNotMatch(out, /Invite a player|End co-op/);
  assert.deepEqual(home.endConfirmation(background), {
    title: 'End the background stream of Portal 2?',
    message: 'Ends Fold7’s stream and closes Portal 2 on this PC.',
    confirm: 'End stream',
    danger: true,
  });
});

test('Home says why the last session ended, while the host still lists it', () => {
  const ended = (id, end, extra = {}) => coopSession([seat(0, null, null)], { id, phase: 'ended', end, ...extra });
  const crashed = ended(9, { reason: 'crashed', detail: 'portal2.exe exited' });
  const sessions = [ended(4, { reason: 'empty', detail: null }), crashed, running];
  assert.equal(home.lastEnded(status({ sessions })).id, 9);
  assert.equal(home.lastEnded(status({ sessions: [running] })), null);
  assert.equal(home.lastEnded(null), null);
  assert.equal(home.endedTitle(crashed), 'Co-op in Portal 2 ended');
  assert.equal(home.endedTitle(ended(5, { reason: 'failed', detail: null }, { kind: 'background' })), 'The background stream of Portal 2 ended');
  assert.equal(home.endText(crashed.end), 'A game instance or the co-op helper exited: portal2.exe exited.');
  assert.equal(home.endText({ reason: 'empty', detail: null }), 'Every player left and none came back in time.');
  assert.equal(home.endText({ reason: 'ended', detail: null }), 'It was ended from this console or by the host.');
  assert.equal(home.endText({ reason: 'newer', detail: null }), 'It ended (newer).');
  assert.equal(home.endedTone(crashed.end), 'danger');
  assert.equal(home.endedTone({ reason: 'failed', detail: 'x' }), 'danger');
  assert.equal(home.endedTone({ reason: 'empty', detail: null }), 'info');
});

test('the card shows the game, each player with their slot, who is away and the free slots', () => {
  assert.equal(home.headcount(running), '2 of 4 players · 2 free slots');
  assert.equal(home.headcount(coopSession([seat(0, 'a', 'A')])), '1 of 1 player · no free slot');
  const out = card();
  assert.match(out, /Portal 2/);
  assert.match(out, /Co-op · 2 of 4 players · 2 free slots/);
  assert.match(out, /Player 1/);
  assert.match(out, /Fold7/);
  assert.match(out, /Playing/);
  // The badge says Away; the countdown sits beside it as text, so a phone wraps it instead of the pill.
  assert.match(out, /badge warn[^>]*>(<!--[^>]*-->|\s)*Away(<!--[^>]*-->)*<\/span>(<!--[^>]*-->)*<span class="keeps[^"]*">keeps the slot for 1:45<\/span>/);
  assert.equal(out.match(/Free slot/g)?.length, 2);
  assert.equal(out.match(/>Remove</g)?.length, 2, 'only seated players, away ones too');
  assert.match(out, /End co-op/);
});

test('the away time counts down between polls and never goes below zero', () => {
  assert.equal(home.seats(running, 10)[1].away, 'Away, keeps the slot for 1:35');
  assert.equal(home.seats(running, 500)[1].away, 'Away, keeps the slot for 0:00');
  assert.equal(home.seats(coopSession([seat(0, 'a', 'A', true)]))[0].away, 'Away, keeps the slot for 2 minutes', 'an older host');
  assert.equal(home.seats(running)[0].away, null);
  assert.equal(home.seats(running)[0].keeps, null);
  assert.equal(home.seats(running, 10)[1].keeps, 'keeps the slot for 1:35');
  assert.equal(home.clock(65), '1:05');
  assert.equal(home.clock(9.2), '0:10');
});

test('the invite list leaves out seated, turned-off and watch-only devices, and says who can already join', () => {
  const list = home.invitees(running, paired);
  assert.deepEqual(
    list.map((d) => [d.name, d.canJoin]),
    [
      ['Retroid', true],
      ['Steam Deck', false],
    ],
  );
  assert.deepEqual(home.invitees(coopSession([seat(0, 'fold', 'Fold7')]), paired), [], 'a full game invites no one');
  const out = card();
  assert.match(out, /Invite a player/);
  assert.match(out, /Can join/);
  assert.match(out, /Let Steam Deck join/);
  // Watch only can't launch the co-op entry, so letting it join would change nothing.
  assert.doesNotMatch(out, /Laptop/);
  assert.doesNotMatch(out, /Let Retroid join|Let Fold7 join|Old phone/);
  assert.match(out, /Open Nightjar or Moonlight on it and pick “Portal 2 \(Co-op\)”\./);
  assert.match(out, /href="\/devices"[^>]*>.*Pair a new device/s);
  // While the devices load, or fail to, the card says so.
  assert.match(card(running, null), /Loading paired devices/);
  assert.match(card(running, null, { clientsError: 'timed out' }), /Can’t list the paired devices: timed out/);
});

test('after a Remove the removed device is not offered again: the host refuses its return', () => {
  // Living room TV was removed: its slot is free, and the host lists it as kicked.
  const removed = coopSession([seat(0, 'fold', 'Fold7'), seat(1, null, null), seat(2, null, null), seat(3, null, null)], { kicked: ['tv'] });
  assert.deepEqual(
    home.invitees(removed, paired).map((d) => [d.name, d.canJoin]),
    [
      ['Retroid', true],
      ['Steam Deck', false],
    ],
  );
  const out = card(removed);
  assert.doesNotMatch(out, /Living room TV/);
  assert.match(out, /Retroid/);
  // An older host lists no kicked devices: the list stays as before.
  const older = coopSession([seat(0, 'fold', 'Fold7'), seat(1, null, null)]);
  assert.deepEqual(home.invitees(older, paired).map((d) => d.name), ['Living room TV', 'Retroid', 'Steam Deck']);
});

test('Remove and End co-op confirm first, with the brief’s words', () => {
  const tv = home.seats(running)[1];
  assert.deepEqual(home.removeConfirmation(tv), {
    title: 'Remove Living room TV?',
    message: 'Living room TV leaves the game and can’t rejoin this session.',
    confirm: 'Remove',
    danger: true,
  });
  assert.deepEqual(home.endConfirmation(running), {
    title: 'End co-op in Portal 2?',
    message: 'Ends every player’s stream and closes Portal 2 on this PC.',
    confirm: 'End co-op',
    danger: true,
  });
});

test('Remove, End co-op and Let join post the right bodies', async () => {
  const seen = [];
  globalThis.fetch = async (path, init) => {
    // The CSRF token comes first, once.
    if (path === '/api/csrf-token') return new Response('{"csrf_token":"t"}', { status: 200 });
    seen.push({ path, method: init.method, body: JSON.parse(init.body) });
    return new Response('{}', { status: 200, headers: { 'content-type': 'application/json' } });
  };
  try {
    await api.coop.kick(7, 1);
    await api.coop.end(7);
    await api.clients.update({ uuid: 'laptop', coop_join: true });
  } finally {
    delete globalThis.fetch;
  }
  assert.deepEqual(seen, [
    { path: '/api/coop/kick', method: 'POST', body: { session: 7, slot: 1 } },
    { path: '/api/coop/end', method: 'POST', body: { session: 7 } },
    { path: '/api/clients/update', method: 'POST', body: { uuid: 'laptop', coop_join: true } },
  ]);
});

test('Home polls the co-op sessions alone, not every app’s co-op status', async () => {
  const asked = [];
  const realFetch = globalThis.fetch;
  globalThis.fetch = async (path) => {
    asked.push(path);
    return new Response(JSON.stringify({ sessions: [running] }), { status: 200, headers: { 'content-type': 'application/json' } });
  };
  let reply;
  try {
    reply = await api.coop.sessions();
  } finally {
    globalThis.fetch = realFetch;
  }
  assert.deepEqual(asked, ['/api/coop/sessions']);
  // Home's cards read the sessions-only reply as they read the full status.
  assert.deepEqual(home.homeSessions(reply).map((session) => session.id), [running.id]);
  const overview = readFileSync(new URL('./src/pages/Overview.svelte', import.meta.url), 'utf8');
  assert.match(overview, /await api\.coop\.sessions\(\);[\s\S]*?coop = /);
  assert.doesNotMatch(overview, /api\.coop\.status\(\)/);
  assert.match(overview, /poll\(refreshCoop, 3000\)/);
});

test('the card’s Remove and End post nothing when the question is cancelled, and post once confirmed', async () => {
  const posted = [];
  globalThis.fetch = async (path, init) => {
    if (path === '/api/csrf-token') return new Response('{"csrf_token":"t"}', { status: 200 });
    posted.push({ path, body: JSON.parse(init.body) });
    return new Response('{}', { status: 200, headers: { 'content-type': 'application/json' } });
  };
  const ran = [];
  const run = async (action, task) => {
    ran.push(action);
    await task();
  };
  const answer = async (pending, yes) => {
    const before = posted.length;
    // The question is up before anything is sent.
    await new Promise((resolve) => setTimeout(resolve, 0));
    assert.ok(dialog.current, 'asks first');
    assert.equal(posted.length, before);
    dialog.current.resolve(yes);
    await pending;
  };
  try {
    const actions = cardActions(() => running, run);
    const tv = home.seats(running)[1];
    await answer(actions.remove(tv), false);
    await answer(actions.end(), false);
    assert.deepEqual(posted, [], 'a cancelled question posts nothing');
    assert.deepEqual(ran, []);
    await answer(actions.remove(tv), true);
    await answer(actions.end(), true);
    // Let join asks nothing: it only allows the device.
    await actions.letJoin({ uuid: 'deck', name: 'Steam Deck', canJoin: false });
    assert.equal(dialog.current, null);
  } finally {
    delete globalThis.fetch;
  }
  assert.deepEqual(ran, ['remove:1', 'end', 'join:deck']);
  assert.deepEqual(posted, [
    { path: '/api/coop/kick', body: { session: 7, slot: 1 } },
    { path: '/api/coop/end', body: { session: 7 } },
    { path: '/api/clients/update', body: { uuid: 'deck', coop_join: true } },
  ]);
});

test('“Can join co-op games” follows Launch apps until set, as the host decides', () => {
  assert.equal(home.joinsCoop(PLAY, undefined), true);
  assert.equal(home.joinsCoop(PLAY, null), true);
  assert.equal(home.joinsCoop(PLAY, true), true);
  assert.equal(home.joinsCoop(PLAY, 'true'), true);
  assert.equal(home.joinsCoop(ACCESS_PERM.view, undefined), false);
  assert.equal(home.joinsCoop(PLAY, false), false, 'an explicit false refuses');
  // Joining launches the co-op entry: without Launch apps a stored true can't let it in.
  assert.equal(home.joinsCoop(ACCESS_PERM.view, true), false);
  assert.equal(home.joinsCoop(0, 'true'), false);
  assert.equal(home.joinsCoop(PLAY, 1), false);
  assert.equal((PLAY & PERM.LAUNCH_APPS) !== 0, true);
});

test('a device’s page shows “Can join co-op games”, on for Play games and off when turned off', () => {
  const page = (client) => render(DeviceEditor, { props: { client } }).body;
  const on = page(device('fold', 'Fold7'));
  assert.match(on, /Can join co-op games/);
  assert.match(on, /role="switch"[^>]*checked|checked[^>]*role="switch"/);
  const off = page(device('deck', 'Steam Deck', PLAY, { coop_join: false }));
  assert.match(off, /Can join co-op games/);
  assert.doesNotMatch(off.slice(off.indexOf('Can join co-op games') - 400, off.indexOf('Can join co-op games')), /checked/);
  assert.doesNotMatch(on, /Join co-op:/, 'one control, not a second checkbox');
  // Watch only can't launch the co-op entry: the switch is off and says what it needs, even if stored true.
  const watching = page(device('laptop', 'Laptop', ACCESS_PERM.view, { coop_join: true }));
  const at = watching.indexOf('Can join co-op games');
  const toggle = watching.slice(watching.lastIndexOf('<label', at), at);
  assert.match(toggle, /disabled/);
  assert.doesNotMatch(toggle, /checked/);
  assert.match(watching, /Needs Launch apps, which Play games and Everything include\./);
});

test('a preset change keeps a device turned off for co-op off while the preset still launches apps', () => {
  const { coopJoinAfterAccess } = access;
  // Turned off, then Everything or Play games: still off, as the host would read it.
  assert.equal(coopJoinAfterAccess(false, ACCESS_PERM.all), false);
  assert.equal(coopJoinAfterAccess(false, ACCESS_PERM.play), false);
  assert.equal(home.joinsCoop(ACCESS_PERM.all, coopJoinAfterAccess(false, ACCESS_PERM.all)), false);
  // Watch only can't join anyway: the preset decides again.
  assert.equal(coopJoinAfterAccess(false, ACCESS_PERM.view), null);
  // Never set or on: the preset decides.
  assert.equal(coopJoinAfterAccess(null, ACCESS_PERM.play), null);
  assert.equal(coopJoinAfterAccess(true, ACCESS_PERM.view), null);
  assert.equal(home.joinsCoop(ACCESS_PERM.play, coopJoinAfterAccess(true, ACCESS_PERM.play)), true);
});

test('the co-op switch lands back on the stored value, follows Launch apps when on and is false when off', () => {
  const { coopJoinAfterSwitch } = access;
  // Never set: off is an explicit false, back on follows Launch apps again.
  assert.equal(coopJoinAfterSwitch(false, null), false);
  assert.equal(coopJoinAfterSwitch(true, null), null);
  // Stored off: on follows Launch apps, off again keeps the stored false.
  assert.equal(coopJoinAfterSwitch(true, false), null);
  assert.equal(coopJoinAfterSwitch(false, false), false);
  // Stored on: back on keeps it, off is false.
  assert.equal(coopJoinAfterSwitch(true, true), true);
  assert.equal(coopJoinAfterSwitch(false, true), false);
});

test('the device editor’s preset and switch go through those transitions', () => {
  // The editor's handlers can't be clicked in SSR: pin that they apply the tested rules.
  const editor = readFileSync(new URL('./src/components/devices/DeviceEditor.svelte', import.meta.url), 'utf8');
  const chooseAccess = editor.slice(editor.indexOf('function chooseAccess('), editor.indexOf('const launches'));
  assert.match(chooseAccess, /draft\.coop_join = coopJoinAfterAccess\(draft\.coop_join, draft\.perm\);/);
  assert.equal(chooseAccess.match(/draft\.coop_join =/g).length, 1);
  const setJoins = editor.slice(editor.indexOf('function setJoins('));
  assert.match(setJoins, /^function setJoins\(next: boolean\) \{\s+draft\.coop_join = coopJoinAfterSwitch\(next, saved\.coop_join\);\s+\}/);
});

test('every co-op text names the permission the way the device page does', () => {
  assert.match(home.COOP_LIMITS, /“Can join co-op games”/);
  assert.doesNotMatch(home.COOP_LIMITS, /Join co-op is/);
  assert.doesNotMatch(card(), /Experimental|untested|child session/i);
});

test('helper status cannot promise background delivery with the isolated default', () => {
  for (const mode of ['workstation', null, 'nucleus']) {
    const chosen = { mode: { mode, label: '', reason: '', setting: '' } };
    const setup = html({ ...fixtures.setup, ...chosen });
    assert.match(setup, /Workstation is the default/);
    assert.match(setup, /select Co-op helper in <a [^>]*background_mode/);
    assert.doesNotMatch(setup, /play it while someone uses this PC/);
    const handler = playTogether(status(chosen, { status: 'no_handler' }), 'portal');
    assert.equal(handler.kind, 'handler');
    assert.doesNotMatch(handler.text, /streams in the background/);
    assert.equal(handler.runs, null);
    const ready = playTogether(status(chosen), 'portal');
    assert.equal(ready.kind, 'ready');
    assert.equal(ready.runs, null);
  }
});
