// The library's select mode and the removed games a restore can bring back.
import type { App, DiscoveredGame, LibrarySource } from '../../lib/api';

export type Launcher = LibrarySource | 'playnite';
export type LibraryFilter = 'all' | 'recent' | 'not-installed' | 'custom' | Launcher;
export type LibrarySort = 'order' | 'recent' | 'name';

export interface LibraryFilterOption {
  id: LibraryFilter;
  label: string;
  count: number;
}

/** The launchers' names, as the host's launcher list shows them. */
export const LAUNCHER_NAMES: Record<Launcher, string> = {
  steam: 'Steam',
  epic: 'Epic Games',
  battlenet: 'Battle.net',
  ea: 'EA app',
  ubisoft: 'Ubisoft Connect',
  gog: 'GOG',
  microsoft: 'Microsoft Store and Xbox',
  local: 'Game folders',
  rom: 'ROM folders',
  playnite: 'Playnite',
};
const isLauncher = (key: unknown): key is Launcher => typeof key === 'string' && Object.hasOwn(LAUNCHER_NAMES, key);

/** The launcher an app's game comes from, by the marks the syncs and imports leave; null for the user's own programs. */
export function launcherOf(app: App): Launcher | null {
  if (isLauncher(app['launcher-source'])) return app['launcher-source'];
  if (typeof app['playnite-id'] === 'string' && app['playnite-id']) return 'playnite';
  if (app['steam-id'] !== undefined && app['steam-id'] !== '') return 'steam';
  // The host's Steam uuids: steam-<appid>, or its canonical STEAM uuid.
  if (typeof app.uuid === 'string' && /^(steam-\d|53544541-4d00-5000-8000-[0-9a-f]{12}$)/i.test(app.uuid)) return 'steam';
  if (typeof app.cmd === 'string' && /steam:\/\/(rungameid|run)\/\d/i.test(app.cmd)) return 'steam';
  return null;
}

/**
 * The editor's Delete wording: a launcher's game goes onto the host's removed list
 * (`library::dismissal_keys`), so Restore removed games brings it back; anything else is gone.
 */
export function deleteMessage(app: App): string {
  return launcherOf(app)
    ? 'It is removed from the library and devices can no longer start it. No sync adds it back; Restore removed games under Where your games come from brings it back.'
    : 'It is removed from the library and devices can no longer start it. This can’t be undone.';
}

/** The launchers among the apps with how many apps each has, in name order. */
export function launcherCounts(apps: App[]): { launcher: Launcher; name: string; count: number }[] {
  const counts = new Map<Launcher, number>();
  for (const app of apps) {
    const launcher = launcherOf(app);
    if (launcher) counts.set(launcher, (counts.get(launcher) ?? 0) + 1);
  }
  return [...counts]
    .map(([launcher, count]) => ({ launcher, name: LAUNCHER_NAMES[launcher], count }))
    .sort((a, b) => a.name.localeCompare(b.name));
}

function lastPlayedAt(app: App): number {
  const at = app['last-played'];
  return typeof at === 'number' && Number.isFinite(at) && at > 0 ? at : 0;
}

/** Games the host or launchers saw played, newest first. */
export function lastPlayedApps(apps: App[], limit = 4): App[] {
  const recent = apps
    .filter((app) => lastPlayedAt(app) > 0)
    .sort((a, b) => lastPlayedAt(b) - lastPlayedAt(a));
  return limit > 0 ? recent.slice(0, limit) : recent;
}

/** The uuid of the most recently played game, or null when no app carries a last-played timestamp. */
export function mostRecentUuid(apps: App[]): string | null {
  const latest = lastPlayedApps(apps, 1)[0];
  return latest?.uuid ?? null;
}

/** Filter chips worth showing for this library; empty when every app sits in a single plain bucket. */
export function availableFilters(apps: App[]): LibraryFilterOption[] {
  if (apps.length < 2) return [];
  const launchers = launcherCounts(apps);
  const customCount = apps.filter((app) => launcherOf(app) === null).length;
  const recentCount = apps.filter((app) => lastPlayedAt(app) > 0).length;
  const missingCount = apps.filter((app) => app['not-installed'] === true).length;
  const sourceBuckets = launchers.length + (customCount > 0 ? 1 : 0);
  if (sourceBuckets < 2 && recentCount === 0 && missingCount === 0) return [];

  const options: LibraryFilterOption[] = [{ id: 'all', label: 'All', count: apps.length }];
  if (recentCount > 0) options.push({ id: 'recent', label: 'Recent', count: recentCount });
  for (const entry of launchers) {
    options.push({ id: entry.launcher, label: entry.name, count: entry.count });
  }
  if (customCount > 0 && launchers.length > 0) {
    options.push({ id: 'custom', label: 'Added manually', count: customCount });
  }
  if (missingCount > 0) {
    options.push({ id: 'not-installed', label: 'Not installed', count: missingCount });
  }
  return options;
}

/** Filters and sorts a library list without mutating the input array. */
export function filterApps(
  apps: App[],
  options: { query?: string; filter?: LibraryFilter; sort?: LibrarySort } = {},
): App[] {
  const needle = (options.query ?? '').trim().toLowerCase();
  const filter = options.filter ?? 'all';
  const sort = options.sort ?? 'order';

  let list = apps;
  if (filter !== 'all') {
    list = list.filter((app) => {
      if (filter === 'recent') return lastPlayedAt(app) > 0;
      if (filter === 'not-installed') return app['not-installed'] === true;
      if (filter === 'custom') return launcherOf(app) === null;
      return launcherOf(app) === filter;
    });
  }
  if (needle) {
    list = list.filter((app) => app.name.toLowerCase().includes(needle));
  }
  if (sort === 'name') {
    return [...list].sort((a, b) => a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: 'base' }));
  }
  if (sort === 'recent') {
    return [...list].sort((a, b) => lastPlayedAt(b) - lastPlayedAt(a));
  }
  return list;
}

/** The selection with these apps added; apps without a uuid can't be removed and are left out. */
export function selectApps(selected: ReadonlySet<string>, apps: App[]): Set<string> {
  const next = new Set(selected);
  for (const app of apps) if (app.uuid) next.add(app.uuid);
  return next;
}

/** The selection with one app (or removed game) switched. */
export function toggled(selected: ReadonlySet<string>, key: string): Set<string> {
  const next = new Set(selected);
  if (!next.delete(key)) next.add(key);
  return next;
}

/** "1 game" or "3 games". */
export const counted = (count: number, word: string) => `${count} ${word}${count === 1 ? '' : 's'}`;

/** What to tell the user after a restore, by whether the sync after it ran. */
export function restoreMessage(restored: number, synced: boolean): { text: string; tone: 'ok' | 'warn' } {
  const games = counted(restored, 'game');
  // The sync after a restore adds them back whether or not the launchers sync automatically.
  if (!synced) return { text: `Restored ${games}: they join your library with the next sync.`, tone: 'warn' };
  return { text: `Restored ${games}: the installed ones are back in your library.`, tone: 'ok' };
}

/** The host's answer to a bulk remove, including any apps kept by the host. */
export interface Removal {
  deleted: number;
  kept?: { name: string; error: string }[];
}

/** What to tell the user after removing `total` apps. */
export function removalMessage(total: number, what: string, removal: Removal): { text: string; tone: 'ok' | 'warn' } {
  const kept = removal.kept ?? [];
  if (kept.length > 0) {
    const names = kept.map((app) => app.name).join(', ');
    return {
      text: `Removed ${removal.deleted} of ${counted(total, 'game')}. Kept ${names}: ${kept[0]?.error ?? ''}`,
      tone: 'warn',
    };
  }
  if (removal.deleted < total) {
    return { text: `Removed ${removal.deleted} of ${counted(total, 'game')}; the others were already gone.`, tone: 'ok' };
  }
  return { text: `Removed ${what}.`, tone: 'ok' };
}

/** The library grid's select mode: which apps are picked, and their removal. */
export class AppSelection {
  selecting = $state(false);
  selected = $state.raw<Set<string>>(new Set());

  /** The picked apps still in the list: one gone (a sync, another tab) drops out. */
  chosen(apps: App[]): App[] {
    return apps.filter((app) => app.uuid && this.selected.has(app.uuid));
  }
  start() {
    this.selecting = true;
  }
  stop() {
    this.selecting = false;
    this.selected = new Set();
  }
  toggle(uuid: string) {
    this.selected = toggled(this.selected, uuid);
  }
  add(apps: App[]) {
    this.selected = selectApps(this.selected, apps);
  }
  addLauncher(apps: App[], launcher: Launcher) {
    this.add(apps.filter((app) => launcherOf(app) === launcher));
  }
  clear() {
    this.selected = new Set();
  }

  /**
   * Removes the picked apps in one request and leaves select mode. A failed request throws
   * and keeps the selection for another try.
   */
  async remove(apps: App[], removeMany: (uuids: string[]) => Promise<Removal>) {
    const list = this.chosen(apps);
    const what = list.length === 1 ? list[0]?.name || 'this game' : counted(list.length, 'game');
    const removal = await removeMany(list.flatMap((app) => (app.uuid ? [app.uuid] : [])));
    this.stop();
    return removalMessage(list.length, what, removal);
  }
}

export interface RemovedGame {
  /** The `launcher-dismissed` key the host takes back. */
  key: string;
  launcher: string;
  name: string;
}

/**
 * The removed games for the restore list, named from the launchers' installed games. A game
 * the launchers no longer have, or a Playnite game, is named by its launcher.
 */
export function removedGames(keys: string[], installed: DiscoveredGame[]): RemovedGame[] {
  const names = new Map(installed.map((game) => [`${game.source}:${game.id}`, game.name]));
  return keys
    .map((key) => {
      const source = key.slice(0, key.indexOf(':'));
      const launcher = isLauncher(source) ? LAUNCHER_NAMES[source] : source;
      const name = names.get(key) || (source === 'playnite' ? 'A Playnite game' : `A game no longer installed (${key.slice(source.length + 1)})`);
      return { key, launcher, name };
    })
    .sort((a, b) => a.launcher.localeCompare(b.launcher) || a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: 'base' }));
}
