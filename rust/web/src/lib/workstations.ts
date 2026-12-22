// Workstations setup, isolation readiness checks, resource profile preference and per-device grants.
// Uses the console's authenticated same-origin JSON + CSRF protocol; never auto-replays 409 conflicts.
import { neutral } from './neutral';

export type WorkstationCheckState = 'pass' | 'blocked' | 'unknown' | 'pending';

export interface WorkstationRepairAction {
  id: string;
  label: string;
  summary: string;
  requires_elevation?: boolean;
  requires_restart?: boolean;
  requires_sign_out?: boolean;
  automated?: boolean;
}

export interface WorkstationCheck {
  id: string;
  state: WorkstationCheckState;
  title: string;
  detail: string;
  repair?: WorkstationRepairAction;
}

export type WorkstationProfile = 'balanced' | 'protect_local_gaming' | 'workstation_priority' | 'custom';

export interface WorkstationCustomProfile {
  cpu_percent: number | null;
  bandwidth_mbps: number | null;
  max_fps: number | null;
  gpu_limit_percent: number | null;
}

export interface WorkstationLimitRange {
  min: number;
  max: number;
  step: number;
  default?: number;
}

export interface WorkstationProfileCapabilities {
  cpu_percent: WorkstationLimitRange | null;
  bandwidth_mbps: WorkstationLimitRange | null;
  max_fps: WorkstationLimitRange | null;
  gpu_limit_percent: WorkstationLimitRange | null;
  gpu_limit_supported: boolean;
  gpu_limit_reason?: string | null;
}

export type WorkstationIdleMode = 'preserve' | 'auto_detach' | 'idle_timeout';

export interface WorkstationIdlePolicy {
  mode: WorkstationIdleMode;
  timeout_minutes: number | null;
  disconnect_on_lock: boolean;
}

export type WorkstationSessionPhase =
  | 'idle'
  | 'checking'
  | 'starting'
  | 'active'
  | 'detached'
  | 'blocked'
  | 'ending';

export type WorkstationPresentationMode = 'desktop' | 'apps' | 'single_app';

export interface WorkstationSessionMember {
  id: string;
  device_id?: string;
  name: string;
  role: 'controller' | 'viewer';
  path: WorkstationEventPath;
  connected_at_ms?: number;
  presentation?: WorkstationPresentationMode;
  presentation_label?: string | null;
}

export interface WorkstationTelemetryMetric {
  value: number | null;
  unit: string;
  scope: string;
  limit?: number | null;
  detail?: string | null;
}

export interface WorkstationTelemetry {
  sampled_at_ms?: number;
  cpu?: WorkstationTelemetryMetric | null;
  gpu?: WorkstationTelemetryMetric | null;
  vram?: WorkstationTelemetryMetric | null;
  ram?: WorkstationTelemetryMetric | null;
  bandwidth?: WorkstationTelemetryMetric | null;
  throttled?: boolean;
  throttle_reason?: string | null;
}

export interface WorkstationAgentAction {
  timestamp_ms: number;
  tool: string;
  summary: string;
  outcome: string;
}

export interface WorkstationAgentState {
  active: boolean;
  paused: boolean;
  awaiting_approval?: boolean;
  pending_request_id?: string | null;
  killed?: boolean;
  hotkey: string;
  takeover_hotkey_registered?: boolean;
  cooldown_remaining_ms?: number;
  recent_actions: WorkstationAgentAction[];
}

export interface WorkstationSession {
  generation: number;
  phase: WorkstationSessionPhase;
  started_at_ms?: number;
  presentation: WorkstationPresentationMode;
  presentation_label?: string | null;
  controller: WorkstationSessionMember | null;
  viewers: WorkstationSessionMember[];
  affected_apps: string[];
  block_reason?: string | null;
  telemetry?: WorkstationTelemetry | null;
  agent?: WorkstationAgentState | null;
}

export interface WorkstationProcess {
  pid: number;
  start_time_ms: number;
  name: string;
  title?: string | null;
  cpu_percent?: number | null;
  memory_mib?: number | null;
  protected?: boolean;
}

export interface WorkstationDisplay {
  id: string;
  label: string;
  width: number;
  height: number;
  refresh_hz?: number | null;
  scale_percent?: number | null;
  orientation?: 'landscape' | 'portrait' | 'landscape_flipped' | 'portrait_flipped';
  primary: boolean;
  virtual?: boolean;
}

export type WorkstationPeripheralClass =
  | 'playback'
  | 'microphone'
  | 'webcam'
  | 'printer'
  | 'usb'
  | 'tablet'
  | 'security_key';

export interface WorkstationPeripheral {
  id: string;
  kind: WorkstationPeripheralClass;
  label: string;
  device_id?: string;
  device_name?: string | null;
  active: boolean;
  direction?: 'input' | 'output' | 'bidirectional' | null;
}

export type WorkstationOverviewReadiness =
  | 'ready'
  | 'needs_setup'
  | 'blocked'
  | 'needs_repair'
  | 'unavailable';

export interface WorkstationOverviewSummary {
  enabled: boolean;
  readiness: WorkstationOverviewReadiness;
  phase?: WorkstationSessionPhase;
  controller?: string | null;
  viewers: string[];
  viewer_count: number;
  next_action?: {
    label: string;
    detail?: string;
    href?: string;
  } | null;
  emergency?: 'disconnecting' | 'approval_required' | null;
  agent?: WorkstationAgentState | null;
}

export interface WorkstationGrant {
  view: boolean;
  control: boolean;
  wan: boolean;
  terminal: boolean;
  clipboard_read: boolean;
  clipboard_write: boolean;
  files_read: boolean;
  files_write: boolean;
  playback: boolean;
  microphone: boolean;
  webcam: boolean;
  printer: boolean;
  usb: boolean;
  tablet: boolean;
  security_key: boolean;
  notifications: boolean;
  require_approval: boolean;
}

export type GrantKey = keyof WorkstationGrant;

export interface WorkstationDevice {
  id: string;
  name: string;
  enabled: boolean;
  grant: WorkstationGrant;
}

export type WorkstationEventKind =
  | 'started'
  | 'resumed'
  | 'handoff'
  | 'viewer_joined'
  | 'declined'
  | 'cancelled'
  | 'expired'
  | 'failed'
  | 'access_saved'
  | 'revoked'
  | 'revoked_all'
  | 'emergency_disconnect';

export type WorkstationEventPath = 'lan' | 'wan' | null;

export interface WorkstationEvent {
  at_ms: number;
  kind: WorkstationEventKind | 'unknown';
  path: WorkstationEventPath;
  device: string | null;
}

export interface WorkstationAccess {
  revision: number;
  profile: WorkstationProfile;
  custom_profile?: WorkstationCustomProfile;
  idle_policy?: WorkstationIdlePolicy;
  devices: WorkstationDevice[];
  activity?: WorkstationEvent[];
  emergency?: 'disconnecting' | 'approval_required';
}

export type WorkstationSetupState =
  | 'unconfigured'
  | 'checking'
  | 'starting'
  | 'repairing'
  | 'ready'
  | 'blocked'
  | 'needs_restart'
  | 'needs_sign_out';

export type WorkstationPresentationDefault = 'apps' | 'desktop';

export interface WorkstationApprovedApp {
  id: number;
  name: string;
  path: string;
  /** Present when the host returned a u64 ID exceeding Number.MAX_SAFE_INTEGER (H12). */
  unsafe_id?: string;
}

export interface WorkstationSharedFolder {
  id: number;
  name: string;
  path: string;
  read_only: boolean;
  /** Present when the host returned a u64 ID exceeding Number.MAX_SAFE_INTEGER (H12). */
  unsafe_id?: string;
}

export interface WorkstationProvisioning {
  enabled: boolean;
  port: number;
  playback: boolean;
  microphone: boolean;
  presentation_default: WorkstationPresentationDefault;
  applications: WorkstationApprovedApp[];
  shared_folders: WorkstationSharedFolder[];
  /** True when any host-returned application or shared folder ID exceeded 53-bit JS precision. */
  has_unsafe_ids?: boolean;
}

export interface HostPortReservations {
  basePort: number;
  spanStart: number;
  spanEnd: number;
  extraPorts: number[];
}

export interface ManualRepairGuidance {
  note: string;
  actionLabel: string;
  opensSetup: boolean;
}

export interface WorkstationCapabilities {
  security_key: boolean;
  wheel_input: boolean;
  pen_input: boolean;
  clipboard_image: boolean;
  files_download: boolean;
  multi_app: boolean;
  microphone: boolean;
  desktop_presentation: boolean;
}

export interface WorkstationStatus {
  enabled: boolean;
  background_mode?: 'workstation' | 'coop_helper' | 'invalid';
  checks: WorkstationCheck[];
  access: WorkstationAccess;
  capabilities?: WorkstationCapabilities;
  provisioning?: WorkstationProvisioning;
  /** Optional optimistic concurrency revision returned by hosts supporting provisioning revision checks (H12). */
  provisioning_revision?: number;
  /** Effective host port reservations derived from host config (M1). */
  port_reservations?: HostPortReservations;
  setup_state?: WorkstationSetupState;
  setup_message?: string;
  profile_capabilities?: WorkstationProfileCapabilities;
  session?: WorkstationSession | null;
  agent?: WorkstationAgentState | null;
  processes?: WorkstationProcess[];
  displays?: WorkstationDisplay[];
  peripherals?: WorkstationPeripheral[];
  repair?: WorkstationRepairAction | null;
}

export interface WorkstationActionReply {
  status?: WorkstationStatus;
  access?: WorkstationAccess;
  message?: string;
  requires_sign_out?: boolean;
  requires_restart?: boolean;
}

export interface ProvisioningValidation {
  valid: boolean;
  port?: string;
  microphone?: string;
  presentation?: string;
  policySize?: string;
  unsafeIds?: string;
  applicationsBanner?: string;
  applicationErrors: Record<number, { name?: string; path?: string }>;
  sharedFoldersBanner?: string;
  sharedFolderErrors: Record<number, { name?: string; path?: string }>;
  summary: string[];
}

export type WorkstationsCall = <T>(
  method: 'GET' | 'POST',
  path: string,
  body?: unknown,
  timeout?: number,
) => Promise<T>;

/** Every boolean field on a WorkstationGrant in canonical order. */
export const GRANT_KEYS: readonly GrantKey[] = [
  'view',
  'control',
  'wan',
  'terminal',
  'clipboard_read',
  'clipboard_write',
  'files_read',
  'files_write',
  'playback',
  'microphone',
  'webcam',
  'printer',
  'usb',
  'tablet',
  'security_key',
  'notifications',
  'require_approval',
] as const;

/** Optional data, peripheral and terminal rights that require `control` (and therefore `view`). */
export const CONTROL_DEPENDENT_KEYS: readonly GrantKey[] = [
  'terminal',
  'clipboard_read',
  'clipboard_write',
  'files_read',
  'files_write',
  'playback',
  'microphone',
  'webcam',
  'printer',
  'usb',
  'tablet',
  'security_key',
  'notifications',
] as const;

/** Rights that require `view` and remain available in view-only mode without `control`. */
export const VIEW_ONLY_OPTION_KEYS: readonly GrantKey[] = ['wan', 'require_approval'] as const;

/** Newly granting any of these requires explicit confirmation before saving. */
export const SENSITIVE_GRANT_KEYS: readonly GrantKey[] = [
  'wan',
  'terminal',
  'clipboard_read',
  'clipboard_write',
  'files_read',
  'files_write',
  'microphone',
  'webcam',
  'usb',
  'security_key',
] as const;

const CONTROL_DEPENDENT_SET = new Set<GrantKey>(CONTROL_DEPENDENT_KEYS);
const SENSITIVE_SET = new Set<GrantKey>(SENSITIVE_GRANT_KEYS);

export const EMPTY_GRANT: Readonly<WorkstationGrant> = Object.freeze({
  view: false,
  control: false,
  wan: false,
  terminal: false,
  clipboard_read: false,
  clipboard_write: false,
  files_read: false,
  files_write: false,
  playback: false,
  microphone: false,
  webcam: false,
  printer: false,
  usb: false,
  tablet: false,
  security_key: false,
  notifications: false,
  require_approval: false,
});

export interface GrantMeta {
  key: GrantKey;
  label: string;
  hint: string;
  group: 'access' | 'data' | 'peripherals' | 'system';
  requires: 'none' | 'view' | 'control';
  sensitive?: 'internet' | 'sensitive';
  confirmReason?: string;
}

export const GRANT_META: Readonly<Record<GrantKey, GrantMeta>> = {
  view: {
    key: 'view',
    label: 'View workstation',
    hint: 'See the workstation desktop or explicitly shared windows.',
    group: 'access',
    requires: 'none',
  },
  control: {
    key: 'control',
    label: 'Control workstation',
    hint: 'Use keyboard, mouse and applications in the workstation. Requires View workstation.',
    group: 'access',
    requires: 'view',
  },
  wan: {
    key: 'wan',
    label: 'Allow over the internet',
    hint: 'Let this device connect outside your local network. Works for view-only or control.',
    group: 'access',
    requires: 'view',
    sensitive: 'internet',
    confirmReason: 'Allows this device to reach the workstation from outside your local network.',
  },
  require_approval: {
    key: 'require_approval',
    label: 'Require approval at this PC',
    hint: 'Ask for confirmation on this PC before this device attaches. Works for view-only or control.',
    group: 'access',
    requires: 'view',
  },
  clipboard_read: {
    key: 'clipboard_read',
    label: 'Read clipboard',
    hint: 'Read text, images and files copied inside the workstation.',
    group: 'data',
    requires: 'control',
    sensitive: 'sensitive',
    confirmReason: 'Lets this device read clipboard contents from your signed-in Windows account.',
  },
  clipboard_write: {
    key: 'clipboard_write',
    label: 'Write clipboard',
    hint: 'Paste text, images and files from this device into the workstation.',
    group: 'data',
    requires: 'control',
    sensitive: 'sensitive',
    confirmReason: 'Lets this device send clipboard text and files into the workstation.',
  },
  files_read: {
    key: 'files_read',
    label: 'Read files',
    hint: 'Browse and download files accessible to your signed-in Windows account.',
    group: 'data',
    requires: 'control',
    sensitive: 'sensitive',
    confirmReason: 'Lets this device browse and download files from your Windows account.',
  },
  files_write: {
    key: 'files_write',
    label: 'Write files',
    hint: 'Upload, modify and delete files accessible to your signed-in Windows account.',
    group: 'data',
    requires: 'control',
    sensitive: 'sensitive',
    confirmReason: 'Lets this device upload, modify or delete files under your Windows account.',
  },
  notifications: {
    key: 'notifications',
    label: 'Forward notifications',
    hint: 'Show workstation application notifications on this device.',
    group: 'data',
    requires: 'control',
  },
  playback: {
    key: 'playback',
    label: 'Audio playback',
    hint: 'Receive the workstation audio mix on this device.',
    group: 'peripherals',
    requires: 'control',
  },
  microphone: {
    key: 'microphone',
    label: 'Microphone',
    hint: 'Forward this device’s microphone into the workstation.',
    group: 'peripherals',
    requires: 'control',
    sensitive: 'sensitive',
    confirmReason: 'Forwards live microphone audio from this device into the workstation.',
  },
  webcam: {
    key: 'webcam',
    label: 'Webcam',
    hint: 'Forward this device’s camera into the workstation.',
    group: 'peripherals',
    requires: 'control',
    sensitive: 'sensitive',
    confirmReason: 'Forwards camera video from this device into the workstation.',
  },
  printer: {
    key: 'printer',
    label: 'Printer',
    hint: 'Forward workstation print jobs to this device’s printers.',
    group: 'peripherals',
    requires: 'control',
  },
  usb: {
    key: 'usb',
    label: 'Approved USB devices',
    hint: 'Attach explicitly approved USB devices from this device to the workstation.',
    group: 'peripherals',
    requires: 'control',
    sensitive: 'sensitive',
    confirmReason: 'Allows forwarding approved USB hardware from this device into the workstation.',
  },
  tablet: {
    key: 'tablet',
    label: 'Drawing tablet and pen',
    hint: 'Forward pen pressure, tilt and drawing tablet input.',
    group: 'peripherals',
    requires: 'control',
  },
  security_key: {
    key: 'security_key',
    label: 'Security keys (WebAuthn)',
    hint: 'Use a remote security key or passkey inside the workstation. Controller-only and separate from USB forwarding.',
    group: 'peripherals',
    requires: 'control',
    sensitive: 'sensitive',
    confirmReason: 'Allows this device to answer security key and passkey requests from workstation apps.',
  },
  terminal: {
    key: 'terminal',
    label: 'Integrated terminal',
    hint: 'Open a workstation shell under your signed-in Windows account.',
    group: 'system',
    requires: 'control',
    sensitive: 'sensitive',
    confirmReason: 'Grants shell command access under your signed-in Windows account.',
  },
};

export interface GrantGroup {
  id: 'access' | 'data' | 'peripherals' | 'system';
  title: string;
  description: string;
  keys: readonly GrantKey[];
}

export const GRANT_GROUPS: readonly GrantGroup[] = [
  {
    id: 'access',
    title: 'Session access',
    description: 'View-only devices can also use internet access and local approval without taking control.',
    keys: ['view', 'control', 'wan', 'require_approval'],
  },
  {
    id: 'data',
    title: 'Data and notifications',
    description: 'Available only when Control workstation is granted.',
    keys: ['clipboard_read', 'clipboard_write', 'files_read', 'files_write', 'notifications'],
  },
  {
    id: 'peripherals',
    title: 'Audio and peripherals',
    description: 'Each peripheral class is granted separately and requires Control workstation.',
    keys: ['playback', 'microphone', 'webcam', 'printer', 'usb', 'tablet', 'security_key'],
  },
  {
    id: 'system',
    title: 'Shell access',
    description: 'Separate from desktop control; runs as the signed-in user, never as the host service.',
    keys: ['terminal'],
  },
] as const;

export interface ProfileOption {
  id: WorkstationProfile;
  label: string;
  hint: string;
  recommended?: boolean;
}

export const PROFILE_OPTIONS: readonly ProfileOption[] = [
  {
    id: 'balanced',
    label: 'Balanced',
    hint: 'Balances workstation responsiveness with local gaming and scales back workstation capture under contention.',
    recommended: true,
  },
  {
    id: 'protect_local_gaming',
    label: 'Protect local gaming',
    hint: 'Prioritizes frame pacing and GPU headroom for games running locally at this PC.',
  },
  {
    id: 'workstation_priority',
    label: 'Workstation priority',
    hint: 'Prioritizes crisp desktop text, input responsiveness and workstation capture consistency.',
  },
  {
    id: 'custom',
    label: 'Custom',
    hint: 'Set explicit workstation CPU, bandwidth, frame rate and supported GPU limits without affecting local games.',
  },
] as const;

export const DEFAULT_CUSTOM_PROFILE: Readonly<WorkstationCustomProfile> = Object.freeze({
  cpu_percent: null,
  bandwidth_mbps: null,
  max_fps: null,
  gpu_limit_percent: null,
});

export const DEFAULT_PROFILE_CAPABILITIES: Readonly<WorkstationProfileCapabilities> = Object.freeze({
  cpu_percent: Object.freeze({ min: 15, max: 100, step: 5, default: 60 }),
  bandwidth_mbps: Object.freeze({ min: 5, max: 150, step: 5, default: 30 }),
  max_fps: Object.freeze({ min: 15, max: 120, step: 5, default: 60 }),
  gpu_limit_percent: null,
  gpu_limit_supported: false,
  gpu_limit_reason: 'This host does not report a workstation-scoped GPU limit control. Global game limiters are never applied.',
});

export const DEFAULT_IDLE_POLICY: Readonly<WorkstationIdlePolicy> = Object.freeze({
  mode: 'preserve',
  timeout_minutes: null,
  disconnect_on_lock: false,
});

export const IDLE_MODE_OPTIONS: readonly {
  id: WorkstationIdleMode;
  label: string;
  hint: string;
  recommended?: boolean;
}[] = [
  {
    id: 'preserve',
    label: 'Preserve indefinitely',
    hint: 'Keep applications, window layout and background jobs running after the last device disconnects.',
    recommended: true,
  },
  {
    id: 'auto_detach',
    label: 'Auto-detach idle attachments',
    hint: 'Disconnect idle remote viewers and controllers after a timeout while keeping workstation apps running.',
  },
  {
    id: 'idle_timeout',
    label: 'End workstation after idle timeout',
    hint: 'Sign out after the last device disconnects and the timer runs out. Reconnecting stops the timer. Unsaved work may be lost.',
  },
] as const;

export const PERIPHERAL_CLASS_LABELS: Readonly<Record<WorkstationPeripheralClass, string>> = {
  playback: 'Audio playback',
  microphone: 'Microphone',
  webcam: 'Webcam',
  printer: 'Printer',
  usb: 'USB device',
  tablet: 'Drawing tablet',
  security_key: 'Security key',
};

export const DEFAULT_WORK_PORT = 55421;
export const DEFAULT_HOST_BASE_PORT = 47989;
export const HOST_PORT_SPAN_START = 47984;
export const HOST_PORT_SPAN_END = 48010;
export const RDP_DEFAULT_PORT = 3389;
export const MAX_WORKSTATION_POLICY_BYTES = 64 * 1024;
export const MAX_WORKSTATION_APPLICATIONS = 32;
export const MAX_WORKSTATION_SHARED_FOLDERS = 32;
export const MAX_WORKSTATION_NAME_BYTES = 128;
export const MAX_WORKSTATION_SEGMENT_BYTES = 255;
export const MAX_WORKSTATION_PATH_BYTES = 1024;

export const DEFAULT_HOST_PORT_RESERVATIONS: Readonly<HostPortReservations> = Object.freeze({
  basePort: DEFAULT_HOST_BASE_PORT,
  spanStart: HOST_PORT_SPAN_START,
  spanEnd: HOST_PORT_SPAN_END,
  extraPorts: [RDP_DEFAULT_PORT],
});

export const DEFAULT_WORKSTATION_CAPABILITIES: Readonly<WorkstationCapabilities> = Object.freeze({
  security_key: false,
  wheel_input: false,
  pen_input: false,
  clipboard_image: false,
  files_download: false,
  multi_app: false,
  microphone: false,
  desktop_presentation: false,
});

export const DEFAULT_WORKSTATION_PROVISIONING: Readonly<WorkstationProvisioning> = Object.freeze({
  enabled: false,
  port: DEFAULT_WORK_PORT,
  playback: false,
  microphone: false,
  presentation_default: 'apps',
  applications: [],
  shared_folders: [],
});

const VALID_SETUP_STATES = new Set<string>([
  'unconfigured',
  'checking',
  'starting',
  'repairing',
  'ready',
  'blocked',
  'needs_restart',
  'needs_sign_out',
]);
const VALID_PRESENTATION_DEFAULTS = new Set<string>(['apps', 'desktop']);

const VALID_PROFILES = new Set<string>(PROFILE_OPTIONS.map((option) => option.id));
const VALID_CHECK_STATES = new Set<string>(['pass', 'blocked', 'unknown', 'pending']);
const VALID_IDLE_MODES = new Set<string>(['preserve', 'auto_detach', 'idle_timeout']);
const VALID_SESSION_PHASES = new Set<string>(['idle', 'checking', 'starting', 'active', 'detached', 'blocked', 'ending']);
const VALID_PRESENTATIONS = new Set<string>(['desktop', 'apps', 'single_app']);
const VALID_PERIPHERAL_CLASSES = new Set<string>(Object.keys(PERIPHERAL_CLASS_LABELS));
const VALID_ORIENTATIONS = new Set<string>(['landscape', 'portrait', 'landscape_flipped', 'portrait_flipped']);
const VALID_OVERVIEW_READINESS = new Set<string>(['ready', 'needs_setup', 'blocked', 'needs_repair', 'unavailable']);

export const MAX_ACTIVITY_EVENTS = 32;
export const ACTIVITY_PREVIEW_LIMIT = 6;

type ActivityBadgeTone = 'neutral' | 'ok' | 'warn' | 'danger' | 'accent';

interface ActivityEventMeta {
  label: string;
  detail: string;
  tone: ActivityBadgeTone;
}

const UNKNOWN_EVENT_META: ActivityEventMeta = {
  label: 'Other activity',
  detail: 'Recorded workstation event.',
  tone: 'neutral',
};

const ACTIVITY_EVENT_META: Readonly<Record<WorkstationEventKind, ActivityEventMeta>> = {
  started: {
    label: 'Started',
    detail: 'Started a new workstation session.',
    tone: 'ok',
  },
  resumed: {
    label: 'Resumed',
    detail: 'Reconnected to the running workstation session.',
    tone: 'ok',
  },
  handoff: {
    label: 'Controller handoff',
    detail: 'Took control of the running workstation session.',
    tone: 'accent',
  },
  viewer_joined: {
    label: 'Viewer joined',
    detail: 'Joined the workstation session in view-only mode.',
    tone: 'accent',
  },
  declined: {
    label: 'Declined',
    detail: 'This PC declined the request or could not confirm approval.',
    tone: 'warn',
  },
  cancelled: {
    label: 'Cancelled',
    detail: 'The request was cancelled or interrupted.',
    tone: 'neutral',
  },
  expired: {
    label: 'Expired',
    detail: 'The request timed out before the connection was ready.',
    tone: 'warn',
  },
  failed: {
    label: 'Failed',
    detail: 'The device could not connect to the workstation.',
    tone: 'danger',
  },
  access_saved: {
    label: 'Access saved',
    detail: 'Saved workstation permissions for this device.',
    tone: 'neutral',
  },
  revoked: {
    label: 'Access revoked',
    detail: 'Removed saved workstation permissions for this device.',
    tone: 'warn',
  },
  emergency_disconnect: {
    label: 'Work disconnected at PC',
    detail: 'Everyone was disconnected. Saved permissions stayed the same.',
    tone: 'warn',
  },
  revoked_all: {
    label: 'All access revoked',
    detail: 'Removed saved workstation permissions for all devices.',
    tone: 'danger',
  },
};

const VALID_EVENT_KINDS = new Set(Object.keys(ACTIVITY_EVENT_META));

/** Return a complete WorkstationGrant with all 17 booleans and dependency invariants enforced. */
export function normalizeGrant(raw?: Partial<Record<GrantKey, unknown>> | null): WorkstationGrant {
  const view = raw?.view === true;
  if (!view) return { ...EMPTY_GRANT };

  const control = raw?.control === true;
  const wan = raw?.wan === true;
  const require_approval = raw?.require_approval === true;

  if (!control) {
    return {
      ...EMPTY_GRANT,
      view: true,
      wan,
      require_approval,
    };
  }

  return {
    view: true,
    control: true,
    wan,
    require_approval,
    terminal: raw?.terminal === true,
    clipboard_read: raw?.clipboard_read === true,
    clipboard_write: raw?.clipboard_write === true,
    files_read: raw?.files_read === true,
    files_write: raw?.files_write === true,
    playback: raw?.playback === true,
    microphone: raw?.microphone === true,
    webcam: raw?.webcam === true,
    printer: raw?.printer === true,
    usb: raw?.usb === true,
    tablet: raw?.tablet === true,
    security_key: raw?.security_key === true,
    notifications: raw?.notifications === true,
  };
}

/**
 * Toggle one grant field while enforcing prerequisites and clearing dependent grants on revocation.
 * Never silently enables a prerequisite (e.g. turning `control` on without `view` is a no-op).
 */
export function setGrantField(
  current: WorkstationGrant,
  key: GrantKey,
  nextValue: boolean,
): WorkstationGrant {
  const base = normalizeGrant(current);
  if (nextValue) {
    if (key === 'control' && !base.view) return base;
    if ((key === 'wan' || key === 'require_approval') && !base.view) return base;
    if (CONTROL_DEPENDENT_SET.has(key) && !base.control) return base;
    return normalizeGrant({ ...base, [key]: true });
  }
  return normalizeGrant({ ...base, [key]: false });
}

/**
 * Whether a user may toggle `key` on `device`'s draft form.
 * Disabled devices can never acquire rights they do not already hold on the host;
 * they may only revoke existing rights.
 */
export function canToggleGrantField(
  deviceEnabled: boolean,
  saved: WorkstationGrant,
  draft: WorkstationGrant,
  key: GrantKey,
): boolean {
  const normalizedDraft = normalizeGrant(draft);
  const normalizedSaved = normalizeGrant(saved);
  const currentlyOn = normalizedDraft[key];
  if (!deviceEnabled && key === 'require_approval' && normalizedSaved.require_approval && currentlyOn) return false;

  // Revoking a currently enabled field is always allowed.
  if (currentlyOn) return true;

  // Turning a field ON: disabled devices cannot acquire rights not already saved.
  if (!deviceEnabled && !normalizedSaved[key]) return false;

  // Enforce prerequisites for turning a field ON.
  if (key === 'view') return true;
  if (key === 'control' || key === 'wan' || key === 'require_approval') return normalizedDraft.view;
  if (CONTROL_DEPENDENT_SET.has(key)) return normalizedDraft.control;
  return false;
}

/** Whether `next` satisfies device-enabled rules (disabled devices cannot acquire new rights). */
export function grantAllowedForDevice(
  deviceEnabled: boolean,
  saved: WorkstationGrant,
  next: WorkstationGrant,
): boolean {
  const normalizedSaved = normalizeGrant(saved);
  const normalizedNext = normalizeGrant(next);
  if (deviceEnabled) return true;
  if (normalizedNext.view && normalizedSaved.require_approval && !normalizedNext.require_approval) return false;
  return GRANT_KEYS.every((key) => !normalizedNext[key] || normalizedSaved[key]);
}

export function grantsEqual(a: WorkstationGrant, b: WorkstationGrant): boolean {
  const left = normalizeGrant(a);
  const right = normalizeGrant(b);
  return GRANT_KEYS.every((key) => left[key] === right[key]);
}

export function hasAnyGrant(grant: WorkstationGrant): boolean {
  return normalizeGrant(grant).view;
}

export interface GrantDiff {
  approval: 'required' | 'unattended' | null;
  added: GrantKey[];
  removed: GrantKey[];
  sensitiveAdded: GrantKey[];
  internetAdded: boolean;
}

/** Compute exact added and removed rights between saved and draft grants. */
export function diffGrants(saved: WorkstationGrant, draft: WorkstationGrant): GrantDiff {
  const left = normalizeGrant(saved);
  const right = normalizeGrant(draft);
  const added: GrantKey[] = [];
  const removed: GrantKey[] = [];
  for (const key of GRANT_KEYS) {
    if (key === 'require_approval') continue;
    if (!left[key] && right[key]) added.push(key);
    else if (left[key] && !right[key]) removed.push(key);
  }
  const sensitiveAdded = added.filter((key) => SENSITIVE_SET.has(key));
  return {
    approval: right.view && (!left.view || left.require_approval !== right.require_approval)
      ? (right.require_approval ? 'required' : 'unattended')
      : null,
    added,
    removed,
    sensitiveAdded,
    internetAdded: added.includes('wan'),
  };
}

/** Whether saving this grant diff requires an explicit confirmation dialog. */
export function requiresGrantConfirmation(diff: GrantDiff): boolean {
  return diff.approval === 'unattended' || diff.sensitiveAdded.length > 0;
}

/** Human-friendly display name for a device, never exposing its raw id. */
export function deviceDisplayName(name: string): string {
  const trimmed = name.trim();
  return trimmed || 'Unnamed device';
}

/** Plain-language summary of a device's saved access level. */
export function grantAccessLevel(grant: WorkstationGrant): 'none' | 'view' | 'control' {
  const normalized = normalizeGrant(grant);
  if (!normalized.view) return 'none';
  return normalized.control ? 'control' : 'view';
}

const listFormat = new Intl.ListFormat('en', { style: 'long', type: 'conjunction' });

/** Concise plain-language summary of additional granted rights beyond base view/control. */
export function extraGrantSummary(grant: WorkstationGrant): string {
  const normalized = normalizeGrant(grant);
  const labels: string[] = [];
  for (const key of GRANT_KEYS) {
    if (GRANT_META[key].group === 'access') continue;
    if (normalized[key]) labels.push(GRANT_META[key].label);
  }
  if (labels.length === 0) return '';
  return listFormat.format(labels);
}

export function checkStateLabel(state: WorkstationCheckState): string {
  switch (state) {
    case 'pass':
      return 'Passed';
    case 'blocked':
      return 'Blocked';
    case 'pending':
      return 'Pending';
    case 'unknown':
    default:
      return 'Unknown';
  }
}

/**
 * Static, non-pulsing StatusPill status for each readiness check state.
 * Never uses `streaming` or `busy` so no streaming/activity animation appears.
 */
export function checkStatePill(state: WorkstationCheckState): 'ready' | 'error' | 'warning' | 'idle' {
  switch (state) {
    case 'pass':
      return 'ready';
    case 'blocked':
      return 'error';
    case 'pending':
      return 'warning';
    case 'unknown':
    default:
      return 'idle';
  }
}

export interface CheckSummary {
  total: number;
  pass: number;
  blocked: number;
  pending: number;
  unknown: number;
}

export function summarizeChecks(checks: readonly WorkstationCheck[]): CheckSummary {
  const summary: CheckSummary = { total: checks.length, pass: 0, blocked: 0, pending: 0, unknown: 0 };
  for (const check of checks) {
    if (check.state === 'pass') summary.pass += 1;
    else if (check.state === 'blocked') summary.blocked += 1;
    else if (check.state === 'pending') summary.pending += 1;
    else summary.unknown += 1;
  }
  return summary;
}

export function profileLabel(profile: WorkstationProfile): string {
  return PROFILE_OPTIONS.find((option) => option.id === profile)?.label ?? 'Balanced';
}

export function activityEventMeta(kind: string): ActivityEventMeta {
  if (VALID_EVENT_KINDS.has(kind)) {
    return ACTIVITY_EVENT_META[kind as WorkstationEventKind];
  }
  return UNKNOWN_EVENT_META;
}

export function activityPathMeta(
  path: WorkstationEventPath,
): { label: string; tone: 'neutral' | 'warn' } | null {
  if (path === 'lan') return { label: 'Local network', tone: 'neutral' };
  if (path === 'wan') return { label: 'Internet', tone: 'warn' };
  return null;
}

export function activityDeviceLabel(
  kind: string,
  device: string | null | undefined,
): string | null {
  if (kind === 'revoked_all' || kind === 'emergency_disconnect') return null;
  if (typeof device !== 'string') return 'Former device';
  const cleaned = neutral(device.trim()).trim();
  return cleaned || 'Former device';
}

const activityTimeFormat = new Intl.DateTimeFormat(undefined, {
  dateStyle: 'medium',
  timeStyle: 'short',
});

export function formatActivityTime(atMs: number): { label: string; iso: string | null } {
  if (typeof atMs !== 'number' || !Number.isFinite(atMs) || atMs <= 0) {
    return { label: 'Time unavailable', iso: null };
  }
  const date = new Date(atMs);
  if (Number.isNaN(date.getTime())) {
    return { label: 'Time unavailable', iso: null };
  }
  try {
    return {
      label: activityTimeFormat.format(date),
      iso: date.toISOString(),
    };
  } catch {
    return {
      label: date.toLocaleString(),
      iso: date.toISOString(),
    };
  }
}

export function normalizeActivityEvent(raw: unknown): WorkstationEvent | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const entry = raw as Record<string, unknown>;
  if (typeof entry.kind !== 'string' || !entry.kind.trim()) return null;
  const kind: WorkstationEventKind | 'unknown' = VALID_EVENT_KINDS.has(entry.kind)
    ? (entry.kind as WorkstationEventKind)
    : 'unknown';
  const at_ms =
    typeof entry.at_ms === 'number' && Number.isFinite(entry.at_ms) && entry.at_ms >= 0
      ? Math.trunc(entry.at_ms)
      : 0;
  if (kind === 'emergency_disconnect') return { at_ms, kind, device: null, path: null };
  const path: WorkstationEventPath = entry.path === 'lan' || entry.path === 'wan' ? entry.path : null;
  let device: string | null = null;
  if (kind !== 'revoked_all' && typeof entry.device === 'string') {
    const cleaned = neutral(entry.device.trim()).trim();
    device = cleaned || null;
  }
  return { at_ms, kind, path, device };
}

export function normalizeActivity(raw: unknown): WorkstationEvent[] | undefined {
  if (!Array.isArray(raw)) return undefined;
  const events: WorkstationEvent[] = [];
  const limit = Math.min(raw.length, MAX_ACTIVITY_EVENTS);
  for (let i = 0; i < limit; i += 1) {
    const normalized = normalizeActivityEvent(raw[i]);
    if (normalized) events.push(normalized);
  }
  return events;
}

function cleanBoundedInt(value: unknown, min: number, max: number): number | null {
  if (typeof value !== 'number' || !Number.isFinite(value)) return null;
  const rounded = Math.round(value);
  if (rounded < min || rounded > max) return null;
  return rounded;
}

function cleanPositiveNumber(value: unknown): number | null {
  if (typeof value !== 'number' || !Number.isFinite(value) || value < 0) return null;
  return value;
}

function normalizeLimitRange(raw: unknown): WorkstationLimitRange | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const entry = raw as Record<string, unknown>;
  if (typeof entry.min !== 'number' || typeof entry.max !== 'number') return null;
  if (!Number.isFinite(entry.min) || !Number.isFinite(entry.max) || entry.max < entry.min) return null;
  const step = typeof entry.step === 'number' && Number.isFinite(entry.step) && entry.step > 0 ? entry.step : 1;
  const range: WorkstationLimitRange = { min: entry.min, max: entry.max, step };
  if (typeof entry.default === 'number' && Number.isFinite(entry.default)) {
    range.default = Math.min(entry.max, Math.max(entry.min, entry.default));
  }
  return range;
}

export function normalizeCustomProfile(raw: unknown): WorkstationCustomProfile {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) {
    return { ...DEFAULT_CUSTOM_PROFILE };
  }
  const entry = raw as Record<string, unknown>;
  return {
    cpu_percent: cleanBoundedInt(entry.cpu_percent, 1, 100),
    bandwidth_mbps: cleanBoundedInt(entry.bandwidth_mbps, 1, 1000),
    max_fps: cleanBoundedInt(entry.max_fps, 5, 240),
    gpu_limit_percent: cleanBoundedInt(entry.gpu_limit_percent, 1, 100),
  };
}

export function customProfilesEqual(a?: WorkstationCustomProfile | null, b?: WorkstationCustomProfile | null): boolean {
  const left = normalizeCustomProfile(a);
  const right = normalizeCustomProfile(b);
  return (
    left.cpu_percent === right.cpu_percent &&
    left.bandwidth_mbps === right.bandwidth_mbps &&
    left.max_fps === right.max_fps &&
    left.gpu_limit_percent === right.gpu_limit_percent
  );
}

export function normalizeProfileCapabilities(raw: unknown): WorkstationProfileCapabilities | undefined {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return undefined;
  const entry = raw as Record<string, unknown>;
  const gpuRange = normalizeLimitRange(entry.gpu_limit_percent);
  const gpuSupported = entry.gpu_limit_supported === true && gpuRange !== null;
  return {
    cpu_percent: normalizeLimitRange(entry.cpu_percent),
    bandwidth_mbps: normalizeLimitRange(entry.bandwidth_mbps),
    max_fps: normalizeLimitRange(entry.max_fps),
    gpu_limit_percent: gpuSupported ? gpuRange : null,
    gpu_limit_supported: gpuSupported,
    gpu_limit_reason:
      typeof entry.gpu_limit_reason === 'string' && entry.gpu_limit_reason.trim()
        ? neutral(entry.gpu_limit_reason.trim())
        : null,
  };
}

export function normalizeIdlePolicy(raw: unknown): WorkstationIdlePolicy | undefined {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return undefined;
  const entry = raw as Record<string, unknown>;
  const mode: WorkstationIdleMode =
    typeof entry.mode === 'string' && VALID_IDLE_MODES.has(entry.mode)
      ? (entry.mode as WorkstationIdleMode)
      : 'preserve';
  const timeout_minutes =
    mode === 'preserve' ? null : cleanBoundedInt(entry.timeout_minutes, 1, 1440) ?? 30;
  return {
    mode,
    timeout_minutes,
    disconnect_on_lock: entry.disconnect_on_lock === true,
  };
}

export function idlePoliciesEqual(a?: WorkstationIdlePolicy | null, b?: WorkstationIdlePolicy | null): boolean {
  const left = normalizeIdlePolicy(a) ?? DEFAULT_IDLE_POLICY;
  const right = normalizeIdlePolicy(b) ?? DEFAULT_IDLE_POLICY;
  return (
    left.mode === right.mode &&
    left.timeout_minutes === right.timeout_minutes &&
    left.disconnect_on_lock === right.disconnect_on_lock
  );
}

export function idlePolicySummary(policy?: WorkstationIdlePolicy | null): string {
  const normalized = normalizeIdlePolicy(policy) ?? DEFAULT_IDLE_POLICY;
  const base =
    normalized.mode === 'preserve'
      ? 'Preserve indefinitely'
      : normalized.mode === 'auto_detach'
        ? `Auto-detach after ${normalized.timeout_minutes ?? 30} min`
        : `End after ${normalized.timeout_minutes ?? 30} min disconnected`;
  return normalized.disconnect_on_lock ? `${base} · Disconnect on lock` : base;
}

function normalizeRepairAction(raw: unknown): WorkstationRepairAction | undefined {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return undefined;
  const entry = raw as Record<string, unknown>;
  if (typeof entry.id !== 'string' || !entry.id.trim() || typeof entry.label !== 'string' || !entry.label.trim()) {
    return undefined;
  }
  const repair: WorkstationRepairAction = {
    id: entry.id.trim(),
    label: neutral(entry.label.trim()),
    summary: neutral(typeof entry.summary === 'string' ? entry.summary.trim() : ''),
    requires_elevation: entry.requires_elevation === true,
    requires_restart: entry.requires_restart === true,
    ...(entry.requires_sign_out === true ? { requires_sign_out: true } : {}),
    ...(typeof entry.automated === 'boolean' ? { automated: entry.automated } : {}),
  };
  return repair;
}

const utf8Encoder = new TextEncoder();

function utf8ByteLength(value: string): number {
  return utf8Encoder.encode(value).byteLength;
}

function hasControlChar(value: string): boolean {
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    if (code < 0x20 || (code >= 0x7f && code <= 0x9f)) return true;
  }
  return false;
}

const WINDOWS_RESERVED_NAMES = new Set([
  'CON', 'PRN', 'AUX', 'NUL', 'CLOCK$', 'CONIN$', 'CONOUT$',
]);

function isWindowsReservedName(segment: string): boolean {
  const stem = (segment.split('.')[0] ?? segment).replace(/ +$/, '').toUpperCase();
  if (WINDOWS_RESERVED_NAMES.has(stem)) return true;
  if (stem.startsWith('COM') || stem.startsWith('LPT')) {
    const suffix = stem.slice(3);
    return /^[0-9¹²³]$/.test(suffix);
  }
  return false;
}

function isSafePathSegment(segment: string): boolean {
  if (
    segment.length === 0 ||
    utf8ByteLength(segment) > MAX_WORKSTATION_SEGMENT_BYTES ||
    segment === '.' ||
    segment === '..' ||
    segment.endsWith('.') ||
    segment.endsWith(' ') ||
    /[\/\\:"<>|?*]/.test(segment) ||
    hasControlChar(segment)
  ) {
    return false;
  }
  return !isWindowsReservedName(segment);
}

/** ASCII-only lowercase conversion matching Rust `str::to_ascii_lowercase` (`setup.rs`). */
export function toAsciiLowerCase(value: string): string {
  let out = '';
  for (let i = 0; i < value.length; i += 1) {
    const code = value.charCodeAt(i);
    out += code >= 0x41 && code <= 0x5a ? String.fromCharCode(code + 32) : value[i]!;
  }
  return out;
}

/** Parse a strict base-10 non-negative integer port (`0..=65535`), rejecting trailing chars or decimals. */
export function parseStrictPort(raw: string): number | null {
  const trimmed = raw.trim();
  if (!/^\d+$/.test(trimmed)) return null;
  const parsed = Number(trimmed);
  if (!Number.isSafeInteger(parsed) || parsed < 0 || parsed > 65535) return null;
  return parsed;
}

/** True when `raw` looks like a bare Windows drive root such as `C:\` or `D:`. */
export function isDriveRootPath(raw: string): boolean {
  const trimmed = raw.trim();
  return /^[A-Za-z]:\\?$/.test(trimmed);
}

/** Build effective host port reservations from host status fields, matching `startup.rs::host_reserved_ports`. */
export function resolveHostPortReservations(raw?: Record<string, unknown> | null): HostPortReservations {
  let basePort = DEFAULT_HOST_BASE_PORT;
  let spanStart = HOST_PORT_SPAN_START;
  let spanEnd = HOST_PORT_SPAN_END;
  const extras = new Set<number>([RDP_DEFAULT_PORT]);

  const addValidPort = (val: unknown) => {
    if (typeof val === 'number' && Number.isSafeInteger(val) && val > 0 && val <= 65535) {
      extras.add(val);
    }
  };

  if (raw) {
    const baseCandidate = raw.host_base_port ?? raw.host_port ?? raw.port_base;
    if (typeof baseCandidate === 'number' && Number.isSafeInteger(baseCandidate) && baseCandidate > 0 && baseCandidate <= 65535) {
      basePort = baseCandidate;
      spanStart = Math.max(1, basePort - 5);
      spanEnd = Math.min(65535, basePort + 21);
    }
    const startCandidate = raw.host_port_span_start ?? raw.reserved_port_start;
    const endCandidate = raw.host_port_span_end ?? raw.reserved_port_end;
    if (
      typeof startCandidate === 'number' &&
      Number.isSafeInteger(startCandidate) &&
      startCandidate > 0 &&
      typeof endCandidate === 'number' &&
      Number.isSafeInteger(endCandidate) &&
      endCandidate >= startCandidate &&
      endCandidate <= 65535
    ) {
      spanStart = startCandidate;
      spanEnd = endCandidate;
    }
    addValidPort(raw.rdp_port);
    addValidPort(raw.dsu_server_port);
    addValidPort(raw.webrtc_port);
    addValidPort(raw.webrtc_media_port);
    const listCandidate = raw.reserved_ports ?? raw.host_ports;
    if (Array.isArray(listCandidate)) {
      for (const entry of listCandidate.slice(0, 128)) {
        addValidPort(entry);
      }
    }
    if (raw.port_reservations && typeof raw.port_reservations === 'object' && !Array.isArray(raw.port_reservations)) {
      const pr = raw.port_reservations as Record<string, unknown>;
      const prBase = pr.basePort ?? pr.base_port ?? pr.host_base_port;
      if (typeof prBase === 'number' && Number.isSafeInteger(prBase) && prBase > 0 && prBase <= 65535) {
        basePort = prBase;
        spanStart = Math.max(1, basePort - 5);
        spanEnd = Math.min(65535, basePort + 21);
      }
      const prStart = pr.spanStart ?? pr.span_start;
      const prEnd = pr.spanEnd ?? pr.span_end;
      if (
        typeof prStart === 'number' &&
        Number.isSafeInteger(prStart) &&
        prStart > 0 &&
        typeof prEnd === 'number' &&
        Number.isSafeInteger(prEnd) &&
        prEnd >= prStart &&
        prEnd <= 65535
      ) {
        spanStart = prStart;
        spanEnd = prEnd;
      }
      const prExtras = pr.extraPorts ?? pr.extra_ports ?? pr.reserved_ports;
      if (Array.isArray(prExtras)) {
        for (const entry of prExtras.slice(0, 128)) addValidPort(entry);
      }
    }
  }

  return {
    basePort,
    spanStart,
    spanEnd,
    extraPorts: Array.from(extras)
      .filter((port) => port < spanStart || port > spanEnd)
      .sort((a, b) => a - b),
  };
}

export function formatReservedPortsHint(
  reservations: HostPortReservations = DEFAULT_HOST_PORT_RESERVATIONS,
): string {
  const otherExtras = reservations.extraPorts.filter((p) => p !== RDP_DEFAULT_PORT);
  const hasRdp =
    reservations.extraPorts.includes(RDP_DEFAULT_PORT) ||
    (RDP_DEFAULT_PORT >= reservations.spanStart && RDP_DEFAULT_PORT <= reservations.spanEnd);
  const parts = [`ports ${reservations.spanStart}–${reservations.spanEnd}`];
  if (hasRdp) parts.push(`Windows RDP (${RDP_DEFAULT_PORT})`);
  if (otherExtras.length > 0) parts.push(`reserved host ports (${otherExtras.join(', ')})`);
  if (parts.length === 1) return `Avoid ${parts[0]}.`;
  if (parts.length === 2) return `Avoid ${parts[0]} and ${parts[1]}.`;
  return `Avoid ${parts[0]}, ${parts[1]}, and ${parts[2]}.`;
}

/** True when `port` collides with Rubylight's host/game-streaming or Windows RDP port reservations. */
export function isHostReservedPort(
  port: number,
  reservations: HostPortReservations = DEFAULT_HOST_PORT_RESERVATIONS,
): boolean {
  if (!Number.isInteger(port) || port <= 0) return false;
  if (port >= reservations.spanStart && port <= reservations.spanEnd) return true;
  return reservations.extraPorts.includes(port);
}

export function formatHostPortConflict(
  port: number,
  reservations: HostPortReservations = DEFAULT_HOST_PORT_RESERVATIONS,
): string {
  if (port === RDP_DEFAULT_PORT) {
    return `Port ${port} is reserved by Windows Remote Desktop (RDP). Choose another port such as ${DEFAULT_WORK_PORT}.`;
  }
  if (port >= reservations.spanStart && port <= reservations.spanEnd) {
    return `Port ${port} collides with Rubylight’s game streaming ports (${reservations.spanStart}–${reservations.spanEnd}). Choose another port such as ${DEFAULT_WORK_PORT}.`;
  }
  return `Port ${port} is already reserved by another Rubylight host service. Choose another port such as ${DEFAULT_WORK_PORT}.`;
}

const MAX_SAFE_BIGINT = BigInt(Number.MAX_SAFE_INTEGER);
const UNSAFE_U64_PREFIX = '__unsafe_u64__:';

/**
 * Parse raw JSON text from `/api/workstations`, tagging any `"id"` integer literal larger than
 * `Number.MAX_SAFE_INTEGER` before `JSON.parse` rounds it (H12).
 */
export function parseWorkstationsJson(text: string): unknown {
  if (!text) return undefined;
  let out = '';
  let i = 0;
  const len = text.length;
  let expectingValueAfterId = false;

  while (i < len) {
    const ch = text[i]!;
    if (ch === '"') {
      const start = i;
      i += 1;
      while (i < len) {
        const c = text[i]!;
        if (c === '\\') {
          i += 2;
        } else if (c === '"') {
          i += 1;
          break;
        } else {
          i += 1;
        }
      }
      const token = text.slice(start, i);
      out += token;
      // Check if this string is the property key `"id":`
      let look = i;
      while (look < len && (text[look] === ' ' || text[look] === '\t' || text[look] === '\r' || text[look] === '\n')) {
        look += 1;
      }
      expectingValueAfterId = token === '"id"' && text[look] === ':';
      continue;
    }

    if (expectingValueAfterId && ch >= '0' && ch <= '9') {
      const start = i;
      while (i < len && text[i]! >= '0' && text[i]! <= '9') i += 1;
      const numText = text.slice(start, i);
      const nextChar = text[i];
      const isPlainInteger = nextChar !== '.' && nextChar !== 'e' && nextChar !== 'E';
      if (isPlainInteger && numText.length >= 16) {
        try {
          if (BigInt(numText) > MAX_SAFE_BIGINT) {
            out += `"${UNSAFE_U64_PREFIX}${numText}"`;
            expectingValueAfterId = false;
            continue;
          }
        } catch {
          // Fall through to raw number.
        }
      }
      out += numText;
      expectingValueAfterId = false;
      continue;
    }

    if (expectingValueAfterId && ch !== ':' && ch !== ' ' && ch !== '\t' && ch !== '\r' && ch !== '\n') {
      expectingValueAfterId = false;
    }
    out += ch;
    i += 1;
  }

  return JSON.parse(out);
}

function parseProvisioningItemId(raw: unknown): { id: number; unsafeId?: string } | null {
  if (typeof raw === 'string') {
    const stripped = raw.startsWith(UNSAFE_U64_PREFIX) ? raw.slice(UNSAFE_U64_PREFIX.length) : raw.trim();
    if (/^\d+$/.test(stripped)) {
      try {
        const big = BigInt(stripped);
        if (big <= 0n) return null;
        if (big > MAX_SAFE_BIGINT) return { id: 0, unsafeId: stripped };
        return { id: Number(big) };
      } catch {
        return null;
      }
    }
    return null;
  }
  if (typeof raw === 'number' && Number.isFinite(raw) && raw > 0) {
    if (Number.isSafeInteger(raw)) return { id: raw };
    if (raw > Number.MAX_SAFE_INTEGER) return { id: 0, unsafeId: String(raw) };
  }
  return null;
}

/**
 * Validate a local canonical Windows drive path (`X:\<subdir>...`) matching
 * `rust/core/session/src/workstation/setup.rs::validate_windows_drive_path`.
 */
export function validateWindowsDrivePath(
  raw: string,
  requireExe: boolean,
): { ok: true } | { ok: false; reason: string } {
  if (!raw) {
    return {
      ok: false,
      reason: requireExe ? 'Enter a local Windows .exe path.' : 'Enter a local Windows folder path.',
    };
  }
  if (utf8ByteLength(raw) > MAX_WORKSTATION_PATH_BYTES || raw.length > MAX_WORKSTATION_PATH_BYTES) {
    return { ok: false, reason: `Path must be at most ${MAX_WORKSTATION_PATH_BYTES} characters.` };
  }
  if (raw.includes('\0')) {
    return { ok: false, reason: 'Path contains an invalid character.' };
  }
  if (raw.startsWith('\\\\')) {
    return { ok: false, reason: 'Network (UNC) and device paths are not allowed. Choose a local drive path.' };
  }
  if (raw.includes('/')) {
    return { ok: false, reason: 'Use Windows backslashes (\\) instead of forward slashes (/).' };
  }
  if (isDriveRootPath(raw)) {
    return {
      ok: false,
      reason: requireExe
        ? 'Enter a full path to an .exe file, not a drive root.'
        : 'Drive roots like C:\\ are blocked for safety. Pick a specific folder.',
    };
  }
  if (raw.length < 4 || !/^[A-Za-z]:\\/.test(raw)) {
    return {
      ok: false,
      reason: requireExe
        ? 'Use an absolute local Windows path such as C:\\Program Files\\App\\app.exe.'
        : 'Use an absolute local Windows folder path such as C:\\Users\\Name\\Work.',
    };
  }
  const components = raw.slice(3).split('\\');
  if (components.length === 0) {
    return { ok: false, reason: 'Pick a specific subfolder on a local drive.' };
  }
  for (const segment of components) {
    if (!isSafePathSegment(segment)) {
      return { ok: false, reason: 'Path contains an empty, relative (..), or invalid Windows folder or file name.' };
    }
  }
  if (requireExe) {
    const filename = components[components.length - 1] ?? '';
    const dot = filename.lastIndexOf('.');
    const stem = dot >= 0 ? filename.slice(0, dot) : '';
    const ext = dot >= 0 ? filename.slice(dot + 1) : '';
    if (!stem.trim() || ext.toLowerCase() !== 'exe') {
      return { ok: false, reason: 'Application path must point to a local Windows .exe executable.' };
    }
  }
  return { ok: true };
}

/** Derive a friendly display name from an executable path (e.g. `C:\...\Code.exe` -> `Code`). */
export function inferExeDisplayName(path: string): string {
  const trimmed = path.trim();
  const base = trimmed.split(/[\\/]/).pop() ?? '';
  const withoutExt = base.replace(/\.exe$/i, '').trim();
  return (withoutExt || base).slice(0, MAX_WORKSTATION_NAME_BYTES);
}

/** Derive a friendly folder name from a Windows path (e.g. `C:\Users\Alex\Work` -> `Work`). */
export function inferFolderDisplayName(path: string): string {
  const cleaned = path.trim().replace(/[\\/]+$/, '');
  const base = cleaned.split(/[\\/]/).pop() ?? '';
  return base.replace(/[\/\\:]/g, '').trim().slice(0, MAX_WORKSTATION_NAME_BYTES);
}

/** Extract a valid local Windows `.exe` path from a Rubylight Games/Apps `cmd` string, if present. */
export function extractLibraryExecutable(cmd?: string | null): string | null {
  if (typeof cmd !== 'string') return null;
  const trimmed = cmd.trim();
  if (!trimmed) return null;
  let candidate = '';
  if (trimmed.startsWith('"')) {
    const endQuote = trimmed.indexOf('"', 1);
    if (endQuote <= 1) return null;
    candidate = trimmed.slice(1, endQuote).trim();
  } else {
    const exeMatch = trimmed.match(/^([A-Za-z]:\\[^"]*?\.exe)(?:\s|$)/i);
    candidate = exeMatch?.[1] ?? trimmed;
  }
  return validateWindowsDrivePath(candidate, true).ok ? candidate : null;
}

export function normalizeCapabilities(raw: unknown): WorkstationCapabilities | undefined {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return undefined;
  const entry = raw as Record<string, unknown>;
  return {
    security_key: entry.security_key === true,
    wheel_input: entry.wheel_input === true,
    pen_input: entry.pen_input === true,
    clipboard_image: entry.clipboard_image === true,
    files_download: entry.files_download === true,
    multi_app: entry.multi_app === true,
    microphone: entry.microphone === true,
    desktop_presentation: entry.desktop_presentation === true,
  };
}

export function normalizeProvisioning(raw: unknown): WorkstationProvisioning | undefined {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return undefined;
  const entry = raw as Record<string, unknown>;
  const port =
    typeof entry.port === 'number' && Number.isSafeInteger(entry.port) && entry.port >= 0 && entry.port <= 65535
      ? entry.port
      : DEFAULT_WORK_PORT;
  const presentation_default: WorkstationPresentationDefault =
    typeof entry.presentation_default === 'string' && VALID_PRESENTATION_DEFAULTS.has(entry.presentation_default)
      ? (entry.presentation_default as WorkstationPresentationDefault)
      : 'apps';

  const applications: WorkstationApprovedApp[] = [];
  let hasUnsafeIds = false;
  let unsafeSeq = 0;
  if (Array.isArray(entry.applications)) {
    const seenIds = new Set<number>();
    const seenUnsafeIds = new Set<string>();
    for (const item of entry.applications.slice(0, MAX_WORKSTATION_APPLICATIONS)) {
      if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
      const app = item as Record<string, unknown>;
      const parsedId = parseProvisioningItemId(app.unsafe_id ?? app.id);
      const path = typeof app.path === 'string' ? app.path.trim() : '';
      if (!parsedId || !path) continue;
      let id = parsedId.id;
      if (parsedId.unsafeId) {
        if (seenUnsafeIds.has(parsedId.unsafeId)) continue;
        seenUnsafeIds.add(parsedId.unsafeId);
        hasUnsafeIds = true;
        id = -(++unsafeSeq);
      } else {
        if (seenIds.has(id)) continue;
        seenIds.add(id);
      }
      const name = typeof app.name === 'string' && app.name.trim() ? neutral(app.name.trim()) : inferExeDisplayName(path);
      applications.push({
        id,
        name,
        path,
        ...(parsedId.unsafeId ? { unsafe_id: parsedId.unsafeId } : {}),
      });
    }
  }

  const shared_folders: WorkstationSharedFolder[] = [];
  if (Array.isArray(entry.shared_folders)) {
    const seenIds = new Set<number>();
    const seenUnsafeIds = new Set<string>();
    for (const item of entry.shared_folders.slice(0, MAX_WORKSTATION_SHARED_FOLDERS)) {
      if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
      const folder = item as Record<string, unknown>;
      const parsedId = parseProvisioningItemId(folder.unsafe_id ?? folder.id);
      const path = typeof folder.path === 'string' ? folder.path.trim() : '';
      if (!parsedId || !path) continue;
      let id = parsedId.id;
      if (parsedId.unsafeId) {
        if (seenUnsafeIds.has(parsedId.unsafeId)) continue;
        seenUnsafeIds.add(parsedId.unsafeId);
        hasUnsafeIds = true;
        id = -(++unsafeSeq);
      } else {
        if (seenIds.has(id)) continue;
        seenIds.add(id);
      }
      const name =
        typeof folder.name === 'string' && folder.name.trim()
          ? neutral(folder.name.trim())
          : inferFolderDisplayName(path);
      shared_folders.push({
        id,
        name,
        path,
        read_only: folder.read_only === true,
        ...(parsedId.unsafeId ? { unsafe_id: parsedId.unsafeId } : {}),
      });
    }
  }

  return {
    enabled: entry.enabled === true,
    port,
    playback: entry.playback === true,
    microphone: entry.microphone === true,
    presentation_default,
    applications,
    shared_folders,
    ...(hasUnsafeIds || entry.has_unsafe_ids === true ? { has_unsafe_ids: true } : {}),
  };
}

export function cloneProvisioning(source?: WorkstationProvisioning | null): WorkstationProvisioning {
  const base = source ?? DEFAULT_WORKSTATION_PROVISIONING;
  const port =
    typeof base.port === 'number' && Number.isSafeInteger(base.port) && base.port >= 0 && base.port <= 65535
      ? base.port
      : DEFAULT_WORK_PORT;
  return {
    enabled: base.enabled,
    port,
    playback: base.playback,
    microphone: base.microphone,
    presentation_default: base.presentation_default,
    applications: base.applications.map((app) => ({ ...app })),
    shared_folders: base.shared_folders.map((folder) => ({ ...folder })),
    ...(base.has_unsafe_ids ? { has_unsafe_ids: true } : {}),
  };
}

export function serializeProvisioning(draft: WorkstationProvisioning): WorkstationProvisioning {
  const enabled = draft.enabled === true;
  const port =
    Number.isSafeInteger(draft.port) && draft.port >= 0 && draft.port <= 65535
      ? draft.port
      : DEFAULT_WORK_PORT;
  return {
    enabled,
    port,
    playback: draft.playback === true,
    microphone: draft.microphone === true,
    presentation_default: draft.presentation_default === 'desktop' ? 'desktop' : 'apps',
    applications: draft.applications.map((app) => ({
      id: app.id,
      name: app.name.trim(),
      path: app.path.trim(),
    })),
    shared_folders: draft.shared_folders.map((folder) => ({
      id: folder.id,
      name: folder.name.trim(),
      path: folder.path.trim(),
      read_only: folder.read_only === true,
    })),
  };
}

export function serializedProvisioningBytes(draft: WorkstationProvisioning): number {
  return utf8ByteLength(JSON.stringify(serializeProvisioning(draft), null, 2));
}

export function provisioningEqual(a?: WorkstationProvisioning | null, b?: WorkstationProvisioning | null): boolean {
  const left = serializeProvisioning(a ?? DEFAULT_WORKSTATION_PROVISIONING);
  const right = serializeProvisioning(b ?? DEFAULT_WORKSTATION_PROVISIONING);
  if (
    left.enabled !== right.enabled ||
    left.port !== right.port ||
    left.playback !== right.playback ||
    left.microphone !== right.microphone ||
    left.presentation_default !== right.presentation_default ||
    left.applications.length !== right.applications.length ||
    left.shared_folders.length !== right.shared_folders.length
  ) {
    return false;
  }
  for (let i = 0; i < left.applications.length; i += 1) {
    const la = left.applications[i];
    const ra = right.applications[i];
    if (!la || !ra || la.id !== ra.id || la.name !== ra.name || la.path !== ra.path) return false;
  }
  for (let i = 0; i < left.shared_folders.length; i += 1) {
    const lf = left.shared_folders[i];
    const rf = right.shared_folders[i];
    if (!lf || !rf || lf.id !== rf.id || lf.name !== rf.name || lf.path !== rf.path || lf.read_only !== rf.read_only) {
      return false;
    }
  }
  return true;
}

export function nextProvisioningId(items: readonly { id: number }[], floorId = 0): number {
  let max = Number.isSafeInteger(floorId) && floorId > 0 ? floorId : 0;
  for (const item of items) {
    if (Number.isSafeInteger(item.id) && item.id > max) max = item.id;
  }
  return max + 1;
}

export type ProvisioningIdKind = 'applications' | 'shared_folders';

// H12: Module-level monotonic ID high-water floor survives SetupPanel remounts
// so removed application/shared-folder IDs are never reused within the session.
const provisioningIdHighWater = new Map<ProvisioningIdKind, number>();

export function observeProvisioningIds(kind: ProvisioningIdKind, items: readonly { id: number }[]): number {
  let max = provisioningIdHighWater.get(kind) ?? 0;
  for (const item of items) {
    if (Number.isSafeInteger(item.id) && item.id > max) max = item.id;
  }
  provisioningIdHighWater.set(kind, max);
  return max;
}

export function allocateProvisioningId(
  kind: ProvisioningIdKind,
  items: readonly { id: number }[],
  floorId = 0,
): number {
  const highWater = observeProvisioningIds(kind, items);
  const next = nextProvisioningId(items, Math.max(highWater, floorId));
  provisioningIdHighWater.set(kind, next);
  return next;
}

export function resetProvisioningIdHighWater(): void {
  provisioningIdHighWater.clear();
}

/** Validate Workstation provisioning matching `setup.rs` rules with inline field-level errors. */
export function validateProvisioning(
  draft: WorkstationProvisioning,
  options: {
    desktopPresentationVerified?: boolean;
    targetEnabled?: boolean;
    microphoneSupported?: boolean;
    portReservations?: HostPortReservations;
    portText?: string;
  } = {},
): ProvisioningValidation {
  const enabled = options.targetEnabled ?? draft.enabled;
  const desktopVerified = options.desktopPresentationVerified === true;
  const reservations = options.portReservations ?? DEFAULT_HOST_PORT_RESERVATIONS;
  const applicationErrors: Record<number, { name?: string; path?: string }> = {};
  const sharedFolderErrors: Record<number, { name?: string; path?: string }> = {};
  const summary: string[] = [];
  let portError: string | undefined;
  let microphoneError: string | undefined;
  let presentationError: string | undefined;
  let policySizeError: string | undefined;
  let unsafeIdsError: string | undefined;
  let applicationsBanner: string | undefined;
  let sharedFoldersBanner: string | undefined;

  const hasUnsafeIds =
    draft.has_unsafe_ids === true ||
    draft.applications.some((app) => Boolean(app.unsafe_id)) ||
    draft.shared_folders.some((folder) => Boolean(folder.unsafe_id));
  if (hasUnsafeIds) {
    unsafeIdsError =
      'Saved Workstation provisioning contains an ID outside JavaScript’s safe integer range. Update the host configuration directly before saving from the browser.';
    summary.push(unsafeIdsError);
  }

  const parsedPortText = options.portText !== undefined ? parseStrictPort(options.portText) : undefined;
  const portValue = parsedPortText === undefined ? draft.port : parsedPortText;
  if (options.portText !== undefined && parsedPortText === null) {
    portError = `Enter an exact whole TCP port number between ${enabled ? 1 : 0} and 65535 (recommended: ${DEFAULT_WORK_PORT}).`;
    summary.push(portError);
  } else if (portValue === null || !Number.isSafeInteger(portValue) || portValue < 0 || portValue > 65535) {
    portError = `Enter a TCP port between ${enabled ? 1 : 0} and 65535 (recommended: ${DEFAULT_WORK_PORT}).`;
    summary.push(portError);
  } else if (portValue === 0) {
    if (enabled) {
      portError = `Enter a TCP port between 1 and 65535 before enabling Workstation Mode (recommended: ${DEFAULT_WORK_PORT}).`;
      summary.push(portError);
    }
  } else if (isHostReservedPort(portValue, reservations)) {
    portError = formatHostPortConflict(portValue, reservations);
    summary.push(portError);
  }

  if (options.microphoneSupported === false && draft.microphone) {
    microphoneError =
      'Isolated microphone forwarding is saved on this PC, but this host build does not support it yet. Turn off Isolated microphone before saving.';
    summary.push(microphoneError);
  }

  if (draft.applications.length > MAX_WORKSTATION_APPLICATIONS) {
    applicationsBanner = `At most ${MAX_WORKSTATION_APPLICATIONS} approved applications are allowed.`;
    summary.push(applicationsBanner);
  }
  const seenAppIds = new Set<number>();
  for (const app of draft.applications) {
    const err: { name?: string; path?: string } = {};
    if (app.unsafe_id) {
      err.name = `Application ID ${app.unsafe_id} exceeds JavaScript safe integer range and cannot be modified safely from the browser.`;
    } else if (!Number.isSafeInteger(app.id) || app.id <= 0 || seenAppIds.has(app.id)) {
      err.name = 'Each application must have a unique positive ID.';
    } else {
      seenAppIds.add(app.id);
    }
    const rawName = app.name;
    if (
      !err.name &&
      (utf8ByteLength(rawName) > MAX_WORKSTATION_NAME_BYTES ||
        hasControlChar(rawName) ||
        (rawName.length > 0 && rawName.trim().length === 0))
    ) {
      err.name = `Name must be at most ${MAX_WORKSTATION_NAME_BYTES} bytes without control characters.`;
    }
    const pathCheck = validateWindowsDrivePath(app.path.trim(), true);
    if (!pathCheck.ok) {
      err.path = pathCheck.reason;
    }
    if (err.name || err.path) {
      applicationErrors[app.id] = err;
      summary.push(err.path ?? err.name ?? 'Check approved application entry.');
    }
  }

  if (draft.shared_folders.length > MAX_WORKSTATION_SHARED_FOLDERS) {
    sharedFoldersBanner = `At most ${MAX_WORKSTATION_SHARED_FOLDERS} shared folders are allowed.`;
    summary.push(sharedFoldersBanner);
  }
  const seenFolderIds = new Set<number>();
  const seenFolderNames = new Set<string>();
  for (const folder of draft.shared_folders) {
    const err: { name?: string; path?: string } = {};
    if (folder.unsafe_id) {
      err.name = `Shared folder ID ${folder.unsafe_id} exceeds JavaScript safe integer range and cannot be modified safely from the browser.`;
    } else if (!Number.isSafeInteger(folder.id) || folder.id <= 0 || seenFolderIds.has(folder.id)) {
      err.name = 'Each shared folder must have a unique positive ID.';
    } else {
      seenFolderIds.add(folder.id);
    }
    const trimmedName = folder.name.trim();
    if (!err.name) {
      if (
        !trimmedName ||
        utf8ByteLength(folder.name) > MAX_WORKSTATION_NAME_BYTES ||
        hasControlChar(folder.name) ||
        /[\/\\:]/.test(trimmedName) ||
        trimmedName === '.' ||
        trimmedName === '..'
      ) {
        err.name = 'Enter a folder label without slashes, colons, or control characters.';
      } else {
        const key = toAsciiLowerCase(trimmedName);
        if (seenFolderNames.has(key)) {
          err.name = `A shared folder named "${trimmedName}" is already listed.`;
        } else {
          seenFolderNames.add(key);
        }
      }
    }
    const pathCheck = validateWindowsDrivePath(folder.path.trim(), false);
    if (!pathCheck.ok) {
      err.path = pathCheck.reason;
    }
    if (err.name || err.path) {
      sharedFolderErrors[folder.id] = err;
      summary.push(err.path ?? err.name ?? 'Check shared folder entry.');
    }
  }

  if (enabled) {
    if (draft.presentation_default === 'desktop' && !desktopVerified) {
      presentationError = 'Full workstation desktop capture has not been verified on this host yet. Choose Approved applications.';
      summary.push(presentationError);
    }
    if (draft.presentation_default === 'apps' && draft.applications.length === 0) {
      applicationsBanner = 'Add at least one approved application before enabling Workstation Mode.';
      summary.push(applicationsBanner);
    }
  }

  const serializedBytes = serializedProvisioningBytes(draft);
  if (serializedBytes > MAX_WORKSTATION_POLICY_BYTES) {
    policySizeError = `Workstation configuration is ${serializedBytes} bytes, exceeding the ${MAX_WORKSTATION_POLICY_BYTES}-byte (64 KiB) host policy limit. Shorten names/paths or remove unused entries.`;
    summary.push(policySizeError);
  }

  return {
    valid: summary.length === 0,
    port: portError,
    microphone: microphoneError,
    presentation: presentationError,
    policySize: policySizeError,
    unsafeIds: unsafeIdsError,
    applicationsBanner,
    applicationErrors,
    sharedFoldersBanner,
    sharedFolderErrors,
    summary,
  };
}

/** Map a backend 400 setup validation message back onto inline field errors when identifiable. */
export function parseServerSetupErrors(
  message: string,
  draft: WorkstationProvisioning,
): Partial<ProvisioningValidation> {
  const cleaned = neutral(message.trim());
  if (!cleaned) return {};
  const result: Partial<ProvisioningValidation> = {
    applicationErrors: {},
    sharedFolderErrors: {},
  };
  if (/\bport\b/i.test(cleaned)) {
    result.port = cleaned;
  }
  if (/desktop presentation|desktop capture/i.test(cleaned)) {
    result.presentation = cleaned;
  }
  if (/at least one approved application|too many.*application|approved applications allowed/i.test(cleaned)) {
    result.applicationsBanner = cleaned;
  }
  if (/shared folders allowed|too many.*shared folder/i.test(cleaned)) {
    result.sharedFoldersBanner = cleaned;
  }
  const appIdMatch = cleaned.match(/application (path|name|id) for id (\d+)/i) ?? cleaned.match(/duplicate application id (\d+)/i);
  if (appIdMatch) {
    const id = Number(appIdMatch[appIdMatch.length - 1]);
    if (draft.applications.some((app) => app.id === id)) {
      const field = appIdMatch[1]?.toLowerCase() === 'path' ? 'path' : 'name';
      result.applicationErrors![id] = { [field]: cleaned };
    }
  }
  const folderIdMatch =
    cleaned.match(/shared folder (path|name|id) for id (\d+)/i) ??
    cleaned.match(/duplicate shared folder (?:id|name) (\d+)/i);
  if (folderIdMatch) {
    const id = Number(folderIdMatch[folderIdMatch.length - 1]);
    if (draft.shared_folders.some((folder) => folder.id === id)) {
      const field = folderIdMatch[1]?.toLowerCase() === 'path' ? 'path' : 'name';
      result.sharedFolderErrors![id] = { [field]: cleaned };
    }
  }
  return result;
}

export function isTransitionalSetupState(state?: WorkstationSetupState): boolean {
  return state === 'checking' || state === 'starting' || state === 'repairing';
}

export const MAX_TRANSITIONAL_POLL_ERRORS = 6;

/** Bounded retry backoff for background transitional status polling (M2). */
export function transitionalPollDelayMs(consecutiveErrors: number): number {
  if (!Number.isFinite(consecutiveErrors) || consecutiveErrors <= 0) return 1500;
  return Math.min(10_000, Math.round(1500 * Math.pow(1.6, consecutiveErrors - 1)));
}

/**
 * Optional capability checks that remain `pending` (e.g. microphone input when
 * `capabilities.microphone` is false) do not block an otherwise ready Workstation host (M2).
 */
export function isOptionalWorkstationCheck(
  check: WorkstationCheck,
  context?: { capabilities?: WorkstationCapabilities },
): boolean {
  if (check.state !== 'pending') return false;
  if (check.id === 'audio' && context?.capabilities?.microphone !== true) return true;
  if (check.id === 'controllers') return true;
  return false;
}

export function manualRepairGuidance(repair: WorkstationRepairAction): ManualRepairGuidance {
  switch (repair.id) {
    case 'configure_applications':
      return {
        note: 'Add at least one approved local Windows .exe application in Rubylight’s Workstation setup below, then save.',
        actionLabel: 'Open Rubylight Setup',
        opensSetup: true,
      };
    case 'verify_rdp_listener':
      return {
        note: 'Open Windows Settings → System → Remote Desktop (or Services → Remote Desktop Services) to make sure the local RDP listener is enabled, then re-check PC readiness.',
        actionLabel: 'Re-check PC',
        opensSetup: false,
      };
    case 'configure_virtual_audio':
      return {
        note: 'Verify that Rubylight’s virtual audio playback device is installed and enabled in Windows Sound settings, then re-check PC readiness.',
        actionLabel: 'Re-check PC',
        opensSetup: false,
      };
    case 'disable_clipboard_sync':
      return {
        note: 'Turn off Windows Clipboard history and cloud sync in Windows Settings → System → Clipboard, then re-check PC readiness.',
        actionLabel: 'Re-check PC',
        opensSetup: false,
      };
    case 'console_session':
    case 'windows_signin':
      return {
        note: 'Sign in directly at this PC’s local Windows console session (not over Remote Desktop), then re-check PC readiness.',
        actionLabel: 'Re-check PC',
        opensSetup: false,
      };
    default:
      return {
        note: repair.summary || 'Complete this manual step on this PC, then re-check PC readiness to confirm.',
        actionLabel: 'Re-check PC',
        opensSetup: false,
      };
  }
}

export function setupStateLabel(state?: WorkstationSetupState): string {
  switch (state) {
    case 'ready':
      return 'Ready';
    case 'checking':
      return 'Checking isolation';
    case 'starting':
      return 'Starting workstation';
    case 'repairing':
      return 'Applying repair';
    case 'needs_sign_out':
      return 'Sign out required';
    case 'needs_restart':
      return 'Restart required';
    case 'blocked':
      return 'Blocked';
    case 'unconfigured':
    default:
      return 'Not set up yet';
  }
}

/** Static, non-pulsing StatusPill status for `setup_state`. */
export function setupStatePill(state?: WorkstationSetupState): 'ready' | 'warning' | 'error' | 'idle' {
  switch (state) {
    case 'ready':
      return 'ready';
    case 'checking':
    case 'starting':
    case 'repairing':
    case 'needs_sign_out':
    case 'needs_restart':
      return 'warning';
    case 'blocked':
      return 'error';
    case 'unconfigured':
    default:
      return 'idle';
  }
}

function normalizeSessionMember(raw: unknown, fallbackRole: 'controller' | 'viewer'): WorkstationSessionMember | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const entry = raw as Record<string, unknown>;
  const id = typeof entry.id === 'string' && entry.id.trim() ? entry.id.trim() : '';
  if (!id) return null;
  const role: 'controller' | 'viewer' =
    entry.role === 'controller' || entry.role === 'viewer' ? entry.role : fallbackRole;
  const path: WorkstationEventPath = entry.path === 'lan' || entry.path === 'wan' ? entry.path : null;
  const name = typeof entry.name === 'string' && entry.name.trim() ? neutral(entry.name.trim()) : 'Unnamed device';
  const member: WorkstationSessionMember = { id, name, role, path };
  if (typeof entry.device_id === 'string' && entry.device_id.trim()) member.device_id = entry.device_id.trim();
  if (typeof entry.connected_at_ms === 'number' && Number.isFinite(entry.connected_at_ms) && entry.connected_at_ms > 0) {
    member.connected_at_ms = Math.trunc(entry.connected_at_ms);
  }
  if (typeof entry.presentation === 'string' && VALID_PRESENTATIONS.has(entry.presentation)) {
    member.presentation = entry.presentation as WorkstationPresentationMode;
  }
  if (typeof entry.presentation_label === 'string' && entry.presentation_label.trim()) {
    member.presentation_label = neutral(entry.presentation_label.trim());
  }
  return member;
}

function normalizeTelemetryMetric(raw: unknown): WorkstationTelemetryMetric | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const entry = raw as Record<string, unknown>;
  if (typeof entry.unit !== 'string' || typeof entry.scope !== 'string') return null;
  return {
    value: cleanPositiveNumber(entry.value),
    unit: entry.unit.trim(),
    scope: neutral(entry.scope.trim()),
    limit: cleanPositiveNumber(entry.limit),
    detail: typeof entry.detail === 'string' && entry.detail.trim() ? neutral(entry.detail.trim()) : null,
  };
}

function normalizeTelemetry(raw: unknown): WorkstationTelemetry | null {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return null;
  const entry = raw as Record<string, unknown>;
  return {
    sampled_at_ms:
      typeof entry.sampled_at_ms === 'number' && Number.isFinite(entry.sampled_at_ms) && entry.sampled_at_ms > 0
        ? Math.trunc(entry.sampled_at_ms)
        : undefined,
    cpu: normalizeTelemetryMetric(entry.cpu),
    gpu: normalizeTelemetryMetric(entry.gpu),
    vram: normalizeTelemetryMetric(entry.vram),
    ram: normalizeTelemetryMetric(entry.ram),
    bandwidth: normalizeTelemetryMetric(entry.bandwidth),
    throttled: entry.throttled === true,
    throttle_reason:
      typeof entry.throttle_reason === 'string' && entry.throttle_reason.trim()
        ? neutral(entry.throttle_reason.trim())
        : null,
  };
}

export function normalizeAgentState(raw: unknown): WorkstationAgentState | undefined {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return undefined;
  const entry = raw as Record<string, unknown>;
  const active = entry.active === true;
  const paused = entry.paused === true;
  const hotkey =
    typeof entry.hotkey === 'string' && entry.hotkey.trim()
      ? neutral(entry.hotkey.trim())
      : 'Ctrl+Alt+Esc';
  const recent_actions: WorkstationAgentAction[] = Array.isArray(entry.recent_actions)
    ? entry.recent_actions
        .filter((item): item is Record<string, unknown> => Boolean(item && typeof item === 'object' && !Array.isArray(item)))
        .slice(-32)
        .map((item) => ({
          timestamp_ms:
            typeof item.timestamp_ms === 'number' && Number.isFinite(item.timestamp_ms) && item.timestamp_ms > 0
              ? Math.trunc(item.timestamp_ms)
              : 0,
          tool: typeof item.tool === 'string' && item.tool.trim() ? neutral(item.tool.trim()) : 'action',
          summary: typeof item.summary === 'string' ? neutral(item.summary.trim()) : '',
          outcome: typeof item.outcome === 'string' && item.outcome.trim() ? neutral(item.outcome.trim()) : 'ok',
        }))
    : [];
  const state: WorkstationAgentState = { active, paused, hotkey, recent_actions };
  if (typeof entry.takeover_hotkey_registered === 'boolean') {
    state.takeover_hotkey_registered = entry.takeover_hotkey_registered;
  }
  if (typeof entry.awaiting_approval === 'boolean') {
    state.awaiting_approval = entry.awaiting_approval;
  }
  if (
    entry.awaiting_approval === true &&
    typeof entry.pending_request_id === 'string' &&
    entry.pending_request_id.trim()
  ) {
    state.pending_request_id = entry.pending_request_id.trim();
  }
  if (typeof entry.killed === 'boolean') {
    state.killed = entry.killed;
  }
  if (typeof entry.cooldown_remaining_ms === 'number' && Number.isFinite(entry.cooldown_remaining_ms)) {
    state.cooldown_remaining_ms = Math.max(0, Math.trunc(entry.cooldown_remaining_ms));
  }
  return state;
}

export function normalizeSession(raw: unknown): WorkstationSession | null | undefined {
  if (raw === undefined) return undefined;
  if (raw === null) return null;
  if (typeof raw !== 'object' || Array.isArray(raw)) return null;
  const entry = raw as Record<string, unknown>;
  const generation =
    typeof entry.generation === 'number' && Number.isSafeInteger(entry.generation) && entry.generation >= 0
      ? entry.generation
      : null;
  const phase =
    typeof entry.phase === 'string' && VALID_SESSION_PHASES.has(entry.phase)
      ? (entry.phase as WorkstationSessionPhase)
      : null;
  if (generation === null || phase === null) return null;
  const presentation: WorkstationPresentationMode =
    typeof entry.presentation === 'string' && VALID_PRESENTATIONS.has(entry.presentation)
      ? (entry.presentation as WorkstationPresentationMode)
      : 'desktop';
  const viewers = Array.isArray(entry.viewers)
    ? entry.viewers
        .map((item) => normalizeSessionMember(item, 'viewer'))
        .filter((item): item is WorkstationSessionMember => item !== null)
    : [];
  const affected_apps = Array.isArray(entry.affected_apps)
    ? entry.affected_apps
        .filter((item): item is string => typeof item === 'string' && item.trim().length > 0)
        .map((item) => neutral(item.trim()))
        .slice(0, 64)
    : [];
  const session: WorkstationSession = {
    generation,
    phase,
    presentation,
    presentation_label:
      typeof entry.presentation_label === 'string' && entry.presentation_label.trim()
        ? neutral(entry.presentation_label.trim())
        : null,
    controller: normalizeSessionMember(entry.controller, 'controller'),
    viewers,
    affected_apps,
    block_reason:
      typeof entry.block_reason === 'string' && entry.block_reason.trim()
        ? neutral(entry.block_reason.trim())
        : null,
    telemetry: normalizeTelemetry(entry.telemetry),
  };
  if (typeof entry.started_at_ms === 'number' && Number.isFinite(entry.started_at_ms) && entry.started_at_ms > 0) {
    session.started_at_ms = Math.trunc(entry.started_at_ms);
  }
  const agent = normalizeAgentState(entry.agent);
  if (agent !== undefined) {
    session.agent = agent;
  }
  return session;
}

export function normalizeProcesses(raw: unknown): WorkstationProcess[] | undefined {
  if (!Array.isArray(raw)) return undefined;
  const list: WorkstationProcess[] = [];
  for (const item of raw.slice(0, 256)) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
    const entry = item as Record<string, unknown>;
    if (
      typeof entry.pid !== 'number' ||
      !Number.isSafeInteger(entry.pid) ||
      entry.pid <= 0 ||
      typeof entry.start_time_ms !== 'number' ||
      !Number.isSafeInteger(entry.start_time_ms) ||
      entry.start_time_ms <= 0 ||
      typeof entry.name !== 'string' ||
      !entry.name.trim()
    ) {
      continue;
    }
    list.push({
      pid: entry.pid,
      start_time_ms: entry.start_time_ms,
      name: neutral(entry.name.trim()),
      title: typeof entry.title === 'string' && entry.title.trim() ? neutral(entry.title.trim()) : null,
      cpu_percent: cleanPositiveNumber(entry.cpu_percent),
      memory_mib: cleanPositiveNumber(entry.memory_mib),
      protected: entry.protected === true,
    });
  }
  return list;
}

export function normalizeDisplays(raw: unknown): WorkstationDisplay[] | undefined {
  if (!Array.isArray(raw)) return undefined;
  const list: WorkstationDisplay[] = [];
  for (const item of raw.slice(0, 16)) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
    const entry = item as Record<string, unknown>;
    if (
      typeof entry.id !== 'string' ||
      !entry.id.trim() ||
      typeof entry.width !== 'number' ||
      !Number.isFinite(entry.width) ||
      entry.width <= 0 ||
      typeof entry.height !== 'number' ||
      !Number.isFinite(entry.height) ||
      entry.height <= 0
    ) {
      continue;
    }
    list.push({
      id: entry.id.trim(),
      label: typeof entry.label === 'string' && entry.label.trim() ? neutral(entry.label.trim()) : `Display ${list.length + 1}`,
      width: Math.round(entry.width),
      height: Math.round(entry.height),
      refresh_hz: cleanPositiveNumber(entry.refresh_hz),
      scale_percent: cleanPositiveNumber(entry.scale_percent),
      orientation:
        typeof entry.orientation === 'string' && VALID_ORIENTATIONS.has(entry.orientation)
          ? (entry.orientation as WorkstationDisplay['orientation'])
          : undefined,
      primary: entry.primary === true,
      virtual: entry.virtual === true,
    });
  }
  return list;
}

export function normalizePeripherals(raw: unknown): WorkstationPeripheral[] | undefined {
  if (!Array.isArray(raw)) return undefined;
  const list: WorkstationPeripheral[] = [];
  for (const item of raw.slice(0, 64)) {
    if (!item || typeof item !== 'object' || Array.isArray(item)) continue;
    const entry = item as Record<string, unknown>;
    if (
      typeof entry.id !== 'string' ||
      !entry.id.trim() ||
      typeof entry.kind !== 'string' ||
      !VALID_PERIPHERAL_CLASSES.has(entry.kind)
    ) {
      continue;
    }
    const kind = entry.kind as WorkstationPeripheralClass;
    list.push({
      id: entry.id.trim(),
      kind,
      label:
        typeof entry.label === 'string' && entry.label.trim()
          ? neutral(entry.label.trim())
          : PERIPHERAL_CLASS_LABELS[kind],
      device_id: typeof entry.device_id === 'string' && entry.device_id.trim() ? entry.device_id.trim() : undefined,
      device_name:
        typeof entry.device_name === 'string' && entry.device_name.trim()
          ? neutral(entry.device_name.trim())
          : null,
      active: entry.active === true,
      direction:
        entry.direction === 'input' || entry.direction === 'output' || entry.direction === 'bidirectional'
          ? entry.direction
          : null,
    });
  }
  return list;
}

export function sessionPhaseLabel(phase: WorkstationSessionPhase): string {
  switch (phase) {
    case 'active':
      return 'Active';
    case 'detached':
      return 'Detached (running)';
    case 'checking':
      return 'Checking isolation';
    case 'starting':
      return 'Starting';
    case 'blocked':
      return 'Blocked';
    case 'ending':
      return 'Ending';
    case 'idle':
    default:
      return 'Idle';
  }
}

export function sessionPhasePill(phase: WorkstationSessionPhase): 'ready' | 'warning' | 'error' | 'idle' {
  switch (phase) {
    case 'active':
      return 'ready';
    case 'detached':
    case 'checking':
    case 'starting':
    case 'ending':
      return 'warning';
    case 'blocked':
      return 'error';
    case 'idle':
    default:
      return 'idle';
  }
}

export function presentationLabel(mode: WorkstationPresentationMode, customLabel?: string | null): string {
  if (customLabel) return customLabel;
  switch (mode) {
    case 'desktop':
      return 'Full workstation desktop';
    case 'apps':
      return 'Shared app windows';
    case 'single_app':
      return 'Single application';
  }
}

export function extractWorkstationOverview(
  metadata: unknown,
  sessionStatus?: unknown,
): WorkstationOverviewSummary | null {
  const pick = (container: unknown): Record<string, unknown> | null => {
    if (!container || typeof container !== 'object' || Array.isArray(container)) return null;
    const candidate = (container as Record<string, unknown>).workstation;
    if (!candidate || typeof candidate !== 'object' || Array.isArray(candidate)) return null;
    return candidate as Record<string, unknown>;
  };
  const raw = pick(sessionStatus) ?? pick(metadata);
  if (!raw) return null;
  const enabled = raw.enabled === true;
  const readiness: WorkstationOverviewReadiness =
    typeof raw.readiness === 'string' && VALID_OVERVIEW_READINESS.has(raw.readiness)
      ? (raw.readiness as WorkstationOverviewReadiness)
      : enabled
        ? 'ready'
        : 'unavailable';
  const phase =
    typeof raw.phase === 'string' && VALID_SESSION_PHASES.has(raw.phase)
      ? (raw.phase as WorkstationSessionPhase)
      : undefined;
  const controller =
    typeof raw.controller === 'string' && raw.controller.trim() ? neutral(raw.controller.trim()) : null;
  const viewers = Array.isArray(raw.viewers)
    ? raw.viewers
        .filter((item): item is string => typeof item === 'string' && item.trim().length > 0)
        .map((item) => neutral(item.trim()))
        .slice(0, 16)
    : [];
  const viewer_count =
    typeof raw.viewer_count === 'number' && Number.isSafeInteger(raw.viewer_count) && raw.viewer_count >= 0
      ? Math.max(raw.viewer_count, viewers.length)
      : viewers.length;
  let next_action: WorkstationOverviewSummary['next_action'] = null;
  if (raw.next_action && typeof raw.next_action === 'object' && !Array.isArray(raw.next_action)) {
    const action = raw.next_action as Record<string, unknown>;
    if (typeof action.label === 'string' && action.label.trim()) {
      const href =
        typeof action.href === 'string' && action.href.startsWith('/') ? action.href : '/workstations';
      next_action = {
        label: neutral(action.label.trim()),
        detail: typeof action.detail === 'string' && action.detail.trim() ? neutral(action.detail.trim()) : undefined,
        href,
      };
    }
  }
  const emergency =
    raw.emergency === 'disconnecting' || raw.emergency === 'approval_required' ? raw.emergency : null;
  const agent = normalizeAgentState(raw.agent);
  const summary: WorkstationOverviewSummary = {
    enabled,
    readiness,
    phase,
    controller,
    viewers,
    viewer_count,
    next_action,
    emergency,
  };
  if (agent !== undefined) summary.agent = agent;
  return summary;
}

function normalizeCheck(raw: Partial<WorkstationCheck>, index: number): WorkstationCheck {
  const state = typeof raw.state === 'string' && VALID_CHECK_STATES.has(raw.state)
    ? (raw.state as WorkstationCheckState)
    : 'unknown';
  const repair = normalizeRepairAction(raw.repair);
  return {
    id: typeof raw.id === 'string' && raw.id ? raw.id : `check-${index}`,
    state,
    title: neutral(typeof raw.title === 'string' ? raw.title : 'Host readiness check'),
    detail: neutral(typeof raw.detail === 'string' ? raw.detail : ''),
    ...(repair ? { repair } : {}),
  };
}

export function normalizeAccess(raw: unknown): WorkstationAccess {
  const data = (raw && typeof raw === 'object' ? raw : {}) as Partial<WorkstationAccess>;
  const { revision, profile, devices } = data;
  // A stale or incomplete response cannot be safely used as the basis
  // for editing grants. Never synthesize a revision or omit devices.
  if (typeof revision !== 'number' || !Number.isSafeInteger(revision) || revision < 0 ||
      !profile || !VALID_PROFILES.has(profile) || !Array.isArray(devices) || devices.length > 256) {
    throw new Error('The host returned invalid workstation settings. Refresh to try again.');
  }
  const seen = new Set<string>();
  const normalizedDevices: WorkstationDevice[] = [];
  for (const device of devices) {
    const normalized = normalizeGrant(device?.grant);
    const grantValid = Boolean(device?.grant) && GRANT_KEYS.every((key) => {
      const value = device.grant[key];
      // `security_key` is additive; older hosts omit it (defaulting to false).
      if (key === 'security_key' && value === undefined) return normalized[key] === false;
      return typeof value === 'boolean' && value === normalized[key];
    });
    if (!device || typeof device.id !== 'string' || !/^[a-f0-9]{64}$/.test(device.id) || seen.has(device.id) ||
        typeof device.name !== 'string' || typeof device.enabled !== 'boolean' || !grantValid) {
      throw new Error('The host returned invalid device permissions. Refresh to try again.');
    }
    seen.add(device.id);
    normalizedDevices.push({ ...device, grant: normalized });
  }
  const activity = normalizeActivity(data.activity);
  const access: WorkstationAccess = { revision, profile, devices: normalizedDevices };
  if (data.custom_profile !== undefined) {
    access.custom_profile = normalizeCustomProfile(data.custom_profile);
  }
  const idlePolicy = normalizeIdlePolicy(data.idle_policy);
  if (idlePolicy !== undefined) {
    access.idle_policy = idlePolicy;
  }
  if (activity !== undefined) access.activity = activity;
  if (data.emergency === 'disconnecting' || data.emergency === 'approval_required') {
    access.emergency = data.emergency;
  }
  return access;
}

export function normalizeStatus(raw: unknown): WorkstationStatus {
  const data = (raw && typeof raw === 'object' ? raw : {}) as Partial<WorkstationStatus> & Record<string, unknown>;
  const checks = Array.isArray(data.checks)
    ? data.checks.map((item, index) => normalizeCheck((item ?? {}) as Partial<WorkstationCheck>, index))
    : [];
  const capabilities = normalizeCapabilities(data.capabilities);
  const provisioning = normalizeProvisioning(data.provisioning);
  const provisioning_revision =
    typeof data.provisioning_revision === 'number' &&
    Number.isSafeInteger(data.provisioning_revision) &&
    data.provisioning_revision >= 0
      ? data.provisioning_revision
      : undefined;
  const hasPortReservationMeta =
    data.port_reservations !== undefined ||
    data.host_base_port !== undefined ||
    data.host_port !== undefined ||
    data.port_base !== undefined ||
    data.host_port_span_start !== undefined ||
    data.host_port_span_end !== undefined ||
    data.reserved_port_start !== undefined ||
    data.reserved_port_end !== undefined ||
    data.reserved_ports !== undefined ||
    data.host_ports !== undefined ||
    data.dsu_server_port !== undefined ||
    data.webrtc_port !== undefined ||
    data.webrtc_media_port !== undefined ||
    data.rdp_port !== undefined;
  const port_reservations = hasPortReservationMeta ? resolveHostPortReservations(data) : undefined;
  const setup_state =
    typeof data.setup_state === 'string' && VALID_SETUP_STATES.has(data.setup_state)
      ? (data.setup_state as WorkstationSetupState)
      : undefined;
  const setup_message =
    typeof data.setup_message === 'string' && data.setup_message.trim()
      ? neutral(data.setup_message.trim())
      : undefined;
  const profileCapabilities = normalizeProfileCapabilities(data.profile_capabilities);
  const session = normalizeSession(data.session);
  const agent = normalizeAgentState(data.agent);
  const processes = normalizeProcesses(data.processes);
  const displays = normalizeDisplays(data.displays);
  const peripherals = normalizePeripherals(data.peripherals);
  const repair = normalizeRepairAction(data.repair);
  return {
    enabled: data.enabled === true,
    ...(data.background_mode === 'workstation' || data.background_mode === 'coop_helper' || data.background_mode === 'invalid'
      ? { background_mode: data.background_mode }
      : {}),
    checks,
    access: normalizeAccess(data.access),
    ...(capabilities !== undefined ? { capabilities } : {}),
    ...(provisioning !== undefined ? { provisioning } : {}),
    ...(provisioning_revision !== undefined ? { provisioning_revision } : {}),
    ...(port_reservations !== undefined ? { port_reservations } : {}),
    ...(setup_state !== undefined ? { setup_state } : {}),
    ...(setup_message !== undefined ? { setup_message } : {}),
    ...(profileCapabilities !== undefined ? { profile_capabilities: profileCapabilities } : {}),
    ...(session !== undefined ? { session } : {}),
    ...(agent !== undefined ? { agent } : {}),
    ...(processes !== undefined ? { processes } : {}),
    ...(displays !== undefined ? { displays } : {}),
    ...(peripherals !== undefined ? { peripherals } : {}),
    ...(repair !== undefined ? { repair } : {}),
  };
}

function normalizeActionReply(raw: unknown): WorkstationActionReply {
  if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return {};
  const record = raw as Record<string, unknown>;
  const extras: Pick<WorkstationActionReply, 'message' | 'requires_sign_out' | 'requires_restart'> = {
    ...(typeof record.message === 'string' && record.message.trim() ? { message: neutral(record.message.trim()) } : {}),
    ...(record.requires_sign_out === true ? { requires_sign_out: true } : {}),
    ...(record.requires_restart === true ? { requires_restart: true } : {}),
  };
  if ('status' in record && record.status && typeof record.status === 'object' && !Array.isArray(record.status)) {
    return { status: normalizeStatus(record.status), ...extras };
  }
  if ('access' in record) {
    return { status: normalizeStatus(raw), ...extras };
  }
  if ('revision' in record && 'profile' in record && 'devices' in record) {
    return { access: normalizeAccess(raw), ...extras };
  }
  return extras;
}

/** Endpoint bindings matching `dvrEndpoints(call)` so the same contract works with any authenticated JSON transport. */
export function workstationsEndpoints(call: WorkstationsCall) {
  return {
    status: async (): Promise<WorkstationStatus> => normalizeStatus(await call<unknown>('GET', '/api/workstations')),
    saveGrant: async (
      expectedRevision: number,
      id: string,
      grant: WorkstationGrant,
    ): Promise<WorkstationAccess> =>
      normalizeAccess(
        await call<unknown>('POST', '/api/workstations', {
          op: 'grant',
          expected_revision: expectedRevision,
          id,
          grant: normalizeGrant(grant),
        }),
      ),
    saveProfile: async (
      expectedRevision: number,
      profile: WorkstationProfile,
      customProfile?: WorkstationCustomProfile,
    ): Promise<WorkstationAccess> =>
      normalizeAccess(
        await call<unknown>('POST', '/api/workstations', {
          op: 'profile',
          expected_revision: expectedRevision,
          profile,
          ...(profile === 'custom' && customProfile
            ? { custom_profile: normalizeCustomProfile(customProfile) }
            : {}),
        }),
      ),
    saveIdlePolicy: async (
      expectedRevision: number,
      idlePolicy: WorkstationIdlePolicy,
    ): Promise<WorkstationAccess> =>
      normalizeAccess(
        await call<unknown>('POST', '/api/workstations', {
          op: 'idle_policy',
          expected_revision: expectedRevision,
          idle_policy: normalizeIdlePolicy(idlePolicy) ?? DEFAULT_IDLE_POLICY,
        }),
      ),
    revokeAll: async (expectedRevision: number): Promise<WorkstationAccess> =>
      normalizeAccess(
        await call<unknown>('POST', '/api/workstations', {
          op: 'revoke_all',
          expected_revision: expectedRevision,
        }),
      ),
    disconnectController: async (
      expectedRevision: number,
      generation: number,
    ): Promise<WorkstationActionReply> =>
      normalizeActionReply(
        await call<unknown>('POST', '/api/workstations', {
          op: 'disconnect_controller',
          expected_revision: expectedRevision,
          generation,
        }),
      ),
    removeViewer: async (
      expectedRevision: number,
      generation: number,
      visitId: string,
    ): Promise<WorkstationActionReply> =>
      normalizeActionReply(
        await call<unknown>('POST', '/api/workstations', {
          op: 'remove_viewer',
          expected_revision: expectedRevision,
          generation,
          visit_id: visitId,
        }),
      ),
    revokeViewer: async (
      expectedRevision: number,
      generation: number,
      visitId: string,
      deviceId?: string,
    ): Promise<WorkstationActionReply> =>
      normalizeActionReply(
        await call<unknown>('POST', '/api/workstations', {
          op: 'revoke_viewer',
          expected_revision: expectedRevision,
          generation,
          visit_id: visitId,
          ...(deviceId ? { device_id: deviceId } : {}),
        }),
      ),
    emergencyDisconnect: async (expectedRevision: number): Promise<WorkstationActionReply> =>
      normalizeActionReply(
        await call<unknown>('POST', '/api/workstations', {
          op: 'emergency_disconnect',
          expected_revision: expectedRevision,
        }),
      ),
    restartSession: async (
      expectedRevision: number,
      generation: number,
    ): Promise<WorkstationActionReply> =>
      normalizeActionReply(
        await call<unknown>('POST', '/api/workstations', {
          op: 'restart_session',
          expected_revision: expectedRevision,
          generation,
        }),
      ),
    endSession: async (
      expectedRevision: number,
      generation: number,
    ): Promise<WorkstationActionReply> =>
      normalizeActionReply(
        await call<unknown>('POST', '/api/workstations', {
          op: 'end_session',
          expected_revision: expectedRevision,
          generation,
        }),
      ),
    terminateProcess: async (
      expectedRevision: number,
      generation: number,
      pid: number,
      startTimeMs: number,
    ): Promise<WorkstationActionReply> => {
      if (!Number.isSafeInteger(pid) || pid <= 0 || !Number.isSafeInteger(startTimeMs) || startTimeMs <= 0) {
        throw new Error('Process termination requires both a verified process ID and start time.');
      }
      return normalizeActionReply(
        await call<unknown>('POST', '/api/workstations', {
          op: 'terminate_process',
          expected_revision: expectedRevision,
          generation,
          pid,
          start_time_ms: startTimeMs,
        }),
      );
    },
    detachPeripheral: async (
      expectedRevision: number,
      generation: number,
      kind: WorkstationPeripheralClass,
      attachmentId?: string,
    ): Promise<WorkstationActionReply> =>
      normalizeActionReply(
        await call<unknown>('POST', '/api/workstations', {
          op: 'detach_peripheral',
          expected_revision: expectedRevision,
          generation,
          kind,
          ...(attachmentId ? { attachment_id: attachmentId } : {}),
        }),
      ),
    revokePeripheral: async (
      expectedRevision: number,
      generation: number,
      kind: WorkstationPeripheralClass,
      deviceId?: string,
    ): Promise<WorkstationActionReply> =>
      normalizeActionReply(
        await call<unknown>('POST', '/api/workstations', {
          op: 'revoke_peripheral',
          expected_revision: expectedRevision,
          generation,
          kind,
          ...(deviceId ? { device_id: deviceId } : {}),
        }),
      ),
    saveSetup: async (
      provisioning: WorkstationProvisioning,
      expectedRevision?: number,
    ): Promise<WorkstationActionReply> =>
      normalizeActionReply(
        await call<unknown>('POST', '/api/workstations', {
          action: 'save_setup',
          provisioning: serializeProvisioning(provisioning),
          ...(typeof expectedRevision === 'number' &&
          Number.isSafeInteger(expectedRevision) &&
          expectedRevision >= 0
            ? { expected_revision: expectedRevision }
            : {}),
        }),
      ),
    runRepair: async (repairId: string): Promise<WorkstationActionReply> =>
      normalizeActionReply(
        await call<unknown>('POST', '/api/workstations', {
          action: 'repair',
          repair_id: repairId,
        }),
      ),
    agentAction: async (
      action: 'pause_agent' | 'takeover_agent' | 'approve_agent' | 'deny_agent' | 'reset_agent',
      requestId?: string,
    ): Promise<{ agent: WorkstationAgentState | null }> => {
      const payload: Record<string, string> = { action };
      if (action === 'approve_agent' && typeof requestId === 'string' && requestId.trim()) {
        payload.request_id = requestId.trim();
      }
      const raw = await call<unknown>('POST', '/api/workstations', payload);
      if (!raw || typeof raw !== 'object' || Array.isArray(raw)) return { agent: null };
      const record = raw as Record<string, unknown>;
      const session =
        record.session && typeof record.session === 'object' && !Array.isArray(record.session)
          ? (record.session as Record<string, unknown>)
          : null;
      return {
        agent: normalizeAgentState(record.agent ?? session?.agent) ?? null,
      };
    },
  };
}
