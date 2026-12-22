/** Typed Decky `@decky/api` RPC wrappers for `main.py`. */

import { callable } from "@decky/api";
import type {
  FlatpakUpdateApplyResponse,
  FlatpakUpdateCheckResponse,
  HostsResponse,
  LaunchResponse,
  ManagedShortcutSaveResponse,
  PluginStatusResponse,
  SteamLaunchSpecResponse,
  WakeResponse,
} from "./types";

export const getStatus = callable<[], PluginStatusResponse>("get_status");

export const getHosts = callable<[], HostsResponse>("get_hosts");

export const wakeHost = callable<[hostId: string], WakeResponse>("wake_host");

export const launchHost = callable<
  [hostId?: string | null, appName?: string | null],
  LaunchResponse
>("launch_host");

export const resumeGame = callable<
  [hostId: string, appName?: string | null],
  LaunchResponse
>("resume_game");

export const checkFlatpakUpdate = callable<[], FlatpakUpdateCheckResponse>(
  "check_flatpak_update",
);

export const applyFlatpakUpdate = callable<[], FlatpakUpdateApplyResponse>(
  "apply_flatpak_update",
);

export const getLaunchSpec = callable<
  [hostId?: string | null, appName?: string | null, resume?: boolean],
  SteamLaunchSpecResponse
>("get_launch_spec");

export const setManagedShortcutId = callable<
  [appId: number | null],
  ManagedShortcutSaveResponse
>("set_managed_shortcut_id");
