/** Steam-managed shortcut launch helper for Decky in SteamOS Game Mode. */

import type { SteamLaunchSpecResponse } from "./types";

const SHORTCUT_APP_TYPE = 1073741824;
const SHORTCUT_WAIT_POLL_MS = 50;
const SHORTCUT_WAIT_TIMEOUT_MS = 5000;
const MANAGED_SHORTCUT_LOOKUP_MS = 500;
const LAUNCH_OPTIONS_SETTLE_MS = 150;

let pendingCreatedAppId: number | null = null;
let sessionSavedAppId: number | null = null;
let launchQueue: Promise<void> = Promise.resolve();

interface SteamAppOverview {
  appid?: number;
  app_type?: number;
  display_name?: string;
  gameid?: string;
  BIsShortcut?: () => boolean;
}

interface SteamAppStore {
  GetAppOverviewByAppID?: (appId: number) => SteamAppOverview | null | undefined;
}

interface SteamAppsApi {
  AddShortcut?: (
    appName: string,
    executablePath: string,
    startDir: string,
    launchOptions: string,
  ) => number | string | Promise<number | string>;
  SetShortcutName?: (appId: number, name: string) => void | Promise<void>;
  SetShortcutExe?: (appId: number, exePath: string) => void | Promise<void>;
  SetShortcutStartDir?: (appId: number, startDir: string) => void | Promise<void>;
  SetShortcutLaunchOptions?: (
    appId: number,
    options: string,
  ) => void | Promise<void>;
  RunGame?: (
    gameId: string,
    launchOption?: string,
    unRungameFlags?: number,
    eLaunchSource?: number,
  ) => void | Promise<void>;
}

interface SteamGlobals {
  SteamClient?: {
    Apps?: SteamAppsApi;
  };
  appStore?: SteamAppStore;
}

export interface SteamLaunchResult {
  launched: boolean;
  error: string | null;
}

function delay(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** Computes Steam's 64-bit gameid string from a 32-bit non-Steam shortcut AppID. */
export function shortcutGameId(appId: number): string {
  const unsigned = BigInt(appId >>> 0);
  return ((unsigned << 32n) | 0x02000000n).toString();
}

/** Resets module-level shortcut state between tests. */
export function resetSteamShortcutStateForTests(): void {
  pendingCreatedAppId = null;
  sessionSavedAppId = null;
  launchQueue = Promise.resolve();
}

function steamGlobals(): SteamGlobals {
  return globalThis as unknown as SteamGlobals;
}

function isShortcutOverview(overview: SteamAppOverview): boolean {
  return typeof overview.BIsShortcut === "function"
    ? overview.BIsShortcut()
    : overview.app_type === SHORTCUT_APP_TYPE;
}

function getShortcutOverview(appId: number): SteamAppOverview | null {
  const overview = steamGlobals().appStore?.GetAppOverviewByAppID?.(appId);
  if (!overview) {
    return null;
  }
  return isShortcutOverview(overview) ? overview : null;
}

function overviewMatchesAppId(overview: SteamAppOverview, appId: number): boolean {
  return overview.appid === undefined || (overview.appid >>> 0) === appId;
}

function executableBasename(exe: string): string {
  const trimmed = exe.trim();
  if (!trimmed) {
    return "";
  }
  const parts = trimmed.split(/[\\/]/);
  return parts[parts.length - 1] ?? "";
}

function isAcceptableShortcutName(
  overview: SteamAppOverview,
  spec: SteamLaunchSpecResponse,
): boolean {
  const displayName = overview.display_name ?? "";
  if (displayName.length === 0 || displayName === spec.shortcut_name) {
    return true;
  }
  const basename = executableBasename(spec.exe);
  return basename.length > 0 && displayName === basename;
}

async function waitForShortcutOverview(appId: number): Promise<SteamAppOverview | null> {
  if (typeof steamGlobals().appStore?.GetAppOverviewByAppID !== "function") {
    return null;
  }
  const expected = appId >>> 0;
  const deadline = Date.now() + SHORTCUT_WAIT_TIMEOUT_MS;
  while (Date.now() < deadline) {
    const overview = getShortcutOverview(expected);
    if (overview && overviewMatchesAppId(overview, expected)) {
      return overview;
    }
    await delay(SHORTCUT_WAIT_POLL_MS);
  }
  const overview = getShortcutOverview(expected);
  return overview && overviewMatchesAppId(overview, expected) ? overview : null;
}

async function findReusableManagedShortcut(
  appId: number,
  spec: SteamLaunchSpecResponse,
): Promise<SteamAppOverview | null> {
  const basename = executableBasename(spec.exe);
  const deadline = Date.now() + MANAGED_SHORTCUT_LOOKUP_MS;
  while (true) {
    const overview = getShortcutOverview(appId);
    if (overview) {
      if (!overviewMatchesAppId(overview, appId)) {
        return null;
      }
      const displayName = overview.display_name ?? "";
      if (displayName === spec.shortcut_name) {
        return overview;
      }
      // Keep polling briefly while the name is still empty or the transient exe basename
      // (for example, a delayed SetShortcutName reflection), but reject any unrelated name
      // immediately and never accept the exe basename alone as proof of persisted ownership.
      const mayStillBeRenaming =
        displayName.length === 0 || (basename.length > 0 && displayName === basename);
      if (!mayStillBeRenaming) {
        return null;
      }
    }
    if (Date.now() >= deadline) {
      return null;
    }
    await delay(SHORTCUT_WAIT_POLL_MS);
  }
}

async function resolvePendingShortcut(
  spec: SteamLaunchSpecResponse,
  rejectedIds: ReadonlySet<number>,
): Promise<SteamAppOverview | null> {
  if (pendingCreatedAppId === null) {
    return null;
  }
  const pendingId = pendingCreatedAppId;
  if (rejectedIds.has(pendingId)) {
    pendingCreatedAppId = null;
    return null;
  }
  const deadline = Date.now() + MANAGED_SHORTCUT_LOOKUP_MS;
  while (true) {
    const overview = getShortcutOverview(pendingId);
    if (overview) {
      if (
        !overviewMatchesAppId(overview, pendingId) ||
        !isAcceptableShortcutName(overview, spec)
      ) {
        pendingCreatedAppId = null;
        return null;
      }
      return overview;
    }
    if (Date.now() >= deadline) {
      pendingCreatedAppId = null;
      return null;
    }
    await delay(SHORTCUT_WAIT_POLL_MS);
  }
}

async function resolveSessionSavedShortcut(
  spec: SteamLaunchSpecResponse,
  rejectedIds: ReadonlySet<number>,
): Promise<SteamAppOverview | null> {
  if (sessionSavedAppId === null) {
    return null;
  }
  const savedId = sessionSavedAppId;
  if (rejectedIds.has(savedId)) {
    sessionSavedAppId = null;
    return null;
  }
  const deadline = Date.now() + MANAGED_SHORTCUT_LOOKUP_MS;
  while (true) {
    const overview = getShortcutOverview(savedId);
    if (overview) {
      if (
        !overviewMatchesAppId(overview, savedId) ||
        !isAcceptableShortcutName(overview, spec)
      ) {
        sessionSavedAppId = null;
        return null;
      }
      return overview;
    }
    if (Date.now() >= deadline) {
      sessionSavedAppId = null;
      return null;
    }
    await delay(SHORTCUT_WAIT_POLL_MS);
  }
}

async function launchViaSteamShortcutSerialized(
  spec: SteamLaunchSpecResponse,
  saveManagedId: (appId: number) => Promise<void>,
): Promise<SteamLaunchResult> {
  const apps = steamGlobals().SteamClient?.Apps;
  if (
    !apps ||
    typeof steamGlobals().appStore?.GetAppOverviewByAppID !== "function" ||
    typeof apps.AddShortcut !== "function" ||
    typeof apps.SetShortcutName !== "function" ||
    typeof apps.SetShortcutExe !== "function" ||
    typeof apps.SetShortcutLaunchOptions !== "function" ||
    typeof apps.RunGame !== "function"
  ) {
    return { launched: false, error: null };
  }

  try {
    let appId: number | null = null;
    let needsSave = false;
    let managedAppId: number | null = null;
    const rejectedIds = new Set<number>();

    if (
      typeof spec.managed_app_id === "number" &&
      Number.isInteger(spec.managed_app_id) &&
      spec.managed_app_id > 0 &&
      spec.managed_app_id <= 0xffffffff
    ) {
      managedAppId = spec.managed_app_id >>> 0;
      const overview = await findReusableManagedShortcut(managedAppId, spec);
      if (overview) {
        appId = managedAppId;
        needsSave = pendingCreatedAppId === managedAppId;
      } else {
        rejectedIds.add(managedAppId);
        if (pendingCreatedAppId === managedAppId) {
          pendingCreatedAppId = null;
        }
        if (sessionSavedAppId === managedAppId) {
          sessionSavedAppId = null;
        }
      }
    }

    if (appId === null) {
      const pending = await resolvePendingShortcut(spec, rejectedIds);
      if (pending && pendingCreatedAppId !== null) {
        appId = pendingCreatedAppId;
        needsSave = true;
      }
    }

    if (appId === null && sessionSavedAppId !== managedAppId) {
      const saved = await resolveSessionSavedShortcut(spec, rejectedIds);
      if (saved && sessionSavedAppId !== null) {
        appId = sessionSavedAppId;
      }
    }

    if (appId === null) {
      const created = await Promise.resolve(
        apps.AddShortcut(
          spec.shortcut_name,
          spec.exe,
          spec.start_dir,
          spec.launch_options,
        ),
      );
      const numeric = Number(created);
      if (!Number.isInteger(numeric) || numeric <= 0 || numeric > 0xffffffff) {
        return {
          launched: false,
          error: "Steam did not return a valid shortcut AppID for Nightjar.",
        };
      }
      appId = numeric >>> 0;
      if (rejectedIds.has(appId)) {
        return { launched: false, error: "Steam did not confirm the Nightjar shortcut." };
      }
      pendingCreatedAppId = appId;
      const shortcut = await waitForShortcutOverview(appId);
      if (!shortcut) {
        return { launched: false, error: "Steam did not confirm the Nightjar shortcut." };
      }
      if (!isAcceptableShortcutName(shortcut, spec)) {
        pendingCreatedAppId = null;
        return { launched: false, error: "Steam did not confirm the Nightjar shortcut." };
      }
      needsSave = true;
    }

    // Update only the plugin-owned shortcut so any user-created Nightjar shortcuts stay intact.
    await Promise.resolve(apps.SetShortcutName(appId, spec.shortcut_name));
    if (needsSave || pendingCreatedAppId === appId) {
      await saveManagedId(appId);
      if (pendingCreatedAppId === appId) {
        pendingCreatedAppId = null;
      }
      sessionSavedAppId = appId;
    }
    await Promise.resolve(apps.SetShortcutExe(appId, spec.exe));
    if (typeof apps.SetShortcutStartDir === "function") {
      await Promise.resolve(apps.SetShortcutStartDir(appId, spec.start_dir));
    }
    await Promise.resolve(apps.SetShortcutLaunchOptions(appId, spec.launch_options));
    await delay(LAUNCH_OPTIONS_SETTLE_MS);

    const rawOverview = steamGlobals().appStore?.GetAppOverviewByAppID?.(appId) ?? null;
    if (
      rawOverview !== null &&
      (!isShortcutOverview(rawOverview) ||
        !overviewMatchesAppId(rawOverview, appId) ||
        !isAcceptableShortcutName(rawOverview, spec))
    ) {
      if (pendingCreatedAppId === appId) {
        pendingCreatedAppId = null;
      }
      if (sessionSavedAppId === appId) {
        sessionSavedAppId = null;
      }
      return { launched: false, error: "Steam did not confirm the Nightjar shortcut." };
    }
    const gameId =
      rawOverview !== null &&
      typeof rawOverview.gameid === "string" &&
      rawOverview.gameid.length > 0
        ? rawOverview.gameid
        : shortcutGameId(appId);
    await Promise.resolve(apps.RunGame(gameId, "", -1, 100));
    return { launched: true, error: null };
  } catch (err) {
    return {
      launched: false,
      error: err instanceof Error ? err.message : String(err),
    };
  }
}

/**
 * Launches Nightjar through Steam's own shortcut runner so gamescope tracks and focuses it in
 * Game Mode, using only Decky's dedicated `managed_app_id` without modifying user shortcuts.
 */
export async function launchViaSteamShortcut(
  spec: SteamLaunchSpecResponse,
  saveManagedId: (appId: number) => Promise<void>,
): Promise<SteamLaunchResult> {
  const run = launchQueue.then(() =>
    launchViaSteamShortcutSerialized(spec, saveManagedId),
  );
  launchQueue = run.then(
    () => undefined,
    () => undefined,
  );
  return run;
}
