<script lang="ts">
  import Button from '../Button.svelte';
  import { presets } from '../../lib/stream-presets';
  import { link } from '../../lib/router.svelte';
  import OverrideCascadeCards from './OverrideCascadeCards.svelte';
  import { CASCADE_KEYS, cascadeSetting, isSet } from './override-cascade';
  import { CONFIG_KEY, STREAM_PRESET, type AppDraft } from './draft.svelte';
  import { gameLayer, resetGameOverrides, setGameOverride, type gameOverrides } from './game-overrides';

  let { draft, overrides, host, hostError, loadHost }: {
    draft: AppDraft;
    overrides: ReturnType<typeof gameOverrides>;
    host: Record<string, unknown> | null;
    hostError: string;
    loadHost: () => void;
  } = $props();

  const uid = $props.id();
  let resets = $state(0);
  const config = $derived(gameLayer(draft.app));
  const preset = $derived(String(config?.[STREAM_PRESET] ?? ''));
  // Keep the dedicated Sound and RTX controls authoritative. An existing
  // config override takes precedence over them and must remain editable.
  const skip = $derived(CASCADE_KEYS.filter(key =>
    (key === 'play_audio_on_pc' || key.startsWith('rtx_hdr')) && !isSet(draft.app[CONFIG_KEY]?.[key])));
  const others = $derived(overrides.keys.filter(key => key !== STREAM_PRESET && !CASCADE_KEYS.includes(key)));
  function reset(event: MouseEvent) {
    // The reset action disappears when the draft returns to host defaults.
    if (event.currentTarget instanceof HTMLElement) {
      event.currentTarget.closest('details')?.querySelector('summary')?.focus({ preventScroll: true });
    }
    resetGameOverrides(draft.app);
    resets++;
  }
</script>

<div class="overrides">
  <div class="intro">
    <p>Changes apply only to this game. <a href="/settings" use:link>Blanket host defaults</a> apply unless a game or device sets its own value.</p>
    {#if overrides.count || draft.gameOverrideInvalid}
      <Button size="sm" onclick={reset}>Reset game overrides</Button>
    {/if}
  </div>
  {#if overrides.fields.length}
    <p class="muted">Reset includes this game’s stream settings in the sections below. Device profiles and launch options stay as saved.</p>
  {/if}
  <label class="preset">
    Stream preset
    <select class="select" value={preset} onchange={(event) => setGameOverride(draft.app, STREAM_PRESET, event.currentTarget.value || undefined)}>
      <option value="">Use the host or device preset</option>
      {#if preset && !presets.some(item => item.id === preset)}<option value={preset}>{preset}</option>{/if}
      {#each presets as item (item.id)}<option value={item.id}>{item.label}</option>{/each}
    </select>
  </label>
  {#each others as key (key)}
    <div class="extra">
      <span>{cascadeSetting(key)?.label ?? key.replaceAll('_', ' ')}</span>
      <Button size="sm" variant="ghost" onclick={() => setGameOverride(draft.app, key, undefined)}>Reset to inherited</Button>
    </div>
  {/each}
  {#key `${draft.resetCount}-${resets}`}
    <OverrideCascadeCards
      compact
      id="{uid}-game"
      layers={[{ id: 'app', name: 'This game', values: config }, { id: 'host', name: 'Host', values: host }]}
      {skip}
      {hostError}
      onretry={loadHost}
      bind:invalid={draft.gameOverrideInvalid}
      onset={(key, value) => setGameOverride(draft.app, key, value)}
    />
  {/key}
</div>

<style>
  .overrides { display: grid; min-width: 0; gap: var(--space-3); }
  .intro, .extra, .preset {
    display: flex;
    flex-wrap: wrap;
    justify-content: space-between;
    align-items: center;
    gap: var(--space-3);
  }
  .intro p { color: var(--ink-2); max-width: 68ch; }
  a { color: var(--accent-text); }
  .preset { font-weight: var(--weight-semibold); }
  .select { max-width: 100%; width: min(100%, 20rem); font-weight: var(--weight-regular); }
</style>
