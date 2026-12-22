const fs = require('node:fs');
const net = require('node:net');
const os = require('node:os');
const path = require('node:path');

function reserveFreePort() {
  return new Promise((resolve, reject) => {
    const probe = net.createServer();
    probe.unref();
    probe.on('error', reject);
    probe.listen(0, '127.0.0.1', () => {
      const addr = probe.address();
      const port = typeof addr === 'object' && addr ? addr.port : 0;
      probe.close(() => resolve(port));
    });
  });
}

// Starts an isolated Vite dev server with its own temp `cacheDir` and free
// loopback port so parallel `node --test *.browser.cjs` runs never corrupt
// each other's `node_modules/.vite` dependency optimization cache or collide
// on port 5173. Closing the server removes the temporary cache directory.
async function startViteServer(root, extraPlugins = []) {
  const { createServer } = await import('vite');
  const { svelte } = await import('@sveltejs/vite-plugin-svelte');
  const cacheDir = fs.mkdtempSync(path.join(os.tmpdir(), 'rubylight-vite-'));
  let cleaned = false;
  const cleanup = () => {
    if (cleaned) return;
    cleaned = true;
    try {
      fs.rmSync(cacheDir, { recursive: true, force: true });
    } catch {
      // Best-effort cleanup on exit.
    }
  };
  process.once('exit', cleanup);
  try {
    const port = await reserveFreePort();
    const server = await createServer({
      root,
      configFile: false,
      cacheDir,
      plugins: [svelte(), ...extraPlugins],
      server: { host: '127.0.0.1', port, strictPort: false, hmr: false },
    });
    await server.listen();
    const origClose = server.close.bind(server);
    server.close = async () => {
      try {
        await origClose();
      } finally {
        cleanup();
      }
    };
    return {
      server,
      base: `http://127.0.0.1:${server.httpServer.address().port}`,
    };
  } catch (error) {
    cleanup();
    throw error;
  }
}

// Loads the console once before a browser suite's first test. A cold Vite server
// transforms every module and may re-optimize its dependencies (reloading the
// page) on the first visit, which can outlast a test's 10-30 s timeout. The
// warm-up gets that out of the way with a generous timeout; API calls get an
// empty answer, and page errors here are ignored. It never contacts a host.
async function warmUp(browser, base, paths = ['/']) {
  const page = await browser.newPage();
  try {
    await page.route('**/*', route => {
      const url = new URL(route.request().url());
      if (url.origin !== base) return route.abort();
      if (url.pathname.startsWith('/api/')) return route.fulfill({ json: { status: true } });
      return route.continue();
    });
    for (const path of paths) {
      await page.goto(base + path, { timeout: 120_000, waitUntil: 'load' });
      await page.waitForLoadState('networkidle', { timeout: 120_000 }).catch(() => {});
    }
  } finally {
    await page.close();
  }
}

module.exports = { startViteServer, warmUp };
