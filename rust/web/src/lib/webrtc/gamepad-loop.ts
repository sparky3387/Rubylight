/**
 * On-demand gamepad polling helpers shared by `/play/` and `/guest/`.
 * Prevents unconditional 60-240 Hz `requestAnimationFrame` loops when no gamepad is
 * connected (and no hold-to-open key is active).
 */

export type GamepadSource = {
  getGamepads?: () => ArrayLike<unknown> | null | undefined;
};

/** Counts currently connected (non-null) gamepads from a Navigator-like source. */
export function countConnectedPads(nav: GamepadSource | null | undefined = safeNavigator()): number {
  if (!nav?.getGamepads) return 0;
  try {
    const pads = nav.getGamepads();
    if (!pads) return 0;
    let count = 0;
    for (let i = 0; i < pads.length; i++) {
      if (pads[i]) count++;
    }
    return count;
  } catch {
    return 0;
  }
}

/** True while an active gamepad or secondary hold condition requires rAF ticks. */
export function shouldPollGamepadLoop(connectedPads: number, holdActive = false): boolean {
  return connectedPads > 0 || holdActive;
}

function safeNavigator(): GamepadSource | undefined {
  return typeof navigator !== 'undefined' ? navigator : undefined;
}
