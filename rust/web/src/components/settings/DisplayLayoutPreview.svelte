<script lang="ts">
  // Interactive studio monitor-topology visualizer for `virtual_display_layout`.
  // Clicking the PC monitor, virtual stream display, or cursor bridge updates the layout live.
  let {
    value,
    onchange,
  }: {
    value: string;
    onchange?: (next: string) => void;
  } = $props();

  const uid = $props.id();

  const layout = $derived.by(() => {
    switch (value) {
      case 'extended':
        return { monitorsOn: true, streamPrimary: false, isolated: false };
      case 'extended_primary':
        return { monitorsOn: true, streamPrimary: true, isolated: false };
      case 'extended_isolated':
        return { monitorsOn: true, streamPrimary: false, isolated: true };
      case 'extended_primary_isolated':
        return { monitorsOn: true, streamPrimary: true, isolated: true };
      default:
        return { monitorsOn: false, streamPrimary: true, isolated: false };
    }
  });

  const summary = $derived.by(() => {
    if (!layout.monitorsOn) return 'PC monitors turn off; games launch on the virtual stream display.';
    const where = layout.streamPrimary ? 'Virtual stream display is primary' : 'PC monitor stays primary';
    const cursor = layout.isolated ? 'cursor stays off the stream screen' : 'cursor moves freely between screens';
    return `${where}; ${cursor}.`;
  });

  function selectPcMonitor() {
    if (!onchange) return;
    if (!layout.monitorsOn) {
      onchange('extended');
    } else if (layout.streamPrimary) {
      onchange(layout.isolated ? 'extended_isolated' : 'extended');
    } else {
      onchange('exclusive');
    }
  }

  function selectStreamDisplay() {
    if (!onchange) return;
    if (!layout.monitorsOn) {
      onchange('extended_primary');
    } else if (!layout.streamPrimary) {
      onchange(layout.isolated ? 'extended_primary_isolated' : 'extended_primary');
    } else {
      onchange('exclusive');
    }
  }

  function toggleIsolation() {
    if (!onchange) return;
    if (!layout.monitorsOn) {
      onchange('extended_primary_isolated');
    } else if (layout.isolated) {
      onchange(layout.streamPrimary ? 'extended_primary' : 'extended');
    } else {
      onchange(layout.streamPrimary ? 'extended_primary_isolated' : 'extended_isolated');
    }
  }
</script>

<div class="stage" data-layout={value || 'exclusive'}>
  <div class="canvas" role="group" aria-label="Monitor layout topology preview">
    <svg class="diagram" viewBox="0 0 420 124" aria-hidden="true" focusable="false">
      <defs>
        <linearGradient id="{uid}-bezel" x1="0" y1="0" x2="0.8" y2="1">
          <stop offset="0" stop-color="var(--media-line-strong)" />
          <stop offset="0.5" stop-color="var(--media-panel)" />
          <stop offset="1" stop-color="var(--media-line)" />
        </linearGradient>
        <linearGradient id="{uid}-sky" x1="0.2" y1="1" x2="0.6" y2="0">
          <stop offset="0" stop-color="var(--media-dawn)" />
          <stop offset="0.45" stop-color="var(--media-peach)" />
          <stop offset="0.8" stop-color="var(--media-rose)" />
          <stop offset="1" stop-color="var(--media-plum)" />
        </linearGradient>
        <linearGradient id="{uid}-pc" x1="0" y1="0" x2="0" y2="1">
          <stop offset="0" stop-color="var(--media-panel-raised)" />
          <stop offset="1" stop-color="var(--media-bg)" />
        </linearGradient>
      </defs>

      <!-- Subtle desk floor plane -->
      <line x1="18" y1="108" x2="402" y2="108" stroke="var(--media-line)" stroke-width="1" />

      <!-- Left: Physical PC Monitor -->
      <g class="monitor" class:sleeping={!layout.monitorsOn}>
        <!-- Stand -->
        <path d="M84 95h28l6 11H78Z" fill="var(--media-line)" />
        <rect x="64" y="104" width="68" height="4" rx="2" fill="var(--media-line-strong)" />
        <!-- Outer bezel -->
        <rect
          x="22"
          y="16"
          width="152"
          height="80"
          rx="8"
          fill="url(#{uid}-bezel)"
          stroke={layout.monitorsOn && !layout.streamPrimary ? 'var(--media-focus)' : 'var(--media-line-strong)'}
          stroke-width={layout.monitorsOn && !layout.streamPrimary ? '2' : '1.2'}
        />
        <!-- Screen aperture -->
        <rect x="28" y="22" width="140" height="68" rx="4" fill={layout.monitorsOn ? `url(#${uid}-pc)` : 'var(--media-black)'} />
        {#if layout.monitorsOn}
          <!-- Desktop workspace windows -->
          <rect x="36" y="30" width="62" height="40" rx="3" fill="var(--media-line)" opacity="0.72" />
          <rect x="40" y="34" width="24" height="3" rx="1.5" fill="var(--media-ink-2)" opacity="0.65" />
          <rect x="104" y="34" width="54" height="36" rx="3" fill="var(--media-panel-raised)" stroke="var(--media-line-strong)" stroke-width="1" />
          <rect x="36" y="79" width="124" height="5" rx="2" fill="var(--media-line-strong)" opacity="0.6" />
          {#if !layout.streamPrimary}
            <!-- Primary display star badge on PC monitor -->
            <circle cx="156" cy="32" r="6" fill="var(--media-focus)" />
            <circle cx="156" cy="32" r="2.2" fill="var(--media-bg)" />
          {/if}
        {:else}
          <!-- Standby power symbol -->
          <circle cx="98" cy="56" r="11" fill="none" stroke="var(--media-idle)" stroke-width="1.8" stroke-dasharray="48 16" stroke-dashoffset="-8" />
          <line x1="98" y1="43" x2="98" y2="54" stroke="var(--media-idle)" stroke-width="1.8" stroke-linecap="round" />
        {/if}
      </g>

      <!-- Middle: Cursor Bridge or Isolation Barrier -->
      <g class="bridge">
        {#if !layout.monitorsOn}
          <line x1="186" y1="56" x2="234" y2="56" stroke="var(--media-line)" stroke-width="1.4" stroke-dasharray="3 5" />
        {:else if layout.isolated}
          <!-- Isolation barrier preventing cursor drift -->
          <line x1="210" y1="20" x2="210" y2="96" stroke="var(--media-warn)" stroke-width="2" stroke-dasharray="5 4" stroke-linecap="round" />
          <circle cx="210" cy="56" r="10" fill="var(--media-bg)" stroke="var(--media-warn)" stroke-width="1.6" />
          <line x1="206" y1="52" x2="214" y2="60" stroke="var(--media-warn)" stroke-width="1.6" stroke-linecap="round" />
          <line x1="214" y1="52" x2="206" y2="60" stroke="var(--media-warn)" stroke-width="1.6" stroke-linecap="round" />
        {:else}
          <!-- Continuous cursor path across both screens -->
          <line x1="180" y1="56" x2="240" y2="56" stroke="var(--media-ok)" stroke-width="1.8" stroke-dasharray="4 4" />
          <circle class="cursor-dot" cx="210" cy="56" r="4" fill="var(--media-ok)" />
          <path d="M234 51l6 5-6 5" fill="none" stroke="var(--media-ok)" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" />
          <path d="M186 51l-6 5 6 5" fill="none" stroke="var(--media-ok)" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round" />
        {/if}
      </g>

      <!-- Right: Virtual Stream Display -->
      <g class="stream-screen">
        <!-- Stand halo -->
        <rect x="288" y="104" width="68" height="4" rx="2" fill="var(--media-accent)" opacity="0.55" />
        <path d="M308 95h28l6 11h-40Z" fill="var(--media-line)" />
        <!-- Outer bezel glowing ruby -->
        <rect
          x="246"
          y="16"
          width="152"
          height="80"
          rx="8"
          fill="url(#{uid}-bezel)"
          stroke={layout.streamPrimary ? 'var(--media-accent-text)' : 'var(--media-accent)'}
          stroke-width={layout.streamPrimary ? '2' : '1.4'}
        />
        <!-- Atmospheric stream viewport -->
        <clipPath id="{uid}-stream-clip">
          <rect x="252" y="22" width="140" height="68" rx="4" />
        </clipPath>
        <g clip-path="url(#{uid}-stream-clip)">
          <rect x="252" y="22" width="140" height="68" fill="url(#{uid}-sky)" />
          <circle cx="338" cy="44" r="12" fill="var(--media-dawn)" opacity="0.92" />
          <path d="M252 68l28-16 24 11 26-17 28 14 34-10v40H252Z" fill="var(--media-wine)" />
          <path d="M252 76l34-10 26 9 30-13 50 11v17H252Z" fill="var(--media-plum)" />
          <rect x="258" y="28" width="22" height="3" rx="1.5" fill="var(--media-accent-text)" />
          <rect x="258" y="33" width="14" height="2" rx="1" fill="var(--media-ink)" opacity="0.7" />
        </g>
        {#if layout.streamPrimary}
          <!-- Primary badge on virtual stream display -->
          <circle cx="380" cy="32" r="6" fill="var(--media-accent)" />
          <circle cx="380" cy="32" r="2.2" fill="var(--media-accent-ink)" />
        {/if}
      </g>
    </svg>

    {#if onchange}
      <div class="actions" role="group" aria-label="Quick layout controls">
        <button
          type="button"
          class="chip"
          class:active={layout.monitorsOn && !layout.streamPrimary}
          aria-pressed={layout.monitorsOn && !layout.streamPrimary}
          onclick={selectPcMonitor}
        >
          {layout.monitorsOn ? (layout.streamPrimary ? 'PC on' : 'PC primary') : 'PC off'}
        </button>
        <button
          type="button"
          class="chip"
          class:active={layout.isolated}
          aria-pressed={layout.isolated}
          onclick={toggleIsolation}
        >
          {layout.monitorsOn ? (layout.isolated ? 'Cursor isolated' : 'Cursor shared') : 'Exclusive'}
        </button>
        <button
          type="button"
          class="chip"
          class:active={layout.streamPrimary}
          aria-pressed={layout.streamPrimary}
          onclick={selectStreamDisplay}
        >
          {layout.streamPrimary ? 'Stream primary' : 'Stream secondary'}
        </button>
      </div>
    {/if}
  </div>
  <p class="caption">{summary}</p>
</div>

<style>
  .stage {
    margin-top: var(--space-3);
    display: grid;
    gap: var(--space-2);
  }
  .canvas {
    background: var(--media-bg);
    border: 1px solid var(--media-line);
    border-radius: var(--radius);
    padding: var(--space-3);
    box-shadow: var(--media-edge);
    display: grid;
    gap: var(--space-2);
  }
  .diagram {
    display: block;
    width: 100%;
    max-width: 420px;
    height: auto;
    margin-inline: auto;
  }
  .monitor {
    transition: opacity var(--duration-base) var(--ease-standard);
  }
  .monitor.sleeping {
    opacity: 0.65;
  }
  .actions {
    display: grid;
    grid-template-columns: repeat(3, minmax(0, 1fr));
    gap: var(--space-1-5);
  }
  .chip {
    min-height: var(--control-height);
    padding: var(--space-1-5) var(--space-2);
    border-radius: var(--radius-sm);
    border: 1px solid var(--media-line);
    background: var(--media-panel);
    color: var(--media-ink-2);
    font: inherit;
    font-size: var(--text-xs);
    font-weight: var(--weight-medium);
    cursor: pointer;
    transition:
      background var(--duration-fast) var(--ease-standard),
      border-color var(--duration-fast) var(--ease-standard),
      color var(--duration-fast) var(--ease-standard);
  }
  .chip:hover {
    background: var(--media-panel-raised);
    color: var(--media-ink);
    border-color: var(--media-line-strong);
  }
  .chip.active {
    background: color-mix(in srgb, var(--media-accent) 24%, var(--media-panel));
    border-color: var(--media-accent);
    color: var(--media-ink);
  }
  .chip:focus-visible {
    outline: var(--focus-width) solid var(--media-focus);
    outline-offset: var(--focus-offset);
  }
  .caption {
    margin: 0;
    color: var(--muted);
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
  }
</style>
