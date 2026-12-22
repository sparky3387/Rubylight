<script lang="ts">
  // The current title stays legible at TV distance. Buttons remain in library
  // order so arrow, remote and gamepad navigation all follow the same grid.
  import { initials } from '../lib/initials';
  import type { AppEntry } from '../lib/webrtc/client';

  let {
    apps,
    covers,
    loading,
    onstart,
  }: {
    apps: readonly AppEntry[];
    /** Covers loaded so far, by app id, as `data:` URLs. */
    covers: Readonly<Record<string, string>>;
    loading: boolean;
    onstart: (app: AppEntry, gesture?: boolean) => void;
  } = $props();

  /** The tile with the focus or under the pointer; the first game until one has it. */
  let focusedId = $state('');
  const focused = $derived(apps.find((app) => app.id === focusedId) ?? apps[0]);

</script>

<section class="library" aria-label="Games">
  <header class="now">
    {#if loading}
      <p class="state" role="status">Loading games…</p>
    {:else if !focused}
      <h1>No games yet</h1>
      <p class="state">Add them in the Rubylight console on your PC.</p>
    {:else}
      <p class="state" class:running={focused.running}>
        {#if focused.running}<span class="dot" aria-hidden="true"></span>Running on the PC{:else}Ready to play{/if}
      </p>
      <h1>{focused.title}</h1>
    {/if}
  </header>
  <ul class="grid">
    {#each apps as app (app.id)}
      <li>
        <button
          class="tile"
          data-nav
          aria-label={app.running ? `${app.title}, running` : app.title}
          onclick={(event) => onstart(app, event.isTrusted)}
          onfocus={() => (focusedId = app.id)}
          onpointerenter={() => (focusedId = app.id)}
        >
          <span class="cover">
            {#if covers[app.id]}<img src={covers[app.id]} alt="" />{:else}<span class="initial" aria-hidden="true">{initials(app.title) || '?'}</span>{/if}
          </span>
          <span class="title" aria-hidden="true">
            {app.title}
            {#if app.running}<span class="badge"><span class="dot"></span>Running</span>{/if}
          </span>
        </button>
      </li>
    {/each}
  </ul>
</section>

<style>
  .library {
    position: relative;
    display: grid;
    gap: 1em;
    min-width: 0;
    isolation: isolate;
  }
  .now {
    display: grid;
    gap: 0.3em;
    min-height: 4.2em;
    align-content: end;
  }
  h1 {
    margin: 0;
    overflow: hidden;
    font-family: var(--font-display);
    font-size: 1.9em;
    font-weight: var(--weight-bold);
    letter-spacing: var(--tracking-display);
    line-height: var(--leading-tight);
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .state {
    display: flex;
    align-items: center;
    gap: 0.5em;
    margin: 0;
    color: var(--media-idle);
    font-size: 0.75em;
    font-weight: var(--weight-semibold);
    letter-spacing: var(--tracking-label);
    text-transform: uppercase;
  }
  .state.running {
    color: var(--media-ok);
  }
  .dot {
    width: 0.55em;
    height: 0.55em;
    border-radius: var(--radius-pill);
    background: var(--media-ok);
  }
  .grid {
    display: grid;
    grid-template-columns: repeat(auto-fill, minmax(min(100%, 14em), 1fr));
    gap: 0.8em;
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .tile {
    display: grid;
    grid-template-columns: 3.1em minmax(0, 1fr);
    gap: 0.85em;
    align-items: center;
    width: 100%;
    padding: 0.55em;
    border: 1px solid var(--media-line);
    border-radius: var(--radius);
    background: var(--media-panel);
    box-shadow: var(--media-edge);
    color: var(--media-ink-2);
    font: inherit;
    text-align: start;
    cursor: pointer;
    transition:
      border-color var(--duration-fast) var(--ease-standard),
      background-color var(--duration-fast) var(--ease-standard),
      transform var(--duration-fast) var(--ease-standard),
      color var(--duration-fast) var(--ease-standard);
  }
  .cover {
    position: relative;
    display: grid;
    place-items: center;
    aspect-ratio: 2 / 3;
    overflow: hidden;
    border-radius: var(--radius-xs);
    background-color: var(--media-panel-raised);
    box-shadow: var(--ring-media);
  }
  .cover img {
    width: 100%;
    height: 100%;
    object-fit: cover;
  }
  .initial {
    color: var(--media-ink);
    font-family: var(--font-display);
    font-size: 1.2em;
    font-weight: var(--weight-bold);
    letter-spacing: var(--tracking-display);
  }
  .badge {
    display: inline-flex;
    align-items: center;
    gap: 0.4em;
    margin-top: 0.25em;
    padding: 0.1em 0.5em;
    border: 1px solid color-mix(in srgb, var(--media-ok) 35%, transparent);
    border-radius: var(--radius-pill);
    background: color-mix(in srgb, var(--media-ok) 14%, transparent);
    color: var(--media-ok);
    font-size: 0.72em;
    font-weight: var(--weight-semibold);
  }
  .title {
    display: grid;
    justify-items: start;
    font-size: 0.95em;
    font-weight: var(--weight-medium);
    overflow-wrap: anywhere;
  }
  .tile:focus {
    outline: 3px solid var(--media-focus);
    outline-offset: 3px;
  }
  .tile:focus,
  .tile:hover {
    color: var(--media-ink);
    background: var(--media-panel-raised);
    border-color: var(--media-line-strong);
  }
  @media (prefers-reduced-motion: no-preference) {
    .tile:focus,
    .tile:hover {
      transform: translateY(-2px);
    }
  }
  @media (max-width: 600px) {
    h1 { font-size: 1.4em; }
  }
</style>
