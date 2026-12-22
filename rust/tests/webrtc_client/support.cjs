// Browsers, static servers and host-log parsing for the WebRTC e2e legs.
const fs = require('node:fs');
const http = require('node:http');
const net = require('node:net');
const path = require('node:path');
const {spawn, execFileSync} = require('node:child_process');

const here = __dirname;
const CLIENT_PIN = '225a7ef54457';
const CLIENT_REPO = 'https://github.com/mlopezsegura/moonlight-webrtc-web.git';
const CLIENT_DIR = path.join(here, '..', 'fixtures', 'webrtc-web');

function firstExisting(candidates) { return candidates.find(p => p && fs.existsSync(p)); }

function edgePath() {
  const core = 'C:\\Program Files (x86)\\Microsoft\\EdgeCore';
  const versions = fs.existsSync(core) ? fs.readdirSync(core).sort().reverse().map(v => path.join(core, v, 'msedge.exe')) : [];
  return firstExisting([process.env.EDGE_EXECUTABLE, 'C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe',
    'C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe', ...versions]);
}
function chromePath() {
  return firstExisting([process.env.CHROME_EXECUTABLE, 'C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe',
    'C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe']);
}

// Flags for a client browser: audio muted (the user's headset is never used),
// loopback ICE candidates (the test host listens on 127.0.0.1) and no mDNS.
function clientArgs(extra = []) {
  return ['--autoplay-policy=no-user-gesture-required', '--mute-audio', '--allow-loopback-in-peer-connection',
    '--disable-features=WebRtcHideLocalIpsWithMdns', '--force-webrtc-ip-handling-policy=default', ...extra];
}

function waitForPort(port, timeout = 15000) {
  const deadline = Date.now() + timeout;
  return new Promise((resolve, reject) => {
    const attempt = () => {
      const socket = net.connect(port, '127.0.0.1');
      socket.on('connect', () => { socket.destroy(); resolve(); });
      socket.on('error', () => { socket.destroy(); Date.now() > deadline ? reject(new Error(`nothing listens on ${port}`)) : setTimeout(attempt, 200); });
    };
    attempt();
  });
}

// Fetches the browser client at its pin (never vendored; the directory is
// gitignored) and starts it with its own `npm start`.
async function startWebClient(port) {
  if (!fs.existsSync(path.join(CLIENT_DIR, 'package.json'))) {
    fs.mkdirSync(CLIENT_DIR, {recursive: true});
    const git = (...a) => execFileSync('git', ['-C', CLIENT_DIR, ...a], {stdio: 'pipe'});
    try {
      git('init', '-q'); git('remote', 'add', 'origin', CLIENT_REPO); git('fetch', '-q', 'origin'); git('checkout', '-q', CLIENT_PIN);
    } catch (error) {
      // A half-made checkout has a .git but no package.json, and the next run would trust it.
      fs.rmSync(CLIENT_DIR, {recursive: true, force: true});
      throw error;
    }
  }
  const head = execFileSync('git', ['-C', CLIENT_DIR, 'rev-parse', 'HEAD'], {encoding: 'utf8'}).trim();
  if (!head.startsWith(CLIENT_PIN)) throw new Error(`the browser client is at ${head}, not ${CLIENT_PIN}`);
  const child = spawn(process.platform === 'win32' ? 'npm.cmd' : 'npm', ['start', '--', '--port', String(port), '--host', '127.0.0.1'],
    {cwd: CLIENT_DIR, stdio: 'ignore', windowsHide: true, shell: process.platform === 'win32'});
  await waitForPort(port);
  return {url: `http://127.0.0.1:${port}`, head, stop: () => { try { execFileSync('taskkill', ['/PID', String(child.pid), '/T', '/F'], {stdio: 'ignore'}); } catch {} }};
}

// What a run that was killed outright left behind: its test host, its tone player and the browser
// client's server. Found by executable path and by the harness's own port, so nothing else
// is touched. Returns what it stopped.
function killLeftoversScript({hostDir, toneExe, webPort}) {
  const quote = text => `'${text.replace(/'/g, "''")}'`;
  const cleanHostDir = hostDir.replace(/[\\/]+$/, '') || hostDir;
  const port = Number(webPort);
  if (!Number.isInteger(port) || port <= 0 || port > 65535) {
    throw new RangeError(`invalid webPort: ${webPort}`);
  }
  return `
$ErrorActionPreference = 'SilentlyContinue'
$hostDir = ${quote(cleanHostDir)}; $toneExe = ${quote(toneExe)}; $killed = @()
foreach ($p in Get-CimInstance Win32_Process) {
  $exe = $p.ExecutablePath
  if (-not $exe) { continue }
  if ($exe.StartsWith($hostDir + '\\', [StringComparison]::OrdinalIgnoreCase) -or $exe -ieq $toneExe) {
    Stop-Process -Id $p.ProcessId -Force; $killed += $p.Name
  }
}
foreach ($c in Get-NetTCPConnection -LocalPort ${port} -State Listen) {
  taskkill /PID $c.OwningProcess /T /F | Out-Null; $killed += "port ${port}"
}
$killed -join ','`;
}

function killLeftovers({hostDir, toneExe, webPort}) {
  const script = killLeftoversScript({hostDir, toneExe, webPort});
  const out = execFileSync('powershell.exe', ['-NoProfile', '-ExecutionPolicy', 'Bypass', '-Command', script], {encoding: 'utf8'}).trim();
  return out ? out.split(',') : [];
}

// Whether `file` is below `dir`: a sibling that merely starts with the same letters is not.
const isInside = (dir, file) => file.startsWith(dir + path.sep);

// Serves rust/tests/webrtc_client (our client page, the clock page, scripts).
function startStatic(port) {
  const types = {'.html': 'text/html', '.js': 'text/javascript', '.mjs': 'text/javascript', '.css': 'text/css'};
  const server = http.createServer((request, response) => {
    const file = path.join(here, path.normalize(decodeURIComponent(new URL(request.url, 'http://x').pathname)).replace(/^([\\/])+/, ''));
    if (!isInside(here, file) || !fs.existsSync(file) || fs.statSync(file).isDirectory()) { response.writeHead(404); response.end(); return; }
    response.writeHead(200, {'Content-Type': types[path.extname(file)] || 'application/octet-stream', 'Cache-Control': 'no-store'});
    response.end(fs.readFileSync(file));
  });
  return new Promise(resolve => server.listen(port, '127.0.0.1', () => resolve({url: `http://127.0.0.1:${port}`, stop: () => server.close()})));
}

// ---- host log ----------------------------------------------------------------
function fields(line) {
  const out = {};
  for (const [, key, value] of line.matchAll(/\b([a-z_0-9]+)=("[^"]*"|\S+)/g)) {
    const number = Number(value);
    out[key] = Number.isNaN(number) ? value.replace(/^"|"$/g, '') : number;
  }
  return out;
}
const mean = a => a.length ? a.reduce((x, y) => x + y, 0) / a.length : null;
const pct = (a, q) => { if (!a.length) return null; const s = [...a].sort((x, y) => x - y); return s[Math.min(s.length - 1, Math.floor(q * s.length))]; };

// The 5 s "stream timings" lines and the "WebRTC input summary" lines after `offset`.
function hostLog(logPath, offset = 0) {
  const text = fs.readFileSync(logPath).subarray(Math.max(0, offset || 0)).toString('utf8');
  const lines = text.split(/\r?\n/);
  const timings = lines.filter(l => l.includes('stream timings')).map(fields);
  const inputs = lines.filter(l => l.includes('WebRTC input summary')).map(fields);
  const column = key => timings.map(t => t[key]).filter(v => typeof v === 'number');
  const summary = {lines: timings.length};
  for (const key of ['fps', 'encode_mean_ms', 'encode_p95_ms', 'present_to_send_mean_ms', 'present_to_send_p99_ms', 'present_to_sent_ms', 'sent_mbps']) {
    const values = column(key); if (values.length) summary[key] = {mean: mean(values), max: Math.max(...values)};
  }
  return {summary, timings, inputs, text, errors: lines.filter(l => /\b(ERROR|WARN)\b/.test(l)).slice(0, 40)};
}

// ---- glass-to-glass comparison ------------------------------------------------
// The console leg against the browser leg, two streams a minute apart (probe.js g2gSummary). Only
// the part from a frame's arrival to its display is the page's: decode, compositing, its own work.
// Up to the arrival it is the host, the network and the clock window, the same for both pages, and
// that part moves between streams by itself: D4 in the rc.4 pass measured 12 ms in the browser leg
// and 21 in the console's; the browser page alone measured 21 and then 17 in later runs, with 2 ms
// from arrival to display on both pages. So the page's part may be `slackMs` worse than the
// browser's; a gap up to the arrival is noted with the host's timings, not blamed on the page.
function compareG2g(consoleG2g, browserG2g, {slackMs}) {
  const round = x => Math.round(x * 10) / 10;
  const out = {problems: [], notes: []};
  if (Number.isFinite(consoleG2g?.median_ms) && Number.isFinite(browserG2g?.median_ms)) out.vsBrowserMs = round(consoleG2g.median_ms - browserG2g.median_ms);
  const split = g => Number.isFinite(g?.arrival_median_ms) && Number.isFinite(g?.wait_median_ms);
  if (!split(consoleG2g) || !split(browserG2g)) {
    const which = [!split(consoleG2g) && 'console', !split(browserG2g) && 'browser'].filter(Boolean).join(' and ');
    out.problems.push(`no frame arrival times (requestVideoFrameCallback receiveTime) from the ${which} leg to compare glass-to-glass at`);
    return out;
  }
  out.waitVsBrowserMs = round(consoleG2g.wait_median_ms - browserG2g.wait_median_ms);
  out.arrivalVsBrowserMs = round(consoleG2g.arrival_median_ms - browserG2g.arrival_median_ms);
  if (out.waitVsBrowserMs > slackMs) {
    out.problems.push(`the console page shows a frame ${consoleG2g.wait_median_ms} ms after it arrived, the browser page ${browserG2g.wait_median_ms} ms (median; ${out.waitVsBrowserMs} ms worse, over ${slackMs} ms)`);
  }
  if (out.arrivalVsBrowserMs > slackMs) {
    out.notes.push(`console: glass-to-glass up to the frame's arrival is ${out.arrivalVsBrowserMs} ms worse than in the browser leg: the host, the network or the clock window, not the page (see each leg's host timings)`);
  }
  return out;
}

module.exports = {edgePath, chromePath, clientArgs, startWebClient, killLeftovers, killLeftoversScript, isInside, startStatic, hostLog, fields, mean, pct, waitForPort, compareG2g, CLIENT_PIN};
