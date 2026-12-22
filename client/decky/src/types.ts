/** Shared backend response types returned by Nightjar's Decky Python plugin. */

export interface CachedAppInfo {
  id: number;
  name: string;
  uuid: string;
  running: boolean;
}

export interface HostStatus {
  unique_id: string;
  cli_ref: string;
  name: string;
  host_name: string;
  address: string;
  online: boolean;
  paired: boolean;
  can_wake: boolean;
  running_app_id: number;
  running_app_name: string | null;
  running_app_ref: string | null;
  transport: "https" | "http" | "offline" | "none";
  app_version: string | null;
  apps: CachedAppInfo[];
  error: string | null;
}

export interface FlatpakInfo {
  installed: boolean;
  app_id: string;
  version: string | null;
  branch: string | null;
  origin: string | null;
  installation: "user" | "system" | null;
  commit: string | null;
  error: string | null;
}

export interface PluginStatusResponse {
  config_dir: string | null;
  config_source: "env" | "flatpak" | "native" | "none";
  has_identity: boolean;
  total_hosts: number;
  flatpak: FlatpakInfo;
  hosts: HostStatus[];
}

export interface HostsResponse {
  config_dir: string | null;
  config_source: "env" | "flatpak" | "native" | "none";
  total_hosts: number;
  hosts: HostStatus[];
}

export interface WakeResponse {
  ok: boolean;
  macs: string[];
  packets_sent: number;
  error: string | null;
}

export interface LaunchResponse {
  ok: boolean;
  pid: number | null;
  argv: string[];
  command: string;
  resumed_directly?: boolean;
  error: string | null;
}

export interface FlatpakUpdateCheckResponse {
  checked: boolean;
  installed: boolean;
  update_available: boolean;
  current_version: string | null;
  available_version: string | null;
  available_commit?: string | null;
  branch: string | null;
  installation: "user" | "system" | null;
  origin: string | null;
  error: string | null;
}

export interface FlatpakUpdateApplyResponse {
  ok: boolean;
  updated: boolean;
  version: string | null;
  message: string | null;
  error: string | null;
}

export interface SteamLaunchSpecResponse {
  ok: boolean;
  shortcut_name: string;
  exe: string;
  start_dir: string;
  launch_options: string;
  argv: string[];
  command: string;
  managed_app_id: number | null;
  host: string | null;
  app: string | null;
  resumed_directly?: boolean;
  error: string | null;
}

export interface ManagedShortcutSaveResponse {
  ok: boolean;
  app_id: number | null;
}
