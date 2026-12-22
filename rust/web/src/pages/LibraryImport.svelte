<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import Button from '../components/Button.svelte';
  import PageHeader from '../components/PageHeader.svelte';
  import Badge from '../components/Badge.svelte';
  import Icon from '../components/Icon.svelte';
  import AppCover from '../components/library/AppCover.svelte';
  import { api, type DiscoveredGame, type LibraryDiscovery, type LibraryImportResult } from '../lib/api';
  import { link } from '../lib/router.svelte';

  let catalog = $state<LibraryDiscovery | null>(null);
  let scanning = $state(false);
  let importing = $state(false);
  let error = $state('');
  let search = $state('');
  let source = $state('all');
  let hideAdded = $state(false);
  let selected = $state<string[]>([]);
  let results = $state<LibraryImportResult[]>([]);
  const key = (game: { source: string; id: string }) => JSON.stringify([game.source, game.id]);
  const canAdd = (game: DiscoveredGame) => !game.already_added && !game.unavailable_reason;
  const hasAlreadyAdded = $derived((catalog?.games ?? []).some((game) => game.already_added));
  const hasAddable = $derived((catalog?.games ?? []).some(canAdd));
  const hasFilters = $derived(Boolean(search.trim()) || source !== 'all' || hideAdded);
  const visible = $derived(
    (catalog?.games ?? []).filter(
      (game) =>
        (source === 'all' || game.source === source) &&
        (!hideAdded || !game.already_added) &&
        game.name.toLocaleLowerCase().includes(search.trim().toLocaleLowerCase()),
    ),
  );
  const selectedSet = $derived(new Set(selected));
  const sourceNames = $derived(new Map((catalog?.sources ?? []).map((item) => [item.source, item.name])));
  const sourceCounts = $derived.by(() => {
    const counts = new Map<string, number>();
    for (const game of catalog?.games ?? []) counts.set(game.source, (counts.get(game.source) ?? 0) + 1);
    return counts;
  });
  const selectable = $derived(visible.filter(canAdd));
  const allSelected = $derived(selectable.length > 0 && selectable.every((game) => selectedSet.has(key(game))));
  const someSelected = $derived(selectable.some((game) => selectedSet.has(key(game))));
  /** The select-all box, showing the in-between state while only some shown games are chosen. */
  let selectAllBox = $state<HTMLInputElement>();
  $effect(() => {
    if (selectAllBox) selectAllBox.indeterminate = someSelected && !allSelected;
  });
  const added = $derived(results.filter((result) => result.result === 'added').length);
  const existing = $derived(results.filter((result) => result.result === 'already_present').length);
  const failures = $derived(results.filter((result) => result.result === 'failed'));
  const scanned = $derived((catalog?.sources ?? []).filter((launcher) => launcher.state !== 'disabled'));
  function sourceState(launcher: LibraryDiscovery['sources'][number]): string {
    const count = sourceCounts.get(launcher.source) ?? 0;
    if (launcher.state === 'disabled') {
      if (launcher.source === 'local') return 'No game folders chosen';
      if (launcher.source === 'rom') return 'No ROM folders configured';
      return 'Turned off in Library settings';
    }
    if (launcher.state === 'error') return 'Scan incomplete';
    if (launcher.state === 'unavailable') return 'Launcher not found';
    return count ? count + ' installed' : 'No installed games';
  }

  function clearFilters() {
    search = '';
    source = 'all';
    hideAdded = false;
  }

  let alive = true;
  let scanSeq = 0;

  async function scan() {
    if (scanning || importing) return;
    const seq = ++scanSeq;
    scanning = true;
    error = '';
    results = [];
    try {
      const next = await api.library.discovery();
      if (!alive || seq !== scanSeq) return;
      catalog = next;
      const addableKeys = new Set(next.games.filter(canAdd).map(key));
      selected = selected.filter((id) => addableKeys.has(id));
    } catch (reason) {
      if (!alive || seq !== scanSeq) return;
      error = reason instanceof Error ? reason.message : String(reason);
      catalog = null;
      selected = [];
    } finally {
      if (alive && seq === scanSeq) scanning = false;
    }
  }
  function toggle(game: DiscoveredGame, checked: boolean) {
    const id = key(game);
    selected = checked ? (selectedSet.has(id) ? selected : [...selected, id]) : selected.filter((item) => item !== id);
  }
  function toggleVisible(checked: boolean) {
    const ids = new Set(selectable.map(key));
    selected = checked ? [...new Set([...selected, ...ids])] : selected.filter((id) => !ids.has(id));
  }
  async function importGames() {
    if (!catalog || importing || scanning || !selected.length) return;
    importing = true;
    error = '';
    results = [];
    try {
      const picked = new Set(selected);
      const reply = await api.library.import(
        catalog.games.filter((game) => picked.has(key(game))).map(({ source, id }) => ({ source, id })),
      );
      if (!alive) return;
      results = reply.results;
      const complete = new Set(results.filter((result) => result.result !== 'failed').map(key));
      catalog = {
        ...catalog,
        games: catalog.games.map((game) => (complete.has(key(game)) ? { ...game, already_added: true } : game)),
      };
      selected = selected.filter((id) => !complete.has(id));
    } catch (reason) {
      if (!alive) return;
      error = reason instanceof Error ? reason.message : String(reason);
    } finally {
      if (alive) importing = false;
    }
  }
  onMount(() => {
    void scan();
  });
  onDestroy(() => {
    alive = false;
  });
</script>

<a class="back" href="/library" use:link><span class="back-icon"><Icon name="chevron" size={16} /></span>Games</a>
<PageHeader title="Add games" subtitle="Choose games installed on this PC. Their launchers will open when you play.">
  {#snippet actions()}<Button href="/library/new">Add manually</Button>{/snippet}
</PageHeader>

<section class="catalog" aria-labelledby="installed-heading">
  <header class="section-head">
    <div class="section-title">
      <h2 id="installed-heading">Installed games</h2>
      <p class="muted">Steam, Epic Games, Battle.net, EA app, Ubisoft Connect, GOG, Microsoft Store and Xbox PC games, plus the game folders and ROM folders you choose.</p>
    </div>
    <div class="section-actions">
      <Button size="sm" icon="refresh" onclick={scan} disabled={scanning || importing} busy={scanning}>Scan again</Button>
    </div>
  </header>

  <div class="filters">
    <label>
      <span class="label">Search games</span>
      <span class="search">
        <span class="search-icon"><Icon name="search" size={16} /></span>
        <input
          class="input"
          type="search"
          placeholder="Find an installed game…"
          bind:value={search}
          onkeydown={(event) => {
            if (event.key === 'Escape' && search) {
              event.preventDefault();
              search = '';
            }
          }}
        />
      </span>
    </label>
    <label>
      <span class="label">Launcher</span>
      <select class="select" aria-label="Launcher" bind:value={source}>
        <option value="all">All launchers</option>
        {#each scanned as launcher (launcher.source)}<option value={launcher.source}>{launcher.name}</option>{/each}
      </select>
    </label>
    {#if hasAlreadyAdded && hasAddable}
      <div class="hide-wrap">
        <button
          type="button"
          class="filter-chip"
          class:active={hideAdded}
          aria-pressed={hideAdded}
          onclick={() => (hideAdded = !hideAdded)}
        >
          Hide already added
        </button>
      </div>
    {/if}
  </div>

  {#if scanning}<p class="scanning muted" role="status"><span class="spinner" aria-hidden="true"></span>Looking for games installed on this PC…</p>{/if}
  {#if error}<p class="notice danger" role="alert">{error} Scan again to refresh the list.</p>{/if}
  {#if results.length}
    <div class="result" role="status">
      <p>{added} {added === 1 ? 'game' : 'games'} added.{existing ? ' ' + existing + ' already in your library.' : ''}</p>
      {#if added || existing}<a class="action-link" href="/library" use:link>View library</a>{/if}
      {#each failures as result (key(result))}<p class="error">{catalog?.games.find((game) => key(game) === key(result))?.name ?? result.id}: {result.error}</p>{/each}
    </div>
  {/if}
  {#if catalog && !scanning}
    {#if visible.length}
      <label class="select-all">
        <input
          type="checkbox"
          bind:this={selectAllBox}
          checked={allSelected}
          disabled={!selectable.length || importing}
          aria-label="Select all available games shown"
          onchange={(event) => toggleVisible(event.currentTarget.checked)}
        />
        <span>Select all available games shown</span>
        <span class="muted counts">
          {#if selectable.length < visible.length}
            {selectable.length} available · {visible.length} found
          {:else}
            {visible.length} found
          {/if}
        </span>
      </label>
      <ul class="games">
        {#each visible as game (key(game))}
          {@const isPicked = selectedSet.has(key(game))}
          {@const sourceName = sourceNames.get(game.source) ?? game.source}
          <li class:unavailable={Boolean(game.unavailable_reason)} class:added={game.already_added}>
            <label class="game" class:picked={isPicked}>
              <input
                type="checkbox"
                aria-label={'Add ' + game.name + ' from ' + sourceName}
                checked={isPicked}
                disabled={!canAdd(game) || importing}
                onchange={(event) => toggle(game, event.currentTarget.checked)}
              />
              <span class="cover"><AppCover name={game.name} uuid={game.uuid} path={game.has_cover ? 'installed' : ''} /></span>
              <span class="game-name">
                <strong>{game.name}</strong>
                <span class="muted">{sourceName}</span>
                {#if game.unavailable_reason}<span class="error">{game.unavailable_reason}</span>{/if}
              </span>
              <span class="game-state">
                {#if game.already_added}<Badge>Already added</Badge>{:else if game.unavailable_reason}<Badge tone="warn">Needs attention</Badge>{:else}Installed{/if}
              </span>
            </label>
          </li>
        {/each}
      </ul>
    {:else}
      <div class="empty">
        <h3>{hasFilters ? 'No matching games' : 'No installed games found'}</h3>
        <p class="muted">
          {hasFilters
            ? 'Try a different name, launcher or filter.'
            : 'Install a game in its launcher, then scan again. You can also add a program or Desktop manually.'}
        </p>
        <div class="empty-actions">
          {#if hasFilters}<Button size="sm" onclick={clearFilters}>Clear filters</Button>{/if}
          <Button href="/library/new">Add manually</Button>
        </div>
      </div>
    {/if}
    <details class="sources" open={catalog.sources.some((launcher) => launcher.state === 'error')}>
      <summary>Scan results by launcher</summary>
      {#each catalog.sources as launcher (launcher.source)}
        <div class="source"><strong>{launcher.name}</strong><span>{sourceState(launcher)}</span></div>
        {#each launcher.errors as message}<p class="error">{message}</p>{/each}
      {/each}
    </details>
  {/if}
</section>

<div class="import-bar" class:has-selection={selected.length > 0}>
  <p>
    {selected.length ? `${selected.length} selected` : 'Choose the games you want to add.'}
    <span class="muted">You can change names and covers later.</span>
  </p>
  <div class="bar-actions">
    {#if selected.length > 0}
      <Button size="sm" variant="ghost" disabled={importing} onclick={() => (selected = [])}>Clear</Button>
    {/if}
    <Button variant="primary" disabled={scanning || !selected.length || !catalog} busy={importing} onclick={importGames}>
      {importing ? 'Adding games…' : 'Add selected games'}
    </Button>
  </div>
</div>

<p class="muted source-help" class:has-selection={selected.length > 0}>
  Launchers add every installed game by themselves: <a href="/library" use:link>Where your games come from</a>. Game folders and each launcher's options: <a href="/settings/games#game-folders" use:link>All settings › Games</a>.
</p>

<style>
  .back {
    justify-self: start;
    width: fit-content;
    min-height: var(--control-height);
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    font-size: var(--text-sm);
    color: var(--ink-2);
    text-decoration: none;
  }
  .back:hover {
    color: var(--ink);
    text-decoration: underline;
  }
  .back-icon {
    display: inline-flex;
    transform: rotate(180deg);
  }
  .catalog {
    display: grid;
    gap: var(--space-3);
    padding-top: var(--space-4);
    border-top: 1px solid var(--line);
    min-width: 0;
  }
  .section-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--space-3) var(--space-4);
  }
  .section-title {
    display: grid;
    gap: var(--space-1);
    max-width: 70ch;
    min-width: 0;
  }
  .section-title h2 {
    font-size: var(--text-lg);
    letter-spacing: var(--tracking-tight);
  }
  .section-title p {
    font-size: var(--text-sm);
  }
  .section-actions {
    display: flex;
    align-items: center;
    gap: var(--space-2);
  }
  .filters {
    display: flex;
    flex-wrap: wrap;
    align-items: end;
    gap: var(--space-3) var(--space-4);
  }
  .filters label {
    display: grid;
    gap: var(--space-1-5);
    align-content: start;
    flex: 1 1 220px;
  }
  .filters label:first-child {
    max-width: 420px;
  }
  .filters label:nth-child(2) {
    flex: 0 1 240px;
  }
  .hide-wrap {
    display: flex;
    align-items: center;
  }
  .filter-chip {
    display: inline-flex;
    align-items: center;
    min-height: var(--control-height);
    padding: 0 var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius-pill);
    background: transparent;
    color: var(--ink-2);
    font-size: var(--text-sm);
    font-weight: var(--weight-medium);
    white-space: nowrap;
    cursor: pointer;
    transition: background-color var(--duration-fast) var(--ease-standard), border-color var(--duration-fast) var(--ease-standard), color var(--duration-fast) var(--ease-standard);
  }
  .filter-chip:hover {
    background: var(--sunken);
    border-color: var(--line-strong);
    color: var(--ink);
  }
  .filter-chip.active {
    background: var(--accent-soft);
    border-color: var(--accent-line);
    color: var(--accent-text);
    font-weight: var(--weight-semibold);
  }
  .label {
    font-size: var(--text-sm);
    font-weight: var(--weight-medium);
  }
  .search {
    position: relative;
  }
  .search-icon {
    position: absolute;
    inset-inline-start: var(--space-3);
    top: 50%;
    transform: translateY(-50%);
    color: var(--muted);
    pointer-events: none;
  }
  .search .input {
    padding-inline-start: calc(var(--space-7) - 10px);
  }
  .scanning {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    padding: var(--space-5) 0;
    font-size: var(--text-sm);
  }
  .spinner {
    width: 18px;
    height: 18px;
    border: 2px solid var(--line-strong);
    border-top-color: var(--accent);
    border-radius: var(--radius-pill);
    animation: spin var(--spin-duration) linear infinite;
  }
  @keyframes spin {
    to {
      transform: rotate(360deg);
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .spinner {
      animation: none;
    }
  }
  .games {
    list-style: none;
    margin: 0;
    padding: 0 0 var(--space-2);
  }
  .games li {
    border-top: 1px solid var(--line);
    scroll-margin-bottom: calc(var(--control-height) + var(--space-8));
  }
  .game {
    display: flex;
    gap: var(--space-4);
    align-items: center;
    min-height: 68px;
    padding: var(--space-2) var(--space-3);
    margin: var(--space-1) calc(-1 * var(--space-3));
    border-radius: var(--radius);
    cursor: pointer;
    transition: background-color var(--duration-fast) var(--ease-standard);
  }
  .game:hover {
    background: var(--sunken);
  }
  .game.picked {
    background: var(--accent-soft);
    box-shadow: var(--mark-accent);
  }
  .added .game {
    cursor: default;
  }
  .added .game:hover {
    background: none;
  }
  .added .cover {
    opacity: 0.6;
  }
  input[type='checkbox'] {
    flex: 0 0 20px;
    width: 20px;
    height: 20px;
    margin: 0;
    accent-color: var(--accent);
  }
  .cover {
    width: 36px;
    flex: 0 0 36px;
    --radius: var(--radius-sm);
  }
  .game-name {
    display: grid;
    gap: 2px;
    flex: 1;
    min-width: 0;
    overflow-wrap: anywhere;
  }
  .game-name strong {
    font-weight: var(--weight-semibold);
  }
  .game-name .muted,
  .game-state {
    font-size: var(--text-sm);
  }
  .game-name .error {
    color: var(--danger);
    font-size: var(--text-sm);
  }
  .game-state {
    color: var(--muted);
    white-space: nowrap;
  }
  .select-all {
    display: flex;
    align-items: center;
    gap: var(--space-4);
    min-height: var(--control-height);
    padding-top: var(--space-1);
    font-size: var(--text-sm);
    font-weight: var(--weight-medium);
    cursor: pointer;
  }
  .counts {
    margin-inline-start: auto;
    font-size: var(--text-xs);
    font-weight: var(--weight-regular);
  }
  .empty {
    display: grid;
    justify-items: start;
    gap: var(--space-3);
    padding: var(--space-6) 0;
    border-top: 1px solid var(--line);
  }
  .empty h3 {
    font-size: var(--text-md);
  }
  .empty-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
  }
  .sources {
    margin-top: var(--space-2);
    padding-top: var(--space-3);
    border-top: 1px solid var(--line);
    color: var(--muted);
    font-size: var(--text-sm);
  }
  .sources summary {
    padding: var(--space-2) 0;
    cursor: pointer;
    color: var(--ink-2);
    font-weight: var(--weight-medium);
  }
  .source {
    display: flex;
    justify-content: space-between;
    gap: var(--space-4);
    padding: var(--space-2) 0;
    border-bottom: 1px solid var(--line);
  }
  .source strong {
    color: var(--ink-2);
    font-weight: var(--weight-medium);
  }
  .sources .error {
    color: var(--danger);
    overflow-wrap: anywhere;
  }
  .import-bar {
    display: flex;
    justify-content: space-between;
    align-items: center;
    flex-wrap: wrap;
    gap: var(--space-3) var(--space-5);
    padding: var(--space-4) var(--space-5);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    background: var(--panel);
    box-shadow: var(--shadow);
  }
  .import-bar.has-selection {
    position: sticky;
    bottom: var(--space-4);
    z-index: var(--z-sticky);
    margin-top: var(--space-2);
    background: var(--panel-raised);
    box-shadow: var(--shadow-pop);
    border-color: var(--line-strong);
  }
  .import-bar p {
    display: grid;
    gap: 2px;
    font-weight: var(--weight-medium);
  }
  .bar-actions {
    display: flex;
    align-items: center;
    gap: var(--space-2);
  }
  .import-bar .muted,
  .source-help {
    font-size: var(--text-sm);
    font-weight: var(--weight-regular);
  }
  .source-help.has-selection {
    padding-bottom: var(--space-6);
  }
  .source-help a,
  .action-link {
    color: var(--accent-text);
    font-weight: var(--weight-medium);
    text-decoration: none;
  }
  .source-help a:hover,
  .source-help a:focus-visible,
  .action-link:hover,
  .action-link:focus-visible {
    text-decoration: underline;
  }
  .result {
    display: grid;
    gap: var(--space-2);
    justify-items: start;
    margin: var(--space-1) 0 var(--space-2);
    padding: var(--space-3) var(--space-4);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
    color: var(--ink);
  }
  .result .error {
    color: var(--danger);
  }
  @media (max-width: 600px) {
    .filters label,
    .filters label:first-child,
    .filters label:nth-child(2) {
      flex: 1 1 100%;
      max-width: none;
    }
    .game {
      display: grid;
      grid-template-columns: 20px 36px minmax(0, 1fr);
      gap: var(--space-1) var(--space-3);
      margin-inline: calc(-1 * var(--space-2));
      padding-inline: var(--space-2);
    }
    .game > input,
    .game > .cover {
      grid-row: span 2;
    }
    .game-state {
      grid-column: 3;
    }
    .import-bar {
      padding-block: var(--space-3);
      padding-inline: var(--space-4) var(--space-3);
      gap: var(--space-3);
    }
    .import-bar.has-selection {
      bottom: var(--space-2);
    }
    .import-bar .muted {
      display: none;
    }
  }
</style>
