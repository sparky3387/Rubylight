import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vite';
import { svelte } from '@sveltejs/vite-plugin-svelte';

// The standalone browser workstation bundle (docs/designs/32-workstation-mode.md, §§3–4):
// built separately from the admin console, /play/ and /guest/ into dist/work, which the host
// serves under /work/ with explicit workstation authorization and its own CSP.
const web = fileURLToPath(new URL('.', import.meta.url));

export default defineConfig({
  root: fileURLToPath(new URL('./work', import.meta.url)),
  base: '/work/',
  plugins: [svelte({ configFile: `${web}svelte.config.js` })],
  build: {
    outDir: fileURLToPath(new URL('./dist/work', import.meta.url)),
    emptyOutDir: true,
    assetsDir: 'assets',
    sourcemap: false,
    target: 'es2022',
  },
});
