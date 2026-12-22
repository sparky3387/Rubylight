<script lang="ts">
  import type { Snippet } from 'svelte';
  import Icon from '../Icon.svelte';
  import type { SettingsTab, TabId } from '../../lib/settings-schema';

  let {
    query = $bindable(''),
    tabs,
    activeId,
    browsingResults,
    changedIn,
    filters,
    onopen,
    onsearchinput,
  }: {
    query: string;
    tabs: readonly SettingsTab[];
    activeId: TabId;
    browsingResults: boolean;
    changedIn: Partial<Record<TabId, number>>;
    filters: Snippet;
    onopen: (id: string, event?: MouseEvent) => void;
    onsearchinput: () => void;
  } = $props();
</script>

<div class="side">
  <div class="search">
    <Icon name="search" size={16} />
    <input
      class="input"
      type="search"
      placeholder="Search settings"
      aria-label="Search settings"
      autocomplete="off"
      spellcheck="false"
      bind:value={query}
      oninput={onsearchinput}
    />
  </div>

  <label class="picker">
    <span class="visually-hidden">Settings tab</span>
    <select aria-label="Settings tab" class="select" onchange={(event) => onopen(event.currentTarget.value)}>
      {#if browsingResults}<option value="" disabled selected>All tabs</option>{/if}
      {#each tabs as tab (tab.id)}
        {@const count = changedIn[tab.id] ?? 0}
        <option value={tab.id} selected={!browsingResults && tab.id === activeId}>
          {tab.label}{count ? ` (${count} unsaved)` : ''}
        </option>
      {/each}
    </select>
  </label>

  <nav class="tabs" aria-label="Settings tabs">
    <ul>
      {#each tabs as tab (tab.id)}
        {@const count = changedIn[tab.id] ?? 0}
        <li>
          <a
            href="/settings/{tab.id}"
            aria-current={!browsingResults && tab.id === activeId ? 'page' : undefined}
            onclick={(event) => onopen(tab.id, event)}
          >
            <span class="name">
              {tab.label}
              {#if count}
                <span class="dot" aria-hidden="true"></span>
                <span class="visually-hidden">, {count} unsaved</span>
              {/if}
            </span>
          </a>
        </li>
      {/each}
    </ul>
  </nav>
  <div class="filters">{@render filters()}</div>
</div>

<style>
  .side {
    position: sticky;
    top: calc(var(--sticky-top, 0px) + var(--space-3));
    display: grid;
    gap: var(--space-3);
    min-width: 0;
    max-height: calc(100dvh - var(--sticky-top, 0px) - 2 * var(--space-4));
    overflow-y: auto;
    padding: var(--space-1);
    margin: calc(-1 * var(--space-1));
  }
  .search {
    max-width: 640px;
    position: relative;
    color: var(--muted);
  }
  .search :global(svg) {
    position: absolute;
    inset-inline-start: var(--space-3);
    top: 50%;
    transform: translateY(-50%);
    pointer-events: none;
  }
  .search .input {
    padding-inline-start: calc(var(--space-6) + var(--space-1));
  }
  .picker {
    display: none;
    gap: var(--space-1-5);
    font-size: var(--text-sm);
    font-weight: var(--weight-medium);
  }
  .tabs ul {
    display: grid;
    gap: 2px;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .tabs a {
    display: flex;
    align-items: center;
    padding: var(--space-2) var(--space-3);
    min-height: var(--control-height);
    border-radius: var(--radius);
    color: var(--ink-2);
    text-decoration: none;
  }
  .tabs a:hover {
    background: var(--panel);
    color: var(--ink);
  }
  .tabs a[aria-current='page'] {
    background: var(--panel);
    color: var(--accent-text);
    box-shadow: var(--mark-accent);
  }
  .filters {
    display: grid;
    border-block-start: 1px solid var(--line);
    padding: var(--space-2) var(--space-3) 0;
  }
  .name {
    display: flex;
    align-items: center;
    gap: var(--space-1-5);
    font-weight: var(--weight-medium);
    font-size: var(--text-sm);
  }
  .dot {
    flex: none;
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--accent);
  }
  @container (max-width: 820px) {
    .side {
      position: static;
      max-height: none;
      overflow: visible;
      grid-template-columns: minmax(0, 1fr) minmax(0, 1fr);
      align-items: end;
    }
    .picker {
      display: grid;
    }
    .tabs {
      display: none;
    }
    .filters {
      grid-column: 1 / -1;
      padding: 0;
      border: 0;
      display: flex;
      gap: var(--space-5);
      flex-wrap: wrap;
    }
  }
  @container (max-width: 500px) {
    .side {
      grid-template-columns: minmax(0, 1fr);
    }
    .filters { display: grid; grid-template-columns: repeat(auto-fit, minmax(min(150px, 100%), 1fr)); gap: 0 var(--space-4); }
  }
</style>
