<script lang="ts">
  import Badge from '../Badge.svelte';
  import Button from '../Button.svelte';
  import Dialog from '../Dialog.svelte';
  import WorkSection from './WorkSection.svelte';
  import { formatActivityTime, type WorkstationProcess } from '../../lib/workstations';

  let {
    processes,
    generation = null,
    disabled = false,
    terminatingPid = null,
    onterminate,
  }: {
    processes: WorkstationProcess[];
    generation?: number | null;
    disabled?: boolean;
    terminatingPid?: number | null;
    onterminate: (proc: WorkstationProcess) => Promise<void> | void;
  } = $props();

  let pending = $state<WorkstationProcess | null>(null);
  const count = $derived(processes.length);
  const canTerminate = $derived(generation !== null && !disabled);

  async function confirmTerminate() {
    const proc = pending;
    if (!proc) return;
    pending = null;
    await onterminate(proc);
  }
</script>

<WorkSection title="Workstation processes" meta={count ? `${count} ${count === 1 ? 'process' : 'processes'}` : 'None running'}>
  <p class="intro">
    Lists only processes inside the active workstation session. Termination checks session ownership, process ID and start time before acting.
  </p>

  {#if count === 0}
    <p class="empty">No user processes are currently reported in the workstation session.</p>
  {:else}
    <div class="table-wrap">
      <table class="table">
        <thead>
          <tr>
            <th>Process</th>
            <th>PID</th>
            <th>Resources</th>
            <th>Action</th>
          </tr>
        </thead>
        <tbody>
          {#each processes as proc (`${proc.pid}-${proc.start_time_ms}`)}
            {@const started = formatActivityTime(proc.start_time_ms)}
            <tr>
              <td>
                <div class="proc-name">
                  <strong>{proc.name}</strong>
                  {#if proc.protected}<Badge tone="neutral">Protected</Badge>{/if}
                </div>
                {#if proc.title}<div class="proc-title">{proc.title}</div>{/if}
                <div class="proc-started">Started {started.label}</div>
              </td>
              <td class="num">{proc.pid}</td>
              <td class="num">
                {#if proc.cpu_percent !== null && proc.cpu_percent !== undefined}
                  {proc.cpu_percent.toFixed(1)}% CPU
                {/if}
                {#if proc.memory_mib !== null && proc.memory_mib !== undefined}
                  {#if proc.cpu_percent !== null && proc.cpu_percent !== undefined} · {/if}
                  {Math.round(proc.memory_mib)} MiB
                {/if}
                {#if (proc.cpu_percent === null || proc.cpu_percent === undefined) && (proc.memory_mib === null || proc.memory_mib === undefined)}
                  –
                {/if}
              </td>
              <td>
                <Button
                  size="sm"
                  variant="danger"
                  disabled={!canTerminate || proc.protected || terminatingPid !== null}
                  busy={terminatingPid === proc.pid}
                  onclick={() => (pending = proc)}
                >
                  Terminate
                </Button>
              </td>
            </tr>
          {/each}
        </tbody>
      </table>
    </div>
  {/if}
</WorkSection>

<Dialog
  open={pending !== null}
  title={pending ? `Terminate ${pending.name}?` : ''}
  description="Ending a process immediately can lose unsaved changes in that application. Rubylight verifies the workstation session, PID and start time before terminating."
  dismissible={terminatingPid === null}
  onclose={() => { if (terminatingPid === null) pending = null; }}
>
  {#if pending}
    {@const started = formatActivityTime(pending.start_time_ms)}
    <dl class="facts">
      <dt>Process</dt>
      <dd>{pending.name}</dd>
      {#if pending.title}
        <dt>Window</dt>
        <dd>{pending.title}</dd>
      {/if}
      <dt>Process ID</dt>
      <dd class="num">{pending.pid}</dd>
      <dt>Verified start time</dt>
      <dd>{started.label}</dd>
    </dl>
  {/if}
  {#snippet actions()}
    <Button variant="secondary" disabled={terminatingPid !== null} onclick={() => (pending = null)}>Cancel</Button>
    <Button variant="danger" busy={terminatingPid !== null} onclick={() => void confirmTerminate()}>
      Terminate process
    </Button>
  {/snippet}
</Dialog>

<style>
  .intro {
    max-width: 70ch;
    color: var(--ink-2);
    margin-bottom: var(--space-3);
    font-size: var(--text-sm);
  }
  .empty {
    font-size: var(--text-sm);
    color: var(--muted);
  }
  .table-wrap {
    overflow-x: auto;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--panel);
  }
  .proc-name {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
  }
  .proc-title {
    font-size: var(--text-xs);
    color: var(--ink-2);
  }
  .proc-started {
    font-size: var(--text-xs);
    color: var(--muted);
  }
</style>
