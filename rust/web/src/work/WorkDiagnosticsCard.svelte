<script lang="ts">
  import Badge from '../components/Badge.svelte';
  import Icon from '../components/Icon.svelte';
  import { statText, type StreamStats } from '../lib/webrtc/stats';
  import type { WorkDiagnosticItem } from '../lib/webrtc/work';

  let {
    items,
    stats = null,
    onclose,
    onreleaseinput,
    onreauthorize,
    onretrystream,
    onfallbackhevc,
    canFallbackHevc = false,
    onresetdisplay,
    canResetDisplay = true,
  }: {
    items: WorkDiagnosticItem[];
    stats?: StreamStats | null;
    onclose: () => void;
    onreleaseinput?: () => void;
    onreauthorize?: () => void;
    onretrystream?: () => void;
    onfallbackhevc?: () => void;
    canFallbackHevc?: boolean;
    onresetdisplay?: () => void;
    canResetDisplay?: boolean;
  } = $props();

  const showFallbackHevc = $derived(Boolean(onfallbackhevc && canFallbackHevc));
  const showResetDisplay = $derived(Boolean(onresetdisplay && canResetDisplay));
  const hasRecovery = $derived(Boolean(onretrystream || showFallbackHevc || showResetDisplay));

  function toneFor(state: WorkDiagnosticItem['state']): 'ok' | 'warn' | 'danger' | 'neutral' {
    switch (state) {
      case 'ok':
        return 'ok';
      case 'warn':
        return 'warn';
      case 'blocked':
        return 'danger';
      default:
        return 'neutral';
    }
  }

  function labelFor(state: WorkDiagnosticItem['state']): string {
    switch (state) {
      case 'ok':
        return 'OK';
      case 'warn':
        return 'Limited';
      case 'blocked':
        return 'Blocked';
      default:
        return 'Info';
    }
  }
</script>

<aside class="diag-card" aria-labelledby="work-diag-title">
  <header class="card-head">
    <div>
      <h2 id="work-diag-title">Workstation diagnostics</h2>
      <p class="sub">Connection health, grant status and browser feature availability.</p>
    </div>
    <button type="button" class="close-btn" aria-label="Close diagnostics" onclick={onclose}>
      <Icon name="x" size={16} />
    </button>
  </header>

  {#if stats}
    <dl class="stats-grid" aria-label="Stream transport metrics">
      <div class="stat-box">
        <dt>Video</dt>
        <dd class="num">
          {stats.width && stats.height ? `${stats.width}×${stats.height}` : '–'}
          {#if stats.codec} · {stats.codec}{/if}
        </dd>
      </div>
      <div class="stat-box">
        <dt>Frame rate</dt>
        <dd class="num">
          {statText(stats.fps, 0)} fps
          {#if stats.framesDropped !== null && stats.framesDropped > 0}
            <span class="stat-meta">· {stats.framesDropped} dropped</span>
          {/if}
        </dd>
      </div>
      <div class="stat-box">
        <dt>Bitrate</dt>
        <dd class="num">{statText(stats.mbps, 1)} Mbps</dd>
      </div>
      <div class="stat-box">
        <dt>Round trip</dt>
        <dd class="num">
          {statText(stats.rttMs, 0)} ms
          {#if stats.jitterMs !== null}
            <span class="stat-meta">· {statText(stats.jitterMs, 1)} ms jitter</span>
          {/if}
        </dd>
      </div>
      <div class="stat-box">
        <dt>Loss %</dt>
        <dd class="num">{stats.lossPercent === null ? '–' : `${statText(stats.lossPercent, 1)}%`}</dd>
      </div>
      <div class="stat-box">
        <dt>Decode/Render</dt>
        <dd class="num">{stats.decodeMs === null ? '–' : `${statText(stats.decodeMs, 1)} ms`}</dd>
      </div>
      <div class="stat-box">
        <dt>Chroma</dt>
        <dd class="num">{stats.chroma ?? '–'}</dd>
      </div>
      <div class="stat-box">
        <dt>Hz</dt>
        <dd class="num">{stats.refreshHz === null ? '–' : `${statText(stats.refreshHz, 0)} Hz`}</dd>
      </div>
    </dl>
  {/if}

  <ul class="diag-list">
    {#each items as item (item.id)}
      <li class="diag-item">
        <div class="item-head">
          <strong>{item.label}</strong>
          <Badge tone={toneFor(item.state)}>{labelFor(item.state)}</Badge>
        </div>
        <p class="item-detail">{item.detail}</p>
        {#if item.recovery}
          <p class="item-recovery">Next step: {item.recovery}</p>
        {/if}
      </li>
    {/each}
  </ul>

  {#if hasRecovery}
    <section class="recovery-actions" aria-label="Stream recovery actions">
      {#if onretrystream}
        <button type="button" class="action-btn" onclick={onretrystream}>Retry stream</button>
      {/if}
      {#if showFallbackHevc && onfallbackhevc}
        <button type="button" class="action-btn" onclick={onfallbackhevc}>Fallback to HEVC</button>
      {/if}
      {#if showResetDisplay && onresetdisplay}
        <button type="button" class="action-btn" onclick={onresetdisplay}>Reset virtual display</button>
      {/if}
    </section>
  {/if}

  {#if onreleaseinput || onreauthorize}
    <footer class="diag-actions">
      {#if onreleaseinput}
        <button type="button" class="action-btn" onclick={onreleaseinput}>Release local input</button>
      {/if}
      {#if onreauthorize}
        <button type="button" class="action-btn primary" onclick={onreauthorize}>Re-authorize</button>
      {/if}
    </footer>
  {/if}
</aside>

<style>
  /* Opaque neutral panel with fine divider; no stream-time blur. */
  .diag-card {
    display: grid;
    gap: var(--space-4);
    align-content: start;
    width: min(28rem, 100%);
    max-height: calc(100dvh - var(--bar-height) - var(--space-6));
    overflow-y: auto;
    padding: var(--space-4);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    background: var(--panel);
    color: var(--ink);
    box-shadow: var(--edge), var(--shadow-raised);
  }
  .card-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-3);
    padding-bottom: var(--space-3);
    border-bottom: 1px solid var(--line);
  }
  h2 {
    font-size: var(--text-md);
  }
  .sub {
    margin-top: var(--space-1);
    font-size: var(--text-xs);
    color: var(--muted);
  }
  .close-btn {
    display: grid;
    place-items: center;
    border: 1px solid var(--line);
    border-radius: var(--radius-sm);
    background: var(--panel-raised);
    color: var(--ink);
    cursor: pointer;
  }
  .close-btn:hover {
    background: var(--sunken);
  }
  .stats-grid {
    margin: 0;
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--space-2);
  }
  .stat-box {
    display: grid;
    gap: var(--space-1);
    padding: var(--space-2) var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius-sm);
    background: var(--sunken);
  }
  .stat-box dt {
    font-size: var(--text-xs);
    color: var(--muted);
    text-transform: uppercase;
    letter-spacing: var(--tracking-label);
  }
  .stat-box dd {
    margin: 0;
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    color: var(--ink);
  }
  .stat-meta {
    font-size: var(--text-xs);
    font-weight: var(--weight-regular);
    color: var(--muted);
  }
  .recovery-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
    padding-top: var(--space-2);
    border-top: 1px solid var(--line);
  }
  .diag-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: var(--space-2);
  }
  .diag-item {
    display: grid;
    gap: var(--space-1);
    padding: var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
  }
  .item-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    font-size: var(--text-sm);
  }
  .item-detail {
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
    color: var(--ink-2);
  }
  .item-recovery {
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
    color: var(--accent-text);
    font-weight: var(--weight-medium);
  }
  .diag-actions {
    display: flex;
    flex-wrap: wrap;
    justify-content: flex-end;
    gap: var(--space-2);
    padding-top: var(--space-2);
    border-top: 1px solid var(--line);
  }
  .action-btn {
    min-height: var(--control-height);
    padding: var(--space-2) var(--space-3);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius-sm);
    background: var(--panel);
    color: var(--ink);
    font-size: var(--text-xs);
    font-weight: var(--weight-medium);
    cursor: pointer;
  }
  .action-btn.primary {
    background: var(--accent);
    border-color: var(--accent);
    color: var(--accent-ink);
  }
</style>
