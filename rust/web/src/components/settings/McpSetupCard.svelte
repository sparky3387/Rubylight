<script lang="ts">
  /**
   * Setup card rendered inside the MCP Computer Use settings section when enabled.
   * Offers a 1-click JSON config snippet (strictly no --dev flags or secrets),
   * live bridge status, and quick Pause / Take over / Reset controls.
   */
  import { onDestroy, onMount } from 'svelte';
  import Badge from '../Badge.svelte';
  import Button from '../Button.svelte';
  import CopyButton from '../CopyButton.svelte';
  import StatusPill from '../StatusPill.svelte';
  import { api } from '../../lib/api';
  import { poll } from '../../lib/format';
  import { errorMessage } from '../../lib/errors';
  import { failed, notify } from '../../lib/feedback.svelte';
  import type { WorkstationAgentState } from '../../lib/workstations';
  import { MCP_DOCTOR_COMMAND, mcpConfigSnippet } from './mcp-config';

  type BridgeAction = 'pause_agent' | 'takeover_agent' | 'reset_agent';

  let {
    unsaved = false,
    initialAgent = undefined,
  }: {
    /** True while `mcp_computer_use_enabled` has unsaved changes in Settings. */
    unsaved?: boolean;
    /** Optional initial agent state (primarily for SSR / unit tests). */
    initialAgent?: WorkstationAgentState | null;
  } = $props();

  const snippet = mcpConfigSnippet(true);
  const doctorCommand = MCP_DOCTOR_COMMAND;

  let loaded = $state(false);
  let loadedAgent = $state<WorkstationAgentState | null>(null);
  let loadError = $state('');
  let refreshing = $state(false);
  let busy = $state<BridgeAction | null>(null);

  const agent = $derived(loaded ? loadedAgent : (initialAgent ?? null));
  const checking = $derived(!loaded && initialAgent === undefined);

  const bridgePill = $derived.by<{ status: 'ready' | 'streaming' | 'warning' | 'error' | 'idle'; label: string }>(() => {
    if (checking) return { status: 'idle', label: 'Checking bridge…' };
    if (loadError) return { status: 'warning', label: 'Bridge status unavailable' };
    if (!agent) {
      return unsaved
        ? { status: 'idle', label: 'Save to start bridge' }
        : { status: 'idle', label: 'Bridge standby' };
    }
    if (agent.killed) return { status: 'error', label: 'Stopped (takeover)' };
    if (agent.awaiting_approval) return { status: 'warning', label: 'Awaiting approval' };
    if (agent.paused) return { status: 'warning', label: 'Agent paused' };
    if (agent.active) return { status: 'streaming', label: 'Agent active' };
    return { status: 'ready', label: 'Bridge ready' };
  });

  const canPause = $derived(Boolean(agent && agent.active && !agent.paused && !agent.killed));
  const canTakeOver = $derived(
    Boolean(agent && !agent.killed && (agent.active || agent.paused || agent.awaiting_approval)),
  );
  const canReset = $derived(Boolean(agent?.killed));

  const hotkeyStatus = $derived.by<{ tone: 'ok' | 'warn' | 'neutral'; label: string } | null>(() => {
    if (!agent) return null;
    if (agent.takeover_hotkey_registered === true) {
      return { tone: 'ok', label: 'Registered' };
    }
    if (agent.takeover_hotkey_registered === false) {
      return { tone: 'warn', label: 'Not registered' };
    }
    return { tone: 'neutral', label: 'Status unavailable' };
  });

  let alive = true;
  let reqSeq = 0;
  let activeRefreshes = 0;
  let takeoverBusy = $state(false);

  async function refreshStatus() {
    const seq = ++reqSeq;
    activeRefreshes += 1;
    refreshing = true;
    try {
      const reply = await api.workstations.status();
      if (!alive || seq !== reqSeq) return;
      loadedAgent = reply.agent ?? reply.session?.agent ?? null;
      loadError = '';
    } catch (error) {
      if (!alive || seq !== reqSeq) return;
      loadError = errorMessage(error);
    } finally {
      activeRefreshes = Math.max(0, activeRefreshes - 1);
      if (alive) {
        if (seq === reqSeq) loaded = true;
        refreshing = activeRefreshes > 0;
      }
    }
  }

  async function runAction(action: BridgeAction, successText: string, failTitle: string) {
    const isTakeover = action === 'takeover_agent';
    if (isTakeover) {
      if (takeoverBusy) return;
      takeoverBusy = true;
    } else if (busy !== null || takeoverBusy) {
      return;
    }
    const seq = ++reqSeq;
    busy = action;
    try {
      const reply = await api.workstations.agentAction(action);
      if (!alive || seq !== reqSeq) return;
      loaded = true;
      loadedAgent = reply.agent;
      loadError = '';
      notify(successText, 'ok');
    } catch (error) {
      if (alive && seq === reqSeq) failed(failTitle, error);
    } finally {
      if (isTakeover) takeoverBusy = false;
      if (alive && seq === reqSeq) busy = null;
    }
  }

  onMount(() => {
    if (initialAgent !== undefined) {
      loaded = true;
      loadedAgent = initialAgent;
    }
    let stop: (() => void) | undefined;
    const onVisibility = () => {
      stop?.();
      if (!document.hidden) {
        stop = poll(() => {
          if (alive && !document.hidden && !refreshing && busy === null) return refreshStatus();
        }, 3000);
      }
    };
    onVisibility();
    document.addEventListener('visibilitychange', onVisibility);
    return () => {
      stop?.();
      document.removeEventListener('visibilitychange', onVisibility);
    };
  });

  onDestroy(() => {
    alive = false;
  });
</script>

<section class="mcp-setup" aria-label="MCP Computer Use client setup" data-mcp-setup>
  <div class="head">
    <div class="copy">
      <h4>Connect an MCP client</h4>
      <p class="sub">
        Add this entry to Claude Desktop, Cursor, or Codex MCP configuration. Both Rubylight Host (direct Windows screen capture, input, and isolated spectator display) and Nightjar Desktop (cross-platform client-side capture and input) support computer use alongside session, guard, and spectator control without developer flags or secrets.
      </p>
    </div>
    <StatusPill status={bridgePill.status} label={bridgePill.label} />
  </div>

  {#if unsaved}
    <p class="hint unsaved" role="status">
      Save your changes (and restart Rubylight if prompted) so the local MCP bridge starts listening.
    </p>
  {:else if loadError}
    <p class="hint warn" role="status">Could not check live bridge status: {loadError}</p>
  {/if}

  <div class="snippet-box">
    <div class="snippet-bar">
      <span class="snippet-label">MCP JSON config</span>
      <CopyButton value={snippet} label="Copy MCP JSON config" what="MCP JSON configuration" showLabel />
    </div>
    <pre class="snippet"><code>{snippet}</code></pre>
  </div>

  <div class="snippet-box">
    <div class="snippet-bar">
      <span class="snippet-label">Verify bridge &amp; setup</span>
      <CopyButton value={doctorCommand} label="Copy doctor command" what="MCP doctor command" showLabel />
    </div>
    <pre class="snippet"><code>{doctorCommand}</code></pre>
  </div>

  <div class="bridge-footer">
    <div class="bridge-meta">
      {#if agent}
        <span class="meta-item">
          Takeover hotkey: <kbd class="hotkey">{agent.hotkey || 'Ctrl+Alt+Esc'}</kbd>
          {#if hotkeyStatus}
            <Badge tone={hotkeyStatus.tone}>{hotkeyStatus.label}</Badge>
          {/if}
        </span>
      {:else if !checking && !loadError}
        <span class="meta-item">
          {unsaved
            ? 'Save your settings to verify bridge and takeover hotkey registration.'
            : 'Takeover hotkey status is unavailable until the local bridge reports live status.'}
        </span>
      {/if}
    </div>
    <div class="bridge-actions" role="group" aria-label="MCP bridge controls">
      <Button
        size="sm"
        variant="secondary"
        disabled={busy !== null || !canPause}
        busy={busy === 'pause_agent'}
        onclick={() => void runAction('pause_agent', 'AI agent paused.', 'Pausing AI agent failed')}
      >
        Pause
      </Button>
      <Button
        size="sm"
        variant={canTakeOver ? 'danger' : 'secondary'}
        disabled={takeoverBusy || !canTakeOver}
        busy={takeoverBusy}
        onclick={() =>
          void runAction('takeover_agent', 'Took over control from AI agent.', 'Taking over from AI agent failed')}
      >
        Take over
      </Button>
      <Button
        size="sm"
        variant={canReset ? 'primary' : 'secondary'}
        disabled={busy !== null || !canReset}
        busy={busy === 'reset_agent'}
        onclick={() => void runAction('reset_agent', 'AI agent stop cleared.', 'Resetting AI agent failed')}
      >
        Reset
      </Button>
      <Button size="sm" variant="ghost" icon="refresh" busy={refreshing} disabled={busy !== null} onclick={refreshStatus}>
        Refresh
      </Button>
      <Button size="sm" variant="ghost" href="/workstations" icon="external">
        Workstations
      </Button>
    </div>
  </div>
</section>

<style>
  .mcp-setup {
    display: grid;
    gap: var(--space-3);
    margin: 0 var(--space-5) var(--space-4);
    padding: var(--space-4);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
    color: var(--ink);
    min-width: 0;
    scroll-margin-top: var(--sticky-offset, var(--space-4));
  }
  .head {
    display: flex;
    flex-wrap: wrap;
    align-items: flex-start;
    justify-content: space-between;
    gap: var(--space-2) var(--space-3);
  }
  .copy {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
    flex: 1 1 240px;
  }
  h4 {
    margin: 0;
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    color: var(--ink);
  }
  .sub {
    margin: 0;
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
    color: var(--ink-2);
  }
  .hint {
    margin: 0;
    padding: var(--space-2) var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius-sm);
    background: var(--panel);
    font-size: var(--text-xs);
    color: var(--ink-2);
  }
  .hint.unsaved {
    border-color: var(--accent-line);
    background: var(--accent-soft);
    color: var(--accent-text);
  }
  .hint.warn {
    border-color: var(--warn-line);
    background: var(--warn-soft);
    color: var(--warn);
  }
  .snippet-box {
    border: 1px solid var(--line);
    border-radius: var(--radius-sm);
    background: var(--field);
    overflow: hidden;
    min-width: 0;
  }
  .snippet-bar {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
    padding: var(--space-1) var(--space-2) var(--space-1) var(--space-3);
    border-bottom: 1px solid var(--line);
    background: var(--panel);
  }
  .snippet-label {
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    color: var(--muted);
    letter-spacing: var(--tracking-label);
    text-transform: uppercase;
  }
  .snippet {
    margin: 0;
    padding: var(--space-3);
    overflow-x: auto;
    font-family: var(--mono);
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
    color: var(--ink);
  }
  .bridge-footer {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2) var(--space-3);
  }
  .bridge-meta {
    font-size: var(--text-xs);
    color: var(--muted);
  }
  .meta-item {
    display: inline-flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5);
  }
  .hotkey {
    font-family: var(--mono);
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    padding: 1px var(--space-1-5);
    border: 1px solid var(--line-strong);
    border-radius: var(--radius-xs);
    background: var(--panel);
    color: var(--ink);
  }
  .bridge-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }
  @container (max-width: 620px) {
    .mcp-setup {
      margin-inline: var(--space-4);
      padding: var(--space-3);
    }
  }
</style>
