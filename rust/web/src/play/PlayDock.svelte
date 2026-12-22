<script lang="ts">
  /**
   * The play dock: the stream's controls on one deck, hidden while the game plays. Holding Back,
   * Escape or the pad's left centre button for a second opens it, and so does the handle at the
   * top edge.
   *
   * It floats over live video, so its surfaces are solid media tokens: no `backdrop-filter`, which
   * stalls the compositor of TV browsers. Every control is 44 px or taller and carries `data-nav`,
   * so a remote, a pad and the arrow keys move over it (Play.svelte's `move`).
   */
  import { onDestroy } from 'svelte';
  import Icon, { type IconName } from '../components/Icon.svelte';
  import PlayGlyphBar from './PlayGlyphBar.svelte';
  import type { InputSource } from './play-input-source';

  let {
    title,
    picture,
    codecs = [],
    codec = '',
    sizes = [],
    size = '',
    rates = [],
    rate = 0,
    recommended = false,
    recommendedPicture = '',
    muted,
    volume = 1,
    stats,
    fullscreen,
    canFullscreen,
    pointerLock = false,
    canPointerLock = false,
    source,
    box = $bindable(),
    onresume,
    oncodec,
    onsize,
    onrate,
    onrecommended,
    oncopydiagnostics,
    onvolume,
    onfullscreen,
    onpointerlock,
    onmute,
    onstats,
    ondisconnect,
    onquit,
  }: {
    /** The game that plays. */
    title: string;
    /** The picture in words: "HEVC · 1080p60". */
    picture: string;
    /** Receivable video codecs when more than one is offered. */
    codecs?: readonly { id: string; name: string }[];
    /** Active codec id. */
    codec?: string;
    /** Offered stream resolutions for the active codec when more than one exists. */
    sizes?: readonly { id: string; label: string }[];
    /** Active resolution id ("1920x1080"). */
    size?: string;
    /** Offered frame rates for the active codec and resolution when more than one exists. */
    rates?: readonly { fps: number; label: string }[];
    /** Active frame rate in fps. */
    rate?: number;
    /** True when the active stream already uses the hardware-recommended default with no saved override. */
    recommended?: boolean;
    /** Human-readable description of the recommended picture default (e.g. "HEVC · 1080p60"). */
    recommendedPicture?: string;
    muted: boolean;
    /** Stream output volume in [0, 1], synchronized with mute. */
    volume?: number;
    /** Whether the stats capsule shows. */
    stats: boolean;
    fullscreen: boolean;
    /** False where the browser has no full screen (an iPhone). */
    canFullscreen: boolean;
    /** Whether clicking the picture locks the mouse for relative FPS motion. */
    pointerLock?: boolean;
    /** False where the browser has no Pointer Lock API. */
    canPointerLock?: boolean;
    /** The input in the player's hands, for the hints under the controls. */
    source: InputSource;
    /** The dock's element, for the page's focus moves. */
    box?: HTMLElement;
    onresume: () => void;
    oncodec?: (id: string) => void;
    onsize?: (id: string) => void;
    onrate?: (fps: number) => void;
    onrecommended?: () => void;
    oncopydiagnostics?: () => Promise<boolean | void> | boolean | void;
    onvolume?: (value: number) => void;
    onfullscreen: () => void;
    onpointerlock?: () => void;
    onmute: () => void;
    onstats: () => void;
    ondisconnect: () => void;
    onquit: () => void;
  } = $props();

  const showCodecs = $derived(codecs.length > 1 && Boolean(oncodec));
  const showSizes = $derived(sizes.length > 1 && Boolean(onsize));
  const showRates = $derived(rates.length > 1 && Boolean(onrate));
  const showRecommended = $derived(Boolean(onrecommended) && (showCodecs || showSizes || showRates || !recommended));
  const showPictureRow = $derived(showCodecs || showSizes || showRates || showRecommended);
  const shownVolume = $derived(muted ? 0 : Math.max(0, Math.min(1, volume)));
  const volumePercent = $derived(Math.round(shownVolume * 100));

  let confirmQuit = $state(false);
  let diagCopied = $state(false);
  let diagTimer: ReturnType<typeof setTimeout> | undefined;

  async function handleCopyDiagnostics() {
    if (!oncopydiagnostics) return;
    try {
      const ok = await oncopydiagnostics();
      if (ok === false) return;
      diagCopied = true;
      clearTimeout(diagTimer);
      diagTimer = setTimeout(() => (diagCopied = false), 1800);
    } catch {
      diagCopied = false;
    }
  }

  onDestroy(() => {
    clearTimeout(diagTimer);
  });

  // A native <dialog>: the browser traps Tab inside it and Escape fires cancel, which resumes the game.
  let element = $state<HTMLDialogElement>();
  /** No showModal (an old TV browser): the dock renders as a plain overlay instead of claiming to be modal. */
  let fallback = $state(false);
  $effect(() => {
    box = element;
    if (!element || element.open) return;
    if (typeof element.showModal === 'function') {
      try {
        element.showModal();
        return;
      } catch {
        // Fall through to the overlay rendering below.
      }
    }
    fallback = true;
    element.setAttribute('open', '');
  });
  function cancel(event: Event) {
    event.preventDefault();
    onresume();
  }
  function escape(event: KeyboardEvent) {
    if (fallback && event.key === 'Escape') {
      event.preventDefault();
      onresume();
    }
  }

  function pressQuit() {
    if (!confirmQuit) {
      confirmQuit = true;
      return;
    }
    confirmQuit = false;
    onquit();
  }
</script>

{#snippet control(icon: IconName, label: string, detail: string, action: () => void, pressed: boolean | undefined = undefined)}
  <button class="control" data-nav aria-pressed={pressed} onclick={action}>
    <Icon name={icon} />
    <span class="label">{label}</span>
    {#if detail}<span class="detail">{detail}</span>{/if}
  </button>
{/snippet}

<dialog class="scrim" class:fallback bind:this={element} aria-label="Stream menu" aria-modal={fallback ? undefined : true} oncancel={cancel} onkeydown={escape}>
  <!-- A click beside the dock goes back to the game, as Back does. -->
  <button class="away" tabindex="-1" aria-hidden="true" onclick={onresume}></button>
  <div class="dock">
    <header>
      <div class="what">
        <p class="eyebrow">Playing</p>
        <h2>{title || 'Game'}</h2>
      </div>
      {#if picture || oncopydiagnostics}
        <div class="header-meta">
          {#if picture}<p class="picture">{picture}</p>{/if}
          {#if oncopydiagnostics}
            <button
              type="button"
              class="codec-pill copy-diag-btn"
              data-nav
              aria-label={diagCopied ? 'Copied diagnostics' : 'Copy diagnostics'}
              onclick={handleCopyDiagnostics}
            >
              <Icon name={diagCopied ? 'check' : 'copy'} size={15} />
              <span>{diagCopied ? 'Copied' : 'Copy diagnostics'}</span>
            </button>
            <span class="visually-hidden" role="status">{diagCopied ? 'Copied stream diagnostics.' : ''}</span>
          {/if}
        </div>
      {/if}
    </header>
    {#if showPictureRow}
      <div class="picture-rows">
        {#if showCodecs && oncodec}
          <div class="codecs" role="group" aria-label="Video codec">
            <span class="codecs-label">Codec</span>
            <div class="codec-pills">
              {#each codecs as item (item.id)}
                <button
                  type="button"
                  class="codec-pill"
                  class:active={item.id === codec}
                  data-nav
                  aria-pressed={item.id === codec}
                  onclick={() => item.id !== codec && oncodec(item.id)}
                >
                  {item.name}
                </button>
              {/each}
            </div>
          </div>
        {/if}
        {#if showSizes && onsize}
          <div class="codecs" role="group" aria-label="Resolution">
            <span class="codecs-label">Resolution</span>
            <div class="codec-pills">
              {#each sizes as item (item.id)}
                <button
                  type="button"
                  class="codec-pill"
                  class:active={item.id === size}
                  data-nav
                  aria-pressed={item.id === size}
                  onclick={() => item.id !== size && onsize(item.id)}
                >
                  {item.label}
                </button>
              {/each}
            </div>
          </div>
        {/if}
        {#if showRates && onrate}
          <div class="codecs" role="group" aria-label="Frame rate">
            <span class="codecs-label">Frame rate</span>
            <div class="codec-pills">
              {#each rates as item (item.fps)}
                <button
                  type="button"
                  class="codec-pill"
                  class:active={item.fps === rate}
                  data-nav
                  aria-pressed={item.fps === rate}
                  onclick={() => item.fps !== rate && onrate(item.fps)}
                >
                  {item.label}
                </button>
              {/each}
            </div>
          </div>
        {/if}
        {#if showRecommended && onrecommended}
          <div class="codecs" role="group" aria-label="Picture quality reset">
            <span class="codecs-label">Quality</span>
            <div class="codec-pills">
              <button
                type="button"
                class="codec-pill"
                class:active={recommended}
                data-nav
                aria-pressed={recommended}
                aria-label={recommendedPicture ? `Recommended (${recommendedPicture})` : 'Recommended'}
                title={recommendedPicture ? `Reset to ${recommendedPicture}` : 'Reset to recommended quality'}
                onclick={() => onrecommended()}
              >
                Recommended
              </button>
            </div>
          </div>
        {/if}
      </div>
    {/if}
    {#if onvolume}
      <div class="volume-row" role="group" aria-label="Stream volume">
        <span class="codecs-label">Volume</span>
        <input
          type="range"
          class="volume-slider"
          data-nav
          aria-label="Stream volume"
          aria-valuetext="{volumePercent}%"
          min="0"
          max="1"
          step="0.05"
          value={shownVolume}
          oninput={(event) => onvolume(Number(event.currentTarget.value))}
        />
        <span class="volume-value" aria-hidden="true">{volumePercent}%</span>
      </div>
    {/if}
    <div class="controls">
      <button class="control primary" data-nav onclick={() => { confirmQuit = false; onresume(); }}>
        <Icon name="play" />
        <span class="label">Back to game</span>
      </button>
      {#if canFullscreen}
        {@render control('fullscreen', 'Full screen', fullscreen ? 'On' : 'Off', onfullscreen, fullscreen)}
      {/if}
      {#if canPointerLock && source !== 'touch' && onpointerlock}
        {@render control('lock', 'Lock mouse', pointerLock ? 'On' : 'Off', onpointerlock, pointerLock)}
      {/if}
      {@render control(muted ? 'mute' : 'sound', 'Sound', muted ? 'Off' : 'On', onmute, !muted)}
      {@render control('stats', 'Stats', stats ? 'On' : 'Off', onstats, stats)}
    </div>
    <div class="controls leave">
      <button class="control" data-nav onclick={() => { confirmQuit = false; ondisconnect(); }}>
        <Icon name="signout" />
        <span class="label">Disconnect</span>
        <span class="detail">The game keeps running</span>
      </button>
      <button class="control danger" class:confirming={confirmQuit} data-nav onclick={pressQuit} onblur={() => (confirmQuit = false)}>
        <Icon name="power" />
        <span class="label">{confirmQuit ? 'Confirm quit?' : 'Quit game'}</span>
        <span class="detail">{confirmQuit ? 'Press again to close on PC' : 'Closes it on the PC'}</span>
      </button>
    </div>
    <PlayGlyphBar {source} context="dock" />
  </div>
</dialog>

<style>
  /* Dims the picture without blurring it. */
  .scrim {
    /* A top-layer <dialog>: fixed to the viewport, and no UA dialog chrome. */
    position: fixed;
    inset: 0;
    z-index: var(--z-overlay);
    width: auto;
    height: auto;
    max-width: none;
    max-height: none;
    margin: 0;
    border: 0;
    display: grid;
    align-items: end;
    justify-items: center;
    padding: 5vh 5vw;
    box-sizing: border-box;
    background: var(--media-scrim);
    overflow: auto;
  }
  .scrim::backdrop {
    background: transparent;
  }
  /* Without showModal the element carries `open` but is no top-layer modal; the fixed positioning above still covers the picture. */
  .scrim.fallback {
    display: grid;
  }
  .away {
    position: absolute;
    inset: 0;
    border: 0;
    background: none;
    cursor: default;
  }
  .dock {
    position: relative;
    display: grid;
    gap: 1em;
    width: min(58em, 100%);
    box-sizing: border-box;
    padding: 1.25em;
    border: 1px solid var(--media-line-strong);
    border-radius: var(--radius-xl);
    background: var(--media-panel);
    background-image: radial-gradient(
      110% 95% at 0% 0%,
      color-mix(in srgb, var(--media-accent) 12%, transparent),
      transparent 55%
    );
    box-shadow: var(--media-edge), var(--media-shadow);
    color: var(--media-ink);
    animation: rise var(--duration-base) var(--ease-standard);
  }
  @keyframes rise {
    from {
      opacity: 0;
      transform: translateY(1em);
    }
  }
  @media (prefers-reduced-motion: reduce) {
    .dock {
      animation: none;
    }
  }
  header {
    display: flex;
    flex-wrap: wrap;
    align-items: end;
    justify-content: space-between;
    gap: 0.4em 1em;
    min-width: 0;
  }
  .what {
    min-width: 0;
  }
  .eyebrow {
    margin: 0;
    color: var(--media-accent-text);
    font-size: 0.65em;
    font-weight: var(--weight-semibold);
    letter-spacing: var(--tracking-label);
    text-transform: uppercase;
  }
  h2 {
    margin: 0;
    overflow: hidden;
    font-family: var(--font-display);
    font-size: 1.4em;
    font-weight: var(--weight-bold);
    letter-spacing: var(--tracking-display);
    line-height: var(--leading-tight);
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .header-meta {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 0.5em;
  }
  .copy-diag-btn {
    display: inline-flex;
    align-items: center;
    gap: 0.45em;
  }
  .picture {
    margin: 0;
    padding: 0.25em 0.7em;
    border: 1px solid var(--media-line);
    border-radius: var(--radius-pill);
    background: var(--media-panel-raised);
    color: var(--media-ink-2);
    font-size: 0.7em;
    font-variant-numeric: tabular-nums;
    white-space: nowrap;
  }
  .picture-rows {
    display: flex;
    flex-wrap: wrap;
    gap: 0.55em;
  }
  .codecs {
    flex: 1 1 auto;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: 0.5em 0.8em;
    padding: 0.45em 0.75em;
    border: 1px solid var(--media-line);
    border-radius: var(--radius-lg);
    background: var(--media-bg);
  }
  .volume-row {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr) auto;
    align-items: center;
    gap: 0.75em;
    padding: 0.35em 0.75em;
    border: 1px solid var(--media-line);
    border-radius: var(--radius-lg);
    background: var(--media-bg);
  }
  .volume-slider {
    width: 100%;
    min-height: max(44px, 2.3em);
    margin: 0;
    accent-color: var(--media-accent);
    cursor: pointer;
    background: transparent;
  }
  .volume-slider:focus-visible,
  .volume-slider:focus {
    outline: 4px solid var(--media-focus);
    outline-offset: 2px;
    border-radius: var(--radius-sm);
  }
  .volume-value {
    min-width: 3.2em;
    text-align: end;
    color: var(--media-ink-2);
    font-size: 0.75em;
    font-weight: var(--weight-semibold);
    font-variant-numeric: tabular-nums;
  }
  .codecs-label {
    color: var(--media-idle);
    font-size: 0.7em;
    font-weight: var(--weight-semibold);
    letter-spacing: var(--tracking-label);
    text-transform: uppercase;
  }
  .codec-pills {
    display: flex;
    flex-wrap: wrap;
    gap: 0.4em;
  }
  .codec-pill {
    min-height: max(44px, 2.3em);
    padding: 0.25em 0.9em;
    border: 1px solid var(--media-line);
    border-radius: var(--radius-pill);
    background: var(--media-panel);
    color: var(--media-ink-2);
    font: inherit;
    font-size: 0.75em;
    font-weight: var(--weight-semibold);
    cursor: pointer;
    transition:
      border-color var(--duration-fast) var(--ease-standard),
      background-color var(--duration-fast) var(--ease-standard),
      color var(--duration-fast) var(--ease-standard);
  }
  .codec-pill:hover:not(.active) {
    border-color: var(--media-line-strong);
    color: var(--media-ink);
  }
  .codec-pill.active {
    border-color: var(--media-accent);
    background: var(--media-accent);
    color: var(--media-accent-ink);
  }
  .codec-pill:focus-visible,
  .codec-pill:focus {
    outline: 4px solid var(--media-focus);
    outline-offset: 2px;
  }
  /* Generous single-row deck on desktop so English, German and CJK labels never clip;
     on tablet and phone, Back to game spans full width over balanced toggle tiles. */
  .controls {
    display: grid;
    grid-template-columns: minmax(max-content, 1.15fr) repeat(auto-fit, minmax(9.5em, 1fr));
    grid-auto-flow: column;
    grid-auto-columns: minmax(9.5em, 1fr);
    gap: 0.65em;
  }
  .controls.leave {
    grid-template-columns: repeat(2, minmax(0, 1fr));
    grid-auto-flow: row;
  }
  @media (max-width: 1120px) {
    .controls {
      grid-template-columns: repeat(2, minmax(0, 1fr));
      grid-auto-flow: row;
      grid-auto-columns: auto;
    }
    .controls:not(.leave) > .primary {
      grid-column: 1 / -1;
    }
    .controls:not(.leave) > :last-child:nth-child(even) {
      grid-column: span 2;
    }
  }
  @media (max-width: 520px) {
    .scrim {
      padding: var(--space-3);
    }
    .dock {
      padding: 0.95em;
      gap: 0.75em;
      border-radius: var(--radius-lg);
    }
    .controls,
    .controls.leave {
      grid-template-columns: minmax(0, 1fr);
      gap: 0.5em;
    }
    .controls:not(.leave) > .primary,
    .controls:not(.leave) > :last-child:nth-child(even) {
      grid-column: auto;
    }
  }
  .leave {
    padding-top: 1em;
    border-top: 1px solid var(--media-line);
  }
  .control {
    display: grid;
    grid-template-columns: auto minmax(0, 1fr);
    align-items: center;
    gap: 0 0.6em;
    min-height: max(44px, 3.2em);
    padding: 0.5em 0.9em;
    border: 2px solid var(--media-line);
    border-radius: var(--radius);
    background: var(--media-panel-raised);
    box-shadow: var(--media-edge);
    color: var(--media-ink);
    font: inherit;
    font-size: 0.85em;
    font-weight: var(--weight-semibold);
    text-align: start;
    cursor: pointer;
    transition:
      border-color var(--duration-fast) var(--ease-standard),
      background-color var(--duration-fast) var(--ease-standard),
      transform var(--duration-fast) var(--ease-standard);
  }
  .control :global(svg) {
    grid-row: span 2;
    width: 1.25em;
    height: 1.25em;
  }
  .label {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .label:last-child {
    grid-row: span 2;
  }
  .detail {
    grid-column: 2;
    color: var(--media-idle);
    font-size: 0.78em;
    font-weight: var(--weight-medium);
  }
  .control[aria-pressed='true'] {
    border-color: color-mix(in srgb, var(--media-ok) 45%, var(--media-line));
  }
  .control[aria-pressed='true'] .detail {
    color: var(--media-ok);
  }
  .control:hover {
    border-color: var(--media-line-strong);
    background: color-mix(in srgb, var(--media-panel-raised) 88%, var(--media-ink) 12%);
  }
  .control:focus-visible,
  .control:focus {
    outline: 4px solid var(--media-focus);
    outline-offset: 3px;
    border-color: var(--media-focus);
    transform: scale(1.02);
  }
  .primary {
    border-color: var(--media-accent);
    background: var(--media-accent);
    color: var(--media-accent-ink);
  }
  .primary:hover {
    border-color: var(--media-accent-strong);
    background: var(--media-accent-strong);
  }
  .danger {
    border-color: color-mix(in srgb, var(--media-danger) 40%, var(--media-panel));
    background: color-mix(in srgb, var(--media-danger) 14%, var(--media-panel));
    color: var(--media-danger);
  }
  .danger.confirming {
    border-color: var(--media-danger);
    background: color-mix(in srgb, var(--media-danger) 28%, var(--media-panel));
    color: var(--media-ink);
  }
  .danger .detail {
    color: var(--media-ink-2);
  }
  @media (prefers-reduced-motion: reduce) {
    .control {
      transition: none;
    }
    .control:focus {
      transform: none;
    }
  }
</style>
