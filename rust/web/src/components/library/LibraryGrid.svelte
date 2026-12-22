<script lang="ts">
  import { gameOverrides } from './game-overrides';
  import Badge from '../Badge.svelte';
  import Button from '../Button.svelte';
  import Icon from '../Icon.svelte';
  import AppCover from './AppCover.svelte';
  import { api, type App, type SessionStatus } from '../../lib/api';
  import { confirm, failed, notify } from '../../lib/feedback.svelte';
  import { link } from '../../lib/router.svelte';
  import { closeApp, confirmClose, coverPath, coverStyle, isRunningApp, launchApp, runningName } from './app';
  import {
    AppSelection,
    availableFilters,
    counted,
    filterApps,
    lastPlayedApps,
    LAUNCHER_NAMES,
    launcherCounts,
    launcherOf,
    mostRecentUuid,
    type Launcher,
    type LibraryFilter,
    type LibrarySort,
  } from './selection.svelte';

  let {
    apps,
    status,
    reordering,
    onreorder,
    onstatus,
    onremoved,
  }: {
    apps: App[];
    status: SessionStatus | null;
    reordering: boolean;
    /** The whole list in its new order. */
    onreorder: (next: App[]) => void;
    /** An app was started or closed. */
    onstatus: () => void;
    /** Apps were removed: one whose game is not installed, or the selected ones. */
    onremoved?: () => void;
  } = $props();

  const uid = $props.id();
  const VIEW_KEY = 'rubylight.library.view';
  function savedView(): 'grid' | 'list' {
    try {
      return localStorage.getItem(VIEW_KEY) === 'list' ? 'list' : 'grid';
    } catch {
      return 'grid';
    }
  }
  let view = $state<'grid' | 'list'>(savedView());
  function setView(next: 'grid' | 'list') {
    view = next;
    try {
      localStorage.setItem(VIEW_KEY, next);
    } catch {
      // Ignore storage errors in private browsing.
    }
  }
  let query = $state('');
  let filter = $state<LibraryFilter>('all');
  let sort = $state<LibrarySort>('order');
  /** `launch:uuid`, `remove:uuid`, `remove-selected` or `close` while a request is out. */
  let busy = $state('');
  /** Select mode: a card picks its app for Remove instead of opening it. */
  const selection = new AppSelection();
  const selecting = $derived(selection.selecting);

  // While a card is dragged the grid shows this order; dropping saves it.
  let dragging = $state<string | null>(null);
  let preview = $state.raw<App[] | null>(null);

  const running = $derived(runningName(status));
  const needle = $derived(query.trim().toLowerCase());
  const missingIds = $derived(apps.some((app) => !app.uuid));
  const recentApps = $derived(lastPlayedApps(apps, 4));
  const latestUuid = $derived(mostRecentUuid(apps));
  const filterOptions = $derived(availableFilters(apps));
  const activeFilterOption = $derived(filterOptions.find((option) => option.id === filter));
  const filterPhrase = $derived.by(() => {
    if (!activeFilterOption || filter === 'all') return '';
    if (filter === 'recent' || filter === 'not-installed' || filter === 'custom') {
      return activeFilterOption.label.toLowerCase();
    }
    return activeFilterOption.label;
  });
  const hasFilters = $derived(Boolean(needle) || filter !== 'all');
  const hasActiveView = $derived(hasFilters || sort !== 'order');
  const canReorder = $derived(
    !selecting && !reordering && filter === 'all' && sort === 'order' && !needle && !missingIds && apps.length > 1,
  );
  const chosen = $derived(selection.chosen(apps));
  const launchers = $derived(launcherCounts(apps));

  // Drop stale filter/sort states if the library changed under us (sync or removal).
  $effect(() => {
    if (filter !== 'all' && !filterOptions.some((option) => option.id === filter)) {
      filter = 'all';
    }
    if (sort === 'recent' && recentApps.length === 0) {
      sort = 'order';
    }
  });

  const shown = $derived(filterApps(preview ?? apps, { query, filter, sort }));

  // Only a state the grid is in; how to drag needs no sentence (a cover under the pointer says it
  // can be moved, and a game's page has Move earlier and Move later).
  const hint = $derived.by(() => {
    if (reordering) return 'Saving the library order…';
    if (missingIds && apps.length > 1 && !selecting) return 'The order is fixed until Rubylight restarts.';
    return '';
  });

  function clearFilters() {
    query = '';
    filter = 'all';
    sort = 'order';
  }

  async function launch(app: App) {
    busy = `launch:${app.uuid}`;
    await launchApp(app);
    busy = '';
    onstatus();
  }

  // The host marks an app `not-installed` when its launcher was read and the game is gone.
  const notInstalled = (app: App) => app['not-installed'] === true;

  async function remove(app: App) {
    if (!app.uuid) return;
    const name = app.name || 'this game';
    const ok = await confirm({
      title: `Remove ${name}?`,
      message: 'Its game is not installed on this PC. It leaves the library, and no sync adds it back.',
      confirm: 'Remove',
      danger: true,
    });
    if (!ok) return;
    busy = `remove:${app.uuid}`;
    try {
      await api.apps.remove(app.uuid);
      onremoved?.();
    } catch (error) {
      failed('Removing the game failed', error, 'danger');
    } finally {
      busy = '';
    }
  }

  async function removeSelected() {
    const list = chosen;
    if (list.length === 0) return;
    const what = list.length === 1 ? list[0]?.name || 'this game' : counted(list.length, 'game');
    const ok = await confirm({
      title: `Remove ${what}?`,
      message: `${list.length === 1 ? 'It leaves the library, and no sync adds it back' : 'They leave the library, and no sync adds them back'}. A removed game can be restored under Where your games come from.`,
      confirm: 'Remove',
      danger: true,
    });
    if (!ok) return;
    busy = 'remove-selected';
    try {
      const message = await selection.remove(apps, api.apps.removeMany);
      notify(message.text, message.tone);
    } catch (error) {
      failed('Removing the games failed', error, 'danger');
    } finally {
      busy = '';
      // Also after a failure: the host may have removed some before it gave up.
      onremoved?.();
    }
  }

  async function close() {
    const name = running;
    if (!(await confirmClose(name))) return;
    busy = 'close';
    await closeApp(name);
    busy = '';
    onstatus();
  }

  function sortable(node: HTMLElement) {
    const uuidAt = (event: DragEvent) =>
      event.target instanceof Element ? event.target.closest<HTMLElement>('[data-uuid]')?.dataset.uuid : undefined;
    const finish = () => {
      dragging = null;
      preview = null;
    };
    const start = (event: DragEvent) => {
      const uuid = uuidAt(event);
      if (!canReorder || !uuid) {
        event.preventDefault();
        return;
      }
      dragging = uuid;
      preview = apps.slice();
      if (event.dataTransfer) {
        event.dataTransfer.effectAllowed = 'move';
        // Firefox starts no drag without data.
        event.dataTransfer.setData('text/plain', uuid);
      }
    };
    const over = (event: DragEvent) => {
      if (!dragging || !preview) return;
      event.preventDefault();
      if (event.dataTransfer) event.dataTransfer.dropEffect = 'move';
      const target = uuidAt(event);
      if (!target || target === dragging) return;
      const from = preview.findIndex((app) => app.uuid === dragging);
      const to = preview.findIndex((app) => app.uuid === target);
      if (from < 0 || to < 0) return;
      // The dragged card takes the slot under the pointer.
      const next = preview.slice();
      const [moved] = next.splice(from, 1);
      if (moved) next.splice(to, 0, moved);
      preview = next;
    };
    const drop = (event: DragEvent) => {
      if (!dragging || !preview) return;
      event.preventDefault();
      const next = preview;
      finish();
      if (next.some((app, index) => app !== apps[index])) onreorder(next);
    };
    node.addEventListener('dragstart', start);
    node.addEventListener('dragover', over);
    node.addEventListener('drop', drop);
    node.addEventListener('dragend', finish);
    return () => {
      node.removeEventListener('dragstart', start);
      node.removeEventListener('dragover', over);
      node.removeEventListener('drop', drop);
      node.removeEventListener('dragend', finish);
    };
  }
</script>

<div class="library">
  <div class="toolbar">
    <div class="search">
      <label class="visually-hidden" for="{uid}-search">Search games by name</label>
      <span class="search-icon"><Icon name="search" size={16} /></span>
      <input
        id="{uid}-search"
        class="input"
        type="search"
        placeholder="Search by name"
        autocomplete="off"
        spellcheck="false"
        bind:value={query}
        onkeydown={(event) => {
          if (event.key === 'Escape' && query) {
            event.preventDefault();
            query = '';
          }
        }}
      />
    </div>
    <div class="filters">
      {#if filterOptions.length}
        <select class="select source-filter" aria-label="Filter games" bind:value={filter}>
          {#each filterOptions as option (option.id)}
            <option value={option.id}>{option.id === 'all' ? 'All games' : option.label} ({option.count})</option>
          {/each}
        </select>
      {/if}
      <div class="sort">
        <label for="{uid}-sort">Sort</label>
        <select id="{uid}-sort" class="select" bind:value={sort}>
          <option value="order">Library order</option>
          {#if recentApps.length > 0}<option value="recent">Recently played</option>{/if}
          <option value="name">Name</option>
        </select>
      </div>
    </div>
    {#if !selecting}
      <span class="push">
        <div class="view-switch" role="group" aria-label="Library layout">
          <button
            type="button"
            class="view-btn"
            class:active={view === 'grid'}
            aria-pressed={view === 'grid'}
            aria-label="Cover grid"
            title="Cover grid"
            onclick={() => setView('grid')}
          >
            <Icon name="library" size={16} />
          </button>
          <button
            type="button"
            class="view-btn"
            class:active={view === 'list'}
            aria-pressed={view === 'list'}
            aria-label="Compact list"
            title="Compact list"
            onclick={() => setView('list')}
          >
            <Icon name="menu" size={16} />
          </button>
        </div>
        <Button size="sm" icon="check" disabled={busy !== '' || !apps.some((app) => app.uuid)} onclick={() => selection.start()}>Select</Button>
      </span>
    {/if}
  </div>

  {#if selecting}
    <div class="selectbar" role="group" aria-label="Selected games">
      <span class="picked-count" role="status">{chosen.length} selected</span>
      <Button size="sm" variant="ghost" onclick={() => selection.add(shown)}>Select all</Button>
      <Button size="sm" variant="ghost" disabled={chosen.length === 0} onclick={() => selection.clear()}>Select none</Button>
      {#if launchers.length > 0}
        <label class="visually-hidden" for="{uid}-launcher">Select every game of a launcher</label>
        <select
          id="{uid}-launcher"
          class="select"
          value=""
          onchange={(event) => {
            selection.addLauncher(apps, event.currentTarget.value as Launcher);
            event.currentTarget.value = '';
          }}
        >
          <option value="">Select by launcher</option>
          {#each launchers as entry (entry.launcher)}
            <option value={entry.launcher}>{entry.name} ({entry.count})</option>
          {/each}
        </select>
      {/if}
      <span class="push">
        <Button
          size="sm"
          variant="danger"
          icon="trash"
          busy={busy === 'remove-selected'}
          disabled={chosen.length === 0 || busy !== ''}
          onclick={removeSelected}
        >Remove{chosen.length > 0 ? ` ${counted(chosen.length, 'game')}` : ''}</Button>
        <Button size="sm" disabled={busy === 'remove-selected'} onclick={() => selection.stop()}>Done</Button>
      </span>
    </div>
  {/if}

  <div class="summary-row">
    <p class="muted summary" role="status">
      {#key shown.length}
        <span class="count">{hasFilters ? `${shown.length} of ${apps.length}` : apps.length} {apps.length === 1 ? 'game' : 'games'}</span>
      {/key}
      {#if filterPhrase}<span>· {activeFilterOption?.label}</span>{/if}
      {#if hint}<span class="dot" aria-hidden="true">·</span> <span>{hint}</span>{/if}
    </p>
    {#if hasActiveView && !selecting && shown.length > 0}
      <button type="button" class="text-action clear-link" onclick={clearFilters}>Clear filters</button>
    {/if}
  </div>

  {#if shown.length === 0}
    <div class="empty-match">
      <p class="none">
        {#if query.trim() && filterPhrase}
          No {filterPhrase} games match “{query.trim()}”.
        {:else if query.trim()}
          No games match “{query.trim()}”.
        {:else if filterPhrase}
          No {filterPhrase} games found.
        {:else}
          No matching games.
        {/if}
      </p>
      <Button size="sm" onclick={clearFilters}>Clear filters</Button>
    </div>
  {:else}
    <ul class="grid" class:covers-grid={view === 'grid'} aria-label="Games" {@attach sortable}>
      {#each shown as app (app.uuid ?? app)}
        {@const isRunning = isRunningApp(status, app)}
        {@const launcher = launcherOf(app)}
        {@const isLatest = app.uuid !== undefined && app.uuid === latestUuid}
        {#snippet title()}
          <span class="title">
            <span class="name">{app.name || 'Unnamed game'}</span>
            {#if !app.uuid}
              <span class="note">Editable after a restart</span>
            {:else if isRunning}
              {#if status?.paused}<Badge tone="warn">Paused</Badge>{:else}<Badge tone="live">Running</Badge>{/if}
            {:else if notInstalled(app)}
              <Badge>Not installed</Badge>
            {:else if isLatest}
              <span class="note"><span class="recent-accent">Last played</span>{#if launcher}{' · '}{LAUNCHER_NAMES[launcher]}{/if}</span>
            {:else if launcher}
              <span class="note">{LAUNCHER_NAMES[launcher]}</span>
            {/if}
          </span>
        {/snippet}
        <li
          class="card"
          class:dragging={dragging !== null && app.uuid === dragging}
          data-uuid={app.uuid}
          draggable={canReorder && !!app.uuid}
        >
          {#if selecting && app.uuid}
            {@const uuid = app.uuid}
            <label class="open pick" class:picked={selection.selected.has(uuid)}>
              <span class="art"><AppCover name={app.name} {uuid} path={coverPath(app)} style={coverStyle(app)} /></span>
              {@render title()}
              <input class="tick" type="checkbox" aria-label={app.name || 'Unnamed game'} checked={selection.selected.has(uuid)} onchange={() => selection.toggle(uuid)} />
            </label>
          {:else if app.uuid}
            <a class="open" href="/library/{encodeURIComponent(app.uuid)}" use:link draggable="false">
              <span class="art"><AppCover name={app.name} uuid={app.uuid} path={coverPath(app)} style={coverStyle(app)} /></span>
              {@render title()}
            </a>
            {@const overrides = gameOverrides(app)}
            <a class="overrides" class:custom={overrides.count > 0}
              href="/library/{encodeURIComponent(app.uuid)}?edit=overrides" use:link draggable="false"
              aria-label="{overrides.label} · Edit stream overrides for {app.name}">
              {overrides.label} <Icon name="chevron" size={15} />
            </a>
          {:else}
            <div class="open" title="Editable once Rubylight restarts.">
              <span class="art"><AppCover name={app.name} style={coverStyle(app)} /></span>
              {@render title()}
            </div>
          {/if}
          <div class="actions">
            {#if selecting}
              <!-- Select mode only picks apps; Launch and Close come back with Done. -->
            {:else if isRunning}
              <button type="button" class="fab stop" title="Close" aria-busy={busy === 'close'} disabled={busy === 'close'} onclick={close}>
                {#if busy === 'close'}<span class="spinner" aria-hidden="true"></span>{:else}<Icon name="stop" size={18} />{/if}
                <span class="visually-hidden">Close {app.name}</span>
              </button>
            {:else if notInstalled(app)}
              <button
                type="button"
                class="fab"
                title="Remove"
                aria-busy={busy === `remove:${app.uuid}`}
                disabled={busy !== ''}
                onclick={() => remove(app)}
              >
                {#if busy === `remove:${app.uuid}`}<span class="spinner" aria-hidden="true"></span>{:else}<Icon name="trash" size={18} />{/if}
                <span class="visually-hidden">Remove {app.name}</span>
              </button>
            {:else if app.uuid}
              <button
                type="button"
                class="fab launch reveal"
                class:busy={busy === `launch:${app.uuid}`}
                title={running ? `Close ${running} first` : 'Launch on PC'}
                aria-busy={busy === `launch:${app.uuid}`}
                disabled={running !== '' || busy !== ''}
                onclick={() => launch(app)}
              >
                {#if busy === `launch:${app.uuid}`}<span class="spinner" aria-hidden="true"></span>{:else}<Icon name="play" size={18} />{/if}
                <span class="visually-hidden">Launch {app.name} on PC</span>
              </button>
            {/if}
          </div>
        </li>
      {/each}
    </ul>
  {/if}
</div>

<style>
  .library {
    container-type: inline-size;
    min-width: 0;
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--space-2);
  }
  .text-action {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1);
    min-height: var(--control-height);
    padding: 0 var(--space-1);
    border: 0;
    border-radius: var(--radius-sm);
    background: none;
    color: var(--accent-text);
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    cursor: pointer;
  }
  .text-action:hover {
    text-decoration: underline;
  }
  .toolbar {
    display: flex;
    gap: var(--space-2) var(--space-4);
    flex-wrap: wrap;
    align-items: center;
  }
  .search {
    position: relative;
    flex: 1 1 240px;
    min-width: 0;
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
  .sort {
    display: flex;
    align-items: center;
    gap: var(--space-2);
  }
  .sort label {
    font-size: var(--text-sm);
    color: var(--muted);
  }
  .sort .select {
    width: auto;
  }
  .filters { display: contents; }
  .source-filter { flex: 0 1 16rem; }
  @container (max-width: 800px) {
    .toolbar { display: grid; grid-template-columns: minmax(0, 1fr) auto; gap: var(--space-2); }
    .filters {
      grid-column: 1 / -1;
      grid-row: 2;
      display: grid;
      grid-auto-flow: column;
      grid-auto-columns: minmax(0, 1fr);
      gap: var(--space-2);
    }
    .filters:has(.source-filter) .sort label { position: absolute; clip-path: inset(50%); }
    .sort .select { width: 100%; }
    .toolbar:not(:has(.push)) .search { grid-column: 1 / -1; }
  }
  @container (max-width: 520px) {
    .toolbar .search { grid-column: 1 / -1; grid-row: 1; }
    .toolbar .push {
      grid-column: 1 / -1;
      grid-row: 3;
      justify-content: space-between;
      margin-inline-start: 0;
    }
  }
  @container (max-width: 330px) {
    .filters { grid-auto-flow: row; }
  }
  .selectbar {
    position: sticky;
    top: var(--space-2);
    z-index: var(--z-raised);
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    padding: var(--space-2) var(--space-2) var(--space-2) var(--space-4);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    background: var(--panel);
  }
  @media (max-width: 860px) {
    .selectbar { top: var(--bar-height); }
  }
  @media (max-height: 600px) {
    .selectbar { position: static; }
  }
  .selectbar .select {
    width: auto;
  }
  .picked-count {
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    margin-inline-end: var(--space-2);
  }
  .push {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    margin-inline-start: auto;
  }
  .view-switch {
    display: inline-flex;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--panel);
    overflow: hidden;
  }
  .view-btn {
    display: inline-grid;
    place-items: center;
    min-width: var(--control-height);
    min-height: var(--control-height);
    padding: 0;
    border: 0;
    background: none;
    color: var(--muted);
    cursor: pointer;
    transition:
      background-color var(--duration-fast) var(--ease-standard),
      color var(--duration-fast) var(--ease-standard);
  }
  .view-btn + .view-btn {
    border-inline-start: 1px solid var(--line);
  }
  .view-btn:hover:not(.active) {
    background: var(--sunken);
    color: var(--ink);
  }
  .view-btn.active {
    background: var(--accent-soft);
    color: var(--accent-text);
  }
  .summary-row {
    min-height: var(--control-height);
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--space-2);
  }
  .summary {
    display: flex;
    flex-wrap: wrap;
    gap: 0 var(--space-1-5);
    font-size: var(--text-xs);
  }
  .count {
    animation: console-fade var(--duration-fast) var(--ease-enter);
    color: var(--ink-2);
    font-weight: var(--weight-medium);
  }
  .clear-link {
    font-size: var(--text-xs);
  }
  /* On a phone the hint gets its own line rather than a separator left hanging. */
  @media (max-width: 520px) {
    .summary {
      flex-direction: column;
    }
    .dot {
      display: none;
    }
  }
  .empty-match {
    display: flex;
    align-items: center;
    justify-content: space-between;
    flex-wrap: wrap;
    gap: var(--space-3);
    padding: var(--space-5) 0;
    border-top: 1px solid var(--line);
  }
  .none {
    font-size: var(--text-sm);
    color: var(--ink-2);
  }
  .grid {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    margin: 0;
    padding: 0;
    background: var(--panel);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    box-shadow: var(--edge), var(--shadow);
    list-style: none;
  }
  .card {
    position: relative;
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto var(--control-height);
    align-items: center;
    column-gap: var(--space-5);
    min-width: 0;
    padding: var(--space-2) var(--space-5);
    transition: background-color var(--duration-fast) var(--ease-standard);
    animation: console-fade var(--duration-fast) var(--ease-enter);
  }
  .card + .card { border-top: 1px solid var(--line); }
  .card:first-child { border-radius: var(--radius-lg) var(--radius-lg) 0 0; }
  .card:last-child { border-end-start-radius: var(--radius-lg); border-end-end-radius: var(--radius-lg); }
  .overrides {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    min-height: var(--control-height);
    border-radius: var(--radius-sm);
    font-size: var(--text-sm);
    color: var(--muted);
    text-decoration: none;
  }
  .overrides.custom, .overrides:is(:hover, :focus-visible) { color: var(--accent-text); }
  .overrides.custom { font-weight: var(--weight-semibold); }
  .overrides :global(svg) { flex: none; transition: transform var(--duration-fast) var(--ease-standard); }
  @media (prefers-reduced-motion: no-preference) {
    .overrides:is(:hover, :focus-visible) :global(svg) { transform: translateX(2px); }
    .overrides:active, .open:active { translate: 0 1px; }
  }
  .card:is(:hover, :focus-within) {
    background: var(--sunken);
  }
  .card[draggable='true'] {
    cursor: grab;
  }
  .dragging .art {
    opacity: 0.45;
    outline: 2px dashed var(--line-strong);
    outline-offset: 2px;
  }
  .open {
    display: flex;
    align-items: center;
    gap: var(--space-3);
    min-width: 0;
    min-height: var(--control-height);
    border-radius: var(--radius);
    color: inherit;
    text-decoration: none;
  }
  .open:focus-visible {
    outline-offset: -3px;
  }
  .art {
    flex: none;
    width: 44px;
    --radius: var(--radius-sm);
  }
  .title {
    display: grid;
    justify-items: start;
    gap: 2px;
    min-width: 0;
  }
  a.open:is(:hover, :focus-visible) .name {
    color: var(--accent-text);
  }
  .pick {
    grid-column: 1 / -1;
    cursor: pointer;
    padding-inline-end: var(--space-3);
  }
  .picked {
    box-shadow: var(--mark-accent);
    background: var(--accent-soft);
  }
  .tick {
    flex: none;
    width: 20px;
    height: 20px;
    margin: 0;
    margin-inline-start: auto;
    cursor: pointer;
  }
  .name {
    font-weight: var(--weight-semibold);
    font-size: var(--text);
    line-height: var(--leading-snug);
    overflow-wrap: anywhere;
  }
  .note {
    font-size: var(--text-xs);
    color: var(--muted);
  }
  .recent-accent {
    color: var(--accent-text);
    font-weight: var(--weight-medium);
  }
  .actions { grid-column: 3; display: flex; }
  .actions:empty { display: none; }
  @container (max-width: 610px) {
    .grid:not(.covers-grid) .card { column-gap: var(--space-2); padding-inline: var(--space-3); }
    .grid:not(.covers-grid) .card:has(.overrides) {
      grid-template-columns: minmax(0, 1fr) var(--control-height);
      grid-template-rows: auto auto;
    }
    .grid:not(.covers-grid) .card:has(.overrides) .open { align-items: end; padding-inline-start: calc(44px + var(--space-3)); }
    .grid:not(.covers-grid) .card:has(.overrides) .art { position: absolute; inset-inline-start: var(--space-3); top: 50%; transform: translateY(-50%); }
    .grid:not(.covers-grid) .overrides { grid-column: 1; margin-inline-start: calc(44px + var(--space-3)); font-size: var(--text-xs); justify-self: start; }
    .grid:not(.covers-grid) .card:has(.overrides) .actions { grid-column: 2; grid-row: 1 / span 2; }
  }
  /* Cover-lit poster grid: 2:3 game art leads, with crisp console cards and hover Play FAB. */
  .grid.covers-grid {
    grid-template-columns: repeat(auto-fill, minmax(min(100%, 190px), 1fr));
    gap: var(--space-4);
    background: none;
    border: 0;
    border-radius: 0;
    box-shadow: none;
  }
  .covers-grid .card {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    grid-template-rows: 1fr auto;
    align-items: stretch;
    gap: 0;
    padding: 0;
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    background: var(--panel);
    box-shadow: var(--edge), var(--shadow);
    overflow: hidden;
    transition:
      border-color var(--duration-fast) var(--ease-standard),
      background-color var(--duration-fast) var(--ease-standard),
      box-shadow var(--duration-fast) var(--ease-standard),
      transform var(--duration-fast) var(--ease-standard);
  }
  .covers-grid .card + .card {
    border-top: 1px solid var(--line);
  }
  .covers-grid .card:first-child,
  .covers-grid .card:last-child {
    border-radius: var(--radius-lg);
  }
  .covers-grid .card:is(:hover, :focus-within) {
    background: var(--panel);
    border-color: var(--line-strong);
    box-shadow: var(--edge), var(--shadow-raised);
  }
  @media (prefers-reduced-motion: no-preference) {
    .covers-grid .card:is(:hover, :focus-within) {
      transform: translateY(-2px);
    }
  }
  .covers-grid .open {
    flex-direction: column;
    align-items: stretch;
    gap: 0;
    border-radius: 0;
  }
  .covers-grid .art {
    position: relative;
    width: 100%;
    --radius: 0;
    border-bottom: 1px solid var(--line);
  }
  .covers-grid .title {
    padding: var(--space-3) var(--space-3) var(--space-2);
  }
  .covers-grid .name {
    font-size: var(--text-sm);
    display: -webkit-box;
    -webkit-line-clamp: 2;
    line-clamp: 2;
    -webkit-box-orient: vertical;
    overflow: hidden;
  }
  .covers-grid .overrides {
    padding: 0 var(--space-3);
    min-height: var(--control-height);
    font-size: var(--text-xs);
    border-top: 1px solid var(--line);
    justify-content: space-between;
  }
  .covers-grid .actions {
    position: absolute;
    top: var(--space-2);
    inset-inline-end: var(--space-2);
    z-index: var(--z-raised);
    grid-column: auto;
  }
  .covers-grid .fab {
    box-shadow: var(--shadow-raised);
  }
  .covers-grid .pick {
    position: relative;
    padding-inline-end: 0;
  }
  .covers-grid .tick {
    position: absolute;
    top: var(--space-3);
    inset-inline-end: var(--space-3);
    z-index: var(--z-raised);
  }
  @container (max-width: 520px) {
    .grid.covers-grid {
      grid-template-columns: repeat(2, minmax(0, 1fr));
      gap: var(--space-3);
    }
  }
  .fab {
    display: grid;
    place-items: center;
    width: var(--control-height);
    height: var(--control-height);
    padding: 0;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--panel);
    color: var(--ink-2);
    cursor: pointer;
    transition: opacity var(--duration-fast), background-color var(--duration-fast),
      border-color var(--duration-fast), translate var(--duration-fast) var(--ease-standard);
  }
  .fab:hover:not(:disabled) {
    border-color: var(--line-strong);
    color: var(--ink);
  }
  /* Solid play and stop shapes read better than outlines at this size. */
  .launch :global(path),
  .stop :global(path) {
    fill: currentColor;
  }
  .fab.launch:hover:not(:disabled),
  .fab.launch:focus-visible {
    background: var(--accent);
    border-color: var(--accent);
    color: var(--accent-ink);
  }
  .fab:disabled {
    cursor: not-allowed;
    color: var(--muted);
  }
  .fab.launch:disabled:not(.busy) :global(svg) { opacity: 0.5; }
  .fab.busy:disabled {
    color: var(--ink);
  }
  /* With a mouse, Launch shows when the card is pointed at or focused; on touch it
     always shows. Hidden, it takes no taps; a touch laptop (any coarse pointer)
     keeps it visible. */
  @media (hover: hover) and (pointer: fine) and (not (any-pointer: coarse)) {
    .reveal {
      opacity: 0;
      pointer-events: none;
    }
    .card:hover .reveal,
    .card:focus-within .reveal,
    .reveal.busy {
      opacity: 1;
      pointer-events: auto;
    }
    .card:hover .reveal:disabled:not(.busy) {
      opacity: 0.7;
    }
  }
  @media (max-width: 860px) {
    .reveal { opacity: 1; pointer-events: auto; }
  }
  .spinner {
    width: 16px;
    height: 16px;
    border: 2px solid currentColor;
    border-right-color: transparent;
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
      border-right-color: currentColor;
      opacity: 0.6;
    }
  }
</style>
