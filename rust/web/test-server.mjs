import { createHash } from 'node:crypto';
import { mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from 'node:fs';
import { mkdtemp, rm } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { dirname, join, resolve } from 'node:path';
import { after } from 'node:test';
import { fileURLToPath } from 'node:url';
import { createServer } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

const WEB_ROOT = dirname(fileURLToPath(import.meta.url));
const CACHE_SCHEMA = 'v1';

function sha256(data) {
  return createHash('sha256').update(data).digest('hex');
}

function readHash(filePath) {
  try {
    return sha256(readFileSync(filePath));
  } catch {
    return null;
  }
}

function computeCacheEpoch(configFile) {
  const hash = createHash('sha256');
  hash.update(CACHE_SCHEMA).update('\0');
  hash.update(process.versions.node).update('\0');
  hash.update(process.platform).update('\0');
  hash.update(WEB_ROOT).update('\0');
  hash.update(String(configFile === undefined ? 'default' : configFile)).update('\0');
  for (const name of ['package-lock.json', 'vite.config.ts', 'svelte.config.js', 'tsconfig.json', 'test-server.mjs']) {
    const fileHash = readHash(join(WEB_ROOT, name));
    hash.update(name).update('=').update(fileHash ?? 'missing').update('\0');
  }
  return hash.digest('hex').slice(0, 20);
}

function attachSsrCache(server, configFile) {
  const env = server.environments?.ssr;
  if (!env || typeof env.fetchModule !== 'function') return;
  const epoch = computeCacheEpoch(configFile);
  const uid = process.getuid?.() ?? 'win';
  const dir = join(tmpdir(), `rubylight-web-ssr-cache-${uid}`, epoch);
  try {
    mkdirSync(dir, { recursive: true });
  } catch {
    return;
  }
  const fileHashes = new Map();
  const deliveredEpoch = new Map();
  let invalidationEpoch = 0;
  const origFetch = env.fetchModule.bind(env);
  const getFileHash = (filePath) => {
    if (!fileHashes.has(filePath)) fileHashes.set(filePath, readHash(filePath));
    return fileHashes.get(filePath);
  };
  // Relative ids depend on importer; root-relative, /@fs/, and bare node_modules ids do not.
  const entryKey = (id, importer) => (id.startsWith('.') ? `${importer ?? ''}\0${id}` : id);
  const entryPath = (key) => join(dir, `${sha256(key).slice(0, 32)}.json`);
  const writeEntry = (target, payload) => {
    const tmp = `${target}.${process.pid}.${Math.random().toString(36).slice(2)}.tmp`;
    try {
      writeFileSync(tmp, JSON.stringify(payload));
      renameSync(tmp, target);
    } catch {
      try {
        rmSync(tmp, { force: true });
      } catch {
        // Ignore cleanup failures under concurrent writes on Windows.
      }
    }
  };
  const isCacheableId = (id) =>
    typeof id === 'string' && !id.startsWith('\0') && !id.includes('\0') && !id.startsWith('/@id/') && !id.startsWith('virtual:');
  const readCached = (target) => {
    let raw;
    try {
      raw = readFileSync(target, 'utf8');
    } catch {
      return null;
    }
    try {
      const parsed = JSON.parse(raw);
      if (!parsed || typeof parsed !== 'object') return null;
      if (parsed.filePath) {
        const current = getFileHash(parsed.filePath);
        if (!current || current !== parsed.fileHash) return null;
      }
      return parsed.result;
    } catch {
      return null;
    }
  };

  const wrapModuleGraph = (graph) => {
    if (!graph) return;
    if (typeof graph.invalidateAll === 'function') {
      const origInvalidateAll = graph.invalidateAll.bind(graph);
      graph.invalidateAll = () => {
        fileHashes.clear();
        invalidationEpoch++;
        return origInvalidateAll();
      };
    }
    if (typeof graph.invalidateModule === 'function') {
      const origInvalidateModule = graph.invalidateModule.bind(graph);
      graph.invalidateModule = (mod, ...rest) => {
        fileHashes.clear();
        if (mod?.id) {
          deliveredEpoch.set(mod.id, -1);
          deliveredEpoch.set(mod.id.replaceAll('\\', '/'), -1);
        }
        if (mod?.url) deliveredEpoch.set(mod.url, -1);
        return origInvalidateModule(mod, ...rest);
      };
    }
  };
  wrapModuleGraph(server.moduleGraph);
  if (env.moduleGraph && env.moduleGraph !== server.moduleGraph) wrapModuleGraph(env.moduleGraph);

  env.fetchModule = async (id, importer, options) => {
    if (!isCacheableId(id)) return origFetch(id, importer, options);
    const key = entryKey(id, importer);
    const target = entryPath(key);
    const cached = readCached(target);
    if (cached) {
      const canonicalId = cached.id || key;
      const seenEpoch = deliveredEpoch.get(canonicalId);
      if (options?.cached && seenEpoch === invalidationEpoch) return { cache: true };
      const invalidate = seenEpoch !== undefined && seenEpoch !== invalidationEpoch;
      deliveredEpoch.set(canonicalId, invalidationEpoch);
      if (cached.code !== undefined && cached.id) return { ...cached, invalidate };
      return cached;
    }
    const result = await origFetch(id, importer, options);
    if (!result || result.cache || result.externalize) return result;
    if (typeof result.code !== 'string' || typeof result.file !== 'string' || result.file.startsWith('\0')) {
      return result;
    }
    const filePath = result.file.split('?', 1)[0];
    const fileHash = getFileHash(filePath);
    if (!fileHash) return result;
    const canonicalId = result.id || key;
    const seenEpoch = deliveredEpoch.get(canonicalId);
    const invalidate = Boolean(result.invalidate) || (seenEpoch !== undefined && seenEpoch !== invalidationEpoch);
    deliveredEpoch.set(canonicalId, invalidationEpoch);
    // Keep cache metadata minimal: source content hash plus backing file path for validation.
    writeEntry(target, { filePath, fileHash, result: { code: result.code, file: result.file, id: result.id, url: result.url } });
    return invalidate ? { ...result, invalidate: true } : result;
  };
}

// Node runs these suites in parallel processes. Each SSR server needs its own
// optimizer cache, and hmr:false alone does not disable Vite's WebSocket listener.
export async function createTestServer({ configFile } = {}) {
  const tempRoot = resolve(tmpdir());
  const cacheDir = resolve(await mkdtemp(join(tempRoot, 'rubylight-web-test-')));
  const removeCache = async () => {
    // Only remove the fresh directory owned by this server, directly under tempRoot.
    if (dirname(cacheDir) !== tempRoot) throw new Error('Test cache escaped its temporary root');
    await rm(cacheDir, { recursive: true, force: true });
  };
  let server;
  try {
    // Default vite.config.ts only adds svelte() for SSR tests; passing it directly skips bundling the config file.
    const serverConfig = configFile === undefined
      ? { configFile: false, plugins: [svelte()] }
      : { configFile };
    server = await createServer({
      ...serverConfig,
      cacheDir,
      logLevel: 'error',
      server: { middlewareMode: true, hmr: false, ws: false, watch: null },
      appType: 'custom',
      optimizeDeps: { noDiscovery: true, include: [] },
    });
    attachSsrCache(server, configFile);
  } catch (error) {
    await removeCache();
    throw error;
  }
  after(async () => {
    try {
      await server.close();
    } finally {
      await removeCache();
    }
  });
  return server;
}
