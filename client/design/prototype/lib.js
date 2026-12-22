// Shared components for the prototype. Query params: ?theme=day|oled &tier=lens|live|baked|solid &hc=1 &motion=reduce &stress=1 &lang=de &input=remote|pad
const Q = new URLSearchParams(location.search);
// Legacy lens links resolve to the live recipe. All surfaces are now flat.
const TIER = Q.get('hc') === '1' || Q.get('tier') === 'solid' ? 'solid' : Q.get('tier') === 'baked' ? 'baked' : 'live';
document.documentElement.dataset.tier = TIER;
if (TIER === 'solid') document.documentElement.dataset.hc = '1';
if (Q.get('motion') === 'reduce') document.documentElement.dataset.motion = 'reduce';
const STRESS = Q.get('stress') === '1';
// High contrast is always black. Desktop and mobile share all four looks (night, day, oled, hc); only the live stream overlay stays night over video.
const NIGHT_ONLY = TIER === 'solid' || /tv-stream/.test(location.pathname);
const THEME = NIGHT_ONLY ? 'night' : (Q.get('theme') || 'night');
const DAY = THEME === 'day';
document.documentElement.dataset.theme = THEME;
const ICONS = {
  home: '<path d="M6.8 7.5h10.4a4.6 4.6 0 0 1 4.5 3.7l.8 4.2a2.7 2.7 0 0 1-4.7 2.3l-1.6-1.9H8.8l-1.6 1.9a2.7 2.7 0 0 1-4.7-2.3l.8-4.2a4.6 4.6 0 0 1 4.5-3.7Z"/><path d="M8.2 10.2v3M6.7 11.7h3"/><circle cx="15.3" cy="12.9" r=".5" fill="currentColor"/><circle cx="17.3" cy="10.9" r=".5" fill="currentColor"/>',
  pcs: '<rect x="2.8" y="4" width="18.4" height="12.6" rx="2.8"/><path d="M12 16.6V20M8 20h8"/>',
  settings: '<circle cx="12" cy="12" r="3.1"/><path d="M12 2.9v2.3M12 18.8v2.3M21.1 12h-2.3M5.2 12H2.9M18.4 5.6l-1.6 1.6M7.2 16.8l-1.6 1.6M18.4 18.4l-1.6-1.6M7.2 7.2 5.6 5.6"/>',
  screens: '<rect x="2" y="4" width="15" height="12" rx="1.5"/><rect x="8" y="8" width="14" height="12" rx="1.5" fill="var(--color-moon)"/>',
  gear: '<circle cx="12" cy="12" r="3.6"/><path d="M10 2h4l.6 2.3 2 .8 2.1-1.2 2.8 3-1.2 2 .8 2 1.4.4v2.8l-1.9.5-.8 2 1.1 1.9-2.8 2.7-2.1-1.1-1.9.8-.5 1.6h-3.2l-.5-1.6-2-.8-2 1.1-2.8-2.7 1.1-1.9-.8-2-1.9-.5v-2.8l1.4-.4.8-2-1.2-2 2.8-3 2.1 1.2 2-.8Z"/>',
  search: '<circle cx="11" cy="11" r="6.6"/><path d="m16 16 4.6 4.6"/>',
  grid: '<rect x="3.6" y="3.6" width="7" height="7" rx="2"/><rect x="13.4" y="3.6" width="7" height="7" rx="2"/><rect x="3.6" y="13.4" width="7" height="7" rx="2"/><rect x="13.4" y="13.4" width="7" height="7" rx="2"/>',
  right: '<path d="m9.5 5.5 6.5 6.5-6.5 6.5"/>', down: '<path d="m5.5 9.5 6.5 6.5 6.5-6.5"/>', back: '<path d="M14.5 5.5 8 12l6.5 6.5"/>',
  play: '<path d="M8 5.4c0-1 1.1-1.6 2-1.1l10.4 6.6c.8.5.8 1.7 0 2.2L10 19.7c-.9.5-2-.1-2-1.1Z" fill="currentColor" stroke="none"/>',
  star: '<path d="m12 3.6 2.6 5.4 5.9.8-4.3 4.1 1 5.9L12 17l-5.2 2.8 1-5.9-4.3-4.1 5.9-.8Z"/>',
  x: '<path d="m6 6 12 12M18 6 6 18"/>', plus: '<path d="M12 5v14M5 12h14"/>', check: '<path d="m5 12.5 4.6 4.6L19 7.5"/>',
  wifi: '<path d="M2.8 9.2a13.4 13.4 0 0 1 18.4 0M6 12.8a8.8 8.8 0 0 1 12 0M9.2 16.2a4 4 0 0 1 5.6 0"/><circle cx="12" cy="19.2" r=".7" fill="currentColor"/>',
  keyboard: '<rect x="2.6" y="6" width="18.8" height="12" rx="2.8"/><path d="M6.5 10h.01M10 10h.01M14 10h.01M17.5 10h.01M8 14.2h8"/>',
  mouse: '<rect x="6.4" y="2.8" width="11.2" height="18.4" rx="5.6"/><path d="M12 6.5v3.4"/>',
  pad: '<path d="M6.8 7.5h10.4a4.6 4.6 0 0 1 4.5 3.7l.8 4.2a2.7 2.7 0 0 1-4.7 2.3l-1.6-1.9H8.8l-1.6 1.9a2.7 2.7 0 0 1-4.7-2.3l.8-4.2a4.6 4.6 0 0 1 4.5-3.7Z"/>',
  power: '<path d="M12 3.4v8"/><path d="M6.6 6.8a8 8 0 1 0 10.8 0"/>', bars: '<path d="M5 20v-7M12 20V5M19 20v-11"/>',
  video: '<rect x="2.8" y="5" width="13" height="14" rx="3"/><path d="m15.8 10.4 5.4-3v9.2l-5.4-3"/>',
  display: '<circle cx="12" cy="12" r="3.6"/><path d="M12 3v2M12 19v2M3 12h2M19 12h2M5.6 5.6 7 7M17 17l1.4 1.4M5.6 18.4 7 17M17 7l1.4-1.4"/>',
  speaker: '<path d="M4 9.6v4.8h3.2l5 4V5.6l-5 4Z"/><path d="M16 9a4.2 4.2 0 0 1 0 6M18.6 6.4a8 8 0 0 1 0 11.2"/>',
  stream: '<path d="M4 8.5a11 11 0 0 1 16 0"/><path d="M7.6 12.2a6 6 0 0 1 8.8 0"/><path d="M12 15.5v5"/>',
  app: '<rect x="4" y="4" width="16" height="16" rx="4.5"/><path d="M9 12h6"/>', tune: '<path d="M4 7h9M17 7h3M4 17h3M11 17h9"/><circle cx="15" cy="7" r="2"/><circle cx="9" cy="17" r="2"/>',
  moon: '<path d="M20 14.2A8.4 8.4 0 0 1 9.8 4a8.4 8.4 0 1 0 10.2 10.2Z"/>', more: '<circle cx="5.5" cy="12" r="1.3" fill="currentColor"/><circle cx="12" cy="12" r="1.3" fill="currentColor"/><circle cx="18.5" cy="12" r="1.3" fill="currentColor"/>',
  lock: '<rect x="5" y="10.5" width="14" height="10" rx="3"/><path d="M8 10.5V8a4 4 0 0 1 8 0v2.5"/>', del: '<path d="M8.6 5.5H20a1.5 1.5 0 0 1 1.5 1.5v10a1.5 1.5 0 0 1-1.5 1.5H8.6L2.5 12Z"/><path d="m12 9.6 4.8 4.8M16.8 9.6 12 14.4"/>',
  mic: '<rect x="9" y="3" width="6" height="11" rx="3"/><path d="M5.5 11.5a6.5 6.5 0 0 0 13 0M12 18v3"/>', exit: '<path d="M10 4H6.5A2.5 2.5 0 0 0 4 6.5v11A2.5 2.5 0 0 0 6.5 20H10"/><path d="M15 8l4 4-4 4M19 12H10"/>',
};
const icon = (n, s = 24, w = 1.8) => `<svg width="${s}" height="${s}" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="${w}" stroke-linecap="round" stroke-linejoin="round" style="flex:none;display:block">${ICONS[n]}</svg>`;
const mark = (s = 32) => `<img width="${s}" height="${s}" src="../../site/assets/nightjar.svg" alt="" style="flex:none;display:block">`;

// When stress=1 every cover is the theme's worst case for contrast: white for night, black for day.
const WHITE = 'data:image/svg+xml,' + encodeURIComponent(`<svg xmlns="http://www.w3.org/2000/svg" width="600" height="900"><rect width="600" height="900" fill="${DAY ? '#000' : '#fff'}"/></svg>`);
// Match DemoConsole.LIBRARY IDs so a fresh checkout shows the same original art as the apps.
const art = { desktop: 1, 'racing-game': 2, 'open-world': 3, 'space-sim': 4, 'puzzle-night': 5, 'retro-arcade': 6,
  'music-studio': 8, 'ocean-explorer': 9, skybound: 10, ashfall: 11, brightwater: 12, 'deep-field': 14, 'ember-keep': 15,
  frostline: 16, 'night-courier': 24, 'moss-and-stone': 23 };
const coverSrc = (n) => STRESS ? WHITE : `../../app/src/debug/assets/demo/art/${art[n]}.jpg`;
const cover = (n, { w, cap, cls = '', style = '', badge = '' } = {}) => `<div style="flex:none;${w ? `width:${w}px` : ''}"><div class="cover ${cls}" style="${style}"><img src="${coverSrc(n)}" alt=""><div class="lip"></div>${badge}</div>${cap ? `<div class="cap">${cap}</div>` : ''}</div>`;

// Keep the historical component name and tier keys shared with the Android resources.
const glass = (mat, { cls = '', style = '' } = {}, inner = '') => `<div class="g ${mat} ${cls}" style="${style}"><div class="g-c">${inner}</div></div>`;

const statusBar = () => `<div style="position:absolute;left:0;right:0;top:0;height:30px;display:flex;align-items:center;justify-content:space-between;padding:4px 24px 0;font:600 13px/16px Figtree;z-index:9;color:var(--color-label)"><span class="num">20:14</span><span style="display:flex;gap:6px;align-items:center">${icon('wifi', 15, 2.2)}<svg width="22" height="11" viewBox="0 0 22 11"><rect x=".5" y=".5" width="18" height="10" rx="3" fill="none" stroke="currentColor" opacity=".6"/><rect x="2" y="2" width="12" height="7" rx="1.6" fill="currentColor"/><rect x="20" y="3.5" width="1.6" height="4" rx=".8" fill="currentColor" opacity=".6"/></svg></span></div>`;

const tabBar = (active = 0, labels = ['Home', 'PCs', 'Settings']) => {
  const ic = ['home', 'pcs', 'settings'];
  return `<div class="tabfade"></div><div style="position:absolute;left:16px;right:16px;bottom:18px;height:66px;display:flex;gap:10px;z-index:8">
    ${glass('chrome', { style: 'flex:1;border-radius:var(--radius-group);height:66px', cls: 'tabbar' }, `<div class="tabs" style="position:relative;height:66px;box-sizing:border-box">
      ${labels.map((l, i) => `<button class="tab press ${i === active ? 'on' : ''}">${icon(ic[i], 25, i === active ? 2 : 1.8)}<span>${l}</span></button>`).join('')}
    </div>`)}
    ${glass('chrome', { style: 'width:66px;height:66px;border-radius:var(--radius-control);flex:none' }, `<button class="press" style="width:66px;height:66px;display:grid;place-items:center;border-radius:var(--radius-control)">${icon('search', 25)}</button>`)}
  </div>`;
};

// The horizontal capsule nav for handheld, TV, desktop.
const capsuleNav = (active = 0, { h = 52 } = {}) => {
  const items = [['home', 'Home'], ['pcs', 'PCs'], ['settings', 'Settings']];
  return glass('chrome', { style: `border-radius:var(--radius-group);height:${h}px;flex:none` }, `<div style="display:flex;align-items:center;height:${h}px;gap:0">${items.map(([ic, l], i) => `<button class="tab tab-h press ${i === active ? 'on' : ''}">${icon(ic, 22, i === active ? 2 : 1.8)}<span>${l}</span></button>`).join('')}</div>`);
};
const pcCapsule = (name = 'Living-room PC', h = 48) => glass('chrome', { style: `border-radius:var(--radius-group);height:${h}px;flex:none` }, `<button class="press" style="height:${h}px;display:flex;align-items:center;gap:9px;padding:0 14px 0 16px;border-radius:var(--radius-control);font:600 15px/20px Figtree;white-space:nowrap"><span class="dot"></span>${name}${icon('down', 17, 2.2)}</button>`);
const roundGlass = (ic, h = 48, s = 22) => glass('chrome', { style: `width:${h}px;height:${h}px;border-radius:var(--radius-control);flex:none` }, `<button class="press" style="width:${h}px;height:${h}px;display:grid;place-items:center;border-radius:var(--radius-control)">${icon(ic, s)}</button>`);

const row = (title, { sub = '', val = '', ic = '', right = '', chev = false, cls = '', style = '' } = {}) => `<div class="row press ${ic ? 'ico' : ''} ${cls}" style="${style}">${ic ? `<span class="tile">${icon(ic, 19)}</span>` : ''}<div class="ti"><div class="t-body" style="font-weight:600;font-size:16px">${title}</div>${sub ? `<div class="t-sub sec num">${sub}</div>` : ''}</div>${val || chev ? `<span class="val t-body num">${val}${chev ? icon('right', 16, 2.2) : ''}</span>` : ''}${right}</div>`;
const sw = (on) => `<span class="sw ${on ? 'on' : ''}"></span>`;
const slider = (p) => `<div class="sl"><b style="width:${p}%"></b><u style="left:${p}%"></u></div>`;
const seg = (opts, on = 0) => `<div class="seg">${opts.map((o, i) => `<span class="${i === on ? 'on' : ''}">${o}</span>`).join('')}</div>`;

function mount(html, { w, h, zoom = 1, tv = false } = {}) {
  const app = document.getElementById('app') || Object.assign(document.createElement('div'), { id: 'app' });
  document.body.appendChild(app);
  if (w) app.style.width = w + 'px';
  if (h) app.style.height = h + 'px';
  if (zoom !== 1) app.style.zoom = zoom;
  if (tv) app.classList.add('tv');
  app.innerHTML = html;
  if (['de', 'ja'].includes(Q.get('lang'))) localize(app, Q.get('lang'));
  app.querySelectorAll('.tabbar .tab').forEach((t, i, all) => t.addEventListener('click', () => {
    all.forEach((o) => o.classList.remove('on')); t.classList.add('on');
  }));
}

// Fallback tiles share the title hash and muted palette with the native clients.
const fnv = (s) => { let h = 0x811c9dc5; for (const b of new TextEncoder().encode(s.toLowerCase())) { h ^= b; h = Math.imul(h, 0x01000193) >>> 0; } return h; };
const DISC_AT = [[0.74, 0.62], [0.26, 0.7], [0.8, 0.42], [0.5, 0.78]];
const pairOf = (name) => fnv(name) % 12;
const tileFill = (name) => `var(--tile-pair${pairOf(name)}-top)`;
const tile = (name, { w, cls = '', style = '', badge = '' } = {}) => {
  const [dx, dy] = DISC_AT[(fnv(name) >>> 8) % 4];
  const longest = Math.max(...name.split(/\s+/).map((p) => p.length));
  const scale = longest * 0.5 * 0.16 > 0.8 ? 'var(--tile-titleMinScale)' : 'var(--tile-titleScale)';
  const d = `calc(${w}px * var(--tile-discScale))`;
  return `<div style="flex:none;width:${w}px"><div class="cover na ${cls}" style="background:${tileFill(name)};${style}">
    <i class="disc" style="width:${d};height:${d};left:calc(${w}px * ${dx} - ${d} / 2);top:calc(${w * 1.5}px * ${dy} - ${d} / 2)"></i>
    <div class="na-t" style="left:calc(${w}px * var(--tile-insetScale));right:calc(${w}px * var(--tile-insetScale));top:calc(${w}px * var(--tile-insetScale));font-size:calc(${w}px * ${scale})">${name}</div>
    <div class="lip"></div>${badge}</div></div>`;
};
// A game with art or without. n is a cover file, or null for the no-art tile.
const app = (n, name, o = {}) => (n && !o.noArt ? cover(n, o) : tile(name, o));
const runningBadge = '<span class="badge"><span class="dot"></span></span>';

// A PC is a small screen, the same on every form factor: a neutral tone from the name's hash, or what it's doing.
const pcScreen = (name, { state = 'online', w = 72, art } = {}) => {
  const h = Math.round(w * 0.62); const r = Math.max(5, Math.round(w * 0.075));
  const face = state === 'offline' ? 'background:var(--pc-off)' : `background:${tileFill(name)}`;
  const glyph = state === 'offline' ? icon('moon', Math.round(w * 0.3), 1.7) : state === 'unpaired' ? icon('lock', Math.round(w * 0.3), 1.8) : '';
  return `<div style="flex:none;width:${w}px"><div class="pc ${state}" style="height:${h}px;border-radius:${r}px;${face}">${art ? `<img src="${coverSrc(art)}" alt="">` : `<i class="disc" style="width:${w * 0.7}px;height:${w * 0.7}px;left:${w * 0.42}px;top:${h * 0.2}px"></i>`}<span style="position:relative">${glyph}</span></div><div class="pc-neck" style="width:${w * 0.1}px;height:${w * 0.07}px"></div><div class="pc-base" style="width:${w * 0.3}px;height:${Math.max(2, w * 0.028)}px"></div></div>`;
};

// Button hints name what the last-used input device really has. Touch and mouse show none.
const INPUT = Q.get('input') || 'remote';
const HINTS = { remote: { go: 'OK', alt: 'Hold OK' }, pad: { go: 'A', alt: 'Y' } };
const hint = (which, label) => { const k = HINTS[INPUT]?.[which]; if (!k) return ''; return `<span class="hint"><span class="key ${k.length > 2 ? 'wide' : ''}">${k}</span>${label}</span>`; };

// The moon travelling an orbit: discovery and connecting. One ring, one dot, one rotation; it stops when there's a result.
const orbit = (r, { cx, cy, dur = 2.4 } = {}) => `<svg style="position:absolute;left:${cx - r - 12}px;top:${cy - r - 12}px;overflow:visible" width="${2 * r + 24}" height="${2 * r + 24}"><circle cx="${r + 12}" cy="${r + 12}" r="${r}" fill="none" style="stroke:var(--sky-ring)" stroke-width="1.5"/><g class="spin" style="transform-origin:${r + 12}px ${r + 12}px;animation-duration:${dur}s"><circle cx="${r + 12}" cy="12" r="6" fill="var(--color-moon)"/></g></svg>`;

// Stress the layouts with long labels and a whole-script system font.
function localize(app, lang) {
  document.documentElement.lang = lang;
  const ja = { Search: '検索', 'More options': 'その他のオプション', Close: '閉じる', Play: 'プレイ', 'Switch PC': 'PC を切り替える',
    'No games found': 'ゲームが見つかりません', 'Previous games': '前のゲーム', 'Next games': '次のゲーム', Home: 'ホーム', PCs: 'PC', Settings: '設定', Games: 'ゲーム', Work: '仕事', Resume: '再開', Running: '実行中',
    'Quit game': 'ゲームを終了', Library: 'ライブラリ', Favourite: 'お気に入り', Workspaces: 'ワークスペース', Online: 'オンライン',
    'Connect to your workstation to manage workspaces.': 'ワークスペースを管理するには、ワークステーションに接続してください。' };
  const de = { 'More options': 'Weitere Optionen', Close: 'Schließen', Play: 'Spielen', 'Switch PC': 'PC wechseln',
    'No games found': 'Keine Spiele gefunden', 'Previous games': 'Vorherige Spiele', 'Next games': 'Nächste Spiele', Workspaces: 'Arbeitsbereiche', 'Connect to your workstation to manage workspaces.': 'Verbinde dich mit deiner Workstation, um Arbeitsbereiche zu verwalten.',
    Games: 'Spiele', Work: 'Arbeit', Library: 'Bibliothek', Search: 'Suchen', 'Recently played': 'Zuletzt gespielt', Home: 'Start', Settings: 'Einstellungen', Resume: 'Fortsetzen', Favourite: 'Favorit', 'Quit game': 'Spiel beenden', Wake: 'Aufwecken', Pair: 'Koppeln', 'Add PC': 'PC hinzufügen', 'Searching for PCs…': 'Suche nach PCs…', Offline: 'Offline', 'Not paired': 'Nicht gekoppelt', Running: 'Läuft',
    'Stream settings': 'Stream-Einstellungen', 'Quit game when I leave': 'Spiel beim Verlassen beenden', 'Hide this game': 'Dieses Spiel ausblenden', 'Also on Steam': 'Auch auf Steam',
    'Living-room PC': 'Wohnzimmer-PC', Resolution: 'Auflösung', 'Frame rate': 'Bildrate', 'This screen': 'Dieser Bildschirm', 'Automatic bitrate': 'Automatische Bitrate', '80 Mbps now': 'Gerade 80 Mbps', Automatic: 'Automatisch',
    Touch: 'Berührung', Direct: 'Direkt', Vibration: 'Vibration', 'On-screen controller': 'Bildschirm-Controller', Language: 'Sprache', System: 'System', 'High contrast': 'Hoher Kontrast',
    'Display and image': 'Anzeige und Bild', Controls: 'Steuerung', Audio: 'Audio', Streaming: 'Streaming', Video: 'Video' };
  const labels = lang === 'ja' ? ja : de;
  for (const element of app.querySelectorAll('[aria-label], [placeholder]')) {
    for (const key of ['aria-label', 'placeholder']) {
      const t = element.getAttribute(key);
      if (labels[t]) element.setAttribute(key, labels[t]);
    }
  }
  const walk = document.createTreeWalker(app, NodeFilter.SHOW_TEXT);
  let n; while ((n = walk.nextNode())) { const t = n.nodeValue.trim(); if (labels[t]) n.nodeValue = labels[t]; }
}

// A capable PC in the Home fixtures. ?work=0 exercises a games-only PC.
const games = [
  ['ocean-explorer', 'Ocean Explorer'], ['puzzle-night', 'Puzzle Night'], ['ember-keep', 'Ember Keep'],
  ['open-world', 'Open World'], ['space-sim', 'Space Sim'], ['retro-arcade', 'Retro Arcade'],
  ['frostline', 'Frostline'], ['music-studio', 'Music Studio'], ['ashfall', 'Ashfall'],
  ['brightwater', 'Brightwater'], ['deep-field', 'Deep Field'], ['skybound', 'Skybound'],
];
const workAvailable = Q.get('work') !== '0';
const workSelected = workAvailable && Q.get('view') === 'work';
function destinations() {
  if (!workAvailable) return '';
  return `<nav class="destinations">${['Games', 'Work'].map((label, i) => {
    const params = new URLSearchParams(Q);
    params.set('view', label.toLowerCase());
    return `<a href="?${params}" ${workSelected === Boolean(i) ? 'aria-current="page"' : ''}>${label}</a>`;
  }).join('')}</nav>`;
}

const featured = ['racing-game', 'Racing Game'];
const selectedPc = 'Living-room PC';
function homeMarkup({ phone = false, tv = false } = {}) {
  const size = tv ? 'tv' : phone ? 'phone' : 'desktop';
  const pcs = `${size}-pcs.html${location.search}`;
  const settings = `${phone ? 'phone' : 'desktop'}-settings.html${location.search}`;
  const search = `<button class="tool press" aria-label="Search" aria-controls="game-search" aria-expanded="false">${icon('search', 28, 1.7)}</button>`;
  return `<main class="home${phone ? ' phone' : ''}">
    ${phone ? statusBar() : ''}
    <div class="brand">${mark(34)}Nightjar</div>${destinations()}
    ${workSelected ? '' : search}
    <nav class="pc-tools">
      <a class="pc-link press" href="${pcs}"><span class="sr-only">Switch PC</span>${icon('pcs', 27, 1.6)}<span class="dot"></span>${selectedPc}</a>
      <a class="tool press" href="${settings}" aria-label="Settings">${icon('gear', 25, 1.55)}</a>
    </nav>
    <div class="home-page">${workSelected ? workspaceMarkup() : gamesMarkup(tv)}</div>
  </main>`;
}
const phoneHomeMarkup = () => homeMarkup({ phone: true });

// There is no attached session in this fixture. Only the authenticated controller
// can supply workspace names or grant access to actions in the native clients.
function workspaceMarkup() {
  return `<section class="feature workstation">
    <img class="workspace-art" src="${coverSrc('desktop')}" alt="">
    <div class="feature-copy">
      <h1>Workspaces</h1>
      <div class="metadata sec"><span>${selectedPc}</span><span class="dot"></span>Online</div>
      <p>Connect to your workstation to manage workspaces.</p>
    </div>
  </section>`;
}

function gamesMarkup(tv) {
  const library = [featured, ...games].map(([id, name]) =>
    `<button class="game-item" aria-haspopup="dialog"${id === featured[0] ? ' hidden' : ''}><img src="${coverSrc(id)}" alt=""><span>${name}</span></button>`).join('');
  return `<section class="feature running">
    <div class="landscape"><img src="${coverSrc(featured[0])}" alt="">
      <span class="bookmark" aria-hidden="true">${icon('screens', 23, 1.5)}</span>
    </div>
    <div class="feature-copy">
      <h1>${featured[1]}</h1>
      <div class="metadata sec"><span>${selectedPc}</span><span aria-hidden="true">·</span>Running</div>
      <div class="launch">
        <button class="play press">${icon('play', 24)}Resume</button>
        <button class="tool press" aria-label="More options" aria-haspopup="dialog">${icon('more', 26, 1.4)}</button>
      </div>
    </div>
  </section>
  <div class="library-heading">
    <h2>Library</h2>
    <input id="game-search" type="search" aria-label="Search" placeholder="Search" hidden>
    <button class="tool press" aria-label="Previous games" disabled>${icon('back')}</button>
    <button class="tool press" aria-label="Next games">${icon('right')}</button>
  </div>
  <div class="library">${library}</div>
  <p class="empty sec" hidden>No games found</p>
  ${tv ? `<footer>${hint('go', 'Play')}${hint('alt', 'Favourite')}</footer>` : ''}
  <dialog class="game-options" aria-labelledby="game-title">
    <header><h2 id="game-title"></h2>
      <form method="dialog"><button class="tool press" aria-label="Close">${icon('x')}</button></form>
    </header>
    <button class="ctl press">${icon('play')}Play</button>
    <button class="ctl press">${icon('star')}Favourite</button>
    <button class="ctl press danger">${icon('power')}Quit game</button>
  </dialog>`;
}

function mountHome({ phone = false, tv = false } = {}) {
  mount(homeMarkup({ phone, tv }), tv ? { w: 1280, h: 720, zoom: 1.5, tv } : {});
  const root = document.querySelector('#app');
  root.classList.add('home-frame');
  if (phone) root.classList.add('handset');
  const tabs = root.querySelectorAll('.destinations a');
  for (const tab of tabs) {
    tab.onkeydown = (event) => {
      if (event.key === 'ArrowLeft') tab.previousElementSibling?.focus();
      if (event.key === 'ArrowRight') tab.nextElementSibling?.focus();
    };
  }
  if (workSelected) {
    if (tv) tabs[1].focus();
    return;
  }

  // Fixture controls only change what is visible. No launcher, storage or PC calls.
  const page = root.querySelector('.home-page');
  const dialog = page.querySelector('dialog');
  const more = page.querySelector('.launch .tool');
  function options(name, running) {
    dialog.querySelector('h2').textContent = name;
    dialog.querySelector('.danger').hidden = !running;
    dialog.querySelector('.ctl').hidden = running;
    dialog.showModal();
  }
  more.onclick = () => options(featured[1], true);

  const shelf = page.querySelector('.library');
  const items = [...shelf.children];
  const [prev, next] = page.querySelectorAll('.library-heading button');
  const update = () => {
    prev.disabled = shelf.scrollLeft < 1;
    next.disabled = shelf.scrollLeft + shelf.clientWidth >= shelf.scrollWidth - 1;
  };
  new ResizeObserver(update).observe(shelf);
  shelf.onscroll = update;
  prev.onclick = () => shelf.scrollBy(-shelf.clientWidth, 0);
  next.onclick = () => shelf.scrollBy(shelf.clientWidth, 0);
  for (const item of items) item.onclick = () => options(item.textContent, item === items[0]);

  const input = page.querySelector('input');
  const search = root.querySelector('[aria-controls="game-search"]');
  input.oninput = () => {
    const term = input.value.toLocaleLowerCase().trim();
    for (const item of items) {
      // Only include the featured game when its own section has given way to search.
      item.hidden = (item === items[0] && input.hidden) || !item.textContent.toLocaleLowerCase().includes(term);
    }
    page.querySelector('.empty').hidden = items.some(item => !item.hidden);
    update();
  };
  search.onclick = () => {
    input.hidden = !input.hidden;
    search.setAttribute('aria-expanded', String(!input.hidden));
    page.querySelector('.running').hidden = !input.hidden;
    page.querySelector('h2').hidden = !input.hidden;
    page.scrollTop = 0;
    input.value = '';
    input.oninput();
    (input.hidden ? search : input).focus();
  };
  document.addEventListener('keydown', (event) => {
    if (dialog.open) return;
    if (event.key === 'Escape' && !input.hidden) search.click();
    if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === 'k') {
      event.preventDefault();
      if (input.hidden) search.click();
      input.focus();
    }
    const current = event.target;
    const play = page.querySelector('.launch .play');
    const visible = items.filter(item => !item.hidden);
    let target;
    if (current.matches('.game-item,.launch button')) {
      const row = current.matches('.game-item') ? visible : [play, more];
      if (event.key === 'ArrowRight') target = row[row.indexOf(current) + 1];
      if (event.key === 'ArrowLeft') target = row[row.indexOf(current) - 1];
    }
    if (event.key === 'ArrowDown') {
      if (current.matches('.destinations a')) target = input.hidden ? play : input;
      if (current.matches('.launch button,input')) target = visible[0];
    }
    if (event.key === 'ArrowUp') {
      if (current.matches('.game-item')) target = input.hidden ? play : input;
      if (current.matches('.launch button')) target = tabs[0] || search;
    }
    if (target) {
      event.preventDefault();
      target.focus();
    }
  });
  if (tv) {
    const initial = items.filter(item => !item.hidden)[1];
    initial.classList.add('fx');
    initial.focus({ preventScroll: true });
    initial.onblur = () => initial.classList.remove('fx');
  }
}
