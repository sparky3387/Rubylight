// Generated from rust/core/config/settings.toml by tools/generated_docs.py; do not edit by hand.
import type { Setting } from '../settings-types';

export interface MainSection {
  id: string;
  title: string;
  description: string;
  keys: readonly string[];
}

export const MAIN_SECTIONS: readonly MainSection[] = [
  {
    id: 'pc',
    title: 'General',
    description: 'PC name shown to paired devices.',
    keys: ['sunshine_name'],
  },
  {
    id: 'picture',
    title: 'Picture',
    description: 'Quality preset and display behavior.',
    keys: ['stream_preset', 'virtual_display_mode', 'virtual_display_layout'],
  },
  {
    id: 'sound',
    title: 'Audio',
    description: 'Stream audio to your device.',
    keys: ['stream_audio'],
  },
  {
    id: 'network',
    title: 'Network & access',
    description: 'Allow new devices to pair.',
    keys: ['enable_pairing'],
  },
];

export const UPDATE_KEYS: readonly string[] = ['updates'];
export const MAIN_KEYS: readonly string[] = MAIN_SECTIONS.flatMap((section) => section.keys);
export const MAIN_BUDGET = 12;

export const ALWAYS_ON: readonly string[] = [];
export const DIAGNOSTICS: readonly string[] = [];
export const DEBUG_GROUP = 'Debug switches';
export const ORIGIN_CATEGORY: Readonly<Record<string, Setting['category']>> = {  };

export const TRAILING_GROUPS: ReadonlySet<string> = new Set(['Key remapping', 'AMD AMF', 'NVIDIA NVENC', 'RTSS', 'Ports and addresses', 'Console']);
export const FOLDED_GROUPS: ReadonlySet<string> = new Set(['Updates', 'Sleep and wake', 'Privacy', 'Tray', 'Hardware metrics', 'Resolution and refresh rate', 'HDR', 'RTX HDR', 'Codecs', 'Bitrate and network', 'Frame pacing', 'Frame limiter', 'Encoder', 'RTX Video enhancement', 'Capture', 'After a stream', 'Remote monitors', 'Stream DVR and clips', 'Audio devices', 'Virtual speakers', 'Keyboard', 'Mouse, pen and touch', 'Controllers', 'Couch menu', 'Steam Deck and back grips', 'USB devices', 'Library sync', 'Steam options', 'Epic Games options', 'Battle.net options', 'Microsoft Store and Xbox options', 'EA app options', 'Ubisoft Connect options', 'GOG options', 'Playnite', 'Game folders', 'ROM folders', 'Covers', 'Play together', 'Lossless Scaling', 'Commands around every app', 'Commands from devices', 'Streams', 'WebRTC', 'File transfer', 'Shared folders', 'Clipboard']);
export const GAMES_PAGE_KEYS: readonly string[] = ['steam_enabled', 'steam_include_tools', 'steam_include_shortcuts', 'steam_exclude_games', 'library_epic_enabled', 'epic_exclude_games', 'library_battlenet_enabled', 'battlenet_exclude_games', 'library_microsoft_enabled', 'microsoft_exclude_games', 'library_ea_enabled', 'ea_exclude_games', 'library_ubisoft_enabled', 'ubisoft_exclude_games', 'library_gog_enabled', 'gog_exclude_games'];
export const GAMES_PAGE_KEY_SET: ReadonlySet<string> = new Set(GAMES_PAGE_KEYS);
