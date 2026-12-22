import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';
import { compileModule } from 'svelte/compiler';
import ts from 'typescript';

// Regression test for Rubylight #204: Svelte 5's client runtime wraps plain objects
// stored in `$state(...)` in a reactive Proxy, so `dialog.current === entry` evaluated
// to `false` in real browsers (while SSR tests missed it). Compile `feedback.svelte.ts`
// with Svelte's *client* compiler so `$state` / `$state.raw` behave identically to browsers.
async function loadClientFeedback() {
  const rawTs = readFileSync(new URL('./src/lib/feedback.svelte.ts', import.meta.url), 'utf8');
  const js = ts.transpileModule(rawTs, {
    compilerOptions: { target: ts.ScriptTarget.ES2022, module: ts.ModuleKind.ESNext },
  }).outputText;
  const compiled = compileModule(js, { filename: 'feedback.svelte.js', generate: 'client' });
  const internalUrl = new URL('./node_modules/svelte/src/internal/client/index.js', import.meta.url).href;
  const patched = compiled.js.code.replaceAll("'svelte/internal/client'", JSON.stringify(internalUrl));
  return import(`data:text/javascript;base64,${Buffer.from(patched).toString('base64')}`);
}

test('confirm dialogs dismiss on Cancel, Confirm, and superseding calls under Svelte 5 client runtime (#204)', async () => {
  const { confirm, dialog } = await loadClientFeedback();

  // Cancel clears dialog.current and resolves false.
  const first = confirm({ title: 'Replace the saved layout?', message: 'Overwrite saved layout?', confirm: 'Replace' });
  assert.equal(dialog.current?.title, 'Replace the saved layout?');
  dialog.current.resolve(false);
  assert.equal(await first, false);
  assert.equal(dialog.current, null);

  // Confirm clears dialog.current and resolves true.
  const second = confirm({ title: 'Replace the saved layout?', message: 'Overwrite saved layout?', confirm: 'Replace' });
  assert.equal(dialog.current?.confirm, 'Replace');
  dialog.current.resolve(true);
  assert.equal(await second, true);
  assert.equal(dialog.current, null);

  // A superseding confirmation settles the prior one as false and keeps the new dialog open;
  // double-invoking the stale resolver must not dismiss the new dialog.
  const third = confirm({ title: 'First', message: 'One' });
  const staleResolve = dialog.current.resolve;
  const fourth = confirm({ title: 'Second', message: 'Two' });
  assert.equal(await third, false);
  assert.equal(dialog.current?.title, 'Second');
  staleResolve(true);
  assert.equal(dialog.current?.title, 'Second');
  dialog.current.resolve(true);
  assert.equal(await fourth, true);
  assert.equal(dialog.current, null);
});

test('ConfirmHost prevents native cancel drift and handles close events', () => {
  const host = readFileSync(new URL('./src/components/ConfirmHost.svelte', import.meta.url), 'utf8');
  assert.match(host, /oncancel=\{[\s\S]*preventDefault\(\)[\s\S]*dialog\.current\?\.resolve\(false\)/);
  assert.match(host, /onclose=\{[\s\S]*if \(!event\.currentTarget\.open\) dialog\.current\?\.resolve\(false\)/);
});
