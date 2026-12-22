import assert from 'node:assert/strict';
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { test } from 'node:test';
import { createTestServer } from './test-server.mjs';

globalThis.location = new URL('http://localhost/');
globalThis.window = new EventTarget();
const server = await createTestServer();
const { statusLoader } = await server.ssrLoadModule('/src/components/maintenance/status-loader.ts');
const { settings } = await server.ssrLoadModule('/src/lib/schema/display.ts');

test('no password field is left outside the console sign-in', () => {
  const signIn = new Set(['Login.svelte', 'Setup.svelte', 'PasswordPanel.svelte']);
  const files = (folder) =>
    readdirSync(folder).flatMap((name) => {
      const path = join(folder, name);
      return statSync(path).isDirectory() ? files(path) : [path];
    });
  for (const path of files('src')) {
    if (!path.endsWith('.svelte') || signIn.has(path.split(/[\\/]/).pop())) continue;
    assert.doesNotMatch(readFileSync(path, 'utf8'), /type="password"/, path);
  }
});

test('display settings retain no background selector or retired child session controls', () => {
  for (const key of ['background_mode', 'child_session_resolution', 'child_session_scale', 'child_session_port']) {
    assert.equal(settings.find((setting) => setting.key === key), undefined, key);
  }
});

test('a poll tick waits for the status load in flight, and a slow load never overwrites a newer one', async () => {
  const pending = [];
  const applied = [];
  const failed = [];
  const loader = statusLoader(
    () => new Promise((resolve, reject) => pending.push({ resolve, reject })),
    (value) => applied.push(value),
    (error) => failed.push(error),
  );
  const slow = loader.load();
  await loader.tick();
  assert.equal(pending.length, 1, 'no second status request while one is in flight');
  // An action's own load still goes out, and its answer wins over the slower one.
  const asked = loader.load();
  assert.equal(pending.length, 2);
  pending[1].resolve('newer');
  await asked;
  pending[0].resolve('older');
  await slow;
  assert.deepEqual(applied, ['newer']);
  // Nothing in flight: the next tick loads.
  const next = loader.tick();
  assert.equal(pending.length, 3);
  pending[2].reject(new Error('host gone'));
  await next;
  assert.equal(failed.length, 1);
  assert.deepEqual(applied, ['newer']);
});
