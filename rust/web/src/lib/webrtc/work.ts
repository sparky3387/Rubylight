// Standalone Browser Workstation client (docs/designs/32-workstation-mode.md, §§3–4).
//
// Strictly isolated from the admin console, /play/ and /guest/:
// * Authorizes only via POST /work/auth with `credentials: 'omit'` (never reads or sends
//   admin-console cookies, CSRF tokens, or /guest invite hashes).
// * Holds an expiring grant token in memory only and refuses stale or expired grants.
// * Signals over `/work/signal` using the dedicated `rubylight.work.v1` subprotocol.
// * Exposes clipboard, file transfer, playback and microphone controls only when BOTH
//   browser-supported AND explicitly host-granted (and never for view-only sessions).

import { neutral } from '../neutral';
import { Held, INPUT_LABEL, INPUT_OPTIONS, MoveQueue, type InputMessage } from './input';
import { Signalling, SignallingError, type Message } from './signalling';
import type { SurfaceInputStream } from './surface-input';

export const WORK_PROTOCOL = 'rubylight.work.v1';
export const WORK_AUTH_ENDPOINT = '/work/auth';
export const WORK_CONTROL_LABEL = 'work-control';
export const WORK_AUDIO_TRACK_ID = 'work-audio';
export const WORK_AUTH_CODE_BYTES = 64;
export const WORK_DEVICE_NAME_MAX_BYTES = 96;
export const WORK_FILE_CHUNK_BYTES = 16 * 1024;
export const WORK_FILE_MAX_BYTES = 64 * 1024 * 1024;
export const WORK_CLIPBOARD_IMAGE_MAX_BYTES = 8 * 1024 * 1024;
export const WORK_CLIPBOARD_IMAGE_MAX_PIXELS = 8 * 1024 * 1024;
export const WORK_CLIPBOARD_IMAGE_MAX_RGBA_BYTES = WORK_CLIPBOARD_IMAGE_MAX_PIXELS * 4;
export const WORK_CLIPBOARD_IMAGE_MAX_DIM = 8192;
export const WORK_SCTP_MAX_SINGLE_BYTES = 48 * 1024;
export const WORK_FRAGMENT_CHUNK_BYTES = 32 * 1024;
export const WORK_FRAGMENT_TTL_MS = 15_000;
export const WORK_FRAGMENT_MAX_ID_BYTES = 128;
const WORK_FRAGMENT_MAX_TOTAL_BYTES = 12 * 1024 * 1024;
const WORK_FRAGMENT_MAX_CHUNKS = Math.ceil(WORK_FRAGMENT_MAX_TOTAL_BYTES / WORK_FRAGMENT_CHUNK_BYTES);
const WORK_FRAGMENT_MAX_CONCURRENT = 4;
const WORK_FILE_HIGH_WATER_BYTES = 256 * 1024;
export const MAX_CONCURRENT_DOWNLOADS = 4;
export const MAX_TOTAL_DOWNLOAD_BYTES = 128 * 1024 * 1024;
const MAX_CANCELLED_TRANSFERS = 256;
const MAX_WORK_PRESENTATIONS = 36;
const MAX_QUEUED_CONTROL_RPCS = 32;
const DEFAULT_CONTROL_RPC_TIMEOUT_MS = 15_000;
const DEFAULT_UPLOAD_ACK_TIMEOUT_MS = 30_000;
const DEFAULT_DOWNLOAD_START_TIMEOUT_MS = 30_000;
const DEFAULT_TERMINAL_ACK_TIMEOUT_MS = 2_500;
const ICE_DISCONNECTED_GRACE_MS = 2_500;
export const WORK_DISPLAY_MIN_DIM = 200;
export const WORK_DISPLAY_MAX_DIM = 8192;
export const WORK_DISPLAY_MIN_SCALE = 100;
export const WORK_DISPLAY_MAX_SCALE = 500;
export const ALLOWED_CLIPBOARD_IMAGE_MIMES: ReadonlySet<string> = new Set([
  'image/png',
  'image/jpeg',
  'image/webp',
]);
export const INPUT_RELEASE_SHORTCUT_LABEL = 'Ctrl+Alt+Shift+R';

export type WorkRole = 'controller' | 'viewer';
export type WorkPhase = 'auth' | 'approving' | 'connecting' | 'streaming' | 'disconnected' | 'ended';
export type WorkNetworkPath = 'lan' | 'wan' | 'unknown';
export type WorkTheme = 'system' | 'light' | 'dark';

export interface WorkBrowserPermissions {
  control: boolean;
  clipboardRead: boolean;
  clipboardWrite: boolean;
  clipboardImage: boolean;
  filesRead: boolean;
  filesWrite: boolean;
  playback: boolean;
  microphone: boolean;
  handoff: boolean;
  manageAudience: boolean;
  restartWorkstation: boolean;
  endWorkstation: boolean;
}

export interface WorkBrowserCapabilities {
  secureContext: boolean;
  clipboardRead: boolean;
  clipboardWrite: boolean;
  clipboardImageRead?: boolean;
  clipboardImageWrite?: boolean;
  filePicker: boolean;
  audioOutput: boolean;
  microphone: boolean;
  fullscreen: boolean;
  pointerLock: boolean;
}

export interface EffectiveWorkCapabilities {
  control: boolean;
  clipboardRead: boolean;
  clipboardWrite: boolean;
  clipboardImage: boolean;
  filesRead: boolean;
  filesWrite: boolean;
  playback: boolean;
  microphone: boolean;
  handoff: boolean;
  manageAudience: boolean;
  restartWorkstation: boolean;
  endWorkstation: boolean;
}

export type WorkDisplayOrientation = 0 | 90 | 180 | 270;

export interface WorkDisplayTarget {
  id: string;
  label: string;
  width: number;
  height: number;
  scalePercent?: number;
  orientation?: WorkDisplayOrientation;
  primary: boolean;
}

export interface WorkDisplayConfig {
  displayId: string;
  width: number;
  height: number;
  scalePercent: number;
  orientation: WorkDisplayOrientation;
}

export interface WorkPresentationTarget {
  id: string;
  kind: 'desktop' | 'apps' | 'single_app';
  label: string;
}

export interface WorkAudienceMember {
  id: string;
  name: string;
  role: WorkRole;
  path: WorkNetworkPath;
  presentationLabel?: string | null;
}

export interface WorkIndicators {
  microphoneActive: boolean;
  recordingActive: boolean;
  sharingDesktop: boolean;
  viewerCount: number;
  inputCaptured: boolean;
}

export interface WorkSharedFolder {
  id: number;
  name: string;
  readOnly: boolean;
}

export interface WorkFolderEntry {
  name: string;
  path: string;
  kind: 'file' | 'directory';
  size: number;
  modifiedAtMs?: number;
}

export interface WorkFolderListing {
  shareId: number;
  path: string;
  entries: WorkFolderEntry[];
  nextCursor?: string;
}

export interface WorkSharedFoldersResult {
  folders: WorkSharedFolder[];
  policyRevision?: number;
}

export interface WorkClipboardImage {
  mime: string;
  dataBase64: string;
  bytes: Uint8Array;
  byteLength: number;
  receivedAtMs: number;
}

export interface WorkFileDownloaded {
  transferId: string;
  name: string;
  mime: string;
  bytes: Uint8Array;
  totalBytes: number;
}

export interface WorkFileSendOptions {
  shareId?: number;
  path?: string;
  transferId?: string;
  signal?: AbortSignal;
  ackTimeoutMs?: number;
}

export interface WorkTerminalCommandResult {
  confirmed: boolean;
  rejected?: boolean;
  message?: string;
}

export interface WorkAuthGrant {
  grantToken: string;
  expiresAtMs: number;
  hostName: string;
  generation: number;
  role: WorkRole;
  deviceName: string;
  path: WorkNetworkPath;
  permissions: WorkBrowserPermissions;
  displays: WorkDisplayTarget[];
  presentations: WorkPresentationTarget[];
  activeDisplayId: string | null;
  activePresentationId: string | null;
  audience: WorkAudienceMember[];
  affectedApps: string[];
  sharedFolders?: WorkSharedFolder[];
  approvalRequired: boolean;
  approvalPending: boolean;
  approvalExpiresAtMs: number | null;
}

export interface WorkAuthRequest {
  code: string;
  deviceName: string;
  requestedRole: WorkRole;
}

export interface WorkDiagnosticItem {
  id: string;
  label: string;
  state: 'ok' | 'warn' | 'blocked' | 'info';
  detail: string;
  recovery?: string;
}

export interface WorkEnding {
  code: string;
  message: string;
  recoverable: boolean;
  recoveryStep: string;
  /** True when the workstation session itself remains running on the PC (normal disconnect). */
  workstationPreserved: boolean;
  /** True when a lifecycle command was sent locally without explicit host confirmation yet. */
  unconfirmed?: boolean;
}

export interface WorkFileOfferEntry {
  name: string;
  size: number;
  mime?: string;
}

export interface WorkFileOffer {
  transferId: string;
  files: WorkFileOfferEntry[];
  totalBytes: number;
}

export type WorkFileTransferState =
  | 'offered'
  | 'accepted'
  | 'in_progress'
  | 'verifying'
  | 'completed'
  | 'rejected'
  | 'failed'
  | 'cancelled';

export interface WorkFileTransferUpdate {
  transferId: string;
  state: WorkFileTransferState;
  name?: string;
  bytesTransferred?: number;
  totalBytes?: number;
  message?: string;
}

export interface WorkFileSendResult {
  transferId: string;
  name: string;
  totalBytes: number;
  totalChunks: number;
  sha256: string;
}

export interface WorkFileSendInput {
  name: string;
  size: number;
  type?: string;
  arrayBuffer(): Promise<ArrayBuffer>;
}

export const EMPTY_WORK_PERMISSIONS: Readonly<WorkBrowserPermissions> = Object.freeze({
  control: false,
  clipboardRead: false,
  clipboardWrite: false,
  clipboardImage: false,
  filesRead: false,
  filesWrite: false,
  playback: false,
  microphone: false,
  handoff: false,
  manageAudience: false,
  restartWorkstation: false,
  endWorkstation: false,
});

export function workSignalUrl(page: { protocol: string; host: string }): string {
  return `${page.protocol === 'https:' ? 'wss' : 'ws'}://${page.host}/work/signal`;
}

/**
 * Always-usable local input release shortcut: Ctrl+Alt+Shift+R (primary workstation release)
 * or Ctrl+Alt+Shift+Z (Moonlight compatibility).
 */
export function isInputReleaseShortcut(event: Pick<KeyboardEvent, 'ctrlKey' | 'altKey' | 'shiftKey' | 'code'>): boolean {
  return Boolean(event.ctrlKey && event.altKey && event.shiftKey && (event.code === 'KeyR' || event.code === 'KeyZ'));
}

export interface ParsedAgentHotkey {
  ctrl: boolean;
  alt: boolean;
  shift: boolean;
  meta: boolean;
  code: string;
  key: string;
}

const NAMED_HOTKEY_CODES: Readonly<Record<string, string>> = {
  esc: 'Escape',
  escape: 'Escape',
  space: 'Space',
  spacebar: 'Space',
  pause: 'Pause',
  break: 'Pause',
  tab: 'Tab',
  enter: 'Enter',
  return: 'Enter',
  backspace: 'Backspace',
  bksp: 'Backspace',
  delete: 'Delete',
  del: 'Delete',
  insert: 'Insert',
  ins: 'Insert',
  home: 'Home',
  end: 'End',
  pageup: 'PageUp',
  pgup: 'PageUp',
  pagedown: 'PageDown',
  pgdn: 'PageDown',
  left: 'ArrowLeft',
  arrowleft: 'ArrowLeft',
  right: 'ArrowRight',
  arrowright: 'ArrowRight',
  up: 'ArrowUp',
  arrowup: 'ArrowUp',
  down: 'ArrowDown',
  arrowdown: 'ArrowDown',
  capslock: 'CapsLock',
  caps: 'CapsLock',
  printscreen: 'PrintScreen',
  prtsc: 'PrintScreen',
};

/** Parses a configured panic hotkey string such as `"Ctrl+Alt+Esc"` or `"Ctrl+Alt+Shift+K"`. */
export function parseAgentHotkey(spec: string | null | undefined): ParsedAgentHotkey | null {
  const raw = (spec ?? '').trim();
  if (!raw) return null;
  const parts = raw
    .split('+')
    .map((part) => part.trim())
    .filter(Boolean);
  if (parts.length === 0) return null;
  let ctrl = false;
  let alt = false;
  let shift = false;
  let meta = false;
  let mainToken = '';
  for (const part of parts) {
    const lower = part.toLowerCase();
    if (lower === 'ctrl' || lower === 'control') ctrl = true;
    else if (lower === 'alt' || lower === 'option' || lower === 'menu') alt = true;
    else if (lower === 'shift') shift = true;
    else if (lower === 'meta' || lower === 'win' || lower === 'super' || lower === 'cmd' || lower === 'command') meta = true;
    else if (!mainToken) mainToken = part;
    else return null;
  }
  if (!mainToken) return null;
  const lower = mainToken.toLowerCase();
  if (lower in NAMED_HOTKEY_CODES) {
    const code = NAMED_HOTKEY_CODES[lower]!;
    return {
      ctrl,
      alt,
      shift,
      meta,
      code,
      key: code === 'Space' ? ' ' : code.toLowerCase(),
    };
  }
  if (/^[a-z]$/i.test(mainToken)) {
    return { ctrl, alt, shift, meta, code: `Key${mainToken.toUpperCase()}`, key: lower };
  }
  if (/^[0-9]$/.test(mainToken)) {
    return { ctrl, alt, shift, meta, code: `Digit${mainToken}`, key: mainToken };
  }
  if (/^f([1-9]|1[0-9]|2[0-4])$/i.test(mainToken)) {
    const fn = mainToken.toUpperCase();
    return { ctrl, alt, shift, meta, code: fn, key: fn.toLowerCase() };
  }
  return { ctrl, alt, shift, meta, code: mainToken, key: lower };
}

interface CachedAgentHotkey {
  ctrl: boolean;
  alt: boolean;
  shift: boolean;
  meta: boolean;
  codeLower: string;
  key: string;
}

function toCachedHotkey(parsed: ParsedAgentHotkey | null): CachedAgentHotkey | null {
  if (!parsed) return null;
  return {
    ctrl: parsed.ctrl,
    alt: parsed.alt,
    shift: parsed.shift,
    meta: parsed.meta,
    codeLower: parsed.code.toLowerCase(),
    key: parsed.key,
  };
}

const DEFAULT_PANIC_HOTKEY = toCachedHotkey(parseAgentHotkey('Ctrl+Alt+Esc'))!;
let cachedHotkeySpec: string | null | undefined = undefined;
let cachedHotkeyValue: CachedAgentHotkey | null = null;

function resolveCachedHotkey(spec: string | null | undefined): CachedAgentHotkey | null {
  if (spec === cachedHotkeySpec) return cachedHotkeyValue;
  cachedHotkeySpec = spec;
  cachedHotkeyValue = toCachedHotkey(parseAgentHotkey(spec));
  return cachedHotkeyValue;
}

function matchesCachedHotkey(
  event: Pick<KeyboardEvent, 'ctrlKey' | 'altKey' | 'shiftKey' | 'metaKey' | 'code' | 'key'>,
  parsed: CachedAgentHotkey,
): boolean {
  if (
    Boolean(event.ctrlKey) !== parsed.ctrl ||
    Boolean(event.altKey) !== parsed.alt ||
    Boolean(event.shiftKey) !== parsed.shift ||
    Boolean(event.metaKey) !== parsed.meta
  ) {
    return false;
  }
  const eventCode = event.code ? event.code.trim() : '';
  if (eventCode && eventCode.toLowerCase() === parsed.codeLower) return true;
  const eventKey = event.key ? event.key.toLowerCase() : '';
  if (eventKey && eventKey === parsed.key) return true;
  return false;
}

/** Checks whether a keyboard event matches a parsed hotkey specification. */
export function matchesHotkeySpec(
  event: Pick<KeyboardEvent, 'ctrlKey' | 'altKey' | 'shiftKey' | 'metaKey' | 'code' | 'key'>,
  spec: string | null | undefined,
): boolean {
  const parsed = resolveCachedHotkey(spec);
  return parsed !== null && matchesCachedHotkey(event, parsed);
}

export type WorkUploadDestination =
  | {
      allowed: true;
      target: 'share';
      shareId: number;
      shareName: string;
      path: string;
    }
  | {
      allowed: true;
      target: 'clipboard';
      shareId: null;
      path: '';
    }
  | {
      allowed: false;
      code: 'files-write-denied' | 'share-read-only' | 'clipboard-write-denied';
      reason: string;
    };

/**
 * Mirrors host `upload_target` (`rust/host/stream/src/workstation/services/files/browser.rs`):
 * uploading to a shared folder requires `filesWrite` + a writable share; uploading without an
 * active share targets the workstation clipboard and additionally requires `clipboardWrite` and an
 * empty folder path.
 */
export function resolveWorkUploadDestination(params: {
  filesWrite: boolean;
  clipboardWrite: boolean;
  activeShare: WorkSharedFolder | null;
  path?: string;
  hasWritableShare?: boolean;
}): WorkUploadDestination {
  if (!params.filesWrite) {
    return {
      allowed: false,
      code: 'files-write-denied',
      reason: 'File uploads are not granted for this workstation session.',
    };
  }
  if (params.activeShare) {
    if (!params.activeShare.readOnly) {
      return {
        allowed: true,
        target: 'share',
        shareId: params.activeShare.id,
        shareName: params.activeShare.name,
        path: params.path ?? '',
      };
    }
    return {
      allowed: false,
      code: 'share-read-only',
      reason: params.hasWritableShare
        ? `${params.activeShare.name} is read-only. Select a writable shared folder to upload files.`
        : params.clipboardWrite
          ? `${params.activeShare.name} is read-only. No writable shared folder is currently configured.`
          : `${params.activeShare.name} is read-only. No writable shared folder is available, and clipboard uploads require Write clipboard permission.`,
    };
  }
  if (params.clipboardWrite) {
    return {
      allowed: true,
      target: 'clipboard',
      shareId: null,
      path: '',
    };
  }
  return {
    allowed: false,
    code: 'clipboard-write-denied',
    reason:
      'No writable shared folder is available, and clipboard file uploads require Write clipboard permission. Add a writable shared folder or grant Write clipboard access in Workstations.',
  };
}

/**
 * Local emergency-takeover shortcut matcher for `/work/`: always intercepts `Ctrl+Alt+Esc`
 * and also matches `agentHotkey` when a custom hotkey is configured on the host.
 */
export function isAgentPanicShortcut(
  event: Pick<KeyboardEvent, 'ctrlKey' | 'altKey' | 'shiftKey' | 'metaKey' | 'code' | 'key'>,
  agentHotkey?: string | null,
): boolean {
  if (matchesCachedHotkey(event, DEFAULT_PANIC_HOTKEY)) return true;
  if (agentHotkey) {
    const parsed = resolveCachedHotkey(agentHotkey);
    if (parsed !== null && matchesCachedHotkey(event, parsed)) return true;
  }
  return false;
}

/** Detect what integrations this browser and context genuinely support. */
export function detectBrowserCapabilities(env: {
  isSecureContext?: boolean;
  navigator?: Partial<Navigator>;
  document?: Partial<Document>;
  window?: Record<string, unknown>;
} = globalThis as unknown as {
  isSecureContext?: boolean;
  navigator?: Partial<Navigator>;
  document?: Partial<Document>;
  window?: Record<string, unknown>;
}): WorkBrowserCapabilities {
  const secureContext = Boolean(env.isSecureContext);
  const nav = env.navigator;
  const doc = env.document;
  const clipboard = nav?.clipboard as
    | { readText?: unknown; writeText?: unknown; read?: unknown; write?: unknown }
    | undefined;
  const mediaDevices = nav?.mediaDevices as { getUserMedia?: unknown } | undefined;
  return {
    secureContext,
    clipboardRead: secureContext && typeof clipboard?.readText === 'function',
    clipboardWrite: secureContext && typeof clipboard?.writeText === 'function',
    clipboardImageRead: secureContext && typeof clipboard?.read === 'function',
    clipboardImageWrite:
      secureContext && typeof clipboard?.write === 'function' && typeof ClipboardItem !== 'undefined',
    filePicker: typeof FileReader !== 'undefined',
    audioOutput: typeof HTMLVideoElement !== 'undefined' || typeof AudioContext !== 'undefined',
    microphone: secureContext && typeof mediaDevices?.getUserMedia === 'function',
    fullscreen: Boolean(doc?.fullscreenEnabled),
    pointerLock: typeof HTMLElement !== 'undefined' && 'requestPointerLock' in HTMLElement.prototype,
  };
}

/**
 * Compute the effective browser workstation controls by intersecting host grants
 * with real browser capabilities and enforcing view-only clamping.
 */
export function effectiveWorkCapabilities(
  role: WorkRole,
  host: WorkBrowserPermissions,
  browser: WorkBrowserCapabilities,
): EffectiveWorkCapabilities {
  const canControl = role === 'controller' && host.control;
  const hostClipboardImage = host.clipboardImage === true;
  const browserClipboardImage = Boolean(
    browser.clipboardImageRead || browser.clipboardImageWrite || browser.filePicker,
  );
  return {
    control: canControl,
    clipboardRead: canControl && host.clipboardRead && browser.clipboardRead,
    clipboardWrite: canControl && host.clipboardWrite && browser.clipboardWrite,
    clipboardImage:
      canControl &&
      (host.clipboardRead || host.clipboardWrite) &&
      hostClipboardImage &&
      browserClipboardImage,
    filesRead: canControl && host.filesRead && browser.filePicker,
    filesWrite: canControl && host.filesWrite && browser.filePicker,
    playback: canControl && host.playback && browser.audioOutput,
    microphone: canControl && host.microphone && browser.microphone,
    handoff: host.handoff,
    manageAudience: canControl && host.manageAudience,
    restartWorkstation: canControl && host.restartWorkstation,
    endWorkstation: canControl && host.endWorkstation,
  };
}

export function isGrantExpired(grant: Pick<WorkAuthGrant, 'expiresAtMs'>, now = Date.now()): boolean {
  return !Number.isFinite(grant.expiresAtMs) || grant.expiresAtMs <= now;
}

export function isApprovalExpired(
  grant: Pick<WorkAuthGrant, 'approvalPending' | 'approvalExpiresAtMs'>,
  now = Date.now(),
): boolean {
  return (
    grant.approvalPending &&
    grant.approvalExpiresAtMs !== null &&
    (!Number.isFinite(grant.approvalExpiresAtMs) || grant.approvalExpiresAtMs <= now)
  );
}

export function remainingGrantSeconds(grant: Pick<WorkAuthGrant, 'expiresAtMs'>, now = Date.now()): number {
  if (!Number.isFinite(grant.expiresAtMs)) return 0;
  return Math.max(0, Math.floor((grant.expiresAtMs - now) / 1000));
}

export function remainingApprovalSeconds(
  grant: Pick<WorkAuthGrant, 'approvalPending' | 'approvalExpiresAtMs'>,
  now = Date.now(),
): number | null {
  if (!grant.approvalPending || grant.approvalExpiresAtMs === null || !Number.isFinite(grant.approvalExpiresAtMs)) {
    return null;
  }
  return Math.max(0, Math.floor((grant.approvalExpiresAtMs - now) / 1000));
}

/**
 * Checks whether the active workstation grant or its pending approval window has expired
 * in the current UI phase. Tracks both `approvalExpiresAtMs` and `expiresAtMs` while
 * approving, and `expiresAtMs` while connecting or streaming.
 */
export function checkWorkGrantExpiry(
  phase: WorkPhase,
  grant: Pick<WorkAuthGrant, 'expiresAtMs' | 'approvalPending' | 'approvalExpiresAtMs'> | null,
  now = Date.now(),
): 'approval-expired' | 'expired-grant' | null {
  if (!grant) return null;
  if (phase === 'approving' && isApprovalExpired(grant, now)) {
    return 'approval-expired';
  }
  if ((phase === 'approving' || phase === 'connecting' || phase === 'streaming') && isGrantExpired(grant, now)) {
    return 'expired-grant';
  }
  return null;
}

export function formatRemainingGrant(seconds: number): string {
  if (seconds <= 0) return 'Expired';
  const mins = Math.floor(seconds / 60);
  const secs = seconds % 60;
  if (mins >= 60) {
    const hours = Math.floor(mins / 60);
    const remMins = mins % 60;
    return `${hours}h ${remMins}m left`;
  }
  if (mins > 0) return `${mins}m ${String(secs).padStart(2, '0')}s left`;
  return `${secs}s left`;
}

function normalizePermissions(raw: unknown, role: WorkRole): WorkBrowserPermissions {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    return { ...EMPTY_WORK_PERMISSIONS };
  }
  const p = raw as Record<string, unknown>;
  const control = role === 'controller' && p.control === true;
  const clipboardRead = control && (p.clipboard_read === true || p.clipboardRead === true);
  const clipboardWrite = control && (p.clipboard_write === true || p.clipboardWrite === true);
  const rawClipImg = p.clipboard_image ?? p.clipboardImage;
  return {
    control,
    clipboardRead,
    clipboardWrite,
    clipboardImage: control && rawClipImg === true && (clipboardRead || clipboardWrite),
    filesRead: control && (p.files_read === true || p.filesRead === true),
    filesWrite: control && (p.files_write === true || p.filesWrite === true),
    playback: control && p.playback === true,
    microphone: control && p.microphone === true,
    handoff: p.handoff === true,
    manageAudience: control && (p.manage_audience === true || p.manageAudience === true),
    restartWorkstation: control && (p.restart_workstation === true || p.restartWorkstation === true),
    endWorkstation: control && (p.end_workstation === true || p.endWorkstation === true),
  };
}

function normalizeOrientation(raw: unknown): WorkDisplayOrientation | undefined {
  if (raw === 0 || raw === 90 || raw === 180 || raw === 270) return raw;
  if (raw === 'landscape') return 0;
  if (raw === 'portrait') return 90;
  if (raw === 'landscape_flipped') return 180;
  if (raw === 'portrait_flipped') return 270;
  return undefined;
}

function normalizeDisplays(raw: unknown): WorkDisplayTarget[] {
  if (!Array.isArray(raw)) return [];
  const out: WorkDisplayTarget[] = [];
  for (const item of raw.slice(0, 16)) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
    const d = item as Record<string, unknown>;
    if (typeof d.id !== 'string' || !d.id.trim()) continue;
    const width = typeof d.width === 'number' && Number.isFinite(d.width) && d.width > 0 ? Math.round(d.width) : 1920;
    const height = typeof d.height === 'number' && Number.isFinite(d.height) && d.height > 0 ? Math.round(d.height) : 1080;
    const rawScale = d.scale_percent ?? d.scalePercent;
    const scalePercent =
      typeof rawScale === 'number' && Number.isFinite(rawScale) && rawScale >= 100 && rawScale <= 500
        ? Math.round(rawScale)
        : undefined;
    const orientation = normalizeOrientation(d.orientation);
    out.push({
      id: d.id.trim(),
      label: typeof d.label === 'string' && d.label.trim() ? neutral(d.label.trim()) : `Display ${out.length + 1}`,
      width,
      height,
      ...(scalePercent !== undefined ? { scalePercent } : {}),
      ...(orientation !== undefined ? { orientation } : {}),
      primary: d.primary === true,
    });
  }
  return out;
}

function normalizePresentations(raw: unknown): WorkPresentationTarget[] {
  if (!Array.isArray(raw)) return [];
  const out: WorkPresentationTarget[] = [];
  for (const item of raw.slice(0, MAX_WORK_PRESENTATIONS)) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
    const p = item as Record<string, unknown>;
    if (typeof p.id !== 'string' || !p.id.trim()) continue;
    const kind: WorkPresentationTarget['kind'] =
      p.kind === 'desktop' || p.kind === 'apps' || p.kind === 'single_app' ? p.kind : 'desktop';
    out.push({
      id: p.id.trim(),
      kind,
      label:
        typeof p.label === 'string' && p.label.trim()
          ? neutral(p.label.trim())
          : kind === 'desktop'
            ? 'Full workstation desktop'
            : kind === 'apps'
              ? 'Shared app windows'
              : 'Application window',
    });
  }
  return out;
}

export function isSafeWorkRelativePath(relative: string): boolean {
  if (relative === '') return true;
  if (relative.length > 1024 || relative.startsWith('/') || relative.endsWith('/') || relative.includes('\\') || relative.includes('\0')) {
    return false;
  }
  const parts = relative.split('/');
  if (parts.length > 16) return false;
  return parts.every((seg) => seg.length > 0 && seg !== '.' && seg !== '..');
}

export function formatTransferBytes(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes < 0) return '0 B';
  if (bytes < 1024) return `${Math.round(bytes)} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(2)} GB`;
}

export function normalizeSharedFolders(raw: unknown): WorkSharedFolder[] {
  if (!Array.isArray(raw)) return [];
  const seen = new Set<number>();
  const out: WorkSharedFolder[] = [];
  for (const item of raw.slice(0, 32)) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
    const entry = item as Record<string, unknown>;
    const id = typeof entry.id === 'number' && Number.isSafeInteger(entry.id) && entry.id > 0 ? entry.id : 0;
    const name = typeof entry.name === 'string' && entry.name.trim() ? neutral(entry.name.trim()) : '';
    if (!id || seen.has(id) || !name) continue;
    seen.add(id);
    out.push({
      id,
      name,
      readOnly: entry.read_only === true || entry.readOnly === true,
    });
  }
  return out;
}

export function normalizeFolderListing(raw: unknown): WorkFolderListing | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const msg = raw as Record<string, unknown>;
  const shareId =
    typeof msg.share_id === 'number' && Number.isSafeInteger(msg.share_id) && msg.share_id > 0
      ? msg.share_id
      : typeof msg.shareId === 'number' && Number.isSafeInteger(msg.shareId) && msg.shareId > 0
        ? msg.shareId
        : 0;
  if (!shareId) return null;
  if (msg.path !== undefined && (typeof msg.path !== 'string' || !isSafeWorkRelativePath(msg.path))) {
    return null;
  }
  const path = typeof msg.path === 'string' ? msg.path : '';
  const entries: WorkFolderEntry[] = [];
  if (Array.isArray(msg.entries)) {
    for (const rawEntry of msg.entries.slice(0, 512)) {
      if (!rawEntry || typeof rawEntry !== 'object' || Array.isArray(rawEntry)) continue;
      const entry = rawEntry as Record<string, unknown>;
      const name = typeof entry.name === 'string' && entry.name.trim() ? neutral(entry.name.trim()) : '';
      if (!name || name === '.' || name === '..' || name.includes('/') || name.includes('\\')) continue;
      const entryPath =
        typeof entry.path === 'string' && isSafeWorkRelativePath(entry.path)
          ? entry.path
          : path
            ? `${path}/${name}`
            : name;
      const kind: 'file' | 'directory' =
        entry.kind === 'directory' || entry.type === 'directory' ? 'directory' : 'file';
      const size =
        typeof entry.size === 'number' && Number.isFinite(entry.size) && entry.size >= 0
          ? Math.trunc(entry.size)
          : 0;
      const modifiedAtMs =
        typeof entry.modified_at_ms === 'number' && Number.isFinite(entry.modified_at_ms) && entry.modified_at_ms > 0
          ? Math.trunc(entry.modified_at_ms)
          : typeof entry.modifiedAtMs === 'number' && Number.isFinite(entry.modifiedAtMs) && entry.modifiedAtMs > 0
            ? Math.trunc(entry.modifiedAtMs)
            : undefined;
      entries.push({ name, path: entryPath, kind, size, ...(modifiedAtMs ? { modifiedAtMs } : {}) });
    }
  }
  const rawCursor = msg.next_cursor ?? msg.nextCursor;
  const nextCursor =
    typeof rawCursor === 'string' &&
    rawCursor.length > 0 &&
    utf8Encoder.encode(rawCursor).byteLength <= 128 &&
    !hasControlChar(rawCursor)
      ? rawCursor
      : undefined;
  return { shareId, path, entries, ...(nextCursor ? { nextCursor } : {}) };
}

function resolveAudiencePresentationLabel(
  rawPresentation: unknown,
  presentations?: readonly WorkPresentationTarget[],
): string | null {
  if (typeof rawPresentation !== 'string') return null;
  const trimmed = rawPresentation.trim();
  if (!trimmed) return null;
  const matched = presentations?.find((p) => p.id === trimmed);
  if (matched) return matched.label;
  if (trimmed === 'desktop') return 'Full workstation desktop';
  if (trimmed === 'apps') return 'Shared applications';
  if (trimmed === 'single_app') return 'Single app';
  return neutral(trimmed);
}

export function normalizeAudience(
  raw: unknown,
  presentations?: readonly WorkPresentationTarget[],
): WorkAudienceMember[] {
  if (!Array.isArray(raw)) return [];
  const out: WorkAudienceMember[] = [];
  for (const item of raw.slice(0, 32)) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
    const m = item as Record<string, unknown>;
    if (typeof m.id !== 'string' || !m.id.trim()) continue;
    const presentationLabel =
      typeof m.presentation_label === 'string' && m.presentation_label.trim()
        ? neutral(m.presentation_label.trim())
        : typeof m.presentationLabel === 'string' && m.presentationLabel.trim()
          ? neutral(m.presentationLabel.trim())
          : resolveAudiencePresentationLabel(m.presentation, presentations);
    out.push({
      id: m.id.trim(),
      name: typeof m.name === 'string' && m.name.trim() ? neutral(m.name.trim()) : 'Unnamed device',
      role: m.role === 'controller' ? 'controller' : 'viewer',
      path: m.path === 'lan' || m.path === 'wan' ? m.path : 'unknown',
      presentationLabel,
    });
  }
  return out;
}

export function normalizeWorkAuthGrant(raw: unknown, now = Date.now()): WorkAuthGrant {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    throw new SignallingError('The host returned an invalid workstation authorization.', 'invalid-grant');
  }
  const data = raw as Record<string, unknown>;
  const grantToken =
    typeof data.grant_token === 'string'
      ? data.grant_token.trim()
      : typeof data.grantToken === 'string'
        ? data.grantToken.trim()
        : '';
  const expiresAtMs =
    typeof data.expires_at_ms === 'number'
      ? data.expires_at_ms
      : typeof data.expiresAtMs === 'number'
        ? data.expiresAtMs
        : typeof data.expires_in_seconds === 'number' && Number.isFinite(data.expires_in_seconds) && data.expires_in_seconds > 0
          ? now + Math.round(data.expires_in_seconds * 1000)
          : 0;
  if (!grantToken || !Number.isFinite(expiresAtMs) || expiresAtMs <= now) {
    throw new SignallingError('The workstation authorization grant is missing or already expired.', 'expired-grant');
  }
  if (typeof data.generation !== 'number' || !Number.isSafeInteger(data.generation) || data.generation <= 0) {
    throw new SignallingError('The workstation authorization grant has an invalid generation.', 'invalid-generation');
  }
  const generation = data.generation;
  const approvalPending = data.approval_pending === true || data.approvalPending === true;
  const approvalExpiresAtMs =
    typeof data.approval_expires_at_ms === 'number' && Number.isFinite(data.approval_expires_at_ms)
      ? Math.trunc(data.approval_expires_at_ms)
      : typeof data.approvalExpiresAtMs === 'number' && Number.isFinite(data.approvalExpiresAtMs)
        ? Math.trunc(data.approvalExpiresAtMs)
        : typeof data.approval_expires_in_seconds === 'number' &&
            Number.isFinite(data.approval_expires_in_seconds) &&
            data.approval_expires_in_seconds > 0
          ? now + Math.round(data.approval_expires_in_seconds * 1000)
          : null;
  if (approvalPending && approvalExpiresAtMs !== null && approvalExpiresAtMs <= now) {
    throw new SignallingError('The workstation approval window has already expired.', 'approval-expired');
  }
  const role: WorkRole = data.role === 'controller' ? 'controller' : 'viewer';
  const displays = normalizeDisplays(data.displays);
  const presentations = normalizePresentations(data.presentations);
  const activeDisplayId =
    typeof data.active_display_id === 'string'
      ? data.active_display_id
      : typeof data.activeDisplayId === 'string'
        ? data.activeDisplayId
        : displays[0]?.id ?? null;
  const activePresentationId =
    typeof data.active_presentation_id === 'string'
      ? data.active_presentation_id
      : typeof data.activePresentationId === 'string'
        ? data.activePresentationId
        : presentations[0]?.id ?? null;
  const affectedApps = Array.isArray(data.affected_apps ?? data.affectedApps)
    ? ((data.affected_apps ?? data.affectedApps) as unknown[])
        .filter((item): item is string => typeof item === 'string' && item.trim().length > 0)
        .map((item) => neutral(item.trim()))
        .slice(0, 64)
    : [];
  return {
    grantToken,
    expiresAtMs: Math.trunc(expiresAtMs),
    hostName:
      typeof data.host_name === 'string' && data.host_name.trim()
        ? neutral(data.host_name.trim())
        : typeof data.hostName === 'string' && data.hostName.trim()
          ? neutral(data.hostName.trim())
          : 'This PC',
    generation,
    role,
    deviceName:
      typeof data.device_name === 'string' && data.device_name.trim()
        ? neutral(data.device_name.trim())
        : typeof data.deviceName === 'string' && data.deviceName.trim()
          ? neutral(data.deviceName.trim())
          : 'Browser workstation',
    path: data.path === 'lan' || data.path === 'wan' ? data.path : 'unknown',
    permissions: normalizePermissions(data.permissions, role),
    displays,
    presentations,
    activeDisplayId,
    activePresentationId,
    audience: normalizeAudience(data.audience, presentations),
    affectedApps,
    sharedFolders: normalizeSharedFolders(data.shared_folders ?? data.sharedFolders),
    approvalRequired: data.approval_required === true || data.approvalRequired === true,
    approvalPending,
    approvalExpiresAtMs,
  };
}

function hasControlChar(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code < 0x20 || (code >= 0x7f && code <= 0x9f)) return true;
  }
  return false;
}

export function utf8ByteLength(value: string): number {
  return utf8Encoder.encode(value).byteLength;
}

export interface WorkAuthValidation {
  valid: boolean;
  codeError: string;
  deviceNameError: string;
  codeBytes: number;
  deviceNameBytes: number;
}

/**
 * Validate browser workstation authorization input matching
 * `rust/host/stream/src/workstation/runtime/browser.rs:218-224`:
 * exact 64 UTF-8 byte authorization code and non-empty device name <= 96 UTF-8 bytes without control characters.
 */
export function validateWorkAuthInput(code: string, deviceName: string): WorkAuthValidation {
  const trimmedCode = code.trim();
  const trimmedName = deviceName.trim();
  const codeBytes = utf8ByteLength(trimmedCode);
  const deviceNameBytes = utf8ByteLength(trimmedName);

  let codeError = '';
  if (!trimmedCode) {
    codeError = 'Enter a workstation authorization code from the PC owner.';
  } else if (hasControlChar(trimmedCode)) {
    codeError = 'Authorization code cannot contain control characters.';
  } else if (codeBytes !== WORK_AUTH_CODE_BYTES) {
    codeError = `Authorization code must be exactly ${WORK_AUTH_CODE_BYTES} bytes (${codeBytes}/${WORK_AUTH_CODE_BYTES}).`;
  }

  let deviceNameError = '';
  if (!trimmedName) {
    deviceNameError = 'Enter a name for this browser session so the PC owner recognizes it.';
  } else if (hasControlChar(trimmedName)) {
    deviceNameError = 'Device name cannot contain control characters.';
  } else if (deviceNameBytes > WORK_DEVICE_NAME_MAX_BYTES) {
    deviceNameError = `Device name must be at most ${WORK_DEVICE_NAME_MAX_BYTES} UTF-8 bytes (${deviceNameBytes}/${WORK_DEVICE_NAME_MAX_BYTES}).`;
  }

  return {
    valid: !codeError && !deviceNameError,
    codeError,
    deviceNameError,
    codeBytes,
    deviceNameBytes,
  };
}

export interface WorkDisplayValidation {
  valid: boolean;
  widthError: string;
  heightError: string;
  scaleError: string;
  orientationError: string;
  summary: string;
}

/**
 * Validate single-panel display configuration matching
 * `rust/host/stream/src/workstation/services/displays.rs:36-48`:
 * width & height integers in 200..=8192, even width, orientation matching dimensions,
 * and integer scale in 100..=500%.
 */
export function validateWorkDisplayConfig(config: WorkDisplayConfig): WorkDisplayValidation {
  let widthError = '';
  let heightError = '';
  let scaleError = '';
  let orientationError = '';

  const w = config.width;
  const h = config.height;
  const s = config.scalePercent;
  const o = config.orientation;

  if (!Number.isInteger(w) || w < WORK_DISPLAY_MIN_DIM || w > WORK_DISPLAY_MAX_DIM) {
    widthError = `Width must be an integer between ${WORK_DISPLAY_MIN_DIM} and ${WORK_DISPLAY_MAX_DIM} px.`;
  } else if (w % 2 !== 0) {
    widthError = 'Width must be an even number of pixels.';
  }

  if (!Number.isInteger(h) || h < WORK_DISPLAY_MIN_DIM || h > WORK_DISPLAY_MAX_DIM) {
    heightError = `Height must be an integer between ${WORK_DISPLAY_MIN_DIM} and ${WORK_DISPLAY_MAX_DIM} px.`;
  }

  if (!Number.isInteger(s) || s < WORK_DISPLAY_MIN_SCALE || s > WORK_DISPLAY_MAX_SCALE) {
    scaleError = `DPI scale must be an integer between ${WORK_DISPLAY_MIN_SCALE}% and ${WORK_DISPLAY_MAX_SCALE}%.`;
  }

  if (o !== 0 && o !== 90 && o !== 180 && o !== 270) {
    orientationError = 'Orientation must be 0°, 90°, 180°, or 270°.';
  } else if (!widthError && !heightError) {
    const isPortrait = o === 90 || o === 270;
    if (isPortrait && h < w) {
      orientationError = 'Portrait orientation (90°/270°) requires height greater than or equal to width.';
    } else if (!isPortrait && w < h) {
      orientationError = 'Landscape orientation (0°/180°) requires width greater than or equal to height.';
    }
  }

  const summary = widthError || heightError || scaleError || orientationError || (!config.displayId.trim() ? 'Display ID is missing.' : '');
  return {
    valid: summary === '',
    widthError,
    heightError,
    scaleError,
    orientationError,
    summary,
  };
}

function validateClipboardImageDimensions(
  width: number,
  height: number,
): { ok: true; width: number; height: number } | { ok: false; reason: string } {
  if (
    !Number.isInteger(width) ||
    !Number.isInteger(height) ||
    width <= 0 ||
    height <= 0 ||
    width > WORK_CLIPBOARD_IMAGE_MAX_DIM ||
    height > WORK_CLIPBOARD_IMAGE_MAX_DIM ||
    width * height > WORK_CLIPBOARD_IMAGE_MAX_PIXELS ||
    width * height * 4 > WORK_CLIPBOARD_IMAGE_MAX_RGBA_BYTES
  ) {
    return {
      ok: false,
      reason: `Clipboard image dimensions (${width}×${height}) exceed the workstation pixel limit.`,
    };
  }
  return { ok: true, width, height };
}

/**
 * Fast, zero-allocation synchronous header dimension parser for PNG (`IHDR`),
 * JPEG (`SOF0`/`SOF1`/`SOF2`), and WebP (`VP8 `/`VP8L`/`VP8X`).
 * Rejects malformed, truncated, or unrecognized headers before decode (H3).
 */
export function parseClipboardImageHeaderDimensions(
  mime: string,
  bytes: Uint8Array,
): { ok: true; width: number; height: number } | { ok: false; reason: string } {
  const normalized = mime.trim().toLowerCase();
  const len = bytes.byteLength;
  const view = new DataView(bytes.buffer, bytes.byteOffset, len);

  if (normalized === 'image/png') {
    if (len < 24) {
      return { ok: false, reason: 'Clipboard image is not a valid PNG.' };
    }
    const sig = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
    for (let i = 0; i < sig.length; i += 1) {
      if (bytes[i] !== sig[i]) {
        return { ok: false, reason: 'Clipboard image is not a valid PNG.' };
      }
    }
    if (
      view.getUint32(8, false) !== 13 ||
      bytes[12] !== 0x49 ||
      bytes[13] !== 0x48 ||
      bytes[14] !== 0x44 ||
      bytes[15] !== 0x52
    ) {
      return { ok: false, reason: 'Clipboard PNG is missing a valid IHDR header.' };
    }
    const width = view.getUint32(16, false);
    const height = view.getUint32(20, false);
    return { ok: true, width, height };
  }

  if (normalized === 'image/jpeg') {
    if (len < 4 || bytes[0] !== 0xff || bytes[1] !== 0xd8) {
      return { ok: false, reason: 'Clipboard image is not a valid JPEG.' };
    }
    let offset = 2;
    while (offset + 1 < len) {
      if (bytes[offset] !== 0xff) {
        return { ok: false, reason: 'Clipboard JPEG header has an unexpected marker stream.' };
      }
      while (offset < len && bytes[offset] === 0xff) offset += 1;
      if (offset >= len) break;
      const marker = bytes[offset]!;
      offset += 1;
      // Standalone markers without length payload.
      if (marker === 0xd8 || marker === 0x01 || (marker >= 0xd0 && marker <= 0xd7)) {
        continue;
      }
      // EOI or SOS (SOF must precede SOS).
      if (marker === 0xd9 || marker === 0xda) {
        break;
      }
      if (offset + 2 > len) {
        return { ok: false, reason: 'Clipboard JPEG header is truncated.' };
      }
      const segLen = view.getUint16(offset, false);
      if (segLen < 2 || offset + segLen > len) {
        return { ok: false, reason: 'Clipboard JPEG segment length is invalid.' };
      }
      // SOF0 (Baseline), SOF1 (Extended Sequential), SOF2 (Progressive).
      if (marker === 0xc0 || marker === 0xc1 || marker === 0xc2) {
        if (segLen < 7 || offset + 7 > len) {
          return { ok: false, reason: 'Clipboard JPEG frame header is truncated.' };
        }
        const height = view.getUint16(offset + 3, false);
        const width = view.getUint16(offset + 5, false);
        if (width === 0 || height === 0) {
          return { ok: false, reason: 'Clipboard JPEG frame dimensions are invalid.' };
        }
        return { ok: true, width, height };
      }
      offset += segLen;
    }
    return { ok: false, reason: 'Clipboard JPEG is missing a valid SOF0/SOF1/SOF2 frame header.' };
  }

  if (normalized === 'image/webp') {
    if (
      len < 16 ||
      bytes[0] !== 0x52 ||
      bytes[1] !== 0x49 ||
      bytes[2] !== 0x46 ||
      bytes[3] !== 0x46 ||
      bytes[8] !== 0x57 ||
      bytes[9] !== 0x45 ||
      bytes[10] !== 0x42 ||
      bytes[11] !== 0x50
    ) {
      return { ok: false, reason: 'Clipboard image is not a valid WebP.' };
    }
    // Chunk FourCC at bytes 12..16.
    const c0 = bytes[12];
    const c1 = bytes[13];
    const c2 = bytes[14];
    const c3 = bytes[15];
    if (c0 === 0x56 && c1 === 0x50 && c2 === 0x38 && c3 === 0x20) {
      // "VP8 " lossy bitstream header.
      if (len < 30 || (bytes[20]! & 0x01) !== 0 || bytes[23] !== 0x9d || bytes[24] !== 0x01 || bytes[25] !== 0x2a) {
        return { ok: false, reason: 'Clipboard WebP VP8 header is invalid or truncated.' };
      }
      const width = view.getUint16(26, true) & 0x3fff;
      const height = view.getUint16(28, true) & 0x3fff;
      return { ok: true, width, height };
    }
    if (c0 === 0x56 && c1 === 0x50 && c2 === 0x38 && c3 === 0x4c) {
      // "VP8L" lossless bitstream header.
      if (len < 25 || bytes[20] !== 0x2f) {
        return { ok: false, reason: 'Clipboard WebP VP8L header is invalid or truncated.' };
      }
      const bits = view.getUint32(21, true);
      const width = (bits & 0x3fff) + 1;
      const height = ((bits >>> 14) & 0x3fff) + 1;
      return { ok: true, width, height };
    }
    if (c0 === 0x56 && c1 === 0x50 && c2 === 0x38 && c3 === 0x58) {
      // "VP8X" extended WebP container header.
      if (len < 30 || view.getUint32(16, true) < 10) {
        return { ok: false, reason: 'Clipboard WebP VP8X header is invalid or truncated.' };
      }
      const width = (bytes[24]! | (bytes[25]! << 8) | (bytes[26]! << 16)) + 1;
      const height = (bytes[27]! | (bytes[28]! << 8) | (bytes[29]! << 16)) + 1;
      return { ok: true, width, height };
    }
    return { ok: false, reason: 'Clipboard WebP uses an unrecognized chunk header.' };
  }

  return { ok: false, reason: 'Only PNG, JPEG and WebP images can be sent to the workstation clipboard.' };
}

/** Validate PNG header, IHDR dimensions, pixel budget and size cap matching `files/browser.rs:324-329`. */
export function validatePngBytes(
  bytes: Uint8Array,
): { ok: true; width: number; height: number } | { ok: false; reason: string } {
  if (bytes.byteLength < 24) {
    return { ok: false, reason: 'Clipboard image is not a valid PNG.' };
  }
  if (bytes.byteLength > WORK_CLIPBOARD_IMAGE_MAX_BYTES) {
    return { ok: false, reason: 'Clipboard image exceeds the 8 MB workstation limit.' };
  }
  const parsed = parseClipboardImageHeaderDimensions('image/png', bytes);
  if (!parsed.ok) return parsed;
  return validateClipboardImageDimensions(parsed.width, parsed.height);
}

/**
 * Decode a PNG, JPEG or WebP clipboard image client-side and transcode it into bounded PNG bytes
 * matching the host's `image/png` contract (`files/browser.rs:318-340`).
 */
export async function transcodeClipboardImageToPng(
  blob: Blob,
): Promise<{ bytes: Uint8Array; width: number; height: number }> {
  const mime = blob.type.trim().toLowerCase();
  if (!ALLOWED_CLIPBOARD_IMAGE_MIMES.has(mime)) {
    throw new SignallingError(
      'Only PNG, JPEG and WebP images can be sent to the workstation clipboard.',
      'unsupported-image-mime',
    );
  }
  if (blob.size <= 0 || blob.size > WORK_CLIPBOARD_IMAGE_MAX_BYTES * 2) {
    throw new SignallingError(
      `Clipboard image must be smaller than ${formatTransferBytes(WORK_CLIPBOARD_IMAGE_MAX_BYTES)}.`,
      'image-too-large',
    );
  }

  // H3: Synchronously inspect PNG/JPEG/WebP header dimensions & enforce pixel/RGBA caps
  // BEFORE calling `createImageBitmap`, preventing unbounded peak decode memory.
  const canSlice = typeof blob.slice === 'function';
  const initialSliceBytes = mime === 'image/jpeg' ? Math.min(blob.size, 64 * 1024) : Math.min(blob.size, 64);
  let headerBytes = new Uint8Array(
    await (canSlice ? blob.slice(0, initialSliceBytes).arrayBuffer() : blob.arrayBuffer()),
  );
  let headerCheck = parseClipboardImageHeaderDimensions(mime, headerBytes);
  if (!headerCheck.ok && mime === 'image/jpeg' && canSlice && blob.size > initialSliceBytes) {
    headerBytes = new Uint8Array(await blob.arrayBuffer());
    headerCheck = parseClipboardImageHeaderDimensions(mime, headerBytes);
  }
  if (!headerCheck.ok) {
    throw new SignallingError(headerCheck.reason, 'invalid-clipboard-image');
  }
  const dimCheck = validateClipboardImageDimensions(headerCheck.width, headerCheck.height);
  if (!dimCheck.ok) {
    throw new SignallingError(dimCheck.reason, 'image-too-large');
  }

  if (typeof globalThis.createImageBitmap === 'function') {
    let bitmap: ImageBitmap;
    try {
      bitmap = await globalThis.createImageBitmap(blob);
    } catch {
      throw new SignallingError('Could not decode the selected clipboard image.', 'invalid-clipboard-image');
    }
    try {
      const width = bitmap.width;
      const height = bitmap.height;
      const decodedCheck = validateClipboardImageDimensions(width, height);
      if (!decodedCheck.ok) {
        throw new SignallingError(decodedCheck.reason, 'image-too-large');
      }

      let pngBlob: Blob | null = null;
      if (typeof OffscreenCanvas !== 'undefined') {
        const canvas = new OffscreenCanvas(width, height);
        const ctx = canvas.getContext('2d');
        if (!ctx) {
          throw new SignallingError('Browser canvas context is unavailable for image encoding.', 'image-encode-failed');
        }
        ctx.drawImage(bitmap, 0, 0);
        pngBlob = await canvas.convertToBlob({ type: 'image/png' });
      } else if (typeof document !== 'undefined') {
        const canvas = document.createElement('canvas');
        canvas.width = width;
        canvas.height = height;
        const ctx = canvas.getContext('2d');
        if (!ctx) {
          throw new SignallingError('Browser canvas context is unavailable for image encoding.', 'image-encode-failed');
        }
        ctx.drawImage(bitmap, 0, 0);
        pngBlob = await new Promise<Blob | null>((resolve) => canvas.toBlob(resolve, 'image/png'));
      }
      if (!pngBlob) {
        throw new SignallingError('Failed to encode clipboard image as PNG.', 'image-encode-failed');
      }
      const bytes = new Uint8Array(await pngBlob.arrayBuffer());
      const check = validatePngBytes(bytes);
      if (!check.ok) {
        throw new SignallingError(check.reason, 'invalid-clipboard-image');
      }
      return { bytes, width: check.width, height: check.height };
    } finally {
      bitmap.close();
    }
  }

  if (mime === 'image/png') {
    const bytes = new Uint8Array(await blob.arrayBuffer());
    const check = validatePngBytes(bytes);
    if (!check.ok) {
      throw new SignallingError(check.reason, 'invalid-clipboard-image');
    }
    return { bytes, width: check.width, height: check.height };
  }

  throw new SignallingError(
    'This browser cannot transcode JPEG or WebP clipboard images to PNG.',
    'image-encode-failed',
  );
}

/**
 * Authorize a browser workstation session via `/work/auth`.
 * Uses `credentials: 'omit'` so admin-console cookies are never sent or accepted as workstation authority.
 */
export async function authorizeWorkSession(
  request: WorkAuthRequest,
  fetcher: typeof fetch = globalThis.fetch,
  endpoint = WORK_AUTH_ENDPOINT,
): Promise<WorkAuthGrant> {
  const code = request.code.trim();
  const deviceName = request.deviceName.trim();
  const validation = validateWorkAuthInput(code, deviceName);
  if (validation.codeError) {
    throw new SignallingError(validation.codeError, code ? 'invalid-code' : 'missing-code');
  }
  if (validation.deviceNameError) {
    throw new SignallingError(validation.deviceNameError, deviceName ? 'invalid-name' : 'missing-name');
  }

  let response: Response;
  try {
    response = await fetcher(endpoint, {
      method: 'POST',
      credentials: 'omit',
      cache: 'no-store',
      headers: {
        'Content-Type': 'application/json',
        Accept: 'application/json',
      },
      body: JSON.stringify({
        code,
        device_name: deviceName,
        requested_role: request.requestedRole,
      }),
    });
  } catch (error) {
    throw new SignallingError(
      `Could not reach the workstation host (${error instanceof Error ? error.message : String(error)}).`,
      'network-unreachable',
    );
  }

  const text = await response.text();
  let parsed: Record<string, unknown> | null = null;
  try {
    parsed = text ? (JSON.parse(text) as Record<string, unknown>) : null;
  } catch {
    parsed = null;
  }

  if (!response.ok) {
    const codeStr = typeof parsed?.code === 'string' ? parsed.code : `http-${response.status}`;
    const rawMsg =
      typeof parsed?.error === 'string'
        ? parsed.error
        : typeof parsed?.message === 'string'
          ? parsed.message
          : response.status === 401 || response.status === 403
            ? 'Workstation authorization was denied. Admin-console cookies and guest links are never accepted for Work.'
            : `Workstation authorization failed (HTTP ${response.status}).`;
    throw new SignallingError(neutral(rawMsg), codeStr);
  }

  return normalizeWorkAuthGrant(parsed);
}

/** Map a workstation refusal or ending code to actionable recovery copy. */
export function describeWorkEnding(code: string, rawMessage?: string): WorkEnding {
  const cleaned = rawMessage ? neutral(rawMessage.trim()) : '';
  switch (code) {
    case 'disconnected':
      return {
        code,
        message: cleaned || 'You disconnected from the workstation. Your apps and documents stay running on the PC.',
        recoverable: true,
        recoveryStep: 'Reconnect with a valid workstation authorization when you are ready to resume.',
        workstationPreserved: true,
      };
    case 'workstation-ended':
      return {
        code,
        message: cleaned || 'The workstation session was signed out and ended.',
        recoverable: false,
        recoveryStep: 'Request a new workstation authorization on the PC to start a fresh session.',
        workstationPreserved: false,
      };
    case 'workstation-restarting':
      return {
        code,
        message: cleaned || 'The workstation session is restarting. The PC itself was not rebooted.',
        recoverable: true,
        recoveryStep: 'Wait a moment, then re-authorize to attach to the new workstation generation.',
        workstationPreserved: false,
      };
    case 'expired-grant':
    case 'grant-expired':
      return {
        code: 'expired-grant',
        message: cleaned || 'Your workstation authorization grant expired.',
        recoverable: true,
        recoveryStep: 'Request a fresh authorization code and sign in again to resume.',
        workstationPreserved: true,
      };
    case 'approval-declined':
      return {
        code,
        message: cleaned || 'The PC owner declined this workstation attachment.',
        recoverable: false,
        recoveryStep: 'Confirm access with the PC owner before requesting authorization again.',
        workstationPreserved: true,
      };
    case 'approval-expired':
      return {
        code,
        message: cleaned || 'The approval request timed out before the PC owner responded.',
        recoverable: true,
        recoveryStep: 'Confirm the PC owner is ready, then request a fresh workstation authorization code.',
        workstationPreserved: true,
      };
    case 'invalid-generation':
    case 'stale-generation':
      return {
        code,
        message: cleaned || 'This authorization does not match the active workstation generation.',
        recoverable: true,
        recoveryStep: 'Request a fresh authorization code from the PC owner to attach to the current workstation.',
        workstationPreserved: true,
      };
    case 'wan-denied':
      return {
        code,
        message: cleaned || 'Internet access is not granted for this workstation authorization.',
        recoverable: false,
        recoveryStep: 'Connect on the local network, or ask the PC owner to grant internet Work access.',
        workstationPreserved: true,
      };
    case 'isolation-lost':
      return {
        code,
        message: cleaned || 'Workstation isolation checks failed. Media and input were stopped immediately.',
        recoverable: false,
        recoveryStep: 'Check Workstations readiness on the PC before reconnecting.',
        workstationPreserved: false,
      };
    case 'handoff-replaced':
      return {
        code,
        message: cleaned || 'Another authorized device took control of the workstation.',
        recoverable: true,
        recoveryStep: 'Use Continue here after re-authorizing if you need to reclaim control.',
        workstationPreserved: true,
      };
    case 'end-unconfirmed':
    case 'restart-unconfirmed':
    case 'handoff-unconfirmed':
    case 'unconfirmed-action':
      return {
        code,
        message: cleaned || 'Requested — disconnected locally (awaiting host confirmation).',
        recoverable: true,
        recoveryStep: 'Check Rubylight Workstations on the PC to confirm the current session state before reconnecting.',
        workstationPreserved: true,
        unconfirmed: true,
      };
    case 'revoked':
      return {
        code,
        message: cleaned || 'Workstation access was revoked by the PC owner.',
        recoverable: false,
        recoveryStep: 'Ask the PC owner to grant Work access again in Rubylight Workstations.',
        workstationPreserved: true,
      };
    default:
      return {
        code: code || 'connection-lost',
        message: cleaned || 'The workstation connection closed unexpectedly. Your apps remain on the PC.',
        recoverable: true,
        recoveryStep: 'Check your network connection and reconnect, or inspect Diagnostics for details.',
        workstationPreserved: true,
      };
  }
}

/** Build truthful connection & browser-capability diagnostics with actionable recovery steps. */
export function buildWorkDiagnostics(
  grant: WorkAuthGrant | null,
  browser: WorkBrowserCapabilities,
  effective: EffectiveWorkCapabilities | null,
  connectionState: string,
  now = Date.now(),
): WorkDiagnosticItem[] {
  const items: WorkDiagnosticItem[] = [];
  items.push({
    id: 'secure-context',
    label: 'Browser security context',
    state: browser.secureContext ? 'ok' : 'warn',
    detail: browser.secureContext
      ? 'Running in a secure context (HTTPS or localhost).'
      : 'Insecure HTTP context disables browser clipboard and microphone APIs.',
    recovery: browser.secureContext ? undefined : 'Open /work/ over HTTPS to use granted clipboard or microphone features.',
  });

  if (grant) {
    const remaining = remainingGrantSeconds(grant, now);
    items.push({
      id: 'grant',
      label: 'Workstation authorization grant',
      state: remaining <= 0 ? 'blocked' : remaining < 120 ? 'warn' : 'ok',
      detail:
        remaining <= 0
          ? 'Authorization grant has expired.'
          : `${grant.role === 'controller' ? 'Controller' : 'Viewer'} grant · Generation ${grant.generation} · ${formatRemainingGrant(remaining)}.`,
      recovery: remaining < 120 ? 'Re-authorize before the grant expires to avoid interruption.' : undefined,
    });
  } else {
    items.push({
      id: 'grant',
      label: 'Workstation authorization grant',
      state: 'info',
      detail: 'Not authorized yet. Admin-console cookies and guest links are never reused.',
    });
  }

  items.push({
    id: 'transport',
    label: 'Media transport',
    state: connectionState === 'connected' ? 'ok' : connectionState === 'failed' ? 'blocked' : 'info',
    detail: `WebRTC state: ${connectionState}.`,
    recovery:
      connectionState === 'failed'
        ? 'Check LAN/VPN reachability, UDP firewall rules, or verify that internet Work access is granted.'
        : undefined,
  });

  if (grant && effective) {
    const featureReport = (
      id: string,
      label: string,
      hostGranted: boolean,
      browserSupported: boolean,
      available: boolean,
    ): WorkDiagnosticItem => {
      if (available) {
        return { id, label, state: 'ok', detail: 'Granted by host and supported by this browser.' };
      }
      if (grant.role === 'viewer') {
        return { id, label, state: 'info', detail: 'Unavailable in view-only mode.' };
      }
      if (!hostGranted) {
        return { id, label, state: 'info', detail: 'Not granted by the PC owner for this workstation authorization.' };
      }
      if (!browserSupported) {
        return {
          id,
          label,
          state: 'warn',
          detail: 'Granted by host, but unsupported or blocked by this browser context.',
          recovery: 'Use a browser with HTTPS and grant the browser permission when prompted.',
        };
      }
      return { id, label, state: 'info', detail: 'Unavailable.' };
    };

    items.push(
      featureReport('playback', 'Audio playback', grant.permissions.playback, browser.audioOutput, effective.playback),
      {
        id: 'microphone',
        label: 'Microphone',
        state: 'info',
        detail:
          grant.role === 'viewer'
            ? 'Unavailable in view-only mode. Browser /work/ sessions are playback-only.'
            : grant.permissions.microphone
              ? 'Microphone forwarding is currently available on Nightjar Desktop and Android only. Browser /work/ sessions are playback-only.'
              : 'Not granted by the PC owner for this workstation authorization. Browser /work/ sessions are playback-only.',
      },
      featureReport(
        'clipboard',
        'Clipboard integration',
        grant.permissions.clipboardRead || grant.permissions.clipboardWrite,
        browser.clipboardRead || browser.clipboardWrite,
        effective.clipboardRead || effective.clipboardWrite,
      ),
      featureReport(
        'files',
        'File transfer',
        grant.permissions.filesRead || grant.permissions.filesWrite,
        browser.filePicker,
        effective.filesRead || effective.filesWrite,
      ),
    );
  }

  items.push({
    id: 'taskbar',
    label: 'Native taskbar integration',
    state: 'info',
    detail: 'Browser sessions display the workstation surface without emulating a native taskbar. Use Nightjar desktop for native per-window taskbars.',
  });

  return items;
}

export interface WorkStreamCallbacks {
  onMedia: (stream: MediaStream) => void;
  onAudioStream?: (stream: MediaStream, track: MediaStreamTrack) => void;
  onStateChange?: (state: string) => void;
  onControlReady?: (ready: boolean) => void;
  onTransportSuspended?: (suspended: boolean) => void;
  onApproved?: (grantPatch: Partial<WorkAuthGrant>) => void;
  onGrantUpdated?: (patch: Partial<WorkAuthGrant>) => void;
  onAudienceUpdated?: (audience: WorkAudienceMember[]) => void;
  onIndicatorsUpdated?: (indicators: Partial<WorkIndicators>) => void;
  onCursor?: (data: ArrayBuffer) => void;
  onClipboardText?: (text: string) => void;
  onClipboardImage?: (image: WorkClipboardImage) => void;
  onSharedFoldersUpdated?: (folders: WorkSharedFolder[], policyRevision?: number) => void;
  onFolderListing?: (listing: WorkFolderListing) => void;
  onFileOffer?: (offer: WorkFileOffer) => void;
  onFileTransferUpdate?: (update: WorkFileTransferUpdate) => void;
  onFileDownloaded?: (file: WorkFileDownloaded) => void;
  onWorkError?: (error: { transferId?: string; message: string; policyChanged?: boolean }) => void;
  onEnded?: (ending: WorkEnding) => void;
}

export interface WorkStreamConnectOptions {
  signal?: AbortSignal;
  now?: () => number;
  fragmentTtlMs?: number;
}

const TERMINAL_SIGNAL_TYPES = new Set([
  'revoked',
  'approval-declined',
  'workstation-ended',
  'workstation-blocked',
]);

function terminalSignalError(message: Message): SignallingError {
  const code =
    typeof message.code === 'string' && message.code
      ? message.code
      : message.type === 'workstation-blocked'
        ? 'isolation-lost'
        : message.type;
  const reason = typeof message.message === 'string' && message.message.trim() ? message.message : undefined;
  return new SignallingError(reason ? neutral(reason.trim()) : describeWorkEnding(code).message, code);
}

function abortSignalError(reason: unknown): SignallingError {
  const code = typeof reason === 'string' && reason.trim() ? reason.trim() : 'cancelled';
  if (code === 'approval-expired' || code === 'expired-grant') {
    return new SignallingError(describeWorkEnding(code).message, code);
  }
  return new SignallingError('Workstation connection was cancelled.', code);
}

const utf8Encoder = new TextEncoder();
const utf8Decoder = new TextDecoder('utf-8', { fatal: true });

// Pure JS SHA-256 fallback (FIPS 180-4) for non-secure HTTP contexts where crypto.subtle is absent.
const SHA256_K = new Uint32Array([
  0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
  0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
  0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
  0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
  0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
  0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
  0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
  0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
]);

function sha256FallbackHex(bytes: Uint8Array): string {
  const bitLen = bytes.byteLength * 8;
  const paddedLen = Math.ceil((bytes.byteLength + 9) / 64) * 64;
  const buf = new Uint8Array(paddedLen);
  buf.set(bytes);
  buf[bytes.byteLength] = 0x80;
  const view = new DataView(buf.buffer);
  view.setUint32(paddedLen - 8, Math.floor(bitLen / 0x100000000), false);
  view.setUint32(paddedLen - 4, bitLen >>> 0, false);

  let h0 = 0x6a09e667;
  let h1 = 0xbb67ae85;
  let h2 = 0x3c6ef372;
  let h3 = 0xa54ff53a;
  let h4 = 0x510e527f;
  let h5 = 0x9b05688c;
  let h6 = 0x1f83d9ab;
  let h7 = 0x5be0cd19;
  const w = new Uint32Array(64);

  for (let offset = 0; offset < paddedLen; offset += 64) {
    for (let i = 0; i < 16; i += 1) {
      w[i] = view.getUint32(offset + i * 4, false);
    }
    for (let i = 16; i < 64; i += 1) {
      const w15 = w[i - 15]!;
      const w2 = w[i - 2]!;
      const s0 = ((w15 >>> 7) | (w15 << 25)) ^ ((w15 >>> 18) | (w15 << 14)) ^ (w15 >>> 3);
      const s1 = ((w2 >>> 17) | (w2 << 15)) ^ ((w2 >>> 19) | (w2 << 13)) ^ (w2 >>> 10);
      w[i] = (w[i - 16]! + s0 + w[i - 7]! + s1) >>> 0;
    }
    let a = h0;
    let b = h1;
    let c = h2;
    let d = h3;
    let e = h4;
    let f = h5;
    let g = h6;
    let h = h7;
    for (let i = 0; i < 64; i += 1) {
      const S1 = ((e >>> 6) | (e << 26)) ^ ((e >>> 11) | (e << 21)) ^ ((e >>> 25) | (e << 7));
      const ch = (e & f) ^ (~e & g);
      const temp1 = (h + S1 + ch + SHA256_K[i]! + w[i]!) >>> 0;
      const S0 = ((a >>> 2) | (a << 30)) ^ ((a >>> 13) | (a << 19)) ^ ((a >>> 22) | (a << 10));
      const maj = (a & b) ^ (a & c) ^ (b & c);
      const temp2 = (S0 + maj) >>> 0;
      h = g;
      g = f;
      f = e;
      e = (d + temp1) >>> 0;
      d = c;
      c = b;
      b = a;
      a = (temp1 + temp2) >>> 0;
    }
    h0 = (h0 + a) >>> 0;
    h1 = (h1 + b) >>> 0;
    h2 = (h2 + c) >>> 0;
    h3 = (h3 + d) >>> 0;
    h4 = (h4 + e) >>> 0;
    h5 = (h5 + f) >>> 0;
    h6 = (h6 + g) >>> 0;
    h7 = (h7 + h) >>> 0;
  }
  return [h0, h1, h2, h3, h4, h5, h6, h7].map((v) => v.toString(16).padStart(8, '0')).join('');
}

/** Compute lowercase 64-char hex SHA-256 digest of `bytes`. */
export async function sha256Hex(bytes: Uint8Array): Promise<string> {
  if (typeof globalThis.crypto?.subtle?.digest === 'function') {
    try {
      const copy = new Uint8Array(bytes.byteLength);
      copy.set(bytes);
      const digest = await globalThis.crypto.subtle.digest('SHA-256', copy.buffer);
      return Array.from(new Uint8Array(digest))
        .map((b) => b.toString(16).padStart(2, '0'))
        .join('');
    } catch {
      // Fall back to pure JS SHA-256.
    }
  }
  return sha256FallbackHex(bytes);
}

export function bytesToBase64(bytes: Uint8Array): string {
  if (bytes.byteLength === 0) return '';
  let binary = '';
  const step = 0x8000;
  for (let i = 0; i < bytes.byteLength; i += step) {
    binary += String.fromCharCode(...bytes.subarray(i, i + step));
  }
  return btoa(binary);
}

export function base64ToBytes(encoded: string): Uint8Array | null {
  if (encoded === '') return new Uint8Array(0);
  try {
    const binary = atob(encoded);
    const out = new Uint8Array(binary.length);
    for (let i = 0; i < binary.length; i += 1) {
      out[i] = binary.charCodeAt(i);
    }
    return out;
  } catch {
    return null;
  }
}

function normalizeFileOffer(msg: Record<string, unknown>): WorkFileOffer | null {
  const transferId =
    typeof msg.transfer_id === 'string' && msg.transfer_id.trim()
      ? msg.transfer_id.trim()
      : typeof msg.transferId === 'string' && msg.transferId.trim()
        ? msg.transferId.trim()
        : typeof msg.id === 'string' && msg.id.trim()
          ? msg.id.trim()
          : '';
  if (!transferId) return null;

  const files: WorkFileOfferEntry[] = [];
  if (Array.isArray(msg.files)) {
    for (const rawEntry of msg.files.slice(0, 64)) {
      if (!rawEntry || typeof rawEntry !== 'object' || Array.isArray(rawEntry)) continue;
      const entry = rawEntry as Record<string, unknown>;
      if (typeof entry.name !== 'string' || !entry.name.trim()) continue;
      const size = typeof entry.size === 'number' && Number.isFinite(entry.size) && entry.size >= 0 ? Math.trunc(entry.size) : 0;
      files.push({
        name: neutral(entry.name.trim()),
        size,
        mime: typeof entry.mime === 'string' && entry.mime.trim() ? neutral(entry.mime.trim()) : undefined,
      });
    }
  } else if (typeof msg.name === 'string' && msg.name.trim()) {
    const size = typeof msg.size === 'number' && Number.isFinite(msg.size) && msg.size >= 0 ? Math.trunc(msg.size) : 0;
    files.push({
      name: neutral(msg.name.trim()),
      size,
      mime: typeof msg.mime === 'string' && msg.mime.trim() ? neutral(msg.mime.trim()) : undefined,
    });
  }
  if (files.length === 0) return null;
  const totalBytes =
    typeof msg.total_bytes === 'number' && Number.isFinite(msg.total_bytes) && msg.total_bytes >= 0
      ? Math.trunc(msg.total_bytes)
      : typeof msg.totalBytes === 'number' && Number.isFinite(msg.totalBytes) && msg.totalBytes >= 0
        ? Math.trunc(msg.totalBytes)
        : files.reduce((sum, item) => sum + item.size, 0);
  return { transferId, files, totalBytes };
}

function normalizeFileTransferState(type: string, rawState: unknown): WorkFileTransferState {
  if (type === 'file-transfer-complete' || type === 'file_transfer_complete') return 'completed';
  if (type === 'file-transfer-error' || type === 'file_transfer_error') return 'failed';
  if (
    rawState === 'offered' ||
    rawState === 'accepted' ||
    rawState === 'in_progress' ||
    rawState === 'verifying' ||
    rawState === 'completed' ||
    rawState === 'rejected' ||
    rawState === 'failed' ||
    rawState === 'cancelled'
  ) {
    return rawState;
  }
  return 'in_progress';
}

function normalizeFileTransferUpdate(type: string, msg: Record<string, unknown>): WorkFileTransferUpdate | null {
  const transferId =
    typeof msg.transfer_id === 'string' && msg.transfer_id.trim()
      ? msg.transfer_id.trim()
      : typeof msg.transferId === 'string' && msg.transferId.trim()
        ? msg.transferId.trim()
        : typeof msg.id === 'string' && msg.id.trim()
          ? msg.id.trim()
          : '';
  if (!transferId) return null;
  const bytesTransferred =
    typeof msg.bytes_transferred === 'number' && Number.isFinite(msg.bytes_transferred) && msg.bytes_transferred >= 0
      ? Math.trunc(msg.bytes_transferred)
      : typeof msg.bytesTransferred === 'number' && Number.isFinite(msg.bytesTransferred) && msg.bytesTransferred >= 0
        ? Math.trunc(msg.bytesTransferred)
        : undefined;
  const totalBytes =
    typeof msg.total_bytes === 'number' && Number.isFinite(msg.total_bytes) && msg.total_bytes >= 0
      ? Math.trunc(msg.total_bytes)
      : typeof msg.totalBytes === 'number' && Number.isFinite(msg.totalBytes) && msg.totalBytes >= 0
        ? Math.trunc(msg.totalBytes)
        : undefined;
  const name = typeof msg.name === 'string' && msg.name.trim() ? neutral(msg.name.trim()) : undefined;
  const message =
    typeof msg.message === 'string' && msg.message.trim()
      ? neutral(msg.message.trim())
      : typeof msg.error === 'string' && msg.error.trim()
        ? neutral(msg.error.trim())
        : undefined;
  return {
    transferId,
    state: normalizeFileTransferState(type, msg.state ?? msg.status),
    name,
    bytesTransferred,
    totalBytes,
    message,
  };
}

type ControlRpcKind =
  | 'clipboard_write'
  | 'clipboard_write_image'
  | 'clipboard_read'
  | 'clipboard_read_image'
  | 'files_list_shares'
  | 'files_list';

interface PendingControlRpc {
  kind: ControlRpcKind;
  payload: Record<string, unknown>;
  expectedPolicyRevision?: number;
  resolve: (value: unknown) => void;
  reject: (error: Error) => void;
  timer?: ReturnType<typeof setTimeout>;
  timeoutMs: number;
  signal?: AbortSignal;
  onAbort?: () => void;
}

interface PendingUpload {
  name: string;
  expectedSha256: string;
  expectedBytes: number;
  totalChunks: number;
  resolve: (result: WorkFileSendResult) => void;
  reject: (error: Error) => void;
  timer: ReturnType<typeof setTimeout>;
  cleanupAbort?: () => void;
}

interface DownloadSlot {
  state: 'requested' | 'receiving' | 'verifying';
  source: 'request' | 'offer';
  shareId: number;
  path: string;
  name: string;
  mime: string;
  expectedOfferName?: string;
  expectedOfferSize?: number;
  expectedSize: number;
  chunkSize: number;
  initialSha256: string | null;
  nextSeq: number;
  receivedBytes: number;
  reservedBytes: number;
  chunks: Uint8Array[];
  aborted: boolean;
  startTimer?: ReturnType<typeof setTimeout>;
}

interface IncomingFragmentState {
  nextSeq: number;
  total: number;
  totalBytes: number;
  chunks: Uint8Array[];
  createdAtMs: number;
}

function isOrderedReliableChannel(channel: RTCDataChannel): boolean {
  const ordered = channel.ordered;
  const maxRetransmits = (channel as { maxRetransmits?: number | null }).maxRetransmits;
  const maxPacketLifeTime = (channel as { maxPacketLifeTime?: number | null }).maxPacketLifeTime;
  return ordered !== false && maxRetransmits == null && maxPacketLifeTime == null;
}

function isPolicyRefreshError(message: string): boolean {
  return /shared folders changed/i.test(message);
}

/**
 * Isolated WebRTC + signalling session for `/work/`.
 * Binds explicitly to one workstation grant token and nonzero generation.
 */
export class WorkStream implements SurfaceInputStream {
  private sig: Signalling | null = null;
  private pc: RTCPeerConnection | null = null;
  private input: RTCDataChannel | null = null;
  private control: RTCDataChannel | null = null;
  private controlReady = false;
  private controlDesynced = false;
  private transportSuspended = false;
  private iceDisconnectTimer: ReturnType<typeof setTimeout> | undefined;
  private videoStream: MediaStream | null = null;
  private audioStream: MediaStream | null = null;
  private cursorChannel: RTCDataChannel | null = null;
  private videoTracks = new Set<MediaStreamTrack>();
  private audioTracks = new Set<MediaStreamTrack>();
  private audioPlaybackEnabled = true;
  private cancelledTransfers = new Set<string>();
  private pendingOffers = new Map<string, WorkFileOffer>();
  private downloads = new Map<string, DownloadSlot>();
  private pendingUploads = new Map<string, PendingUpload>();
  private uploadErrors = new Map<string, string>();
  private activeControlRpc: PendingControlRpc | null = null;
  private queuedControlRpcs: PendingControlRpc[] = [];
  private drainWaiters = new Set<() => void>();
  private incomingFragments = new Map<string, IncomingFragmentState>();
  private incomingFragmentBytes = 0;
  private fragmentPruneTimer: ReturnType<typeof setTimeout> | undefined;
  private nextFragmentSeq = 0;
  private policyRevision: number | undefined = undefined;
  private pendingDisplayIds = new Map<string, number>();
  private held = new Held();
  private moves = new MoveQueue(
    (message) => this.writeInput(message),
    () => this.input?.bufferedAmount ?? 0,
  );
  private connecting = true;
  private pendingTermination: SignallingError | null = null;
  private pendingTerminalCommand: 'restart' | 'end' | 'handoff' | null = null;
  private nextTransferSeq = 0;
  private closed = false;

  private constructor(
    private grant: WorkAuthGrant,
    private callbacks: WorkStreamCallbacks,
    private nowFn: () => number = Date.now,
    private fragmentTtlMs: number = WORK_FRAGMENT_TTL_MS,
  ) {}

  getVideoStream(): MediaStream | null {
    return this.videoStream;
  }

  getAudioStream(): MediaStream | null {
    return this.audioStream;
  }

  hasAudioTrack(): boolean {
    return this.audioTracks.size > 0;
  }

  isControlReady(): boolean {
    return (
      !this.closed &&
      !this.controlDesynced &&
      !this.transportSuspended &&
      this.controlReady &&
      this.control?.readyState === 'open'
    );
  }

  /** Whether the workstation signalling WebSocket is still open. */
  isSignallingLive(): boolean {
    return !this.closed && this.sig !== null && !this.sig.closed;
  }

  /**
   * Requests a fresh IDR keyframe over the live `work-control` channel without tearing down
   * the single-use grant. Permitted for both controller and viewer sessions.
   */
  requestKeyframe(): boolean {
    if (!this.isSignallingLive() || this.control?.readyState !== 'open') return false;
    try {
      this.control.send(JSON.stringify({ type: 'request-keyframe' }));
      return true;
    } catch {
      return false;
    }
  }

  getPolicyRevision(): number | undefined {
    return this.policyRevision;
  }

  getActiveDownloadCount(): number {
    return this.downloads.size;
  }

  getPendingFragmentCount(): number {
    return this.incomingFragments.size;
  }

  getPendingFragmentBytes(): number {
    return this.incomingFragmentBytes;
  }

  static async connect(
    grant: WorkAuthGrant,
    callbacks: WorkStreamCallbacks,
    url = workSignalUrl(location),
    options?: WorkStreamConnectOptions,
  ): Promise<WorkStream> {
    const nowFn = options?.now ?? Date.now;
    const signal = options?.signal;
    if (!Number.isSafeInteger(grant.generation) || grant.generation <= 0) {
      throw new SignallingError('Workstation generation must be nonzero.', 'invalid-generation');
    }
    if (isApprovalExpired(grant, nowFn())) {
      throw new SignallingError(describeWorkEnding('approval-expired').message, 'approval-expired');
    }
    if (isGrantExpired(grant, nowFn())) {
      throw new SignallingError('Workstation authorization grant has expired.', 'expired-grant');
    }
    if (signal?.aborted) {
      throw abortSignalError(signal.reason);
    }

    const fragmentTtlMs =
      typeof options?.fragmentTtlMs === 'number' && Number.isFinite(options.fragmentTtlMs) && options.fragmentTtlMs > 0
        ? options.fragmentTtlMs
        : WORK_FRAGMENT_TTL_MS;
    const stream = new WorkStream({ ...grant }, callbacks, nowFn, fragmentTtlMs);
    let rejectAbort: ((error: Error) => void) | null = null;
    const abortPromise = signal
      ? new Promise<never>((_, reject) => {
          rejectAbort = reject;
        })
      : null;
    const onAbort = () => {
      stream.teardown();
      rejectAbort?.(abortSignalError(signal?.reason));
    };
    signal?.addEventListener('abort', onAbort, { once: true });

    const raceAbort = <T>(promise: Promise<T>): Promise<T> =>
      abortPromise ? Promise.race([promise, abortPromise]) : promise;

    const computeWaitTimeoutMs = (pendingApproval: boolean): number => {
      const current = nowFn();
      const grantLeft = stream.grant.expiresAtMs - current;
      if (grantLeft <= 0) return 0;
      if (pendingApproval) {
        const approvalLeft =
          stream.grant.approvalExpiresAtMs !== null ? stream.grant.approvalExpiresAtMs - current : grantLeft;
        return Math.min(Math.max(0, Math.min(grantLeft, approvalLeft)), 2_147_483_647);
      }
      return Math.min(15_000, grantLeft);
    };

    try {
      const openTimeoutMs = Math.max(1, Math.min(15_000, computeWaitTimeoutMs(stream.grant.approvalPending)));
      const sig = await raceAbort(Signalling.openWith(url, [WORK_PROTOCOL], openTimeoutMs));
      if (signal?.aborted || stream.closed) {
        sig.close();
        throw abortSignalError(signal?.reason);
      }
      stream.sig = sig;

      sig.onclose = () => {
        if (stream.closed) return;
        if (stream.pendingTerminalCommand !== null) {
          // Terminal command caller is awaiting ack/close and will report honest status.
          return;
        }
        const reason = sig.closeReason || undefined;
        if (stream.connecting) {
          stream.pendingTermination = new SignallingError(
            describeWorkEnding('connection-lost', reason).message,
            'connection-lost',
          );
          return;
        }
        stream.teardown();
        callbacks.onEnded?.(describeWorkEnding('connection-lost', reason));
      };

      sig.on((message) => stream.handleMessage(message));

      const authTimeoutMs = computeWaitTimeoutMs(stream.grant.approvalPending);
      if (authTimeoutMs <= 0) {
        const code = isApprovalExpired(stream.grant, nowFn()) ? 'approval-expired' : 'expired-grant';
        throw new SignallingError(describeWorkEnding(code).message, code);
      }

      const authReply = await raceAbort(
        sig.request(
          'work-authenticate',
          {
            grant_token: stream.grant.grantToken,
            generation: stream.grant.generation,
            role: stream.grant.role,
          },
          ['work-authenticated', 'offer', 'revoked', 'approval-declined', 'workstation-ended', 'workstation-blocked'],
          authTimeoutMs,
          (m) => !('generation' in m) || stream.matchesActiveGeneration(m.generation),
        ),
      );
      if (TERMINAL_SIGNAL_TYPES.has(authReply.type)) {
        throw terminalSignalError(authReply);
      }
      if (authReply.type === 'work-authenticated' && !stream.matchesActiveGeneration(authReply.generation)) {
        throw new SignallingError('Workstation generation mismatch.', 'stale-generation');
      }
      if (authReply.type === 'offer' && 'generation' in authReply && !stream.matchesActiveGeneration(authReply.generation)) {
        throw new SignallingError('Workstation generation mismatch.', 'stale-generation');
      }
      if (Array.isArray(authReply.audience)) {
        const audience = normalizeAudience(authReply.audience, stream.grant.presentations);
        stream.grant = { ...stream.grant, audience };
        callbacks.onAudienceUpdated?.(audience);
      }
      const stillPendingApproval =
        authReply.type === 'work-authenticated' &&
        (authReply.approval_pending === true || authReply.approvalPending === true);
      if (stream.grant.approvalPending && !stillPendingApproval) {
        const patch: Partial<WorkAuthGrant> = { approvalPending: false, approvalExpiresAtMs: null };
        stream.grant = { ...stream.grant, ...patch };
        callbacks.onApproved?.(patch);
      }

      await raceAbort(
        stream.startWebRtc(
          authReply,
          authReply.type === 'offer' ? authReply : undefined,
          computeWaitTimeoutMs,
          nowFn,
        ),
      );

      if (stream.pendingTermination) {
        throw stream.pendingTermination;
      }
      stream.connecting = false;
      return stream;
    } catch (error) {
      const terminal = stream.pendingTermination;
      stream.teardown();
      if (signal?.aborted) {
        throw abortSignalError(signal.reason);
      }
      if (terminal) {
        throw terminal;
      }
      if (error instanceof SignallingError && !error.code) {
        if (isApprovalExpired(stream.grant, nowFn())) {
          throw new SignallingError(describeWorkEnding('approval-expired').message, 'approval-expired');
        }
        if (isGrantExpired(stream.grant, nowFn())) {
          throw new SignallingError(describeWorkEnding('expired-grant').message, 'expired-grant');
        }
      }
      throw error;
    } finally {
      signal?.removeEventListener('abort', onAbort);
    }
  }

  private matchesActiveGeneration(gen: unknown): boolean {
    return typeof gen === 'number' && Number.isSafeInteger(gen) && gen === this.grant.generation;
  }

  private assertNotExpired() {
    if (isGrantExpired(this.grant, this.nowFn())) {
      const ending = describeWorkEnding('expired-grant');
      this.teardown();
      this.callbacks.onEnded?.(ending);
      throw new SignallingError(ending.message, 'expired-grant');
    }
  }

  private recordCancelledTransfer(transferId: string) {
    if (this.cancelledTransfers.has(transferId)) return;
    if (this.cancelledTransfers.size >= MAX_CANCELLED_TRANSFERS) {
      const oldest = this.cancelledTransfers.values().next().value;
      if (oldest !== undefined) this.cancelledTransfers.delete(oldest);
    }
    this.cancelledTransfers.add(transferId);
  }

  private totalReservedDownloadBytes(): number {
    let total = 0;
    for (const slot of this.downloads.values()) {
      total += slot.reservedBytes;
    }
    return total;
  }

  private suspendMediaAndInput() {
    if (this.transportSuspended) return;
    this.transportSuspended = true;
    this.releaseAll();
    for (const track of this.videoTracks) {
      try {
        track.enabled = false;
      } catch {
        // Ignore readonly mock tracks.
      }
    }
    for (const track of this.audioTracks) {
      try {
        track.enabled = false;
      } catch {
        // Ignore readonly mock tracks.
      }
    }
    this.callbacks.onTransportSuspended?.(true);
  }

  private resumeMediaAndInput() {
    if (!this.transportSuspended || this.closed) return;
    this.transportSuspended = false;
    for (const track of this.videoTracks) {
      try {
        track.enabled = true;
      } catch {
        // Ignore readonly mock tracks.
      }
    }
    const allowAudio = this.audioPlaybackEnabled && this.grant.role === 'controller' && this.grant.permissions.playback;
    for (const track of this.audioTracks) {
      try {
        track.enabled = allowAudio;
      } catch {
        // Ignore readonly mock tracks.
      }
    }
    this.callbacks.onTransportSuspended?.(false);
  }

  private terminateFromTransport(reason?: string) {
    if (this.closed || this.pendingTerminalCommand !== null) return;
    this.suspendMediaAndInput();
    const ending = describeWorkEnding('connection-lost', reason);
    if (this.connecting) {
      this.pendingTermination = new SignallingError(ending.message, ending.code);
      this.teardown();
      return;
    }
    this.teardown();
    this.callbacks.onEnded?.(ending);
  }

  private pinControlChannel(channel: RTCDataChannel) {
    if (this.closed || !isOrderedReliableChannel(channel) || this.control !== null) {
      try {
        channel.close();
      } catch {
        // Ignore close failures on rejected duplicate/unreliable channel.
      }
      return;
    }
    this.control = channel;
    this.controlReady = false;
    channel.onmessage = (event) => {
      if (this.control !== channel) return;
      this.handleControlMessage(event.data);
    };
    channel.onclose = () => {
      if (this.control !== channel || this.closed) return;
      this.controlReady = false;
      this.callbacks.onControlReady?.(false);
      this.terminateFromTransport('Workstation control channel closed.');
    };
    channel.onerror = () => {
      if (this.control !== channel || this.closed) return;
      this.controlReady = false;
      this.callbacks.onControlReady?.(false);
      this.terminateFromTransport('Workstation control channel encountered a transport error.');
    };
  }

  private ensureControlReady(): RTCDataChannel {
    this.assertNotExpired();
    if (this.controlDesynced) {
      throw new SignallingError(
        'Workstation control channel lost synchronization after an unanswered request. Reconnect to continue.',
        'control-channel-desynced',
      );
    }
    if (this.closed || this.transportSuspended) {
      throw new SignallingError('Workstation session is not connected.', 'control-channel-closed');
    }
    if (!this.control || this.control.readyState !== 'open') {
      throw new SignallingError('Workstation control channel is not open.', 'control-channel-closed');
    }
    if (!this.controlReady) {
      throw new SignallingError('Workstation control channel is still initializing.', 'control-channel-not-ready');
    }
    return this.control;
  }

  private sendControlJson(channel: RTCDataChannel, payload: Record<string, unknown>) {
    this.assertNotExpired();
    const json = JSON.stringify(payload);
    const utf8 = utf8Encoder.encode(json);
    if (utf8.byteLength <= WORK_SCTP_MAX_SINGLE_BYTES) {
      channel.send(json);
      return;
    }
    const id = `frag-${this.grant.generation}-${++this.nextFragmentSeq}`;
    const total = Math.ceil(utf8.byteLength / WORK_FRAGMENT_CHUNK_BYTES);
    for (let seq = 0; seq < total; seq += 1) {
      const start = seq * WORK_FRAGMENT_CHUNK_BYTES;
      const slice = utf8.subarray(start, Math.min(utf8.byteLength, start + WORK_FRAGMENT_CHUNK_BYTES));
      channel.send(
        JSON.stringify({
          type: 'work_fragment',
          id,
          seq,
          total,
          data: bytesToBase64(slice),
        }),
      );
    }
  }

  private enqueueControlRpc<T>(
    kind: ControlRpcKind,
    payload: Record<string, unknown>,
    options?: { signal?: AbortSignal; timeoutMs?: number; expectedPolicyRevision?: number },
  ): Promise<T> {
    try {
      this.ensureControlReady();
    } catch (error) {
      return Promise.reject(error);
    }
    if (options?.signal?.aborted) {
      return Promise.reject(abortSignalError(options.signal.reason));
    }
    if (this.queuedControlRpcs.length >= MAX_QUEUED_CONTROL_RPCS) {
      return Promise.reject(new SignallingError('Too many pending workstation control requests.', 'control-queue-full'));
    }
    return new Promise<T>((resolve, reject) => {
      const entry: PendingControlRpc = {
        kind,
        payload,
        expectedPolicyRevision: options?.expectedPolicyRevision,
        resolve: (value) => resolve(value as T),
        reject,
        timeoutMs: options?.timeoutMs ?? DEFAULT_CONTROL_RPC_TIMEOUT_MS,
        signal: options?.signal,
      };
      if (options?.signal) {
        const onAbort = () => {
          const queuedIndex = this.queuedControlRpcs.indexOf(entry);
          if (queuedIndex >= 0) {
            this.queuedControlRpcs.splice(queuedIndex, 1);
            reject(abortSignalError(options.signal?.reason));
            return;
          }
          if (this.activeControlRpc === entry) {
            // H2: An uncorrelated in-flight RPC was already written to the wire; aborting it
            // leaves the FIFO reply stream desynchronized, so never advance to queued requests.
            this.desyncControlChannel(abortSignalError(options.signal?.reason));
          }
        };
        entry.onAbort = onAbort;
        options.signal.addEventListener('abort', onAbort, { once: true });
      }
      if (!this.activeControlRpc) {
        this.dispatchControlRpc(entry);
      } else {
        this.queuedControlRpcs.push(entry);
      }
    });
  }

  private desyncControlChannel(activeError: Error) {
    // H2: Release any held keys/buttons on the input channel BEFORE clearing controlReady
    // so no held input is stranded, without writing extra frames onto the desynced control pipe.
    this.releaseHeldInputOnly();
    this.controlDesynced = true;
    const wasReady = this.controlReady;
    this.controlReady = false;
    const active = this.activeControlRpc;
    this.activeControlRpc = null;
    if (active) {
      this.cleanupRpcListeners(active);
      active.reject(activeError);
    }
    const desyncErr = new SignallingError(
      'Workstation control channel lost synchronization after an unanswered request. Reconnect to continue.',
      'control-channel-desynced',
    );
    const queued = this.queuedControlRpcs.splice(0);
    for (const entry of queued) {
      this.cleanupRpcListeners(entry);
      entry.reject(desyncErr);
    }
    if (wasReady) {
      this.callbacks.onControlReady?.(false);
    }
  }

  private dispatchControlRpc(entry: PendingControlRpc) {
    if (this.controlDesynced) {
      this.cleanupRpcListeners(entry);
      entry.reject(
        new SignallingError(
          'Workstation control channel lost synchronization after an unanswered request. Reconnect to continue.',
          'control-channel-desynced',
        ),
      );
      return;
    }
    if (entry.signal?.aborted) {
      entry.reject(abortSignalError(entry.signal.reason));
      this.pumpControlRpcQueue();
      return;
    }
    let channel: RTCDataChannel;
    try {
      channel = this.ensureControlReady();
    } catch (error) {
      this.cleanupRpcListeners(entry);
      entry.reject(error instanceof Error ? error : new SignallingError(String(error), 'control-channel-closed'));
      this.pumpControlRpcQueue();
      return;
    }
    this.activeControlRpc = entry;
    entry.timer = setTimeout(() => {
      if (this.activeControlRpc !== entry) return;
      // H2: Timeout desynchronizes uncorrelated FIFO reply order — reject active + queued RPCs
      // and lock the control RPC pipe so late replies can never resolve a subsequent request.
      this.desyncControlChannel(
        new SignallingError('The workstation did not answer the request in time.', 'control-timeout'),
      );
      this.callbacks.onWorkError?.({
        message: 'Workstation control request timed out and lost synchronization. Reconnect to continue.',
      });
    }, entry.timeoutMs);
    try {
      this.sendControlJson(channel, entry.payload);
    } catch (error) {
      this.desyncControlChannel(
        error instanceof Error ? error : new SignallingError(String(error), 'control-send-failed'),
      );
    }
  }

  private cleanupRpcListeners(entry: PendingControlRpc) {
    if (entry.timer !== undefined) {
      clearTimeout(entry.timer);
      entry.timer = undefined;
    }
    if (entry.signal && entry.onAbort) {
      entry.signal.removeEventListener('abort', entry.onAbort);
      entry.onAbort = undefined;
    }
  }

  private settleActiveControlRpc(value: unknown, error?: Error) {
    const active = this.activeControlRpc;
    if (!active) return;
    this.activeControlRpc = null;
    this.cleanupRpcListeners(active);
    if (error) active.reject(error);
    else active.resolve(value);
    if (!this.controlDesynced) {
      this.pumpControlRpcQueue();
    }
  }

  private pumpControlRpcQueue() {
    if (this.activeControlRpc || this.closed || this.controlDesynced) return;
    const next = this.queuedControlRpcs.shift();
    if (next) this.dispatchControlRpc(next);
  }

  private rejectAllPendingControlOps(error: Error) {
    if (this.activeControlRpc) {
      const active = this.activeControlRpc;
      this.activeControlRpc = null;
      this.cleanupRpcListeners(active);
      active.reject(error);
    }
    const queued = this.queuedControlRpcs.splice(0);
    for (const entry of queued) {
      this.cleanupRpcListeners(entry);
      entry.reject(error);
    }
    for (const [transferId, pending] of this.pendingUploads) {
      clearTimeout(pending.timer);
      pending.cleanupAbort?.();
      this.pendingUploads.delete(transferId);
      pending.reject(error);
    }
    for (const [transferId, slot] of this.downloads) {
      if (slot.startTimer !== undefined) {
        clearTimeout(slot.startTimer);
        slot.startTimer = undefined;
      }
      slot.chunks = [];
      if (slot.state === 'verifying') {
        slot.aborted = true;
      } else {
        this.downloads.delete(transferId);
      }
    }
    this.wakeDrainWaiters();
  }

  private wakeDrainWaiters() {
    for (const wake of [...this.drainWaiters]) {
      wake();
    }
    this.drainWaiters.clear();
  }

  private deleteFragmentState(id: string) {
    const existing = this.incomingFragments.get(id);
    if (!existing) return;
    this.incomingFragmentBytes = Math.max(0, this.incomingFragmentBytes - existing.totalBytes);
    this.incomingFragments.delete(id);
    if (this.incomingFragments.size === 0 && this.fragmentPruneTimer !== undefined) {
      clearTimeout(this.fragmentPruneTimer);
      this.fragmentPruneTimer = undefined;
    }
  }

  private scheduleFragmentPrune(nowMs = this.nowFn()) {
    if (this.fragmentPruneTimer !== undefined) {
      clearTimeout(this.fragmentPruneTimer);
      this.fragmentPruneTimer = undefined;
    }
    if (this.closed || this.incomingFragments.size === 0) return;
    let earliestDeadline = Infinity;
    for (const state of this.incomingFragments.values()) {
      const deadline = state.createdAtMs + this.fragmentTtlMs;
      if (deadline < earliestDeadline) earliestDeadline = deadline;
    }
    if (!Number.isFinite(earliestDeadline)) return;
    const delay = Math.max(0, Math.min(earliestDeadline - nowMs, this.fragmentTtlMs));
    this.fragmentPruneTimer = setTimeout(() => {
      this.fragmentPruneTimer = undefined;
      if (this.closed) return;
      this.pruneExpiredFragments(this.nowFn());
    }, delay);
  }

  private pruneExpiredFragments(nowMs: number) {
    for (const [id, state] of this.incomingFragments) {
      if (nowMs - state.createdAtMs >= this.fragmentTtlMs) {
        this.deleteFragmentState(id);
      }
    }
    this.scheduleFragmentPrune(nowMs);
  }

  private failDownload(transferId: string, name: string, message: string, notifyHost = true) {
    const slot = this.downloads.get(transferId);
    const alreadyAbortedVerifying = Boolean(slot && slot.state === 'verifying' && slot.aborted);
    if (slot) {
      if (slot.startTimer !== undefined) {
        clearTimeout(slot.startTimer);
        slot.startTimer = undefined;
      }
      slot.chunks = [];
      if (slot.state === 'verifying') {
        // B3: Keep the concurrency slot & reservedBytes held until the in-flight async
        // SHA-256 verifier's `finally` block completes so no 5th download can slip in early.
        slot.aborted = true;
      } else {
        this.downloads.delete(transferId);
      }
    }
    this.recordCancelledTransfer(transferId);
    if (notifyHost && this.control?.readyState === 'open' && !this.closed) {
      try {
        this.control.send(
          JSON.stringify({
            type: 'file_download_cancel',
            generation: this.grant.generation,
            transfer_id: transferId,
          }),
        );
      } catch {
        // Ignore cancel send failures during error cleanup.
      }
    }
    if (!alreadyAbortedVerifying) {
      this.callbacks.onFileTransferUpdate?.({
        transferId,
        state: 'failed',
        name,
        message,
      });
    }
  }

  private handleControlMessage(rawData: unknown, allowFragment = true) {
    if (this.closed || typeof rawData !== 'string') return;
    let parsed: unknown;
    try {
      parsed = JSON.parse(rawData);
    } catch {
      return;
    }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return;
    const msg = parsed as Record<string, unknown>;
    const type = typeof msg.type === 'string' ? msg.type : '';
    if (!type) return;

    // H8: If a control event carries a generation field, it must strictly match active numeric generation.
    if ('generation' in msg && !this.matchesActiveGeneration(msg.generation)) {
      return;
    }

    if (type === 'work-ready' || type === 'work_ready') {
      if (!this.controlReady && !this.controlDesynced) {
        this.controlReady = true;
        this.callbacks.onControlReady?.(true);
      }
      return;
    }

    if (allowFragment && (type === 'work_fragment' || type === 'work-fragment')) {
      const nowMs = this.nowFn();
      this.pruneExpiredFragments(nowMs);
      const id = typeof msg.id === 'string' ? msg.id.trim() : '';
      const seq = typeof msg.seq === 'number' && Number.isSafeInteger(msg.seq) ? msg.seq : -1;
      const total = typeof msg.total === 'number' && Number.isSafeInteger(msg.total) ? msg.total : 0;
      const data = typeof msg.data === 'string' ? msg.data : '';
      const maxEncodedChunkChars = Math.ceil((WORK_FRAGMENT_CHUNK_BYTES * 4) / 3) + 4;
      if (
        !id ||
        utf8ByteLength(id) > WORK_FRAGMENT_MAX_ID_BYTES ||
        hasControlChar(id) ||
        seq < 0 ||
        total <= 0 ||
        total > WORK_FRAGMENT_MAX_CHUNKS ||
        seq >= total ||
        !data ||
        data.length > maxEncodedChunkChars
      ) {
        if (id) this.deleteFragmentState(id);
        return;
      }
      const chunk = base64ToBytes(data);
      if (!chunk || chunk.byteLength === 0 || chunk.byteLength > WORK_FRAGMENT_CHUNK_BYTES) {
        this.deleteFragmentState(id);
        return;
      }
      let state = this.incomingFragments.get(id);
      if (!state) {
        if (seq !== 0 || this.incomingFragments.size >= WORK_FRAGMENT_MAX_CONCURRENT) return;
        state = { nextSeq: 0, total, totalBytes: 0, chunks: [], createdAtMs: nowMs };
        this.incomingFragments.set(id, state);
        this.scheduleFragmentPrune(nowMs);
      }
      if (
        state.total !== total ||
        state.nextSeq !== seq ||
        state.totalBytes + chunk.byteLength > WORK_FRAGMENT_MAX_TOTAL_BYTES ||
        this.incomingFragmentBytes + chunk.byteLength > WORK_FRAGMENT_MAX_TOTAL_BYTES
      ) {
        this.deleteFragmentState(id);
        return;
      }
      // H9: Never refresh createdAtMs on subsequent fragments — hard TTL from seq === 0.
      state.chunks.push(chunk);
      state.totalBytes += chunk.byteLength;
      state.nextSeq += 1;
      this.incomingFragmentBytes += chunk.byteLength;
      if (state.nextSeq === state.total) {
        this.deleteFragmentState(id);
        const merged = new Uint8Array(state.totalBytes);
        let offset = 0;
        for (const part of state.chunks) {
          merged.set(part, offset);
          offset += part.byteLength;
        }
        try {
          const decodedJson = utf8Decoder.decode(merged);
          this.handleControlMessage(decodedJson, false);
        } catch {
          // Invalid UTF-8 fragment payload; drop safely.
        }
      }
      return;
    }

    if (type === 'work-error' || type === 'work_error') {
      const transferId =
        typeof msg.transfer_id === 'string' && msg.transfer_id.trim()
          ? msg.transfer_id.trim()
          : typeof msg.transferId === 'string' && msg.transferId.trim()
            ? msg.transferId.trim()
            : undefined;
      const message =
        typeof msg.message === 'string' && msg.message.trim()
          ? neutral(msg.message.trim())
          : 'The requested Work action was refused.';
      const policyChanged = !transferId && isPolicyRefreshError(message);

      if (transferId) {
        const pendingUpload = this.pendingUploads.get(transferId);
        if (pendingUpload) {
          clearTimeout(pendingUpload.timer);
          pendingUpload.cleanupAbort?.();
          this.pendingUploads.delete(transferId);
          this.recordCancelledTransfer(transferId);
          this.callbacks.onFileTransferUpdate?.({
            transferId,
            state: 'failed',
            name: pendingUpload.name,
            message,
          });
          pendingUpload.reject(new SignallingError(message, 'work-error'));
          this.callbacks.onWorkError?.({ transferId, message });
          return;
        }
        const download = this.downloads.get(transferId);
        if (download) {
          this.failDownload(transferId, download.name, message, false);
          this.callbacks.onWorkError?.({ transferId, message });
          return;
        }
        // Upload still streaming chunks: record error so sendFile aborts immediately.
        if (this.uploadErrors.size >= MAX_CANCELLED_TRANSFERS) {
          const oldest = this.uploadErrors.keys().next().value;
          if (oldest !== undefined) this.uploadErrors.delete(oldest);
        }
        this.uploadErrors.set(transferId, message);
        this.wakeDrainWaiters();
        this.callbacks.onWorkError?.({ transferId, message });
        return;
      }

      if (policyChanged) {
        // Host invalidated staging, offers, downloads, and cursors (`workstation.rs:439-443`).
        const err = new SignallingError(message, 'policy-changed');
        this.pendingOffers.clear();
        for (const [id, pending] of this.pendingUploads) {
          clearTimeout(pending.timer);
          pending.cleanupAbort?.();
          this.pendingUploads.delete(id);
          this.recordCancelledTransfer(id);
          this.callbacks.onFileTransferUpdate?.({ transferId: id, state: 'failed', name: pending.name, message });
          pending.reject(err);
        }
        for (const [id, slot] of this.downloads) {
          if (slot.state !== 'verifying') {
            this.failDownload(id, slot.name, message, false);
          }
        }
        if (this.activeControlRpc && (this.activeControlRpc.kind === 'files_list' || this.activeControlRpc.kind === 'files_list_shares')) {
          this.settleActiveControlRpc(undefined, err);
        }
        this.callbacks.onWorkError?.({ message, policyChanged: true });
        return;
      }

      if (this.activeControlRpc) {
        this.settleActiveControlRpc(undefined, new SignallingError(message, 'work-error'));
      }
      this.callbacks.onWorkError?.({ message });
      return;
    }

    if (type === 'clipboard_written' || type === 'clipboard-written') {
      if (this.controlDesynced) return;
      if (
        this.activeControlRpc &&
        (this.activeControlRpc.kind === 'clipboard_write' || this.activeControlRpc.kind === 'clipboard_write_image')
      ) {
        this.settleActiveControlRpc(true);
      }
      return;
    }

    if (type === 'clipboard-text' || type === 'clipboard_text') {
      if (this.controlDesynced) return;
      if (this.grant.role === 'controller' && this.grant.permissions.clipboardRead && typeof msg.text === 'string') {
        const text = msg.text;
        if (this.activeControlRpc?.kind === 'clipboard_read') {
          this.settleActiveControlRpc(text);
        }
        this.callbacks.onClipboardText?.(text);
      } else if (this.activeControlRpc?.kind === 'clipboard_read') {
        this.settleActiveControlRpc(undefined, new SignallingError('Invalid clipboard text reply from host.', 'invalid-reply'));
      }
      return;
    }

    if (type === 'clipboard-image' || type === 'clipboard_image') {
      if (this.controlDesynced) return;
      if (
        this.grant.role === 'controller' &&
        this.grant.permissions.clipboardRead &&
        this.grant.permissions.clipboardImage === true
      ) {
        const mime = typeof msg.mime === 'string' ? msg.mime.trim().toLowerCase() : '';
        const data = typeof msg.data === 'string' ? msg.data.trim() : '';
        const maxEncodedChars = Math.ceil((WORK_CLIPBOARD_IMAGE_MAX_BYTES * 4) / 3) + 16;
        if (mime === 'image/png' && data.length > 0 && data.length <= maxEncodedChars) {
          const decoded = base64ToBytes(data);
          const pngCheck = decoded ? validatePngBytes(decoded) : { ok: false as const, reason: 'Invalid base64 image.' };
          if (decoded && pngCheck.ok) {
            const declaredLen = msg.byte_length ?? msg.byteLength;
            if (declaredLen === undefined || declaredLen === decoded.byteLength) {
              const image: WorkClipboardImage = {
                mime: 'image/png',
                dataBase64: data,
                bytes: decoded,
                byteLength: decoded.byteLength,
                receivedAtMs: this.nowFn(),
              };
              if (this.activeControlRpc?.kind === 'clipboard_read_image') {
                this.settleActiveControlRpc(image);
              }
              this.callbacks.onClipboardImage?.(image);
              return;
            }
          }
        }
      }
      if (this.activeControlRpc?.kind === 'clipboard_read_image') {
        this.settleActiveControlRpc(
          undefined,
          new SignallingError('Host returned an unsupported or invalid clipboard image.', 'invalid-clipboard-image'),
        );
      }
      return;
    }

    if (type === 'files-shares' || type === 'files_shares') {
      if (this.controlDesynced) return;
      if (this.grant.role === 'controller' && (this.grant.permissions.filesRead || this.grant.permissions.filesWrite)) {
        const folders = normalizeSharedFolders(msg.shared_folders ?? msg.sharedFolders ?? msg.folders);
        const rawRev = msg.policy_revision ?? msg.policyRevision;
        const policyRevision =
          typeof rawRev === 'number' && Number.isSafeInteger(rawRev) && rawRev > 0 ? rawRev : undefined;
        if (policyRevision !== undefined) {
          this.policyRevision = policyRevision;
        }
        this.grant = { ...this.grant, sharedFolders: folders };
        const result: WorkSharedFoldersResult = { folders, ...(policyRevision !== undefined ? { policyRevision } : {}) };
        if (this.activeControlRpc?.kind === 'files_list_shares') {
          this.settleActiveControlRpc(result);
        }
        this.callbacks.onSharedFoldersUpdated?.(folders, policyRevision);
      } else if (this.activeControlRpc?.kind === 'files_list_shares') {
        this.settleActiveControlRpc(undefined, new SignallingError('Shared folder listing not granted.', 'files-read-denied'));
      }
      return;
    }

    if (type === 'files-list' || type === 'files_list' || type === 'files-entries' || type === 'files_entries') {
      if (this.controlDesynced) return;
      // M4: Ignore unsolicited folder listings — only accept replies matching an active files_list request.
      if (this.activeControlRpc?.kind !== 'files_list') {
        return;
      }
      if (this.grant.role !== 'controller' || !this.grant.permissions.filesRead) {
        this.settleActiveControlRpc(undefined, new SignallingError('Folder browsing is not granted.', 'files-read-denied'));
        return;
      }
      const listing = normalizeFolderListing(msg);
      if (!listing) {
        this.settleActiveControlRpc(undefined, new SignallingError('Host returned an invalid folder listing.', 'invalid-reply'));
        return;
      }
      const expectedShareId = this.activeControlRpc.payload.share_id;
      const expectedPath =
        typeof this.activeControlRpc.payload.path === 'string' ? this.activeControlRpc.payload.path : '';
      const expectedCursor =
        typeof this.activeControlRpc.payload.cursor === 'string' ? this.activeControlRpc.payload.cursor : undefined;
      const expectedPolicyRev = this.activeControlRpc.expectedPolicyRevision;
      const rawReplyRev = msg.policy_revision ?? msg.policyRevision;
      const policyRevMatches =
        rawReplyRev === undefined
          ? expectedPolicyRev === undefined || this.policyRevision === undefined || this.policyRevision === expectedPolicyRev
          : typeof rawReplyRev === 'number' &&
            Number.isSafeInteger(rawReplyRev) &&
            rawReplyRev > 0 &&
            (expectedPolicyRev === undefined || rawReplyRev === expectedPolicyRev) &&
            (this.policyRevision === undefined || rawReplyRev === this.policyRevision);
      const rawReplyCursor = msg.cursor;
      const cursorMatches =
        rawReplyCursor === undefined ? true : typeof rawReplyCursor === 'string' && rawReplyCursor === expectedCursor;
      if (
        listing.shareId !== expectedShareId ||
        listing.path !== expectedPath ||
        !cursorMatches ||
        !policyRevMatches
      ) {
        // M4: Reject mismatched/stale folder listings so they never corrupt the active folder view.
        return;
      }
      this.settleActiveControlRpc(listing);
      this.callbacks.onFolderListing?.(listing);
      return;
    }

    if (type === 'file-download-start' || type === 'file_download_start') {
      if (this.grant.role !== 'controller' || !this.grant.permissions.filesRead) return;
      const transferId =
        typeof msg.transfer_id === 'string'
          ? msg.transfer_id.trim()
          : typeof msg.transferId === 'string'
            ? msg.transferId.trim()
            : '';
      if (!transferId || this.cancelledTransfers.has(transferId)) return;
      const slot = this.downloads.get(transferId);
      // B3: Reject unsolicited download starts not locally requested.
      if (!slot) return;
      // B3: Reject duplicate file_download_start for an already-started transfer.
      if (slot.state !== 'requested') {
        this.failDownload(transferId, slot.name, 'Download rejected: duplicate start header from host.');
        return;
      }
      if (slot.startTimer !== undefined) {
        clearTimeout(slot.startTimer);
        slot.startTimer = undefined;
      }
      const size = msg.size;
      const rawChunkSize = msg.chunk_size ?? msg.chunkSize;
      const name = typeof msg.name === 'string' && msg.name.trim() ? neutral(msg.name.trim()) : slot.name;
      const mime = typeof msg.mime === 'string' && msg.mime.trim() ? msg.mime.trim() : 'application/octet-stream';
      const rawInitialSha = msg.sha256;
      const initialSha256 =
        typeof rawInitialSha === 'string' && rawInitialSha.trim()
          ? rawInitialSha.trim().toLowerCase()
          : rawInitialSha === undefined || rawInitialSha === null
            ? null
            : 'invalid';

      if (
        typeof size !== 'number' ||
        !Number.isSafeInteger(size) ||
        size < 0 ||
        size > WORK_FILE_MAX_BYTES
      ) {
        this.failDownload(transferId, name, 'Download rejected: invalid or oversized file length.');
        return;
      }
      if (
        typeof rawChunkSize !== 'number' ||
        !Number.isSafeInteger(rawChunkSize) ||
        rawChunkSize < 1024 ||
        rawChunkSize > WORK_FILE_CHUNK_BYTES
      ) {
        this.failDownload(transferId, name, 'Download rejected: invalid host chunk size.');
        return;
      }
      if (initialSha256 !== null && !/^[0-9a-f]{64}$/.test(initialSha256)) {
        this.failDownload(transferId, name, 'Download rejected: malformed SHA-256 digest header.');
        return;
      }
      // M4: Validate accepted host file_offer metadata against the resulting file_download_start.
      if (slot.source === 'offer') {
        if (slot.expectedOfferSize !== undefined && size !== slot.expectedOfferSize) {
          this.failDownload(transferId, slot.name, 'Download rejected: file size does not match the accepted offer.');
          return;
        }
        if (
          slot.expectedOfferName !== undefined &&
          typeof msg.name === 'string' &&
          neutral(msg.name.trim()) !== slot.expectedOfferName
        ) {
          this.failDownload(transferId, slot.name, 'Download rejected: file name does not match the accepted offer.');
          return;
        }
      }
      if (this.totalReservedDownloadBytes() - slot.reservedBytes + size > MAX_TOTAL_DOWNLOAD_BYTES) {
        this.failDownload(transferId, name, 'Download rejected: concurrent download memory limit exceeded.');
        return;
      }

      slot.state = 'receiving';
      slot.name = name;
      slot.mime = mime;
      slot.expectedSize = size;
      slot.reservedBytes = size;
      slot.chunkSize = rawChunkSize;
      slot.initialSha256 = initialSha256;
      slot.nextSeq = 0;
      slot.receivedBytes = 0;
      slot.chunks = [];

      this.callbacks.onFileTransferUpdate?.({
        transferId,
        state: 'in_progress',
        name,
        bytesTransferred: 0,
        totalBytes: size,
      });
      return;
    }

    if (type === 'file-download-chunk' || type === 'file_download_chunk') {
      if (this.grant.role !== 'controller' || !this.grant.permissions.filesRead) return;
      const transferId =
        typeof msg.transfer_id === 'string'
          ? msg.transfer_id.trim()
          : typeof msg.transferId === 'string'
            ? msg.transferId.trim()
            : '';
      const slot = transferId ? this.downloads.get(transferId) : undefined;
      if (!slot || slot.state !== 'receiving') return;
      if (this.cancelledTransfers.has(transferId)) {
        this.downloads.delete(transferId);
        return;
      }
      const seq = msg.seq;
      const offset = msg.offset;
      const byteLength = msg.byte_length ?? msg.byteLength;
      const data = msg.data;
      const expectedChunkBytes = Math.min(slot.chunkSize, slot.expectedSize - slot.receivedBytes);
      const maxEncodedChars = Math.ceil((slot.chunkSize * 4) / 3) + 4;

      if (
        expectedChunkBytes <= 0 ||
        typeof seq !== 'number' ||
        !Number.isSafeInteger(seq) ||
        seq !== slot.nextSeq ||
        typeof offset !== 'number' ||
        !Number.isSafeInteger(offset) ||
        offset !== slot.receivedBytes ||
        offset !== slot.nextSeq * slot.chunkSize ||
        typeof byteLength !== 'number' ||
        !Number.isSafeInteger(byteLength) ||
        byteLength <= 0 ||
        byteLength !== expectedChunkBytes ||
        typeof data !== 'string' ||
        data.length === 0 ||
        data.length > maxEncodedChars
      ) {
        this.failDownload(transferId, slot.name, 'Download rejected: out-of-order, empty, or out-of-bounds chunk.');
        return;
      }

      const chunkBytes = base64ToBytes(data);
      if (
        !chunkBytes ||
        chunkBytes.byteLength === 0 ||
        chunkBytes.byteLength !== byteLength ||
        slot.receivedBytes + chunkBytes.byteLength > slot.expectedSize ||
        slot.receivedBytes + chunkBytes.byteLength > WORK_FILE_MAX_BYTES
      ) {
        this.failDownload(transferId, slot.name, 'Download rejected: chunk payload failed length or integrity decoding.');
        return;
      }

      slot.chunks.push(chunkBytes);
      slot.receivedBytes += chunkBytes.byteLength;
      slot.nextSeq += 1;
      this.callbacks.onFileTransferUpdate?.({
        transferId,
        state: 'in_progress',
        name: slot.name,
        bytesTransferred: slot.receivedBytes,
        totalBytes: slot.expectedSize,
      });
      return;
    }

    if (type === 'file-download-end' || type === 'file_download_end') {
      if (this.grant.role !== 'controller' || !this.grant.permissions.filesRead) return;
      const transferId =
        typeof msg.transfer_id === 'string'
          ? msg.transfer_id.trim()
          : typeof msg.transferId === 'string'
            ? msg.transferId.trim()
            : '';
      const slot = transferId ? this.downloads.get(transferId) : undefined;
      if (!slot || slot.state !== 'receiving') return;
      if (this.cancelledTransfers.has(transferId)) {
        this.downloads.delete(transferId);
        return;
      }

      const expectedTotalChunks = slot.expectedSize === 0 ? 0 : Math.ceil(slot.expectedSize / slot.chunkSize);
      const totalBytes = msg.total_bytes ?? msg.totalBytes;
      const totalChunks = msg.total_chunks ?? msg.totalChunks;
      const expectedSha = typeof msg.sha256 === 'string' ? msg.sha256.trim().toLowerCase() : '';

      if (
        typeof totalBytes !== 'number' ||
        !Number.isSafeInteger(totalBytes) ||
        totalBytes !== slot.expectedSize ||
        totalBytes !== slot.receivedBytes ||
        typeof totalChunks !== 'number' ||
        !Number.isSafeInteger(totalChunks) ||
        totalChunks !== slot.nextSeq ||
        totalChunks !== expectedTotalChunks ||
        !/^[0-9a-f]{64}$/.test(expectedSha) ||
        (slot.initialSha256 !== null && expectedSha !== slot.initialSha256)
      ) {
        this.failDownload(
          transferId,
          slot.name,
          'Download rejected: terminal file size, chunk count, or SHA-256 digest mismatch.',
          false,
        );
        return;
      }

      // Hold the concurrency slot & memory reservation until async SHA-256 verification finishes.
      slot.state = 'verifying';
      const merged = new Uint8Array(slot.receivedBytes);
      let mergeOffset = 0;
      for (const chunk of slot.chunks) {
        merged.set(chunk, mergeOffset);
        mergeOffset += chunk.byteLength;
      }
      slot.chunks = [];
      const name = slot.name;
      const mime = slot.mime;

      this.callbacks.onFileTransferUpdate?.({
        transferId,
        state: 'verifying',
        name,
        bytesTransferred: merged.byteLength,
        totalBytes: merged.byteLength,
        message: 'Verifying SHA-256 integrity…',
      });

      void (async () => {
        try {
          const actualSha = await sha256Hex(merged);
          if (this.closed || slot.aborted || this.cancelledTransfers.has(transferId)) return;
          if (isGrantExpired(this.grant, this.nowFn())) {
            this.callbacks.onFileTransferUpdate?.({
              transferId,
              state: 'failed',
              name,
              message: 'Authorization expired before download verification finished.',
            });
            return;
          }
          if (actualSha !== expectedSha) {
            this.callbacks.onFileTransferUpdate?.({
              transferId,
              state: 'failed',
              name,
              bytesTransferred: merged.byteLength,
              totalBytes: merged.byteLength,
              message: 'Download rejected: SHA-256 integrity check failed.',
            });
            return;
          }
          this.callbacks.onFileTransferUpdate?.({
            transferId,
            state: 'completed',
            name,
            bytesTransferred: merged.byteLength,
            totalBytes: merged.byteLength,
          });
          this.callbacks.onFileDownloaded?.({
            transferId,
            name,
            mime,
            bytes: merged,
            totalBytes: merged.byteLength,
          });
        } finally {
          if (this.downloads.get(transferId) === slot) {
            this.downloads.delete(transferId);
          }
        }
      })();
      return;
    }

    if (type === 'file-offer' || type === 'file_offer') {
      // M4: Host requires both files_read and clipboard_read for clipboard-driven file offers (`files/browser.rs:577`).
      if (this.grant.role === 'controller' && this.grant.permissions.filesRead && this.grant.permissions.clipboardRead) {
        const offer = normalizeFileOffer(msg);
        if (
          offer &&
          utf8ByteLength(offer.transferId) <= 128 &&
          !hasControlChar(offer.transferId) &&
          offer.totalBytes <= WORK_FILE_MAX_BYTES &&
          !this.cancelledTransfers.has(offer.transferId) &&
          !this.downloads.has(offer.transferId) &&
          !this.pendingOffers.has(offer.transferId)
        ) {
          if (this.pendingOffers.size >= 32) {
            const oldest = this.pendingOffers.keys().next().value;
            if (oldest !== undefined) this.pendingOffers.delete(oldest);
          }
          this.pendingOffers.set(offer.transferId, offer);
          this.callbacks.onFileOffer?.(offer);
        }
      }
      return;
    }

    if (type === 'file-transfer-complete' || type === 'file_transfer_complete') {
      if (this.grant.role !== 'controller' || !this.grant.permissions.filesWrite) return;
      const transferId =
        typeof msg.transfer_id === 'string'
          ? msg.transfer_id.trim()
          : typeof msg.transferId === 'string'
            ? msg.transferId.trim()
            : '';
      // H1: Strictly ignore late, timed-out, cancelled, or unmatched file_transfer_complete frames.
      const pending = transferId && !this.cancelledTransfers.has(transferId)
        ? this.pendingUploads.get(transferId)
        : undefined;
      if (!pending) return;

      clearTimeout(pending.timer);
      pending.cleanupAbort?.();
      this.pendingUploads.delete(transferId);
      const remoteSha = typeof msg.sha256 === 'string' ? msg.sha256.trim().toLowerCase() : '';
      const remoteBytes = msg.total_bytes ?? msg.totalBytes;
      if (
        remoteSha !== pending.expectedSha256 ||
        typeof remoteBytes !== 'number' ||
        !Number.isSafeInteger(remoteBytes) ||
        remoteBytes !== pending.expectedBytes
      ) {
        this.recordCancelledTransfer(transferId);
        const err = new SignallingError(
          'Upload rejected: host verification digest or byte count did not match.',
          'upload-verification-failed',
        );
        this.callbacks.onFileTransferUpdate?.({
          transferId,
          state: 'failed',
          name: pending.name,
          message: err.message,
        });
        pending.reject(err);
        return;
      }
      this.callbacks.onFileTransferUpdate?.({
        transferId,
        state: 'completed',
        name: pending.name,
        bytesTransferred: pending.expectedBytes,
        totalBytes: pending.expectedBytes,
      });
      pending.resolve({
        transferId,
        name: pending.name,
        totalBytes: pending.expectedBytes,
        totalChunks: pending.totalChunks,
        sha256: pending.expectedSha256,
      });
      return;
    }

    if (type === 'file-transfer-error' || type === 'file_transfer_error') {
      if (this.grant.role !== 'controller' || (!this.grant.permissions.filesRead && !this.grant.permissions.filesWrite)) {
        return;
      }
      const update = normalizeFileTransferUpdate(type, msg);
      if (update) {
        const pending = this.pendingUploads.get(update.transferId);
        if (pending) {
          clearTimeout(pending.timer);
          pending.cleanupAbort?.();
          this.pendingUploads.delete(update.transferId);
          this.recordCancelledTransfer(update.transferId);
          pending.reject(new SignallingError(update.message || 'Host rejected file upload.', 'upload-failed'));
        }
        this.callbacks.onFileTransferUpdate?.(update);
      }
      return;
    }

    if (
      type === 'file-transfer-update' ||
      type === 'file_transfer_update' ||
      type === 'file-transfer-status' ||
      type === 'file_transfer_status' ||
      type === 'file-transfer-ack' ||
      type === 'file_transfer_ack'
    ) {
      if (this.grant.role === 'controller' && (this.grant.permissions.filesRead || this.grant.permissions.filesWrite)) {
        const update = normalizeFileTransferUpdate(type, msg);
        // H1: Generic transfer status/update/ack frames can NEVER mark a transfer completed
        // or override a timed-out/cancelled transfer or client-verified download.
        if (
          update &&
          update.state !== 'completed' &&
          !this.cancelledTransfers.has(update.transferId) &&
          !this.downloads.has(update.transferId)
        ) {
          this.callbacks.onFileTransferUpdate?.(update);
        }
      }
    }
  }

  private async startWebRtc(
    authReply: Message,
    preOffer: Message | undefined,
    computeWaitTimeoutMs: (pendingApproval: boolean) => number,
    nowFn: () => number,
  ) {
    const iceServers = Array.isArray(authReply.iceServers) ? (authReply.iceServers as RTCIceServer[]) : [];
    const pc = new RTCPeerConnection({ iceServers });
    this.pc = pc;
    const videoMedia = new MediaStream();
    const audioMedia = new MediaStream();
    this.videoStream = videoMedia;
    this.audioStream = audioMedia;
    this.callbacks.onMedia(videoMedia);

    pc.ontrack = (event) => {
      if (this.closed) {
        try {
          event.track.enabled = false;
          event.track.stop?.();
        } catch {
          // Ignore mock track stop failures.
        }
        return;
      }
      if (event.track.kind === 'audio') {
        const allowed = this.grant.role === 'controller' && this.grant.permissions.playback;
        const matchesWorkAudio =
          event.track.id === WORK_AUDIO_TRACK_ID ||
          (Array.isArray(event.streams) && event.streams.some((s) => s.id === WORK_AUDIO_TRACK_ID));
        if (!allowed || !matchesWorkAudio) {
          try {
            event.track.enabled = false;
            event.track.stop?.();
          } catch {
            // Ignore readonly mock tracks.
          }
          return;
        }
        try {
          event.track.enabled = !this.transportSuspended && this.audioPlaybackEnabled;
        } catch {
          // Ignore readonly mock tracks.
        }
        this.audioTracks.add(event.track);
        audioMedia.addTrack(event.track);
        this.callbacks.onAudioStream?.(audioMedia, event.track);
        return;
      }
      if (event.track.kind === 'video') {
        try {
          event.track.enabled = !this.transportSuspended;
        } catch {
          // Ignore readonly mock tracks.
        }
        this.videoTracks.add(event.track);
        videoMedia.addTrack(event.track);
        this.callbacks.onMedia(videoMedia);
      }
    };

    pc.onicecandidate = (event) => {
      if (event.candidate && this.sig && !this.sig.closed) {
        this.sig.send('ice-candidate', { candidate: event.candidate });
      }
    };

    const handlePeerTransportState = () => {
      if (this.closed) return;
      const connState: string = pc.connectionState ?? '';
      const iceState: string = pc.iceConnectionState ?? '';
      this.callbacks.onStateChange?.(connState || iceState || 'disconnected');
      if (
        connState === 'failed' ||
        connState === 'closed' ||
        iceState === 'failed' ||
        iceState === 'closed'
      ) {
        clearTimeout(this.iceDisconnectTimer);
        this.iceDisconnectTimer = undefined;
        this.terminateFromTransport('Workstation media transport closed.');
        return;
      }
      if (connState === 'disconnected' || iceState === 'disconnected') {
        this.suspendMediaAndInput();
        if (this.iceDisconnectTimer === undefined) {
          this.iceDisconnectTimer = setTimeout(() => {
            this.iceDisconnectTimer = undefined;
            if (this.closed) return;
            const c: string = this.pc?.connectionState ?? '';
            const i: string = this.pc?.iceConnectionState ?? '';
            if (c === 'disconnected' || i === 'disconnected' || c === 'failed' || i === 'failed' || c === 'closed' || i === 'closed') {
              this.terminateFromTransport('Workstation media connection was lost.');
            }
          }, ICE_DISCONNECTED_GRACE_MS);
        }
        return;
      }
      if (
        (connState === 'connected' || iceState === 'connected' || iceState === 'completed') &&
        connState !== 'connecting' &&
        iceState !== 'checking'
      ) {
        clearTimeout(this.iceDisconnectTimer);
        this.iceDisconnectTimer = undefined;
        this.resumeMediaAndInput();
      }
    };

    pc.onconnectionstatechange = handlePeerTransportState;
    pc.oniceconnectionstatechange = handlePeerTransportState;

    pc.ondatachannel = (event) => {
      const channel = event.channel;
      if (channel.label === WORK_CONTROL_LABEL) {
        this.pinControlChannel(channel);
      } else if (channel.label === 'cursor') {
        if (this.cursorChannel && this.cursorChannel !== channel) {
          this.cursorChannel.onmessage = null;
          try {
            this.cursorChannel.close();
          } catch {
            // Ignore close errors.
          }
        }
        this.cursorChannel = channel;
        channel.binaryType = 'arraybuffer';
        channel.onmessage = (msg) => {
          if (this.closed || this.cursorChannel !== channel) return;
          if (msg.data instanceof ArrayBuffer) {
            this.callbacks.onCursor?.(msg.data);
          } else if (ArrayBuffer.isView(msg.data)) {
            const view = msg.data;
            this.callbacks.onCursor?.(view.buffer.slice(view.byteOffset, view.byteOffset + view.byteLength) as ArrayBuffer);
          } else if (typeof Blob !== 'undefined' && msg.data instanceof Blob) {
            void msg.data
              .arrayBuffer()
              .then((buf) => {
                if (!this.closed && this.cursorChannel === channel) this.callbacks.onCursor?.(buf);
              })
              .catch(() => {});
          }
        };
      }
    };

    if (this.grant.role === 'controller' && this.grant.permissions.control) {
      const inputChannel = pc.createDataChannel(INPUT_LABEL, INPUT_OPTIONS);
      this.input = inputChannel;
      inputChannel.onclose = () => {
        if (this.input !== inputChannel || this.closed) return;
        this.controlReady = false;
        this.callbacks.onControlReady?.(false);
        this.terminateFromTransport('Workstation input channel closed.');
      };
      inputChannel.onerror = () => {
        if (this.input !== inputChannel || this.closed) return;
        this.controlReady = false;
        this.callbacks.onControlReady?.(false);
        this.terminateFromTransport('Workstation input channel encountered a transport error.');
      };
    }

    const ensureOpen = () => {
      if (this.pendingTermination) {
        throw this.pendingTermination;
      }
      if (this.closed || this.pc !== pc || !this.sig || this.sig.closed) {
        throw new SignallingError('Workstation session closed.', 'session-closed');
      }
    };
    let offerMsg = preOffer;
    if (!offerMsg) {
      ensureOpen();
      const offerTimeoutMs = computeWaitTimeoutMs(this.grant.approvalPending);
      if (offerTimeoutMs <= 0) {
        const code = isApprovalExpired(this.grant, nowFn()) ? 'approval-expired' : 'expired-grant';
        throw new SignallingError(describeWorkEnding(code).message, code);
      }
      offerMsg = await this.sig!.request(
        'work-attach',
        {
          generation: this.grant.generation,
          display_id: this.grant.activeDisplayId,
          presentation_id: this.grant.activePresentationId,
        },
        ['offer', 'revoked', 'approval-declined', 'workstation-ended', 'workstation-blocked'],
        offerTimeoutMs,
        (m) => !('generation' in m) || this.matchesActiveGeneration(m.generation),
      );
      if (TERMINAL_SIGNAL_TYPES.has(offerMsg.type)) {
        throw terminalSignalError(offerMsg);
      }
      if (this.grant.approvalPending) {
        const patch: Partial<WorkAuthGrant> = { approvalPending: false, approvalExpiresAtMs: null };
        this.grant = { ...this.grant, ...patch };
        this.callbacks.onApproved?.(patch);
      }
    }
    ensureOpen();
    await pc.setRemoteDescription({ type: 'offer', sdp: String(offerMsg.sdp ?? '') });
    ensureOpen();
    const answer = await pc.createAnswer();
    ensureOpen();
    await pc.setLocalDescription(answer);
    ensureOpen();
    this.sig!.send('answer', { sdp: answer.sdp });
  }

  private handleMessage(message: Message) {
    if (this.closed) return;
    if (message.type === 'ice-candidate' && message.candidate && this.pc) {
      void this.pc.addIceCandidate(message.candidate as RTCIceCandidateInit).catch(() => {});
    } else if (message.type === 'audience-updated') {
      if ('generation' in message && !this.matchesActiveGeneration(message.generation)) return;
      const audience = normalizeAudience(message.audience, this.grant.presentations);
      this.grant = { ...this.grant, audience };
      this.callbacks.onAudienceUpdated?.(audience);
    } else if (message.type === 'presentation-changed') {
      if (!this.matchesActiveGeneration(message.generation)) {
        return;
      }
      const nextDisplayId = typeof message.display_id === 'string' ? message.display_id : this.grant.activeDisplayId;
      const nextPresentationId =
        typeof message.presentation_id === 'string' ? message.presentation_id : this.grant.activePresentationId;
      this.grant = {
        ...this.grant,
        activeDisplayId: nextDisplayId,
        activePresentationId: nextPresentationId,
      };
      this.callbacks.onGrantUpdated?.({
        activeDisplayId: nextDisplayId,
        activePresentationId: nextPresentationId,
      });
    } else if (message.type === 'display-changed') {
      // H8: Strictly require matching active numeric generation; allow omitted generation
      // ONLY when matching a live host reply (`browser.rs:571`) for an in-flight display RPC
      // targeting that exact display ID.
      const replyDisplayId = typeof message.display_id === 'string' ? message.display_id.trim() : '';
      const generationValid =
        'generation' in message
          ? this.matchesActiveGeneration(message.generation)
          : replyDisplayId.length > 0 && (this.pendingDisplayIds.get(replyDisplayId) ?? 0) > 0;
      if (!generationValid) {
        return;
      }
      const displays = Array.isArray(message.displays) ? normalizeDisplays(message.displays) : this.grant.displays;
      const activeDisplayId = replyDisplayId || this.grant.activeDisplayId;
      this.grant = {
        ...this.grant,
        displays,
        activeDisplayId,
      };
      this.callbacks.onGrantUpdated?.({
        displays,
        activeDisplayId,
      });
    } else if (message.type === 'indicators-updated') {
      if ('generation' in message && !this.matchesActiveGeneration(message.generation)) return;
      this.callbacks.onIndicatorsUpdated?.({
        microphoneActive: message.microphone_active === true,
        recordingActive: message.recording_active === true,
        sharingDesktop: message.sharing_desktop === true,
      });
    } else if (TERMINAL_SIGNAL_TYPES.has(message.type)) {
      if ('generation' in message && !this.matchesActiveGeneration(message.generation)) return;
      if (this.pendingTerminalCommand !== null) {
        // Let the awaiting terminal command request observe the authoritative confirmation.
        return;
      }
      const error = terminalSignalError(message);
      if (this.connecting) {
        this.pendingTermination = error;
        return;
      }
      this.teardown();
      this.callbacks.onEnded?.(describeWorkEnding(error.code, error.message));
    }
  }

  private writeInput(message: InputMessage) {
    if (this.closed || this.transportSuspended || !this.controlReady) return;
    if (this.grant.role !== 'controller' || !this.grant.permissions.control) return;
    if (this.input?.readyState !== 'open') return;
    this.input.send(JSON.stringify(message));
  }

  send(message: InputMessage | null) {
    if (!message || this.closed || this.transportSuspended || !this.controlReady) return;
    if (this.grant.role !== 'controller' || !this.grant.permissions.control) return;
    if (this.input?.readyState !== 'open') return;
    if (isGrantExpired(this.grant, this.nowFn())) return;
    this.held.track(message);
    this.moves.push(message);
  }

  private releaseHeldInputOnly() {
    this.moves.clear();
    const releases = this.held.releaseAll();
    if (
      !this.closed &&
      releases.length > 0 &&
      this.grant.role === 'controller' &&
      this.grant.permissions.control &&
      this.input?.readyState === 'open'
    ) {
      for (const message of releases) {
        try {
          this.input.send(JSON.stringify(message));
        } catch {
          // Ignore input channel send errors during release/teardown.
        }
      }
    }
  }

  releaseAll() {
    this.releaseHeldInputOnly();
    if (
      !this.closed &&
      this.controlReady &&
      this.grant.role === 'controller' &&
      this.grant.permissions.control &&
      this.control?.readyState === 'open'
    ) {
      try {
        this.control.send(JSON.stringify({ type: 'release-input' }));
      } catch {
        // Ignore control channel send errors during release/teardown.
      }
    }
  }

  async getStats(): Promise<RTCStatsReport | null> {
    if (!this.pc || this.closed) return null;
    try {
      return await this.pc.getStats();
    } catch {
      return null;
    }
  }

  private sendWorkCommand(type: string, fields: Record<string, unknown> = {}) {
    this.assertNotExpired();
    if (this.closed || !this.sig || this.sig.closed) return;
    this.sig.send(type, { generation: this.grant.generation, ...fields });
  }

  private trackPendingDisplay(displayId: string) {
    this.pendingDisplayIds.set(displayId, (this.pendingDisplayIds.get(displayId) ?? 0) + 1);
  }

  private untrackPendingDisplay(displayId: string) {
    const next = (this.pendingDisplayIds.get(displayId) ?? 0) - 1;
    if (next <= 0) {
      this.pendingDisplayIds.delete(displayId);
    } else {
      this.pendingDisplayIds.set(displayId, next);
    }
  }

  private matchesDisplayReply(m: Message, targetDisplayId: string): boolean {
    if (m.type !== 'display-changed') {
      return !('generation' in m) || this.matchesActiveGeneration(m.generation);
    }
    const replyDisplayId = typeof m.display_id === 'string' ? m.display_id.trim() : '';
    if ('generation' in m) {
      if (!this.matchesActiveGeneration(m.generation)) return false;
      return !replyDisplayId || replyDisplayId === targetDisplayId;
    }
    // Generationless host display replies must correlate strictly by exact display_id.
    return replyDisplayId === targetDisplayId;
  }

  async switchDisplay(displayId: string, timeoutMs = DEFAULT_CONTROL_RPC_TIMEOUT_MS): Promise<{ displayId: string; displays: WorkDisplayTarget[] }> {
    this.assertNotExpired();
    if (this.grant.role !== 'controller' || !this.grant.permissions.control) {
      throw new SignallingError('Display switching is not granted for this session.', 'control-denied');
    }
    if (this.closed || !this.sig || this.sig.closed) {
      throw new SignallingError('Workstation signalling connection is closed.', 'connection-lost');
    }
    const targetDisplayId = displayId.trim();
    this.trackPendingDisplay(targetDisplayId);
    let reply: Message;
    try {
      reply = await this.sig.request(
        'work-switch-display',
        { generation: this.grant.generation, display_id: displayId },
        ['display-changed', 'work-error', 'error'],
        timeoutMs,
        (m) => this.matchesDisplayReply(m, targetDisplayId),
      );
    } finally {
      this.untrackPendingDisplay(targetDisplayId);
    }
    if (reply.type === 'work-error' || reply.type === 'error') {
      throw new SignallingError(
        typeof reply.message === 'string' && reply.message.trim()
          ? neutral(reply.message.trim())
          : 'The host refused the display switch.',
        typeof reply.code === 'string' ? reply.code : 'display-refused',
      );
    }
    return {
      displayId: typeof reply.display_id === 'string' ? reply.display_id : displayId,
      displays: Array.isArray(reply.displays) ? normalizeDisplays(reply.displays) : this.grant.displays,
    };
  }

  async configureDisplay(
    config: WorkDisplayConfig,
    timeoutMs = DEFAULT_CONTROL_RPC_TIMEOUT_MS,
  ): Promise<{ displayId: string; displays: WorkDisplayTarget[] }> {
    this.assertNotExpired();
    if (this.grant.role !== 'controller' || !this.grant.permissions.control) {
      throw new SignallingError('Display configuration is not granted for this session.', 'control-denied');
    }
    const validation = validateWorkDisplayConfig(config);
    if (!validation.valid) {
      throw new SignallingError(validation.summary, 'invalid-display-config');
    }
    if (this.closed || !this.sig || this.sig.closed) {
      throw new SignallingError('Workstation signalling connection is closed.', 'connection-lost');
    }
    const targetDisplayId = config.displayId.trim();
    this.trackPendingDisplay(targetDisplayId);
    let reply: Message;
    try {
      reply = await this.sig.request(
        'work-configure-display',
        {
          generation: this.grant.generation,
          display_id: config.displayId,
          width: config.width,
          height: config.height,
          scale_percent: config.scalePercent,
          orientation: config.orientation,
        },
        ['display-changed', 'work-error', 'error'],
        timeoutMs,
        (m) => this.matchesDisplayReply(m, targetDisplayId),
      );
    } finally {
      this.untrackPendingDisplay(targetDisplayId);
    }
    if (reply.type === 'work-error' || reply.type === 'error') {
      throw new SignallingError(
        typeof reply.message === 'string' && reply.message.trim()
          ? neutral(reply.message.trim())
          : 'The host refused the display configuration.',
        typeof reply.code === 'string' ? reply.code : 'display-refused',
      );
    }
    return {
      displayId: typeof reply.display_id === 'string' ? reply.display_id : config.displayId,
      displays: Array.isArray(reply.displays) ? normalizeDisplays(reply.displays) : this.grant.displays,
    };
  }

  async switchPresentation(
    presentationId: string,
    options?: { disconnectViewers?: boolean; reauthorizeViewers?: string[]; timeoutMs?: number },
  ): Promise<string> {
    this.assertNotExpired();
    if (this.grant.role !== 'controller' || !this.grant.permissions.control) {
      throw new SignallingError('Presentation switching is not granted for this session.', 'control-denied');
    }
    if (this.closed || !this.sig || this.sig.closed) {
      throw new SignallingError('Workstation signalling connection is closed.', 'connection-lost');
    }
    const fields: Record<string, unknown> = {
      generation: this.grant.generation,
      presentation_id: presentationId,
    };
    if (options?.disconnectViewers) {
      fields.disconnect_viewers = true;
    } else if (Array.isArray(options?.reauthorizeViewers)) {
      fields.reauthorize_viewers = options.reauthorizeViewers;
    }
    const reply = await this.sig.request(
      'work-switch-presentation',
      fields,
      ['presentation-changed', 'work-error', 'error'],
      options?.timeoutMs ?? DEFAULT_CONTROL_RPC_TIMEOUT_MS,
      (m) =>
        m.type === 'presentation-changed'
          ? this.matchesActiveGeneration(m.generation)
          : !('generation' in m) || this.matchesActiveGeneration(m.generation),
    );
    if (reply.type === 'work-error' || reply.type === 'error') {
      throw new SignallingError(
        typeof reply.message === 'string' && reply.message.trim()
          ? neutral(reply.message.trim())
          : 'The host refused the presentation switch.',
        typeof reply.code === 'string' ? reply.code : 'presentation-refused',
      );
    }
    return typeof reply.presentation_id === 'string' ? reply.presentation_id : presentationId;
  }

  async requestHandoff(timeoutMs = DEFAULT_TERMINAL_ACK_TIMEOUT_MS): Promise<WorkTerminalCommandResult> {
    if (this.closed) return { confirmed: false, message: 'Workstation session is already closed.' };
    const isController = this.grant.role === 'controller';
    if (isController) {
      this.suspendMediaAndInput();
    }
    if (!this.sig || this.sig.closed) {
      if (isController) this.teardown();
      return { confirmed: false };
    }
    if (isController) {
      this.pendingTerminalCommand = 'handoff';
    }
    try {
      const reply = await this.sig.request(
        'work-handoff',
        { generation: this.grant.generation },
        ['handoff-complete', 'work-error', 'error'],
        timeoutMs,
        (m) => !('generation' in m) || this.matchesActiveGeneration(m.generation),
      );
      if (reply.type === 'work-error' || reply.type === 'error') {
        const message = typeof reply.message === 'string' ? neutral(reply.message.trim()) : 'Handoff was refused.';
        if (isController) this.teardown();
        return { confirmed: false, rejected: true, message };
      }
      if (isController) this.teardown();
      return { confirmed: true };
    } catch {
      if (isController) this.teardown();
      return { confirmed: false };
    } finally {
      if (isController) {
        this.pendingTerminalCommand = null;
      }
    }
  }

  removeViewer(visitId: string) {
    this.sendWorkCommand('work-remove-viewer', { visit_id: visitId });
  }

  revokeViewer(visitId: string) {
    this.sendWorkCommand('work-revoke-viewer', { visit_id: visitId });
  }

  setPlaybackEnabled(enabled: boolean) {
    this.audioPlaybackEnabled = enabled;
    const effective = !this.transportSuspended && enabled && this.grant.role === 'controller' && this.grant.permissions.playback;
    for (const track of this.audioTracks) {
      try {
        track.enabled = effective;
      } catch {
        // Ignore stopped or readonly tracks.
      }
    }
  }

  sendClipboardText(text: string, options?: { signal?: AbortSignal; timeoutMs?: number }): Promise<boolean> {
    if (this.grant.role !== 'controller' || !this.grant.permissions.clipboardWrite) {
      return Promise.reject(
        new SignallingError('Clipboard writes are not granted for this workstation session.', 'clipboard-write-denied'),
      );
    }
    return this.enqueueControlRpc<boolean>('clipboard_write', { type: 'clipboard_write', text }, options);
  }

  requestClipboardText(options?: { signal?: AbortSignal; timeoutMs?: number }): Promise<string> {
    if (this.grant.role !== 'controller' || !this.grant.permissions.clipboardRead) {
      return Promise.reject(
        new SignallingError('Clipboard reads are not granted for this workstation session.', 'clipboard-read-denied'),
      );
    }
    return this.enqueueControlRpc<string>('clipboard_read', { type: 'clipboard_read' }, options);
  }

  sendClipboardImage(
    mime: string,
    data: Uint8Array | string,
    options?: { signal?: AbortSignal; timeoutMs?: number },
  ): Promise<boolean> {
    if (
      this.grant.role !== 'controller' ||
      !this.grant.permissions.clipboardWrite ||
      this.grant.permissions.clipboardImage !== true
    ) {
      return Promise.reject(
        new SignallingError('Clipboard image writes are not granted for this workstation session.', 'clipboard-write-denied'),
      );
    }
    const normalizedMime = mime.trim().toLowerCase();
    if (normalizedMime !== 'image/png') {
      return Promise.reject(
        new SignallingError(
          'Workstation clipboard images must be transcoded to PNG before sending.',
          'unsupported-image-mime',
        ),
      );
    }
    const bytes = typeof data === 'string' ? base64ToBytes(data) : data;
    if (!bytes || bytes.byteLength === 0) {
      return Promise.reject(new SignallingError('Clipboard image is empty or invalid.', 'invalid-clipboard-image'));
    }
    const pngCheck = validatePngBytes(bytes);
    if (!pngCheck.ok) {
      return Promise.reject(
        new SignallingError(
          pngCheck.reason,
          bytes.byteLength > WORK_CLIPBOARD_IMAGE_MAX_BYTES ? 'image-too-large' : 'invalid-clipboard-image',
        ),
      );
    }
    const encoded = typeof data === 'string' ? data : bytesToBase64(bytes);
    return this.enqueueControlRpc<boolean>(
      'clipboard_write_image',
      {
        type: 'clipboard_write_image',
        mime: 'image/png',
        byte_length: bytes.byteLength,
        data: encoded,
      },
      options,
    );
  }

  requestClipboardImage(options?: { signal?: AbortSignal; timeoutMs?: number }): Promise<WorkClipboardImage> {
    if (
      this.grant.role !== 'controller' ||
      !this.grant.permissions.clipboardRead ||
      this.grant.permissions.clipboardImage !== true
    ) {
      return Promise.reject(
        new SignallingError('Clipboard image reads are not granted for this workstation session.', 'clipboard-read-denied'),
      );
    }
    return this.enqueueControlRpc<WorkClipboardImage>(
      'clipboard_read_image',
      { type: 'clipboard_read_image' },
      options,
    );
  }

  listSharedFolders(options?: { signal?: AbortSignal; timeoutMs?: number }): Promise<WorkSharedFoldersResult> {
    if (this.grant.role !== 'controller' || (!this.grant.permissions.filesRead && !this.grant.permissions.filesWrite)) {
      return Promise.reject(
        new SignallingError('Shared folders are not granted for this workstation session.', 'files-denied'),
      );
    }
    return this.enqueueControlRpc<WorkSharedFoldersResult>(
      'files_list_shares',
      { type: 'files_list_shares', generation: this.grant.generation },
      options,
    );
  }

  browseSharedFolder(
    shareId: number,
    relativePath = '',
    cursor?: string,
    options?: { signal?: AbortSignal; timeoutMs?: number; policyRevision?: number },
  ): Promise<WorkFolderListing> {
    if (this.grant.role !== 'controller' || !this.grant.permissions.filesRead) {
      return Promise.reject(
        new SignallingError('Folder browsing is not granted for this workstation session.', 'files-read-denied'),
      );
    }
    if (!Number.isSafeInteger(shareId) || shareId <= 0 || !isSafeWorkRelativePath(relativePath)) {
      return Promise.reject(new SignallingError('Invalid shared folder path.', 'invalid-file-path'));
    }
    if (cursor !== undefined && (!cursor || utf8ByteLength(cursor) > 128 || hasControlChar(cursor))) {
      return Promise.reject(new SignallingError('Invalid folder listing continuation cursor.', 'invalid-cursor'));
    }
    return this.enqueueControlRpc<WorkFolderListing>(
      'files_list',
      {
        type: 'files_list',
        generation: this.grant.generation,
        share_id: shareId,
        path: relativePath,
        ...(cursor ? { cursor } : {}),
      },
      {
        ...options,
        expectedPolicyRevision: options?.policyRevision ?? this.policyRevision,
      },
    );
  }

  requestFileDownload(shareId: number, relativePath: string, name?: string): string {
    if (this.grant.role !== 'controller' || !this.grant.permissions.filesRead) {
      throw new SignallingError('File downloads are not granted for this workstation session.', 'files-read-denied');
    }
    if (!Number.isSafeInteger(shareId) || shareId <= 0 || !relativePath || !isSafeWorkRelativePath(relativePath)) {
      throw new SignallingError('Invalid shared folder file path.', 'invalid-file-path');
    }
    const channel = this.ensureControlReady();
    if (this.downloads.size >= MAX_CONCURRENT_DOWNLOADS) {
      throw new SignallingError(
        `At most ${MAX_CONCURRENT_DOWNLOADS} concurrent downloads can run at once. Wait for one to finish.`,
        'download-limit-reached',
      );
    }
    const transferId = `wd-${this.grant.generation}-${++this.nextTransferSeq}`;
    const displayName = neutral((name?.trim() || relativePath.split('/').pop() || 'download').trim());
    const slot: DownloadSlot = {
      state: 'requested',
      source: 'request',
      shareId,
      path: relativePath,
      name: displayName,
      mime: 'application/octet-stream',
      expectedSize: 0,
      chunkSize: WORK_FILE_CHUNK_BYTES,
      initialSha256: null,
      nextSeq: 0,
      receivedBytes: 0,
      reservedBytes: 0,
      chunks: [],
      aborted: false,
    };
    slot.startTimer = setTimeout(() => {
      const current = this.downloads.get(transferId);
      if (current && current.state === 'requested') {
        this.failDownload(transferId, current.name, 'Download timed out waiting for the host to start.');
      }
    }, DEFAULT_DOWNLOAD_START_TIMEOUT_MS);
    this.downloads.set(transferId, slot);

    try {
      channel.send(
        JSON.stringify({
          type: 'file_download_request',
          generation: this.grant.generation,
          transfer_id: transferId,
          share_id: shareId,
          path: relativePath,
          ...(name ? { name } : {}),
        }),
      );
    } catch (error) {
      if (slot.startTimer !== undefined) clearTimeout(slot.startTimer);
      this.downloads.delete(transferId);
      throw error;
    }
    return transferId;
  }

  acceptFileOffer(transferId: string) {
    const id = transferId.trim();
    if (!id) return;
    if (
      this.grant.role !== 'controller' ||
      !this.grant.permissions.filesRead ||
      !this.grant.permissions.clipboardRead
    ) {
      throw new SignallingError(
        'Clipboard file downloads require both file download and clipboard read permissions.',
        'files-read-denied',
      );
    }
    const channel = this.ensureControlReady();
    const offer = this.pendingOffers.get(id);
    if (!offer) {
      throw new SignallingError('That host file offer is no longer available.', 'unknown-file-offer');
    }
    if (this.downloads.has(id) || this.cancelledTransfers.has(id)) {
      throw new SignallingError('That file transfer is already active or cancelled.', 'duplicate-transfer');
    }
    if (this.downloads.size >= MAX_CONCURRENT_DOWNLOADS) {
      throw new SignallingError(
        `At most ${MAX_CONCURRENT_DOWNLOADS} concurrent downloads can run at once. Wait for one to finish.`,
        'download-limit-reached',
      );
    }
    const expectedSize = offer.files.length === 1 && offer.files[0] ? offer.files[0].size : offer.totalBytes;
    if (!Number.isSafeInteger(expectedSize) || expectedSize < 0 || expectedSize > WORK_FILE_MAX_BYTES) {
      this.pendingOffers.delete(id);
      throw new SignallingError('Offered file exceeds the workstation transfer size limit.', 'file-too-large');
    }
    if (this.totalReservedDownloadBytes() + expectedSize > MAX_TOTAL_DOWNLOAD_BYTES) {
      throw new SignallingError('Concurrent download memory limit exceeded. Wait for active downloads to finish.', 'download-limit-reached');
    }

    // M4: Register the local download reservation matching the host offer BEFORE sending
    // `file_offer_accept` (`files/browser.rs:573-586`) so the host's `file_download_start`
    // is accepted and validated against the consented file metadata.
    this.pendingOffers.delete(id);
    const expectedName = offer.files[0]?.name ?? 'download';
    const expectedMime = offer.files[0]?.mime ?? 'application/octet-stream';
    const slot: DownloadSlot = {
      state: 'requested',
      source: 'offer',
      shareId: 0,
      path: '',
      name: expectedName,
      mime: expectedMime,
      expectedOfferName: offer.files.length === 1 ? expectedName : undefined,
      expectedOfferSize: expectedSize,
      expectedSize,
      chunkSize: WORK_FILE_CHUNK_BYTES,
      initialSha256: null,
      nextSeq: 0,
      receivedBytes: 0,
      reservedBytes: expectedSize,
      chunks: [],
      aborted: false,
    };
    slot.startTimer = setTimeout(() => {
      const current = this.downloads.get(id);
      if (current && current.state === 'requested') {
        this.failDownload(id, current.name, 'Download timed out waiting for the host to start.');
      }
    }, DEFAULT_DOWNLOAD_START_TIMEOUT_MS);
    this.downloads.set(id, slot);

    try {
      channel.send(
        JSON.stringify({
          type: 'file_offer_accept',
          generation: this.grant.generation,
          transfer_id: id,
        }),
      );
    } catch (error) {
      if (slot.startTimer !== undefined) clearTimeout(slot.startTimer);
      this.downloads.delete(id);
      throw error;
    }
  }

  declineFileOffer(transferId: string) {
    const id = transferId.trim();
    if (!id) return;
    this.pendingOffers.delete(id);
    if (this.isControlReady()) {
      this.control!.send(
        JSON.stringify({
          type: 'file_offer_decline',
          generation: this.grant.generation,
          transfer_id: id,
        }),
      );
    }
  }

  cancelFileTransfer(transferId: string) {
    const id = transferId.trim();
    if (!id) return;
    this.recordCancelledTransfer(id);
    this.pendingOffers.delete(id);
    const slot = this.downloads.get(id);
    const isDownload = Boolean(slot);
    if (slot) {
      if (slot.startTimer !== undefined) {
        clearTimeout(slot.startTimer);
        slot.startTimer = undefined;
      }
      slot.chunks = [];
      if (slot.state === 'verifying') {
        slot.aborted = true;
      } else {
        this.downloads.delete(id);
      }
    }
    const pendingUpload = this.pendingUploads.get(id);
    if (pendingUpload) {
      clearTimeout(pendingUpload.timer);
      pendingUpload.cleanupAbort?.();
      this.pendingUploads.delete(id);
      pendingUpload.reject(new SignallingError('File transfer was cancelled.', 'transfer-cancelled'));
    }
    this.wakeDrainWaiters();
    if (this.control?.readyState === 'open' && !this.closed) {
      try {
        this.control.send(
          JSON.stringify({
            type: isDownload ? 'file_download_cancel' : 'file_transfer_cancel',
            generation: this.grant.generation,
            transfer_id: id,
          }),
        );
      } catch {
        // Ignore cancel send error on closing channel.
      }
    }
  }

  /**
   * Sends a file over the ordered `work-control` datachannel as framed, chunked messages:
   * `file_transfer_start`, 0..N `file_transfer_chunk` frames, `file_transfer_end`,
   * and waits for authoritative host `file_transfer_complete` matching SHA-256 and byte count.
   */
  async sendFile(
    file: WorkFileSendInput,
    onProgress?: (update: WorkFileTransferUpdate) => void,
    chunkBytes = WORK_FILE_CHUNK_BYTES,
    options?: WorkFileSendOptions,
  ): Promise<WorkFileSendResult> {
    if (this.grant.role !== 'controller' || !this.grant.permissions.filesWrite) {
      throw new SignallingError('File uploads are not granted for this workstation session.', 'files-write-denied');
    }
    const hasShareId =
      options?.shareId !== undefined && Number.isSafeInteger(options.shareId) && options.shareId > 0;
    if (!hasShareId && !this.grant.permissions.clipboardWrite) {
      throw new SignallingError(
        'No writable shared folder is selected, and clipboard file uploads require Write clipboard permission.',
        'clipboard-write-denied',
      );
    }
    if (!hasShareId && options?.path && options.path.trim().length > 0) {
      throw new SignallingError('Clipboard file uploads cannot target a folder path.', 'invalid-file-path');
    }
    if (hasShareId && options?.path !== undefined && options.path !== '' && !isSafeWorkRelativePath(options.path)) {
      throw new SignallingError('Shared folder upload path is invalid.', 'invalid-file-path');
    }
    const channel = this.ensureControlReady();
    if (!Number.isFinite(file.size) || file.size < 0 || file.size > WORK_FILE_MAX_BYTES) {
      throw new SignallingError('Selected file exceeds the workstation transfer size limit.', 'file-too-large');
    }
    const effectiveChunkBytes = Math.max(1024, Math.min(Math.trunc(chunkBytes), WORK_FILE_CHUNK_BYTES));
    const name = file.name.trim() || 'file';
    const transferId = options?.transferId?.trim() || `wf-${this.grant.generation}-${++this.nextTransferSeq}`;
    const isCancelled = () => this.cancelledTransfers.has(transferId) || Boolean(options?.signal?.aborted);
    const checkUploadError = () => {
      const hostErr = this.uploadErrors.get(transferId);
      if (hostErr !== undefined) {
        this.uploadErrors.delete(transferId);
        throw new SignallingError(hostErr, 'work-error');
      }
    };

    if (isCancelled()) {
      throw new SignallingError('File transfer was cancelled.', 'transfer-cancelled');
    }

    const buffer = await file.arrayBuffer();
    const bytes = new Uint8Array(buffer);
    if (bytes.byteLength > WORK_FILE_MAX_BYTES) {
      throw new SignallingError('Selected file exceeds the workstation transfer size limit.', 'file-too-large');
    }
    if (isCancelled()) {
      throw new SignallingError('File transfer was cancelled.', 'transfer-cancelled');
    }
    this.assertNotExpired();
    if (this.closed || this.transportSuspended || this.control !== channel || channel.readyState !== 'open' || !this.controlReady) {
      throw new SignallingError('Workstation control channel closed before transfer started.', 'control-channel-closed');
    }

    const totalChunks = bytes.byteLength === 0 ? 0 : Math.ceil(bytes.byteLength / effectiveChunkBytes);
    const startFrame: Record<string, unknown> = {
      type: 'file_transfer_start',
      transfer_id: transferId,
      generation: this.grant.generation,
      name,
      size: bytes.byteLength,
      mime: file.type?.trim() || 'application/octet-stream',
      chunk_size: effectiveChunkBytes,
      total_chunks: totalChunks,
    };
    if (hasShareId) {
      startFrame.share_id = options!.shareId;
      if (options?.path && isSafeWorkRelativePath(options.path)) {
        startFrame.path = options.path;
      }
    }
    channel.send(JSON.stringify(startFrame));

    for (let seq = 0; seq < totalChunks; seq += 1) {
      checkUploadError();
      if (isCancelled()) {
        this.cancelFileTransfer(transferId);
        throw new SignallingError('File transfer was cancelled.', 'transfer-cancelled');
      }
      this.assertNotExpired();
      if (this.closed || this.transportSuspended || channel.readyState !== 'open') {
        throw new SignallingError('Workstation control channel closed during file transfer.', 'control-channel-closed');
      }
      while ((channel.bufferedAmount ?? 0) > WORK_FILE_HIGH_WATER_BYTES) {
        await this.waitForControlDrain(channel, options?.signal);
        checkUploadError();
        if (isCancelled()) {
          this.cancelFileTransfer(transferId);
          throw new SignallingError('File transfer was cancelled.', 'transfer-cancelled');
        }
        this.assertNotExpired();
        if (this.closed || this.transportSuspended || channel.readyState !== 'open') {
          throw new SignallingError('Workstation control channel closed during file transfer.', 'control-channel-closed');
        }
      }
      const offset = seq * effectiveChunkBytes;
      const slice = bytes.subarray(offset, Math.min(bytes.byteLength, offset + effectiveChunkBytes));
      channel.send(
        JSON.stringify({
          type: 'file_transfer_chunk',
          transfer_id: transferId,
          seq,
          total_chunks: totalChunks,
          offset,
          byte_length: slice.byteLength,
          data: bytesToBase64(slice),
        }),
      );
      onProgress?.({
        transferId,
        state: 'in_progress',
        name: neutral(name),
        bytesTransferred: offset + slice.byteLength,
        totalBytes: bytes.byteLength,
      });
    }

    const sha256 = await sha256Hex(bytes);
    checkUploadError();
    if (isCancelled()) {
      this.cancelFileTransfer(transferId);
      throw new SignallingError('File transfer was cancelled.', 'transfer-cancelled');
    }
    this.assertNotExpired();
    if (this.closed || this.transportSuspended || channel.readyState !== 'open') {
      throw new SignallingError('Workstation control channel closed before transfer completed.', 'control-channel-closed');
    }

    onProgress?.({
      transferId,
      state: 'verifying',
      name: neutral(name),
      bytesTransferred: bytes.byteLength,
      totalBytes: bytes.byteLength,
      message: 'Waiting for host verification…',
    });

    const completionPromise = new Promise<WorkFileSendResult>((resolve, reject) => {
      const ackTimeoutMs = options?.ackTimeoutMs ?? DEFAULT_UPLOAD_ACK_TIMEOUT_MS;
      const timer = setTimeout(() => {
        const entry = this.pendingUploads.get(transferId);
        if (!entry) return;
        this.pendingUploads.delete(transferId);
        entry.cleanupAbort?.();
        // H1: Mark timed-out upload terminal so any late file_transfer_complete is strictly ignored.
        this.recordCancelledTransfer(transferId);
        const msg = 'Host did not confirm file upload verification in time.';
        this.callbacks.onFileTransferUpdate?.({
          transferId,
          state: 'failed',
          name: neutral(entry.name),
          message: msg,
        });
        reject(new SignallingError(msg, 'upload-timeout'));
      }, ackTimeoutMs);

      let cleanupAbort: (() => void) | undefined;
      if (options?.signal) {
        const onAbort = () => {
          this.cancelFileTransfer(transferId);
        };
        options.signal.addEventListener('abort', onAbort, { once: true });
        cleanupAbort = () => options.signal?.removeEventListener('abort', onAbort);
      }

      this.pendingUploads.set(transferId, {
        name,
        expectedSha256: sha256,
        expectedBytes: bytes.byteLength,
        totalChunks,
        resolve,
        reject,
        timer,
        cleanupAbort,
      });
    });

    try {
      channel.send(
        JSON.stringify({
          type: 'file_transfer_end',
          transfer_id: transferId,
          total_chunks: totalChunks,
          total_bytes: bytes.byteLength,
          sha256,
        }),
      );
    } catch (error) {
      const entry = this.pendingUploads.get(transferId);
      if (entry) {
        clearTimeout(entry.timer);
        entry.cleanupAbort?.();
        this.pendingUploads.delete(transferId);
      }
      throw error;
    }

    return completionPromise;
  }

  private waitForControlDrain(channel: RTCDataChannel, signal?: AbortSignal): Promise<void> {
    if (signal?.aborted || this.closed || channel.readyState !== 'open') {
      return Promise.resolve();
    }
    return new Promise((resolve) => {
      let settled = false;
      const done = () => {
        if (settled) return;
        settled = true;
        clearTimeout(timer);
        this.drainWaiters.delete(done);
        signal?.removeEventListener('abort', done);
        if ('removeEventListener' in channel && typeof channel.removeEventListener === 'function') {
          channel.removeEventListener('bufferedamountlow', done);
          channel.removeEventListener('close', done);
        }
        resolve();
      };
      this.drainWaiters.add(done);
      const timer = setTimeout(done, 50);
      signal?.addEventListener('abort', done, { once: true });
      if ('addEventListener' in channel && typeof channel.addEventListener === 'function') {
        try {
          channel.bufferedAmountLowThreshold = WORK_FILE_HIGH_WATER_BYTES / 2;
        } catch {
          // Ignore readonly mock implementations.
        }
        channel.addEventListener('bufferedamountlow', done, { once: true });
        channel.addEventListener('close', done, { once: true });
      }
    });
  }

  setMicrophoneEnabled(enabled: boolean) {
    if (!this.grant.permissions.microphone) return;
    this.sendWorkCommand('work-microphone', { enabled });
  }

  /** Disconnect this browser attachment while leaving workstation apps running on the PC. */
  disconnect() {
    if (this.closed) return;
    this.releaseAll();
    try {
      if (this.sig && !this.sig.closed) {
        this.sig.send('work-disconnect', { generation: this.grant.generation });
      }
    } catch {
      // Socket already closing.
    }
    this.teardown();
  }

  /** Request a workstation-only restart (never reboots the PC). */
  async restartWorkstation(timeoutMs = DEFAULT_TERMINAL_ACK_TIMEOUT_MS): Promise<WorkTerminalCommandResult> {
    if (this.closed) return { confirmed: false };
    this.suspendMediaAndInput();
    if (!this.sig || this.sig.closed) {
      this.teardown();
      return { confirmed: false };
    }
    this.pendingTerminalCommand = 'restart';
    try {
      const reply = await this.sig.request(
        'work-restart-session',
        { generation: this.grant.generation },
        ['workstation-restarting', 'work-error', 'error'],
        timeoutMs,
        (m) => !('generation' in m) || this.matchesActiveGeneration(m.generation),
      );
      this.teardown();
      if (reply.type === 'work-error' || reply.type === 'error') {
        return {
          confirmed: false,
          rejected: true,
          message: typeof reply.message === 'string' ? neutral(reply.message.trim()) : undefined,
        };
      }
      return { confirmed: true };
    } catch {
      this.teardown();
      return { confirmed: false };
    } finally {
      this.pendingTerminalCommand = null;
    }
  }

  /** Confirmed sign-out of the workstation session. */
  async endWorkstation(timeoutMs = DEFAULT_TERMINAL_ACK_TIMEOUT_MS): Promise<WorkTerminalCommandResult> {
    if (this.closed) return { confirmed: false };
    this.suspendMediaAndInput();
    if (!this.sig || this.sig.closed) {
      this.teardown();
      return { confirmed: false };
    }
    this.pendingTerminalCommand = 'end';
    try {
      const reply = await this.sig.request(
        'work-end-session',
        { generation: this.grant.generation },
        ['workstation-ended', 'work-error', 'error'],
        timeoutMs,
        (m) => !('generation' in m) || this.matchesActiveGeneration(m.generation),
      );
      this.teardown();
      if (reply.type === 'work-error' || reply.type === 'error') {
        return {
          confirmed: false,
          rejected: true,
          message: typeof reply.message === 'string' ? neutral(reply.message.trim()) : undefined,
        };
      }
      return { confirmed: true };
    } catch {
      this.teardown();
      return { confirmed: false };
    } finally {
      this.pendingTerminalCommand = null;
    }
  }

  teardown() {
    if (this.closed) return;
    this.releaseAll();
    this.moves.clear();
    this.closed = true;
    this.controlReady = false;
    this.transportSuspended = true;
    clearTimeout(this.iceDisconnectTimer);
    this.iceDisconnectTimer = undefined;
    clearTimeout(this.fragmentPruneTimer);
    this.fragmentPruneTimer = undefined;
    this.rejectAllPendingControlOps(new SignallingError('Workstation session closed.', 'session-closed'));
    if (this.input) {
      this.input.onclose = null;
      this.input.onerror = null;
      try {
        this.input.close();
      } catch {
        // Ignore close errors.
      }
    }
    if (this.control) {
      this.control.onmessage = null;
      this.control.onclose = null;
      this.control.onerror = null;
      try {
        this.control.close();
      } catch {
        // Ignore close errors.
      }
    }
    if (this.cursorChannel) {
      this.cursorChannel.onmessage = null;
      try {
        this.cursorChannel.close();
      } catch {
        // Ignore close errors.
      }
    }
    this.cursorChannel = null;
    for (const track of this.videoTracks) {
      try {
        track.enabled = false;
        track.stop?.();
      } catch {
        // Ignore mock track stop failures.
      }
    }
    this.videoTracks.clear();
    for (const track of this.audioTracks) {
      try {
        track.enabled = false;
        track.stop?.();
      } catch {
        // Ignore mock track stop failures.
      }
    }
    this.audioTracks.clear();
    this.videoStream = null;
    this.audioStream = null;
    this.incomingFragments.clear();
    this.incomingFragmentBytes = 0;
    this.pendingOffers.clear();
    this.cancelledTransfers.clear();
    this.uploadErrors.clear();
    this.pc?.close();
    this.sig?.close();
    this.input = null;
    this.control = null;
    this.pc = null;
    this.sig = null;
  }
}
