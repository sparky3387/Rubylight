// Playwright browser tests for Console Guided Workstation Setup & Provisioning (Wave 19B).
// Uses the local Vite dev server and Chromium without contacting any external host.
const assert = require('node:assert/strict');
const { before, after, test } = require('node:test');
const { startViteServer, warmUp } = require('./browser-warmup.cjs');
const { chromium } = require(process.env.PLAYWRIGHT_MODULE || 'playwright');

let server, browser, base;

const EMPTY_GRANT = {
  view: false, control: false, wan: false, terminal: false,
  clipboard_read: false, clipboard_write: false, files_read: false, files_write: false,
  playback: false, microphone: false, webcam: false, printer: false,
  usb: false, tablet: false, security_key: false, notifications: false, require_approval: false,
};

before(async () => {
  ({ server, base } = await startViteServer(__dirname));
  browser = await chromium.launch({
    headless: true,
    ...(process.env.CHROMIUM_EXECUTABLE ? { executablePath: process.env.CHROMIUM_EXECUTABLE } : {}),
  });
  await warmUp(browser, base, ['/workstations']);
});

after(async () => {
  await browser?.close();
  await server?.close();
});

function baseStatus(overrides = {}) {
  return {
    enabled: false,
    background_mode: 'workstation',
    setup_state: 'unconfigured',
    setup_message: 'Complete the checks below, add approved apps, and enable Workstation Mode.',
    capabilities: {
      security_key: true,
      wheel_input: true,
      pen_input: false,
      clipboard_image: true,
      files_download: true,
      multi_app: true,
      microphone: false,
      desktop_presentation: false,
    },
    provisioning: {
      enabled: false,
      port: 55421,
      playback: false,
      microphone: false,
      presentation_default: 'apps',
      applications: [],
      shared_folders: [],
    },
    checks: [
      { id: 'windows', state: 'pass', title: 'Windows Pro/Enterprise', detail: 'Windows 11 Pro, build 26100.' },
      { id: 'console', state: 'pass', title: 'Local sign-in', detail: 'Rubylight is running in the active physical session.' },
      {
        id: 'provider',
        state: 'blocked',
        title: 'Child sessions',
        detail: 'Windows child sessions are disabled.',
        repair: {
          id: 'enable_child_sessions',
          label: 'Enable child sessions',
          summary: 'Enables native Windows child-session support.',
          requires_elevation: true,
          requires_sign_out: true,
          automated: true,
        },
      },
      { id: 'rdp', state: 'pass', title: 'Loopback RDP', detail: 'Local TermService listener passed checks.' },
      { id: 'encoder', state: 'pass', title: 'Hardware encoder', detail: 'AMD AMF passed the host codec probe.' },
      { id: 'playback', state: 'pending', title: 'Audio routes', detail: 'Dedicated virtual output ready for verification.' },
      { id: 'clipboard', state: 'pending', title: 'Clipboard privacy', detail: 'Checks that clipboard history and cloud sync are off.' },
    ],
    access: {
      revision: 1,
      profile: 'balanced',
      activity: [],
      devices: [
        { id: 'a'.repeat(64), name: 'Work Laptop', enabled: true, grant: { ...EMPTY_GRANT, view: true, control: true, require_approval: true } },
      ],
    },
    ...overrides,
  };
}

async function openFixture(t, options = {}) {
  const page = await browser.newPage({ viewport: { width: 1440, height: 900 }, ...options.page });
  page.setDefaultTimeout(10000);
  const errors = [];
  page.on('pageerror', (err) => errors.push(err.message));
  t.after(async () => {
    await page.close();
    assert.deepEqual(errors, []);
  });

  await page.route('**/*', async (route) => {
    const req = route.request();
    const url = new URL(req.url());
    assert.equal(url.origin, base, 'must never contact an external host');
    if (!url.pathname.startsWith('/api/')) return route.continue();
    const custom = options.api?.(req.method(), url.pathname, url, req);
    if (custom) {
      return route.fulfill({ status: custom.status ?? 200, json: custom.json });
    }
    if (url.pathname === '/api/auth/status') {
      return route.fulfill({ json: { status: true, credentials_configured: true, authenticated: true } });
    }
    if (url.pathname === '/api/csrf-token') return route.fulfill({ json: { csrf_token: 'csrf-work-19b' } });
    if (url.pathname === '/api/metadata') {
      return route.fulfill({
        json: {
          version: '8.0.0', host_name: 'Studio PC', pc_address: '127.0.0.1', pc_addresses: [],
          paired_devices: 1, enable_pairing: false, warnings: [],
          encoder_status: { state: 'ready', h264: true },
          capture_status: { displays: [{ display_name: 'DISPLAY1' }], virtual_display_configured: true },
          virtual_display: { capable: true, ready: true }, audio_enabled: true, features: {},
        },
      });
    }
    if (url.pathname === '/api/clients/pending') return route.fulfill({ json: { requests: [] } });
    if (url.pathname === '/api/session/status') return route.fulfill({ json: { activeSessions: 0, appRunning: false } });
    if (url.pathname === '/api/session-guests') return route.fulfill({ json: { guests: [], waiting: [], policy: 'ask', default_permission: 'controller' } });
    if (url.pathname === '/api/rtsp/sessions') return route.fulfill({ json: { status: true, sessions: [] } });
    if (url.pathname === '/api/apps') {
      return route.fulfill({
        json: {
          apps: [
            { uuid: 'desktop', name: 'Desktop' },
            { uuid: 'steam-1', name: 'Steam Big Picture', cmd: 'steam://open/bigpicture' },
            { uuid: 'blender', name: 'Blender', cmd: '"C:\\Program Files\\Blender Foundation\\Blender\\blender.exe" --factory-startup' },
          ],
        },
      });
    }
    if (url.pathname === '/api/browse') {
      const browsePath = url.searchParams.get('path') || '';
      const browseType = url.searchParams.get('type') || 'file';
      if (browseType === 'executable') {
        if (!browsePath) {
          return route.fulfill({ json: { path: '', parent: '', entries: [{ name: 'C:\\', path: 'C:\\', type: 'directory' }] } });
        }
        return route.fulfill({
          json: {
            path: 'C:\\Program Files\\VS Code',
            parent: 'C:\\Program Files',
            entries: [{ name: 'Code.exe', path: 'C:\\Program Files\\VS Code\\Code.exe', type: 'file' }],
          },
        });
      }
      if (!browsePath) {
        return route.fulfill({ json: { path: '', parent: '', entries: [{ name: 'C:\\', path: 'C:\\', type: 'directory' }] } });
      }
      return route.fulfill({
        json: {
          path: 'C:\\Users\\Alex\\Projects',
          parent: 'C:\\Users\\Alex',
          entries: [{ name: 'Docs', path: 'C:\\Users\\Alex\\Projects\\Docs', type: 'directory' }],
        },
      });
    }
    return route.fulfill({ json: { status: true } });
  });

  return page;
}

test('Guided Workstation Setup walks through checks, repair confirmation, PathPicker apps/folders, port guard and Enable', async (t) => {
  const status = baseStatus();
  const requests = [];

  const page = await openFixture(t, {
    api: (method, pathname, _url, req) => {
      if (pathname !== '/api/workstations') return null;
      if (method === 'GET') return { json: status };
      const body = req.postDataJSON();
      requests.push(body);
      if (body.action === 'repair') {
        status.checks = status.checks.map((c) =>
          c.id === 'provider'
            ? { id: 'provider', state: 'pass', title: 'Child sessions', detail: 'Enabled; sign out to activate.' }
            : c,
        );
        status.setup_state = 'needs_sign_out';
        status.setup_message = 'Sign out and back in to activate child sessions.';
        return {
          json: {
            status,
            message: 'Enabled Windows child sessions. Sign out and back in to activate.',
            requires_sign_out: true,
          },
        };
      }
      if (body.action === 'save_setup') {
        status.provisioning = body.provisioning;
        status.enabled = body.provisioning.enabled;
        status.setup_state = body.provisioning.enabled ? 'ready' : 'unconfigured';
        status.setup_message = body.provisioning.enabled
          ? 'Workstation Mode is ready.'
          : 'Draft saved.';
        if (body.provisioning.enabled) {
          status.checks = status.checks.map((c) => ({ ...c, state: 'pass', repair: undefined }));
        }
        return { json: status };
      }
      return { status: 400, json: { error: 'Unexpected action' } };
    },
  });

  await page.goto(`${base}/workstations`);
  const main = page.getByRole('main');
  await main.getByRole('heading', { name: 'Workstation Mode setup & provisioning' }).waitFor();

  // Never show legacy banned phrases.
  const pageText = await main.innerText();
  assert.equal(/This build can.t stream a separate Windows desktop/i.test(pageText), false);
  assert.equal(/workstation-windows\.json/i.test(pageText), false);

  // Step 1: Inline repair opens confirmation dialog showing elevation & sign-out impact before applying.
  const setupSection = main.locator('#workstation-setup');
  await setupSection.getByRole('button', { name: 'Enable child sessions' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByText('Apply repair: Enable child sessions?').waitFor();
  await dialog.getByText('Administrator confirmation', { exact: true }).waitFor();
  await dialog.getByText('Windows sign-out required', { exact: true }).waitFor();
  await dialog.getByRole('button', { name: 'Apply repair' }).click();
  await main.getByText('Enabled Windows child sessions. Sign out and back in to activate.').waitFor();
  assert.deepEqual(requests[0], { action: 'repair', repair_id: 'enable_child_sessions' });

  // Step 2: Add application via PathPicker Browse + Import from Games & Apps + reorder.
  const newAppPathInput = setupSection.getByLabel('Executable path (.exe)').last();
  await newAppPathInput.fill('C:\\Tools\\script.bat');
  await setupSection.getByRole('button', { name: 'Add application' }).click();
  await setupSection.getByText(/must point to a local Windows \.exe executable/i).waitFor();

  const appComposer = setupSection.locator('.composer').first();
  await newAppPathInput.fill('');
  await appComposer.getByRole('button', { name: 'Browse' }).click();
  await appComposer.getByRole('button', { name: 'C:\\' }).click();
  await appComposer.getByRole('button', { name: /Code\.exe/ }).click();
  await setupSection.getByRole('button', { name: 'Add application' }).click();
  await setupSection.locator('ol.item-list li').first().waitFor();
  assert.equal(
    await setupSection.locator('ol.item-list li').first().getByLabel('Executable path (.exe)').inputValue(),
    'C:\\Program Files\\VS Code\\Code.exe',
  );

  await setupSection.getByRole('button', { name: 'Import from Games & Apps' }).click();
  await setupSection.getByText('Blender', { exact: true }).waitFor();
  await setupSection.getByRole('button', { name: 'Import', exact: true }).click();
  await setupSection.locator('ol.item-list li').nth(1).waitFor();
  assert.equal(
    await setupSection.locator('ol.item-list li').nth(1).getByLabel('Executable path (.exe)').inputValue(),
    'C:\\Program Files\\Blender Foundation\\Blender\\blender.exe',
  );

  // Reorder Blender up above Code.
  await setupSection.locator('ol.item-list li').nth(1).getByRole('button', { name: 'Up', exact: true }).click();

  // Step 3: Drive root C:\ is refused with safety hint; valid subfolder via PathPicker succeeds.
  const folderComposer = setupSection.locator('.composer').nth(1);
  await folderComposer.getByLabel('Folder path').fill('C:\\');
  await folderComposer.getByRole('button', { name: 'Add shared folder' }).click();
  await folderComposer.getByText(/Drive roots like C:\\ are blocked for safety/i).waitFor();

  await folderComposer.getByLabel('Folder path').fill('');
  await folderComposer.getByRole('button', { name: 'Browse' }).click();
  await folderComposer.getByRole('button', { name: 'C:\\' }).click();
  await folderComposer.getByRole('button', { name: 'Use this folder' }).click();
  await folderComposer.getByRole('button', { name: 'Add shared folder' }).click();
  await setupSection.locator('ul.item-list li').first().waitFor();
  assert.equal(
    await setupSection.locator('ul.item-list li').first().getByLabel('Folder path').inputValue(),
    'C:\\Users\\Alex\\Projects',
  );

  // Step 4: Port collision warning in 47984..=48010 disables Enable; reset to 55421 clears it.
  const portInput = setupSection.getByLabel('Dedicated Workstation TCP port');
  await portInput.fill('47991');
  await setupSection.getByRole('alert').filter({ hasText: /collides with Rubylight’s game streaming ports \(47984–48010\)/ }).waitFor();
  const enableBtn = setupSection.getByRole('button', { name: 'Enable & verify Workstation Mode' });
  assert.equal(await enableBtn.isDisabled(), true);

  // Full workstation desktop radio is disabled when capabilities.desktop_presentation is false.
  const desktopRadio = setupSection.getByRole('radio', { name: /Full workstation desktop/ });
  assert.equal(await desktopRadio.isDisabled(), true);

  await setupSection.getByRole('button', { name: 'Use 55421' }).click();
  await setupSection.getByRole('switch', { name: /^Isolated audio playback/ }).press('Space');

  // Dirty-state navigation guard blocks accidental navigation before save.
  await main.getByRole('link', { name: 'Game streaming on Home' }).click();
  await dialog.getByText('Discard unsaved workstation changes?').waitFor();
  await dialog.getByRole('button', { name: 'Cancel' }).click();

  // Enable & verify Workstation Mode sends exact save_setup contract payload.
  assert.equal(await enableBtn.isDisabled(), false);
  await enableBtn.click();
  await main.getByRole('heading', { name: 'Workstation Mode is ready' }).waitFor();

  const saveReq = requests.find((r) => r.action === 'save_setup');
  assert.ok(saveReq);
  assert.equal(saveReq.provisioning.enabled, true);
  assert.equal(saveReq.provisioning.port, 55421);
  assert.equal(saveReq.provisioning.playback, true);
  assert.equal(saveReq.provisioning.presentation_default, 'apps');
  assert.equal(saveReq.provisioning.applications.length, 2);
  assert.equal(saveReq.provisioning.applications[0].name, 'Blender');
  assert.equal(saveReq.provisioning.shared_folders.length, 1);
  assert.equal(saveReq.provisioning.shared_folders[0].read_only, true);
});

test('Guided Setup surfaces server 400 errors inline, confirms Turn off on active session, and stays opaque & overflow-free at 390px', async (t) => {
  const status = baseStatus({
    enabled: true,
    setup_state: 'ready',
    setup_message: 'Workstation Mode is active.',
    provisioning: {
      enabled: true,
      port: 55421,
      playback: true,
      microphone: false,
      presentation_default: 'apps',
      applications: [
        { id: 1, name: 'Entwicklungsumgebung・ワークステーション開発ツール', path: 'C:\\Program Files\\VS Code\\Code.exe' },
      ],
      shared_folders: [
        { id: 1, name: 'Projektdateien・共有フォルダ', path: 'C:\\Users\\Alex\\Projects', read_only: true },
      ],
    },
    session: {
      generation: 3,
      phase: 'active',
      presentation: 'apps',
      controller: { id: 'v1', name: 'Work Laptop', role: 'controller', path: 'lan' },
      viewers: [],
      affected_apps: ['Code.exe'],
    },
  });

  let rejectNextSave = true;
  const savedRequests = [];
  const page = await openFixture(t, {
    page: { viewport: { width: 390, height: 844 } },
    api: (method, pathname, _url, req) => {
      if (pathname !== '/api/workstations') return null;
      if (method === 'GET') return { json: status };
      const body = req.postDataJSON();
      savedRequests.push(body);
      if (body.op === 'end_session') {
        status.session = null;
        return { json: { status } };
      }
      if (body.action === 'save_setup' && rejectNextSave) {
        rejectNextSave = false;
        return { status: 400, json: { error: 'workstation port 55422 conflicts with a host port' } };
      }
      if (body.action === 'save_setup') {
        status.provisioning = body.provisioning;
        status.enabled = body.provisioning.enabled;
        status.setup_state = 'unconfigured';
        status.session = null;
        return { json: status };
      }
      return null;
    },
  });

  await page.goto(`${base}/workstations`);
  const main = page.getByRole('main');
  await main.getByRole('heading', { name: 'Active workstation session' }).waitFor();

  // Expand setup panel on ready host.
  await main.locator('#workstation-setup').getByRole('button', { name: 'Edit setup' }).click();

  // L2: Full-value wrapping path preview is rendered cleanly below narrow 390px inputs without overflow.
  await main.locator('.full-path-preview').filter({ hasText: 'C:\\Program Files\\VS Code\\Code.exe' }).waitFor();
  await main.locator('.full-path-preview').filter({ hasText: 'C:\\Users\\Alex\\Projects' }).waitFor();

  // Trigger server 400 validation error and confirm it renders inline on the port field.
  await main.getByLabel('Dedicated Workstation TCP port').fill('55422');
  await main.getByRole('button', { name: 'Save changes' }).click();
  await main.getByText('Could not save Workstation setup').waitFor();

  // Zero horizontal overflow and zero backdrop-filter blur on 390px phone viewport.
  const layout = await page.evaluate(() => ({
    overflow: document.documentElement.scrollWidth > window.innerWidth,
    blur: [...document.querySelectorAll('main, main *')].some(
      (el) => getComputedStyle(el).backdropFilter !== 'none',
    ),
  }));
  assert.equal(layout.overflow, false, 'no horizontal overflow at 390px');
  assert.equal(layout.blur, false, 'no backdrop-filter blur in Console Workstations');

  // H11: Turn off Workstation Mode with active session truthfully requires ending the active session first,
  // and once ended, submits the SAVED policy (port 55421, NOT the unsaved dirty port 55422!).
  await main.getByRole('button', { name: 'Turn off Workstation Mode' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByText('End active workstation session first').waitFor();
  await dialog.getByRole('button', { name: 'End active workstation session' }).click();
  // Once session ends, dialog switches cleanly to discarding dirty edits & turning off.
  await dialog.getByText('Turn off Workstation Mode?').waitFor();
  await dialog.getByRole('button', { name: 'Discard edits & turn off' }).click();
  await main.getByRole('heading', { name: 'Set up Workstation Mode' }).waitFor();
  const turnOffReq = savedRequests.filter((r) => r.action === 'save_setup').pop();
  assert.equal(turnOffReq.provisioning.enabled, false);
  assert.equal(turnOffReq.provisioning.port, 55421, 'Turn off must submit saved port 55421, never dirty draft port 55422');
});

test('Wave 19B-Fix Console Workstations: H10 unsupported mic honesty, M2 checking poll preserving drafts, M3 composer dirty guard, L3 manual repair', async (t) => {
  let pollCount = 0;
  const status = baseStatus({
    enabled: false,
    setup_state: 'checking',
    setup_message: 'Verifying Workstation isolation…',
    checks: [
      { id: 'windows', state: 'pass', title: 'Windows Pro/Enterprise', detail: 'Windows 11 Pro.' },
      {
        id: 'apps',
        state: 'blocked',
        title: 'Approved applications',
        detail: 'No approved apps configured yet.',
        repair: {
          id: 'configure_applications',
          label: 'Configure approved applications',
          summary: 'Add at least one approved application.',
          automated: false,
        },
      },
      { id: 'audio', state: 'pending', title: 'Audio isolation', detail: 'Microphone input is off in 8.0.' },
    ],
    capabilities: {
      security_key: false,
      wheel_input: true,
      pen_input: false,
      clipboard_image: true,
      files_download: true,
      multi_app: false,
      microphone: false,
      desktop_presentation: false,
    },
    provisioning: {
      enabled: false,
      port: 55421,
      playback: true,
      microphone: true, // H10: saved unsupported microphone: true
      presentation_default: 'apps',
      applications: [{ id: 1, name: 'Code', path: 'C:\\Program Files\\VS Code\\Code.exe' }],
      shared_folders: [],
    },
  });

  const page = await openFixture(t, {
    api: (method, pathname) => {
      if (pathname !== '/api/workstations') return null;
      if (method === 'GET') {
        pollCount += 1;
        if (pollCount >= 2) {
          status.setup_state = 'ready';
          status.setup_message = 'Workstation Mode is ready.';
          status.checks = [
            { id: 'windows', state: 'pass', title: 'Windows Pro/Enterprise', detail: 'Windows 11 Pro.' },
            { id: 'audio', state: 'pending', title: 'Audio isolation', detail: 'Microphone input is off in 8.0.' },
          ];
        }
        return { json: status };
      }
      return null;
    },
  });

  await page.goto(`${base}/workstations`);
  const main = page.getByRole('main');
  const setupSection = main.locator('#workstation-setup');
  await setupSection.waitFor();

  // L3: Manual repair for configure_applications offers 'Open Rubylight Setup' (never 'Windows Settings').
  await setupSection.getByRole('button', { name: 'Configure approved applications' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByText(/Rubylight’s Workstation setup below/).waitFor();
  await dialog.getByRole('button', { name: 'Open Rubylight Setup' }).click();

  // M3: Partially typed composer input is preserved across background M2 poll AND triggers navigation guard!
  const appNameComposer = setupSection.locator('.composer').first().getByLabel('Display name');
  await appNameComposer.fill('Unsaved Draft App');
  // Wait for M2 automatic poll to transition setup_state checking -> ready (1500ms).
  await main.getByRole('heading', { name: 'Workstation Mode is ready' }).waitFor({ timeout: 6000 });
  assert.equal(await appNameComposer.inputValue(), 'Unsaved Draft App', 'M2+M3: background poll must preserve dirty composer input');

  // Navigation guard fires for partially entered composer input!
  await main.getByRole('link', { name: 'Game streaming on Home' }).click();
  await dialog.getByText('Discard unsaved workstation changes?').waitFor();
  await dialog.getByRole('button', { name: 'Cancel' }).click();

  // H10: Saved microphone: true while capabilities.microphone === false is surfaced honestly with one-click Turn off.
  await setupSection.getByText('Saved on (unsupported)').waitFor();
  const micSwitch = setupSection.getByRole('switch', { name: /^Isolated microphone/ });
  assert.equal(await micSwitch.isChecked(), true, 'saved unsupported microphone must render honestly as ON');
  await setupSection.getByRole('button', { name: 'Turn off microphone' }).click();
  assert.equal(await micSwitch.isChecked(), false, 'one-click Turn off microphone must clear it cleanly');
});

test('Wave 19B-Fix2 H12, M2, M3, L2: rev-7 dirty edit submits expected_revision 7 after rev-8 refresh, remount keeps monotonic IDs, HTTP 500 poll recovers, invalid port guards navigation, composer previews render', async (t) => {
  let getCount = 0;
  const saveRequests = [];
  const status = baseStatus({
    enabled: false,
    setup_state: 'checking',
    setup_message: 'Checking Workstation isolation…',
    provisioning_revision: 7,
    host_base_port: 49000,
    reserved_ports: [3389, 26760, 50000],
    provisioning: {
      enabled: false,
      port: 55421,
      playback: true,
      microphone: false,
      presentation_default: 'apps',
      applications: [
        { id: 1, name: 'Code', path: 'C:\\Program Files\\VS Code\\Code.exe' },
        { id: 2, name: 'Terminal', path: 'C:\\Tools\\wt.exe' },
      ],
      shared_folders: [],
    },
    checks: [{ id: 'windows', state: 'pass', title: 'Windows Pro/Enterprise', detail: 'Windows 11 Pro.' }],
  });

  const page = await openFixture(t, {
    api: (method, pathname, _url, req) => {
      if (pathname !== '/api/workstations') return null;
      if (method === 'GET') {
        getCount += 1;
        // M2: Poll #2 returns HTTP 500 -> polling must show retry banner AND keep polling!
        if (getCount === 2) {
          return { status: 500, json: { error: 'Temporary host status probe error' } };
        }
        // Poll #3 succeeds with ready AND advances server provisioning_revision from 7 -> 8!
        if (getCount >= 3) {
          status.setup_state = 'ready';
          status.setup_message = 'Workstation Mode is ready.';
          status.provisioning_revision = 8;
          status.provisioning = {
            ...status.provisioning,
            applications: [
              { id: 1, name: 'Code (updated in other tab)', path: 'C:\\Program Files\\VS Code\\Code.exe' },
            ],
          };
        }
        return { json: status };
      }
      const body = req.postDataJSON();
      saveRequests.push(body);
      if (body.action === 'save_setup') {
        if (body.expected_revision !== status.provisioning_revision) {
          return { status: 409, json: { error: 'Workstation setup changed in another session.' } };
        }
        status.provisioning = body.provisioning;
        status.provisioning_revision += 1;
        return { json: status };
      }
      return { json: status };
    },
  });

  await page.goto(`${base}/workstations`);
  const main = page.getByRole('main');
  const setupSection = main.locator('#workstation-setup');
  await setupSection.waitFor();

  // M3: Typing an invalid port ("abc" and "99999") shows Unsaved changes AND triggers navigation guard!
  const portInput = setupSection.getByLabel('Dedicated Workstation TCP port');
  await portInput.fill('abc');
  await setupSection.getByText('Unsaved changes').waitFor();
  await main.getByRole('link', { name: 'Game streaming on Home' }).click();
  const dialog = page.getByRole('dialog');
  await dialog.getByText('Discard unsaved workstation changes?').waitFor();
  await dialog.getByRole('button', { name: 'Cancel' }).click();

  await portInput.fill('99999');
  await main.getByRole('link', { name: 'Game streaming on Home' }).click();
  await dialog.getByText('Discard unsaved workstation changes?').waitFor();
  await dialog.getByRole('button', { name: 'Cancel' }).click();

  // M1: Custom reserved port 26760 from GET /api/workstations triggers inline collision error!
  await portInput.fill('26760');
  await setupSection.getByRole('alert').filter({ hasText: /Port 26760/ }).waitFor();
  await setupSection.getByRole('button', { name: 'Use 55421' }).click();

  // L2: New application and new folder composers render wrapping full-value & full-path previews!
  const appComposer = setupSection.locator('.composer').first();
  const longAppName = 'Entwicklungsumgebung・ワークステーション開発ツール';
  const longAppPath = 'C:\\Program Files\\VeryLongVendorDirectory\\WorkstationTools\\StudioApp.exe';
  await appComposer.getByLabel('Display name').fill(longAppName);
  await appComposer.getByLabel('Executable path (.exe)').fill(longAppPath);
  await appComposer.locator('.full-value-preview').filter({ hasText: longAppName }).waitFor();
  await appComposer.locator('.full-path-preview').filter({ hasText: longAppPath }).waitFor();

  const folderComposer = setupSection.locator('.composer').nth(1);
  const longFolderName = 'Projektdateien・共有フォルダワークスペース';
  const longFolderPath = 'C:\\Users\\Developer\\Documents\\VeryLongSharedWorkspaceDirectory\\Reports';
  await folderComposer.getByLabel('Folder label').fill(longFolderName);
  await folderComposer.getByLabel('Folder path').fill(longFolderPath);
  await folderComposer.locator('.full-value-preview').filter({ hasText: longFolderName }).waitFor();
  await folderComposer.locator('.full-path-preview').filter({ hasText: longFolderPath }).waitFor();

  // H12: Make a dirty edit on rev 7 (remove app ID 2 so draft diverges from rev 7).
  await setupSection.locator('ol.item-list li').nth(1).getByRole('button', { name: 'Remove' }).click();

  // M2: Wait for transitional poll #2 (HTTP 500) -> retry banner appears -> poll #3 (HTTP 200 ready, rev 8) recovers!
  await main.getByText(/Could not refresh Workstation status/i).waitFor({ timeout: 5000 });
  await main.getByRole('heading', { name: 'Workstation Mode is ready' }).waitFor({ timeout: 8000 });

  // H12: Save MUST submit expected_revision: 7 (captured before rev-8 background refresh!), triggering 409 Conflict!
  await setupSection.getByRole('button', { name: 'Save draft' }).click();
  await main.getByText('Review saved Work access').waitFor();
  assert.equal(saveRequests.length, 1);
  assert.equal(saveRequests[0].expected_revision, 7, 'H12: dirty rev-7 draft must submit expected_revision: 7 even after rev-8 refresh');

  // H12 remount test: refresh latest (discards dirty draft), navigate away to Home and back to /workstations
  // (remounting SetupPanel!), then add a new application and assert it allocates ID >= 3 (never reuses removed ID 2)!
  await main.getByRole('button', { name: 'Refresh latest settings' }).click();
  await setupSection.waitFor();
  await main.getByRole('link', { name: 'Game streaming on Home' }).click();
  await page.waitForFunction(() => location.pathname === '/');
  await page.evaluate(() => history.back());
  await page.locator('#workstation-setup').waitFor();

  const remountedSetup = page.locator('#workstation-setup');
  const remountAppComposer = remountedSetup.locator('.composer').first();
  await remountAppComposer.getByLabel('Display name').fill('AfterRemount');
  await remountAppComposer.getByLabel('Executable path (.exe)').fill('C:\\Tools\\after.exe');
  await remountAppComposer.getByRole('button', { name: 'Add application' }).click();
  await remountedSetup.getByRole('button', { name: 'Save draft' }).click();
  await page.getByText('Saved Workstation setup changes.').waitFor();

  assert.equal(saveRequests.length, 2);
  const addedApp = saveRequests[1].provisioning.applications.find((a) => a.name === 'AfterRemount');
  assert.ok(addedApp && addedApp.id >= 3, `H12: remounted SetupPanel must allocate ID >= 3 (got ${addedApp?.id}), never reusing removed ID 2`);
});

test('F3-6: Workstations allows emergency takeover_agent while stale and refreshes 401 session via api.workstations.agentAction', async (t) => {
  const status = baseStatus({
    enabled: true,
    setup_state: 'ready',
    setup_message: 'Workstation Mode is ready.',
    provisioning: {
      enabled: true,
      port: 55421,
      playback: true,
      microphone: false,
      presentation_default: 'apps',
      applications: [{ id: 1, name: 'Code', path: 'C:\\Program Files\\VS Code\\Code.exe' }],
      shared_folders: [],
    },
    agent: {
      active: true,
      paused: false,
      awaiting_approval: false,
      killed: false,
      hotkey: 'Ctrl+Alt+Esc',
      takeover_hotkey_registered: true,
      recent_actions: [{ timestamp_ms: Date.now(), tool: 'click', summary: 'Clicked Run', outcome: 'ok' }],
    },
  });

  let takeoverAttempts = 0;
  let refreshCount = 0;
  const page = await openFixture(t, {
    api: (method, pathname, _url, req) => {
      if (pathname === '/api/auth/refresh' && method === 'POST') {
        refreshCount += 1;
        return { status: 200, json: { csrf_token: 'csrf-refreshed-f3' } };
      }
      if (pathname !== '/api/workstations') return null;
      if (method === 'GET') return { json: status };
      const body = req.postDataJSON();
      if (body.op === 'profile') {
        // Trigger 409 conflict so page enters stale = true!
        return { status: 409, json: { error: 'Workstation access settings changed in another session.' } };
      }
      if (body.action === 'takeover_agent') {
        takeoverAttempts += 1;
        if (takeoverAttempts === 1) {
          return { status: 401, json: { error: 'Session expired' } };
        }
        status.agent = { ...status.agent, active: false, paused: false, killed: true };
        return { status: 200, json: { agent: status.agent } };
      }
      return { json: status };
    },
  });

  await page.goto(`${base}/workstations`);
  const main = page.getByRole('main');
  await main.getByRole('heading', { name: 'AI Agent Active' }).waitFor();

  // Trigger 409 conflict via profile save so page becomes stale.
  await main.locator('summary', { hasText: 'Resource preference' }).click();
  await main.getByRole('radio', { name: /Protect local gaming/ }).click();
  await main.getByRole('button', { name: 'Save preference' }).click();
  await main.getByText('Review saved Work access').waitFor();

  // Emergency Take over MUST stay visible & clickable even while stale, and recover cleanly across 401 refresh!
  const takeoverBtn = main.getByRole('button', { name: 'Take over' });
  await takeoverBtn.waitFor();
  assert.equal(await takeoverBtn.isDisabled(), false, 'Take over must remain enabled even when page state is stale');
  await takeoverBtn.click();
  await main.getByRole('heading', { name: 'AI Agent Stopped' }).waitFor();
  assert.equal(refreshCount, 1, 'api.workstations.agentAction must refresh expired 401 session automatically');
  assert.equal(takeoverAttempts, 2, 'takeover_agent must retry once after 401 refresh');
});
