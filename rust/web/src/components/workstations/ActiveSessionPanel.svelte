<script lang="ts">
  import { untrack } from 'svelte';
  import Badge from '../Badge.svelte';
  import Banner from '../Banner.svelte';
  import Button from '../Button.svelte';
  import Dialog from '../Dialog.svelte';
  import StatusPill from '../StatusPill.svelte';
  import AgentControlPanel from './AgentControlPanel.svelte';
  import {
    activityPathMeta,
    formatActivityTime,
    presentationLabel,
    sessionPhaseLabel,
    sessionPhasePill,
    type WorkstationAgentState,
    type WorkstationSession,
    type WorkstationSessionMember,
    type WorkstationTelemetryMetric,
  } from '../../lib/workstations';

  let {
    session,
    disabled = false,
    busyAction = '',
    ondisconnectcontroller,
    onremoveviewer,
    onrevokeviewer,
    onemergencydisconnect,
    onrestart,
    onend,
    onpauseagent,
    ontakeoveragent,
    onapproveagent,
    ondenyagent,
    onresetagent,
    agentOverride = null,
  }: {
    session: WorkstationSession;
    disabled?: boolean;
    busyAction?: string;
    ondisconnectcontroller: () => Promise<void> | void;
    onremoveviewer: (viewer: WorkstationSessionMember) => Promise<void> | void;
    onrevokeviewer: (viewer: WorkstationSessionMember) => Promise<void> | void;
    onemergencydisconnect: () => Promise<void> | void;
    onrestart: () => Promise<void> | void;
    onend: () => Promise<void> | void;
    onpauseagent?: () => Promise<void> | void;
    ontakeoveragent?: () => Promise<void> | void;
    onapproveagent?: (requestId: string) => Promise<void> | void;
    ondenyagent?: () => Promise<void> | void;
    onresetagent?: () => Promise<void> | void;
    agentOverride?: WorkstationAgentState | null;
  } = $props();

  type ConfirmKind = 'emergency' | 'restart' | 'end' | null;
  let confirmKind = $state<ConfirmKind>(null);
  let pendingRevokeViewer = $state<WorkstationSessionMember | null>(null);

  const busy = $derived(busyAction !== '');
  const locked = $derived(disabled || busy);
  const started = $derived(session.started_at_ms ? formatActivityTime(session.started_at_ms) : null);
  const presentation = $derived(presentationLabel(session.presentation, session.presentation_label));
  const agent = $derived(agentOverride ?? session.agent ?? null);
  const approveRequestId = $derived(
    agent?.awaiting_approval && typeof agent.pending_request_id === 'string'
      ? agent.pending_request_id.trim()
      : '',
  );

  const telemetryRows = $derived.by(() => {
    const t = session.telemetry;
    if (!t) return [];
    const items: { id: string; label: string; metric: WorkstationTelemetryMetric }[] = [];
    if (t.cpu) items.push({ id: 'cpu', label: 'CPU', metric: t.cpu });
    if (t.gpu) items.push({ id: 'gpu', label: 'GPU', metric: t.gpu });
    if (t.vram) items.push({ id: 'vram', label: 'VRAM', metric: t.vram });
    if (t.ram) items.push({ id: 'ram', label: 'RAM', metric: t.ram });
    if (t.bandwidth) items.push({ id: 'bandwidth', label: 'Bandwidth', metric: t.bandwidth });
    return items;
  });

  function formatMetricValue(metric: WorkstationTelemetryMetric): string {
    if (metric.value === null) return 'Unavailable';
    const digits = metric.unit === 'Mbps' || metric.unit === 'GiB' ? 1 : 0;
    const base = `${metric.value.toFixed(digits)} ${metric.unit}`;
    if (metric.limit !== null && metric.limit !== undefined) {
      return `${base} / ${metric.limit.toFixed(digits)} ${metric.unit}`;
    }
    return base;
  }

  async function runConfirmed() {
    const kind = confirmKind;
    confirmKind = null;
    if (kind === 'emergency') await onemergencydisconnect();
    else if (kind === 'restart') await onrestart();
    else if (kind === 'end') await onend();
  }

  async function runRevokeViewer() {
    const viewer = pendingRevokeViewer;
    pendingRevokeViewer = null;
    if (viewer) await onrevokeviewer(viewer);
  }
</script>

<section class="session-panel" aria-labelledby="active-session-title">
  <header class="session-head">
    <div class="title-row">
      <h2 id="active-session-title">Active workstation session</h2>
      <StatusPill status={sessionPhasePill(session.phase)} label={sessionPhaseLabel(session.phase)} />
      <Badge tone="neutral">Generation {session.generation}</Badge>
    </div>
    <div class="meta-row">
      <span>Presentation: <strong>{presentation}</strong></span>
      {#if started?.iso}
        <span>Started <time datetime={started.iso}>{started.label}</time></span>
      {/if}
    </div>
  </header>

  {#if session.phase === 'blocked' && session.block_reason}
    <Banner tone="danger" title="Workstation delivery blocked">
      {session.block_reason}
    </Banner>
  {/if}

  {#key approveRequestId}
    {@const boundRequestId = untrack(() => approveRequestId)}
    <AgentControlPanel
      {agent}
      disabled={locked}
      allowEmergency={true}
      {busyAction}
      {onpauseagent}
      {ontakeoveragent}
      onapproveagent={boundRequestId && onapproveagent ? () => onapproveagent(boundRequestId) : undefined}
      {ondenyagent}
      {onresetagent}
    />
  {/key}

  <div class="members-grid">
    <div class="member-box">
      <div class="box-head">
        <h3>Controller</h3>
        <Badge tone={session.controller ? 'accent' : 'neutral'}>
          {session.controller ? 'Connected' : 'Detached'}
        </Badge>
      </div>
      {#if session.controller}
        {@const path = activityPathMeta(session.controller.path)}
        <div class="member-row">
          <div class="member-info">
            <bdi class="member-name">{session.controller.name}</bdi>
            <div class="member-tags">
              {#if path}<Badge tone={path.tone}>{path.label}</Badge>{/if}
              {#if session.controller.connected_at_ms}
                {@const attached = formatActivityTime(session.controller.connected_at_ms)}
                <span class="member-time">Attached {attached.label}</span>
              {/if}
            </div>
          </div>
          <Button
            size="sm"
            variant="secondary"
            disabled={locked}
            busy={busyAction === 'disconnect_controller'}
            onclick={() => void ondisconnectcontroller()}
          >
            Disconnect controller
          </Button>
        </div>
        <p class="member-hint">Disconnecting leaves workstation apps running in the background.</p>
      {:else}
        <p class="empty">
          No remote controller is attached. Workstation applications remain running until a controller resumes or you end the workstation.
        </p>
      {/if}
    </div>

    <div class="member-box">
      <div class="box-head">
        <h3>Viewers</h3>
        <Badge tone={session.viewers.length ? 'accent' : 'neutral'}>
          {session.viewers.length} {session.viewers.length === 1 ? 'viewer' : 'viewers'}
        </Badge>
      </div>
      {#if session.viewers.length === 0}
        <p class="empty">No view-only devices are watching this workstation.</p>
      {:else}
        <ul class="viewer-list">
          {#each session.viewers as viewer (viewer.id)}
            {@const path = activityPathMeta(viewer.path)}
            <li class="viewer-row">
              <div class="member-info">
                <bdi class="member-name">{viewer.name}</bdi>
                <div class="member-tags">
                  {#if path}<Badge tone={path.tone}>{path.label}</Badge>{/if}
                  {#if viewer.presentation_label || viewer.presentation}
                    <span class="member-time">
                      {presentationLabel(viewer.presentation ?? session.presentation, viewer.presentation_label)}
                    </span>
                  {/if}
                </div>
              </div>
              <div class="viewer-actions">
                <Button
                  size="sm"
                  variant="secondary"
                  disabled={locked}
                  busy={busyAction === `remove_viewer:${viewer.id}`}
                  onclick={() => void onremoveviewer(viewer)}
                >
                  Remove
                </Button>
                <Button
                  size="sm"
                  variant="danger"
                  disabled={locked}
                  busy={busyAction === `revoke_viewer:${viewer.id}`}
                  onclick={() => (pendingRevokeViewer = viewer)}
                >
                  Revoke
                </Button>
              </div>
            </li>
          {/each}
        </ul>
      {/if}
    </div>
  </div>

  {#if telemetryRows.length > 0}
    <details class="telemetry">
      <summary>
        <span class="summary-label">Workstation telemetry</span>
        <span class="summary-meta">
          {#if session.telemetry?.throttled}
            Throttled · {session.telemetry.throttle_reason || 'Contention detected'}
          {:else}
            CPU, GPU, VRAM, RAM and bandwidth
          {/if}
        </span>
      </summary>
      <div class="telemetry-body">
        {#if session.telemetry?.throttled}
          <p class="throttle-note">
            Adaptive scaling active: {session.telemetry.throttle_reason || 'Scaling back workstation capture to protect local responsiveness.'}
          </p>
        {/if}
        <dl class="metric-grid">
          {#each telemetryRows as row (row.id)}
            <div class="metric-card">
              <dt>{row.label}</dt>
              <dd class="metric-value num">{formatMetricValue(row.metric)}</dd>
              <dd class="metric-scope">Scope: {row.metric.scope}</dd>
              {#if row.metric.detail}
                <dd class="metric-detail">{row.metric.detail}</dd>
              {/if}
            </div>
          {/each}
        </dl>
      </div>
    </details>
  {/if}

  <footer class="session-actions">
    <Button
      size="sm"
      variant="secondary"
      disabled={locked}
      busy={busyAction === 'emergency_disconnect'}
      onclick={() => (confirmKind = 'emergency')}
    >
      Emergency disconnect
    </Button>
    <Button
      size="sm"
      variant="secondary"
      disabled={locked}
      busy={busyAction === 'restart_session'}
      onclick={() => (confirmKind = 'restart')}
    >
      Restart workstation
    </Button>
    <Button
      size="sm"
      variant="danger"
      disabled={locked}
      busy={busyAction === 'end_session'}
      onclick={() => (confirmKind = 'end')}
    >
      End workstation
    </Button>
  </footer>
</section>

<Dialog
  open={confirmKind === 'emergency'}
  title="Emergency disconnect everyone from Work?"
  description="Cuts off all remote controllers, viewers, input and forwarded peripherals immediately. Running workstation apps stay open and saved permissions remain on disk, but new attachments will require local approval until Rubylight restarts."
  dismissible={!busy}
  onclose={() => { if (!busy) confirmKind = null; }}
>
  {#snippet actions()}
    <Button variant="secondary" disabled={busy} onclick={() => (confirmKind = null)}>Cancel</Button>
    <Button variant="danger" busy={busyAction === 'emergency_disconnect'} onclick={() => void runConfirmed()}>
      Emergency disconnect
    </Button>
  {/snippet}
</Dialog>

<Dialog
  open={confirmKind === 'restart'}
  title="Restart workstation session?"
  description="Restarts only the workstation session and its worker. This never reboots this PC or interrupts local games on the physical desktop."
  dismissible={!busy}
  onclose={() => { if (!busy) confirmKind = null; }}
>
  <div class="dialog-body">
    {#if session.affected_apps.length > 0}
      <p class="dialog-note">The following applications inside the workstation will stop:</p>
      <ul class="affected-list">
        {#each session.affected_apps as app, index (`${index}-${app}`)}
          <li>{app}</li>
        {/each}
      </ul>
    {:else}
      <p class="dialog-note">Any applications currently open inside the workstation will stop. Save open documents before restarting.</p>
    {/if}
  </div>
  {#snippet actions()}
    <Button variant="secondary" disabled={busy} onclick={() => (confirmKind = null)}>Cancel</Button>
    <Button variant="primary" busy={busyAction === 'restart_session'} onclick={() => void runConfirmed()}>
      Restart workstation
    </Button>
  {/snippet}
</Dialog>

<Dialog
  open={confirmKind === 'end'}
  title="End workstation session?"
  description="Signs out the workstation session and closes every application running inside it. Any unsaved documents in the workstation will be lost."
  dismissible={!busy}
  onclose={() => { if (!busy) confirmKind = null; }}
>
  <div class="dialog-body">
    {#if session.affected_apps.length > 0}
      <p class="dialog-note">Applications that will be closed:</p>
      <ul class="affected-list">
        {#each session.affected_apps as app, index (`${index}-${app}`)}
          <li>{app}</li>
        {/each}
      </ul>
    {/if}
    <p class="dialog-note">If you want work to keep running in the background, choose Disconnect controller instead.</p>
  </div>
  {#snippet actions()}
    <Button variant="secondary" disabled={busy} onclick={() => (confirmKind = null)}>Cancel</Button>
    <Button variant="danger" busy={busyAction === 'end_session'} onclick={() => void runConfirmed()}>
      End workstation
    </Button>
  {/snippet}
</Dialog>

<Dialog
  open={pendingRevokeViewer !== null}
  title={pendingRevokeViewer ? `Revoke viewer access for ${pendingRevokeViewer.name}?` : ''}
  description="Immediately disconnects this viewer and removes its saved Work viewing permission."
  dismissible={!busy}
  onclose={() => { if (!busy) pendingRevokeViewer = null; }}
>
  {#snippet actions()}
    <Button variant="secondary" disabled={busy} onclick={() => (pendingRevokeViewer = null)}>Cancel</Button>
    <Button variant="danger" busy={pendingRevokeViewer !== null && busyAction === `revoke_viewer:${pendingRevokeViewer.id}`} onclick={() => void runRevokeViewer()}>
      Revoke viewer
    </Button>
  {/snippet}
</Dialog>

<style>
  .session-panel {
    display: grid;
    gap: var(--space-4);
    padding: var(--space-5);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    background: var(--panel);
    box-shadow: var(--edge), var(--shadow);
    min-width: 0;
  }
  .session-head {
    display: grid;
    gap: var(--space-2);
  }
  .title-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }
  .title-row h2 {
    font-size: var(--text-lg);
  }
  .meta-row {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2) var(--space-4);
    font-size: var(--text-sm);
    color: var(--ink-2);
  }
  .meta-row strong {
    color: var(--ink);
    font-weight: var(--weight-semibold);
  }
  .members-grid {
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(280px, 100%), 1fr));
    gap: var(--space-3);
    min-width: 0;
  }
  .member-box {
    display: grid;
    gap: var(--space-3);
    align-content: start;
    padding: var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
    min-width: 0;
  }
  .box-head {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2);
  }
  .box-head h3 {
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
  }
  .member-row,
  .viewer-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-2) var(--space-3);
  }
  .viewer-list {
    list-style: none;
    margin: 0;
    padding: 0;
    display: grid;
    gap: var(--space-2);
  }
  .viewer-row {
    padding-top: var(--space-2);
    border-top: 1px solid var(--line);
  }
  .viewer-row:first-child {
    padding-top: 0;
    border-top: 0;
  }
  .member-info {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
  .member-name {
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    color: var(--ink);
    overflow-wrap: anywhere;
  }
  .member-tags {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-1-5);
  }
  .member-time,
  .member-hint,
  .empty {
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
    color: var(--muted);
  }
  .viewer-actions {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-2);
  }
  .telemetry {
    border-top: 1px solid var(--line);
  }
  .telemetry summary {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-1) var(--space-3);
    padding-block: var(--space-3);
  }
  .summary-label {
    font-size: var(--text-sm);
    font-weight: var(--weight-semibold);
    color: var(--ink);
  }
  .summary-meta {
    font-size: var(--text-xs);
    color: var(--muted);
  }
  .telemetry-body {
    display: grid;
    gap: var(--space-3);
    padding-bottom: var(--space-2);
  }
  .throttle-note {
    padding: var(--space-2) var(--space-3);
    border: 1px solid var(--warn-line);
    border-radius: var(--radius-sm);
    background: var(--warn-soft);
    font-size: var(--text-xs);
    color: var(--ink);
  }
  .metric-grid {
    margin: 0;
    display: grid;
    grid-template-columns: repeat(auto-fit, minmax(min(170px, 100%), 1fr));
    gap: var(--space-2);
  }
  .metric-card {
    display: grid;
    gap: var(--space-1);
    padding: var(--space-3);
    border: 1px solid var(--line);
    border-radius: var(--radius-sm);
    background: var(--sunken);
    min-width: 0;
  }
  .metric-card dt {
    font-size: var(--text-xs);
    font-weight: var(--weight-semibold);
    color: var(--muted);
    text-transform: uppercase;
    letter-spacing: var(--tracking-label);
  }
  .metric-card dd {
    margin: 0;
  }
  .metric-value {
    font-size: var(--text);
    font-weight: var(--weight-semibold);
    color: var(--ink);
  }
  .metric-scope,
  .metric-detail {
    font-size: var(--text-xs);
    line-height: var(--leading-snug);
    color: var(--muted);
  }
  .session-actions {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: flex-end;
    gap: var(--space-2);
    padding-top: var(--space-3);
    border-top: 1px solid var(--line);
  }
  .dialog-body {
    display: grid;
    gap: var(--space-3);
  }
  .dialog-note {
    font-size: var(--text-sm);
    line-height: var(--leading-snug);
    color: var(--ink-2);
  }
  .affected-list {
    margin: 0;
    padding-inline-start: var(--space-5);
    display: grid;
    gap: var(--space-1);
    font-size: var(--text-sm);
    color: var(--ink);
  }
</style>
