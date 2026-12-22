// The short list for everyday use, derived from MAIN_SECTIONS (settings.toml).
// All settings and search still use the full catalog.
import type { IconName } from '../Icon.svelte';
import type { Setting } from '../../lib/settings-types';
import { SETTING as PRESET } from '../../lib/stream-presets';
import { MAIN_SECTIONS, presetOutcome } from '../../lib/schema/main';

const SECTION_META: Readonly<Record<string, { short: string; icon: IconName }>> = {
  pc: { short: 'PC', icon: 'drive' },
  picture: { short: 'Display', icon: 'monitor' },
  sound: { short: 'Audio', icon: 'sound' },
  network: { short: 'Access', icon: 'devices' },
};

export const hostSections = MAIN_SECTIONS.map((section) => ({
  id: section.id,
  title: section.title,
  short: SECTION_META[section.id]?.short ?? section.title,
  icon: SECTION_META[section.id]?.icon ?? 'settings',
  keys: section.keys,
}));

// Keep the catalog controls, host-specific display advice and details. Describe
// the effect once, beside the control, instead of adding notes below the row.
export function conciseDefault(setting: Setting, preset: string): Setting {
  switch (setting.key) {
    case 'sunshine_name':
      return { ...setting, description: 'The name devices see. Leave blank to use the Windows name.' };
    case 'dd_resolution_option':
      return { ...setting, description: 'Match the device or keep the PC’s resolution. Virtual screens match the device unless fixed.' };
    case 'virtual_display_layout':
      return { ...setting, description: 'Turn off the PC monitors while using a virtual screen, or leave them on.' };
    case PRESET:
      return { ...setting, description: presetOutcome(preset) ?? setting.description };
    case 'stream_audio':
      return { ...setting, description: 'Send sound from this PC to the streaming device.' };
    case 'stream_mic':
      return { ...setting, description: 'Allow the device to send its microphone audio to this PC.' };
    case 'enable_pairing':
      return { ...setting, description: 'Allow new devices to pair. Existing pairings stay active either way.' };
    default:
      return setting;
  }
}
