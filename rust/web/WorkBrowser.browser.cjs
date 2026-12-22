// Playwright browser tests for standalone Browser Workstation (/work/) live UX (Wave 19B + 19B-Fix).
// Verifies auth validation & isolation (M8), immediate pre-mount & real native Chromium WebRTC track
// binding (B1), generation-boundary clipboard/upload isolation (B2), production CSP image copy &
// JPEG/WebP->PNG transcode (H3), blur key-release (H4), revocation modal clearing (H6), authoritative
// display/presentation sync (H7/H8), pagination (M4), and 390px/768px toolbar & toast clearance (M7).
const assert = require('node:assert/strict');
const { createHash } = require('node:crypto');
const { before, after, test } = require('node:test');
const { startViteServer, warmUp } = require('./browser-warmup.cjs');
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');

const VALID_AUTH_CODE = 'w'.repeat(64);
// Exact production CSP from rust/host/web/src/web/webrtc_routes.rs:370 (used by work_browser.rs:78).
const PRODUCTION_WORK_CSP =
  "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; connect-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'";

let server, browser, base;

before(async () => {
  ({ server, base } = await startViteServer(__dirname));
  browser = await chromium.launch({
    headless: true,
    ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}),
  });
  await warmUp(browser, base, ['/work/']);
});

after(async () => {
  await browser?.close();
  await server?.close();
});

async function setupWorkMock(page, options = {}) {
  await page.addInitScript((opts) => {
    window.__workMock = {
      wsSent: [],
      controlSentByGen: {},
      inputSent: [],
      controlSent: [],
      audioTracks: [],
      clipboardReads: 0,
      clipboardWrites: [],
      clipboardImageBlobs: [],
      deferClipboardRead: false,
      resolveDeferredClipboardRead: null,
      deferUploadComplete: false,
      pendingUploads: [],
      deliverSignal: null,
      deliverControl: null,
      pc: null,
      ws: null,
      withholdEndAck: Boolean(opts.withholdEndAck),
      sendAudienceOnEnd: Boolean(opts.sendAudienceOnEnd),
      offerPayloads: {},
      currentGen: opts.generation || 7,
      cspViolations: [],
    };

    window.addEventListener('securitypolicyviolation', (ev) => {
      window.__workMock.cspViolations.push({
        blockedURI: ev.blockedURI,
        violatedDirective: ev.violatedDirective,
      });
    });

    // Spy on navigator.clipboard to verify zero silent background reads & direct Blob writes.
    const clip = {
      readText: async () => {
        window.__workMock.clipboardReads += 1;
        if (window.__workMock.deferClipboardRead) {
          return await new Promise((resolve) => {
            window.__workMock.resolveDeferredClipboardRead = resolve;
          });
        }
        return 'Browser clipboard snippet';
      },
      writeText: async (text) => {
        window.__workMock.clipboardWrites.push(text);
      },
      read: async () => {
        window.__workMock.clipboardReads += 1;
        return [];
      },
      write: async (items) => {
        for (const item of items || []) {
          if (item && typeof item.getType === 'function' && item.types?.includes('image/png')) {
            const blob = await item.getType('image/png');
            window.__workMock.clipboardImageBlobs.push({ type: blob.type, size: blob.size });
          }
        }
      },
    };
    try {
      Object.defineProperty(navigator, 'clipboard', { value: clip, configurable: true });
    } catch {
      // Ignore if non-configurable.
    }
    if (typeof window.ClipboardItem === 'undefined') {
      window.ClipboardItem = class MockClipboardItem {
        constructor(items) {
          this._items = items;
          this.types = Object.keys(items);
        }
        async getType(type) {
          return this._items[type];
        }
      };
    }

    async function sha256Hex(bytes) {
      const digest = await crypto.subtle.digest('SHA-256', bytes);
      return Array.from(new Uint8Array(digest))
        .map((b) => b.toString(16).padStart(2, '0'))
        .join('');
    }

    class MockDataChannel extends EventTarget {
      constructor(label, init, gen) {
        super();
        this.label = label;
        this.options = init || {};
        this.ordered = this.options.ordered ?? true;
        this.maxRetransmits = this.options.maxRetransmits ?? null;
        this.maxPacketLifeTime = this.options.maxPacketLifeTime ?? null;
        this.readyState = 'open';
        this.bufferedAmount = 0;
        this.bufferedAmountLowThreshold = 0;
        this.onmessage = null;
        this.onclose = null;
        this.onerror = null;
        this.gen = gen;
        this.uploadBuffers = new Map();
      }
      send(data) {
        if (this.label === 'input') {
          window.__workMock.inputSent.push(JSON.parse(data));
          return;
        }
        if (this.label === 'work-control') {
          const parsed = JSON.parse(data);
          window.__workMock.controlSent.push(parsed);
          if (!window.__workMock.controlSentByGen[this.gen]) {
            window.__workMock.controlSentByGen[this.gen] = [];
          }
          window.__workMock.controlSentByGen[this.gen].push(parsed);

          if (parsed.type === 'clipboard_write' || parsed.type === 'clipboard_write_image') {
            setTimeout(() => this.deliver({ type: 'clipboard_written' }), 5);
          } else if (parsed.type === 'clipboard_read') {
            setTimeout(() => this.deliver({ type: 'clipboard-text', text: 'Workstation copied text' }), 5);
          } else if (parsed.type === 'clipboard_read_image') {
            const tinyPng = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+ip1sAAAAASUVORK5CYII=';
            setTimeout(() => this.deliver({ type: 'clipboard-image', mime: 'image/png', data: tinyPng }), 5);
          } else if (parsed.type === 'files_list_shares') {
            setTimeout(
              () =>
                this.deliver({
                  type: 'files-shares',
                  policy_revision: 1,
                  shared_folders: [
                    { id: 1, name: 'Projects', read_only: false },
                    { id: 2, name: 'Reports', read_only: true },
                  ],
                }),
              5,
            );
          } else if (parsed.type === 'files_list') {
            let entries;
            let next_cursor;
            if (parsed.path === 'docs') {
              entries = [{ name: 'spec.txt', path: 'docs/spec.txt', kind: 'file', size: 11 }];
            } else if (parsed.cursor === 'cursor-2') {
              entries = [{ name: 'changelog.md', path: 'changelog.md', kind: 'file', size: 24 }];
            } else {
              entries = [
                { name: 'docs', path: 'docs', kind: 'directory', size: 0 },
                { name: 'readme.txt', path: 'readme.txt', kind: 'file', size: 12 },
              ];
              next_cursor = 'cursor-2';
            }
            setTimeout(
              () =>
                this.deliver({
                  type: 'files-list',
                  share_id: parsed.share_id,
                  path: parsed.path || '',
                  entries,
                  ...(next_cursor ? { next_cursor } : {}),
                }),
              5,
            );
          } else if (parsed.type === 'file_download_request') {
            const tid = parsed.transfer_id;
            const rawText = 'hello work!';
            const bytes = new TextEncoder().encode(rawText);
            const b64 = btoa(rawText);
            void sha256Hex(bytes).then((sha256) => {
              this.deliver({
                type: 'file_download_start',
                transfer_id: tid,
                name: parsed.name || 'file.txt',
                mime: 'text/plain',
                size: bytes.byteLength,
                chunk_size: 16384,
                sha256,
              });
              this.deliver({
                type: 'file_download_chunk',
                transfer_id: tid,
                seq: 0,
                offset: 0,
                byte_length: bytes.byteLength,
                data: b64,
              });
              this.deliver({
                type: 'file_download_end',
                transfer_id: tid,
                total_bytes: bytes.byteLength,
                total_chunks: 1,
                sha256,
              });
            });
          } else if (parsed.type === 'file_offer_accept') {
            const tid = parsed.transfer_id;
            const offerMeta = window.__workMock.offerPayloads[tid] || { name: 'offered.txt', text: 'offered work' };
            const bytes = new TextEncoder().encode(offerMeta.text);
            const b64 = btoa(offerMeta.text);
            void sha256Hex(bytes).then((sha256) => {
              this.deliver({
                type: 'file_download_start',
                transfer_id: tid,
                name: offerMeta.name,
                size: bytes.byteLength,
                chunk_size: 16384,
                sha256,
              });
              this.deliver({
                type: 'file_download_chunk',
                transfer_id: tid,
                seq: 0,
                offset: 0,
                byte_length: bytes.byteLength,
                data: b64,
              });
              this.deliver({
                type: 'file_download_end',
                transfer_id: tid,
                total_bytes: bytes.byteLength,
                total_chunks: 1,
                sha256,
              });
            });
          } else if (parsed.type === 'file_transfer_start') {
            this.uploadBuffers.set(parsed.transfer_id, { size: parsed.size });
          } else if (parsed.type === 'file_transfer_end') {
            const finish = () => {
              this.deliver({
                type: 'file_transfer_complete',
                transfer_id: parsed.transfer_id,
                total_bytes: parsed.total_bytes,
                sha256: parsed.sha256,
              });
            };
            if (window.__workMock.deferUploadComplete) {
              window.__workMock.pendingUploads.push({ transferId: parsed.transfer_id, finish });
            } else {
              setTimeout(finish, 5);
            }
          }
        }
      }
      close() {
        if (this.readyState === 'closed') return;
        this.readyState = 'closed';
        this.onclose?.();
        this.dispatchEvent(new Event('close'));
      }
      deliver(msg) {
        if (this.readyState !== 'open') return;
        this.onmessage?.({ data: JSON.stringify(msg) });
      }
    }

    class MockWebSocket {
      constructor(url, protocols) {
        this.url = url;
        this.protocols = Array.isArray(protocols) ? protocols : [protocols];
        this.protocol = this.protocols[0] || '';
        this.readyState = 1;
        this.gen = window.__workMock.currentGen;
        window.__workMock.ws = this;
        window.__workMock.deliverSignal = (msg) => {
          this.onmessage?.({ data: JSON.stringify({ version: 2, ...msg }) });
        };
        setTimeout(() => this.onopen?.(), 5);
      }
      send(raw) {
        const msg = JSON.parse(raw);
        window.__workMock.wsSent.push(msg);
        if (msg.type === 'work-authenticate') {
          this.gen = msg.generation;
          window.__workMock.currentGen = msg.generation;
          setTimeout(() => {
            this.onmessage?.({
              data: JSON.stringify({
                version: 2,
                type: 'work-authenticated',
                generation: msg.generation,
                visit: 42,
                audience: opts.audience || [],
              }),
            });
          }, 5);
        } else if (msg.type === 'work-attach') {
          setTimeout(() => {
            this.onmessage?.({
              data: JSON.stringify({ version: 2, type: 'offer', sdp: 'v=0\r\ns=mock-work\r\n' }),
            });
          }, 5);
        } else if (msg.type === 'work-switch-presentation') {
          setTimeout(() => {
            this.onmessage?.({
              data: JSON.stringify({
                version: 2,
                type: 'presentation-changed',
                generation: msg.generation,
                presentation_id: msg.presentation_id,
              }),
            });
          }, 5);
        } else if (msg.type === 'work-configure-display') {
          setTimeout(() => {
            this.onmessage?.({
              data: JSON.stringify({
                version: 2,
                type: 'display-changed',
                display_id: msg.display_id,
                displays: [
                  {
                    id: msg.display_id,
                    label: 'Primary Work',
                    width: msg.width,
                    height: msg.height,
                    scale_percent: msg.scale_percent,
                    orientation: msg.orientation,
                    primary: true,
                  },
                ],
              }),
            });
          }, 5);
        } else if (msg.type === 'work-end-session') {
          if (window.__workMock.sendAudienceOnEnd) {
            setTimeout(() => {
              this.onmessage?.({ data: JSON.stringify({ version: 2, type: 'audience-updated', audience: [] }) });
            }, 10);
          }
          if (!window.__workMock.withholdEndAck) {
            setTimeout(() => {
              this.onmessage?.({ data: JSON.stringify({ version: 2, type: 'workstation-ended' }) });
            }, 5);
          } else {
            setTimeout(() => {
              this.close();
            }, 60);
          }
        } else if (msg.type === 'work-restart-session') {
          setTimeout(() => {
            this.onmessage?.({ data: JSON.stringify({ version: 2, type: 'workstation-restarting' }) });
          }, 5);
        }
      }
      close() {
        this.readyState = 3;
        this.onclose?.({ reason: '' });
      }
    }

    class MockPeerConnection {
      constructor() {
        this.connectionState = 'connected';
        this.iceConnectionState = 'connected';
        this.channels = [];
        window.__workMock.pc = this;
      }
      createDataChannel(label, init) {
        const ch = new MockDataChannel(label, init, window.__workMock.currentGen);
        this.channels.push(ch);
        return ch;
      }
      async setRemoteDescription() {
        // B1: Deliver BOTH video track AND work-audio track SYNCHRONOUSLY before connect() resolves
        // and BEFORE <video>/<audio> mount (zero artificial 15ms delay!).
        const canvas = document.createElement('canvas');
        canvas.width = 640;
        canvas.height = 360;
        const ctx = canvas.getContext('2d');
        if (ctx) {
          ctx.fillStyle = '#182230';
          ctx.fillRect(0, 0, 640, 360);
          ctx.fillStyle = '#ce1e49';
          ctx.fillRect(24, 24, 240, 32);
        }
        const vStream = canvas.captureStream ? canvas.captureStream(1) : null;
        const vTrack = vStream?.getVideoTracks?.()[0];
        if (vTrack) this.ontrack?.({ track: vTrack, streams: [vStream] });

        try {
          const ac = new AudioContext();
          const dest = ac.createMediaStreamDestination();
          const realAudioTrack = dest.stream.getAudioTracks()[0];
          if (realAudioTrack) {
            window.__workMock.audioTracks.push(realAudioTrack);
            this.ontrack?.({ track: realAudioTrack, streams: [{ id: 'work-audio' }] });
          }
        } catch {
          // AudioContext unavailable.
        }

        // Host opens single ordered work-control datachannel and sends work-ready.
        const hostControl = new MockDataChannel('work-control', { ordered: true }, window.__workMock.currentGen);
        window.__workMock.deliverControl = (msg) => hostControl.deliver(msg);
        this.ondatachannel?.({ channel: hostControl });
        hostControl.deliver({ type: 'work-ready' });
      }
      async createAnswer() {
        return { type: 'answer', sdp: 'v=0\r\ns=mock-answer\r\n' };
      }
      async setLocalDescription() {}
      async addIceCandidate() {}
      async getStats() {
        return new Map();
      }
      close() {
        this.connectionState = 'closed';
        this.iceConnectionState = 'closed';
      }
    }

    window.WebSocket = MockWebSocket;
    window.RTCPeerConnection = MockPeerConnection;
  }, options);

  let authCount = 0;
  await page.route('**/*', async (route) => {
    const req = route.request();
    const url = new URL(req.url());
    assert.equal(url.origin, base, 'must never contact external host');
    if (url.pathname === '/work/auth') {
      assert.equal(req.method(), 'POST');
      const generation = (options.generation || 7) + authCount;
      authCount += 1;
      return route.fulfill({
        status: 200,
        json: {
          grant_token: `work-grant-live-${generation}`,
          expires_at_ms: Date.now() + 600_000,
          host_name: 'Studio PC',
          generation,
          role: 'controller',
          device_name: 'Browser Workstation',
          path: 'lan',
          permissions: {
            control: true,
            clipboard_read: true,
            clipboard_write: true,
            clipboard_image: true,
            files_read: true,
            files_write: true,
            playback: true,
            microphone: false,
            handoff: true,
            manage_audience: true,
            restart_workstation: true,
            end_workstation: true,
          },
          displays: [
            { id: 'd1', label: 'Primary Work', width: 2560, height: 1440, scale_percent: 125, orientation: 0, primary: true },
          ],
          presentations: [
            { id: 'apps', kind: 'apps', label: 'Shared applications' },
            { id: 'app-1', kind: 'single_app', label: 'Visual Studio Code' },
            { id: 'desktop', kind: 'desktop', label: 'Full workstation desktop' },
          ],
          active_display_id: 'd1',
          active_presentation_id: options.initialPresentationId || 'apps',
          audience: options.audience || [],
          affected_apps: ['Code.exe', 'WindowsTerminal.exe'],
          shared_folders: [
            { id: 1, name: 'Projects', read_only: false },
            { id: 2, name: 'Reports', read_only: true },
          ],
        },
      });
    }
    if (options.applyProductionCsp && (url.pathname === '/work/' || url.pathname === '/work/index.html')) {
      const response = await route.fetch();
      const headers = { ...response.headers(), 'content-security-policy': PRODUCTION_WORK_CSP };
      return route.fulfill({ response, headers });
    }
    return route.continue();
  });
}

test('Browser /work/ binds pre-mount video & audio tracks, enforces auth/clipboard/files/display/presentation contracts, and clears dialogs on revoke', async (t) => {
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', (err) => errors.push(err.message));
  t.after(async () => {
    await page.close();
    assert.deepEqual(errors, []);
  });

  await setupWorkMock(page, {
    audience: [
      { id: 'm1', name: 'Browser Workstation', role: 'controller', path: 'lan' },
      { id: 'm2', name: 'Review iPad', role: 'viewer', path: 'wan', presentation: 'apps' },
    ],
  });

  await page.goto(`${base}/work/`);
  await page.getByRole('heading', { name: 'Authorize browser workstation' }).waitFor();

  // M8: Short authorization code shows inline validation and keeps submit disabled.
  await page.getByLabel('Workstation authorization code').fill('WORK-9988-7766');
  await page.getByText(/must be exactly 64 bytes/i).waitFor();
  assert.equal(await page.getByRole('button', { name: 'Authorize and attach' }).isDisabled(), true);

  await page.getByLabel('Workstation authorization code').fill(VALID_AUTH_CODE);
  await page.getByRole('button', { name: 'Authorize and attach' }).click();

  const toolbar = page.getByRole('toolbar', { name: 'Workstation controls' });
  await toolbar.waitFor();

  // B1: Pre-mount synchronous tracks MUST be bound to BOTH <video>.srcObject AND <audio>.srcObject!
  const mediaBound = await page.evaluate(() => {
    const v = document.querySelector('video');
    const a = document.querySelector('audio');
    return {
      videoBound: Boolean(v && v.srcObject && v.srcObject.getVideoTracks().length > 0),
      audioBound: Boolean(a && a.srcObject && a.srcObject.getAudioTracks().length > 0),
    };
  });
  assert.equal(mediaBound.videoBound, true, '<video>.srcObject must have live video track even when ontrack fired pre-mount');
  assert.equal(mediaBound.audioBound, true, '<audio>.srcObject must have live work-audio track even when ontrack fired pre-mount');

  // Verify zero backdrop-filter blur anywhere on /work/.
  const hasBlur = await page.evaluate(() =>
    [...document.querySelectorAll('*')].some((el) => getComputedStyle(el).backdropFilter !== 'none'),
  );
  assert.equal(hasBlur, false, 'zero stream-time backdrop-filter blur on /work/');

  // H4: Surface starts focused -> badge honestly reports 'Input captured'; clicking Release input switches to 'Local input'.
  await toolbar.getByText('Input captured').waitFor();
  await toolbar.getByRole('button', { name: /Release input/ }).click();
  await toolbar.getByText('Local input').waitFor();

  const volSlider = toolbar.getByRole('slider', { name: 'Workstation audio volume' });
  await volSlider.fill('40');
  await toolbar.getByText('40%').waitFor();

  // H8: Switching presentation waits for authoritative presentation-changed; desktop confirmation sends disconnect_viewers: true.
  const presSelect = toolbar.getByLabel('Presentation mode');
  await presSelect.selectOption('app-1');
  await page.waitForFunction(() => document.querySelector('select[aria-label="Presentation mode"]')?.value === 'app-1');
  await presSelect.selectOption('desktop');
  const dialog = page.getByRole('dialog');
  await dialog.getByText('Switch to full workstation desktop?').waitFor();
  await dialog.getByRole('button', { name: 'Cancel' }).click();
  assert.equal(await presSelect.inputValue(), 'app-1', 'cancelling reverts select to app-1');

  await presSelect.selectOption('desktop');
  await dialog.getByRole('button', { name: /Disconnect viewers & switch to desktop/ }).click();
  await toolbar.getByText('Sharing desktop').waitFor();
  const desktopSwitchMsg = await page.evaluate(() =>
    window.__workMock.wsSent.find((m) => m.type === 'work-switch-presentation' && m.presentation_id === 'desktop'),
  );
  assert.equal(desktopSwitchMsg.disconnect_viewers, true);

  // H7: Single-panel Display settings drawer supports 1% scale increments, auto-swaps orientation dims, and awaits display-changed.
  assert.equal(await toolbar.getByRole('button', { name: /Microphone/ }).count(), 0);
  await toolbar.getByRole('button', { name: /2560×1440/ }).click();
  const displayDrawer = page.getByRole('complementary', { name: 'Display settings' });
  await displayDrawer.waitFor();
  await displayDrawer.getByRole('button', { name: '150%' }).click();
  await displayDrawer.getByRole('button', { name: 'Apply display' }).click();
  await displayDrawer.waitFor({ state: 'detached' });
  const displayMsg = await page.evaluate(() =>
    window.__workMock.wsSent.find((m) => m.type === 'work-configure-display'),
  );
  assert.equal(displayMsg.scale_percent, 150);

  // Clipboard drawer: zero silent background reads on open; explicit send & fetch text + image.
  await toolbar.getByRole('button', { name: /Clipboard/ }).click();
  const clipDrawer = page.getByRole('complementary', { name: 'Clipboard' });
  await clipDrawer.waitFor();
  assert.equal(await page.evaluate(() => window.__workMock.clipboardReads), 0, 'zero silent clipboard reads');

  await clipDrawer.getByPlaceholder(/Type or press Ctrl\+V/).fill('Hello isolated desktop');
  await clipDrawer.getByRole('button', { name: 'Send text' }).click();
  await clipDrawer.getByText(/Sent 22 characters/).waitFor();
  await clipDrawer.getByRole('button', { name: 'Get workstation text' }).click();
  await clipDrawer.getByText('Workstation copied text').waitFor();
  await clipDrawer.getByRole('button', { name: 'Get workstation image' }).click();
  await clipDrawer.getByAltText('Workstation clipboard preview').waitFor();

  // M4 + H1: Files drawer browse, pagination via Load more, subdir download, verified upload, and read-only lock.
  await toolbar.getByRole('button', { name: /Files/ }).click();
  const filesDrawer = page.getByRole('complementary', { name: /Files & shared folders/ });
  await filesDrawer.waitFor();
  await filesDrawer.getByText('readme.txt').waitFor();
  await filesDrawer.getByRole('button', { name: 'Load more' }).click();
  await filesDrawer.getByText('changelog.md').waitFor();

  await filesDrawer.getByRole('button', { name: /docs/ }).click();
  await filesDrawer.getByText('spec.txt').waitFor();
  await filesDrawer.getByRole('button', { name: 'Download' }).click();
  await filesDrawer.getByText('Completed').waitFor();
  await filesDrawer.getByRole('link', { name: 'Save file' }).waitFor();

  await filesDrawer.locator('input[type="file"]').setInputFiles({
    name: 'notes.md',
    mimeType: 'text/markdown',
    buffer: Buffer.from('# Workstation notes'),
  });
  await filesDrawer.getByText('notes.md').waitFor();
  await page.getByText(/Verified and saved "notes\.md"/).waitFor();

  await filesDrawer.getByRole('tab', { name: /Reports/ }).click();
  await filesDrawer.getByText(/Reports is read-only/i).waitFor();

  // H6: Open End workstation confirmation dialog, then revoke -> dialog & notice MUST clear immediately!
  await toolbar.getByRole('button', { name: 'End workstation' }).click();
  await dialog.getByText('End workstation session?').waitFor();
  await dialog.getByText('Code.exe').waitFor();

  await page.evaluate(() => window.__workMock.deliverSignal({ type: 'revoked', message: 'Access revoked by owner.' }));
  await page.getByRole('heading', { name: 'Disconnected from workstation' }).waitFor();
  await page.getByText('Access revoked by owner.').waitFor();
  assert.equal(await page.locator('video').count(), 0);
  assert.equal(await page.getByRole('dialog').count(), 0, 'open End dialog must clear immediately on revocation');
  assert.equal(await page.locator('.live-notice').count(), 0, 'stale notices must clear immediately on revocation');
});

test('B1: Real native Chromium WebRTC loopback binds BOTH <video>.srcObject and <audio>.srcObject', async (t) => {
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  page.setDefaultTimeout(12000);
  const errors = [];
  page.on('pageerror', (err) => errors.push(err.message));
  t.after(async () => {
    await page.close();
    assert.deepEqual(errors, []);
  });

  // Uses Chromium's REAL native RTCPeerConnection (NOT mocked!) paired with a local peer over an in-page bridge WebSocket.
  await page.addInitScript(() => {
    class NativeLoopbackWebSocket {
      constructor(url, protocols) {
        this.url = url;
        this.protocols = Array.isArray(protocols) ? protocols : [protocols];
        this.protocol = this.protocols[0] || '';
        this.readyState = 1;
        this.hostPc = null;
        setTimeout(() => this.onopen?.(), 5);
      }
      send(raw) {
        const msg = JSON.parse(raw);
        if (msg.type === 'work-authenticate') {
          setTimeout(() => {
            this.onmessage?.({
              data: JSON.stringify({ version: 2, type: 'work-authenticated', generation: msg.generation, visit: 99, audience: [] }),
            });
          }, 5);
        } else if (msg.type === 'work-attach') {
          void this.createNativeHostOffer();
        } else if (msg.type === 'answer' && this.hostPc) {
          void this.hostPc.setRemoteDescription({ type: 'answer', sdp: msg.sdp });
        } else if (msg.type === 'ice-candidate' && this.hostPc && msg.candidate) {
          void this.hostPc.addIceCandidate(msg.candidate).catch(() => {});
        }
      }
      async createNativeHostOffer() {
        const hostPc = new RTCPeerConnection();
        this.hostPc = hostPc;
        hostPc.onicecandidate = (ev) => {
          if (ev.candidate) {
            this.onmessage?.({ data: JSON.stringify({ version: 2, type: 'ice-candidate', candidate: ev.candidate }) });
          }
        };

        const canvas = document.createElement('canvas');
        canvas.width = 320;
        canvas.height = 180;
        const ctx = canvas.getContext('2d');
        if (ctx) {
          ctx.fillStyle = '#204060';
          ctx.fillRect(0, 0, 320, 180);
        }
        const videoStream = canvas.captureStream(5);
        for (const track of videoStream.getVideoTracks()) {
          hostPc.addTrack(track, videoStream);
        }

        const ac = new AudioContext();
        const osc = ac.createOscillator();
        const dest = ac.createMediaStreamDestination();
        osc.connect(dest);
        osc.start();
        for (const track of dest.stream.getAudioTracks()) {
          hostPc.addTrack(track, dest.stream);
        }

        const dc = hostPc.createDataChannel('work-control', { ordered: true });
        dc.onopen = () => dc.send(JSON.stringify({ type: 'work-ready' }));

        const offer = await hostPc.createOffer();
        await hostPc.setLocalDescription(offer);
        // Rewrite audio msid to exact host `work-audio` identity (`rust/host/webrtc/src/workstation.rs`).
        const lines = offer.sdp.split('\r\n');
        let inAudio = false;
        const rewritten = lines.map((line) => {
          if (line.startsWith('m=')) inAudio = line.startsWith('m=audio ');
          if (inAudio && line.startsWith('a=msid:')) return 'a=msid:work-audio work-audio';
          return line;
        }).join('\r\n');
        this.onmessage?.({ data: JSON.stringify({ version: 2, type: 'offer', sdp: rewritten }) });
      }
      close() {
        this.readyState = 3;
        this.hostPc?.close();
        this.onclose?.({ reason: '' });
      }
    }
    window.WebSocket = NativeLoopbackWebSocket;
  });

  await page.route('**/*', async (route) => {
    const url = new URL(route.request().url());
    if (url.pathname === '/work/auth') {
      return route.fulfill({
        status: 200,
        json: {
          grant_token: 'native-webrtc-grant',
          expires_at_ms: Date.now() + 600_000,
          host_name: 'Native WebRTC Host',
          generation: 11,
          role: 'controller',
          device_name: 'Chromium Native',
          path: 'lan',
          permissions: { control: true, playback: true },
          displays: [{ id: 'd1', label: 'Primary', width: 1280, height: 720, primary: true }],
          presentations: [{ id: 'apps', kind: 'apps', label: 'Shared applications' }],
          active_display_id: 'd1',
          active_presentation_id: 'apps',
        },
      });
    }
    return route.continue();
  });

  await page.goto(`${base}/work/`);
  await page.getByLabel('Workstation authorization code').fill(VALID_AUTH_CODE);
  await page.getByRole('button', { name: 'Authorize and attach' }).click();
  await page.getByRole('toolbar', { name: 'Workstation controls' }).waitFor();

  await page.waitForFunction(() => {
    const v = document.querySelector('video');
    const a = document.querySelector('audio');
    return Boolean(
      v && v.srcObject && v.srcObject.getVideoTracks().length > 0 &&
      a && a.srcObject && a.srcObject.getAudioTracks().length > 0,
    );
  });
  const state = await page.evaluate(() => {
    const v = document.querySelector('video');
    const a = document.querySelector('audio');
    return {
      videoTracks: v?.srcObject?.getVideoTracks().length ?? 0,
      audioTracks: a?.srcObject?.getAudioTracks().length ?? 0,
    };
  });
  assert.ok(state.videoTracks >= 1, 'native Chromium WebRTC video track must bind to <video>.srcObject');
  assert.ok(state.audioTracks >= 1, 'native Chromium WebRTC work-audio track must bind to <audio>.srcObject');
});

test('B2: Generation 7 -> disconnect -> Generation 8 blocks in-flight clipboard read and multi-file upload from leaking', async (t) => {
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', (err) => errors.push(err.message));
  t.after(async () => {
    await page.close();
    assert.deepEqual(errors, []);
  });

  await setupWorkMock(page, { generation: 7 });
  await page.goto(`${base}/work/`);
  await page.getByLabel('Workstation authorization code').fill(VALID_AUTH_CODE);
  await page.getByRole('button', { name: 'Authorize and attach' }).click();
  const toolbar = page.getByRole('toolbar', { name: 'Workstation controls' });
  await toolbar.getByText('Gen 7').waitFor();

  // Defer clipboard readText AND upload completion on Gen 7.
  await page.evaluate(() => {
    window.__workMock.deferClipboardRead = true;
    window.__workMock.deferUploadComplete = true;
  });

  // Start in-flight browser clipboard read on Gen 7.
  await toolbar.getByRole('button', { name: /Clipboard/ }).click();
  const clipDrawer = page.getByRole('complementary', { name: 'Clipboard' });
  await clipDrawer.getByRole('button', { name: 'Paste browser text' }).click();
  await page.waitForFunction(() => typeof window.__workMock.resolveDeferredClipboardRead === 'function');

  // Start in-flight multi-file upload on Gen 7 (file1 waits on host complete, file2 queued in loop).
  await toolbar.getByRole('button', { name: /Files/ }).click();
  const filesDrawer = page.getByRole('complementary', { name: /Files & shared folders/ });
  await filesDrawer.locator('input[type="file"]').setInputFiles([
    { name: 'gen7-secret-1.txt', mimeType: 'text/plain', buffer: Buffer.from('GEN7_SECRET_ONE') },
    { name: 'gen7-secret-2.txt', mimeType: 'text/plain', buffer: Buffer.from('GEN7_SECRET_TWO') },
  ]);
  await page.waitForFunction(() => window.__workMock.pendingUploads.length >= 1);

  // Disconnect Gen 7 and attach Gen 8 BEFORE Gen 7 promises resolve!
  await toolbar.getByRole('button', { name: 'Disconnect' }).click();
  await page.getByRole('button', { name: /Authorize again/i }).click();
  await page.getByLabel('Workstation authorization code').fill(VALID_AUTH_CODE);
  await page.getByRole('button', { name: 'Authorize and attach' }).click();
  await toolbar.getByText('Gen 8').waitFor();

  // Now resolve Gen 7's stale clipboard promise and upload completion!
  await page.evaluate(() => {
    window.__workMock.resolveDeferredClipboardRead?.('GEN7_SECRET_CLIPBOARD');
    for (const u of window.__workMock.pendingUploads) u.finish();
  });
  await page.waitForTimeout(80);

  // Assert ZERO Gen 7 bytes, clipboard writes, or file2 uploads leaked into Gen 8!
  const gen8Sent = await page.evaluate(() => window.__workMock.controlSentByGen[8] || []);
  assert.equal(
    gen8Sent.some((m) => m.type === 'clipboard_write' || JSON.stringify(m).includes('GEN7_SECRET')),
    false,
    'zero Gen 7 clipboard bytes or file payloads may leak into Gen 8 control channel',
  );
  assert.equal(
    gen8Sent.some((m) => m.type === 'file_transfer_start' && /gen7-secret/i.test(m.name || '')),
    false,
    'Gen 7 multi-file batch must NEVER upload remaining files into Gen 8',
  );
  await toolbar.getByRole('button', { name: /Files/ }).click();
  const filesText = await page.getByRole('complementary', { name: /Files & shared folders/ }).innerText();
  assert.equal(/gen7-secret/i.test(filesText), false, 'zero Gen 7 filenames may appear in Gen 8 Files UI');
});

test('H3: Production CSP allows Copy image without fetch(data:) violation and transcodes JPEG to PNG', async (t) => {
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', (err) => errors.push(err.message));
  t.after(async () => {
    await page.close();
    assert.deepEqual(errors, []);
  });

  await setupWorkMock(page, { applyProductionCsp: true });
  await page.goto(`${base}/work/`);
  await page.getByLabel('Workstation authorization code').fill(VALID_AUTH_CODE);
  await page.getByRole('button', { name: 'Authorize and attach' }).click();

  const toolbar = page.getByRole('toolbar', { name: 'Workstation controls' });
  await toolbar.getByRole('button', { name: /Clipboard/ }).click();
  const clipDrawer = page.getByRole('complementary', { name: 'Clipboard' });

  // Fetch PNG image from host and click Copy image under real production CSP!
  await clipDrawer.getByRole('button', { name: 'Get workstation image' }).click();
  await clipDrawer.getByAltText('Workstation clipboard preview').waitFor();
  await clipDrawer.getByRole('button', { name: 'Copy image' }).click();
  await clipDrawer.getByText(/Copied workstation image to local clipboard/i).waitFor();

  const copyResult = await page.evaluate(() => ({
    blobs: window.__workMock.clipboardImageBlobs,
    violations: window.__workMock.cspViolations,
  }));
  assert.equal(copyResult.violations.length, 0, 'Copy image must trigger ZERO CSP violations under production GUEST_POLICY');
  assert.equal(copyResult.blobs.length, 1);
  assert.equal(copyResult.blobs[0].type, 'image/png');
  assert.ok(copyResult.blobs[0].size >= 24);

  // Generate a real JPEG in browser, upload it via image input, and assert wire frame is transcoded to image/png!
  const jpegBase64 = await page.evaluate(async () => {
    const c = document.createElement('canvas');
    c.width = 4;
    c.height = 4;
    const ctx = c.getContext('2d');
    ctx.fillStyle = '#c81942';
    ctx.fillRect(0, 0, 4, 4);
    const blob = await new Promise((r) => c.toBlob(r, 'image/jpeg', 0.9));
    const buf = new Uint8Array(await blob.arrayBuffer());
    let bin = '';
    for (const b of buf) bin += String.fromCharCode(b);
    return btoa(bin);
  });
  await clipDrawer.locator('input[type="file"]').setInputFiles({
    name: 'photo.jpg',
    mimeType: 'image/jpeg',
    buffer: Buffer.from(jpegBase64, 'base64'),
  });
  await clipDrawer.getByText(/Sent PNG image/i).waitFor();

  const sentImgMsg = await page.evaluate(() =>
    window.__workMock.controlSent.find((m) => m.type === 'clipboard_write_image'),
  );
  assert.ok(sentImgMsg);
  assert.equal(sentImgMsg.mime, 'image/png', 'JPEG upload must transcode to image/png before sending to host');
  const rawPng = Buffer.from(sentImgMsg.data, 'base64');
  assert.deepEqual([...rawPng.subarray(0, 4)], [0x89, 0x50, 0x4e, 0x47], 'transcoded bytes must start with PNG magic');
});

test('H4: Window blur immediately releases all held keys and switches capture badge to Local input', async (t) => {
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', (err) => errors.push(err.message));
  t.after(async () => {
    await page.close();
    assert.deepEqual(errors, []);
  });

  await setupWorkMock(page);
  await page.goto(`${base}/work/`);
  await page.getByLabel('Workstation authorization code').fill(VALID_AUTH_CODE);
  await page.getByRole('button', { name: 'Authorize and attach' }).click();
  const toolbar = page.getByRole('toolbar', { name: 'Workstation controls' });
  await toolbar.getByText('Input captured').waitFor();

  // Hold KeyA and ShiftLeft on the focused video surface.
  await page.keyboard.down('ShiftLeft');
  await page.keyboard.down('KeyA');
  await page.waitForFunction(() => window.__workMock.inputSent.filter((m) => m.type === 'key' && m.down === true).length >= 2);

  // Trigger window blur: all held keys must release immediately!
  await page.evaluate(() => window.dispatchEvent(new Event('blur')));
  await toolbar.getByText('Local input').waitFor();

  const releaseState = await page.evaluate(() => ({
    keyUps: window.__workMock.inputSent.filter((m) => m.type === 'key' && m.down === false),
    releaseControl: window.__workMock.controlSent.some((m) => m.type === 'release-input'),
  }));
  assert.ok(releaseState.keyUps.length >= 2, 'blur must send key-up for every held key');
  assert.equal(releaseState.releaseControl, true, 'blur must send release-input on work-control');
});

test('M7: 768x1024 and 390x844 keep Release input & Disconnect on-screen without clipping and keep toasts clear of open drawer buttons', async (t) => {
  for (const vp of [
    { name: 'tablet-768', width: 768, height: 1024 },
    { name: 'phone-390', width: 390, height: 844 },
  ]) {
    const page = await browser.newPage({ viewport: { width: vp.width, height: vp.height } });
    page.setDefaultTimeout(10000);
    const errors = [];
    page.on('pageerror', (err) => errors.push(err.message));
    try {
      await setupWorkMock(page, { initialPresentationId: 'desktop' });
      await page.goto(`${base}/work/`);
      await page.getByLabel('Workstation authorization code').fill(VALID_AUTH_CODE);
      await page.getByRole('button', { name: 'Authorize and attach' }).click();

      const toolbar = page.getByRole('toolbar', { name: 'Workstation controls' });
      await toolbar.waitFor();
      // H8: Initial attachment directly onto "desktop" must show Sharing desktop immediately!
      await toolbar.getByText('Sharing desktop').waitFor();

      const releaseBtn = toolbar.getByRole('button', { name: /Release input/ });
      const disconnectBtn = toolbar.getByRole('button', { name: 'Disconnect' });
      const moreBtn = toolbar.getByRole('button', { name: 'More controls' });
      await releaseBtn.waitFor();
      await disconnectBtn.waitFor();
      await moreBtn.waitFor();

      const geom = await page.evaluate(() => {
        const tb = document.querySelector('[role="toolbar"]');
        const rel = [...tb.querySelectorAll('button')].find((b) => /Release input/i.test(b.textContent || ''));
        const disc = [...tb.querySelectorAll('button')].find((b) => /Disconnect/i.test(b.textContent || ''));
        return {
          pageOverflow: document.documentElement.scrollWidth > window.innerWidth,
          tbOverflow: tb.scrollWidth > tb.clientWidth + 1,
          relRect: rel.getBoundingClientRect().toJSON(),
          discRect: disc.getBoundingClientRect().toJSON(),
          vw: window.innerWidth,
          vh: window.innerHeight,
        };
      });
      assert.equal(geom.pageOverflow, false, `${vp.name}: zero page horizontal overflow`);
      assert.equal(geom.tbOverflow, false, `${vp.name}: zero toolbar horizontal scroll clipping`);
      assert.ok(geom.relRect.left >= 0 && geom.relRect.right <= geom.vw, `${vp.name}: Release input 100% on-screen`);
      assert.ok(geom.discRect.left >= 0 && geom.discRect.right <= geom.vw, `${vp.name}: Disconnect 100% on-screen`);

      // Secondary controls are cleanly reachable via More overflow menu.
      await moreBtn.click();
      const moreRegion = page.getByRole('region', { name: 'More workstation controls' });
      await moreRegion.waitFor();
      await moreRegion.getByRole('button', { name: /Audience/ }).waitFor();
      await moreRegion.getByRole('button', { name: /Diagnostics/ }).waitFor();
      await moreRegion.getByRole('button', { name: /Display:/ }).waitFor();
      await moreBtn.click();

      // Open Clipboard drawer and trigger BOTH a live notice toast AND Copy image / Save buttons!
      await toolbar.getByRole('button', { name: /Clipboard/ }).click();
      const clipDrawer = page.getByRole('complementary', { name: 'Clipboard' });
      await clipDrawer.waitFor();
      await clipDrawer.getByRole('button', { name: 'Get workstation image' }).click();
      await clipDrawer.getByRole('button', { name: 'Copy image' }).waitFor();
      await page.locator('.live-notice').waitFor();

      const clearance = await page.evaluate(() => {
        const toast = document.querySelector('.live-notice')?.getBoundingClientRect();
        const drawer = document.querySelector('.drawer-stack')?.getBoundingClientRect();
        return {
          toastTop: toast?.top ?? 9999,
          drawerBottom: drawer?.bottom ?? 0,
        };
      });
      assert.ok(
        clearance.drawerBottom <= clearance.toastTop + 1,
        `${vp.name}: open drawer bottom (${clearance.drawerBottom}) must clear live toast top (${clearance.toastTop})`,
      );
      assert.deepEqual(errors, []);
    } finally {
      await page.close();
    }
  }
});

test('Wave 19B-Fix2 H4, M4, M6: ICE disconnect/recovery focus consistency, real file_offer download + unsolicited files_entries rejection, unconfirmed End copy', async (t) => {
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 } });
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', (err) => errors.push(err.message));
  t.after(async () => {
    await page.close();
    assert.deepEqual(errors, []);
  });

  await setupWorkMock(page, { withholdEndAck: true, sendAudienceOnEnd: true });
  await page.goto(`${base}/work/`);
  await page.getByLabel('Workstation authorization code').fill(VALID_AUTH_CODE);
  await page.getByRole('button', { name: 'Authorize and attach' }).click();

  const toolbar = page.getByRole('toolbar', { name: 'Workstation controls' });
  await toolbar.getByText('Input captured').waitFor();

  // H4: Simulate ICE disconnect -> recovery -> press KeyX!
  await page.evaluate(() => {
    window.__workMock.inputSent = [];
    window.__workMock.pc.iceConnectionState = 'disconnected';
    window.__workMock.pc.oniceconnectionstatechange?.();
  });
  await toolbar.getByText('Local input').waitFor();

  await page.evaluate(() => {
    window.__workMock.pc.iceConnectionState = 'connected';
    window.__workMock.pc.connectionState = 'connected';
    window.__workMock.pc.oniceconnectionstatechange?.();
  });
  await page.getByText('Workstation connection restored.').waitFor();

  // After recovery, toolbar MUST match actual forwarding: badge is "Local input" -> KeyX MUST send ZERO key events!
  await toolbar.getByText('Local input').waitFor();
  await page.keyboard.press('KeyX');
  await page.waitForTimeout(30);
  const sentWhileLocal = await page.evaluate(() =>
    window.__workMock.inputSent.filter((m) => m.type === 'key' && m.code === 'KeyX'),
  );
  assert.equal(sentWhileLocal.length, 0, 'H4: Local input badge after ICE recovery must forward zero KeyX events');

  // Clicking the surface recaptures focus: badge becomes "Input captured" and KeyX forwards cleanly.
  await page.locator('.video-surface').click();
  await toolbar.getByText('Input captured').waitFor();
  await page.keyboard.press('KeyX');
  await page.waitForFunction(() =>
    window.__workMock.inputSent.some((m) => m.type === 'key' && m.code === 'KeyX' && m.down === true),
  );

  // M4: Open Files drawer, accept a real host-format file_offer, verify end-to-end download,
  // AND inject unsolicited files_entries asserting it does NOT replace the current folder view!
  await toolbar.getByRole('button', { name: /Files/ }).click();
  const filesDrawer = page.getByRole('complementary', { name: /Files & shared folders/ });
  await filesDrawer.getByText('readme.txt').waitFor();

  await page.evaluate(() => {
    window.__workMock.offerPayloads['offer-live-1'] = { name: 'invoice.txt', text: 'invoice-1234' };
    window.__workMock.deliverControl({
      type: 'file_offer',
      transfer_id: 'offer-live-1',
      total_bytes: 12,
      files: [{ name: 'invoice.txt', size: 12 }],
    });
    // Unsolicited files_entries must be ignored completely!
    window.__workMock.deliverControl({
      type: 'files_entries',
      share_id: 2,
      path: 'injected',
      entries: [{ name: 'spoofed.txt', path: 'injected/spoofed.txt', kind: 'file', size: 99 }],
    });
  });

  await filesDrawer.getByText('invoice.txt').waitFor();
  assert.equal(await filesDrawer.getByText('spoofed.txt').count(), 0, 'unsolicited files_entries must never replace current folder view');
  await filesDrawer.getByText('readme.txt').waitFor();

  await filesDrawer.locator('section', { hasText: 'Offered by host' }).getByRole('button', { name: 'Download' }).click();
  await filesDrawer.getByText('Completed').waitFor();
  await filesDrawer.getByRole('link', { name: 'Save file' }).waitFor();

  // M6: End workstation with withheld ack + unrelated audience-updated MUST display unconfirmed copy
  // and NEVER render "Workstation session ended" or "Session closed"!
  await toolbar.getByRole('button', { name: 'End workstation' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByText('End workstation session?').waitFor();
  await dialog.getByRole('button', { name: 'End workstation' }).click();

  await page.getByRole('heading', { name: 'Requested — disconnected locally (awaiting host confirmation)' }).waitFor();
  await page.waitForTimeout(120);
  const bodyText = await page.locator('main').innerText();
  assert.match(bodyText, /Requested — disconnected locally \(awaiting host confirmation\)/);
  assert.equal(/Workstation session ended/i.test(bodyText), false, 'M6: must never claim Workstation session ended without explicit host ack');
  assert.equal(/Session closed/i.test(bodyText), false, 'M6: must never show Session closed badge without explicit host ack');
});

test('F3-1: Emergency takeover preempts in-flight pause_agent, releases held Ctrl/Alt modifiers immediately before POST, deduplicates, and ignores stale pause response', async (t) => {
  const page = await browser.newPage({ viewport: { width: 1280, height: 800 } });
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', (err) => errors.push(err.message));
  t.after(async () => {
    await page.close();
    assert.deepEqual(errors, []);
  });

  await setupWorkMock(page);
  let resolvePausePost = null;
  let resolveTakeoverPost = null;
  const postedActions = [];
  let currentAgent = {
    active: true,
    paused: false,
    awaiting_approval: false,
    killed: false,
    hotkey: 'Ctrl+Alt+Del',
    recent_actions: [{ timestamp_ms: Date.now(), tool: 'mouse_click', summary: 'Clicked Build', outcome: 'ok' }],
  };

  await page.route('**/api/**', async (route) => {
    const req = route.request();
    const url = new URL(req.url());
    if (url.pathname === '/api/csrf-token') {
      return route.fulfill({ status: 200, json: { csrf_token: 'csrf-work-takeover' } });
    }
    if (url.pathname === '/api/workstations') {
      if (req.method() === 'GET') {
        return route.fulfill({ status: 200, json: { agent: currentAgent } });
      }
      const body = req.postDataJSON();
      postedActions.push(body.action);
      if (body.action === 'pause_agent') {
        await new Promise((resolve) => {
          resolvePausePost = resolve;
        });
        // Stale pause response arrives AFTER takeover already killed the agent (or aborted by takeover)!
        return route
          .fulfill({
            status: 200,
            json: { agent: { ...currentAgent, active: false, paused: true, killed: false } },
          })
          .catch(() => {});
      }
      if (body.action === 'takeover_agent') {
        await new Promise((resolve) => {
          resolveTakeoverPost = resolve;
        });
        currentAgent = { ...currentAgent, active: false, paused: false, killed: true };
        return route.fulfill({ status: 200, json: { agent: currentAgent } }).catch(() => {});
      }
    }
    return route.continue();
  });

  await page.goto(`${base}/work/`);
  await page.getByLabel('Workstation authorization code').fill(VALID_AUTH_CODE);
  await page.getByRole('button', { name: 'Authorize and attach' }).click();

  const agentHud = page.locator('.agent-hud');
  await agentHud.getByText(/AI AGENT ACTIVE/).waitFor();

  // Start a hanging pause_agent POST (leaves agentBusy = true).
  await agentHud.getByRole('button', { name: 'Pause' }).click();
  for (let i = 0; i < 200 && !resolvePausePost; i += 1) await page.waitForTimeout(10);
  assert.ok(resolvePausePost, 'pause_agent POST should be in flight');

  // Focus workstation surface and hold ControlLeft + AltLeft modifiers.
  await page.locator('.video-surface').click();
  await page.keyboard.down('ControlLeft');
  await page.keyboard.down('AltLeft');
  await page.waitForFunction(() => window.__workMock.inputSent.filter((m) => m.type === 'key' && m.down === true).length >= 2);
  await page.evaluate(() => {
    window.__workMock.controlSent = [];
    window.__workMock.inputSent = [];
  });

  // Trigger configured takeover alias shortcut (Ctrl+Alt+Del -> Delete) WHILE pause_agent is still in flight!
  await page.keyboard.down('Delete');
  await page.keyboard.up('Delete');
  // Rapid duplicate press while takeover is in flight must deduplicate.
  await page.keyboard.down('Escape');
  await page.keyboard.up('Escape');
  await page.keyboard.up('AltLeft');
  await page.keyboard.up('ControlLeft');

  for (let i = 0; i < 200 && !resolveTakeoverPost; i += 1) await page.waitForTimeout(10);
  assert.ok(resolveTakeoverPost, 'takeover_agent POST must preempt in-flight pause_agent');

  // BEFORE takeover POST even resolves, held Ctrl/Alt modifiers MUST already be released synchronously!
  const releasedBeforeReply = await page.evaluate(() => ({
    keyUps: window.__workMock.inputSent.filter((m) => m.type === 'key' && m.down === false),
    hasReleaseControl: window.__workMock.controlSent.some((m) => m.type === 'release-input'),
  }));
  assert.ok(releasedBeforeReply.keyUps.length >= 2, 'Ctrl/Alt key-ups must be emitted immediately before POST completes');
  assert.equal(releasedBeforeReply.hasReleaseControl, true, 'release-input must be emitted immediately before POST completes');
  assert.deepEqual(postedActions, ['pause_agent', 'takeover_agent'], 'takeover must preempt pause and deduplicate second press');

  // Complete takeover first, then resolve stale pause_agent late: state MUST remain AI AGENT STOPPED!
  resolveTakeoverPost();
  await agentHud.getByText(/AI AGENT STOPPED/).waitFor();
  resolvePausePost();
  await page.waitForTimeout(80);
  await agentHud.getByText(/AI AGENT STOPPED/).waitFor();
});
