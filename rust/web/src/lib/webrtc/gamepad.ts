// Gamepads for the guest and play pages, on the `control` and `gamepad` channels of the host's offer
// (docs/webrtc.md, "Gamepads"): the Gamepad API's standard buttons in the TV app's bit order, as
// rust/core/src/webrtc/gamepad.rs reads them. The mapping is pure, so it is tested in Node
// (Guests.test.mjs).

export type PadSnapshot = {
  index: number;
  id: string;
  mapping: string;
  buttons: readonly { pressed: boolean; value: number }[];
  axes: readonly number[];
  vibrationActuator?: unknown;
};

export type PadMessage = { v: 2; type: string; controllerId: number; [field: string]: unknown };

/** An unchanged state is sent again this often, as the TV app does. */
export const KEEPALIVE_MS = 250;

/**
 * A neutral snapshot of `pad` with every button released and every axis centred. Copies the
 * WebIDL `Gamepad` attributes explicitly because browsers expose them as prototype getters
 * rather than own enumerable properties, so object spread (`{ ...pad }`) drops them.
 */
export function releasedPad(pad: PadSnapshot): PadSnapshot {
  return {
    index: pad.index,
    id: pad.id,
    mapping: pad.mapping,
    vibrationActuator: pad.vibrationActuator,
    buttons: Array.from({ length: pad.buttons.length }, () => ({ pressed: false, value: 0 })),
    axes: Array.from({ length: pad.axes.length }, () => 0),
  };
}

export function connectedMessage(pad: PadSnapshot): PadMessage {
  return {
    v: 2,
    type: 'gamepad-connected',
    controllerId: pad.index,
    id: (pad.id ?? '').slice(0, 512),
    mapping: (pad.mapping ?? '').slice(0, 128),
    buttons: Math.min(pad.buttons.length, 64),
    axes: Math.min(pad.axes.length, 16),
    dualRumble: pad.vibrationActuator != null,
    triggerRumble: false,
  };
}

function padButtons(pad: PadSnapshot): number {
  const b = pad.buttons;
  const len = b.length;
  if (len === 0) return 0;
  let mask = 0;
  if (b[0]?.pressed) mask |= 1;
  if (len > 1 && b[1]?.pressed) mask |= 2;
  if (len > 2 && b[2]?.pressed) mask |= 4;
  if (len > 3 && b[3]?.pressed) mask |= 8;
  if (len > 4 && b[4]?.pressed) mask |= 16;
  if (len > 5 && b[5]?.pressed) mask |= 32;
  if (len > 8 && b[8]?.pressed) mask |= 64;
  if (len > 9 && b[9]?.pressed) mask |= 128;
  if (len > 10 && b[10]?.pressed) mask |= 256;
  if (len > 11 && b[11]?.pressed) mask |= 512;
  if (len > 12 && b[12]?.pressed) mask |= 1024;
  if (len > 13 && b[13]?.pressed) mask |= 2048;
  if (len > 14 && b[14]?.pressed) mask |= 4096;
  if (len > 15 && b[15]?.pressed) mask |= 8192;
  if (len > 16 && b[16]?.pressed) mask |= 16384;
  return mask;
}

const sameNumber = (a: number, b: number) => a === b || (Number.isNaN(a) && Number.isNaN(b));

export function stateMessage(pad: PadSnapshot, seq: number): PadMessage {
  const value = (index: number) => pad.buttons[index]?.value ?? 0;
  const axis = (index: number) => pad.axes[index] ?? 0;
  return {
    v: 2,
    type: 'gamepad-state',
    controllerId: pad.index,
    seq,
    buttons: padButtons(pad),
    leftTrigger: value(6),
    rightTrigger: value(7),
    leftStickX: axis(0),
    leftStickY: axis(1),
    rightStickX: axis(2),
    rightStickY: axis(3),
  };
}

/** Plays a `rumble` message from the host's `control` channel on this browser's pad. */
export function rumble(text: string) {
  let message: { type?: string; controllerId?: number; strongMagnitude?: number; weakMagnitude?: number };
  try {
    message = JSON.parse(text);
  } catch {
    return;
  }
  if (message.type !== 'rumble') return;
  const pad = navigator.getGamepads?.()[message.controllerId ?? -1] as (Gamepad & { vibrationActuator?: GamepadHapticActuator | null }) | null | undefined;
  const actuator = pad?.vibrationActuator;
  if (!actuator) return;
  const strongMagnitude = Math.min(1, Math.max(0, Number(message.strongMagnitude) || 0));
  const weakMagnitude = Math.min(1, Math.max(0, Number(message.weakMagnitude) || 0));
  if (!strongMagnitude && !weakMagnitude) void actuator.reset?.().catch(() => {});
  else void actuator.playEffect('dual-rumble', { duration: 1000, strongMagnitude, weakMagnitude }).catch(() => {});
}

type KnownPad = {
  id: string;
  hasState: boolean;
  buttons: number;
  leftTrigger: number;
  rightTrigger: number;
  leftStickX: number;
  leftStickY: number;
  rightStickX: number;
  rightStickY: number;
  at: number;
  seen: number;
};

/**
 * The pads the page has announced and what it sent for each. `poll` takes `getGamepads()` and
 * says what to send: announcements and unplugs on `control`, changed or due states on `gamepad`.
 */
export class Pads {
  private known = new Map<number, KnownPad>();
  private seq = 0;
  private tick = 0;

  poll(pads: readonly (PadSnapshot | null)[], now: number): { control: PadMessage[]; gamepad: PadMessage[] } {
    const control: PadMessage[] = [];
    const gamepad: PadMessage[] = [];
    const tick = ++this.tick;
    let presentCount = 0;
    for (let i = 0; i < pads.length; i++) {
      const pad = pads[i];
      if (!pad || typeof pad.index !== 'number') continue;
      const id = pad.id ?? '';
      let known = this.known.get(pad.index);
      if (known && known.id !== id) {
        control.push({ v: 2, type: 'gamepad-disconnected', controllerId: pad.index });
        if (known.seen === tick) presentCount--;
        known = undefined;
      }
      if (!known) {
        control.push(connectedMessage(pad));
        known = {
          id,
          hasState: false,
          buttons: 0,
          leftTrigger: 0,
          rightTrigger: 0,
          leftStickX: 0,
          leftStickY: 0,
          rightStickX: 0,
          rightStickY: 0,
          at: -Infinity,
          seen: tick,
        };
        this.known.set(pad.index, known);
        presentCount++;
      } else if (known.seen !== tick) {
        known.seen = tick;
        presentCount++;
      }
      const buttons = padButtons(pad);
      const padBtns = pad.buttons;
      const padAxes = pad.axes;
      const leftTrigger = padBtns[6]?.value ?? 0;
      const rightTrigger = padBtns[7]?.value ?? 0;
      const leftStickX = padAxes[0] ?? 0;
      const leftStickY = padAxes[1] ?? 0;
      const rightStickX = padAxes[2] ?? 0;
      const rightStickY = padAxes[3] ?? 0;
      const changed =
        !known.hasState ||
        known.buttons !== buttons ||
        !sameNumber(known.leftTrigger, leftTrigger) ||
        !sameNumber(known.rightTrigger, rightTrigger) ||
        !sameNumber(known.leftStickX, leftStickX) ||
        !sameNumber(known.leftStickY, leftStickY) ||
        !sameNumber(known.rightStickX, rightStickX) ||
        !sameNumber(known.rightStickY, rightStickY);
      if (changed || now - known.at >= KEEPALIVE_MS) {
        gamepad.push({
          v: 2,
          type: 'gamepad-state',
          controllerId: pad.index,
          seq: ++this.seq,
          buttons,
          leftTrigger,
          rightTrigger,
          leftStickX,
          leftStickY,
          rightStickX,
          rightStickY,
        });
        known.hasState = true;
        known.buttons = buttons;
        known.leftTrigger = leftTrigger;
        known.rightTrigger = rightTrigger;
        known.leftStickX = leftStickX;
        known.leftStickY = leftStickY;
        known.rightStickX = rightStickX;
        known.rightStickY = rightStickY;
        known.at = now;
      }
    }
    if (presentCount < this.known.size) {
      for (const [index, known] of this.known) {
        if (known.seen === tick) continue;
        this.known.delete(index);
        control.push({ v: 2, type: 'gamepad-disconnected', controllerId: index });
      }
    }
    return { control, gamepad };
  }

  /** Unplugs every announced pad, when the page stops sending. */
  release(): PadMessage[] {
    const out = [...this.known.keys()].map((controllerId) => ({ v: 2, type: 'gamepad-disconnected', controllerId }) as const);
    this.known.clear();
    return out;
  }
}
