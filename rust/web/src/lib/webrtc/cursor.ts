// Zero-latency browser local cursor over the WebRTC `control` DataChannel.
// Decodes binary `0x5541` (CursorShape) and `0x5542` (CursorPosition) frames from
// `rubylight_protocol::cursor_shape`, maintains the 32-entry LRU cache with hide debounce,
// encodes RGBA cursors as PNG data URLs for CSS `cursor: url(...)`, and maps host normalized
// positions into letterboxed/cropped video coordinates for view-only guest overlays.

export const CURSOR_SHAPE_MESSAGE_TYPE = 0x5541;
export const CURSOR_POSITION_MESSAGE_TYPE = 0x5542;
export const CURSOR_CACHE_ENTRIES = 32;
export const CURSOR_MAX_EDGE = 96;
export const CURSOR_HIDE_DELAY_MS = 150;

const FORMAT_RGBA = 1;
const MIN_SCALE = 100;
const MAX_SCALE = 400;

export interface CursorImageData {
  width: number;
  height: number;
  hotspotX: number;
  hotspotY: number;
  /** Host display DPI scale in percent (100..=400). */
  scale: number;
  /** Tightly packed RGBA8888 straight-alpha pixels. */
  rgba: Uint8Array;
}

export type CursorShapeMessage =
  | { type: 'hide' }
  | { type: 'default' }
  | { type: 'show'; id: number }
  | { type: 'image'; id: number; image: CursorImageData };

export interface CursorPositionMessage {
  visible: boolean;
  /** Hotspot X normalized to 0..=65535 across the streamed picture. */
  xNorm: number;
  /** Hotspot Y normalized to 0..=65535 across the streamed picture. */
  yNorm: number;
  seq: number;
}

export type CursorMessage =
  | { kind: 'shape'; shape: CursorShapeMessage }
  | { kind: 'position'; position: CursorPositionMessage };

export interface EncodedCursor {
  /** Full-resolution PNG data URL for crisp HiDPI overlay rendering. */
  overlayUrl: string;
  /** Logical CSS width in px (host pixels divided by host DPI scale). */
  width: number;
  /** Logical CSS height in px. */
  height: number;
  /** Logical CSS hotspot X in px. */
  hotspotX: number;
  /** Logical CSS hotspot Y in px. */
  hotspotY: number;
  /** Ready-to-use CSS `cursor` value (`url(...) hx hy, auto`). */
  css: string;
}

export interface OverlayCursor {
  url: string;
  width: number;
  height: number;
  hotspotX: number;
  hotspotY: number;
  xNorm: number;
  yNorm: number;
  visible: boolean;
}

export type CursorEncoder = (image: CursorImageData) => EncodedCursor | null;

/** Decodes a binary `control` DataChannel frame (`[u16 LE msgType, ...payload]`). */
export function decodeCursorFrame(data: ArrayBuffer | Uint8Array): CursorMessage | null {
  const bytes = data instanceof Uint8Array ? data : new Uint8Array(data);
  if (bytes.byteLength < 2) return null;
  const msgType = bytes[0]! | (bytes[1]! << 8);
  if (msgType === CURSOR_POSITION_MESSAGE_TYPE) {
    if (bytes.byteLength < 14 || bytes[2] === 0) return null;
    return {
      kind: 'position',
      position: {
        visible: (bytes[3]! & 1) !== 0,
        xNorm: bytes[4]! | (bytes[5]! << 8),
        yNorm: bytes[6]! | (bytes[7]! << 8),
        seq: (bytes[10]! | (bytes[11]! << 8) | (bytes[12]! << 16) | (bytes[13]! << 24)) >>> 0,
      },
    };
  }
  if (msgType === CURSOR_SHAPE_MESSAGE_TYPE) {
    const shape = decodeCursorShape(bytes.subarray(2));
    return shape ? { kind: 'shape', shape } : null;
  }
  return null;
}

/** Decodes a `rubylight_protocol::cursor_shape::CursorShape` (`0x5541`) payload. */
export function decodeCursorShape(payload: Uint8Array): CursorShapeMessage | null {
  if (payload.byteLength < 8 || payload[0] === 0) return null;
  const kind = payload[1]!;
  const id = (payload[4]! | (payload[5]! << 8) | (payload[6]! << 16) | (payload[7]! << 24)) >>> 0;
  if (kind === 0) return id === 0 ? { type: 'hide' } : null;
  if (kind === 1) return id === 0 ? { type: 'default' } : null;
  if (kind === 2) return id !== 0 ? { type: 'show', id } : null;
  if (kind !== 3 || id === 0 || payload.byteLength < 20 || payload[16] !== FORMAT_RGBA) return null;
  const width = payload[8]! | (payload[9]! << 8);
  const height = payload[10]! | (payload[11]! << 8);
  const hotspotX = payload[12]! | (payload[13]! << 8);
  const hotspotY = payload[14]! | (payload[15]! << 8);
  const scale = payload[18]! | (payload[19]! << 8);
  if (
    width < 1 ||
    width > CURSOR_MAX_EDGE ||
    height < 1 ||
    height > CURSOR_MAX_EDGE ||
    hotspotX >= width ||
    hotspotY >= height ||
    scale < MIN_SCALE ||
    scale > MAX_SCALE
  ) {
    return null;
  }
  const pixelBytes = width * height * 4;
  if (payload.byteLength !== 20 + pixelBytes) return null;
  return {
    type: 'image',
    id,
    image: {
      width,
      height,
      hotspotX,
      hotspotY,
      scale,
      rgba: payload.subarray(20),
    },
  };
}

/** Decodes a `rubylight_protocol::cursor_shape::CursorPosition` (`0x5542`) payload. */
export function decodeCursorPosition(payload: Uint8Array): CursorPositionMessage | null {
  if (payload.byteLength < 12 || payload[0] === 0) return null;
  return {
    visible: (payload[1]! & 1) !== 0,
    xNorm: payload[2]! | (payload[3]! << 8),
    yNorm: payload[4]! | (payload[5]! << 8),
    seq: (payload[8]! | (payload[9]! << 8) | (payload[10]! << 16) | (payload[11]! << 24)) >>> 0,
  };
}

/** Computes logical CSS dimensions and hotspot from a host-DPI cursor image. */
export function logicalCursorMetrics(image: Pick<CursorImageData, 'width' | 'height' | 'hotspotX' | 'hotspotY' | 'scale'>) {
  const scale = Math.min(MAX_SCALE, Math.max(MIN_SCALE, image.scale || MIN_SCALE));
  const width = Math.max(1, Math.round((image.width * 100) / scale));
  const height = Math.max(1, Math.round((image.height * 100) / scale));
  const hotspotX = Math.min(width - 1, Math.max(0, Math.round((image.hotspotX * 100) / scale)));
  const hotspotY = Math.min(height - 1, Math.max(0, Math.round((image.hotspotY * 100) / scale)));
  return { width, height, hotspotX, hotspotY, scale };
}

/** Encodes RGBA cursor pixels into PNG data URLs for CSS `cursor` and HiDPI overlays. */
export function encodeBrowserCursor(image: CursorImageData): EncodedCursor | null {
  if (typeof document === 'undefined') return null;
  const src = document.createElement('canvas');
  src.width = image.width;
  src.height = image.height;
  const ctx = src.getContext('2d');
  if (!ctx) return null;
  const copy = new Uint8ClampedArray(image.rgba.byteLength);
  copy.set(image.rgba);
  ctx.putImageData(new ImageData(copy, image.width, image.height), 0, 0);
  const overlayUrl = src.toDataURL('image/png');
  const metrics = logicalCursorMetrics(image);
  let cssUrl = overlayUrl;
  if (metrics.width !== image.width || metrics.height !== image.height) {
    const scaled = document.createElement('canvas');
    scaled.width = metrics.width;
    scaled.height = metrics.height;
    const sctx = scaled.getContext('2d');
    if (sctx) {
      sctx.imageSmoothingEnabled = true;
      sctx.imageSmoothingQuality = 'high';
      sctx.drawImage(src, 0, 0, metrics.width, metrics.height);
      cssUrl = scaled.toDataURL('image/png');
    }
  }
  return {
    overlayUrl,
    width: metrics.width,
    height: metrics.height,
    hotspotX: metrics.hotspotX,
    hotspotY: metrics.hotspotY,
    css: `url("${cssUrl}") ${metrics.hotspotX} ${metrics.hotspotY}, auto`,
  };
}

type Size = { width: number; height: number };

/**
 * Inverse of `input.ts`'s `positionMessage`: maps a host normalized cursor position (`0..=65535`)
 * into `(x, y)` coordinates relative to the video element's container, accounting for
 * `object-fit: contain` letterboxing and AMD AV1 padding crops.
 */
export function overlayPosition(
  xNorm: number,
  yNorm: number,
  videoBox: { left: number; top: number; width: number; height: number },
  video: Size,
  shown: Size = video,
): { x: number; y: number } | null {
  if (!video.width || !video.height || !videoBox.width || !videoBox.height || !shown.width || !shown.height) return null;
  const scale = Math.min(videoBox.width / video.width, videoBox.height / video.height);
  const left = videoBox.left + (videoBox.width - video.width * scale) / 2;
  const top = videoBox.top + (videoBox.height - video.height * scale) / 2;
  const nx = Math.min(1, Math.max(0, xNorm / 65535));
  const ny = Math.min(1, Math.max(0, yNorm / 65535));
  return {
    x: left + nx * shown.width * scale,
    y: top + ny * shown.height * scale,
  };
}

/** True when `seq` is strictly newer than `lastSeq` under 32-bit unsigned wraparound. */
export function isNewerSeq(seq: number, lastSeq: number): boolean {
  const diff = (seq - lastSeq) >>> 0;
  return diff !== 0 && diff < 0x8000_0000;
}

/**
 * Stateful decoder for one WebRTC stream's local cursor. Keeps a 32-entry LRU image cache,
 * debounces brief `Hide` transitions by 150 ms to avoid flicker, and exposes both CSS `cursor`
 * strings (for interactive mouse users) and positioned overlay sprites (for view-only guests).
 */
export class CursorController {
  active = false;
  css = '';
  private cache = new Map<number, EncodedCursor>();
  private currentId: number | null = null;
  private hidden = false;
  private hideTimer: ReturnType<typeof setTimeout> | null = null;
  private lastPos: CursorPositionMessage | null = null;

  constructor(
    private onchange?: () => void,
    private encode: CursorEncoder = encodeBrowserCursor,
    private hideDelayMs = CURSOR_HIDE_DELAY_MS,
  ) {}

  /** Current overlay cursor snapshot, or null when inactive, hidden, or unpositioned. */
  get overlay(): OverlayCursor | null {
    if (!this.active || this.hidden || !this.lastPos || !this.lastPos.visible || this.currentId === null) {
      return null;
    }
    const entry = this.cache.get(this.currentId);
    if (!entry) return null;
    return {
      url: entry.overlayUrl,
      width: entry.width,
      height: entry.height,
      hotspotX: entry.hotspotX,
      hotspotY: entry.hotspotY,
      xNorm: this.lastPos.xNorm,
      yNorm: this.lastPos.yNorm,
      visible: true,
    };
  }

  /** Applies one binary `control` DataChannel frame; returns true when visible state changed. */
  apply(data: ArrayBuffer | Uint8Array): boolean {
    const bytes = data instanceof Uint8Array ? data : new Uint8Array(data);
    if (bytes.byteLength < 2) return false;
    const msgType = bytes[0]! | (bytes[1]! << 8);
    if (msgType === CURSOR_POSITION_MESSAGE_TYPE) {
      if (bytes.byteLength < 14 || bytes[2] === 0) return false;
      const seq = (bytes[10]! | (bytes[11]! << 8) | (bytes[12]! << 16) | (bytes[13]! << 24)) >>> 0;
      const prev = this.lastPos;
      if (prev && !isNewerSeq(seq, prev.seq)) return false;
      const visible = (bytes[3]! & 1) !== 0;
      const xNorm = bytes[4]! | (bytes[5]! << 8);
      const yNorm = bytes[6]! | (bytes[7]! << 8);
      if (prev) {
        const changed = prev.visible !== visible || prev.xNorm !== xNorm || prev.yNorm !== yNorm;
        prev.visible = visible;
        prev.xNorm = xNorm;
        prev.yNorm = yNorm;
        prev.seq = seq;
        if (changed) this.onchange?.();
        return changed;
      }
      this.lastPos = { visible, xNorm, yNorm, seq };
      this.onchange?.();
      return true;
    }
    if (msgType === CURSOR_SHAPE_MESSAGE_TYPE) {
      const shape = decodeCursorShape(bytes.subarray(2));
      return shape ? this.applyShape(shape) : false;
    }
    return false;
  }

  private applyShape(shape: CursorShapeMessage): boolean {
    const wasActive = this.active;
    this.active = true;
    if (shape.type === 'hide') {
      if (this.hidden) return !wasActive;
      if (this.hideDelayMs <= 0) {
        this.hidden = true;
        this.css = 'none';
        this.onchange?.();
        return true;
      }
      if (!this.hideTimer) {
        this.hideTimer = setTimeout(() => {
          this.hideTimer = null;
          if (!this.active) return;
          this.hidden = true;
          this.css = 'none';
          this.onchange?.();
        }, this.hideDelayMs);
      }
      return !wasActive;
    }

    this.cancelHide();
    this.hidden = false;

    if (shape.type === 'default') {
      const changed = this.css !== '' || this.currentId !== null || this.lastPos !== null || !wasActive;
      this.currentId = null;
      this.css = '';
      this.lastPos = null;
      if (changed) this.onchange?.();
      return changed;
    }

    if (shape.type === 'image') {
      const encoded = this.encode(shape.image);
      if (!encoded) {
        const changed = this.css !== '' || this.currentId !== null || !wasActive;
        this.currentId = null;
        this.css = '';
        if (changed) this.onchange?.();
        return changed;
      }
      this.remember(shape.id, encoded);
      this.currentId = shape.id;
      this.css = encoded.css;
      this.onchange?.();
      return true;
    }

    const cached = this.touch(shape.id);
    if (!cached) {
      const changed = this.css !== '' || this.currentId !== null || !wasActive;
      this.currentId = null;
      this.css = '';
      if (changed) this.onchange?.();
      return changed;
    }
    this.currentId = shape.id;
    this.css = cached.css;
    this.onchange?.();
    return true;
  }

  /** Resets cursor state and cancels any pending hide timer (call on stream stop or unmount). */
  reset() {
    this.cancelHide();
    const hadState = this.active || this.css !== '' || this.lastPos !== null;
    this.active = false;
    this.css = '';
    this.hidden = false;
    this.currentId = null;
    this.lastPos = null;
    this.cache.clear();
    if (hadState) this.onchange?.();
  }

  private cancelHide() {
    if (this.hideTimer !== null) {
      clearTimeout(this.hideTimer);
      this.hideTimer = null;
    }
  }

  private remember(id: number, entry: EncodedCursor) {
    this.cache.delete(id);
    this.cache.set(id, entry);
    while (this.cache.size > CURSOR_CACHE_ENTRIES) {
      const oldest = this.cache.keys().next().value;
      if (oldest === undefined) break;
      this.cache.delete(oldest);
    }
  }

  private touch(id: number): EncodedCursor | null {
    const entry = this.cache.get(id);
    if (!entry) return null;
    this.cache.delete(id);
    this.cache.set(id, entry);
    return entry;
  }
}
