<script lang="ts">
  import { onMount } from 'svelte';
  import Badge from '../components/Badge.svelte';
  import Button from '../components/Button.svelte';
  import Icon from '../components/Icon.svelte';
  import PageHeader from '../components/PageHeader.svelte';
  import Toggle from '../components/Toggle.svelte';
  import LogView from '../components/logs/LogView.svelte';
  import { countMatches, parse, passes, searchPattern, type LevelFilter, type LogLine } from '../components/logs/logtext';
  import { api, type LogChunk } from '../lib/api';
  import { copyText } from '../lib/clipboard';
  import { failed } from '../lib/feedback.svelte';
  import { poll } from '../lib/format';

  const TAIL_BYTES = 512 * 1024;
  const MAX_LINES = 5000;
  /** A line this long without a newline is shown anyway. */
  const MAX_CARRY = 64 * 1024;

  let lines = $state.raw<LogLine[]>([]);
  let loaded = $state(false);
  let error = $state('');
  let paused = $state(false);
  let follow = $state(true);
  let filter = $state<LevelFilter>('all');
  let query = $state('');
  let current = $state<{ id: number; n: number } | null>(null);
  let copied = $state(false);
  let copyTimer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => () => clearTimeout(copyTimer));

  // Read position in the file, header fingerprint, and an unfinished last line.
  let offset = -1;
  let head = '';
  let carry = '';
  let alive = true;
  let requestId = 0;

  const visible = $derived(filter === 'all' ? lines : lines.filter((line) => passes(line, filter)));
  const pattern = $derived(searchPattern(query));
  const hits = $derived.by(() => {
    const list: { id: number; first: number; count: number }[] = [];
    const matched = new Set<number>();
    const byId = new Map<number, { id: number; first: number; count: number }>();
    let total = 0;
    if (pattern) {
      for (let i = 0; i < visible.length; i++) {
        const line = visible[i]!;
        const count = countMatches(line.text, pattern);
        if (count) {
          const entry = { id: line.id, first: total, count };
          list.push(entry);
          matched.add(line.id);
          byId.set(line.id, entry);
          total += count;
        }
      }
    }
    return { list, matched, byId, total };
  });
  const matched = $derived(hits.matched);
  /** 1-based position of the current match, or 0. */
  const position = $derived.by(() => {
    const at = current;
    if (!at) return 0;
    const entry = hits.byId.get(at.id);
    return entry && at.n < entry.count ? entry.first + at.n + 1 : 0;
  });
  const matchLabel = $derived(
    !pattern
      ? ''
      : hits.total === 0
        ? 'No matches'
        : position
          ? `${position} of ${hits.total}`
          : `${hits.total} ${hits.total === 1 ? 'match' : 'matches'}`,
  );
  const placeholder = $derived(!loaded ? (error ? 'The log could not be read.' : 'Loading the log…') : '');
  /** Nothing to show, said as the card Sessions and Tokens use. */
  const empty = $derived(
    !loaded
      ? null
      : lines.length === 0
        ? { title: 'The log is empty', text: 'Messages from the host show here as it writes them.' }
        : visible.length === 0
          ? {
              title: filter === 'error' ? 'No errors' : 'No warnings or errors',
              text: `Nothing at this level in the last ${lines.length} lines. All levels shows every line.`,
            }
          : null,
  );

  /** The chunk began partway through the file, so its first line is cut. */
  function startsMidFile(chunk: LogChunk) {
    return chunk.offset > new TextEncoder().encode(chunk.text).length;
  }

  async function read() {
    if (paused || !alive) return;
    const req = ++requestId;
    const fresh = offset < 0;
    try {
      const chunk = fresh ? await api.logs.read(-1, TAIL_BYTES) : await api.logs.read(offset, 256 * 1024, head);
      if (!alive || req !== requestId || paused) return;
      let text = chunk.text;
      let base = lines;
      if (fresh || chunk.reset) {
        base = [];
        carry = '';
        head = chunk.head ?? '';
        if (startsMidFile(chunk)) {
          const nl = text.indexOf('\n');
          text = nl >= 0 ? text.slice(nl + 1) : '';
        }
      } else if (chunk.head) {
        head = chunk.head;
      }
      const parts = (carry + text).split('\n');
      carry = parts.pop() ?? '';
      if (carry.length > MAX_CARRY) {
        parts.push(carry);
        carry = '';
      }
      if (parts.length || base !== lines) {
        const next = base.concat(parse(parts, base.at(-1)?.level ?? null));
        lines = next.length > MAX_LINES ? next.slice(-MAX_LINES) : next;
      }
      offset = chunk.offset;
      error = '';
      loaded = true;
    } catch (failure) {
      if (!alive || req !== requestId || paused) return;
      error = failure instanceof Error ? failure.message : String(failure);
    }
  }

  function go(step: 1 | -1) {
    const total = hits.total;
    if (!total) return;
    const index = position ? (position - 1 + step + total) % total : step > 0 ? 0 : total - 1;
    const list = hits.list;
    let lo = 0;
    let hi = list.length - 1;
    let entry: { id: number; first: number; count: number } | undefined;
    while (lo <= hi) {
      const mid = (lo + hi) >> 1;
      const item = list[mid]!;
      if (index < item.first) hi = mid - 1;
      else if (index >= item.first + item.count) lo = mid + 1;
      else {
        entry = item;
        break;
      }
    }
    if (!entry) return;
    follow = false;
    current = { id: entry.id, n: index - entry.first };
  }

  function searchKeys(event: KeyboardEvent) {
    if (event.key === 'Enter') {
      event.preventDefault();
      go(event.shiftKey ? -1 : 1);
    } else if (event.key === 'Escape') {
      query = '';
      current = null;
    }
  }

  async function copy() {
    try {
      await copyText(visible.map((line) => line.text).join('\n'));
      copied = true;
      clearTimeout(copyTimer);
      copyTimer = setTimeout(() => (copied = false), 1500);
    } catch (failure) {
      failed('Copying failed', failure);
    }
  }

  onMount(() => {
    const stop = poll(read, 1000);
    return () => {
      alive = false;
      stop();
    };
  });
</script>

<div class="page">
  <PageHeader title="Logs" subtitle="Messages from the host, updated every second. The latest {MAX_LINES} lines are kept.">
    {#snippet actions()}
      <Button href={api.logs.downloadUrl} icon="download">Download log</Button>
      <Button href={api.logs.supportBundleUrl} icon="download">Download support bundle</Button>
    {/snippet}
  </PageHeader>

  <div class="toolbar">
    <div class="find">
      <div class="search">
        <label class="visually-hidden" for="log-search">Search the log</label>
        <span class="search-icon" aria-hidden="true"><Icon name="search" size={15} /></span>
        <input
          id="log-search"
          class="input"
          type="search"
          placeholder="Search the log"
          autocomplete="off"
          spellcheck="false"
          bind:value={query}
          oninput={() => (current = null)}
          onkeydown={searchKeys}
        />
      </div>
      <span class="count num" aria-live="polite">{matchLabel}</span>
      <div class="steps">
        <button class="step" aria-label="Previous match" aria-keyshortcuts="Shift+Enter" title="Previous match (Shift+Enter)" disabled={!hits.total} onclick={() => go(-1)}>
          <span class="up"><Icon name="chevron" size={15} /></span>
        </button>
        <button class="step" aria-label="Next match" aria-keyshortcuts="Enter" title="Next match (Enter)" disabled={!hits.total} onclick={() => go(1)}>
          <span class="down"><Icon name="chevron" size={15} /></span>
        </button>
      </div>
    </div>
    <div class="level">
      <label class="visually-hidden" for="log-level">Level</label>
      <select id="log-level" class="select" bind:value={filter} onchange={() => (current = null)}>
        <option value="all">All levels</option>
        <option value="warn">Warnings and errors</option>
        <option value="error">Errors</option>
      </select>
    </div>
    <div class="live">
      {#if paused}
        <Badge>Paused</Badge>
      {:else if error}
        <Badge tone="danger">Not updating</Badge>
      {:else if loaded}
        <Badge tone="live">Live</Badge>
      {/if}
      <Toggle label="Follow latest" bind:checked={follow} />
    </div>
    <div class="controls">
      <Button size="sm" icon={paused ? 'play' : 'pause'} onclick={() => (paused = !paused)}>{paused ? 'Resume' : 'Pause'}</Button>
      <Button size="sm" icon={copied ? 'check' : 'copy'} disabled={!visible.length} onclick={copy}>{#if copied}<span>Copied</span>{:else}<span>Copy<span class="extra">{" "}visible lines</span></span>{/if}</Button>
    </div>
  </div>

  {#if error}
    <p class="notice danger" role="alert">Could not read the log: {error}. {paused ? 'Resume updates to try again.' : 'Trying again every second.'}</p>
  {/if}

  <LogView lines={visible} {pattern} {matched} {current} {placeholder} {empty} bind:follow />
</div>

<style>
  .page {
    display: grid;
    gap: var(--space-4);
    min-width: 0;
  }
  /* One line on wide screens: find and level on the left, live state and actions on the right.
     On a phone: search first, then level with the actions, then live state. */
  .toolbar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2) var(--space-3);
  }
  .find,
  .live,
  .controls {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }
  .find {
    flex: 1 1 260px;
    max-width: 440px;
  }
  .live {
    margin-inline-start: auto;
    gap: var(--space-3);
  }
  .search {
    position: relative;
    flex: 1;
    min-width: 0;
  }
  .search .input {
    padding: var(--space-1-5) calc(var(--space-3) - 2px) var(--space-1-5) calc(var(--space-6) - 2px);
    font-size: var(--text-sm);
  }
  .search-icon {
    position: absolute;
    left: 9px;
    top: 50%;
    transform: translateY(-50%);
    color: var(--muted);
    pointer-events: none;
  }
  .level .select {
    width: auto;
    padding-top: var(--space-1-5);
    padding-bottom: var(--space-1-5);
    font-size: var(--text-sm);
  }
  .count {
    font-size: var(--text-xs);
    color: var(--muted);
    white-space: nowrap;
  }
  .steps {
    display: flex;
    gap: 2px;
  }
  .step {
    display: grid;
    place-items: center;
    width: 30px;
    height: 30px;
    border: 1px solid var(--line-strong);
    border-radius: var(--radius);
    background: var(--panel);
    color: var(--ink-2);
    cursor: pointer;
  }
  .step:hover:not(:disabled) {
    background: var(--sunken);
  }
  .step:disabled {
    opacity: 0.45;
    cursor: default;
  }
  .up {
    transform: rotate(-90deg);
  }
  .down {
    transform: rotate(90deg);
  }
  @media (max-width: 860px) {
    .find {
      flex-basis: 100%;
      max-width: none;
    }
    .level {
      order: 1;
    }
    .controls {
      order: 2;
    }
    .live {
      order: 3;
      margin-left: 0;
    }
    .step {
      width: 44px;
      height: var(--control-height);
    }
    .search .input,
    .level .select {
      min-height: var(--control-height);
    }
    /* Read out in full, shown short so the level and both actions share a line. */
    .extra {
      position: absolute;
      width: 1px;
      height: 1px;
      overflow: hidden;
      clip: rect(0 0 0 0);
      white-space: nowrap;
    }
  }
</style>
