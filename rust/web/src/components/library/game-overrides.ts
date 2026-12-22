/** Game-wide stream settings only. A device profile, launch command or file
 * rule must never be counted or cleared by resetting the game's defaults. */
import type { App } from '../../lib/api';
import { OVERRIDE_ALLOWED } from '../../lib/schema/overrides.gen';
import { flagValue } from './draft.svelte';
import { isSet } from './override-cascade';

const allowed = new Set(OVERRIDE_ALLOWED);

// The game editor and the per-device preview must resolve the same stored
// setting, including older apps that spell it out outside config-overrides.
const aliases = new Map([
  ['play_audio_on_pc', 'play-audio-on-pc'],
  ['phase_lock', 'phase-lock'],
  ['hdr_peak_brightness', 'rtx-hdr-peak-brightness'],
  ['rtx_hdr', 'rtx-hdr'],
  ['rtx_hdr_sdr_brightness', 'rtx-hdr-sdr-brightness'],
  ['rtx_hdr_contrast', 'rtx-hdr-contrast'],
  ['rtx_hdr_saturation', 'rtx-hdr-saturation'],
  ['rtx_hdr_middle_gray', 'rtx-hdr-middle-gray'],
]);

export function gameLayer(app: App) {
  const values: Record<string, unknown> = { ...app['config-overrides'] };
  for (const [key, alias] of aliases) {
    if (!isSet(values[key]) && isSet(app[alias])) values[key] = app[alias];
  }
  return values;
}

/** These have their own controls in the game editor, outside config-overrides. */
const streamFields = [
  'virtual-display-mode', 'virtual-display-layout', 'display-output', 'dd-configuration-option', 'scale-factor',
  'capture-window', 'capture-window-exe', 'capture-window-title', 'capture-window-closed', 'capture-window-frame',
  'prefer-10bit-sdr', 'native-pen-touch', 'gamepad', 'frame-generation-mode', 'phase-lock',
  'play-audio-on-pc', 'audio-night-mode', 'audio-headphone-surround', 'couch-menu', 'couch-menu-open-with',
  'couch-menu-controller-chord', 'couch-menu-keyboard-chord', 'couch-menu-hold-ms', 'couch-menu-corner-hold-ms',
  'rtx-hdr', 'rtx-hdr-peak-brightness', 'rtx-hdr-sdr-brightness', 'rtx-hdr-contrast', 'rtx-hdr-saturation',
  'rtx-hdr-middle-gray', 'rtx-video', 'rtx-video-intensity', 'rtx-video-scale',
];
const optIns = ['virtual-display', 'virtual-screen', 'virtual-display-primary', 'use-app-identity', 'per-client-app-identity', 'gen1-framegen-fix'];

export function gameOverrides(app: App) {
  const keys = Object.entries(app['config-overrides'] ?? {}).filter(([key, value]) => allowed.has(key) && isSet(value)).map(([key]) => key);
  const fields = streamFields.filter(key => isSet(app[key]));
  for (const key of optIns) {
    if (flagValue(app[key], false)) fields.push(key);
  }
  const count = fields.length + keys.filter(key => !fields.includes(aliases.get(key) ?? '')).length;
  const label = count ? `${count} custom override${count === 1 ? '' : 's'}` : 'Uses blanket host defaults';
  return { keys, fields, count, label };
}

export function setGameOverride(app: App, key: string, value: string | number | boolean | undefined) {
  if (!allowed.has(key)) return;
  const alias = aliases.get(key);
  if (alias && isSet(app[alias])) {
    if (value === undefined) delete app[alias];
    else if (!isSet(app['config-overrides']?.[key])) {
      app[alias] = value;
      return;
    }
  }
  if (value !== undefined) {
    app['config-overrides'] ??= {};
    app['config-overrides'][key] = value;
  } else if (app['config-overrides']) {
    delete app['config-overrides'][key];
    if (!Object.keys(app['config-overrides']).length) delete app['config-overrides'];
  }
}

export function resetGameOverrides(app: App) {
  const { keys, fields } = gameOverrides(app);
  for (const key of keys) setGameOverride(app, key, undefined);
  for (const key of fields) delete app[key];
}
