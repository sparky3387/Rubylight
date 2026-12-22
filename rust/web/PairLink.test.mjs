import assert from 'node:assert/strict';
import { test } from 'node:test';
import { createTestServer } from './test-server.mjs';

const server = await createTestServer({ configFile: false });
const { pairLinkTarget } = await server.ssrLoadModule('/src/components/devices/pairLink.ts');

test('PIN and QR links reach either the requested method or its prerequisite', () => {
  assert.equal(pairLinkTarget('pin', 0, true), 'waiting');
  assert.equal(pairLinkTarget('pin', 0, false), 'waiting');
  assert.equal(pairLinkTarget('pin', 1, true, true), 'allow');
  assert.equal(pairLinkTarget('pin', 1, false), 'pin');
  assert.equal(pairLinkTarget('qr', 0, false), 'allow');
  assert.equal(pairLinkTarget('qr', 1, true, true), 'allow');
  assert.equal(pairLinkTarget('qr', 0, true), 'qr');
});

test('any other page address leads nowhere', () => {
  for (const want of [null, '', 'other', 'PIN']) assert.equal(pairLinkTarget(want, 1, true), null);
});
