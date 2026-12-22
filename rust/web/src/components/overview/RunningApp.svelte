<script lang="ts">
  import Badge from '../Badge.svelte';
  import Button from '../Button.svelte';
  import Panel from '../Panel.svelte';
  import SuspendButton from '../session/SuspendButton.svelte';
  import { api, type QuickSuspendStatus, type SessionStatus } from '../../lib/api';
  import { isSuspended } from '../../lib/quick-suspend';
  import { confirm, failed } from '../../lib/feedback.svelte';

  let {
    status,
    quick = null,
    error,
    onchange,
  }: { status: SessionStatus | null; quick?: QuickSuspendStatus | null; error: string | null; onchange: () => void } = $props();

  let closing = $state(false);
  const name = $derived(status?.app?.name || status?.appName || 'Unnamed app');

  async function close() {
    const app = name;
    const ok = await confirm({
      title: `Quit ${app}?`,
      message: 'The game quits on this PC and every stream ends. Unsaved progress may be lost.',
      confirm: 'Quit game',
      danger: true,
    });
    if (!ok) return;
    closing = true;
    try {
      await api.apps.close();
      onchange();
    } catch (failure) {
      failed('Quitting the game failed', failure);
    } finally {
      closing = false;
    }
  }
</script>

<Panel title="Running app">
  {#if !status}
    <p class="muted">{error ? `Can't check for a running app: ${error}` : 'Checking for a running app…'}</p>
  {:else if status.appRunning}
    <div class="app">
      <div class="text">
        <div class="name">
          <strong>{name}</strong>
          {#if isSuspended(quick)}
            <Badge tone="warn">Suspended</Badge>
          {:else if status.paused}
            <Badge tone="warn">Paused</Badge>
          {:else}
            <Badge tone="live">Running</Badge>
          {/if}
        </div>
        <p class="muted">
          {status.paused
            ? 'No device is connected. It keeps running until a device resumes it or you quit it.'
            : 'Quitting it ends every stream.'}
        </p>
      </div>
      <div class="actions">
        <SuspendButton {quick} size="sm" {onchange} />
        <Button variant="danger" size="sm" icon="power" busy={closing} onclick={close}>Quit game</Button>
      </div>
    </div>
  {:else}
    <p class="muted">No app is running. A device starts one when it connects.</p>
  {/if}
</Panel>

<style>
  .app {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3) var(--space-4);
    flex-wrap: wrap;
  }
  .text {
    display: grid;
    gap: 2px;
    min-width: 0;
    flex: 1 1 240px;
  }
  .name {
    display: flex;
    align-items: center;
    gap: var(--space-2);
    flex-wrap: wrap;
  }
  .actions {
    display: flex;
    gap: var(--space-2);
    flex-wrap: wrap;
  }
  strong {
    overflow-wrap: anywhere;
  }
  p {
    font-size: var(--text-sm);
  }
</style>
