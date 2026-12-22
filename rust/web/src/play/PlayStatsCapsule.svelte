<script lang="ts">
  /**
   * The play page's stats capsule: frame rate, bitrate, round trip and codec in a corner of the
   * picture, in tabular figures so nothing jumps as they change.
   *
   * Opaque media tokens and no blur: it sits over live video. The numbers are the browser's own
   * (`lib/webrtc/stats.ts`); a dash stands for one it does not have yet.
   */
  import { onDestroy } from 'svelte';
  import Icon from '../components/Icon.svelte';
  import { CODECS } from '../lib/webrtc/client';
  import { statText, type StreamStats } from '../lib/webrtc/stats';

  let {
    stats,
    codec,
    oncopy,
  }: {
    stats: StreamStats | null;
    /** What the page asked for, until the browser names what it decodes. */
    codec: string;
    /** Optional 1-click copy diagnostics action (copies metrics only, zero IDs or tokens). */
    oncopy?: () => Promise<boolean | void> | boolean | void;
  } = $props();

  let copied = $state(false);
  let copyTimer: ReturnType<typeof setTimeout> | undefined;

  /** The browser says "H265"; the page says HEVC everywhere else. */
  const named = (raw: string) => CODECS.find((known) => known.mimeType === `video/${raw.toLowerCase()}`)?.name ?? raw;
  const picture = $derived(stats?.height ? `${stats.codec ? named(stats.codec) : codec} ${stats.height}p` : codec);

  async function handleCopy() {
    if (!oncopy) return;
    try {
      const result = await oncopy();
      if (result === false) return;
      copied = true;
      clearTimeout(copyTimer);
      copyTimer = setTimeout(() => (copied = false), 1800);
    } catch {
      copied = false;
    }
  }

  onDestroy(() => {
    clearTimeout(copyTimer);
  });
</script>

<!-- It changes every second: a screen reader reads it when asked, not as it ticks. -->
<dl class="capsule" aria-label="Stream statistics" aria-live="off">
  <div>
    <dt>FPS</dt>
    <dd>{statText(stats?.fps ?? null)}</dd>
  </div>
  <div>
    <dt>Mbps</dt>
    <dd>{statText(stats?.mbps ?? null, 1)}</dd>
  </div>
  <div>
    <dt>RTT</dt>
    <dd>{statText(stats?.rttMs ?? null)}<span class="unit">ms</span></dd>
  </div>
  <div class="picture">
    <dt class="visually-hidden">Picture</dt>
    <dd>{picture}</dd>
  </div>
  {#if oncopy}
    <div class="copy-slot">
      <dt class="visually-hidden">Diagnostics</dt>
      <dd>
        <button
          type="button"
          class="copy-btn"
          aria-label={copied ? 'Copied diagnostics' : 'Copy diagnostics'}
          title={copied ? 'Copied diagnostics' : 'Copy diagnostics'}
          onclick={handleCopy}
        >
          <Icon name={copied ? 'check' : 'copy'} size={14} />
          <span>{copied ? 'Copied' : 'Copy diagnostics'}</span>
        </button>
      </dd>
    </div>
  {/if}
</dl>
{#if oncopy}
  <span class="visually-hidden" role="status">{copied ? 'Copied stream diagnostics.' : ''}</span>
{/if}

<style>
  .capsule {
    position: absolute;
    top: max(var(--space-3), env(safe-area-inset-top));
    inset-inline-start: var(--space-3);
    z-index: var(--z-raised);
    display: flex;
    align-items: stretch;
    margin: 0;
    border: 1px solid var(--media-line);
    border-radius: var(--radius);
    background: var(--media-panel);
    box-shadow: var(--media-shadow);
    color: var(--media-ink);
    font-size: 0.7em;
    font-variant-numeric: tabular-nums;
    line-height: var(--leading-tight);
    pointer-events: none;
  }
  @media (max-width: 600px) {
    .capsule {
      top: max(var(--space-6), calc(env(safe-area-inset-top) + var(--space-5)));
    }
  }
  .capsule > div {
    display: grid;
    gap: 0.15em;
    justify-items: start;
    min-width: 3.4em;
    padding: 0.45em 0.8em;
  }
  .capsule > div + div {
    border-inline-start: 1px solid var(--media-line);
  }
  dt {
    color: var(--media-idle);
    font-size: 0.75em;
    font-weight: var(--weight-semibold);
    letter-spacing: var(--tracking-label);
    text-transform: uppercase;
  }
  dd {
    margin: 0;
    font-weight: var(--weight-bold);
    white-space: nowrap;
  }
  .unit {
    margin-inline-start: 0.2em;
    color: var(--media-idle);
    font-weight: var(--weight-medium);
  }
  .picture {
    align-content: center;
  }
  .picture dd {
    color: var(--media-ink-2);
    font-weight: var(--weight-semibold);
  }
  .capsule > .copy-slot {
    min-width: 0;
    padding: 0;
    align-content: stretch;
  }
  .copy-slot dd {
    display: flex;
    height: 100%;
  }
  .copy-btn {
    pointer-events: auto;
    display: inline-flex;
    align-items: center;
    gap: 0.45em;
    min-height: max(44px, 2.2em);
    padding: 0.35em 0.8em;
    border: 0;
    border-radius: 0 calc(var(--radius) - 1px) calc(var(--radius) - 1px) 0;
    background: transparent;
    color: var(--media-ink-2);
    font: inherit;
    font-weight: var(--weight-semibold);
    white-space: nowrap;
    cursor: pointer;
    transition:
      background-color var(--duration-fast) var(--ease-standard),
      color var(--duration-fast) var(--ease-standard);
  }
  .copy-btn:hover {
    background: var(--media-panel-raised);
    color: var(--media-ink);
  }
  .copy-btn:focus-visible {
    outline: var(--focus-width) solid var(--media-focus);
    outline-offset: -3px;
  }
</style>
