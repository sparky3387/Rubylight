<script lang="ts">
  import { link } from '../../lib/router.svelte';
  import { settingLink } from '../../lib/quick-switch';
  import Badge from '../Badge.svelte';
  import Button from '../Button.svelte';
  import Icon from '../Icon.svelte';
  import StatusPill from '../StatusPill.svelte';
  import WorkDesktops from './WorkDesktops.svelte';
  import {
    checkStateLabel,
    checkStatePill,
    isOptionalWorkstationCheck,
    setupStateLabel,
    setupStatePill,
    summarizeChecks,
    type WorkstationCapabilities,
    type WorkstationCheck,
    type WorkstationRepairAction,
    type WorkstationSetupState,
  } from '../../lib/workstations';

  let {
    checks,
    capabilities,
    enabled = false,
    setupState,
    setupMessage,
    stale = false,
    repair = null,
    repairing = false,
    disabled = false,
    onrepair,
    onopensetup,
  }: {
    checks: WorkstationCheck[];
    capabilities?: WorkstationCapabilities;
    enabled?: boolean;
    setupState?: WorkstationSetupState;
    setupMessage?: string;
    stale?: boolean;
    repair?: WorkstationRepairAction | null;
    repairing?: boolean;
    disabled?: boolean;
    onrepair?: (action: WorkstationRepairAction) => void;
    onopensetup?: () => void;
  } = $props();

  // Keep the host's explanation intact. Platform and sign-in restrictions
  // come first, then a failed encoder with a direct route to its settings.
  // Optional capability notes (e.g. unsupported microphone input) stay in the
  // check list without downgrading an already-ready Workstation host.
  const blocked = $derived(checks.filter((check) => check.state === 'blocked'));
  const isOptionalCheck = (check: WorkstationCheck) =>
    setupState !== undefined && isOptionalWorkstationCheck(check, { capabilities });
  const ordered = $derived([
    ...blocked,
    ...checks.filter((check) => check.state === 'unknown'),
    ...checks.filter((check) => check.state === 'pending' && !isOptionalCheck(check)),
    ...checks.filter((check) => check.state === 'pending' && isOptionalCheck(check)),
    ...checks.filter((check) => check.state === 'pass'),
  ]);
  const first = $derived(
    stale
      ? undefined
      : blocked.find((check) => check.id === 'windows' || check.id === 'console') ??
          blocked.find((check) => check.id === 'encoder') ??
          ordered.find((check) => check.state !== 'pass' && !isOptionalCheck(check)),
  );
  const remaining = $derived(ordered.filter((check) => check !== first));
  const summary = $derived(summarizeChecks(remaining));
  const optionalPendingCount = $derived(
    remaining.filter((check) => isOptionalCheck(check)).length,
  );
  const requiredPendingCount = $derived(Math.max(0, summary.pending - optionalPendingCount));
  const counts = $derived(
    [
      summary.blocked && `${summary.blocked} blocked`,
      summary.unknown && `${summary.unknown} unknown`,
      requiredPendingCount && `${requiredPendingCount} pending`,
      optionalPendingCount && `${optionalPendingCount} optional`,
      summary.pass && `${summary.pass} passed`,
    ]
      .filter(Boolean)
      .join(' · '),
  );

  const effectiveSetupState = $derived<WorkstationSetupState>(
    setupState ?? (enabled ? (first ? 'blocked' : 'ready') : blocked.length > 0 ? 'blocked' : 'unconfigured'),
  );

  const heading = $derived.by(() => {
    if (stale) return 'Work status is out of date';
    if (setupState === 'checking') return 'Checking Workstation isolation…';
    if (setupState === 'starting') return 'Starting Workstation Mode…';
    if (setupState === 'repairing') return 'Applying Workstation repair…';
    if (setupState === 'needs_sign_out') return 'Sign out and back in to finish setup';
    if (setupState === 'needs_restart') return 'Restart Windows to finish setup';
    if (setupState === 'blocked') return 'Workstation setup needs attention';
    if (setupState === 'ready' || enabled) {
      if (!checks.length || first) return 'Review this PC’s checks';
      return 'Workstation Mode is ready';
    }
    return 'Set up Workstation Mode';
  });

  const leadBody = $derived.by(() => {
    if (stale) return 'Check again to confirm this PC’s status and saved permissions.';
    if (setupMessage) return setupMessage;
    if (setupState === 'checking') {
      return 'Rubylight is verifying session, display, input, audio and clipboard isolation on this PC.';
    }
    if (setupState === 'starting') {
      return 'Rubylight is starting the Workstation listener and preparing isolated sessions on this PC.';
    }
    if (setupState === 'repairing') {
      return 'Rubylight is applying the requested Workstation repair and re-verifying PC readiness.';
    }
    if (setupState === 'needs_sign_out') {
      return 'Windows child sessions are enabled. Save your open work, sign out of Windows, and sign back in so automatic child sessions activate.';
    }
    if (setupState === 'needs_restart') {
      return 'Applied Workstation changes require a Windows restart before isolated sessions can start.';
    }
    if (setupState === 'blocked') {
      return 'Resolve the blocked PC checks below, then save your approved apps and enable Workstation Mode.';
    }
    if (setupState === 'ready' || enabled) {
      if (!checks.length) return 'Rubylight reported no PC checks. Refresh after startup to check again.';
      if (first) return 'Rubylight hasn’t verified all the checks for an isolated Windows workstation yet.';
      return 'Work runs in an isolated Windows session beside local games. Choose which paired devices may view or control it.';
    }
    return 'Review this PC’s checks, approve local applications and shared folders, and enable an isolated remote desktop alongside local games.';
  });

  function repairImpactTags(action: WorkstationRepairAction): string[] {
    const tags: string[] = [];
    if (action.requires_elevation) tags.push('Requires administrator confirmation');
    if (action.requires_sign_out) tags.push('Requires Windows sign-out');
    if (action.requires_restart) tags.push('Requires a Windows restart');
    if (action.automated === false) tags.push('Manual step');
    return tags;
  }
</script>

{#snippet finding(check: WorkstationCheck)}
  <div class="check">
    <h3>{check.title}</h3>
    <StatusPill status={checkStatePill(check.state)} label={checkStateLabel(check.state)} />
    {#if isOptionalCheck(check)}
      <Badge tone="neutral">Optional</Badge>
    {/if}
  </div>
  {#if check.detail}<p>{check.detail}</p>{/if}
  {#if check.id === 'encoder' && check.state === 'blocked' && !stale}
    <a href={settingLink('encoder')} use:link>Encoder settings <Icon name="chevron" size={14} /></a>
  {/if}
  {#if check.repair && !stale && onrepair && !(repair && check === first && check.repair.id === repair.id)}
    {@const impacts = repairImpactTags(check.repair)}
    <div class="repair-inline">
      <Button
        size="sm"
        variant="secondary"
        icon="maintenance"
        disabled={disabled || repairing}
        busy={repairing}
        onclick={() => check.repair && onrepair(check.repair)}
      >
        {check.repair.label}
      </Button>
      {#if check.repair.summary}<span class="repair-note">{check.repair.summary}</span>{/if}
      {#if impacts.length}
        <div class="impact-tags">
          {#each impacts as tag (tag)}
            <Badge tone="warn">{tag}</Badge>
          {/each}
        </div>
      {/if}
    </div>
  {/if}
{/snippet}

<section class="readiness" aria-labelledby="work-availability">
  <div class="lead">
    <div class="art"><WorkDesktops /></div>
    <div class="copy">
      <div class="title-row">
        <h2 id="work-availability" aria-live="polite">{heading}</h2>
        {#if !stale}
          <StatusPill
            status={setupStatePill(effectiveSetupState)}
            label={setupStateLabel(effectiveSetupState)}
          />
        {/if}
      </div>
      <p>{leadBody}</p>
      {#if first}
        <div class="finding">{@render finding(first)}</div>
      {/if}
      {#if repair && !stale && onrepair}
        {@const impacts = repairImpactTags(repair)}
        <div class="repair-box">
          <div class="repair-text">
            <strong>{repair.label}</strong>
            {#if repair.summary}<p>{repair.summary}</p>{/if}
            {#if impacts.length}
              <p class="repair-meta">{impacts.join(' · ')}</p>
            {/if}
          </div>
          <Button
            size="sm"
            variant="primary"
            icon="maintenance"
            disabled={disabled || repairing}
            busy={repairing}
            onclick={() => onrepair(repair)}
          >
            Review repair
          </Button>
        </div>
      {/if}
      <div class="lead-links">
        {#if onopensetup && !stale && enabled}
          <Button size="sm" variant="secondary" icon="settings" onclick={onopensetup}>
            Edit setup
          </Button>
        {/if}
        <a class="home" href="/" use:link>
          <Icon name="gamepad" size={20} />Game streaming on Home<Icon name="chevron" size={14} />
        </a>
      </div>
    </div>
  </div>

  {#if remaining.length}
    <details class="checks">
      <summary>
        <span class="label">{stale ? 'Last known PC checks' : first ? 'Other PC checks' : 'PC checks'}</span>
        <span class="counts">{counts}</span>
      </summary>
      <ul>
        {#each remaining as check (check.id)}
          <li>{@render finding(check)}</li>
        {/each}
      </ul>
    </details>
  {/if}
</section>

<style>
  .readiness {
    container-type: inline-size;
    min-width: 0;
    padding: var(--inset) var(--inset) 0;
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    background: var(--panel);
    background-image: var(--wash);
    box-shadow: var(--edge), var(--shadow);
  }
  .lead {
    display: grid;
    grid-template-columns: minmax(0, 1fr) min(26%, 226px);
    align-items: center;
    gap: var(--space-6);
    padding-block-end: var(--space-4);
  }
  .art { grid-column: 2; grid-row: 1; }
  .copy { grid-column: 1; grid-row: 1; min-width: 0; }
  .title-row {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2) var(--space-3);
  }
  h2 { font-size: clamp(var(--text-lg), 3.2cqw, var(--text-xl)); text-wrap: balance; }
  .copy > p {
    margin-top: var(--space-2);
    max-width: 68ch;
  }
  .finding {
    display: grid;
    justify-items: start;
    gap: var(--space-1-5);
    margin-top: var(--space-4);
    padding: var(--space-3) var(--space-4);
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
  }
  p { color: var(--ink-2); line-height: var(--leading); max-width: 75ch; }
  a {
    display: inline-flex;
    align-items: center;
    gap: var(--space-2);
    min-height: var(--control-height);
    color: var(--accent-text);
    font-weight: var(--weight-semibold);
    text-decoration: none;
    border-radius: var(--radius-sm);
  }
  .lead-links {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2) var(--space-4);
    margin-top: var(--space-1);
  }
  a:hover { text-decoration: underline; }
  .checks { border-top: 1px solid var(--line); }
  summary {
    display: grid;
    grid-template-columns: minmax(0, 1fr) auto;
    align-items: center;
    gap: var(--space-1) var(--space-3);
    padding-block: var(--space-4);
  }
  .label { font-weight: var(--weight-semibold); font-size: var(--text); }
  .counts { color: var(--muted); justify-self: end; font-variant-numeric: tabular-nums; }
  summary::after { grid-column: 2; grid-row: 1; margin-inline-end: var(--space-2); }
  summary:hover .label { color: var(--accent-text); }
  ul { list-style: none; margin: 0; padding: 0; }
  li {
    display: grid;
    grid-template-columns: minmax(14rem, 35%) minmax(0, 1fr);
    gap: var(--space-1) var(--space-5);
    padding: var(--space-3) 0;
    border-top: 1px solid var(--line);
  }
  .check { display: flex; flex-wrap: wrap; align-items: center; align-content: start; gap: var(--space-2); }
  h3 { font-family: var(--font); font-size: var(--text-sm); font-weight: var(--weight-semibold); }
  li a,
  li .repair-inline { grid-column: 2; justify-self: start; }
  .repair-inline {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    margin-top: var(--space-1);
  }
  .impact-tags {
    display: flex;
    flex-wrap: wrap;
    gap: var(--space-1);
    width: 100%;
  }
  .repair-note,
  .repair-meta {
    font-size: var(--text-xs);
    color: var(--muted);
  }
  .repair-box {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    justify-content: space-between;
    gap: var(--space-3);
    margin-top: var(--space-4);
    padding: var(--space-3) var(--space-4);
    border: 1px solid var(--warn-line);
    border-radius: var(--radius);
    background: var(--warn-soft);
  }
  .repair-text {
    display: grid;
    gap: var(--space-1);
    min-width: 0;
  }
  .repair-text strong {
    font-size: var(--text-sm);
    color: var(--ink);
  }
  @container (min-width: 561px) {
    summary { grid-template-columns: minmax(0, 1fr) auto auto; }
    summary::after { grid-column: 3; }
  }
  @container (max-width: 560px) {
    .lead { grid-template-columns: minmax(0, 1fr); gap: var(--space-3); padding-block: 0 var(--space-3); }
    .art { grid-column: 1; grid-row: 1; width: clamp(104px, 38cqw, 148px); }
    .copy { grid-column: 1; grid-row: 2; display: grid; gap: var(--space-2); }
    .copy > p, .finding, .lead-links, .repair-box { margin-top: 0; }
    .copy > p { font-size: var(--text-sm); }
    .finding { margin-block-start: var(--space-1); padding: var(--space-3); }
    .lead-links { margin-block-start: var(--space-1); }
    .counts { grid-column: 1; justify-self: start; font-size: var(--text-xs); }
    summary::after { grid-row: 1 / span 2; }
    li { grid-template-columns: minmax(0, 1fr); gap: var(--space-2); }
    li a, li .repair-inline { grid-column: 1; }
  }
</style>
