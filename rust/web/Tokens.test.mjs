import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const css = readFileSync(new URL('./src/styles/tokens.css', import.meta.url), 'utf8').replace(/\/\*[\s\S]*?\*\//g, '');

function block(selector, from = 0) {
  const start = css.indexOf(selector + ' {', from);
  assert.notEqual(start, -1, `tokens.css has no ${selector} block`);
  const body = css.slice(start + selector.length + 2, css.indexOf('}', start));
  return Object.fromEntries([...body.matchAll(/(--[\w-]+):\s*([^;]+);/g)].map(([, name, value]) => [name, value.trim()]));
}

const light = block(':root');
const dark = block(":root[data-theme='dark']");
const systemDark = block(":root[data-theme='system']", css.indexOf('prefers-color-scheme: dark'));
// Verify the console's aliases as rendered, alongside the base palette the players use.
const aliases = readFileSync(new URL('./src/styles/console.css', import.meta.url), 'utf8');
function consoleTheme(base) {
  const resolved = { ...base };
  for (const [, token, value] of aliases.matchAll(/(--[\w-]+): var\((--(?:home|console)-[\w-]+)\);/g)) {
    assert.ok(base[value], `missing ${value}`);
    resolved[token] = base[value];
  }
  assert.equal(resolved['--bg'], base['--home-bg']);
  return resolved;
}
const themes = { light, dark, 'console light': consoleTheme(light), 'console dark': consoleTheme(dark) };

function luminance(hex) {
  assert.match(hex, /^#[0-9a-f]{6}$/i, `${hex} is not a #rrggbb colour`);
  const [r, g, b] = [1, 3, 5].map((i) => parseInt(hex.slice(i, i + 2), 16) / 255)
    .map((v) => (v <= 0.03928 ? v / 12.92 : ((v + 0.055) / 1.055) ** 2.4));
  return 0.2126 * r + 0.7152 * g + 0.0722 * b;
}
function contrast(theme, fg, bg) {
  const value = (name) => theme[name] ?? light[name];
  const [a, b] = [luminance(value(fg)), luminance(value(bg))];
  return (Math.max(a, b) + 0.05) / (Math.min(a, b) + 0.05);
}

const surfaces = ['--home-bg', '--bg', '--panel', '--panel-raised', '--sunken', '--field'];
const tints = ['--accent-soft', '--ok-soft', '--warn-soft', '--danger-soft'];
// Every pair the console draws text with. Status colours sit on surfaces and on their own tint.
const textPairs = [
  ...['--ink', '--ink-2', '--muted'].flatMap((fg) => [...surfaces, ...tints].map((bg) => [fg, bg])),
  ...['--ok', '--warn', '--danger', '--accent-text', '--live'].flatMap((fg) => surfaces.map((bg) => [fg, bg])),
  ['--ok', '--ok-soft'], ['--warn', '--warn-soft'], ['--danger', '--danger-soft'], ['--accent-text', '--accent-soft'],
  ['--danger', '--accent-soft'], // Retry messages in the PIN request.
  ['--home-ink', '--home-bg'], ['--home-ink', '--panel'],
  ['--accent-ink', '--accent'], ['--accent-ink', '--accent-strong'], ['--brand-ink', '--brand'],
  ...['--media-ink', '--media-ink-2', '--media-idle', '--media-accent-text', '--media-danger']
    .flatMap((fg) => ['--media-bg', '--media-panel', '--media-panel-raised'].map((bg) => [fg, bg])),
  ['--media-accent-ink', '--media-accent'], ['--media-accent-ink', '--media-accent-strong'],
  ['--qr-ink', '--qr-paper'],
];
// Non-text UI: focus rings, the off switch outline and the on switch track need 3:1 (WCAG 1.4.11).
const uiPairs = [
  ...surfaces.map((bg) => ['--focus', bg]),
  ['--focus', '--accent-soft'],
  ...surfaces.map((bg) => ['--muted', bg]),
  ['--accent', '--panel'], ['--accent', '--bg'],
  ...['--media-ok', '--media-warn', '--media-focus', '--media-accent',
    '--media-viz-1', '--media-viz-2', '--media-viz-3', '--media-viz-4']
    .flatMap((fg) => ['--media-bg', '--media-panel'].map((bg) => [fg, bg])),
];

for (const [name, theme] of Object.entries(themes)) {
  test(`${name} theme text meets 4.5:1 on every surface it is drawn on`, () => {
    const failures = textPairs.map(([fg, bg]) => [fg, bg, contrast(theme, fg, bg)]).filter(([, , ratio]) => ratio < 4.5);
    assert.deepEqual(failures.map(([fg, bg, ratio]) => `${fg} on ${bg}: ${ratio.toFixed(2)}`), []);
  });
  test(`${name} theme focus rings and control outlines meet 3:1`, () => {
    const failures = uiPairs.map(([fg, bg]) => [fg, bg, contrast(theme, fg, bg)]).filter(([, , ratio]) => ratio < 3);
    assert.deepEqual(failures.map(([fg, bg, ratio]) => `${fg} on ${bg}: ${ratio.toFixed(2)}`), []);
    if (name.startsWith('console')) assert.ok(contrast(theme, '--line-strong', '--field') >= 3, 'field outlines');
  });
}

test('the system dark theme is the same as the chosen dark theme', () => {
  assert.deepEqual(systemDark, dark);
});

test('the dark theme sets every colour the light theme sets', () => {
  // Media colours sit on game art and video, a QR code is black on white and a mask is opaque:
  // the same in both themes.
  const colours = Object.keys(light).filter((name) => !/^--(?:media|qr|mask)-/.test(name)
    && (/^#|^rgb/.test(light[name]) || name.startsWith('--shadow')));
  assert.deepEqual(colours.filter((name) => !(name in dark)), []);
});

test('reduced motion zeroes every duration token', () => {
  const reduced = block(':root', css.indexOf('prefers-reduced-motion'));
  const durations = Object.keys(light).filter((name) => name.startsWith('--duration-'));
  assert.ok(durations.length >= 3);
  for (const name of durations) assert.equal(reduced[name], '0ms', name);
});

test('scales only grow', () => {
  const px = (names) => names.map((name) => parseFloat(light[name]));
  const ascending = (values) => values.every((value, i) => i === 0 || value > values[i - 1]);
  assert.ok(ascending(px(['--text-xs', '--text-sm', '--text', '--text-md', '--text-lg', '--text-xl', '--text-2xl', '--text-hero'])));
  assert.ok(ascending(px(Array.from({ length: 8 }, (_, i) => `--space-${i + 1}`))));
  assert.ok(ascending(px(['--radius-xs', '--radius-sm', '--radius', '--radius-lg', '--radius-xl'])));
  assert.ok(ascending(px(['--z-below', '--z-base', '--z-raised', '--z-bar', '--z-sticky', '--z-dock', '--z-overlay', '--z-toast', '--z-skip'])));
  assert.ok(ascending(px(['--duration-fast', '--duration-base', '--duration-slow'])));
});

test('no theme block declares a token twice', () => {
  // Object.fromEntries keeps the last one silently, so count the raw declarations.
  for (const [selector, from] of [[':root', 0], [":root[data-theme='dark']", 0], [":root[data-theme='system']", css.indexOf('prefers-color-scheme: dark')]]) {
    const start = css.indexOf(selector + ' {', from);
    const body = css.slice(start + selector.length + 2, css.indexOf('}', start));
    const names = [...body.matchAll(/(--[\w-]+):/g)].map(([, name]) => name);
    assert.deepEqual(names.filter((name, index) => names.indexOf(name) !== index), [], selector);
  }
});

test('every hit target token is at least 44 px', () => {
  assert.ok(parseFloat(light['--control-height']) >= 44);
});

test('the 7.0 palette is the one the other host surfaces mirror', () => {
  // The scriptless console, the couch menu, the tray and setup copy these values (DESIGN.md, "Surfaces").
  assert.deepEqual([dark['--bg'], dark['--panel'], dark['--accent'], dark['--ink']], ['#090a0d', '#111319', '#ce1e49', '#f5f7fa']);
  assert.deepEqual([light['--bg'], light['--panel'], light['--accent'], light['--ink']], ['#f3f4f7', '#ffffff', '#c81942', '#111318']);
  assert.deepEqual([light['--brand'], light['--media-bg'], light['--media-ok'], light['--media-warn'], light['--media-danger']],
    ['#c41242', '#0b0d12', '#45e0a0', '#f5b041', '#ff7070']);
});
