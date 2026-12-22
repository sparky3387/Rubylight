import type { Setting } from '../../lib/settings-types';

/** A tab or topic a setting shows under: search matches its name and id. */
export interface Topic {
  id: string;
  label: string;
}

export function searchWords(query: string): string[] {
  return query.trim().toLowerCase().split(/\s+/).filter(Boolean);
}

export function matchesWords(text: string, words: readonly string[]): boolean {
  const lower = text.toLowerCase();
  return words.every((word) => lower.includes(word));
}

/**
 * Every setting the query finds, in schema order. A setting matches through
 * any of the categories it is shown under (its own and its settings group).
 */
export function searchSettings(
  settings: readonly Setting[],
  categoriesOf: (setting: Setting) => readonly Topic[],
  query: string,
): Setting[] {
  const words = searchWords(query);
  if (!words.length) return [];
  return settings.filter((setting) => categoriesOf(setting).some((category) => matchesSetting(setting, category, words)));
}

// The defaults page names outcomes that may differ from the detailed catalog.
const aliases: Record<string, string> = {
  sunshine_name: 'host name',
  dd_resolution_option: 'stream resolution match device keep current',
  virtual_display_layout: 'monitors while streaming turn off stay on',
  stream_preset: 'video encoder quality',
  enable_pairing: 'network access',
};

/** Search what users see, including choices inside menus and category context. */
export function matchesSetting(setting: Setting, category: Topic, words: readonly string[]): boolean {
  const options = setting.control.kind === 'select'
    ? setting.control.options.flatMap((option) => [option.label, option.value])
    : [];
  return matchesWords([
    setting.label, setting.key, setting.key.replaceAll('_', ' '), setting.description, setting.details,
    // Broad category descriptions mention unrelated choices (for example all
    // GPU vendors under Encoders), so use the category name and group instead.
    setting.group, setting.inactiveHint, category.label, category.id, aliases[setting.key], ...options,
  ].join('\n'), words);
}
