import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { test } from 'node:test';

const source = (path) => readFileSync(new URL(`./src/${path}`, import.meta.url), 'utf8').replace(/\s+/g, ' ');

test('Open in Nightjar is the same link as Copy pairing link, beside it', () => {
  const qr = source('components/devices/QrPairing.svelte');
  assert.match(qr, /<CopyButton value=\{code\.uri\} label="Copy pairing link" what="the pairing link" showLabel \/> <Button size="sm" href=\{code\.uri\}>Open in Nightjar<\/Button>/);
});

test('the console router leaves a link to another origin to the browser', () => {
  // A rubylight: URL has the origin "null", so the click reaches the system's handler.
  assert.equal(new URL('rubylight://pair?v=1&host=pc').origin, 'null');
  assert.match(source('lib/router.svelte.ts'), /if \(url\.origin !== location\.origin \|\|/);
});

test('the QR entry points use a QR symbol and the expiry line stays out of the quiet zone', () => {
  const panel = source('components/devices/PairPanel.svelte');
  assert.equal((panel.match(/<Icon name="qr"/g) ?? []).length, 2);
  assert.doesNotMatch(panel, /<Icon name="image"/);
  const icons = source('components/Icon.svelte');
  assert.match(icons, /\bqr: '[^']*M2\.5 2\.5h7v7h-7z/);
  assert.match(icons, /\bimage: '/);

  const qr = source('components/devices/QrPairing.svelte');
  const frameStart = qr.indexOf('<div class="frame"');
  const detailsStart = qr.indexOf('<div class="details"', frameStart);
  assert.ok(frameStart >= 0 && detailsStart > frameStart);
  const frame = qr.slice(frameStart, detailsStart);
  assert.doesNotMatch(frame, /class="time"/);
  assert.match(frame, /<img src=\{image\} alt="Pairing QR code for \{code\.address\}" width="200" height="200" \/>/);
  const afterFrame = qr.slice(detailsStart, qr.indexOf('<style>'));
  assert.match(afterFrame, /<div class="expiry"> <p class="muted" aria-live="off">Works once, for <span class="num">\{countdown\}<\/span>\.<\/p> <span class="time" aria-hidden="true"><span style:inline-size="\{Math\.min\(100, \(left \/ LIFETIME\) \* 100\)\}%"><\/span><\/span> <\/div>/);
  assert.match(qr, /\.frame \{[^}]*width: 232px;[^}]*height: 232px;[^}]*padding: calc\(var\(--space-4\) - 1px\);[^}]*background: var\(--qr-paper\);/);
  assert.doesNotMatch(qr, /\.time \{[^}]*position: absolute;/);
  assert.match(qr, /@media \(prefers-reduced-motion: reduce\) \{ \.frame:not\(\.expired\) img \{ animation: none; \} \.time span \{ transition: none; \} \}/);
});
