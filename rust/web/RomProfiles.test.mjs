import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { createTestServer } from './test-server.mjs';

globalThis.location = new URL('http://localhost/');
globalThis.window = new EventTarget();
const server = await createTestServer();
const rom = await server.ssrLoadModule('/src/lib/rom-profiles.ts');
const { schema } = await server.ssrLoadModule('/src/lib/settings-schema.ts');
const values = await server.ssrLoadModule('/src/components/settings/values.ts');
const { default: SettingControl } = await server.ssrLoadModule('/src/components/settings/SettingControl.svelte');
const { default: SettingRow } = await server.ssrLoadModule('/src/components/settings/SettingRow.svelte');
const { render } = await server.ssrLoadModule('svelte/server');

const setting = schema.settings.find((entry) => entry.key === 'library_rom_profiles');
const sample = {
  id: 'handheld-a1',
  name: 'Handheld',
  emulator: 'C:\\Emulators\\Emu\\emu.exe',
  args: '-f -g {rom}',
  rom_dir: 'D:\\ROMs\\Handheld',
  extensions: ['.nsp', '.xci'],
  recursive: true,
};

test('library_rom_profiles uses the rom-profiles control and defaults to none', () => {
  assert.ok(setting, 'library_rom_profiles is registered in schema');
  assert.equal(setting.control.kind, 'rom-profiles');
  assert.equal(setting.default, '[]');
  assert.equal(setting.group, 'ROM folders');
  assert.deepEqual(values.describeDefault(setting), { text: 'None', literal: false });
});

test('path, extension, and quote validators mirror the Rust host rules', () => {
  for (const path of ['C:\\Emulators\\emu.exe', 'D:/ROMs/Switch', '\\\\nas\\share\\roms']) {
    assert.ok(rom.validProfilePath(path), path);
  }
  for (const path of ['', 'relative\\path', 'C:', '\\\\.\\C:\\x', '\\\\?\\C:\\x', 'D:\\a\\..\\b', 'C:\\a:stream', '\\\\nas']) {
    assert.ok(!rom.validProfilePath(path), path);
  }
  assert.equal(rom.normalizeExtension('NSP'), '.nsp');
  assert.equal(rom.normalizeExtension(' .Xci '), '.xci');
  assert.equal(rom.normalizeExtension('.bin.ecm'), '.bin.ecm');
  for (const bad of ['', '.', '*.nsp', 'a/b', 'a b', '..nsp']) {
    assert.equal(rom.normalizeExtension(bad), null, bad);
  }
  assert.ok(rom.hasBalancedQuotes('-f -g "{rom}"'));
  assert.ok(!rom.hasBalancedQuotes('-f -g "{rom}'));
  assert.deepEqual(rom.parseExtensionsText('.nsp, .xci; .iso .gba'), ['.nsp', '.xci', '.iso', '.gba']);
});

test('romProfileErrors reports inline per-field validation issues and ignores a blank new row', () => {
  const rows = [
    rom.newRomProfile(),
    {
      id: '',
      name: '',
      emulator: 'C:\\Emulators\\run.bat',
      args: '--fullscreen',
      rom_dir: 'relative\\roms',
      extensions: ['*.nsp'],
      recursive: false,
    },
    { ...sample, id: 'bad id' },
  ];
  const errors = rom.romProfileErrors(rows);
  assert.deepEqual(errors[0], { id: '', name: '', emulator: '', args: '', rom_dir: '', extensions: '' });
  assert.match(errors[1].name, /Enter a profile name/);
  assert.match(errors[1].emulator, /\.exe/);
  assert.match(errors[1].args, /\{rom\}/);
  assert.match(errors[1].rom_dir, /full folder path/);
  assert.match(errors[1].extensions, /Invalid extension/);
  assert.match(errors[2].id, /refuses the saved id/);
  assert.ok(rom.hasRomProfileErrors(rows));
  assert.ok(!rom.hasRomProfileErrors([sample, rom.newRomProfile()]));
});

test('storedRomProfiles generates stable ids, deduplicates extensions, and drops blank rows', () => {
  const added = rom.newRomProfile();
  assert.equal(added.args, '{rom}');
  assert.match(added.fresh, /^[a-z2-7]{4}$/);
  const stored = rom.storedRomProfiles([
    { ...sample, name: ' Handheld Games ', extensions: ['NSP', '.xci', '.nsp'] },
    {
      id: '',
      name: 'Retro Console',
      emulator: ' C:\\Emu\\retro.exe ',
      args: ' -g {rom} ',
      rom_dir: ' E:\\ROMs\\Retro ',
      extensions: ['chd', '.ISO'],
      recursive: false,
      fresh: 'k2fq',
    },
    rom.newRomProfile(),
  ]);
  assert.equal(stored.length, 2);
  assert.deepEqual(stored[0], {
    ...sample,
    name: 'Handheld Games',
    extensions: ['.nsp', '.xci'],
  });
  assert.deepEqual(stored[1], {
    id: 'retro-console-k2fq',
    name: 'Retro Console',
    emulator: 'C:\\Emu\\retro.exe',
    args: '-g {rom}',
    rom_dir: 'E:\\ROMs\\Retro',
    extensions: ['.chd', '.iso'],
    recursive: false,
  });
  assert.equal(values.patchValue(setting, []), null);
  assert.deepEqual(values.patchValue(setting, [sample]), [sample]);
});

test('SettingControl renders RomProfilesControl and LauncherSources exposes Manage profiles dialog', () => {
  const html = render(SettingControl, {
    props: { setting, id: 'rom', value: [sample], onchange: () => {} },
  }).body;
  assert.match(html, /value="Handheld"/);
  assert.match(html, /value="C:\\Emulators\\Emu\\emu\.exe"/);
  assert.match(html, /value="-f -g \{rom\}"/);
  assert.match(html, /value="D:\\ROMs\\Handheld"/);
  assert.match(html, /value="\.nsp, \.xci"/);
  assert.match(html, /Scan subfolders/);
  assert.match(html, /Add profile/);

  const empty = render(SettingControl, {
    props: { setting, id: 'rom', value: [], onchange: () => {} },
  }).body;
  assert.match(empty, /No ROM folder profiles configured\./);

  const launcherSources = readFileSync(new URL('./src/components/library/LauncherSources.svelte', import.meta.url), 'utf8');
  assert.match(launcherSources, /Manage profiles/);
  assert.match(launcherSources, /Save &amp; rescan/);
  assert.match(launcherSources, /library_rom_profiles/);
  assert.match(launcherSources, /\{hasCoverApiKey\}/);
});

test('SettingRow renders rom-profiles full-width as a labelled group and propagates hasCoverApiKey', () => {
  const baseProps = {
    setting,
    value: [sample],
    stored: true,
    changed: false,
    resetting: false,
    differs: true,
    onchange: () => {},
    onreset: () => {},
    onundo: () => {},
    oninvalid: () => {},
  };
  const withKey = render(SettingRow, { props: { ...baseProps, hasCoverApiKey: true } }).body;
  assert.match(withKey, /class="setting[^"]*\bfull\b/);
  assert.match(withKey, /<span class="label[^"]*" id="([^"]+-label)">ROM folder profiles<\/span>/);
  assert.doesNotMatch(withKey, /<label class="label[^"]*" for=/);
  const labelId = withKey.match(/id="([^"]+-label)"/)[1];
  assert.match(withKey, new RegExp(`data-kind="rom-profiles"\\s+role="group"\\s+aria-labelledby="${labelId}"`));
  assert.doesNotMatch(withKey, /SteamGridDB API key/);

  const withoutKey = render(SettingRow, { props: { ...baseProps, hasCoverApiKey: false } }).body;
  assert.match(withoutKey, /SteamGridDB API key/);

  for (const page of ['./src/pages/Settings.svelte', './src/pages/SettingsHome.svelte']) {
    const src = readFileSync(new URL(page, import.meta.url), 'utf8');
    assert.match(src, /\{hasCoverApiKey\}/, page);
  }
});

await server.close();
