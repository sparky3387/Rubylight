// Keyboard and mouse for the Stream page, on the client-opened `input` DataChannel
// (docs/webrtc.md, "The input channel"). Ported from rust/tests/webrtc_client/input/input.js.
// The mapping is pure, so it is tested in Node (WebrtcStream.test.mjs).

export type InputMessage =
  | { v: 1; type: 'key'; code: string; down: boolean }
  | { v: 1; type: 'mouse-move'; dx: number; dy: number }
  | { v: 1; type: 'mouse-position'; x: number; y: number }
  | { v: 1; type: 'mouse-button'; button: number; down: boolean }
  | { v: 1; type: 'wheel'; dx: number; dy: number };

// Svelte 5.39's SvelteDocumentAttributes exposes `bind:pointerLockElement` but omits the
// standard Document pointer-lock events, which the compiler still wires onto `document`.
declare module 'svelte/elements' {
  interface SvelteDocumentAttributes {
    onpointerlockchange?: EventHandler<Event, Document> | undefined | null;
    onpointerlockerror?: EventHandler<Event, Document> | undefined | null;
  }
}

/** The label and options the host accepts for keyboard and mouse: ordered and reliable. */
export const INPUT_LABEL = 'input';
export const INPUT_OPTIONS: RTCDataChannelInit = { ordered: true };

/** A key by its DOM `code`, so the layout is the host's. Events without a code are dropped. */
export function keyMessage(code: string, down: boolean): InputMessage | null {
  return code ? { v: 1, type: 'key', code, down } : null;
}

/** DOM buttons 0 to 4: left, middle, right, back, forward. */
export function buttonMessage(button: number, down: boolean): InputMessage | null {
  return Number.isInteger(button) && button >= 0 && button <= 4 ? { v: 1, type: 'mouse-button', button, down } : null;
}

/**
 * Buffered `input` bytes past which motion waits for the channel to drain. The host's input
 * channel is ordered and reliable, so every pointermove used to queue behind every earlier
 * one: under load the pointer fell seconds behind the hand. Motion is now coalesced to the
 * latest sample per frame and held while more than this much is buffered; keys and buttons
 * always go at once (and flush the pending motion first, preserving their order).
 */
export const MAX_BUFFERED_AMOUNT = 128 * 1024;

const nextFrame = (callback: () => void): unknown =>
  typeof requestAnimationFrame === 'function' ? requestAnimationFrame(() => callback()) : setTimeout(callback, 16);

type MotionMessage = Extract<InputMessage, { type: 'mouse-move' | 'mouse-position' }>;

/**
 * Per-frame motion sender: one coalesced motion message per animation frame (summing relative
 * `mouse-move` deltas and keeping only the latest absolute `mouse-position`), and none while the
 * channel's buffered amount is past [`MAX_BUFFERED_AMOUNT`]. Non-motion messages flush pending
 * motion first—even under backpressure—so a button press or key event never precedes a move
 * sampled before it.
 */
export class MoveQueue {
  private pending: MotionMessage[] = [];
  private scheduled = false;

  constructor(
    private emit: (message: InputMessage) => void,
    private buffered: () => number,
    private frame: (callback: () => void) => unknown = nextFrame,
  ) {}

  push(message: InputMessage) {
    if (message.type === 'mouse-move') {
      if (!Number.isFinite(message.dx) || !Number.isFinite(message.dy)) return;
      const dx = message.dx || 0;
      const dy = message.dy || 0;
      const len = this.pending.length;
      const last = len > 0 ? this.pending[len - 1] : undefined;
      if (last && last.type === 'mouse-move') {
        const sumX = last.dx + dx;
        const sumY = last.dy + dy;
        if (sumX === 0 && sumY === 0) {
          this.pending.pop();
        } else {
          last.dx = sumX || 0;
          last.dy = sumY || 0;
        }
      } else if (dx !== 0 || dy !== 0) {
        this.pending.push({ v: 1, type: 'mouse-move', dx, dy });
      }
      if (this.pending.length > 0) this.schedule();
      return;
    }
    if (message.type === 'mouse-position') {
      const len = this.pending.length;
      const last = len > 0 ? this.pending[len - 1] : undefined;
      if (last && last.type === 'mouse-position') {
        this.pending[len - 1] = message;
      } else {
        this.pending.push(message);
      }
      this.schedule();
      return;
    }
    this.flushNow();
    this.emit(message);
  }

  flush() {
    if (this.pending.length === 0) return;
    if (this.buffered() > MAX_BUFFERED_AMOUNT) {
      this.schedule();
      return;
    }
    this.flushNow();
  }

  /** Forgets the pending motion (the channel is closing or was replaced). */
  clear() {
    this.pending.length = 0;
    this.scheduled = false;
  }

  private flushNow() {
    const len = this.pending.length;
    if (len === 0) return;
    if (len === 1) {
      const msg = this.pending[0]!;
      this.pending.length = 0;
      this.emit(msg);
      return;
    }
    const batch = this.pending;
    this.pending = [];
    for (let i = 0; i < batch.length; i++) this.emit(batch[i]!);
  }

  private schedule() {
    if (this.scheduled) return;
    this.scheduled = true;
    this.frame(() => {
      this.scheduled = false;
      this.flush();
    });
  }
}

/** Relative mouse delta while pointer-locked; drops zero and non-finite values. */
export function moveMessage(dx: number, dy: number): InputMessage | null {
  if (!Number.isFinite(dx) || !Number.isFinite(dy) || (dx === 0 && dy === 0)) return null;
  return { v: 1, type: 'mouse-move', dx: dx || 0, dy: dy || 0 };
}

type PointerLockOptions = { unadjustedMovement?: boolean };
type PointerLockFn = (options?: PointerLockOptions) => Promise<void> | void;

/**
 * Locks the pointer to `el`, preferring raw `unadjustedMovement` and falling back to a plain
 * `requestPointerLock()` when the browser or OS rejects that option (Safari, older Firefox, Linux).
 * Handles both sync throws and async rejections, and both void and Promise returns.
 */
export async function requestPointerLock(el: HTMLElement): Promise<boolean> {
  const lock = (el as { requestPointerLock?: PointerLockFn } | null | undefined)?.requestPointerLock;
  if (typeof lock !== 'function') return false;
  try {
    const result = lock.call(el, { unadjustedMovement: true });
    if (result && typeof (result as PromiseLike<void>).then === 'function') await result;
    return true;
  } catch (error) {
    const name = (error as { name?: string } | null)?.name;
    if (name === 'SecurityError' || name === 'NotAllowedError' || name === 'AbortError') return false;
    try {
      const fallback = lock.call(el);
      if (fallback && typeof (fallback as PromiseLike<void>).then === 'function') await fallback;
      return true;
    } catch {
      return false;
    }
  }
}

/** Releases pointer lock when active; safe to call when unlocked or without DOM support. */
export function exitPointerLock(doc: Document | undefined = typeof document === 'undefined' ? undefined : document): void {
  if (!doc || doc.pointerLockElement == null || typeof doc.exitPointerLock !== 'function') return;
  try {
    doc.exitPointerLock();
  } catch {
    // Already unlocked or detached.
  }
}

const clamp = (value: number) => Math.min(1, Math.max(0, value));

type Size = { width: number; height: number };
export type RectBox = { left: number; top: number; width: number; height: number };

/**
 * Caches an element's `getBoundingClientRect()` across high-frequency `pointermove` and
 * cursor-position updates, invalidating on resize, scroll, fullscreen, or style changes.
 */
export class CachedRect {
  private el: Element | null = null;
  private cached: RectBox | null = null;
  private stopObs: (() => void) | null = null;

  setElement(el: Element | undefined | null) {
    if (el === this.el) return;
    this.disconnect();
    this.el = el ?? null;
    this.cached = null;
    if (!el || typeof window === 'undefined') return;
    const invalidate = () => {
      this.cached = null;
    };
    window.addEventListener('resize', invalidate, { passive: true });
    window.addEventListener('scroll', invalidate, { passive: true, capture: true });
    const doc = typeof document === 'undefined' ? null : document;
    doc?.addEventListener('fullscreenchange', invalidate);
    const ro = typeof ResizeObserver === 'function' ? new ResizeObserver(invalidate) : null;
    ro?.observe(el);
    const mo = typeof MutationObserver === 'function' ? new MutationObserver(invalidate) : null;
    mo?.observe(el, { attributes: true, attributeFilter: ['style', 'class'] });
    this.stopObs = () => {
      window.removeEventListener('resize', invalidate);
      window.removeEventListener('scroll', invalidate, { capture: true });
      doc?.removeEventListener('fullscreenchange', invalidate);
      ro?.disconnect();
      mo?.disconnect();
    };
  }

  invalidate() {
    this.cached = null;
  }

  read(): RectBox | null {
    if (!this.el) return null;
    if (this.cached) return this.cached;
    const rect = this.el.getBoundingClientRect();
    const box = { left: rect.left, top: rect.top, width: rect.width, height: rect.height };
    if (box.width > 0 && box.height > 0) this.cached = box;
    return box;
  }

  destroy() {
    this.disconnect();
    this.el = null;
    this.cached = null;
  }

  private disconnect() {
    this.stopObs?.();
    this.stopObs = null;
  }
}

/**
 * The part of the video that is the picture. AMD encodes AV1 at sizes like 1920×1080 padded (as
 * 1920×1082, AMF issue 423) and browsers don't crop it, so what lies past the stream's own size
 * by no more than that padding is left out. Any other difference is a real size and stays.
 */
export function shownSize(video: Size, wanted: Size): Size {
  const crop = (size: number, want: number, padding: number) => (want > 0 && size > want && size - want < padding ? want : size);
  return { width: crop(video.width, wanted.width, 64), height: crop(video.height, wanted.height, 16) };
}

/**
 * Where the element goes in its parent so that the picture, not the picture and its padding, is
 * what fits: centred and as large as it goes, with the padding clipped by `right` and `bottom`.
 * Null when there is no padding: the page's own CSS stays in charge.
 */
export function pictureFit(box: Size, video: Size, shown: Size) {
  if (!video.width || !video.height || !box.width || !box.height) return null;
  if (shown.width === video.width && shown.height === video.height) return null;
  const scale = Math.min(box.width / shown.width, box.height / shown.height);
  return {
    left: (box.width - shown.width * scale) / 2,
    top: (box.height - shown.height * scale) / 2,
    width: video.width * scale,
    height: video.height * scale,
    right: (video.width - shown.width) * scale,
    bottom: (video.height - shown.height) * scale,
  };
}

/** Keeps the element placed as the picture and its parent change size; returns the stop. */
export function cropPadding(video: HTMLVideoElement, wanted: Size): () => void {
  const parent = video.parentElement;
  const place = (fit: ReturnType<typeof pictureFit>) => {
    video.style.position = fit ? 'absolute' : '';
    video.style.left = fit ? `${fit.left}px` : '';
    video.style.top = fit ? `${fit.top}px` : '';
    video.style.width = fit ? `${fit.width}px` : '';
    video.style.height = fit ? `${fit.height}px` : '';
    video.style.maxWidth = fit ? 'none' : '';
    video.style.objectFit = fit ? 'fill' : '';
    video.style.clipPath = fit ? `inset(0 ${fit.right}px ${fit.bottom}px 0)` : '';
  };
  const apply = () => {
    const size = { width: video.videoWidth, height: video.videoHeight };
    // Not clientWidth: it rounds, and the picture would sit a fraction of a pixel off.
    place(pictureFit(parent?.getBoundingClientRect() ?? { width: 0, height: 0 }, size, shownSize(size, wanted)));
  };
  apply();
  video.addEventListener('resize', apply);
  const observer = parent && typeof ResizeObserver !== 'undefined' ? new ResizeObserver(apply) : null;
  if (parent) observer?.observe(parent);
  return () => {
    video.removeEventListener('resize', apply);
    observer?.disconnect();
    place(null);
  };
}

/**
 * Where a pointer at (clientX, clientY) is on the picture, as a fraction of it: the element
 * letterboxes the video (object-fit: contain), so the bars are left out, and `shown` leaves out
 * the padding below and to the right. Null before the first frame, when the size is unknown.
 */
export function positionMessage(
  clientX: number,
  clientY: number,
  box: { left: number; top: number; width: number; height: number },
  video: Size,
  shown: Size = video,
): InputMessage | null {
  if (!video.width || !video.height || !box.width || !box.height) return null;
  const scale = Math.min(box.width / video.width, box.height / video.height);
  const left = box.left + (box.width - video.width * scale) / 2;
  const top = box.top + (box.height - video.height * scale) / 2;
  return { v: 1, type: 'mouse-position', x: clamp((clientX - left) / (shown.width * scale)), y: clamp((clientY - top) / (shown.height * scale)) };
}

/** The bit of each DOM button (0 to 4) in `MouseEvent.buttons`: middle and right swap places. */
const BUTTON_BITS = [1, 4, 2, 8, 16];

/**
 * The presses and releases between two `MouseEvent.buttons` masks. A browser reports a second
 * button pressed or released while another is held as a `pointermove` only, so the page follows
 * the mask on every pointer event instead of `pointerdown` and `pointerup`.
 */
export function buttonChanges(previous: number, current: number): InputMessage[] {
  const diff = previous ^ current;
  if (diff === 0) return [];
  const out: InputMessage[] = [];
  for (let button = 0; button < BUTTON_BITS.length; button++) {
    const bit = BUTTON_BITS[button]!;
    if (diff & bit) out.push({ v: 1, type: 'mouse-button', button, down: (current & bit) !== 0 });
  }
  return out;
}

export interface PointerState {
  pointerLockPref: boolean;
  pointerLocked: boolean;
}

export type PointerRoute =
  | { kind: 'request-lock' }
  | { kind: 'relative'; move: InputMessage | null; buttons: InputMessage[]; mask: number }
  | { kind: 'absolute'; capture: boolean };

/**
 * Routes a pointer event for a stream surface:
 * - Mouse `pointerdown` when pointer lock is preferred but unlocked requests lock (skipping
 *   `setPointerCapture` to avoid browser engine conflicts).
 * - Mouse events while pointer-locked emit relative `mouse-move` deltas on `pointermove` (even
 *   without buttons held) plus button changes, never `mouse-position`.
 * - Unlocked mouse events and all touch/pen events preserve the absolute coordinate path.
 */
export function routePointer(
  event: Pick<PointerEvent, 'type' | 'pointerType' | 'movementX' | 'movementY' | 'buttons'>,
  previousButtons: number,
  state: PointerState,
): PointerRoute {
  const isMouse = event.pointerType === 'mouse';
  if (event.type === 'pointerdown' && state.pointerLockPref && !state.pointerLocked && isMouse) {
    return { kind: 'request-lock' };
  }
  if (state.pointerLocked && isMouse) {
    return {
      kind: 'relative',
      move: event.type === 'pointermove' ? moveMessage(event.movementX, event.movementY) : null,
      buttons: buttonChanges(previousButtons, event.buttons),
      mask: event.buttons,
    };
  }
  return {
    kind: 'absolute',
    capture: event.type === 'pointerdown' && !state.pointerLocked,
  };
}

/** WheelEvent.deltaMode: pixels, lines, pages. */
const PIXEL = 0;
const LINE = 1;
/** One notch is 120 units; Chromium scrolls 100 pixels and Firefox 3 lines per notch. */
const UNITS_PER_PIXEL = 1.2;
const UNITS_PER_LINE = 40;
const UNITS_PER_PAGE = 360;

/**
 * Wheel events in 120 units per notch with DOM signs (positive `dy` scrolls down). What does not
 * make a whole unit is carried to the next event, so a touchpad's small deltas add up.
 */
export class Wheel {
  private x = 0;
  private y = 0;

  message(deltaX: number, deltaY: number, deltaMode: number): InputMessage | null {
    const unit = deltaMode === PIXEL ? UNITS_PER_PIXEL : deltaMode === LINE ? UNITS_PER_LINE : UNITS_PER_PAGE;
    this.x += deltaX * unit;
    this.y += deltaY * unit;
    // The epsilon keeps 119.99999 from rounding error a whole notch.
    const dx = Math.trunc(this.x + Math.sign(this.x) * 1e-9);
    const dy = Math.trunc(this.y + Math.sign(this.y) * 1e-9);
    this.x -= dx;
    this.y -= dy;
    return dx || dy ? { v: 1, type: 'wheel', dx, dy } : null;
  }
}

/**
 * The keys and buttons the host holds for this page. A browser that loses the focus never
 * sees their release, so `releaseAll` lets them go on the host.
 */
export class Held {
  private keys = new Set<string>();
  private buttons = new Set<number>();

  /** Records a message before it is sent. */
  track(message: InputMessage) {
    if (message.type === 'key') {
      if (message.down) this.keys.add(message.code);
      else this.keys.delete(message.code);
    } else if (message.type === 'mouse-button') {
      if (message.down) this.buttons.add(message.button);
      else this.buttons.delete(message.button);
    }
  }

  /** The releases for everything still down; forgets it. */
  releaseAll(): InputMessage[] {
    const out: InputMessage[] = [
      ...[...this.keys].map((code) => ({ v: 1, type: 'key', code, down: false }) as const),
      ...[...this.buttons].map((button) => ({ v: 1, type: 'mouse-button', button, down: false }) as const),
    ];
    this.keys.clear();
    this.buttons.clear();
    return out;
  }
}
