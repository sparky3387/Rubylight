<script module lang="ts">
  const slots = 120;

  // Keep the cursor at its visible index as the history fills or rolls over.
  export function inspectedSample(values: number[], index: number | null | undefined) {
    const total = Math.min(slots, values.length);
    if (index == null || index >= total || total < 2) return null;
    const value = values[values.length - total + index]!;
    return { value: Number.isFinite(value) && value > 0 ? value : 0, ago: total - index - 1 };
  }
</script>

<script lang="ts">
  /**
   * The live stage's traces: frame rate, bitrate and host frame time, each a figure over its last
   * two minutes. Only mounted while the stream’s details are open.
   */
  import Sparkline from './Sparkline.svelte';
  import { duration } from '../../lib/format';
  import PipelineTimeline from './PipelineTimeline.svelte';
  import type { Trace, Phase } from './studio-telemetry';

  let { traces, phases = [], stale = false }: { traces: Trace[]; phases?: Phase[]; stale?: boolean } = $props();

  let inspected = $state<Record<string, number | null>>({});

  function formatSample(trace: Trace, value: number): string {
    if (trace.id === 'fps') return String(Math.round(value));
    return value.toFixed(1);
  }
</script>

<dl class="traces" class:stale>
  {#each traces as trace (trace.id)}
    {@const probe = inspectedSample(trace.values, inspected[trace.id])}
    <div class="trace {trace.id}">
      <dt><span class="swatch" aria-hidden="true"></span>{trace.label}</dt>
      <dd class="figure">
        <strong class="num">{probe ? formatSample(trace, probe.value) : trace.now}</strong>
        {trace.unit}
        {#if probe}
          <span class="probe-ago num">{probe.ago === 0 ? 'now' : `-${probe.ago}s`}</span>
        {/if}
      </dd>
      <dd class="sub">{trace.sub}</dd>
      {#if trace.values.length > 1}
        <dd class="spark">
          <Sparkline
            fit
            area
            values={trace.values}
            label="{trace.label} over the last {duration(trace.values.length)}"
            {slots}
            oninspect={(index) => {
              inspected[trace.id] = index;
            }}
          />
        </dd>
      {/if}
    </div>
  {/each}
</dl>
<PipelineTimeline {phases} />

<style>
  .traces {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: var(--space-3);
    margin: 0;
    min-width: 0;
  }
  .trace {
    display: grid;
    align-content: start;
    gap: 2px;
    min-width: 0;
    padding: var(--space-3) var(--space-4);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--bg);
    box-shadow: var(--edge);
    transition: border-color var(--duration-fast) var(--ease-standard);
  }
  .trace:hover {
    border-color: var(--line-strong);
  }
  dt {
    display: flex;
    align-items: center;
    gap: var(--space-1-5);
    color: var(--ink-2);
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    letter-spacing: var(--tracking-label);
    text-transform: uppercase;
  }
  .swatch {
    flex: none;
    width: 7px;
    height: 7px;
    border-radius: 50%;
    background: var(--ink-2);
  }
  .network .swatch,
  .fps .swatch {
    background: var(--ok);
  }
  .bitrate .swatch {
    background: var(--focus);
  }
  .host .swatch {
    background: var(--accent-text);
  }
  dd {
    margin: 0;
  }
  .figure {
    display: flex;
    align-items: baseline;
    gap: var(--space-1);
    color: var(--ink-2);
    font-size: var(--text-sm);
  }
  .figure strong {
    color: var(--ink);
    font-family: var(--mono);
    font-size: var(--text-lg);
    font-weight: var(--weight-semibold);
    letter-spacing: var(--tracking-tight);
    line-height: var(--leading-tight);
  }
  .probe-ago {
    margin-inline-start: auto;
    padding: 1px var(--space-1-5);
    border: 1px solid var(--line);
    border-radius: var(--radius-pill);
    background: var(--panel);
    color: var(--muted);
    font-size: var(--text-xs);
  }
  .sub {
    color: var(--ink-2);
    font-size: var(--text-xs);
  }
  /* Each trace in its own colour; the baseline stays quiet. */
  .spark {
    margin-top: var(--space-2);
  }
  .network .spark,
  .fps .spark {
    --ink-2: var(--ok);
  }
  .bitrate .spark {
    --ink-2: var(--focus);
  }
  .host .spark {
    --ink-2: var(--accent-text);
  }
  /* Old figures step back until the next answer. */
  .stale .figure strong,
  .stale .spark {
    opacity: 0.55;
  }
  @media (max-width: 700px) {
    .traces {
      grid-template-columns: repeat(2, minmax(0, 1fr));
      gap: var(--space-2);
    }
    .trace {
      padding: var(--space-3);
    }
    /* Three traces in two columns: the last takes the row. */
    .trace:last-child:nth-child(odd) {
      grid-column: 1 / -1;
    }
  }
  @media (max-width: 480px) {
    .traces {
      grid-template-columns: minmax(0, 1fr);
    }
    .trace:last-child:nth-child(odd) {
      grid-column: auto;
    }
  }
</style>
