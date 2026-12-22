/**
 * Deterministic 6-template vector cover generator for apps without custom cover art.
 *
 * Produces crisp, self-contained SVG covers in both portrait (2:3) and landscape (16:9)
 * orientations and in dark or light themes. Pure TypeScript so it runs identically in
 * Node SSR tests and in the browser.
 */
import { initials } from '../../lib/initials';

export const COVER_STYLES = [
  'gradient',
  'monogram',
  'emblem',
  'editorial',
  'glass',
  'geometric',
] as const;

export type CoverStyle = (typeof COVER_STYLES)[number];
export type CoverOrientation = 'portrait' | 'landscape';
export type CoverTheme = 'dark' | 'light';

export const COVER_STYLE_OPTIONS: readonly { value: '' | CoverStyle; label: string }[] = [
  { value: '', label: 'Automatic (from title)' },
  { value: 'gradient', label: 'Gradient' },
  { value: 'monogram', label: 'Monogram' },
  { value: 'emblem', label: 'Icon & emblem' },
  { value: 'editorial', label: 'Magazine editorial' },
  { value: 'glass', label: 'Frosted glass' },
  { value: 'geometric', label: 'Geometric' },
];

export interface CoverPalette {
  name: string;
  bgStart: string;
  bgMid: string;
  bgEnd: string;
  accent: string;
  accentSoft: string;
  surface: string;
  surfaceBorder: string;
  ink: string;
  inkMuted: string;
}

export interface CoverOptions {
  name: string;
  style?: CoverStyle | 'auto' | '' | null;
  orientation?: CoverOrientation;
  theme?: CoverTheme;
}

const DARK_PALETTES: readonly CoverPalette[] = [
  {
    name: 'ruby',
    bgStart: '#3d0c1f',
    bgMid: '#230b19',
    bgEnd: '#0e0b14',
    accent: '#f45d82',
    accentSoft: '#c41242',
    surface: 'rgba(255, 255, 255, 0.08)',
    surfaceBorder: 'rgba(255, 255, 255, 0.22)',
    ink: '#f6f7fb',
    inkMuted: '#d4b8c4',
  },
  {
    name: 'amber',
    bgStart: '#3f2209',
    bgMid: '#251509',
    bgEnd: '#100d0b',
    accent: '#f5b041',
    accentSoft: '#c97816',
    surface: 'rgba(255, 255, 255, 0.08)',
    surfaceBorder: 'rgba(255, 255, 255, 0.22)',
    ink: '#faf6ee',
    inkMuted: '#d8c5a8',
  },
  {
    name: 'emerald',
    bgStart: '#0b3326',
    bgMid: '#0b201b',
    bgEnd: '#0a1012',
    accent: '#45e0a0',
    accentSoft: '#199e6d',
    surface: 'rgba(255, 255, 255, 0.08)',
    surfaceBorder: 'rgba(255, 255, 255, 0.22)',
    ink: '#f0faf6',
    inkMuted: '#add4c6',
  },
  {
    name: 'ocean',
    bgStart: '#0a2d3d',
    bgMid: '#0b1c29',
    bgEnd: '#090e16',
    accent: '#4cc9f0',
    accentSoft: '#1b8ab8',
    surface: 'rgba(255, 255, 255, 0.08)',
    surfaceBorder: 'rgba(255, 255, 255, 0.22)',
    ink: '#f0f8fc',
    inkMuted: '#aecbd9',
  },
  {
    name: 'cobalt',
    bgStart: '#12244c',
    bgMid: '#101833',
    bgEnd: '#0b0d17',
    accent: '#6ea8fe',
    accentSoft: '#3466d6',
    surface: 'rgba(255, 255, 255, 0.08)',
    surfaceBorder: 'rgba(255, 255, 255, 0.22)',
    ink: '#f2f6ff',
    inkMuted: '#b7c6e6',
  },
  {
    name: 'violet',
    bgStart: '#29164d',
    bgMid: '#1a1132',
    bgEnd: '#0d0b17',
    accent: '#b388ff',
    accentSoft: '#7b4ce0',
    surface: 'rgba(255, 255, 255, 0.08)',
    surfaceBorder: 'rgba(255, 255, 255, 0.22)',
    ink: '#f6f3ff',
    inkMuted: '#c8bbe4',
  },
  {
    name: 'plum',
    bgStart: '#3d1238',
    bgMid: '#240d25',
    bgEnd: '#100a14',
    accent: '#f071c7',
    accentSoft: '#b8328e',
    surface: 'rgba(255, 255, 255, 0.08)',
    surfaceBorder: 'rgba(255, 255, 255, 0.22)',
    ink: '#fdf3fa',
    inkMuted: '#d9b5d1',
  },
  {
    name: 'slate',
    bgStart: '#222b38',
    bgMid: '#151c26',
    bgEnd: '#0b0e14',
    accent: '#94b3d6',
    accentSoft: '#526c8c',
    surface: 'rgba(255, 255, 255, 0.08)',
    surfaceBorder: 'rgba(255, 255, 255, 0.22)',
    ink: '#f3f6fa',
    inkMuted: '#b8c5d6',
  },
];

const LIGHT_PALETTES: readonly CoverPalette[] = [
  {
    name: 'ruby',
    bgStart: '#fde8ee',
    bgMid: '#f7d2dd',
    bgEnd: '#ebc0ce',
    accent: '#b0103a',
    accentSoft: '#d8456c',
    surface: 'rgba(255, 255, 255, 0.68)',
    surfaceBorder: 'rgba(130, 18, 52, 0.22)',
    ink: '#2d0815',
    inkMuted: '#63283d',
  },
  {
    name: 'amber',
    bgStart: '#fdf1dc',
    bgMid: '#f6dfb8',
    bgEnd: '#e8ca96',
    accent: '#9c5206',
    accentSoft: '#d4841c',
    surface: 'rgba(255, 255, 255, 0.68)',
    surfaceBorder: 'rgba(120, 68, 12, 0.22)',
    ink: '#2d1804',
    inkMuted: '#61411d',
  },
  {
    name: 'emerald',
    bgStart: '#e1f7ef',
    bgMid: '#c4ecdd',
    bgEnd: '#a5dec9',
    accent: '#0c6b49',
    accentSoft: '#229d70',
    surface: 'rgba(255, 255, 255, 0.68)',
    surfaceBorder: 'rgba(12, 92, 64, 0.22)',
    ink: '#07241a',
    inkMuted: '#225241',
  },
  {
    name: 'ocean',
    bgStart: '#e0f4fb',
    bgMid: '#c1e7f5',
    bgEnd: '#a2d7ec',
    accent: '#0c5f85',
    accentSoft: '#2091be',
    surface: 'rgba(255, 255, 255, 0.68)',
    surfaceBorder: 'rgba(12, 82, 114, 0.22)',
    ink: '#071f2b',
    inkMuted: '#244b5e',
  },
  {
    name: 'cobalt',
    bgStart: '#e5eeff',
    bgMid: '#cadbff',
    bgEnd: '#afc8fa',
    accent: '#1d46a8',
    accentSoft: '#4170dc',
    surface: 'rgba(255, 255, 255, 0.68)',
    surfaceBorder: 'rgba(29, 70, 168, 0.22)',
    ink: '#0c1836',
    inkMuted: '#2f4570',
  },
  {
    name: 'violet',
    bgStart: '#efe8ff',
    bgMid: '#dcd0fc',
    bgEnd: '#c7b5f6',
    accent: '#542aa8',
    accentSoft: '#7f56d9',
    surface: 'rgba(255, 255, 255, 0.68)',
    surfaceBorder: 'rgba(84, 42, 168, 0.22)',
    ink: '#1a0e33',
    inkMuted: '#473370',
  },
  {
    name: 'plum',
    bgStart: '#fbe8f6',
    bgMid: '#f2cde9',
    bgEnd: '#e6b1d9',
    accent: '#8f1b6e',
    accentSoft: '#c2439e',
    surface: 'rgba(255, 255, 255, 0.68)',
    surfaceBorder: 'rgba(143, 27, 110, 0.22)',
    ink: '#2b0922',
    inkMuted: '#5f2952',
  },
  {
    name: 'slate',
    bgStart: '#eaeff5',
    bgMid: '#d5dfeb',
    bgEnd: '#bfcddd',
    accent: '#2c4666',
    accentSoft: '#537196',
    surface: 'rgba(255, 255, 255, 0.72)',
    surfaceBorder: 'rgba(44, 70, 102, 0.22)',
    ink: '#111a26',
    inkMuted: '#3b4d63',
  },
];

export function isCoverStyle(value: unknown): value is CoverStyle {
  return typeof value === 'string' && (COVER_STYLES as readonly string[]).includes(value);
}

/** Deterministic 32-bit FNV-1a hash over normalized title text. */
export function hashTitle(name: string): number {
  const key = name.trim().toLowerCase();
  let hash = 0x811c9dc5;
  for (let i = 0; i < key.length; i++) {
    hash ^= key.charCodeAt(i);
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return hash >>> 0;
}

/** Resolve explicit override or pick one of the 6 cover templates deterministically from title hash. */
export function resolveCoverStyle(name: string, override?: string | null): CoverStyle {
  if (isCoverStyle(override)) return override;
  const hash = hashTitle(name);
  return COVER_STYLES[hash % COVER_STYLES.length] ?? 'gradient';
}

export function coverPalette(name: string, theme: CoverTheme = 'dark'): CoverPalette {
  const list = theme === 'light' ? LIGHT_PALETTES : DARK_PALETTES;
  const hash = hashTitle(name);
  // Mix higher bits so style (mod 6) and palette (mod 8) remain independent.
  const index = ((hash >>> 5) ^ hash) % list.length;
  return list[index] ?? (list[0] as CoverPalette);
}

function escapeXml(text: string): string {
  return text
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#39;');
}

function wrapTitle(name: string, maxChars: number, maxLines: number): string[] {
  const cleaned = name.trim().replace(/\s+/g, ' ');
  if (!cleaned) return ['Untitled'];
  const words = cleaned.split(' ');
  const lines: string[] = [];
  let current = '';
  for (const word of words) {
    const candidate = current ? `${current} ${word}` : word;
    if (candidate.length <= maxChars) {
      current = candidate;
    } else {
      if (current) lines.push(current);
      if (lines.length >= maxLines) break;
      current = word.length > maxChars ? `${word.slice(0, Math.max(1, maxChars - 1))}…` : word;
    }
  }
  if (current && lines.length < maxLines) lines.push(current);
  if (lines.length === maxLines && words.join(' ').length > lines.join(' ').length) {
    const last = lines[maxLines - 1] ?? '';
    if (!last.endsWith('…')) {
      lines[maxLines - 1] = `${last.slice(0, Math.max(1, maxChars - 1))}…`;
    }
  }
  return lines;
}

function emblemPath(name: string, hash: number): string {
  const key = name.trim().toLowerCase();
  if (key === 'desktop') {
    return '<rect x="-38" y="-28" width="76" height="48" rx="6" fill="none" stroke="currentColor" stroke-width="5"/><line x1="-18" y1="32" x2="18" y2="32" stroke="currentColor" stroke-width="5" stroke-linecap="round"/><line x1="0" y1="20" x2="0" y2="32" stroke="currentColor" stroke-width="5"/>';
  }
  if (key.includes('big picture')) {
    return '<path d="M-38 8 C-38 -14 -24 -22 -10 -22 L10 -22 C24 -22 38 -14 38 8 C38 22 28 28 18 20 L10 12 L-10 12 L-18 20 C-28 28 -38 22 -38 8 Z" fill="none" stroke="currentColor" stroke-width="5"/><line x1="-20" y1="-4" x2="-10" y2="-4" stroke="currentColor" stroke-width="4" stroke-linecap="round"/><line x1="-15" y1="-9" x2="-15" y2="1" stroke="currentColor" stroke-width="4" stroke-linecap="round"/><circle cx="15" cy="-7" r="3" fill="currentColor"/><circle cx="22" cy="0" r="3" fill="currentColor"/>';
  }
  const kind = (hash >>> 9) % 4;
  if (kind === 0) {
    // Shield emblem
    return '<path d="M0 -36 L30 -24 L30 2 C30 22 15 32 0 38 C-15 32 -30 22 -30 2 L-30 -24 Z" fill="none" stroke="currentColor" stroke-width="5" stroke-linejoin="round"/><path d="M0 -18 L12 0 L0 18 L-12 0 Z" fill="currentColor" opacity="0.85"/>';
  }
  if (kind === 1) {
    // Compass / star emblem
    return '<circle cx="0" cy="0" r="34" fill="none" stroke="currentColor" stroke-width="4.5"/><polygon points="0,-24 7,-7 24,0 7,7 0,24 -7,7 -24,0 -7,-7" fill="currentColor" opacity="0.9"/>';
  }
  if (kind === 2) {
    // Layered prism / diamond emblem
    return '<polygon points="0,-36 34,0 0,36 -34,0" fill="none" stroke="currentColor" stroke-width="5"/><polygon points="0,-18 18,0 0,18 -18,0" fill="currentColor" opacity="0.85"/>';
  }
  // Controller / arcade emblem
  return '<rect x="-34" y="-22" width="68" height="44" rx="14" fill="none" stroke="currentColor" stroke-width="5"/><line x1="-18" y1="0" x2="-6" y2="0" stroke="currentColor" stroke-width="4.5" stroke-linecap="round"/><line x1="-12" y1="-6" x2="-12" y2="6" stroke="currentColor" stroke-width="4.5" stroke-linecap="round"/><circle cx="12" cy="-4" r="3.5" fill="currentColor"/><circle cx="20" cy="4" r="3.5" fill="currentColor"/>';
}

function titleLinesMarkup(
  lines: string[],
  x: number,
  y: number,
  fontSize: number,
  lineHeight: number,
  fill: string,
  anchor: 'start' | 'middle' = 'start',
  weight = 700,
): string {
  return lines
    .map(
      (line, idx) =>
        `<text x="${x}" y="${y + idx * lineHeight}" text-anchor="${anchor}" fill="${fill}" font-family="system-ui, -apple-system, 'Segoe UI', sans-serif" font-size="${fontSize}" font-weight="${weight}" letter-spacing="-0.02em">${escapeXml(line)}</text>`,
    )
    .join('');
}

/** Generate a self-contained deterministic SVG string for the given cover options. */
export function generateCoverSvg(options: CoverOptions): string {
  const orientation: CoverOrientation = options.orientation === 'landscape' ? 'landscape' : 'portrait';
  const theme: CoverTheme = options.theme === 'light' ? 'light' : 'dark';
  const style = resolveCoverStyle(options.name, options.style);
  const palette = coverPalette(options.name, theme);
  const hash = hashTitle(options.name);
  const mono = escapeXml(initials(options.name));
  const label = options.name.trim() || 'App';
  const landscape = orientation === 'landscape';
  const W = landscape ? 640 : 400;
  const H = landscape ? 360 : 600;
  const uid = `c${hash.toString(36)}`;
  const lines = wrapTitle(label, landscape ? 22 : 14, 2);

  let body = '';

  if (style === 'gradient') {
    const cx1 = landscape ? 140 : 70;
    const cy1 = landscape ? 60 : 90;
    const cx2 = landscape ? 540 : 340;
    const cy2 = landscape ? 300 : 500;
    const r1 = landscape ? 260 : 240;
    const r2 = landscape ? 220 : 220;
    body = `
      <defs>
        <linearGradient id="${uid}-bg" x1="0%" y1="0%" x2="100%" y2="100%">
          <stop offset="0%" stop-color="${palette.bgStart}"/>
          <stop offset="55%" stop-color="${palette.bgMid}"/>
          <stop offset="100%" stop-color="${palette.bgEnd}"/>
        </linearGradient>
        <radialGradient id="${uid}-orb1" cx="50%" cy="50%" r="50%">
          <stop offset="0%" stop-color="${palette.accent}" stop-opacity="0.55"/>
          <stop offset="100%" stop-color="${palette.accent}" stop-opacity="0"/>
        </radialGradient>
        <radialGradient id="${uid}-orb2" cx="50%" cy="50%" r="50%">
          <stop offset="0%" stop-color="${palette.accentSoft}" stop-opacity="0.48"/>
          <stop offset="100%" stop-color="${palette.accentSoft}" stop-opacity="0"/>
        </radialGradient>
      </defs>
      <rect width="${W}" height="${H}" fill="url(#${uid}-bg)"/>
      <circle cx="${cx1}" cy="${cy1}" r="${r1}" fill="url(#${uid}-orb1)"/>
      <circle cx="${cx2}" cy="${cy2}" r="${r2}" fill="url(#${uid}-orb2)"/>
      <path d="M0 ${H * 0.62} Q ${W * 0.45} ${H * 0.48} ${W} ${H * 0.68}" fill="none" stroke="${palette.surfaceBorder}" stroke-width="1.5"/>
      <path d="M0 ${H * 0.7} Q ${W * 0.55} ${H * 0.56} ${W} ${H * 0.78}" fill="none" stroke="${palette.surfaceBorder}" stroke-width="1" opacity="0.65"/>
      <text x="${landscape ? 42 : 34}" y="${landscape ? 116 : 168}" fill="${palette.accent}" opacity="0.28" font-family="system-ui, -apple-system, 'Segoe UI', sans-serif" font-size="${landscape ? 92 : 120}" font-weight="800" letter-spacing="-0.04em">${mono}</text>
      ${titleLinesMarkup(lines, landscape ? 42 : 34, landscape ? H - 72 : H - 94, landscape ? 34 : 32, landscape ? 40 : 38, palette.ink)}
    `;
  } else if (style === 'monogram') {
    const cx = W / 2;
    const cy = landscape ? H * 0.46 : H * 0.44;
    const fontSize = mono.length > 2 ? (landscape ? 112 : 118) : (landscape ? 148 : 164);
    body = `
      <defs>
        <linearGradient id="${uid}-bg" x1="0%" y1="0%" x2="0%" y2="100%">
          <stop offset="0%" stop-color="${palette.bgStart}"/>
          <stop offset="100%" stop-color="${palette.bgEnd}"/>
        </linearGradient>
      </defs>
      <rect width="${W}" height="${H}" fill="url(#${uid}-bg)"/>
      <rect x="20" y="20" width="${W - 40}" height="${H - 40}" rx="18" fill="none" stroke="${palette.surfaceBorder}" stroke-width="1.5"/>
      <rect x="30" y="30" width="${W - 60}" height="${H - 60}" rx="12" fill="none" stroke="${palette.accent}" stroke-opacity="0.3" stroke-width="1"/>
      <text x="${cx}" y="${cy + fontSize * 0.34}" text-anchor="middle" fill="${palette.ink}" font-family="system-ui, -apple-system, 'Segoe UI', sans-serif" font-size="${fontSize}" font-weight="800" letter-spacing="-0.03em">${mono}</text>
      <line x1="${cx - 44}" y1="${landscape ? H - 72 : H - 104}" x2="${cx + 44}" y2="${landscape ? H - 72 : H - 104}" stroke="${palette.accent}" stroke-width="3" stroke-linecap="round"/>
      ${titleLinesMarkup([lines[0] ?? 'App'], cx, landscape ? H - 40 : H - 62, landscape ? 22 : 22, 26, palette.inkMuted, 'middle', 600)}
    `;
  } else if (style === 'emblem') {
    const cx = W / 2;
    const cy = landscape ? H * 0.42 : H * 0.43;
    const badgeR = landscape ? 72 : 84;
    const scale = landscape ? 1.15 : 1.3;
    body = `
      <defs>
        <radialGradient id="${uid}-bg" cx="50%" cy="40%" r="75%">
          <stop offset="0%" stop-color="${palette.bgStart}"/>
          <stop offset="65%" stop-color="${palette.bgMid}"/>
          <stop offset="100%" stop-color="${palette.bgEnd}"/>
        </radialGradient>
      </defs>
      <rect width="${W}" height="${H}" fill="url(#${uid}-bg)"/>
      <circle cx="${cx}" cy="${cy}" r="${badgeR + 28}" fill="none" stroke="${palette.surfaceBorder}" stroke-width="1" stroke-dasharray="6 8"/>
      <circle cx="${cx}" cy="${cy}" r="${badgeR}" fill="${palette.surface}" stroke="${palette.accent}" stroke-width="2.5"/>
      <g transform="translate(${cx}, ${cy}) scale(${scale})" color="${palette.ink}">
        ${emblemPath(label, hash)}
      </g>
      ${titleLinesMarkup(lines, cx, landscape ? H - 64 : H - 96, landscape ? 28 : 28, landscape ? 34 : 34, palette.ink, 'middle', 700)}
    `;
  } else if (style === 'editorial') {
    const issueNo = String((hash % 99) + 1).padStart(2, '0');
    const pad = landscape ? 36 : 30;
    body = `
      <rect width="${W}" height="${H}" fill="${palette.bgEnd}"/>
      <rect x="0" y="0" width="${W}" height="${landscape ? 116 : 210}" fill="${palette.bgStart}"/>
      <rect x="${pad}" y="${landscape ? 104 : 198}" width="${W - pad * 2}" height="4" fill="${palette.accent}"/>
      <text x="${pad}" y="${pad + 14}" fill="${palette.inkMuted}" font-family="ui-monospace, Consolas, monospace" font-size="14" font-weight="600" letter-spacing="0.16em">EDITION ${issueNo}</text>
      <text x="${W - pad}" y="${pad + 14}" text-anchor="end" fill="${palette.accent}" font-family="ui-monospace, Consolas, monospace" font-size="14" font-weight="700" letter-spacing="0.12em">${mono}</text>
      <text x="${pad}" y="${landscape ? 88 : 164}" fill="${palette.ink}" opacity="0.16" font-family="system-ui, -apple-system, 'Segoe UI', sans-serif" font-size="${landscape ? 58 : 88}" font-weight="900" letter-spacing="-0.04em">${mono}</text>
      ${titleLinesMarkup(lines, pad, landscape ? 186 : 292, landscape ? 44 : 42, landscape ? 50 : 48, palette.ink, 'start', 800)}
      <line x1="${pad}" y1="${H - 46}" x2="${W - pad}" y2="${H - 46}" stroke="${palette.surfaceBorder}" stroke-width="1"/>
      <text x="${pad}" y="${H - 22}" fill="${palette.inkMuted}" font-family="ui-monospace, Consolas, monospace" font-size="13" letter-spacing="0.14em">LIBRARY</text>
    `;
  } else if (style === 'glass') {
    const cardX = landscape ? 44 : 28;
    const cardY = landscape ? 34 : 44;
    const cardW = W - cardX * 2;
    const cardH = H - cardY * 2;
    body = `
      <defs>
        <linearGradient id="${uid}-bg" x1="0%" y1="0%" x2="100%" y2="100%">
          <stop offset="0%" stop-color="${palette.bgStart}"/>
          <stop offset="100%" stop-color="${palette.bgEnd}"/>
        </linearGradient>
        <radialGradient id="${uid}-g1" cx="50%" cy="50%" r="50%">
          <stop offset="0%" stop-color="${palette.accent}" stop-opacity="0.72"/>
          <stop offset="100%" stop-color="${palette.accent}" stop-opacity="0"/>
        </radialGradient>
        <radialGradient id="${uid}-g2" cx="50%" cy="50%" r="50%">
          <stop offset="0%" stop-color="${palette.accentSoft}" stop-opacity="0.65"/>
          <stop offset="100%" stop-color="${palette.accentSoft}" stop-opacity="0"/>
        </radialGradient>
      </defs>
      <rect width="${W}" height="${H}" fill="url(#${uid}-bg)"/>
      <circle cx="${W * 0.22}" cy="${H * 0.24}" r="${landscape ? 160 : 175}" fill="url(#${uid}-g1)"/>
      <circle cx="${W * 0.78}" cy="${H * 0.76}" r="${landscape ? 170 : 185}" fill="url(#${uid}-g2)"/>
      <rect x="${cardX}" y="${cardY}" width="${cardW}" height="${cardH}" rx="24" fill="${palette.surface}" stroke="${palette.surfaceBorder}" stroke-width="1.5"/>
      <rect x="${cardX + 24}" y="${cardY + 24}" width="64" height="64" rx="16" fill="${palette.accent}" fill-opacity="0.24" stroke="${palette.accent}" stroke-width="1.5"/>
      <text x="${cardX + 56}" y="${cardY + 66}" text-anchor="middle" fill="${palette.ink}" font-family="system-ui, -apple-system, 'Segoe UI', sans-serif" font-size="28" font-weight="800">${mono}</text>
      ${titleLinesMarkup(lines, cardX + 24, cardY + cardH - (lines.length > 1 ? 66 : 34), landscape ? 32 : 30, landscape ? 38 : 36, palette.ink, 'start', 700)}
    `;
  } else {
    // geometric
    const splitX = landscape ? Math.round(W * 0.54) : Math.round(W * 0.5);
    const splitY = landscape ? Math.round(H * 0.5) : Math.round(H * 0.48);
    body = `
      <rect width="${W}" height="${H}" fill="${palette.bgEnd}"/>
      <polygon points="0,0 ${W},0 ${W},${splitY} 0,${splitY + (landscape ? 60 : 110)}" fill="${palette.bgStart}"/>
      <circle cx="${splitX}" cy="${landscape ? 110 : 190}" r="${landscape ? 92 : 112}" fill="${palette.accentSoft}" opacity="0.42"/>
      <circle cx="${splitX + (landscape ? 64 : 52)}" cy="${landscape ? 164 : 250}" r="${landscape ? 58 : 74}" fill="${palette.accent}" opacity="0.34"/>
      <rect x="${landscape ? 36 : 30}" y="${landscape ? 34 : 36}" width="56" height="8" rx="4" fill="${palette.accent}"/>
      <text x="${W - (landscape ? 36 : 30)}" y="${landscape ? 68 : 74}" text-anchor="end" fill="${palette.ink}" font-family="system-ui, -apple-system, 'Segoe UI', sans-serif" font-size="36" font-weight="800" opacity="0.88">${mono}</text>
      ${titleLinesMarkup(lines, landscape ? 36 : 30, landscape ? H - 72 : H - 96, landscape ? 34 : 32, landscape ? 40 : 38, palette.ink, 'start', 700)}
    `;
  }

  return `<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 ${W} ${H}" width="${W}" height="${H}" role="img" aria-label="${escapeXml(label)}">${body}</svg>`;
}

/** Encode the deterministic SVG cover as a self-contained data URL suitable for `<img src>`. */
export function generateCoverDataUrl(options: CoverOptions): string {
  return `data:image/svg+xml;charset=utf-8,${encodeURIComponent(generateCoverSvg(options))}`;
}
