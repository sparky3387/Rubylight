<script module lang="ts">
  import type { CoverTheme } from './cover-generator';

  // One theme watch for every cover on the page: a grid of covers used to install a
  // MutationObserver and a media listener per tile. Subscribers share the single watch,
  // which is torn down when the last cover goes away.
  type ThemeListener = (theme: CoverTheme) => void;
  const listeners = new Set<ThemeListener>();
  let observer: MutationObserver | undefined;
  let watch: MediaQueryList | undefined;

  function readActiveTheme(): CoverTheme {
    if (typeof document === 'undefined') return 'dark';
    const explicit = document.documentElement.dataset.theme;
    if (explicit === 'light') return 'light';
    if (explicit === 'dark') return 'dark';
    if (typeof window !== 'undefined' && typeof window.matchMedia === 'function') {
      return window.matchMedia('(prefers-color-scheme: light)').matches ? 'light' : 'dark';
    }
    return 'dark';
  }

  function broadcast() {
    const theme = readActiveTheme();
    for (const listener of listeners) listener(theme);
  }

  function ensureWatch() {
    if (observer || typeof document === 'undefined') return;
    observer = new MutationObserver(broadcast);
    observer.observe(document.documentElement, { attributes: true, attributeFilter: ['data-theme'] });
    watch =
      typeof window !== 'undefined' && typeof window.matchMedia === 'function'
        ? window.matchMedia('(prefers-color-scheme: light)')
        : undefined;
    watch?.addEventListener?.('change', broadcast);
  }

  /** Follow the console's light/dark theme until the returned function is called. */
  export function subscribeCoverTheme(listener: ThemeListener): () => void {
    ensureWatch();
    listeners.add(listener);
    listener(readActiveTheme());
    return () => {
      listeners.delete(listener);
      if (!listeners.size) {
        observer?.disconnect();
        watch?.removeEventListener?.('change', broadcast);
        observer = undefined;
        watch = undefined;
      }
    };
  }
</script>

<script lang="ts">
  import { api } from '../../lib/api';
  import { coverVersion } from './app';
  import {
    generateCoverDataUrl,
    resolveCoverStyle,
    type CoverOrientation,
    type CoverStyle,
  } from './cover-generator';

  let {
    name,
    uuid,
    path = '',
    src: override,
    alt = '',
    style = '',
    orientation = 'portrait',
    theme = 'auto',
  }: {
    name: string;
    uuid?: string;
    /** The app's 'image-path'; empty means no cover. */
    path?: string;
    /** Show this image instead of the host's copy (an unsaved choice). */
    src?: string;
    alt?: string;
    /** Optional cover template override; empty or 'auto' picks deterministically from the title hash. */
    style?: CoverStyle | 'auto' | '';
    /** Portrait (2:3) or landscape (16:9) tile aspect ratio. */
    orientation?: CoverOrientation;
    /** Explicit theme or 'auto' to follow the console's active light/dark theme. */
    theme?: CoverTheme | 'auto';
  } = $props();

  let detectedTheme = $state<CoverTheme>('dark');

  $effect(() => {
    if (theme !== 'auto' || typeof document === 'undefined') return;
    return subscribeCoverTheme((next) => (detectedTheme = next));
  });

  const activeTheme = $derived<CoverTheme>(theme === 'auto' ? detectedTheme : theme);
  const src = $derived(override || (uuid && path ? api.apps.coverUrl(uuid, coverVersion(path)) : ''));
  let broken = $state('');
  const resolvedStyle = $derived(resolveCoverStyle(name, style));
  const generatedSrc = $derived(
    generateCoverDataUrl({
      name,
      style: resolvedStyle,
      orientation,
      theme: activeTheme,
    }),
  );
</script>

<!-- data-cover: the router morphs the cover of the game a navigation enters or leaves (lib/router.svelte.ts). -->
{#if src && broken !== src}
  <div class="cover" class:landscape={orientation === 'landscape'} data-cover={uuid}>
    <img {src} {alt} loading="lazy" draggable="false" onerror={() => (broken = src)} />
  </div>
{:else}
  <!-- No custom art: deterministic 6-template vector cover in portrait or landscape, light or dark. -->
  <div
    class="cover blank"
    class:landscape={orientation === 'landscape'}
    data-cover={uuid}
    data-cover-style={resolvedStyle}
    data-orientation={orientation}
  >
    <img class="generated" src={generatedSrc} {alt} draggable="false" />
  </div>
{/if}

<style>
  .cover {
    container-type: inline-size;
    aspect-ratio: 2 / 3;
    width: 100%;
    overflow: hidden;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
    display: grid;
    place-items: center;
  }
  .cover.landscape {
    aspect-ratio: 16 / 9;
  }
  img {
    width: 100%;
    height: 100%;
    object-fit: cover;
    display: block;
  }
  .blank {
    border-color: var(--line);
    background: var(--media-bg);
    box-shadow: var(--ring-media);
  }
  .generated {
    user-select: none;
  }
</style>
