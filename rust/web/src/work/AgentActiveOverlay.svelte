<script lang="ts" module>
  export interface WorkAgentAction {
    timestamp_ms: number;
    tool: string;
    summary: string;
    outcome: string;
  }

  export interface WorkAgentState {
    active: boolean;
    paused: boolean;
    awaiting_approval?: boolean;
    pending_request_id?: string | null;
    killed?: boolean;
    cooldown_remaining_ms?: number;
    hotkey: string;
    recent_actions: WorkAgentAction[];
  }
</script>

<script lang="ts">
  import { untrack } from 'svelte';

  /**
   * Persistent zero-blur AI Agent Active perimeter border and top-center control badge.
   * Mounted inside `.stream-stage` independently of toolbar auto-hide so human supervisors
   * always see active autonomous control and can pause or take over in one click.
   */
  let {
    agent = null,
    busy = false,
    takeoverBusy = undefined,
    onpause,
    ontakeover,
    onapprove,
    ondeny,
    onreset,
  }: {
    agent?: WorkAgentState | null;
    busy?: boolean;
    /** Independent busy state for emergency Take over so non-takeover actions never lock it out. */
    takeoverBusy?: boolean;
    onpause?: () => void;
    ontakeover?: () => void;
    onapprove?: (requestId: string) => void;
    ondeny?: () => void;
    onreset?: () => void;
  } = $props();

  const takeoverDisabled = $derived(takeoverBusy ?? busy);

  let feedOpen = $state(false);

  const visible = $derived(
    Boolean(agent && (agent.active || agent.paused || agent.awaiting_approval || agent.killed)),
  );
  const isPaused = $derived(
    Boolean(agent?.paused || agent?.awaiting_approval || agent?.killed),
  );
  const pendingRequestId = $derived(
    agent?.awaiting_approval && typeof agent.pending_request_id === 'string'
      ? agent.pending_request_id.trim()
      : '',
  );
  const hotkey = $derived(agent?.hotkey?.trim() || 'Ctrl+Alt+Esc');
  const lastFiveActions = $derived(agent?.recent_actions ? agent.recent_actions.slice(-5) : []);
  const badgeText = $derived(
    agent?.killed
      ? 'AI AGENT STOPPED — Held inputs released'
      : agent?.awaiting_approval
        ? 'AI AGENT REQUESTING APPROVAL'
        : agent?.paused
          ? `AI AGENT PAUSED — Press ${hotkey} to take over`
          : `AI AGENT ACTIVE — Press ${hotkey} to take over`,
  );

  function formatTime(ms: number): string {
    if (!Number.isFinite(ms) || ms <= 0) return '–';
    const d = new Date(ms);
    if (Number.isNaN(d.getTime())) return '–';
    return d.toLocaleTimeString([], { hour: '2-digit', minute: '2-digit', second: '2-digit' });
  }
</script>

{#if visible && agent}
  <div class="agent-perimeter" class:paused={isPaused} aria-hidden="true"></div>

  <div class="agent-hud" class:paused={isPaused} role="status" aria-live="polite">
    <div class="agent-badge">
      <span class="agent-label">{badgeText}</span>
      <div class="agent-controls">
        {#if agent.awaiting_approval}
          {#if onapprove && pendingRequestId}
            {#key pendingRequestId}
              {@const boundId = untrack(() => pendingRequestId)}
              <button
                type="button"
                class="agent-btn takeover"
                data-request-id={boundId}
                disabled={busy}
                onclick={() => onapprove?.(boundId)}
              >
                Approve
              </button>
            {/key}
          {/if}
          {#if ondeny}
            <button type="button" class="agent-btn" disabled={busy} onclick={ondeny}>
              Deny
            </button>
          {/if}
        {:else if agent.killed}
          {#if onreset}
            <button type="button" class="agent-btn takeover" disabled={busy} onclick={onreset}>
              Reset
            </button>
          {/if}
        {:else}
          {#if agent.active && !agent.paused && onpause}
            <button type="button" class="agent-btn" disabled={busy} onclick={onpause}>
              Pause
            </button>
          {/if}
          {#if ontakeover}
            <button type="button" class="agent-btn takeover" disabled={takeoverDisabled} onclick={ontakeover}>
              Take over
            </button>
          {/if}
        {/if}
        {#if lastFiveActions.length > 0}
          <button
            type="button"
            class="agent-btn feed-toggle"
            aria-expanded={feedOpen}
            aria-controls="work-agent-mini-feed"
            onclick={() => (feedOpen = !feedOpen)}
          >
            {feedOpen ? 'Hide actions' : `Last ${lastFiveActions.length}`}
          </button>
        {/if}
      </div>
    </div>

    {#if feedOpen && lastFiveActions.length > 0}
      <ol id="work-agent-mini-feed" class="agent-feed" aria-label="Recent AI agent actions">
        {#each lastFiveActions as entry, index (`${entry.timestamp_ms}-${index}`)}
          <li class="agent-feed-row">
            <span class="feed-time num">{formatTime(entry.timestamp_ms)}</span>
            <strong class="feed-tool">{entry.tool}</strong>
            <span class="feed-summary">{entry.summary}</span>
            <span class="feed-outcome">{entry.outcome}</span>
          </li>
        {/each}
      </ol>
    {/if}
  </div>
{/if}

<style>
  /* Fixed 2px inset perimeter border: opaque, zero blur, never captures pointer events. */
  .agent-perimeter {
    position: fixed;
    inset: 0;
    z-index: var(--z-sticky);
    pointer-events: none;
    border: 2px solid var(--agent-active-border);
    box-shadow: none;
  }
  .agent-perimeter.paused {
    border-color: var(--agent-paused-border);
  }

  /* Pinned top-center badge: opaque, zero blur, always interactive independent of toolbar auto-hide. */
  .agent-hud {
    position: fixed;
    top: var(--space-2);
    left: 50%;
    transform: translateX(-50%);
    z-index: var(--z-overlay);
    display: grid;
    justify-items: center;
    gap: var(--space-1-5);
    max-width: calc(100vw - var(--space-4));
    pointer-events: none;
  }
  .agent-badge {
    pointer-events: auto;
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: center;
    gap: var(--space-2) var(--space-3);
    padding: var(--space-1-5) var(--space-3);
    border: 2px solid var(--agent-active-rim);
    border-radius: var(--radius-pill);
    background: var(--agent-active-fill);
    color: var(--agent-active-ink);
    box-shadow: none;
  }
  .agent-hud.paused .agent-badge {
    border-color: var(--agent-paused-rim);
    background: var(--agent-paused-fill);
    color: var(--agent-paused-ink);
  }
  .agent-label {
    font-size: var(--text-xs);
    font-weight: var(--weight-bold);
    letter-spacing: var(--tracking-tight);
  }
  .agent-controls {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5);
  }
  .agent-btn {
    min-height: var(--control-height);
    padding: var(--space-1) var(--space-3);
    border: 1px solid var(--agent-active-rim);
    border-radius: var(--radius-pill);
    background: var(--agent-active-fill);
    color: var(--agent-active-ink);
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    cursor: pointer;
    box-shadow: none;
  }
  .agent-hud.paused .agent-btn {
    border-color: var(--agent-paused-rim);
    background: var(--agent-paused-fill);
    color: var(--agent-paused-ink);
  }
  .agent-btn.takeover {
    background: var(--agent-active-rim);
    color: var(--agent-active-fill);
    border-color: var(--agent-active-rim);
  }
  .agent-hud.paused .agent-btn.takeover {
    background: var(--agent-paused-rim);
    color: var(--agent-paused-fill);
    border-color: var(--agent-paused-rim);
  }
  .agent-btn:focus-visible {
    outline: var(--focus-width) solid var(--agent-active-ink);
    outline-offset: var(--focus-offset);
  }
  .agent-hud.paused .agent-btn:focus-visible {
    outline-color: var(--agent-paused-ink);
  }
  .agent-feed {
    pointer-events: auto;
    list-style: none;
    margin: 0;
    padding: var(--space-2) var(--space-3);
    display: grid;
    gap: var(--space-1);
    width: min(36rem, calc(100vw - var(--space-4)));
    border: 1px solid var(--agent-active-rim);
    border-radius: var(--radius);
    background: var(--agent-active-fill);
    color: var(--agent-active-ink);
    font-size: var(--text-xs);
    box-shadow: none;
  }
  .agent-hud.paused .agent-feed {
    border-color: var(--agent-paused-rim);
    background: var(--agent-paused-fill);
    color: var(--agent-paused-ink);
  }
  .agent-feed-row {
    display: grid;
    grid-template-columns: auto auto minmax(0, 1fr) auto;
    gap: var(--space-2);
    align-items: baseline;
  }
  .feed-time {
    font-family: var(--mono);
  }
  .feed-tool {
    font-weight: var(--weight-semibold);
  }
  .feed-summary {
    overflow-wrap: anywhere;
  }
  .feed-outcome {
    font-weight: var(--weight-medium);
  }
</style>
