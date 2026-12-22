<script lang="ts">
  import { onDestroy, onMount } from 'svelte';
  import StatusPill from '../StatusPill.svelte';
  import Button from '../Button.svelte';
  import Panel from '../Panel.svelte';
  import LoadState from '../LoadState.svelte';
  import DisplayTopologyCanvas from '../devices/DisplayTopologyCanvas.svelte';
  import { api, type ArrangeDisplayItem, type DisplayDevice, type GoldenStatus, type PrivacyCurtainStatus } from '../../lib/api';
  import { confirm, failed, notify } from '../../lib/feedback.svelte';
  import { reason } from './util';

  type Action = 'save' | 'restore' | 'delete' | 'disconnect' | 'reset' | 'dismissCurtain';

  let golden = $state<GoldenStatus | null>(null);
  let loadError = $state('');
  let running = $state<Action | null>(null);
  /** The displays as they are now, for the map: read apart from the saved layout, so one failing leaves the other. */
  let displays = $state<DisplayDevice[] | null>(null);
  let displaysError = $state('');
  /** Physical monitor privacy curtain status, when reported by the host. */
  let curtain = $state<PrivacyCurtainStatus | null>(null);

  let alive = true;
  let latestGolden = 0;
  let latestDisplays = 0;
  let latestCurtain = 0;

  async function loadPrivacyCurtain() {
    const id = ++latestCurtain;
    try {
      const next = await api.privacyCurtain.status();
      if (alive && id === latestCurtain) curtain = next;
    } catch {
      if (alive && id === latestCurtain) curtain = null;
    }
  }

  async function loadDisplays() {
    const id = ++latestDisplays;
    try {
      const next = await api.displays.devices();
      if (!alive || id !== latestDisplays) return;
      displays = next;
      displaysError = '';
    } catch (error) {
      if (!alive || id !== latestDisplays) return;
      displaysError = reason(error);
    }
  }

  async function applyArrangement(arranged: ArrangeDisplayItem[]) {
    try {
      const result = await api.displays.arrange(arranged);
      if (!alive) return;
      if (Array.isArray(result.displays) && result.displays.length > 0) {
        latestDisplays++;
        displays = result.displays;
      } else {
        await loadDisplays();
      }
      await load();
    } catch (error) {
      if (alive) failed('Applying the display arrangement failed', error, 'danger');
      throw error;
    }
  }

  async function load() {
    const id = ++latestGolden;
    try {
      const next = await api.displays.goldenStatus();
      if (!alive || id !== latestGolden) return;
      golden = next;
      loadError = '';
    } catch (error) {
      if (!alive || id !== latestGolden) return;
      loadError = reason(error);
    }
  }

  async function run(action: Action, task: () => Promise<unknown>, failure: string) {
    if (running !== null) return;
    running = action;
    try {
      await task();
    } catch (error) {
      if (alive) failed(failure, error);
    } finally {
      if (alive) running = null;
    }
    if (alive) await Promise.all([load(), loadDisplays(), loadPrivacyCurtain()]);
  }

  async function dismissCurtain() {
    if (running !== null) return;
    running = 'dismissCurtain';
    try {
      const next = await api.privacyCurtain.dismiss();
      if (!alive) return;
      latestCurtain++;
      curtain = next;
      notify('Privacy curtain dismissed.', 'ok');
    } catch (error) {
      if (alive) failed('Dismissing the privacy curtain failed', error);
    } finally {
      if (alive) running = null;
    }
    if (alive) await Promise.all([load(), loadDisplays(), loadPrivacyCurtain()]);
  }

  async function save() {
    if (running !== null) return;
    if (
      golden?.exists &&
      !(await confirm({
        title: 'Replace the saved layout?',
        message: 'The current display layout replaces the one saved before.',
        confirm: 'Replace',
      }))
    )
      return;
    if (alive) await run('save', api.displays.exportGolden, 'Saving the layout failed');
  }

  const restore = () =>
    run('restore', api.displays.restoreGolden, 'Restoring the layout failed');
  async function reset() {
    if (running !== null) return;
    const ok = await confirm({
      title: 'Reset display settings memory?',
      message: 'Rubylight forgets the display changes it would undo after a stream. Displays stay as they are now.',
      confirm: 'Reset',
      danger: true,
    });
    if (ok && alive)
      await run('reset', api.displays.resetPersistence, 'Resetting display settings failed');
  }

  async function remove() {
    if (running !== null) return;
    const ok = await confirm({
      title: 'Delete the saved layout?',
      message: 'Removes the saved layout so it can no longer be restored manually from here. Automatic display restore after streams is unchanged.',
      confirm: 'Delete',
      danger: true,
    });
    if (ok && alive) await run('delete', api.displays.deleteGolden, 'Deleting the layout failed');
  }

  async function disconnect() {
    if (running !== null) return;
    const ok = await confirm({
      title: 'Disconnect virtual displays?',
      message: 'This stops every stream and removes the virtual displays Rubylight created.',
      confirm: 'Disconnect',
      danger: true,
    });
    if (ok && alive)
      await run('disconnect', api.displays.disconnectVirtual, 'Disconnecting failed');
  }

  onMount(() => {
    void load();
    void loadDisplays();
    void loadPrivacyCurtain();
  });
  onDestroy(() => {
    alive = false;
  });
</script>

<Panel id="displays" title="Displays" level={3} description="Save a known-good monitor layout so you can restore it manually if displays ever get stuck. Rubylight restores each stream's pre-stream layout automatically.">
  {#snippet actions()}
    {#if golden?.exists}
      {#if golden.comparison_available && golden.current_mismatch_reason}
        <StatusPill status="warning" label="Differs from current" />
      {:else if golden.comparison_available}
        <StatusPill status="ready" label="Matches current" />
      {:else}
        <StatusPill status="idle" label="Saved" />
      {/if}
    {:else if golden}
      <StatusPill status="idle" label="No saved layout" />
    {/if}
  {/snippet}
  {#if golden}
    <div class="stack body">
      {#if loadError}
        <LoadState error={loadError} what="the display layout" stale onretry={load} />
      {/if}
      <div class="group">
        <h4>Displays now</h4>
        <DisplayTopologyCanvas {displays} error={displaysError} onretry={loadDisplays} editable onapply={applyArrangement} />
      </div>
      <div class="columns">
        <div class="group">
          <h4>Saved layout</h4>
          <p class="text">
            {#if !golden.exists}
              No layout is saved.
            {:else if !golden.comparison_available}
              A layout is saved. Rubylight couldn’t compare it with the displays as they are now.
            {:else if golden.current_mismatch_reason}
              A layout is saved. The displays are arranged differently right now.
            {:else}
              A layout is saved and matches the displays as they are now.
            {/if}
          </p>
          <div class="row layout-actions">
            <Button disabled={running !== null} busy={running === 'save'} onclick={save}>Save current layout</Button>
            <Button disabled={!golden.exists || running !== null} busy={running === 'restore'} onclick={restore}>
              Restore saved layout
            </Button>
            <Button variant="danger" disabled={!golden.exists || running !== null} busy={running === 'delete'} onclick={remove}>
              Delete saved layout
            </Button>
          </div>
        </div>
        <div class="group recovery">
          <h4>Recovery</h4>
          {#if curtain}
            <div class="action">
              <div>
                <p class="text">Dismiss privacy curtain</p>
                <p class="muted hint">
                  {#if curtain.active}
                    Covering {curtain.monitors_covered} physical {curtain.monitors_covered === 1 ? 'display' : 'displays'} ({curtain.mode}). Dismiss immediately to uncover your monitors.
                  {:else if curtain.emergency_dismissed}
                    Privacy curtain was dismissed for the active stream. Physical monitors are uncovered.
                  {:else}
                    Emergency recovery that immediately uncovers physical monitors if a privacy curtain stays up.
                  {/if}
                </p>
              </div>
              <Button
                variant={curtain.active ? 'danger' : 'secondary'}
                disabled={running !== null}
                busy={running === 'dismissCurtain'}
                onclick={dismissCurtain}
              >
                Dismiss privacy curtain
              </Button>
            </div>
          {/if}
          <div class="action">
            <div>
              <p class="text">Disconnect virtual displays</p>
              <p class="muted hint">Stops every stream and removes the virtual displays Rubylight created.</p>
            </div>
            <Button variant="danger" disabled={running !== null} busy={running === 'disconnect'} onclick={disconnect}>
              Disconnect
            </Button>
          </div>
          <div class="action">
            <div>
              <p class="text">Reset display settings memory</p>
              <p class="muted hint">For displays that keep returning to an old setup after streams.</p>
            </div>
            <Button variant="danger" disabled={running !== null} busy={running === 'reset'} onclick={reset}>Reset</Button>
          </div>
        </div>
      </div>
      <p class="muted hint">Saving, restoring and resetting fail while a stream is running.</p>
    </div>
  {:else}
    <LoadState error={loadError} what="the display layout" onretry={load} />
  {/if}
</Panel>

<style>
  .body {
    container-type: inline-size;
  }
  .columns {
    display: grid;
    grid-template-columns: minmax(0, 1fr);
    gap: var(--space-5);
  }
  .group {
    display: grid;
    gap: var(--space-3);
    align-content: start;
  }
  .recovery {
    padding-top: var(--space-4);
    border-top: 1px solid var(--line);
  }
  @container (min-width: 760px) {
    .columns {
      grid-template-columns: repeat(2, minmax(0, 1fr));
      gap: var(--space-6);
    }
    .recovery {
      padding-top: 0;
      padding-left: var(--space-6);
      border-top: 0;
      border-left: 1px solid var(--line);
    }
  }
  h4 {
    margin: 0;
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
  }
  .text {
    font-size: var(--text-sm);
  }
  .hint {
    font-size: var(--text-xs);
    line-height: 1.45;
  }
  .action {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: var(--space-3);
    flex-wrap: wrap;
  }
  .action > div {
    flex: 1 1 220px;
    display: grid;
    gap: 2px;
  }
  /* On a phone, actions line up as full-width buttons instead of a ragged stack. */
  @container (max-width: 480px) {
    .layout-actions {
      flex-direction: column;
      align-items: stretch;
    }
    .action {
      align-items: stretch;
      flex-direction: column;
    }
    .action > div {
      flex: none;
    }
  }
</style>
