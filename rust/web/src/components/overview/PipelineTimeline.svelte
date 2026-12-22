<script lang="ts">
  /**
   * Where a new picture's time goes on this PC: one bar, a segment per phase, as wide as its share.
   * A phase the host did not time is not drawn; with none, nothing is.
   */
  import { shortMs, type Phase } from './studio-telemetry';

  let { phases }: { phases: Phase[] } = $props();

  let activeId = $state<string | null>(null);
  const total = $derived(phases.reduce((sum, phase) => sum + phase.ms, 0));
  const summary = $derived(phases.map((phase) => `${phase.label} ${shortMs(phase.ms)} milliseconds`).join(', '));
  const pct = (share: number) => `${Math.round(share * 100)}%`;
</script>

{#if phases.length}
  <div class="timeline" class:inspecting={activeId !== null}>
    <div class="head">
      <span class="eyebrow">Pipeline</span>
      <span class="total"><strong class="num">{shortMs(total)}</strong> ms from present to sent</span>
    </div>
    <div class="bar" role="img" aria-label="Time per new picture on this PC: {summary}">
      {#each phases as phase (phase.id)}
        <!-- Hover highlight is purely visual; the parent img summarizes every phase for assistive tech. -->
        <!-- svelte-ignore a11y_no_static_element_interactions -->
        <span
          class="segment {phase.id}"
          class:active={activeId === phase.id}
          style:flex-grow={Math.max(phase.share, 0.04)}
          title="{phase.label}: {shortMs(phase.ms)} ms ({pct(phase.share)})"
          onpointerenter={() => (activeId = phase.id)}
          onpointerleave={() => (activeId = null)}
        ></span>
      {/each}
    </div>
    <ul class="legend" aria-hidden="true">
      {#each phases as phase (phase.id)}
        <li
          class:active={activeId === phase.id}
          onpointerenter={() => (activeId = phase.id)}
          onpointerleave={() => (activeId = null)}
        >
          <span class="key {phase.id}"></span>
          <span class="phase-label">{phase.label}</span>
          <span class="num">{shortMs(phase.ms)} ms</span>
          <span class="share num">{pct(phase.share)}</span>
        </li>
      {/each}
    </ul>
  </div>
{/if}

<style>
  .timeline {
    display: grid;
    gap: var(--space-2);
    min-width: 0;
  }
  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: baseline;
    justify-content: space-between;
    gap: var(--space-1) var(--space-4);
  }
  .eyebrow {
    color: var(--ink-2);
  }
  .total {
    font-size: var(--text-sm);
    color: var(--ink-2);
  }
  .total strong {
    color: var(--ink);
    font-weight: var(--weight-semibold);
  }
  .bar {
    display: flex;
    gap: 3px;
    height: 14px;
  }
  .segment {
    flex: 1 1 0;
    min-width: 6px;
    border-radius: var(--radius-xs);
    transition:
      flex-grow var(--duration-slow) var(--ease-standard),
      opacity var(--duration-fast) var(--ease-standard),
      transform var(--duration-fast) var(--ease-standard);
  }
  .inspecting .segment:not(.active) {
    opacity: 0.35;
  }
  @media (prefers-reduced-motion: no-preference) {
    .segment.active {
      transform: scaleY(1.18);
    }
  }
  .segment:first-child {
    border-start-start-radius: var(--radius-pill);
    border-end-start-radius: var(--radius-pill);
  }
  .segment:last-child {
    border-start-end-radius: var(--radius-pill);
    border-end-end-radius: var(--radius-pill);
  }
  .capture {
    background: var(--focus);
  }
  .convert {
    background: var(--warn);
  }
  .encode {
    background: var(--accent-text);
  }
  .send {
    background: var(--ok);
  }
  .legend {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1-5) var(--space-4);
    margin: 0;
    padding: 0;
    list-style: none;
    font-size: var(--text-xs);
    color: var(--ink-2);
  }
  .legend li {
    display: inline-flex;
    align-items: center;
    gap: var(--space-1-5);
    padding: 2px var(--space-2);
    border-radius: var(--radius-pill);
    transition:
      background-color var(--duration-fast) var(--ease-standard),
      opacity var(--duration-fast) var(--ease-standard);
  }
  .inspecting .legend li:not(.active) {
    opacity: 0.45;
  }
  .legend li.active {
    background: var(--sunken);
  }
  .legend .num {
    color: var(--ink);
  }
  .legend .share {
    color: var(--muted);
  }
  .key {
    width: 8px;
    height: 8px;
    border-radius: 50%;
  }
</style>
