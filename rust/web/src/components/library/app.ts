// Helpers shared by the library grid and the app editor.
import { api, type App, type SessionStatus } from '../../lib/api';
import { confirm, failed } from '../../lib/feedback.svelte';
import { initials } from '../../lib/initials';
import { isCoverStyle, type CoverStyle } from './cover-generator';

/** The cover placeholder's letters, shared with the play page (lib/initials.ts). */
export { initials };

/** Hues (OKLCH degrees) a cover without art is tinted with: red, amber, green, teal, cyan, blue, violet, magenta. */
const COVER_HUES = [25, 70, 145, 180, 215, 255, 295, 335];

/**
 * How a cover without art looks: a tint picked from the name, so the same game
 * keeps its colour; the Desktop and Big Picture get a picture instead of letters.
 */
export function placeholder(name: string): { hue: number; letters: string; icon: 'monitor' | 'gamepad' | null } {
  const key = name.trim().toLowerCase();
  let hash = 0;
  for (const char of key) hash = (hash * 31 + (char.codePointAt(0) ?? 0)) >>> 0;
  return {
    hue: COVER_HUES[hash % COVER_HUES.length] ?? COVER_HUES[0]!,
    letters: initials(name),
    icon: key === 'desktop' ? 'monitor' : key.includes('big picture') ? 'gamepad' : null,
  };
}

/** A short hash of the cover path, so a new cover is not served from the cache. */
export function coverVersion(path: string): string {
  let hash = 5381;
  for (let index = 0; index < path.length; index++) hash = ((hash * 33) ^ path.charCodeAt(index)) >>> 0;
  return hash.toString(36);
}

export function coverPath(app: App): string {
  const path = app['image-path'];
  return typeof path === 'string' ? path : '';
}

/** Optional user-selected auto-generated cover template; '' means automatic from title hash. */
export function coverStyle(app: App): CoverStyle | '' {
  const style = app['cover-style'];
  return isCoverStyle(style) ? style : '';
}

/** The running app's name, or '' when nothing runs. */
export function runningName(status: SessionStatus | null): string {
  if (!status?.appRunning) return '';
  return status.app?.name || status.appName || '';
}

/** Whether `app` is the one that runs: by uuid when the host names it, since two apps may share a name. */
export function isRunningApp(status: SessionStatus | null, app: { uuid?: string; name: string }): boolean {
  if (!status?.appRunning) return false;
  const uuid = status.app?.uuid;
  if (uuid && app.uuid) return uuid === app.uuid;
  return app.name === runningName(status);
}

export async function launchApp(app: App): Promise<boolean> {
  if (!app.uuid) return false;
  try {
    await api.apps.launch(app.uuid);
    return true;
  } catch (error) {
    failed('Launching the app failed', error);
    return false;
  }
}

export function confirmClose(name: string): Promise<boolean> {
  return confirm({
    title: `Quit ${name}?`,
    message: 'The game quits on this PC and every stream ends. Unsaved progress may be lost.',
    confirm: 'Quit game',
    danger: true,
  });
}

/** Ask with confirmClose() first. */
export async function closeApp(name: string): Promise<boolean> {
  try {
    await api.apps.close();
    return true;
  } catch (error) {
    failed('Quitting the game failed', error);
    return false;
  }
}
