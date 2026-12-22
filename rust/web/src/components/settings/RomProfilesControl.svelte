<script lang="ts">
  import { tick } from 'svelte';
  import Button from '../Button.svelte';
  import Icon from '../Icon.svelte';
  import PathPicker from '../PathPicker.svelte';
  import { api, type ConfigValue } from '../../lib/api';
  import {
    formatExtensions,
    hasRomProfileErrors,
    newRomProfile,
    parseExtensionsText,
    readRomProfiles,
    romProfileErrors,
    type RomProfile,
  } from '../../lib/rom-profiles';

  let {
    id,
    value,
    onchange,
    oninvalid,
    hasCoverApiKey,
  }: {
    id: string;
    value: ConfigValue;
    onchange: (value: ConfigValue) => void;
    oninvalid?: (text: string | null) => void;
    hasCoverApiKey?: boolean;
  } = $props();

  let detectedCoverApiKey = $state<boolean | null>(null);
  const coverApiKeyConfigured = $derived(hasCoverApiKey ?? detectedCoverApiKey);

  $effect(() => {
    if (hasCoverApiKey !== undefined || typeof window === 'undefined') return;
    let active = true;
    api.config
      .get()
      .then((cfg) => {
        if (!active) return;
        const raw = cfg?.steamgriddb_api_key;
        detectedCoverApiKey = typeof raw === 'string' && raw.trim().length > 0;
      })
      .catch(() => {});
    return () => {
      active = false;
    };
  });

  const profileList = $derived(readRomProfiles(value));
  const profiles = $derived(profileList.profiles);
  const problems = $derived(romProfileErrors(profiles));

  // Keep raw extension input text per profile while typing so commas and spaces aren't eaten.
  let extDrafts = $state<Record<string, string>>({});
  const rowKey = (profile: RomProfile, index: number) => profile.id || profile.fresh || String(index);

  let rowsElement = $state<HTMLElement>();

  function setProfiles(next: RomProfile[]) {
    onchange(next as unknown as ConfigValue);
    oninvalid?.(hasRomProfileErrors(next) ? JSON.stringify(next) : null);
  }

  function setProfile(index: number, change: Partial<RomProfile>) {
    setProfiles(profiles.map((profile, at) => (at === index ? { ...profile, ...change } : profile)));
  }

  function editExtensions(index: number, profile: RomProfile, text: string) {
    extDrafts = { ...extDrafts, [rowKey(profile, index)]: text };
    setProfile(index, { extensions: parseExtensionsText(text) });
  }

  async function addProfile() {
    const added = newRomProfile();
    setProfiles([...profiles, added]);
    await tick();
    const rows = rowsElement?.querySelectorAll('[data-row]');
    rows?.[rows.length - 1]?.querySelector('input')?.focus();
  }

  function removeProfile(index: number) {
    const removed = profiles[index];
    if (removed) {
      const key = rowKey(removed, index);
      if (key in extDrafts) {
        const nextDrafts = { ...extDrafts };
        delete nextDrafts[key];
        extDrafts = nextDrafts;
      }
    }
    setProfiles(profiles.filter((_, at) => at !== index));
  }
</script>

<div class="rows" {id} bind:this={rowsElement}>
  {#if profileList.problem}
    <p class="error" id="{id}-unreadable">
      The saved list can’t be read, so no ROM folders are scanned: {profileList.problem}. Adding a profile here replaces it.
    </p>
  {/if}
  {#each profiles as profile, index (rowKey(profile, index))}
    {@const problem = problems[index] ?? { id: '', name: '', emulator: '', args: '', rom_dir: '', extensions: '' }}
    {@const key = rowKey(profile, index)}
    {@const extText = extDrafts[key] ?? formatExtensions(profile.extensions)}
    <div class="profile" data-row>
      <div class="cell">
        <label class="cell-label" for="{id}-{index}-name">Name<span class="visually-hidden">, profile {index + 1}</span></label>
        <input
          id="{id}-{index}-name"
          class="input"
          autocomplete="off"
          placeholder="Console or handheld"
          aria-invalid={problem.name ? 'true' : undefined}
          aria-describedby={problem.name ? `${id}-${index}-name-error` : undefined}
          value={profile.name}
          oninput={(event) => setProfile(index, { name: event.currentTarget.value })}
        />
        {#if problem.name}<p class="error cell-error" id="{id}-{index}-name-error">{problem.name}</p>{/if}
      </div>

      <div class="cell">
        <label class="cell-label" for="{id}-{index}-emulator">Emulator<span class="visually-hidden">, profile {index + 1}</span></label>
        <PathPicker kind="executable" value={profile.emulator} onpick={(emulator) => setProfile(index, { emulator })}>
          <input
            id="{id}-{index}-emulator"
            class="input mono"
            autocomplete="off"
            spellcheck="false"
            placeholder="C:\Emulators\emu.exe"
            aria-invalid={problem.emulator ? 'true' : undefined}
            aria-describedby={problem.emulator ? `${id}-${index}-emulator-error` : undefined}
            value={profile.emulator}
            oninput={(event) => setProfile(index, { emulator: event.currentTarget.value })}
          />
        </PathPicker>
        {#if problem.emulator}<p class="error cell-error" id="{id}-{index}-emulator-error">{problem.emulator}</p>{/if}
      </div>

      <div class="cell">
        <label class="cell-label" for="{id}-{index}-args">Arguments<span class="visually-hidden">, profile {index + 1}</span></label>
        <input
          id="{id}-{index}-args"
          class="input mono"
          autocomplete="off"
          spellcheck="false"
          placeholder="-f -g {'{rom}'}"
          aria-invalid={problem.args ? 'true' : undefined}
          aria-describedby={problem.args ? `${id}-${index}-args-error` : undefined}
          value={profile.args}
          oninput={(event) => setProfile(index, { args: event.currentTarget.value })}
        />
        {#if problem.args}<p class="error cell-error" id="{id}-{index}-args-error">{problem.args}</p>{/if}
      </div>

      <div class="cell">
        <label class="cell-label" for="{id}-{index}-rom-dir">ROM folder<span class="visually-hidden">, profile {index + 1}</span></label>
        <PathPicker kind="directory" value={profile.rom_dir} onpick={(rom_dir) => setProfile(index, { rom_dir })}>
          <input
            id="{id}-{index}-rom-dir"
            class="input mono"
            autocomplete="off"
            spellcheck="false"
            placeholder="D:\ROMs"
            aria-invalid={problem.rom_dir ? 'true' : undefined}
            aria-describedby={problem.rom_dir ? `${id}-${index}-rom-dir-error` : undefined}
            value={profile.rom_dir}
            oninput={(event) => setProfile(index, { rom_dir: event.currentTarget.value })}
          />
        </PathPicker>
        {#if problem.rom_dir}<p class="error cell-error" id="{id}-{index}-rom-dir-error">{problem.rom_dir}</p>{/if}
      </div>

      <div class="cell">
        <label class="cell-label" for="{id}-{index}-extensions">Extensions<span class="visually-hidden">, profile {index + 1}</span></label>
        <input
          id="{id}-{index}-extensions"
          class="input mono"
          autocomplete="off"
          spellcheck="false"
          placeholder=".nsp, .xci, .iso, .chd, .gba"
          aria-invalid={problem.extensions ? 'true' : undefined}
          aria-describedby={problem.extensions ? `${id}-${index}-extensions-error` : undefined}
          value={extText}
          oninput={(event) => editExtensions(index, profile, event.currentTarget.value)}
        />
        {#if problem.extensions}<p class="error cell-error" id="{id}-{index}-extensions-error">{problem.extensions}</p>{/if}
      </div>

      <div class="profile-foot">
        <label class="check">
          <input
            type="checkbox"
            checked={profile.recursive}
            onchange={(event) => setProfile(index, { recursive: event.currentTarget.checked })}
          />
          <span>Scan subfolders</span>
        </label>
        <div class="foot-right">
          {#if problem.id}
            <p class="error">{problem.id}</p>
          {:else}
            <span class="note">{profile.id ? `Id: ${profile.id}` : 'Gets an id when saved'}</span>
          {/if}
          <button
            type="button"
            class="remove"
            aria-label="Remove profile {index + 1}"
            title="Remove"
            onclick={() => removeProfile(index)}
          >
            <Icon name="x" size={15} />
          </button>
        </div>
      </div>
    </div>
  {:else}
    <p class="none">No ROM folder profiles configured.</p>
  {/each}
  <div>
    <Button size="sm" icon="plus" onclick={addProfile}>Add profile</Button>
  </div>
  {#if coverApiKeyConfigured === false}
    <p class="note">
      Automatic online cover art uses your SteamGridDB API key in Settings › Games › Covers (or place matching image
      files beside your ROMs).
    </p>
  {/if}
</div>

<style>
  .note,
  .error,
  .none {
    font-size: var(--text-xs);
    color: var(--muted);
    line-height: 1.45;
  }
  .error {
    color: var(--danger);
  }
  [aria-invalid='true'] {
    border-color: var(--danger);
  }
  .rows {
    display: grid;
    gap: var(--space-3);
    min-width: 0;
  }
  .profile {
    display: grid;
    gap: var(--space-1-5);
    padding: var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
    min-width: 0;
  }
  .cell {
    display: grid;
    grid-template-columns: 88px minmax(0, 1fr);
    align-items: center;
    gap: var(--space-2);
  }
  .cell-error {
    grid-column: 2;
  }
  .cell-label {
    font-size: var(--text-xs);
    font-weight: var(--weight-medium);
    color: var(--ink-2);
  }
  .profile-foot {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--space-2);
    padding-top: var(--space-1);
  }
  .foot-right {
    min-width: 0;
    display: flex;
    align-items: center;
    gap: var(--space-2);
  }
  .check {
    min-height: var(--control-height);
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    font-size: var(--text-xs);
    color: var(--ink-2);
    cursor: pointer;
  }
  .check input {
    margin: 0;
    accent-color: var(--accent);
  }
  .remove {
    display: grid;
    place-items: center;
    width: var(--control-height);
    height: var(--control-height);
    border: 1px solid transparent;
    border-radius: var(--radius);
    background: none;
    color: var(--muted);
    cursor: pointer;
  }
  .remove:hover {
    background: var(--danger-soft);
    color: var(--danger);
  }
  @media (max-width: 520px) {
    .cell {
      grid-template-columns: minmax(0, 1fr);
      gap: var(--space-1);
    }
    .cell-error {
      grid-column: 1;
    }
  }
</style>
