import assert from 'node:assert/strict';
import { mkdtemp, rm, writeFile } from 'node:fs/promises';
import { join } from 'node:path';
import { test } from 'node:test';
import { createTestServer } from './test-server.mjs';

test('SSR transform cache refreshes after file edits and Vite moduleGraph invalidation', async (t) => {
  const dir = await mkdtemp(join(import.meta.dirname, '.tmp-cache-edit-'));
  t.after(() => rm(dir, { recursive: true, force: true }));
  const modPath = join(dir, 'sample.ts');
  const modUrl = `/@fs/${modPath.replaceAll('\\', '/')}`;

  await writeFile(modPath, 'export const version: number = 1;\n', 'utf8');

  // Server 1 populates the cross-process disk cache for modUrl.
  const firstServer = await createTestServer();
  const firstMod = await firstServer.ssrLoadModule(modUrl);
  assert.equal(firstMod.version, 1);

  // Server 2 hits the warm disk cache first, then edits the file on disk and invalidates.
  const warmServer = await createTestServer();
  const warmInitial = await warmServer.ssrLoadModule(modUrl);
  assert.equal(warmInitial.version, 1);

  await writeFile(modPath, 'export const version: number = 2;\n', 'utf8');
  warmServer.moduleGraph.invalidateAll();
  const afterInvalidateAll = await warmServer.ssrLoadModule(modUrl);
  assert.equal(afterInvalidateAll.version, 2);

  await writeFile(modPath, 'export const version: number = 3;\n', 'utf8');
  const modId = modPath.replaceAll('\\', '/');
  const graphMod = warmServer.moduleGraph.getModuleById(modId)
    ?? warmServer.moduleGraph.getModuleById(modPath)
    ?? { id: modId, url: modUrl, file: modId };
  warmServer.moduleGraph.invalidateModule(graphMod);
  const afterInvalidateModule = await warmServer.ssrLoadModule(modUrl);
  assert.equal(afterInvalidateModule.version, 3);
});
