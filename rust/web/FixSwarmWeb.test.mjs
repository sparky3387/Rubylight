// Regression checks for the console usability fixes: destructive actions ask first,
// errors stay visible instead of expiring or hiding, and pages say where they are.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const read = (path) => readFileSync(new URL(`./src/${path}`, import.meta.url), 'utf8');
const readRoot = (path) => readFileSync(new URL(`./${path}`, import.meta.url), 'utf8');

test('danger toasts persist until dismissed and pause while read; others announce politely', () => {
  const feedback = read('lib/feedback.svelte.ts');
  assert.match(feedback, /tone !== 'danger' && existing\.ms > 0/);
  assert.match(feedback, /const stays = tone === 'danger' \? 0 : ms;/);
  assert.match(feedback, /existing\.count \+= 1;/);
  assert.match(feedback, /export function pauseToast/);
  assert.match(feedback, /export function resumeToast/);
  const toaster = read('components/Toaster.svelte');
  assert.match(toaster, /role=\{toast\.tone === 'danger' \? 'alert' : 'status'\}/);
  assert.match(toaster, /onpointerenter=\{\(\) => pauseToast\(toast\.id\)\}/);
  assert.match(toaster, /onfocusin=\{\(\) => pauseToast\(toast\.id\)\}/);
});

test('quitting a stream and discarding edits ask first', () => {
  assert.match(read('pages/Stream.svelte'), /confirmClose\(title \|\| 'the running game'\)/);
  assert.match(read('components/library/AppEditor.svelte'), /Discard changes to \$\{name\}\?/);
  assert.match(read('components/devices/DeviceEditor.svelte'), /Discard changes to \$\{name\}\?/);
});

test('invalid drafts name their problems in the footer and open their panels', () => {
  assert.match(read('components/library/draft.svelte.ts'), /readonly problems = \$derived\.by/);
  const editor = read('components/library/AppEditor.svelte');
  assert.match(editor, /\{draft\.problems\.length\} \{draft\.problems\.length === 1 \? 'problem' : 'problems'\} —/);
  assert.match(editor, /bind:open=\{menuOpen\}/);
  assert.match(editor, /invalid=\{invalid\}/);
  const device = read('components/devices/DeviceEditor.svelte');
  assert.match(device, /\{problems\} \{problems === 1 \? 'problem' : 'problems'\} —/);
  assert.match(device, /<Badge tone="danger">Needs fixing<\/Badge>/);
});

test('every entry page explains itself without JavaScript, and the play page has a favicon', () => {
  for (const page of ['index.html', 'play/index.html', 'guest/index.html']) {
    assert.match(readRoot(page), /<noscript>/, page);
  }
  assert.match(readRoot('play/index.html'), /rel="icon"/);
  assert.match(read('App.svelte'), /Loading Rubylight…/);
});

test('the path browser drops stale entries on error, offers Retry, and is a labelled disclosure', () => {
  const picker = read('components/PathPicker.svelte');
  assert.match(picker, /listing = null;/);
  assert.match(picker, /\{#if !error && listing && listing\.entries\.length > 0\}/);
  assert.match(picker, /aria-label="Choose a \{what\} on the host"/);
  assert.match(picker, />Retry<\/Button>/);
  assert.match(picker, /expanded=\{open\} controls=/);
});

test('silent refresh failures surface where they happen', () => {
  assert.match(read('lib/format.ts'), /onError\?\.\(error\)/);
  assert.match(read('components/QuickSwitcher.svelte'), /Couldn't refresh/);
  assert.match(read('pages/Overview.svelte'), /wake-on-LAN status is unknown/);
  assert.match(read('pages/Sessions.svelte'), /Couldn't refresh the games list/);
  assert.match(read('components/devices/PairPanel.svelte'), /Couldn't refresh the paired-device list/);
  assert.match(read('pages/Settings.svelte'), /Couldn't refresh this PC's details/);
  // Overview's refresh errors are one summarized banner, not three alerts.
  const overview = read('pages/Overview.svelte');
  assert.match(overview, /Some of this page is out of date: \{staleParts\.join\('; '\)\}/);
  assert.doesNotMatch(overview, /Could not refresh the running app:/);
});

test('the play dock is a native dialog, so Tab cannot leave it', () => {
  const dock = read('play/PlayDock.svelte');
  assert.match(dock, /<dialog class="scrim"/);
  assert.match(dock, /element\.showModal\(\)/);
  assert.match(dock, /oncancel=\{cancel\}/);
});

test('the stream surfaces show their focus and name the way back to the page', () => {
  for (const page of ['play/Play.svelte', 'guest/Guest.svelte']) {
    const source = read(page);
    assert.match(source, /\.surface:focus-visible \{[^}]*box-shadow: var\(--ring-media-focus\);/, page);
    assert.match(source, /escape-hint/, page);
    assert.match(source, /Ctrl\+Alt\+Shift\+Z gives the keyboard back/, page);
  }
});

test('token scopes read as grouped plain actions with risk tiers, and select-all stays in view', () => {
  const scopes = read('components/tokens/scopes.ts');
  assert.match(scopes, /export function scopeLabel/);
  assert.match(scopes, /export function scopeGroup/);
  assert.match(scopes, /export function scopeRisk/);
  const create = read('components/tokens/CreateToken.svelte');
  assert.match(create, /Select all shown/);
  assert.doesNotMatch(create, /includes paths hidden by the search/);
  assert.match(create, /Create a full-control token\?/);
  assert.match(create, /dangerCount/);
});

test('pages load as chunks, covers share one theme watch, and the tab title names the page', () => {
  const app = read('App.svelte');
  assert.match(app, /import\('\.\/pages\/Overview\.svelte'\)/);
  assert.match(app, /LoadedPage = module\.default/);
  assert.match(read('components/library/AppCover.svelte'), /subscribeCoverTheme/);
  assert.match(read('lib/router.svelte.ts'), /export function titleFor/);
  assert.match(read('lib/router.svelte.ts'), /document\.title = titleFor\(path\)/);
});

test('the small print: guest names are required, sign-in does not pre-tick remember-me, topology reset asks', () => {
  assert.match(read('guest/GuestJoinCard.svelte'), /hint="Required — the host sees this name\."/);
  assert.match(read('pages/Login.svelte'), /let remember = \$state\(false\)/);
  assert.match(read('components/devices/DisplayTopologyCanvas.svelte'), /Reset the display arrangement\?/);
  assert.match(read('pages/LibraryImport.svelte'), /selectAllBox\.indeterminate/);
  assert.match(read('components/stream/GuestPanel.svelte'), /watching through this link right now/);
});
