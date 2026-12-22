import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import path from 'node:path';
import { createTestServer } from './test-server.mjs';

const server = await createTestServer();
const {
  SESSION_ONLY_SCOPES,
  displayPath,
  scopeLabel,
} = await server.ssrLoadModule('/src/components/tokens/scopes.ts');

const ROOT = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../..');
const TOKENS_RS = readFileSync(path.join(ROOT, 'rust/host/web/src/web/tokens.rs'), 'utf8');
const SCOPES_TS = readFileSync(path.join(ROOT, 'rust/web/src/components/tokens/scopes.ts'), 'utf8');

function extractCatalogPaths(source) {
  const block = source.match(/pub\(super\)\s+fn\s+catalog\(\)[\s\S]*?\.into_iter\(\)/);
  assert.ok(block, 'tokens.rs catalog() block should exist');
  return [...block[0].matchAll(/\("([^"]+)",\s*&\[/g)].map((m) => m[1]);
}

function extractSessionOnly(source) {
  const match = source.match(/const\s+SESSION_ONLY\s*:\s*\[[^\]]+\]\s*=\s*\[([^\]]+)\]/);
  assert.ok(match, 'tokens.rs SESSION_ONLY should exist');
  return [...match[1].matchAll(/"([^"]+)"/g)].map((m) => m[1]);
}

function extractExactLabelKeys(source) {
  const block = source.match(/const\s+exact:\s*Record<string,\s*string>\s*=\s*\{([\s\S]*?)\};/);
  assert.ok(block, 'scopes.ts exact label map should exist');
  return [...block[1].matchAll(/'(\/api\/[^']+)':/g)].map((m) => m[1]);
}

test('every tokens.rs catalog route has an explicit friendly label in scopes.ts and no stale routes remain', () => {
  const rustRoutes = new Set(extractCatalogPaths(TOKENS_RS).map(displayPath));
  const tsRoutes = new Set(extractExactLabelKeys(SCOPES_TS));

  const missingInUi = [...rustRoutes].filter((r) => !tsRoutes.has(r)).sort();
  const staleInUi = [...tsRoutes].filter((r) => !rustRoutes.has(r)).sort();

  assert.deepEqual(missingInUi, [], `Routes in tokens.rs missing labels in scopes.ts: ${missingInUi.join(', ')}`);
  assert.deepEqual(staleInUi, [], `Stale routes in scopes.ts absent from tokens.rs: ${staleInUi.join(', ')}`);

  for (const raw of extractCatalogPaths(TOKENS_RS)) {
    const label = scopeLabel(raw);
    assert.ok(label && !label.startsWith('/api/'), `${raw} should have a plain-language label, got ${label}`);
  }
});

test('SESSION_ONLY_SCOPES matches tokens.rs SESSION_ONLY exactly', () => {
  assert.deepEqual([...SESSION_ONLY_SCOPES], extractSessionOnly(TOKENS_RS));
});

test('declining a PIN request has no token scope', () => {
  const deny = '/api/clients/pending/deny';
  assert.ok(SESSION_ONLY_SCOPES.includes(deny));
  assert.ok(!extractCatalogPaths(TOKENS_RS).includes(deny));
});
