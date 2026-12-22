<script lang="ts">
  import Icon from '../Icon.svelte';
  import InfoTip from '../InfoTip.svelte';
  import DisplayLayoutPreview from './DisplayLayoutPreview.svelte';
  import SettingControl from './SettingControl.svelte';
  import type { ConfigValue } from '../../lib/api';
  import type { Setting } from '../../lib/settings-types';
  import { describeDefault } from './values';

  let {
    setting,
    value,
    stored,
    changed,
    previous,
    resetting,
    differs,
    compact = false,
    showKey = false,
    inactive = false,
    unavailable,
    reason,
    missing = false,
    caution,
    invalidText,
    onchange,
    onreset,
    onundo,
    oninvalid,
    daily,
    fixed,
    pnp,
    hasCoverApiKey,
  }: {
    setting: Setting;
    /** The effective value, normalised for the control. */
    value: ConfigValue;
    /** The host has a value for this key. */
    stored: boolean;
    /** Saving would change what the host stores. */
    changed: boolean;
    /** A public saved value for comparison while editing. */
    previous?: string | null;
    /** Reset to default is waiting to be saved. */
    resetting: boolean;
    /** After saving, the host would use something other than the default. */
    differs: boolean;
    /** Host defaults show the reset action beside the label and details only while editing. */
    compact?: boolean;
    /** Show the configuration key (otherwise it is in the label's tooltip). */
    showKey?: boolean;
    /** Normally hidden by the current choices, but shown in search or while edited. */
    inactive?: boolean;
    /** What this host lacks to run it (Setting.hostGated), as its tag: the row explains, and has no control. */
    unavailable?: string;
    /** Why, when the host knows (Setting.hostReason): shown in place of the setting's inactiveHint. */
    reason?: string;
    /** Empty although the current choices need a value. */
    missing?: boolean;
    /** What the current value costs the stream (Setting.cautionWhen). */
    caution?: string;
    invalidText?: string;
    onchange: (value: ConfigValue) => void;
    onreset: () => void;
    onundo: () => void;
    oninvalid: (text: string | null) => void;
    /** The daily time its control's `daily` choice keeps in another setting (SettingControl). */
    daily?: { value: string; onchange: (value: string | null) => void };
    /** The graphics card's device ID, kept for cards that share a name (SettingControl). */
    pnp?: { value: string; onchange: (value: string | null) => void };
    /** The value a select's `fixed` choice reveals, edited under the select (Setting.partOf). */
    fixed?: {
      setting: Setting;
      value: ConfigValue;
      missing: boolean;
      invalidText?: string;
      onchange: (value: ConfigValue) => void;
      oninvalid: (text: string | null) => void;
    };
    hasCoverApiKey?: boolean;
  } = $props();

  const uid = $props.id();
  const id = `${uid}-control`;
  const kind = $derived(setting.control.kind);
  const description = $derived(kind === 'rom-profiles'
    ? 'Each profile scans one folder and opens its ROMs with the chosen emulator. Games keep this PC’s stream defaults unless overridden.'
    : setting.description);
  /** Controls with several fields get a group named by the label instead of a label element. */
  const grouped = $derived(
    kind === 'list' ||
      kind === 'flags' ||
      kind === 'commands' ||
      kind === 'server-commands' ||
      kind === 'folders' ||
      kind === 'rom-profiles',
  );
  /** Wide controls (and paths with their folder browser) go under the text instead of in the control column. */
  const full = $derived(grouped || kind === 'json' || (setting.control.kind === 'text' && !!setting.control.browse));
  const fixedShown = $derived(
    Boolean(fixed && setting.control.kind === 'select' && setting.control.fixed && String(value) === setting.control.fixed.value),
  );
  const rowInvalid = $derived(invalidText ?? (fixedShown ? fixed?.invalidText : undefined));
  /** An unsaved value or invalid draft. Either can be undone. */
  const marked = $derived(changed || rowInvalid !== undefined);
  const fallback = $derived(describeDefault(setting));
  /** Reset only when it does something Undo does not. */
  const canReset = $derived(differs && !resetting && (stored || !marked));
  const hasMeta = $derived(showKey || marked || resetting || (!compact && differs));
</script>

<div
  class="setting"
  class:compact
  class:marked
  class:invalid={rowInvalid !== undefined}
  class:full
  class:switch-row={kind === 'toggle'}
  data-setting={setting.key}
>
  <div class="layout" class:has-meta={hasMeta}>
    <div class="text">
      <div class="head" title={showKey ? undefined : `Config key: ${setting.key}`}>
        <!-- The finer points beside the name's last word, never a fold of their own. -->
        <span class="name">
          {#if grouped || unavailable}
            <span class="label" id="{uid}-label">{setting.label}</span>
          {:else}
            <label class="label" for={id}>{setting.label}</label>
          {/if}{#if setting.details}<InfoTip label={setting.label} text={setting.details} />{/if}
        </span>
        {#if unavailable}<span class="tag" data-unavailable>{unavailable}</span>{/if}
        {#if setting.restart && (!compact || marked)}<span class="tag">Applies after a restart</span>{/if}
        {#if compact && canReset && !marked}
          <button type="button" class="reset" title="Reset to {fallback.text}"
            aria-label="Reset to default for {setting.label}" onclick={onreset}>
            <Icon name="refresh" size={16} />
          </button>
        {/if}
      </div>
      {#if description}<p class="description" id="{uid}-description">{description}</p>{/if}
      {#if inactive}
        <p class="dependency">{reason ?? setting.inactiveHint ?? 'This setting is conditional. Review the related choices in this category.'}</p>
      {/if}
    </div>

    <!-- Not class={kind}: "select" would pick up the global form style. -->
    <div
      class="control"
      data-kind={kind}
      role={grouped ? 'group' : undefined}
      aria-labelledby={grouped ? `${uid}-label` : undefined}
    >
      {#if !unavailable}
        <SettingControl
          {setting}
          {id}
          {value}
          {onchange}
          {invalidText}
          {oninvalid}
          {daily}
          {pnp}
          {hasCoverApiKey}
          describedby={description ? `${uid}-description` : undefined}
        />
      {/if}
      {#if fixedShown && fixed}
        <div class="fixed" data-fixed={fixed.setting.key}>
          <SettingControl
            setting={fixed.setting}
            id="{id}-fixed"
            value={fixed.value}
            onchange={fixed.onchange}
            invalidText={fixed.invalidText}
            oninvalid={fixed.oninvalid}
          />
          {#if fixed.missing && fixed.invalidText === undefined}
            <p class="required">Required: streams fail until this has a value.</p>
          {/if}
        </div>
      {/if}
      {#if missing && invalidText === undefined}
        <p class="required">Required: streams fail until this has a value.</p>
      {/if}
      {#if caution && invalidText === undefined}
        <p class="caution" data-caution>{caution}</p>
      {/if}
    </div>

    {#if setting.key === 'virtual_display_layout' && !unavailable}
      <div class="visual-preview">
        <DisplayLayoutPreview value={String(value ?? 'exclusive')} {onchange} />
      </div>
    {/if}

    {#if hasMeta}
      <div class="meta">
        {#if showKey}<code class="key">{setting.key}</code>{/if}
        {#if resetting}
          <span class="state">Resets to the default when saved</span>
        {:else if marked}
          <span class="state">{rowInvalid !== undefined ? 'Needs correction' : 'Unsaved change'}</span>
        {/if}
        {#if marked && previous}
          <span class="previous">Saved <bdi>{previous}</bdi></span>
        {/if}
        {#if marked || resetting}
          <button type="button" class="link" onclick={onundo}>
            Undo<span class="visually-hidden">{` ${setting.label}`}</span>
          </button>
        {/if}
        {#if !compact && differs && !resetting && (!marked || previous !== fallback.text)}
          <span>Default: <span class="default" class:mono={fallback.literal}>{fallback.text}</span></span>
        {/if}
        {#if !compact && canReset}
          <button type="button" class="link" onclick={onreset}>
            Reset to default<span class="visually-hidden">{` for ${setting.label}`}</span>
          </button>
        {/if}
      </div>
    {/if}
  </div>
</div>

<style>
  .fixed {
    margin-top: 0.5rem;
  }
  .visual-preview {
    grid-column: 1 / -1;
    max-width: 520px;
  }
  .setting {
    container: setting / inline-size;
    min-width: 0;
    scroll-margin-block: var(--sticky-offset, var(--space-4)) 144px;
  }
  .layout {
    display: grid;
    grid-template-columns: minmax(0, 1fr) 320px;
    grid-template-areas: 'text control';
    align-items: start;
    gap: var(--space-1-5) var(--space-6);
    padding: var(--space-4) var(--space-5);
  }
  .compact .layout {
    padding-block: calc(var(--space-4) + var(--space-1));
    grid-template-columns: minmax(0, 1fr) minmax(250px, 36%);
  }
  .compact .layout:not(.has-meta) { align-items: center; }
  .reset {
    display: inline-grid;
    place-items: center;
    width: var(--control-height);
    height: var(--control-height);
    margin-block: calc((var(--space-5) - var(--control-height)) / 2);
    border-radius: var(--radius);
    background: transparent;
    border: 0;
    color: var(--muted);
    cursor: pointer;
  }
  .reset:hover { color: var(--ink); background: var(--sunken); }
  .has-meta {
    grid-template-rows: auto 1fr;
    grid-template-areas:
      'text control'
      'meta control';
  }
  .marked .layout {
    box-shadow: var(--mark-accent);
  }
  .previous bdi { color: var(--ink); font-weight: var(--weight-medium); }
  .invalid .layout {
    box-shadow: var(--mark-danger);
  }
  .text {
    grid-area: text;
    display: grid;
    gap: 3px;
    min-width: 0;
    align-content: start;
  }
  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1) var(--space-2);
    min-height: 22px;
  }
  .name {
    min-width: 0;
  }
  .label {
    font-weight: var(--weight-semibold);
    font-size: var(--text);
    line-height: 1.35;
  }
  label.label {
    cursor: pointer;
  }
  .tag {
    padding-inline-start: var(--space-2);
    border-inline-start: 1px solid var(--line);
    font-size: var(--text-xs);
    line-height: 18px;
    color: var(--muted);
    max-width: 100%;
  }
  .description {
    font-size: var(--text-sm);
    color: var(--muted);
    line-height: 1.45;
    max-width: 68ch;
  }
  .dependency {
    margin-top: 2px;
    color: var(--ink-2);
    font-size: var(--text-xs);
    line-height: 1.45;
    padding-left: var(--space-2);
    border-left: 2px solid var(--line-strong);
  }
  .meta {
    grid-area: meta;
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    gap: 2px var(--space-3);
    min-width: 0;
    font-size: var(--text-xs);
    color: var(--muted);
  }
  .key {
    color: var(--ink-2);
    overflow-wrap: anywhere;
  }
  .state {
    color: var(--accent-text);
    font-weight: var(--weight-semibold);
  }
  .invalid .state {
    color: var(--danger);
  }
  .default {
    color: var(--ink-2);
    overflow-wrap: anywhere;
  }
  .link {
    min-height: var(--control-height);
    min-width: var(--control-height);
    border: 0;
    padding: 0;
    background: none;
    color: var(--ink-2);
    font-weight: var(--weight-medium);
    font-size: var(--text-sm);
    text-decoration: underline;
    text-underline-offset: 2px;
    cursor: pointer;
  }
  .link:hover {
    color: var(--ink);
  }
  .control {
    grid-area: control;
    display: grid;
    gap: var(--space-1-5);
    min-width: 0;
  }
  .switch-row .control {
    justify-self: end;
    padding-top: 1px;
  }
  .required,
  .caution {
    font-size: var(--text-xs);
    line-height: 1.45;
    color: var(--warn);
    font-weight: var(--weight-medium);
  }
  /* Lists, commands and JSON: the control spans the row under the text. */
  .full .layout {
    grid-template-columns: minmax(0, 1fr);
    grid-template-rows: none;
    grid-template-areas:
      'text'
      'control';
    row-gap: var(--space-2);
  }
  .full .has-meta {
    grid-template-areas:
      'text'
      'control'
      'meta';
  }
  .full .control {
    max-width: 760px;
  }
  @container setting (max-width: 620px) {
    .layout, .compact .layout {
      grid-template-columns: minmax(0, 1fr);
      grid-template-rows: none;
      grid-template-areas:
        'text'
        'control';
      gap: var(--space-2);
      padding: var(--space-4);
    }
    .layout.has-meta {
      grid-template-areas:
        'text'
        'control'
        'meta';
    }
    /* A switch stays beside its label, as on a phone's own settings. */
    .switch-row .layout, .compact.switch-row .layout:not(.has-meta) {
      align-items: start;
      grid-template-columns: minmax(0, 1fr) auto;
      grid-template-areas: 'text control';
      column-gap: var(--space-4);
    }
    .switch-row .layout.has-meta {
      grid-template-areas:
        'text control'
        'meta meta';
    }
  }
</style>
