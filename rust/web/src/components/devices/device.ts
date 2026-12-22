// Paired-device permissions and the editable form of a device's settings.
import { PERM, PERM_ALL, type Client } from '../../lib/api';
import { joinsCoop, storedCoopJoin } from '../../lib/coop-view';
import { grantsValue, readGrants, type FolderGrants } from '../../lib/shared-folders';
import { SETTING as STREAM_PRESET, presets } from '../../lib/stream-presets';
import { settings as basicSettings } from '../../lib/schema/basics';
import { settings as displaySettings } from '../../lib/schema/display';
import { settings as extensionSettings } from '../../lib/schema/extensions';
import { settings as videoSettings } from '../../lib/schema/video';

/** `detail` says what the device can then do, where the label alone leaves it open; the editor shows it after the label. */
export const PERMISSION_GROUPS: { name: string; items: { bit: number; label: string; detail?: string }[] }[] = [
  {
    name: 'Apps',
    items: [
      { bit: PERM.LIST_APPS, label: 'List apps' },
      { bit: PERM.VIEW_STREAMS, label: 'View streams', detail: 'open the stream of a game that is already running' },
      { bit: PERM.LAUNCH_APPS, label: 'Launch apps' },
    ],
  },
  {
    name: 'Input',
    items: [
      { bit: PERM.CONTROLLER, label: 'Controllers' },
      { bit: PERM.TOUCH, label: 'Touch' },
      { bit: PERM.PEN, label: 'Pen' },
      { bit: PERM.MOUSE, label: 'Mouse' },
      { bit: PERM.KEYBOARD, label: 'Keyboard' },
    ],
  },
  {
    name: 'Other',
    items: [
      { bit: PERM.CLIPBOARD_WRITE, label: 'Write to the clipboard', detail: 'what the device copies lands on this PC’s clipboard' },
      { bit: PERM.CLIPBOARD_READ, label: 'Read the clipboard', detail: 'the device receives what is copied on this PC' },
      { bit: PERM.FILE_UPLOAD, label: 'Upload files', detail: 'send files to this PC’s transfer folder, while File transfer is on in Settings' },
      { bit: PERM.FILE_DOWNLOAD, label: 'Download files', detail: 'fetch files from this PC’s transfer folder, while File transfer is on in Settings' },
      { bit: PERM.SERVER_CMD, label: 'PC commands', detail: 'run the commands set up in Settings and in the running app, from the stream menu' },
    ],
  },
];

/** "List apps, Mouse, Keyboard" for a tooltip. */
export function grantedLabels(perm: number): string {
  return PERMISSION_GROUPS.flatMap((group) => group.items)
    .filter((item) => (perm & item.bit) === item.bit)
    .map((item) => item.label)
    .join(', ');
}

export const VIRTUAL_DISPLAY_MODES = [
  { value: 'disabled', label: 'Off, stream a monitor' },
  { value: 'per_client', label: 'One for each device' },
  { value: 'shared', label: 'One shared by all devices' },
];

export const VIRTUAL_DISPLAY_LAYOUTS = [
  {
    value: 'exclusive',
    label: 'Exclusive',
    hint: 'Turns off physical monitors while this device streams so games open on the virtual display, then restores them afterward.',
  },
  {
    value: 'extended',
    label: 'Extend — keep PC display primary',
    hint: 'Adds the virtual display beside your monitors while keeping your PC monitor as the main screen where games open.',
  },
  {
    value: 'extended_primary',
    label: 'Extend — make virtual display primary',
    hint: 'Keeps physical monitors on while making the virtual display the main screen so games open on the stream.',
  },
  {
    value: 'extended_isolated',
    label: 'Isolate — keep PC display primary',
    hint: 'Keeps your PC monitor as the main screen and places the virtual display out of cursor reach.',
  },
  {
    value: 'extended_primary_isolated',
    label: 'Isolate — make virtual display primary',
    hint: 'Makes the virtual display the main screen so games open on the stream, placed out of cursor reach from your monitors.',
  },
];

export interface CommandRow {
  /** Keeps each row's inputs in place when another row is removed. */
  key: number;
  cmd: string;
  elevated: boolean;
}

/** The editor's state. An empty string means "use the host setting". */
export interface Draft {
  name: string;
  enabled: boolean;
  perm: number;
  output_name_override: string;
  /** WIDTHxHEIGHTxREFRESH, empty for the mode the device asks for. */
  display_mode: string;
  always_use_virtual_display: boolean;
  /** Keep the resolution picked in Windows during a stream for the next one. */
  remember_display_mode: boolean;
  /** The resolution kept that way, WIDTHxHEIGHT; shown, not edited. */
  remembered_resolution: string;
  /** The Windows scale kept the same way, in percent; shown, not edited. */
  remembered_scale: string;
  background_stream: boolean;
  virtual_display_mode: string;
  virtual_display_layout: string;
  /** The layout field was picked in the editor, so the host never learns over it. */
  virtual_display_layout_set_by_user: boolean;
  /** The app or host layout a layout learned from a stream replaced; empty for a layout the user picked or none. */
  virtual_display_layout_learned_over: string;
  prefer_10bit_sdr: '' | 'on' | 'off';
  hdr_profile: string;
  allow_client_commands: boolean;
  /** The device's own stream preset id; empty follows the host's. An unknown saved name is kept as it is. */
  stream_preset: string;
  /** The preset exactly as stored (any spelling, any type), sent back while the choice is untouched. */
  stored_preset?: unknown;
  /** The device's display overrides (dd_rotation_option, dd_manual_rotation, dd_virtual_display_scale) as the selects show them; empty follows the host. */
  display: Record<DisplayOverride, string>;
  /** Those overrides exactly as stored, sent back while their choice is untouched. */
  stored_display: Partial<Record<DisplayOverride, unknown>>;
  /** The device's controller type (`gamepad`) as the select shows it; empty follows the host. */
  gamepad: string;
  /** The controller type exactly as stored, sent back while its choice is untouched. */
  stored_gamepad?: unknown;
  /** The device's long-term reference frames (`amd_ltr_frames`) as the select shows them; empty follows the host. */
  ltr_frames: string;
  /** Those frames exactly as stored, sent back while their choice is untouched. */
  stored_ltr_frames?: unknown;
  /** The device's sound overrides (`stream_audio`, `play_audio_on_pc`, `audio_passthrough`, `audio_night_mode`, `audio_headphone_surround`) as the selects show them; empty follows the host. */
  audio: Record<AudioOverride, '' | 'on' | 'off'>;
  /** Those overrides exactly as stored, sent back while their choice is untouched. */
  stored_audio: Partial<Record<AudioOverride, unknown>>;
  /** The device's audio device override (`audio_sink`) as the select shows it; empty follows the host. */
  audio_sink: string;
  /** That audio device exactly as stored, sent back while its choice is untouched. */
  stored_audio_sink?: unknown;
  /** The device's couch menu overrides as the controls show them; empty follows the host. */
  couch: Record<CouchOverride, string>;
  /** Those overrides exactly as stored, sent back while their control is untouched. */
  stored_couch: Partial<Record<CouchOverride, unknown>>;
  /** The device's other config overrides, kept and sent back untouched. */
  other_overrides: Record<string, unknown>;
  /** Lets the device change Radeon settings and quit games; off unless granted here. */
  host_control: boolean;
  /** Lets the device approve new devices and nothing else; the first device paired gets it, others only here. */
  pairing_approve: boolean;
  /** Lets the device put the host to sleep while it is idle; off unless granted here. */
  allow_sleep: boolean;
  /** Lets the device restart and shut down the host while it is idle; off unless granted here. */
  allow_restart_shutdown: boolean;
  /** Lets the device attach its USB devices to the host; off unless granted here. */
  allow_usb: boolean;
  /** "Can join co-op games" as stored: null while it follows Launch apps (see joinsCoop). */
  coop_join: boolean | null;
  /** Read or write by shared folder id; a folder not named here is not shared with the device. */
  shared_folders: FolderGrants;
  do: CommandRow[];
  undo: CommandRow[];
}

/** Settings files written by older consoles hold "true" and "0" as often as booleans. */
function flag(value: unknown): boolean | null {
  if (value === true || value === 1 || value === 'true' || value === '1') return true;
  if (value === false || value === 0 || value === 'false' || value === '0') return false;
  return null;
}

function text(value: unknown): string {
  return typeof value === 'string' ? value.trim() : '';
}

function choice(value: unknown, allowed: { value: string }[]): string {
  const wanted = text(value).toLowerCase();
  return allowed.some((option) => option.value === wanted) ? wanted : '';
}

/** The host reads WIDTHxHEIGHTxREFRESH, with up to three decimals in the refresh. */
export function validDisplayMode(value: string): boolean {
  if (value.trim() === '') return true;
  const match = /^\s*(\d{1,5})[xX](\d{1,5})[xX](\d{1,4}(?:\.\d{1,3})?)\s*$/.exec(value);
  if (!match) return false;
  const [width, height, rate] = [Number(match[1]), Number(match[2]), Number(match[3])];
  return width >= 1 && width <= 16384 && height >= 1 && height <= 16384 && rate >= 1 && rate <= 1000;
}

let nextKey = 1;

export function commandRow(cmd = '', elevated = false): CommandRow {
  return { key: nextKey++, cmd, elevated };
}

function commandRows(value: unknown): CommandRow[] {
  if (!Array.isArray(value)) return [];
  return value.flatMap((entry: unknown) => {
    if (!entry || typeof entry !== 'object') return [];
    const { cmd, elevated } = entry as { cmd?: unknown; elevated?: unknown };
    const command = text(cmd);
    return command ? [commandRow(command, flag(elevated) === true)] : [];
  });
}

/** A saved preset name as an id the select offers; a name that is not a preset stays as written. */
function savedPreset(value: unknown): string {
  const name = text(value);
  const id = name.replace(/^"+|"+$/g, '').trim().toLowerCase().replace(/[- ]/g, '_');
  return presets.some((preset) => preset.id === id) ? id : name;
}

/** The display settings the device page sets for the device alone, in its config overrides. */
export const DISPLAY_OVERRIDES = ['dd_rotation_option', 'dd_manual_rotation', 'dd_virtual_display_scale'] as const;
export type DisplayOverride = (typeof DISPLAY_OVERRIDES)[number];

/** The choices each display override offers, as the host settings offer them. */
export const DISPLAY_OVERRIDE_OPTIONS = Object.fromEntries(
  DISPLAY_OVERRIDES.map((key) => {
    const control = [...displaySettings, ...extensionSettings].find((setting) => setting.key === key)?.control;
    if (control?.kind !== 'select') throw new Error(`${key} is not a select setting`);
    return [key, control.options.map(({ value, label }) => ({ value, label }))];
  }),
) as Record<DisplayOverride, { value: string; label: string }[]>;

/** The boolean sound options a device sets for itself, in its config overrides. */
export const AUDIO_OVERRIDES = [
  'stream_audio',
  'play_audio_on_pc',
  'audio_night_mode',
  'audio_headphone_surround',
] as const;
export type AudioOverride = (typeof AUDIO_OVERRIDES)[number];

/** A stored sound override as its select shows it: as the host reads it, a boolean or its word. */
function shownAudio(value: unknown): '' | 'on' | 'off' {
  const on = flag(value);
  return on === null ? '' : on ? 'on' : 'off';
}

/** The couch menu options a device sets for itself, in its config overrides (`override_allowed` in overrides.rs). */
export const COUCH_OVERRIDES = [
  'couch_menu',
  'couch_menu_open_with',
  'couch_menu_controller_chord',
  'couch_menu_hold_ms',
  'couch_menu_corner_hold_ms',
  'couch_menu_keyboard_chord',
  'couch_menu_text_scale',
] as const;
export type CouchOverride = (typeof COUCH_OVERRIDES)[number];

/** The hold times the host accepts, in milliseconds, as the host settings state them. */
export const COUCH_HOLD_RANGE = { couch_menu_hold_ms: [300, 3000], couch_menu_corner_hold_ms: [500, 3000] } as const;

function couchControl(key: CouchOverride) {
  const control = basicSettings.find((setting) => setting.key === key)?.control;
  if (!control) throw new Error(`${key} is not a setting`);
  return control;
}

/** The keyboard chords the host offers. */
const keyboardChord = couchControl('couch_menu_keyboard_chord');
if (keyboardChord.kind !== 'select') throw new Error('couch_menu_keyboard_chord is not a select setting');
export const COUCH_KEYBOARD_CHORDS = keyboardChord.options.map(({ value, label }) => ({ value, label }));

/** The couch-menu text scales the host offers. */
const textScale = couchControl('couch_menu_text_scale');
if (textScale.kind !== 'select') throw new Error('couch_menu_text_scale is not a select setting');
export const COUCH_TEXT_SCALES = textScale.options.map(({ value, label }) => ({ value, label }));

/** Every non-empty combination of the ways to open the menu, in the host's order, as the select offers them. */
const openWith = couchControl('couch_menu_open_with');
if (openWith.kind !== 'flags') throw new Error('couch_menu_open_with is not a flags setting');
export const COUCH_OPEN_WITH_OPTIONS: { value: string; label: string }[] = Array.from(
  { length: 2 ** openWith.options.length - 1 },
  (_, index) => {
    const picked = openWith.options.filter((_option, bit) => ((index + 1) >> bit) & 1);
    return { value: picked.map((option) => option.value).join(','), label: picked.map((option) => option.label).join(' and ') };
  },
);

/** Whether a hold time is empty (the host's) or a whole number of milliseconds in the host's range. */
export function validCouchHold(key: keyof typeof COUCH_HOLD_RANGE, value: string): boolean {
  if (value.trim() === '') return true;
  const [min, max] = COUCH_HOLD_RANGE[key];
  return /^\d{1,4}$/.test(value.trim()) && Number(value) >= min && Number(value) <= max;
}

/** A stored couch menu override as its control shows it: the menu switch as on or off, the rest as written. */
function shownCouch(key: CouchOverride, value: unknown): string {
  if (key === 'couch_menu') return shownAudio(value);
  if (value === undefined || value === null) return '';
  return typeof value === 'string' ? value.trim() : String(value);
}

/** A stored display override as its select shows it: a number as written, a choice in lower case. */
function shownDisplay(value: unknown): string {
  return typeof value === 'number' ? String(value) : text(value).toLowerCase();
}

/**
 * The controller type a device sets for itself, in place of the host's (issue #68): Automatic
 * cannot tell a client that reports no controller type, such as a Switch running Moonlight.
 */
const gamepadSetting = basicSettings.find((setting) => setting.key === 'gamepad');
if (gamepadSetting?.control.kind !== 'select') throw new Error('gamepad is not a select setting');
export const GAMEPAD_OPTIONS = gamepadSetting.control.options.map(({ value, label }) => ({ value, label }));

/** A stored controller type as the select shows it: another host's name as the type it means. */
function shownGamepad(value: unknown): string {
  const name = text(value);
  return gamepadSetting?.aliases?.spellings?.[name] ?? name;
}

/**
 * The long-term reference frames a device sets for itself (issue #73): a Moonlight client on a
 * decoder that freezes on them can take 0 while every other device keeps the host's value.
 */
const ltrSetting = videoSettings.find((setting) => setting.key === 'amd_ltr_frames');
if (ltrSetting?.control.kind !== 'number') throw new Error('amd_ltr_frames is not a number setting');
const { min: ltrMin = 0, max: ltrMax = 0 } = ltrSetting.control;
export const LTR_FRAME_OPTIONS = Array.from({ length: ltrMax - ltrMin + 1 }, (_, index) => {
  const frames = ltrMin + index;
  return { value: String(frames), label: frames === 0 ? 'Off' : String(frames) };
});

/** Stored frames as the select shows them: anything but a choice as written, so the editor flags it. */
function shownLtrFrames(value: unknown): string {
  if (value === undefined) return '';
  return typeof value === 'string' ? value.trim() : String(value);
}

export function toDraft(client: Client): Draft {
  const sdr = flag(client.prefer_10bit_sdr);
  const stored = client.config_overrides;
  const { [STREAM_PRESET]: preset, ...rest } =
    stored && typeof stored === 'object' && !Array.isArray(stored) ? (stored as Record<string, unknown>) : {};
  const other = { ...rest };
  const storedDisplay: Partial<Record<DisplayOverride, unknown>> = {};
  for (const key of DISPLAY_OVERRIDES) {
    if (key in other) {
      storedDisplay[key] = other[key];
      delete other[key];
    }
  }
  const storedAudio: Partial<Record<AudioOverride, unknown>> = {};
  for (const key of AUDIO_OVERRIDES) {
    if (key in other) {
      storedAudio[key] = other[key];
      delete other[key];
    }
  }
  // A null is no value: sent back, it would delete the host's own for this device's streams.
  const storedAudioSink = other.audio_sink ?? undefined;
  delete other.audio_sink;
  const storedCouch: Partial<Record<CouchOverride, unknown>> = {};
  for (const key of COUCH_OVERRIDES) {
    // A null is no value: sent back, it would delete the host's own for this device's streams.
    if (other[key] != null) storedCouch[key] = other[key];
    delete other[key];
  }
  const storedGamepad = other.gamepad ?? undefined;
  delete other.gamepad;
  // A null is no value: sent back, it would delete the host's own for this device's streams.
  const storedLtrFrames = other.amd_ltr_frames ?? undefined;
  delete other.amd_ltr_frames;
  return {
    name: client.name,
    enabled: flag(client.enabled) !== false,
    perm: client.perm & PERM_ALL,
    output_name_override: text(client.output_name_override),
    display_mode: text(client.display_mode),
    always_use_virtual_display: flag(client.always_use_virtual_display) === true,
    remember_display_mode: flag(client.remember_display_mode) === true,
    remembered_resolution: text(client.remembered_resolution),
    remembered_scale: typeof client.remembered_scale === 'number' ? String(client.remembered_scale) : '',
    background_stream: flag(client.background_stream) === true,
    virtual_display_mode: choice(client.virtual_display_mode, VIRTUAL_DISPLAY_MODES),
    virtual_display_layout: choice(client.virtual_display_layout, VIRTUAL_DISPLAY_LAYOUTS),
    virtual_display_layout_set_by_user: flag(client.virtual_display_layout_set_by_user) === true,
    virtual_display_layout_learned_over: text(client.virtual_display_layout_learned_over),
    prefer_10bit_sdr: sdr === null ? '' : sdr ? 'on' : 'off',
    hdr_profile: text(client.hdr_profile),
    allow_client_commands: flag(client.allow_client_commands) !== false,
    stream_preset: savedPreset(preset),
    stored_preset: preset,
    display: Object.fromEntries(DISPLAY_OVERRIDES.map((key) => [key, shownDisplay(storedDisplay[key])])) as Record<
      DisplayOverride,
      string
    >,
    stored_display: storedDisplay,
    gamepad: shownGamepad(storedGamepad),
    stored_gamepad: storedGamepad,
    ltr_frames: shownLtrFrames(storedLtrFrames),
    stored_ltr_frames: storedLtrFrames,
    audio: Object.fromEntries(AUDIO_OVERRIDES.map((key) => [key, shownAudio(storedAudio[key])])) as Record<
      AudioOverride,
      '' | 'on' | 'off'
    >,
    stored_audio: storedAudio,
    audio_sink: text(storedAudioSink),
    stored_audio_sink: storedAudioSink,
    couch: Object.fromEntries(COUCH_OVERRIDES.map((key) => [key, shownCouch(key, storedCouch[key])])) as Record<
      CouchOverride,
      string
    >,
    stored_couch: storedCouch,
    other_overrides: other,
    // As the host reads it: only true and "true" are on, so 1 and "yes" stay off.
    host_control: client.host_control === true || client.host_control === 'true',
    // Only a JSON true counts (Client::allows_pairing_approve).
    pairing_approve: client.pairing_approve === true,
    // Only a JSON true counts, as in Vibepollo.
    allow_sleep: client.allow_sleep === true,
    // Only a JSON true counts (Client::allows_restart_shutdown); no role grants it.
    allow_restart_shutdown: client.allow_restart_shutdown === true,
    // As the host reads it (Client::allows_usb): only a JSON true.
    allow_usb: client.allow_usb === true,
    coop_join: storedCoopJoin(client.coop_join),
    shared_folders: readGrants(client.shared_folders),
    do: commandRows(client.do),
    undo: commandRows(client.undo),
  };
}

/**
 * The layout a stream learned for this device, as its label, while the host's layout still
 * lets it apply: the host ignores a learned layout once the app or host layout it replaced
 * changes, so the page must not say the device still uses it.
 */
export function learnedLayoutLabel(draft: Draft, hostLayout: string): string {
  const over = draft.virtual_display_layout_learned_over;
  if (!over || !draft.virtual_display_layout || draft.virtual_display_layout_set_by_user) return '';
  // An empty host layout is a console that has not read the setting yet: say nothing about a
  // difference it cannot know.
  if (hostLayout && over !== hostLayout) return '';
  return (
    VIRTUAL_DISPLAY_LAYOUTS.find((layout) => layout.value === draft.virtual_display_layout)?.label ??
    draft.virtual_display_layout
  );
}

type Command = { cmd: string; elevated: boolean };
export type Changes = Record<
  string,
  string | number | boolean | null | Command[] | Record<string, unknown>
>;

function commands(rows: CommandRow[]): Command[] {
  return rows.filter((row) => row.cmd.trim()).map((row) => ({ cmd: row.cmd.trim(), elevated: row.elevated }));
}

/**
 * The device's overrides: its other overrides plus its display overrides, controller type, long-term reference frames, touch and pen click delay and preset; null when
 * there are none. A preset or display override the user did not touch goes back as it was stored,
 * so a value this console cannot show (another type, an unknown name) is not rewritten or lost by
 * saving something else.
 */
function overrides(draft: Draft): Record<string, unknown> | null {
  const untouched = draft.stored_preset !== undefined && savedPreset(draft.stored_preset) === draft.stream_preset;
  const preset = untouched ? { [STREAM_PRESET]: draft.stored_preset } : draft.stream_preset ? { [STREAM_PRESET]: draft.stream_preset } : {};
  const display: Record<string, unknown> = {};
  for (const key of DISPLAY_OVERRIDES) {
    const value = draft.display[key];
    if (key in draft.stored_display && shownDisplay(draft.stored_display[key]) === value) {
      display[key] = draft.stored_display[key];
    } else if (value !== '') {
      // The angle and the scale are numbers to the host; the option is a word.
      display[key] = key === 'dd_rotation_option' ? value : Number(value);
    }
  }
  const audio: Record<string, unknown> = {};
  for (const key of AUDIO_OVERRIDES) {
    const value = draft.audio[key];
    if (key in draft.stored_audio && shownAudio(draft.stored_audio[key]) === value) {
      audio[key] = draft.stored_audio[key];
    } else if (value !== '') {
      audio[key] = value === 'on';
    }
  }
  const audioSinkUntouched =
    draft.stored_audio_sink !== undefined && text(draft.stored_audio_sink) === draft.audio_sink;
  const audioSink = audioSinkUntouched
    ? { audio_sink: draft.stored_audio_sink }
    : draft.audio_sink.trim()
      ? { audio_sink: draft.audio_sink.trim() }
      : {};
  const couch: Record<string, unknown> = {};
  for (const key of COUCH_OVERRIDES) {
    const value = draft.couch[key].trim();
    if (key in draft.stored_couch && shownCouch(key, draft.stored_couch[key]) === draft.couch[key]) {
      couch[key] = draft.stored_couch[key];
    } else if (value !== '') {
      if (key === 'couch_menu') couch[key] = value === 'on';
      else if (key === 'couch_menu_hold_ms' || key === 'couch_menu_corner_hold_ms') {
        if (validCouchHold(key, value)) couch[key] = Number(value);
      } else couch[key] = value;
    }
  }
  const gamepadUntouched = draft.stored_gamepad !== undefined && shownGamepad(draft.stored_gamepad) === draft.gamepad;
  const gamepad = gamepadUntouched ? { gamepad: draft.stored_gamepad } : draft.gamepad ? { gamepad: draft.gamepad } : {};
  const ltrUntouched = draft.stored_ltr_frames !== undefined && shownLtrFrames(draft.stored_ltr_frames) === draft.ltr_frames;
  const ltr = ltrUntouched ? { amd_ltr_frames: draft.stored_ltr_frames } : draft.ltr_frames ? { amd_ltr_frames: Number(draft.ltr_frames) } : {};
  const next = {
    ...draft.other_overrides,
    ...display,
    ...audio,
    ...audioSink,
    ...couch,
    ...gamepad,
    ...ltr,
    ...preset,
  };
  return Object.keys(next).length > 0 ? next : null;
}

/** The draft as the host stores it: null clears a per-device setting. */
function serialise(draft: Draft): Changes {
  return {
    name: draft.name.trim(),
    enabled: draft.enabled,
    perm: draft.perm,
    output_name_override: draft.output_name_override || null,
    display_mode: draft.display_mode.trim() || null,
    always_use_virtual_display: draft.always_use_virtual_display,
    remember_display_mode: draft.remember_display_mode,
    // Turning it off forgets the kept resolution and scale.
    ...(draft.remember_display_mode ? {} : { remembered_resolution: null, remembered_scale: null }),
    background_stream: draft.background_stream,
    virtual_display_mode: draft.virtual_display_mode || null,
    virtual_display_layout: draft.virtual_display_layout || null,
    // Only a layout the user picked is theirs; one the host learned from a stream is not.
    virtual_display_layout_set_by_user: draft.virtual_display_layout && draft.virtual_display_layout_set_by_user ? true : null,
    prefer_10bit_sdr: draft.prefer_10bit_sdr === '' ? null : draft.prefer_10bit_sdr === 'on',
    hdr_profile: draft.hdr_profile || null,
    allow_client_commands: draft.allow_client_commands,
    config_overrides: overrides(draft),
    // The host takes only a boolean or null here; null removes the grant.
    host_control: draft.host_control ? true : null,
    pairing_approve: draft.pairing_approve ? true : null,
    allow_sleep: draft.allow_sleep ? true : null,
    allow_restart_shutdown: draft.allow_restart_shutdown ? true : null,
    allow_usb: draft.allow_usb ? true : null,
    // null follows Launch apps; false keeps a device that launches apps out.
    coop_join: draft.coop_join,
    // null removes every grant.
    shared_folders: grantsValue(draft.shared_folders),
    // The host rejects a null command list, so an empty list is sent instead.
    do: commands(draft.do),
    undo: commands(draft.undo),
  };
}

/** Whether `after` takes a folder away or leaves only reading where `before` could write. */
export function losesFolderAccess(before: FolderGrants, after: FolderGrants): boolean {
  return Object.entries(before).some(([id, access]) => !Object.hasOwn(after, id) || (access === 'write' && after[id] === 'read'));
}

/**
 * Whether saving ends the device's running stream. The host does that only when
 * the device is turned off, loses a permission bit, loses USB devices (its attached ones go
 * with the stream) or loses access to a shared folder; other edits, including Host control,
 * apply from the next request or stream.
 */
export function savingEndsStream(connected: boolean, before: Draft, after: Draft): boolean {
  return (
    connected &&
    ((before.enabled && !after.enabled) ||
      (before.perm & ~after.perm) !== 0 ||
      (before.allow_usb && !after.allow_usb) ||
      (joinsCoop(before.perm, before.coop_join) && !joinsCoop(after.perm, after.coop_join)) ||
      losesFolderAccess(before.shared_folders, after.shared_folders))
  );
}

/** Only the keys whose stored value would change. */
export function changes(before: Draft, after: Draft): Changes {
  const old = serialise(before);
  return Object.fromEntries(
    Object.entries(serialise(after)).filter(([key, value]) => JSON.stringify(value) !== JSON.stringify(old[key])),
  );
}
