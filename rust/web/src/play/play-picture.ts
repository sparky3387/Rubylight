/**
 * Pure picture quality (resolution / frame rate / codec) and volume helpers for `/play/`.
 * Keeps choice normalization, `CHOICE_KEY` persistence, and volume stepping testable in Node.
 */
import { fitChoice, optionFor, type Choice, type Codec, type StreamOption } from '../lib/webrtc/client';

export const CHOICE_KEY = 'rubylight.play.picture';
export const VOLUME_STEP = 0.05;

export type SizeOption = { id: string; label: string; width: number; height: number };
export type RateOption = { fps: number; label: string };

export const sizeId = (width: number, height: number): string => `${width}x${height}`;

export function sizeLabel(width: number, height: number, duplicateHeight = false): string {
  if (duplicateHeight) return `${width}×${height}`;
  if (height === 2160 && width >= 3840) return '4K';
  return `${height}p`;
}

/** Unique resolutions offered by the host for `codec`, sorted from lowest to highest pixel count. */
export function sizeOptionsFor(options: readonly StreamOption[], codec: Codec | undefined): SizeOption[] {
  if (!codec) return [];
  const seen = new Map<string, { width: number; height: number }>();
  for (const opt of options) {
    if (opt.codec !== codec) continue;
    const id = sizeId(opt.width, opt.height);
    if (!seen.has(id)) seen.set(id, { width: opt.width, height: opt.height });
  }
  const list = [...seen.values()].sort((a, b) => a.width * a.height - b.width * b.height || a.height - b.height || a.width - b.width);
  const heightCounts = new Map<number, number>();
  for (const item of list) heightCounts.set(item.height, (heightCounts.get(item.height) ?? 0) + 1);
  return list.map(({ width, height }) => ({
    id: sizeId(width, height),
    label: sizeLabel(width, height, (heightCounts.get(height) ?? 0) > 1),
    width,
    height,
  }));
}

/** Offered frame rates for the active codec and resolution, sorted ascending. */
export function rateOptionsFor(options: readonly StreamOption[], choice: Choice | null): RateOption[] {
  if (!choice) return [];
  const rates = new Set<number>();
  for (const opt of options) {
    if (opt.codec === choice.codec && opt.width === choice.width && opt.height === choice.height) {
      for (const fps of opt.frameRates) rates.add(fps);
    }
  }
  return [...rates].sort((a, b) => a - b).map((fps) => ({ fps, label: `${fps} fps` }));
}

/** Picks a new resolution while preserving codec and picking the closest supported frame rate <= current. */
export function chooseSize(options: readonly StreamOption[], current: Choice, width: number, height: number): Choice | null {
  const wanted: Choice = { ...current, width, height };
  if (optionFor(options, wanted)) return wanted;
  const exact = options.find((o) => o.codec === current.codec && o.width === width && o.height === height);
  if (exact) {
    const fps = exact.frameRates.filter((f) => f <= current.fps).pop() ?? exact.frameRates[0];
    if (fps !== undefined) return { codec: current.codec, width: exact.width, height: exact.height, fps };
  }
  return fitChoice(options, wanted);
}

/** Picks a new frame rate while preserving codec and resolution when offered. */
export function chooseRate(options: readonly StreamOption[], current: Choice, fps: number): Choice | null {
  const wanted: Choice = { ...current, fps };
  if (optionFor(options, wanted)) return wanted;
  return fitChoice(options, wanted);
}

/** Loads the saved picture choice from storage, or null when missing/unreadable. */
export function loadSavedChoice(storage: Pick<Storage, 'getItem'> | null | undefined = safeStorage()): Choice | null {
  if (!storage) return null;
  try {
    const parsed = JSON.parse(storage.getItem(CHOICE_KEY) ?? 'null') as Partial<Choice> | null;
    if (
      parsed &&
      (parsed.codec === 'av1' || parsed.codec === 'hevc' || parsed.codec === 'h264') &&
      typeof parsed.width === 'number' &&
      parsed.width > 0 &&
      typeof parsed.height === 'number' &&
      parsed.height > 0 &&
      typeof parsed.fps === 'number' &&
      parsed.fps > 0
    ) {
      return { codec: parsed.codec, width: parsed.width, height: parsed.height, fps: parsed.fps };
    }
  } catch {
    // Ignore corrupt or blocked storage.
  }
  return null;
}

/** Persists the active picture choice to storage; silently ignores storage blocks. */
export function saveChoice(choice: Choice | null, storage: Pick<Storage, 'setItem'> | null | undefined = safeStorage()): void {
  if (!choice || !storage) return;
  try {
    storage.setItem(CHOICE_KEY, JSON.stringify(choice));
  } catch {
    // Storage unavailable or blocked.
  }
}

/** Clears any saved picture quality override; silently ignores storage blocks. */
export function clearSavedChoice(storage: Pick<Storage, 'removeItem'> | null | undefined = safeStorage()): void {
  if (!storage) return;
  try {
    storage.removeItem(CHOICE_KEY);
  } catch {
    // Storage unavailable or blocked.
  }
}

export function choicesEqual(a: Choice | null, b: Choice | null): boolean {
  return Boolean(a && b && a.codec === b.codec && a.width === b.width && a.height === b.height && a.fps === b.fps);
}

export interface PlayAudioState {
  userMuted: boolean;
  autoMuted: boolean;
  volume: number;
  lastNonZeroVolume: number;
}

/** True whenever audio output should be silenced (either manually muted, autoplay-blocked, or volume 0). */
export function isEffectivelyMuted(state: Pick<PlayAudioState, 'userMuted' | 'autoMuted' | 'volume'>): boolean {
  return state.userMuted || state.autoMuted || state.volume === 0;
}

/** True only when browser autoplay blocked sound and the user has NOT manually muted. */
export function showAutoplayMutedBanner(state: Pick<PlayAudioState, 'userMuted' | 'autoMuted' | 'volume'>): boolean {
  return state.autoMuted && !state.userMuted && state.volume > 0;
}

/** Computes audio state on stream start/renegotiate: preserves `userMuted` and only sets `autoMuted` on autoplay block. */
export function resolveStartAudioState(state: PlayAudioState, autoplayBlocked: boolean): PlayAudioState {
  return {
    ...state,
    autoMuted: !state.userMuted && state.volume > 0 && autoplayBlocked,
  };
}

/** Applies a manual mute toggle, always clearing `autoMuted` so manual intent takes over. */
export function applyToggleMute(state: PlayAudioState): PlayAudioState {
  const wasMuted = isEffectivelyMuted(state);
  if (wasMuted) {
    return {
      userMuted: false,
      autoMuted: false,
      volume: state.volume === 0 ? (state.lastNonZeroVolume > 0 ? state.lastNonZeroVolume : 1) : state.volume,
      lastNonZeroVolume: state.lastNonZeroVolume > 0 ? state.lastNonZeroVolume : 1,
    };
  }
  return {
    ...state,
    userMuted: true,
    autoMuted: false,
  };
}

/** Applies a manual volume adjustment, always clearing `autoMuted`. */
export function applySetVolume(state: PlayAudioState, next: number): PlayAudioState {
  const clamped = clampVolume(next);
  if (clamped > 0) {
    return {
      userMuted: false,
      autoMuted: false,
      volume: clamped,
      lastNonZeroVolume: clamped,
    };
  }
  return {
    ...state,
    userMuted: true,
    autoMuted: false,
    volume: 0,
  };
}

/** Unmutes ONLY an autoplay-blocked stream on first key/click; never overrides manual mute or zero volume. */
export function applyAutoplayUnmute(state: PlayAudioState): PlayAudioState {
  if (!showAutoplayMutedBanner(state)) return state;
  return {
    ...state,
    autoMuted: false,
  };
}

export function clampVolume(value: number): number {
  if (!Number.isFinite(value)) return 1;
  return Math.max(0, Math.min(1, Math.round(value * 100) / 100));
}

export function stepVolume(current: number, delta: number): number {
  return clampVolume(current + delta);
}

function safeStorage(): Storage | null {
  try {
    return typeof localStorage !== 'undefined' ? localStorage : null;
  } catch {
    return null;
  }
}
