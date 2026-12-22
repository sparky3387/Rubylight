<script lang="ts">
  import Badge from '../components/Badge.svelte';
  import Icon from '../components/Icon.svelte';
  import {
    WORK_DISPLAY_MAX_DIM,
    WORK_DISPLAY_MAX_SCALE,
    WORK_DISPLAY_MIN_DIM,
    WORK_DISPLAY_MIN_SCALE,
    validateWorkDisplayConfig,
    type WorkDisplayConfig,
    type WorkDisplayOrientation,
    type WorkDisplayTarget,
  } from '../lib/webrtc/work';

  let {
    display,
    applying = false,
    errorMessage = '',
    onapply,
    onclose,
  }: {
    display: WorkDisplayTarget;
    applying?: boolean;
    errorMessage?: string;
    onapply: (config: WorkDisplayConfig) => Promise<void> | void;
    onclose: () => void;
  } = $props();

  const uid = $props.id();
  let width = $state(1920);
  let height = $state(1080);
  let scalePercent = $state(100);
  let orientation = $state<WorkDisplayOrientation>(0);
  let syncedSnapshot = $state('');

  $effect(() => {
    const snap = `${display.id}:${display.width}x${display.height}@${display.scalePercent ?? 100}:${display.orientation ?? 0}`;
    if (snap !== syncedSnapshot) {
      syncedSnapshot = snap;
      width = display.width;
      height = display.height;
      scalePercent = display.scalePercent ?? 100;
      orientation = display.orientation ?? 0;
    }
  });

  const isPortrait = $derived(orientation === 90 || orientation === 270);

  const PRESETS = $derived(
    isPortrait
      ? [
          { label: '1080×1920', width: 1080, height: 1920 },
          { label: '1440×2560', width: 1440, height: 2560 },
          { label: '2160×3840', width: 2160, height: 3840 },
        ]
      : [
          { label: '1920×1080', width: 1920, height: 1080 },
          { label: '2560×1440', width: 2560, height: 1440 },
          { label: '3840×2160', width: 3840, height: 2160 },
        ],
  );

  const SCALES = [100, 125, 150, 200] as const;

  const ORIENTATIONS: readonly { value: WorkDisplayOrientation; label: string }[] = [
    { value: 0, label: '0° Landscape' },
    { value: 90, label: '90° Portrait' },
    { value: 180, label: '180° Flipped' },
    { value: 270, label: '270° Portrait flipped' },
  ];

  const validation = $derived(
    validateWorkDisplayConfig({
      displayId: display.id,
      width,
      height,
      scalePercent,
      orientation,
    }),
  );

  function handleOrientationChange(next: WorkDisplayOrientation) {
    const prevPortrait = orientation === 90 || orientation === 270;
    const nextPortrait = next === 90 || next === 270;
    orientation = next;
    if (prevPortrait !== nextPortrait) {
      const nextWidth = height;
      const nextHeight = width;
      width = nextWidth;
      height = nextHeight;
    }
  }

  function handleSubmit(event: SubmitEvent) {
    event.preventDefault();
    if (!validation.valid || applying) return;
    void onapply({
      displayId: display.id,
      width,
      height,
      scalePercent,
      orientation,
    });
  }
</script>

<aside class="display-panel" aria-labelledby="{uid}-title">
  <header class="panel-head">
    <div class="head-copy">
      <div class="head-row">
        <h2 id="{uid}-title">Display settings</h2>
        <Badge tone="neutral">Single panel (8.0)</Badge>
      </div>
      <p class="sub">{display.label} · Adjust resolution, DPI scaling (100–500%) and orientation.</p>
    </div>
    <button type="button" class="close-btn" aria-label="Close display settings" onclick={onclose}>
      <Icon name="x" size={16} />
    </button>
  </header>

  {#if errorMessage}
    <div class="notice danger" role="alert">
      <Icon name="alert" size={16} />
      <span>{errorMessage}</span>
    </div>
  {/if}

  <form class="display-form" onsubmit={handleSubmit}>
    <div class="section">
      <h3>Resolution</h3>
      <div class="chip-row">
        {#each PRESETS as preset (preset.label)}
          <button
            type="button"
            class="chip-btn"
            class:active={width === preset.width && height === preset.height}
            disabled={applying}
            onclick={() => {
              width = preset.width;
              height = preset.height;
            }}
          >
            {preset.label}
          </button>
        {/each}
      </div>
      <div class="dim-grid">
        <div class="field">
          <label for="{uid}-w">Width (px, even)</label>
          <input
            id="{uid}-w"
            class="input num"
            type="number"
            min={WORK_DISPLAY_MIN_DIM}
            max={WORK_DISPLAY_MAX_DIM}
            step="2"
            disabled={applying}
            aria-invalid={Boolean(validation.widthError)}
            aria-describedby={validation.widthError ? `${uid}-w-err` : undefined}
            bind:value={width}
          />
          {#if validation.widthError}
            <p id="{uid}-w-err" class="field-error" role="alert">{validation.widthError}</p>
          {/if}
        </div>
        <div class="field">
          <label for="{uid}-h">Height (px)</label>
          <input
            id="{uid}-h"
            class="input num"
            type="number"
            min={WORK_DISPLAY_MIN_DIM}
            max={WORK_DISPLAY_MAX_DIM}
            step="1"
            disabled={applying}
            aria-invalid={Boolean(validation.heightError)}
            aria-describedby={validation.heightError ? `${uid}-h-err` : undefined}
            bind:value={height}
          />
          {#if validation.heightError}
            <p id="{uid}-h-err" class="field-error" role="alert">{validation.heightError}</p>
          {/if}
        </div>
      </div>
    </div>

    <div class="section">
      <h3>DPI scale ({WORK_DISPLAY_MIN_SCALE}–{WORK_DISPLAY_MAX_SCALE}%)</h3>
      <div class="chip-row">
        {#each SCALES as s (s)}
          <button
            type="button"
            class="chip-btn num"
            class:active={scalePercent === s}
            disabled={applying}
            onclick={() => (scalePercent = s)}
          >
            {s}%
          </button>
        {/each}
      </div>
      <div class="field">
        <label for="{uid}-scale">Custom scale (%)</label>
        <input
          id="{uid}-scale"
          class="input num"
          type="number"
          min={WORK_DISPLAY_MIN_SCALE}
          max={WORK_DISPLAY_MAX_SCALE}
          step="1"
          disabled={applying}
          aria-invalid={Boolean(validation.scaleError)}
          aria-describedby={validation.scaleError ? `${uid}-scale-err` : undefined}
          bind:value={scalePercent}
        />
        {#if validation.scaleError}
          <p id="{uid}-scale-err" class="field-error" role="alert">{validation.scaleError}</p>
        {/if}
      </div>
    </div>

    <fieldset class="orient-fieldset" disabled={applying}>
      <legend>Orientation</legend>
      <div class="orient-grid">
        {#each ORIENTATIONS as item (item.value)}
          <label class="orient-choice" class:selected={orientation === item.value}>
            <input
              type="radio"
              name="{uid}-orient"
              value={item.value}
              checked={orientation === item.value}
              onchange={() => handleOrientationChange(item.value)}
            />
            <span>{item.label}</span>
          </label>
        {/each}
      </div>
      {#if validation.orientationError}
        <p class="field-error" role="alert">{validation.orientationError}</p>
      {/if}
    </fieldset>

    <p class="note">Single-panel workstation display in 8.0. Multi-monitor workstation layouts are planned for a future release.</p>

    <footer class="form-actions">
      <button type="button" class="action-btn" disabled={applying} onclick={onclose}>Cancel</button>
      <button type="submit" class="action-btn primary" disabled={!validation.valid || applying}>
        {applying ? 'Applying…' : 'Apply display'}
      </button>
    </footer>
  </form>
</aside>

<style>
  /* Opaque neutral panel with fine divider; strictly no stream-time blur. */
  .display-panel {
    display: grid;
    gap: var(--space-4);
    align-content: start;
    width: min(26rem, 100%);
    max-height: calc(100dvh - var(--bar-height) - var(--space-6));
    overflow-y: auto;
    padding: var(--space-4);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    background: var(--panel);
    color: var(--ink);
    box-shadow: var(--edge), var(--shadow-raised);
  }
  .panel-head {
    display: flex;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-3);
    padding-bottom: var(--space-3);
    border-bottom: 1px solid var(--line);
  }
  .head-copy {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
  .head-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }
  h2 {
    font-size: var(--text-md);
  }
  .sub,
  .note {
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
    color: var(--muted);
  }
  .close-btn {
    display: grid;
    place-items: center;
    flex: none;
    border: 1px solid var(--line);
    border-radius: var(--radius-sm);
    background: var(--panel-raised);
    color: var(--ink);
    cursor: pointer;
  }
  .close-btn:hover {
    background: var(--sunken);
  }
  .display-form {
    display: grid;
    gap: var(--space-4);
  }
  .section {
    display: grid;
    gap: var(--space-2);
  }
  h3,
  .orient-fieldset legend {
    font-size: var(--text-xs);
    text-transform: uppercase;
    letter-spacing: var(--tracking-label);
    color: var(--muted);
    font-weight: var(--weight-semibold);
  }
  .orient-fieldset {
    margin: 0;
    padding: 0;
    border: 0;
    display: grid;
    gap: var(--space-2);
  }
  .chip-row {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1-5);
  }
  .chip-btn {
    min-height: var(--control-height);
    padding: var(--space-1-5) var(--space-3);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius-sm);
    background: var(--sunken);
    color: var(--ink);
    font-size: var(--text-xs);
    font-weight: var(--weight-medium);
    cursor: pointer;
  }
  .chip-btn.active {
    border-color: var(--accent);
    background: var(--accent-soft);
    color: var(--accent-text);
  }
  .dim-grid,
  .orient-grid {
    display: grid;
    grid-template-columns: repeat(2, minmax(0, 1fr));
    gap: var(--space-2);
  }
  .field {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
  .field label {
    font-size: var(--text-xs);
    color: var(--ink-2);
    font-weight: var(--weight-medium);
  }
  .field-error {
    font-size: var(--text-xs);
    color: var(--danger);
    font-weight: var(--weight-medium);
    line-height: var(--leading-snug);
  }
  .orient-choice {
    position: relative;
    display: flex;
    align-items: center;
    justify-content: center;
    min-height: var(--control-height);
    padding: var(--space-2);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius-sm);
    background: var(--sunken);
    color: var(--ink);
    font-size: var(--text-xs);
    font-weight: var(--weight-medium);
    text-align: center;
    cursor: pointer;
  }
  .orient-choice.selected {
    border-color: var(--accent);
    background: var(--accent-soft);
    color: var(--accent-text);
  }
  .orient-choice input {
    position: absolute;
    inset: 0;
    opacity: 0;
    margin: 0;
    cursor: pointer;
  }
  .orient-choice:has(input:focus-visible) {
    outline: var(--focus-width) solid var(--focus);
    outline-offset: var(--focus-offset);
  }
  .form-actions {
    display: flex;
    flex-wrap: wrap;
    justify-content: flex-end;
    gap: var(--space-2);
    padding-top: var(--space-2);
    border-top: 1px solid var(--line);
  }
  .action-btn {
    min-height: var(--control-height);
    padding: var(--space-2) var(--space-4);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius-sm);
    background: var(--panel-raised);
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
  .action-btn:disabled {
    background: var(--sunken);
    border-color: var(--line);
    color: var(--muted);
    cursor: not-allowed;
  }
</style>
