/**
 * Shared keyboard, pointer, wheel, and Pointer Lock input controller for all three WebRTC stream
 * surfaces (`pages/Stream.svelte`, `guest/Guest.svelte`, `play/Play.svelte`).
 */
import {
  buttonChanges,
  exitPointerLock,
  keyMessage,
  moveMessage,
  positionMessage,
  requestPointerLock,
  shownSize,
  Wheel,
  type CachedRect,
  type InputMessage,
} from './input';

export interface TargetSize {
  width: number;
  height: number;
}

export interface SurfaceInputStream {
  send(message: InputMessage | null): void;
  releaseAll(): void;
}

export interface SurfaceInputOptions {
  /** Whether keyboard, pointer, and wheel input should currently be forwarded to the host. */
  isActive: () => boolean;
  getSurface: () => HTMLElement | undefined;
  getVideo: () => HTMLVideoElement | undefined;
  getStream: () => SurfaceInputStream | null;
  getVideoRect: () => CachedRect;
  /** Target aspect size (e.g. negotiated choice/joined dimensions) when cropping encoder padding. */
  getTargetSize: () => TargetSize | null;
  getPointerLockPref: () => boolean;
  setPointerLockPref: (value: boolean) => void;
  getPointerLocked: () => boolean;
  setPointerLocked: (value: boolean) => void;
  /** Optional gate on enabling pointer lock (e.g. guest typing permission). */
  canLock?: () => boolean;
  /** Called right after pointer lock is acquired on `surface`. */
  onLocked?: () => void;
  /** Called right after pointer lock transitions from locked to unlocked. */
  onUnlocked?: () => void;
  /** Called before requesting pointer lock from `togglePointerLock`. */
  onBeforeRequestLock?: () => void;
  /** Called on `Ctrl+Alt+Shift+Z` after exiting pointer lock and blurring `surface`. */
  onEscape?: () => void;
  /** Called before forwarding a non-escape key event. */
  onKey?: (event: KeyboardEvent, down: boolean) => void;
  /** Called on `pointerdown` before focusing `surface` and routing the pointer event. */
  onPointerDown?: (event: PointerEvent) => void;
}

export interface SurfaceInputController {
  syncPointerLock(): void;
  togglePointerLock(event?: MouseEvent): void;
  key(event: KeyboardEvent, down: boolean): void;
  pointer(event: PointerEvent): void;
  pressed(mask: number): void;
  wheel(event: WheelEvent): void;
  resetButtons(): void;
  reset(): void;
}

export function createSurfaceInput(opts: SurfaceInputOptions): SurfaceInputController {
  /** Mouse buttons currently held on the host, as a `MouseEvent.buttons` mask. */
  let buttons = 0;
  let wheelInput = new Wheel();
  const size = { width: 0, height: 0 };
  let lastVideoW = -1;
  let lastVideoH = -1;
  let lastTargetW = -1;
  let lastTargetH = -1;
  let cachedShown: TargetSize = size;

  function pressed(mask: number) {
    if (buttons === mask) return;
    const stream = opts.getStream();
    for (const change of buttonChanges(buttons, mask)) stream?.send(change);
    buttons = mask;
  }

  function syncPointerLock() {
    const surface = opts.getSurface();
    const wasLocked = opts.getPointerLocked();
    const locked = surface != null && document.pointerLockElement === surface;
    opts.setPointerLocked(locked);
    if (locked) {
      if (document.activeElement !== surface) surface?.focus();
      opts.onLocked?.();
    } else if (wasLocked) {
      opts.getStream()?.releaseAll();
      buttons = 0;
      opts.onUnlocked?.();
    }
  }

  function togglePointerLock(event?: MouseEvent) {
    if (opts.canLock && !opts.canLock()) return;
    if (opts.getPointerLockPref()) {
      opts.setPointerLockPref(false);
      exitPointerLock();
      return;
    }
    const pointerType = (event as PointerEvent | undefined)?.pointerType;
    if (pointerType === 'touch' || pointerType === 'pen') return;
    opts.setPointerLockPref(true);
    opts.onBeforeRequestLock?.();
    const surface = opts.getSurface();
    surface?.focus();
    if (surface) void requestPointerLock(surface);
  }

  // Input goes to the host only while the stream surface is active and focused.
  function key(event: KeyboardEvent, down: boolean) {
    if (!opts.isActive()) return;
    // Ctrl+Alt+Shift+Z gives the keyboard and mouse back to the page, as in Moonlight.
    if (down && event.ctrlKey && event.altKey && event.shiftKey && event.code === 'KeyZ') {
      event.preventDefault();
      exitPointerLock();
      opts.getSurface()?.blur();
      opts.onEscape?.();
      return;
    }
    opts.onKey?.(event, down);
    event.preventDefault();
    opts.getStream()?.send(keyMessage(event.code, down));
  }

  /** Follows the buttons mask on every pointer event: a second button arrives as a move. */
  function pointer(event: PointerEvent) {
    const video = opts.getVideo();
    if (!opts.isActive() || !video) return;
    const surface = opts.getSurface();
    const isDown = event.type === 'pointerdown';
    if (isDown) {
      event.preventDefault();
      opts.onPointerDown?.(event);
      surface?.focus();
    } else if (document.activeElement !== surface) {
      return;
    }
    const isMouse = event.pointerType === 'mouse';
    const pointerLocked = opts.getPointerLocked();
    if (isDown && isMouse && !pointerLocked && opts.getPointerLockPref()) {
      if (surface) void requestPointerLock(surface);
      return;
    }
    const stream = opts.getStream();
    if (pointerLocked && isMouse) {
      if (event.type === 'pointermove') {
        const move = moveMessage(event.movementX, event.movementY);
        if (move) stream?.send(move);
      }
      if (buttons !== event.buttons) pressed(event.buttons);
      return;
    }
    if (isDown && !pointerLocked) surface?.setPointerCapture(event.pointerId);
    const box = opts.getVideoRect().read();
    if (box) {
      const vw = video.videoWidth;
      const vh = video.videoHeight;
      size.width = vw;
      size.height = vh;
      const target = opts.getTargetSize();
      const tw = target ? target.width : 0;
      const th = target ? target.height : 0;
      if (vw !== lastVideoW || vh !== lastVideoH || tw !== lastTargetW || th !== lastTargetH) {
        lastVideoW = vw;
        lastVideoH = vh;
        lastTargetW = tw;
        lastTargetH = th;
        cachedShown = target ? shownSize(size, target) : size;
      }
      const shown = cachedShown;
      stream?.send(positionMessage(event.clientX, event.clientY, box, size, shown));
    }
    if (buttons !== event.buttons) pressed(event.buttons);
  }

  function wheel(event: WheelEvent) {
    const surface = opts.getSurface();
    if (!opts.isActive() || document.activeElement !== surface) return;
    event.preventDefault();
    opts.getStream()?.send(wheelInput.message(event.deltaX, event.deltaY, event.deltaMode));
  }

  function resetButtons() {
    buttons = 0;
  }

  function reset() {
    buttons = 0;
    wheelInput = new Wheel();
  }

  return {
    syncPointerLock,
    togglePointerLock,
    key,
    pointer,
    pressed,
    wheel,
    resetButtons,
    reset,
  };
}
