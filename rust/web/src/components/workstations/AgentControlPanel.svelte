<script lang="ts">
  import Button from '../Button.svelte';
  import { formatActivityTime, type WorkstationAgentState } from '../../lib/workstations';

  let {
    agent = null,
    disabled = false,
    allowEmergency = false,
    busyAction = '',
    onpauseagent,
    ontakeoveragent,
    onapproveagent,
    ondenyagent,
    onresetagent,
  }: {
    agent?: WorkstationAgentState | null;
    disabled?: boolean;
    /** Keeps emergency Deny / Pause / Take over enabled even while page state is stale. */
    allowEmergency?: boolean;
    busyAction?: string;
    onpauseagent?: () => Promise<void> | void;
    ontakeoveragent?: () => Promise<void> | void;
    onapproveagent?: () => Promise<void> | void;
    ondenyagent?: () => Promise<void> | void;
    onresetagent?: () => Promise<void> | void;
  } = $props();

  const locked = $derived(disabled || busyAction !== '');
  const emergencyLocked = $derived(allowEmergency ? busyAction !== '' : locked);
  const takeoverLocked = $derived(allowEmergency ? busyAction === 'take_over_agent' : locked);
  const visibleAgent = $derived(
    agent && (agent.active || agent.paused || agent.awaiting_approval || agent.killed)
      ? agent
      : null,
  );
  const agentLastFive = $derived(visibleAgent ? visibleAgent.recent_actions.slice(-5) : []);
  const agentHeading = $derived(
    !visibleAgent
      ? ''
      : visibleAgent.killed
        ? 'AI Agent Stopped'
        : visibleAgent.awaiting_approval
          ? 'AI Agent Requesting Approval'
          : visibleAgent.paused
            ? 'AI Agent Paused'
            : 'AI Agent Active',
  );
</script>

{#if visibleAgent}
  <section
    class="agent-live-panel"
    class:paused={visibleAgent.paused || visibleAgent.awaiting_approval || visibleAgent.killed}
    aria-label={agentHeading}
  >
    <div class="agent-live-head">
      <div class="agent-live-copy">
        <h3>{agentHeading}</h3>
        <p>
          {#if visibleAgent.awaiting_approval}
            Approve to allow autonomous control, or deny to block it.
          {:else if visibleAgent.killed}
            Emergency takeover engaged. Held inputs were released.
          {:else if visibleAgent.takeover_hotkey_registered}
            Press <kbd class="agent-hotkey">{visibleAgent.hotkey || 'Ctrl+Alt+Esc'}</kbd> at any time to take over control.
          {:else if visibleAgent.paused}
            Agent input is paused. Use Take over to end control and release any held inputs.
          {:else}
            Use Pause agent or Take over at any time to take over control.
          {/if}
        </p>
      </div>
      <div class="agent-live-actions">
        {#if visibleAgent.awaiting_approval}
          {#if onapproveagent}
            <Button
              size="sm"
              variant="primary"
              disabled={locked}
              busy={busyAction === 'approve_agent'}
              onclick={() => void onapproveagent()}
            >
              Approve
            </Button>
          {/if}
          {#if ondenyagent}
            <Button
              size="sm"
              variant="danger"
              disabled={emergencyLocked}
              busy={busyAction === 'deny_agent'}
              onclick={() => void ondenyagent()}
            >
              Deny
            </Button>
          {/if}
        {:else if visibleAgent.killed}
          {#if onresetagent}
            <Button
              size="sm"
              variant="primary"
              disabled={locked}
              busy={busyAction === 'reset_agent'}
              onclick={() => void onresetagent()}
            >
              Reset
            </Button>
          {/if}
        {:else}
          {#if visibleAgent.active && !visibleAgent.paused && onpauseagent}
            <Button
              size="sm"
              variant="secondary"
              disabled={emergencyLocked}
              busy={busyAction === 'pause_agent'}
              onclick={() => void onpauseagent()}
            >
              Pause agent
            </Button>
          {/if}
          {#if ontakeoveragent}
            <Button
              size="sm"
              variant="primary"
              disabled={takeoverLocked}
              busy={busyAction === 'take_over_agent'}
              onclick={() => void ontakeoveragent()}
            >
              Take over
            </Button>
          {/if}
        {/if}
      </div>
    </div>

    {#if agentLastFive.length > 0}
      <details class="agent-actions-details">
        <summary>Recent agent actions ({agentLastFive.length})</summary>
        <ol class="agent-actions-list" aria-label="Last 5 AI agent actions">
          {#each agentLastFive as entry, index (`${entry.timestamp_ms}-${index}`)}
            {@const stamped = entry.timestamp_ms > 0 ? formatActivityTime(entry.timestamp_ms) : null}
            <li class="agent-action-row">
              <span class="agent-action-time num">{stamped?.label ?? '–'}</span>
              <strong class="agent-action-tool">{entry.tool}</strong>
              <span class="agent-action-summary">{entry.summary}</span>
              <span class="agent-action-outcome">{entry.outcome}</span>
            </li>
          {/each}
        </ol>
      </details>
    {/if}
  </section>
{/if}

<style>
  .agent-live-panel {
    display: grid;
    gap: var(--space-3);
    padding: var(--space-3) var(--space-4);
    border: 2px solid var(--agent-active-rim);
    border-radius: var(--radius);
    background: var(--agent-active-fill);
    color: var(--agent-active-ink);
    box-shadow: none;
    min-width: 0;
  }
  .agent-live-panel.paused {
    border-color: var(--agent-paused-rim);
    background: var(--agent-paused-fill);
    color: var(--agent-paused-ink);
  }
  .agent-live-head {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2) var(--space-3);
  }
  .agent-live-copy {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
  .agent-live-copy h3 {
    font-size: var(--text-md);
    font-weight: var(--weight-bold);
    color: inherit;
  }
  .agent-live-copy p {
    font-size: var(--text-xs);
    color: inherit;
  }
  .agent-hotkey {
    font-family: var(--mono);
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    padding: 1px var(--space-1-5);
    border: 1px solid var(--agent-active-rim);
    border-radius: var(--radius-xs);
  }
  .agent-live-panel.paused .agent-hotkey {
    border-color: var(--agent-paused-rim);
  }
  .agent-live-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
  }
  .agent-actions-details {
    border-top: 1px solid var(--agent-active-rim);
    padding-top: var(--space-2);
  }
  .agent-live-panel.paused .agent-actions-details {
    border-top-color: var(--agent-paused-rim);
  }
  .agent-actions-details summary {
    cursor: pointer;
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    color: inherit;
  }
  .agent-actions-list {
    list-style: none;
    margin: var(--space-2) 0 0;
    padding: 0;
    display: grid;
    gap: var(--space-1-5);
    font-size: var(--text-xs);
  }
  .agent-action-row {
    display: grid;
    grid-template-columns: auto auto minmax(0, 1fr) auto;
    gap: var(--space-2);
    align-items: baseline;
  }
  .agent-action-time {
    font-family: var(--mono);
  }
  .agent-action-tool {
    font-weight: var(--weight-semibold);
  }
  .agent-action-summary {
    overflow-wrap: anywhere;
  }
  .agent-action-outcome {
    font-weight: var(--weight-medium);
  }
</style>
