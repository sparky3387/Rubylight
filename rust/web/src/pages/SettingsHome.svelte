<script lang="ts">
  import { onMount, tick } from 'svelte';
  import Banner from '../components/Banner.svelte';
  import Button from '../components/Button.svelte';
  import Dialog from '../components/Dialog.svelte';
  import Icon, { type IconName } from '../components/Icon.svelte';
  import PageHeader from '../components/PageHeader.svelte';
  import Disclosure from '../components/Disclosure.svelte';
  import { conciseDefault, hostSections } from '../components/settings/host-defaults';
  import UpdatesPanel from '../components/maintenance/UpdatesPanel.svelte';
  import { reason } from '../components/maintenance/util';
  import SaveBar from '../components/settings/SaveBar.svelte';
  import SettingRow from '../components/settings/SettingRow.svelte';
  import WakeRow from '../components/settings/WakeRow.svelte';
  import { matchesWords, searchSettings, searchWords } from '../components/settings/search';
  import {
    confirmDiscardChanges,
    confirmRestartHost,
    focusSettingRow,
    isPlainClick,
  } from '../components/settings/settings-page';
  import {
    applyChanges,
    cautionPairs,
    cautionsPending,
    computeChanges,
    currentValues,
    differsFromDefault,
    dismissCautions,
    effective,
    handSetCautions,
    has,
    isSet,
    normalise,
    reviewValue,
    sameValue,
    settingsOnly,
    virtualDisplayUsed,
    withHostGates,
    type Edits,
  } from '../components/settings/values';
  import { api, type Config, type ConfigValue } from '../lib/api';
  import { confirm, failed, notify } from '../lib/feedback.svelte';
  import { guardNavigation, link, navigate, route } from '../lib/router.svelte';
  import { UPDATE_KEYS, onHome } from '../lib/schema/main';
  import { categoriesOf, groupAnchor, placeOf, placeText, schema } from '../lib/settings-schema';
  import { session as host } from '../lib/session.svelte';
  import type { Setting } from '../lib/settings-types';
  import { SETTING as PRESET, covered, presetById, presetId, presetNotice, withPreset } from '../lib/stream-presets';

  const RESULTS = 8;

  let stored = $state<Config | null>(null);
  let loadError = $state('');
  let edits = $state<Edits>({});
  let invalid = $state<Record<string, string>>({});
  let query = $state('');
  let maintenance = $state(false);
  let reviewOpen = $state(false);
  let saving = $state(false);
  let saveError = $state('');
  let saved = $state(false);
  let restarting = $state(false);
  let latestLoad = 0;

  const config = $derived(stored ?? {});
  const preset = $derived(presetById(presetId(has(edits, PRESET) ? edits[PRESET] : config[PRESET])));
  const presetProblem = $derived(presetNotice(has(edits, PRESET) ? edits[PRESET] : config[PRESET]));
  const described = $derived(withPreset(schema.settings, preset.id));
  const defaults: ReadonlyMap<string, Setting> = $derived(new Map(described.map((setting) => [setting.key, setting])));
  // What this PC can run decides which encoder, NVIDIA and virtual display settings apply, as in All settings.
  const values = $derived(withHostGates(currentValues(described, edits, config), host.metadata));
  const hasCoverApiKey = $derived(Boolean(String(values.steamgriddb_api_key ?? '').trim()));
  const changes = $derived(stored ? computeChanges(defaults, edits, stored, new Set(covered)) : {});
  const pending = $derived(new Set([...Object.keys(changes), ...Object.keys(invalid)]));
  $effect(() => { if (!pending.size) saveError = ''; });
  const invalidCount = $derived(Object.keys(invalid).length);

  // ---------- settings set by hand to a value that costs the stream ----------

  const cautions = $derived(
    stored === null
      ? []
      : handSetCautions(described, values, edits, config),
  );
  // Dismissing remembers the costly values shown; only a new one shows the banner again.
  const CAUTIONS_DISMISSED = 'rubylight.settings.cautions-dismissed';
  const pairs = $derived(cautionPairs(cautions, values));
  let dismissed = $state<string[]>(readDismissed());
  function readDismissed(): string[] {
    // A browser that blocks site data throws on localStorage: dismissing then lasts for this visit.
    try {
      const saved: unknown = JSON.parse(localStorage.getItem(CAUTIONS_DISMISSED) ?? '[]');
      return Array.isArray(saved) ? saved.filter((pair): pair is string => typeof pair === 'string') : [];
    } catch {
      return [];
    }
  }
  function dismiss() {
    dismissed = dismissCautions(pairs, dismissed);
    try {
      localStorage.setItem(CAUTIONS_DISMISSED, JSON.stringify(dismissed));
    } catch {
      // Kept for this visit only.
    }
  }

  // Monitors only turn off around a virtual display, which this Windows may not run.
  const applies = (key: string) => key !== 'virtual_display_layout' || virtualDisplayUsed(values) || pending.has(key);

  const sections = $derived(
    hostSections.map((section) => ({
      ...section,
      settings: section.keys
        .map((key) => defaults.get(key))
        .filter((setting): setting is Setting => !!setting && applies(setting.key))
        .map((setting) => conciseDefault(
          onHome(setting, normalise(setting, effective(setting, edits, config)), values, host.metadata?.virtual_display),
          preset.id,
        )),
    })),
  );

  const updates = $derived(described.filter((setting) => UPDATE_KEYS.includes(setting.key)));
  const reviewSettings = $derived([...sections.flatMap((section) => section.settings), ...updates]);
  const tuned = $derived(described.filter((setting) =>
    covered.includes(setting.key) && isSet(setting, edits, config) && differsFromDefault(setting, edits, config),
  ));

  // ---------- search: every key, opened in All settings ----------

  // Settings named after the query first, then the rest in schema order.
  const results = $derived.by(() => {
    const words = searchWords(query);
    const named = (setting: Setting) => {
      if (setting.key === query.trim().toLowerCase()) return 0;
      return matchesWords(setting.label, words) ? 1 : 2;
    };
    return searchSettings(schema.settings, categoriesOf, query).sort((a, b) => named(a) - named(b));
  });
  const target = (setting: Setting) =>
    `/settings/${placeOf(setting).tab}?setting=${encodeURIComponent(setting.key)}`;

  function searchKey(event: KeyboardEvent) {
    if (event.isComposing || event.altKey || event.ctrlKey || event.metaKey || event.shiftKey) return;
    if (event.key === 'Escape') {
      query = '';
    } else if (event.key === 'Enter' && results[0]) {
      event.preventDefault();
      navigate(target(results[0]));
    } else if (event.key === 'ArrowDown' && results.length) {
      event.preventDefault();
      document.querySelector<HTMLElement>('#setting-results a')?.focus();
    }
  }

  function jump(event: MouseEvent, id: string) {
    if (!isPlainClick(event)) return;
    event.preventDefault();
    query = '';
    history.replaceState(history.state, '', '#' + id);
    void tick().then(() => {
      const section = document.getElementById(id);
      section?.focus({ preventScroll: true });
      section?.scrollIntoView({ block: 'start' });
    });
  }
  async function editReviewed(key: string) {
    reviewOpen = false;
    if (UPDATE_KEYS.includes(key)) maintenance = true;
    query = '';
    await tick();
    focusSettingRow(key);
  }

  /** Where a tab's group is in All settings, such as This PC › Sleep and wake. */
  const inAllSettings = (tab: string, group: string) => `/settings/${tab}#${groupAnchor(group)}`;

  // Sign-in and security moved to All settings › Advanced; older links to it go there.
  const MOVED: Record<string, string> = {
    security: inAllSettings('advanced', 'Sign-in and security'),
    games: '/settings/games',
  };

  // ---------- loading and saving: the same PATCH of changed keys as All settings ----------

  async function load() {
    const id = ++latestLoad;
    try {
      const next = settingsOnly(await api.config.get());
      if (id !== latestLoad) return;
      stored = next;
      loadError = '';
    } catch (error) {
      if (id === latestLoad) loadError = reason(error);
    }
  }

  onMount(() => {
    const moved = MOVED[location.hash.slice(1)];
    if (moved) {
      navigate(moved, { replace: true });
      return;
    }
    void load();
  });

  // The page fills in after the first load, so a link to a section scrolls once it is there.
  let scrolled = false;
  $effect(() => {
    if (stored === null || scrolled) return;
    scrolled = true;
    const id = location.hash.slice(1);
    if (id === 'updates' || id === 'maintenance') maintenance = true;
    if (id) void tick().then(() => document.getElementById(id)?.scrollIntoView());
  });

  function edit(key: string, value: ConfigValue) {
    edits[key] = value;
  }
  function reset(key: string) {
    edits[key] = null;
    delete invalid[key];
  }
  function undo(key: string) {
    delete edits[key];
    delete invalid[key];
  }
  function setInvalid(key: string, text: string | null) {
    if (text === null) delete invalid[key];
    else invalid[key] = text;
  }

  async function discard() {
    if (!(await confirmDiscardChanges(pending.size))) return;
    edits = {};
    invalid = {};
  }

  async function save() {
    const base = stored;
    if (!base || saving || pending.size === 0 || invalidCount > 0) return;
    const body = $state.snapshot(changes) as Config;
    const submitted = $state.snapshot(edits) as Edits;
    reviewOpen = false;
    saving = true;
    saveError = '';
    latestLoad++;
    try {
      const result = await api.config.patch(body);
      stored = applyChanges(stored ?? base, body);
      for (const [key, value] of Object.entries(submitted)) {
        if (has(edits, key) && sameValue(edits[key], value)) delete edits[key];
      }
      const needsRestart = result.restart_required !== false;
      const restartNote = needsRestart || saved ? ' Restart Rubylight for earlier changes to apply.' : '';
      if (needsRestart) saved = true;
      // One notice for the save: a warning wins, with the restart note in the same text.
      if (result.warning) notify(result.warning + restartNote, 'warn', 8000);
      else if (!needsRestart) notify(saved ? 'Settings saved. Restart Rubylight for earlier changes to apply.' : 'Settings saved.', 'ok');
      void load();
    } catch (error) {
      if (pending.size) saveError = reason(error);
      else failed('Saving settings failed', error, 'danger');
    } finally {
      saving = false;
    }
  }

  async function restart() {
    if (!(await confirmRestartHost())) return;
    restarting = true;
    try {
      await api.host.restart();
      saved = false;
      notify('Rubylight is restarting. This console reconnects when Rubylight is back.', 'info', 8000);
    } catch (error) {
      failed('Restart failed', error);
    } finally {
      restarting = false;
    }
  }

  // Unsaved changes live on this page only, so leaving it asks first.
  $effect(() => {
    if (pending.size === 0) return;
    const warn = (event: BeforeUnloadEvent) => event.preventDefault();
    window.addEventListener('beforeunload', warn);
    const unguard = guardNavigation((to) =>
      to.split(/[?#]/)[0] === route.path
        ? true
        : confirm({
            title: 'Leave without saving?',
            message: `${pending.size} unsaved ${pending.size === 1 ? 'change is' : 'changes are'} lost.`,
            confirm: 'Leave',
            danger: true,
          }),
    );
    return () => {
      window.removeEventListener('beforeunload', warn);
      unguard();
    };
  });
</script>

{#snippet row(setting: Setting)}
  <SettingRow
    compact
    {setting}
    value={normalise(setting, effective(setting, edits, config))}
    stored={has(config, setting.key)}
    changed={has(changes, setting.key)}
    previous={pending.has(setting.key) ? reviewValue(setting, config[setting.key]) : null}
    resetting={edits[setting.key] === null && has(config, setting.key)}
    differs={differsFromDefault(setting, edits, config)}
    {hasCoverApiKey}
    invalidText={invalid[setting.key]}
    onchange={(value) => edit(setting.key, value)}
    onreset={() => reset(setting.key)}
    onundo={() => undo(setting.key)}
    oninvalid={(text) => setInvalid(setting.key, text)}
  />
  {#if setting.key === PRESET}
    {#if presetProblem}
      <p class="note error" role="alert"><strong>Not a preset.</strong> {presetProblem}</p>
    {/if}
    {#if tuned.length}
      <p class="note">Manual settings take priority over this preset for {tuned.map(item => item.label).join(', ')}.</p>
    {/if}
  {/if}
{/snippet}

{#snippet destination(href: string, icon: IconName, label: string, detail?: string)}
  <a class="destination" {href} use:link>
    <Icon name={icon} size={20} />
    <span>{label}{#if detail}<small>{detail}</small>{/if}</span>
    <Icon name="chevron" size={18} />
  </a>
{/snippet}

<div class="page">
  <PageHeader title="Blanket host defaults" subtitle="Applies to all streams from this PC unless a game or device overrides a setting.">
    {#snippet actions()}
      <div class="search">
        <Icon name="search" size={18} />
        <input
          class="input"
          type="search"
          placeholder="Search all settings"
          aria-label="Search all settings"
          aria-controls={query.trim() ? 'setting-results' : undefined}
          onkeydown={searchKey}
          autocomplete="off"
          spellcheck="false"
          bind:value={query}
        />
      </div>
    {/snippet}
  </PageHeader>

  {#if query.trim()}
    <div id="setting-results" class="results" role="region" aria-label="Matching settings">
      {#if results.length === 0}
        <p class="empty" role="status">No setting matches “{query.trim()}”. Search looks at names, config keys, descriptions and menu choices.</p>
      {:else}
        <p class="count" role="status">
          {#if results.length > RESULTS}
            Showing {RESULTS} of {results.length} settings
          {:else}
            {results.length} {results.length === 1 ? 'setting' : 'settings'}
          {/if}
        </p>
        <ul>
          {#each results.slice(0, RESULTS) as setting (setting.key)}
            <li>
              <a href={target(setting)} use:link>
                <span class="result-label">{setting.label}</span>
                <span class="where">{placeText(setting)}</span>
                <Icon name="chevron" size={16} />
              </a>
            </li>
          {/each}
        </ul>
        {#if results.length > RESULTS}
          <a class="more" href="/settings/pc?q={encodeURIComponent(query.trim())}" use:link>
            Show all {results.length} results<Icon name="chevron" size={14} />
          </a>
        {/if}
      {/if}
    </div>
  {/if}

  {#if loadError}
    <div class="notice danger load-error" role="alert">
      <span>{stored ? 'Could not refresh the settings' : 'Could not load the settings'}: {loadError}</span>
      <Button size="sm" onclick={load}>Retry</Button>
    </div>
  {/if}

  {#if cautionsPending(pairs, dismissed)}
    <div class="cautions" data-cautions>
      <Banner
        tone="warn"
        title={cautions.length === 1 ? 'A changed setting has a cost or a risk' : `${cautions.length} changed settings have a cost or a risk`}
        ondismiss={dismiss}
      >
        <ul>
          {#each cautions as { setting, text } (setting.key)}
            <li><a href={target(setting)} use:link>{setting.label}</a>: {text}</li>
          {/each}
        </ul>
      </Banner>
    </div>
  {/if}

  {#if stored}
    <nav class="shortcuts" aria-label="Host defaults">
      {#each sections as section (section.id)}
        <a href="#{section.id}" aria-label="Jump to {section.title}" onclick={(event) => jump(event, section.id)}>{section.short}</a>
      {/each}
    </nav>

    <div class="defaults">
      {#each sections as section (section.id)}
        <section id={section.id} class="anchor" tabindex="-1">
          <h2><Icon name={section.icon} size={21} />{section.title}</h2>
          <div class="rows">
            {#each section.settings as setting (setting.key)}{@render row(setting)}{/each}
          </div>
        </section>
      {/each}
    </div>

    <div class="secondary">
      <Disclosure title="Advanced settings" flush>
        {@render destination('/settings/pc', 'settings', 'All settings')}
        {@render destination(inAllSettings('picture', 'Resolution and refresh rate'), 'monitor', 'Resolution and refresh rate')}
        {@render destination('/settings/picture?setting=encoder', 'film', 'Video encoder')}
        {@render destination('/settings/sound', 'gamepad', 'Sound and controllers')}
        {@render destination('/settings/network', 'devices', 'Network and sharing')}
        {@render destination(inAllSettings('advanced', 'Sign-in and security'), 'lock', 'Sign-in and security')}
      </Disclosure>
      <Disclosure title="Overrides & ROM profiles" flush>
        {@render destination('/library', 'gamepad', 'Per-game overrides',
          'Choose a game to change just that game. Other games keep their defaults.')}
        {@render destination('/devices', 'devices', 'Device overrides',
          'Change one device’s defaults. A game’s own choices take priority.')}
        {@render destination('/settings/games?setting=library_rom_profiles', 'folder', 'ROM folder profiles',
          'Choose emulators and scan folders. Stream defaults stay the same.')}
      </Disclosure>
      <Disclosure id="maintenance" title="Wake & updates" bind:open={maintenance} flush>
        {#if maintenance}
          <WakeRow details={inAllSettings('pc', 'Sleep and wake')} />
          <UpdatesPanel id="updates" more={inAllSettings('pc', 'Updates')}>
            {#snippet settings()}
              <div class="rows">
                {#each updates as setting (setting.key)}{@render row(setting)}{/each}
              </div>
            {/snippet}
          </UpdatesPanel>
        {/if}
      </Disclosure>
    </div>
  {:else if !loadError}
    <p class="placeholder muted" role="status">Loading settings…</p>
  {/if}

  {#if stored}
    <SaveBar
      pending={pending.size}
      invalid={invalidCount}
      {saving}
      {saveError}
      {saved}
      {restarting}
      onreview={() => (reviewOpen = true)}
      ondiscard={discard}
      onsave={save}
      onrestart={restart}
      ondismiss={() => (saved = false)}
    />
  {/if}
</div>

<Dialog bind:open={reviewOpen} title={invalidCount ? 'Review errors' : 'Review changes'}
  description="Choose a setting to edit or undo it before saving.">
  <ul class="review">
    {#each reviewSettings.filter((item) => pending.has(item.key)) as setting (setting.key)}
      {@const before = reviewValue(setting, config[setting.key])}
      {@const after = reviewValue(setting, changes[setting.key])}
      <li>
        <button type="button" onclick={() => editReviewed(setting.key)}>
          <span class="change">
            <strong>{setting.label}</strong>
            {#if has(invalid, setting.key)}
              <span class="error">Needs correction</span>
            {:else}
              <span class="delta">
                <span><span class="visually-hidden">Saved </span>{before ?? 'Custom'}</span>
                <Icon name="chevron" size={16} />
                <bdi><span class="visually-hidden">New </span>{after ?? 'Custom'}</bdi>
              </span>
            {/if}
            {#if changes[setting.key] === null}<span>Resets to the default when saved</span>{/if}
            {#if setting.restart}<span>Applies after a restart</span>{/if}
          </span>
          <Icon name="edit" size={17} />
        </button>
      </li>
    {/each}
  </ul>
  {#snippet actions()}
    <Button onclick={() => (reviewOpen = false)}>Keep editing</Button>
    <Button variant="primary" disabled={invalidCount > 0} onclick={save}>{saveError ? 'Retry save' : 'Save changes'}</Button>
  {/snippet}
</Dialog>

<style>
  .page {
    display: grid;
    gap: var(--space-5);
    min-width: 0;
    width: min(100%, 1060px);
    margin-inline: auto;
    grid-template-columns: minmax(0, 1fr);
  }
  .defaults, .secondary, .results {
    min-width: 0;
    background: var(--panel);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
  }
  .anchor {
    display: grid;
    grid-template-columns: 220px minmax(0, 1fr);
    min-width: 0;
    scroll-margin-top: var(--sticky-offset, var(--space-4));
  }
  .anchor + .anchor, .rows > :global(.setting + .setting), .destination + .destination {
    border-top: 1px solid var(--line);
  }
  h2 {
    display: flex;
    align-items: center;
    align-self: start;
    gap: var(--space-2);
    padding: calc(var(--space-4) + var(--space-1)) 0 var(--space-5) var(--space-5);
    font-size: var(--text-md);
  }
  h2 :global(svg), .destination :global(svg) { flex: none; color: var(--ink-2); }
  .rows { min-width: 0; }
  .secondary > :global(.disclosure.card) {
    background: none;
    border: 0;
    border-radius: 0;
  }
  .secondary > :global(.disclosure + .disclosure) { border-top: 1px solid var(--line); }
  .secondary :global(.disclosure.card > summary) {
    min-height: 60px;
    padding-inline: var(--space-5);
    border-radius: 0;
  }
  .secondary :global(.disclosure.card:first-child > summary) {
    border-radius: var(--radius-lg) var(--radius-lg) 0 0;
  }
  .secondary :global(.disclosure.card:last-child:not([open]) > summary) {
    border-radius: 0 0 var(--radius-lg) var(--radius-lg);
  }
  .secondary :global(.disclosure.card > summary .title) {
    font-weight: var(--weight-semibold);
  }
  .secondary :global(.panel) {
    border: 0;
    border-top: 1px solid var(--line);
    border-radius: 0;
  }
  .destination {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr) auto;
    align-items: center;
    gap: var(--space-3);
    min-height: var(--control-height);
    padding: var(--space-4) var(--space-5);
    text-decoration: none;
    font-weight: var(--weight-medium);
  }
  .destination:hover { background: var(--sunken); }
  .destination small {
    display: block;
    margin-top: 2px;
    font-size: var(--text-sm);
    font-weight: var(--weight-regular);
    color: var(--muted);
  }
  .note {
    margin: 0;
    padding: 0 var(--space-5) var(--space-3);
    color: var(--muted);
    font-size: var(--text-sm);
  }
  .note.error,
  .note.error strong {
    color: var(--danger);
  }
  .cautions a {
    display: inline-flex;
    align-items: center;
    min-height: var(--control-height);
    min-width: var(--control-height);
  }
  .cautions ul {
    margin: 0;
    padding-left: var(--space-4);
    display: grid;
    gap: var(--space-1);
  }
  .placeholder {
    padding: var(--space-5);
    font-size: var(--text-sm);
  }
  .load-error {
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
  }
  .shortcuts {
    display: none;
    justify-content: space-between;
    gap: var(--space-1);
    flex-wrap: wrap;
  }
  .shortcuts a {
    display: inline-flex;
    min-height: var(--control-height);
    min-width: var(--control-height);
    align-items: center;
    justify-content: center;
    padding-inline: var(--space-1);
    font-weight: var(--weight-medium);
    color: var(--ink-2);
    text-decoration: none;
    border-radius: var(--radius);
  }
  .shortcuts a:hover { background: var(--panel); color: var(--ink); }
  .search {
    width: 320px;
    max-width: 100%;
    position: relative;
    color: var(--muted);
  }
  .search :global(svg) {
    position: absolute;
    left: var(--space-3);
    top: 50%;
    transform: translateY(-50%);
    pointer-events: none;
  }
  .search .input {
    padding-left: calc(var(--space-6) + var(--space-2));
  }
  .results { display: grid; }
  .results li a {
    grid-template-columns: minmax(0, 1fr) auto;
    align-items: center;
    column-gap: var(--space-3);
  }
  .results li a :global(svg) { grid-area: 1 / 2 / span 2; }
  .results ul {
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .results li + li {
    border-top: 1px solid var(--line);
  }
  .results a {
    display: grid;
    gap: 2px;
    padding: var(--space-3) var(--space-4);
    min-height: var(--control-height);
    color: var(--ink);
    text-decoration: none;
  }
  .results a:hover,
  .results a:focus-visible {
    background: var(--sunken);
  }
  .result-label {
    font-weight: var(--weight-medium);
  }
  .where {
    font-size: var(--text-sm);
    color: var(--muted);
  }
  .count,
  .empty {
    margin: 0;
    padding: var(--space-3) var(--space-4);
    font-size: var(--text-sm);
    color: var(--muted);
  }
  .count {
    padding-bottom: var(--space-1);
  }
  .results .more {
    display: flex;
    align-items: center;
    gap: var(--space-1);
    border-top: 1px solid var(--line);
    font-size: var(--text-sm);
    font-weight: var(--weight-medium);
    color: var(--ink);
  }
  .review { margin: 0; padding: 0; list-style: none; }
  .review li + li { border-top: 1px solid var(--line); }
  .review button {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-3) var(--space-2);
    width: 100%;
    text-align: start;
    cursor: pointer;
    border: 0;
    border-radius: var(--radius);
    background: none;
    color: var(--ink-2);
  }
  .review button:hover { background: var(--sunken); }
  .change { display: grid; gap: var(--space-1); font-size: var(--text-xs); color: var(--muted); }
  .change strong { color: var(--ink); font-size: var(--text); }
  .change .error { color: var(--danger); }
  .delta { display: flex; flex-wrap: wrap; align-items: center; gap: var(--space-1); font-size: var(--text-sm); }
  .delta bdi { color: var(--ink); font-weight: var(--weight-medium); }
  @container settings-page (max-width: 920px) {
    .anchor { grid-template-columns: minmax(0, 1fr); }
    h2 { padding-bottom: 0; }
    .anchor .rows :global(.setting:first-child .layout) { padding-top: var(--space-3); }
  }
  @media (max-width: 860px) {
    .page { --sticky-offset: calc(var(--bar-height) + var(--space-3)); gap: var(--space-4); }
  }
  @container settings-page (max-width: 700px) {
    .page :global(.page-header) {
      grid-template-columns: minmax(0, 1fr);
      grid-template-areas: 'title' 'subtitle' 'actions';
    }
    .search { width: 100%; }
    .shortcuts { display: flex; margin-block: calc(-1 * var(--space-2)); }
    h2 { padding: var(--space-4) var(--space-4) 0; }
    .note, .destination, .secondary :global(.disclosure.card > summary) { padding-inline: var(--space-4); }
  }
</style>
