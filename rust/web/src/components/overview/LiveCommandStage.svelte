<script lang="ts">
  // The host poll supplies both the compact health summary and the charts.
  // A single stream opens in place. With several, open the relevant device row.
  import Button from '../Button.svelte';
  import Icon from '../Icon.svelte';
  import PrivacyCurtainControl from './PrivacyCurtainControl.svelte';
  import SessionDisplay from './SessionDisplay.svelte';
  import StreamCard from './StreamCard.svelte';
  import SuspendButton from '../session/SuspendButton.svelte';
  import TelemetrySparklines from './TelemetrySparklines.svelte';
  import { diagnosticsText, leadStream, networkSummary, pipelinePhases, specPills, stageTitle, traces, worstHealth } from './studio-telemetry';
  import { api, type App, type PrivacyCurtainStatus, type QuickSuspendStatus, type SessionStatus, type StreamSession, type StutterStageId } from '../../lib/api';
  import { copyText } from '../../lib/clipboard';
  import { confirm, failed } from '../../lib/feedback.svelte';
  import { duration, ms } from '../../lib/format';
  import { link } from '../../lib/router.svelte';

  interface Props {
    /** The streams to devices, the first one leading. Never empty. */
    streams: StreamSession[];
    /** The game that plays, when the host knows it. */
    game?: { name: string; app?: App | null } | null;
    /** The running app, for Quit game; without it the stage offers no quit. */
    status?: SessionStatus | null;
    /** Quick Suspend's state: Suspend game shows when the host can pause the game now. */
    quick?: QuickSuspendStatus | null;
    /** Live physical monitor privacy curtain snapshot when the host supports it. */
    curtain?: PrivacyCurtainStatus | null;
    /** The last poll went unanswered: the figures stay, marked as old. */
    stale?: boolean;
    /** The region's name. */
    label?: string;
    /** uuid of the device being disconnected. */
    disconnecting?: string | null;
    ondisconnect: (stream: StreamSession) => void;
    /** After the game was quit. */
    onchange?: () => void;
  }
  let { streams, game = null, status = null, quick = null, curtain = null, stale = false, label = 'Live stream', disconnecting = null, ondisconnect, onchange }: Props = $props();

  const lead = $derived(leadStream(streams) as StreamSession);
  const health = $derived(worstHealth(streams));
  const measured = $derived(lead.performance.sample_frames > 0);
  const single = $derived(streams.length === 1 ? lead : null);
  let rows = $state<HTMLElement>();
  const detailsId = $props.id();
  let detailsOpen = $state(false);
  let actionsOpen = $state(false);
  const readings = $derived(single && detailsOpen ? traces(lead) : []);
  const pills = $derived(single && detailsOpen ? specPills(lead) : []);
  const title = $derived(single && detailsOpen ? stageTitle(streams, game?.name ?? null) : '');
  const appName = $derived(status?.app?.name || status?.appName || game?.name || 'the game');
  const presentToSent = $derived(single && detailsOpen && measured && lead.performance.stages && lead.performance.stages.frames > 0 ? lead.performance.stages.present_to_sent : null);
  const stutter = $derived(single && detailsOpen ? (lead.stutter_recent ?? lead.stutter ?? null) : null);
  const lostStage = $derived(stutter?.stages.find((stage) => stage.id === stutter?.dominant) ?? null);
  const pipeline = $derived(single && detailsOpen ? (lead.pipeline_rates ?? null) : null);
  const timing = (value: number) => (measured ? ms(value) : '–');
  const hz = (mhz: number | null) => (mhz == null ? '–' : (mhz / 1000).toFixed(mhz < 100_000 ? 1 : 0));
  const stageWords: Record<StutterStageId, string> = {
    capture: 'capture',
    convert: 'conversion',
    encode: 'encoding',
    packetize: 'packetizing',
    send: 'sending',
  };

  const network = $derived(networkSummary(lead));
  const otherCount = $derived(streams.filter((item) => item.state === 'RUNNING' && item !== lead).length);
  const device = $derived(lead.device_name || 'a device');
  const name = $derived(game?.name || status?.app?.name || status?.appName || 'Live stream');
  let quitting = $state(false);
  let copied = $state(false);
  let copyTimer: ReturnType<typeof setTimeout> | undefined;
  $effect(() => () => clearTimeout(copyTimer));

  /** Show the device named in the header, even while an earlier stream is stopping. */
  function showDetails() {
    if (single) {
      detailsOpen = !detailsOpen;
      return;
    }
    const details = rows?.children.item(streams.indexOf(lead))?.querySelector('details');
    if (!details) return;
    details.open = true;
    details.scrollIntoView({ block: 'nearest', behavior: matchMedia('(prefers-reduced-motion: reduce)').matches ? 'instant' : 'smooth' });
    details.querySelector('summary')?.focus({ preventScroll: true });
  }

  async function copyDiagnostics() {
    const text = streams.map((stream) => diagnosticsText(stream, game?.name ?? null)).join('\n\n');
    try {
      await copyText(text);
      copied = true;
      clearTimeout(copyTimer);
      copyTimer = setTimeout(() => (copied = false), 1500);
    } catch (failure) {
      failed('Copying the figures failed', failure);
    }
  }

  async function quit() {
    const app = appName;
    const ok = await confirm({
      title: `Quit ${app}?`,
      message: 'It closes on this PC and every stream ends. Unsaved progress may be lost.',
      confirm: 'Quit game',
      danger: true,
    });
    if (!ok) return;
    quitting = true;
    try {
      await api.apps.close();
      onchange?.();
    } catch (failure) {
      failed('Quitting the game failed', failure);
    } finally {
      quitting = false;
    }
  }
</script>

<section class="stage" aria-label={label}>
  <div class="main">
    <div class="art">
      {#if game?.app?.uuid}
        <a href={`/library/${encodeURIComponent(game.app.uuid)}`} use:link aria-label="{game.name}: game page">
          <SessionDisplay {game} />
        </a>
      {:else}
        <SessionDisplay {game} />
      {/if}
    </div>
    <div class="info">
      <div class="heading">
        <h2>{name}</h2>
        <button type="button" class="more" aria-label="Session actions" title="Session actions"
          aria-expanded={actionsOpen} aria-controls="{detailsId}-actions" onclick={() => (actionsOpen = !actionsOpen)}>
          <svg width="26" height="22" viewBox="0 0 26 22" fill="currentColor" aria-hidden="true">
            <circle cx="4" cy="11" r="2" /><circle cx="13" cy="11" r="2" /><circle cx="22" cy="11" r="2" />
          </svg>
        </button>
      </div>
      <p class="device">
        {lead.state === 'STOPPING' ? 'Disconnecting from' : status?.paused ? 'Paused on' : game ? 'Playing on' : 'Streaming to'}
        {device}{#if otherCount} and {otherCount} more{/if}
      </p>
      <button type="button" class="quality {health?.level ?? ''}" aria-label="Stream details" title="Stream details"
        aria-describedby="{detailsId}-summary" aria-expanded={single ? detailsOpen : undefined}
        aria-controls={single && detailsOpen ? detailsId : undefined} onclick={showDetails}>
        <svg class="signal" viewBox="0 0 30 20" fill="none" stroke="currentColor" stroke-width="3" stroke-linecap="round"
          width="28" height="20" aria-hidden="true">
          <path d="M3 16V7M11 16V6M19 16V4M27 16V3" />
        </svg>
        <span class="values" id="{detailsId}-summary">
          <strong>{stale ? 'Waiting for PC' : health?.label}</strong>
          {#if measured}
            {#if network}
              <span title={network.label}><span class="visually-hidden">{network.label} </span>{network.now} {network.unit}</span>
            {:else}
              <span title="Host frame time"><span class="visually-hidden">Host frame time </span>{ms(lead.performance.host_processing_mean_ms)}</span>
            {/if}
            <span>{Math.round(lead.performance.fps)} fps</span>
          {:else}
            <span>Still picture</span>
          {/if}
        </span>
        <span class="detail-label">{single && detailsOpen ? 'Hide details' : 'Stream details'}</span>
        <span class="arrow" class:expanded={single && detailsOpen}><Icon name="chevron" size={19} /></span>
      </button>
      {#if stale}
        <p class="old" role="status">Waiting for this PC. These figures are a few seconds old.</p>
      {:else if health?.level === 'action'}
        <p class="notice danger" role="status">
          {health.cause} <a href="/troubleshoot" use:link>Troubleshoot</a>
        </p>
      {/if}
      <PrivacyCurtainControl {curtain} {onchange} />
      <div class="deck" id="{detailsId}-actions" hidden={!actionsOpen}>
        <Button size="sm" icon={copied ? 'check' : 'copy'} onclick={copyDiagnostics}>
          <span role="status">{#key copied}<span class="copy-label">{copied ? 'Copied' : 'Copy diagnostics'}</span>{/key}</span>
        </Button>
        {#if single}
          <Button size="sm" busy={disconnecting === single.uuid} disabled={single.state === 'STOPPING'} onclick={() => ondisconnect(single)}>
            Disconnect<span class="visually-hidden"> {single.device_name}</span>
          </Button>
        {/if}
        {#if status?.appRunning}
          <SuspendButton {quick} {onchange} /><Button variant="danger" icon="power" busy={quitting} onclick={quit}>Quit game</Button>
        {/if}
      </div>
    </div>
  </div>

  {#if single && detailsOpen}
    <div class="drawer" id={detailsId} role="region" aria-label="Stream details">
      <div class="spec">
        <strong>{title}</strong>
        <ul class="format" aria-label="Stream format">
          {#each pills as pill (pill)}<li>{pill}</li>{/each}
          {#if lead.uptime_seconds}<li>{duration(lead.uptime_seconds)}</li>{/if}
        </ul>
        {#if !stale && health && health.level !== 'action'}
          <p>
            {health.cause}{#if health.level === 'attention'} <a href="/troubleshoot" use:link>Troubleshoot</a>{/if}
          </p>
        {/if}
      </div>
      <TelemetrySparklines traces={readings} phases={pipelinePhases(lead.performance.stages, measured)} {stale} />
      <dl class="metrics">
        <div>
          <dt>Frame rate</dt>
          <dd class="value num">{measured ? `${Math.round(single.performance.fps)} fps` : '–'}</dd>
          <dd class="sub">
            Target <span class="num">{single.fps}</span>
            {#if single.requested_fps && single.requested_fps !== single.fps}
              (asked for <span class="num">{single.requested_fps}</span>)
            {/if}
          </dd>
        </div>
        <div>
          <dt>Encoding (p95)</dt>
          <dd class="value num">{timing(single.performance.encode_p95_ms)}</dd>
          <dd class="sub">Average <span class="num">{timing(single.performance.encode_mean_ms)}</span></dd>
        </div>
        <div>
          <dt>Host processing</dt>
          <dd class="value num">{timing(single.performance.host_processing_mean_ms)}</dd>
          <dd class="sub">99% below <span class="num">{timing(single.performance.host_processing_p99_ms)}</span></dd>
        </div>
        <div>
          <dt>Present to sent</dt>
          <dd class="value num">{presentToSent ? ms(presentToSent.mean_ms) : '–'}</dd>
          <dd class="sub">
            {#if presentToSent}
              99% below <span class="num">{ms(presentToSent.p99_ms)}</span>
            {:else if single.performance.stages?.frames === 0}
              No new pictures in the last <span class="num">{single.performance.stages.window_seconds}</span> seconds.
            {:else}
              No timing available
            {/if}
          </dd>
        </div>
        {#if stutter && stutter.pictures > 0}
          <div class="whole">
            <dt>Where pictures lost time</dt>
            <dd class="value">{lostStage ? `${lostStage.percent}% in ${stageWords[lostStage.id]}` : 'No dominant stage'}</dd>
            <dd class="sub">
              {#if stutter.late_pictures > 0}
                <span class="num">{stutter.late_pictures}</span> of <span class="num">{stutter.pictures}</span> new pictures lost <span class="num">{ms(stutter.lost_ms)}</span>{#if lostStage}, {lostStage.percent}% in {stageWords[lostStage.id]}{/if}.
              {:else}
                No new picture took longer than this stream’s usual path on this PC.
              {/if}
            </dd>
          </div>
        {/if}
        {#if pipeline}
          <div class="whole">
            <dt>Pipeline frame rates</dt>
            <dd class="value num">{hz(pipeline.source_mhz)} → {hz(pipeline.capture_mhz)} → {hz(pipeline.submit_mhz)} → {hz(pipeline.output_mhz)} fps</dd>
            <dd class="sub">Display → capture → encode → send over <span class="num">{(pipeline.window_ms / 1000).toFixed(1)}</span> s (<span class="num">{hz(pipeline.repeat_mhz)}</span> fps repeats).</dd>
          </div>
        {/if}
      </dl>
    </div>
  {/if}

  {#if streams.length > 1}
    <div class="rows" bind:this={rows}>
      <!-- A reconnect may overlap a stopping stream with the same device UUID. -->
      {#each streams as stream, index (`${stream.uuid}:${stream.state}:${index}`)}
        <StreamCard {stream} {stale} busy={disconnecting === stream.uuid} {ondisconnect} />
      {/each}
    </div>
  {/if}
</section>

<style>
  .stage {
    padding: var(--space-5);
    background: var(--panel);
    background-image: var(--wash-accent);
    border: 1px solid var(--line);
    border-radius: var(--radius-lg);
    box-shadow: var(--edge), var(--shadow);
    container-type: inline-size;
    min-width: 0;
  }
  .main {
    display: grid;
    grid-template-columns: minmax(0, 1.16fr) minmax(0, 1fr);
    gap: var(--space-7);
    align-items: center;
  }
  .art { width: 100%; max-width: 560px; margin-inline: auto; }
  .art a { display: block; border-radius: var(--radius-lg); }
  .heading, .quality, .values, .deck:not([hidden]), .format {
    display: flex;
    align-items: center;
    gap: var(--space-3);
  }
  .heading { justify-content: space-between; }
  h2 {
    font-size: clamp(var(--text-xl), 5.2cqw, var(--text-hero));
    font-weight: var(--weight-bold);
    letter-spacing: -0.045em;
    line-height: 1.08;
    overflow-wrap: anywhere;
    text-wrap: balance;
  }
  .device {
    font-size: clamp(var(--text), 2.4cqw, var(--text-lg));
    color: var(--ink-2);
    letter-spacing: var(--tracking-tight);
    margin-block: var(--space-1) var(--space-2);
  }
  .more, .quality {
    transition:
      background-color var(--duration-fast) var(--ease-standard),
      border-color var(--duration-fast) var(--ease-standard),
      translate var(--duration-fast) var(--ease-standard);
    min-height: var(--control-height);
    padding: 0;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    background: var(--sunken);
    cursor: pointer;
    color: var(--ink);
  }
  .more {
    flex: none;
    width: var(--control-height);
    display: grid;
    place-items: center;
  }
  .more:hover, .more[aria-expanded='true'], .quality:hover {
    border-color: var(--line-strong);
    background: var(--panel-raised);
  }
  .more[aria-expanded='true'] {
    border-color: var(--accent-line);
    color: var(--accent-text);
  }
  .quality {
    width: 100%;
    margin-top: var(--space-4);
    padding: var(--space-2) var(--space-4);
    flex-wrap: wrap;
    row-gap: var(--space-1);
    font-size: var(--text-sm);
    color: var(--ink-2);
    text-align: start;
  }
  .signal { color: var(--ok); flex: none; }
  .attention .signal { color: var(--warn); }
  .action .signal { color: var(--danger); }
  .values { flex-wrap: wrap; row-gap: 0; font-variant-numeric: tabular-nums; }
  .values strong { font-weight: var(--weight-semibold); color: var(--ink); }
  .values > span { white-space: nowrap; }
  .values > span::before { content: '·'; margin-inline-end: var(--space-3); }
  .detail-label { color: var(--accent-text); margin-inline-start: auto; font-weight: var(--weight-semibold); }
  .arrow { color: var(--accent-text); transform: rotate(90deg); transition: transform var(--duration-base) var(--ease-standard); }
  .drawer, .deck:not([hidden]) { animation: console-enter var(--duration-base) var(--ease-enter); }
  .arrow.expanded { transform: rotate(-90deg); }
  .copy-label { animation: console-fade var(--duration-fast) var(--ease-enter); }
  .deck { flex-wrap: wrap; gap: var(--space-2); padding-block-start: var(--space-3); }
  .old { color: var(--warn); }
  .spec { display: grid; gap: var(--space-2); }
  .spec p { color: var(--muted); font-size: var(--text-sm); }
  .format {
    flex-wrap: wrap;
    gap: var(--space-1-5);
    margin: 0;
    padding: 0;
    list-style: none;
  }
  .format li {
    display: inline-flex;
    align-items: center;
    padding: 2px var(--space-2);
    border: 1px solid var(--line);
    border-radius: var(--radius-pill);
    background: var(--sunken);
    color: var(--ink-2);
    font-size: var(--text-xs);
    font-weight: var(--weight-medium);
    font-variant-numeric: tabular-nums;
  }
  .rows > :global(*) { border-top: 1px solid var(--line); }
  .drawer {
    display: grid;
    gap: var(--space-4);
    padding-block-start: var(--space-4);
    margin-block-start: var(--space-4);
    border-top: 1px solid var(--line);
    container-type: inline-size;
  }
  .metrics {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    margin: 0;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    overflow: hidden;
    background: var(--panel);
  }
  .metrics .whole {
    grid-column: 1 / -1;
  }
  .metrics div {
    padding: var(--space-2) var(--space-3);
    box-shadow: var(--rule-grid);
  }
  .metrics dt {
    font-size: var(--text-xs);
    color: var(--muted);
  }
  .metrics dd {
    margin: 0;
  }
  .metrics .value {
    font-size: var(--text-md);
    line-height: var(--leading-snug);
  }
  .metrics .sub {
    font-size: var(--text-xs);
    color: var(--ink-2);
  }
  @media (max-width: 600px) {
    .stage { padding: var(--space-4); }
  }
  @container (max-width: 435px) {
    .detail-label { display: none; }
    .arrow { margin-inline-start: auto; }
    .quality { margin-top: var(--space-2); padding-inline: var(--space-3); }
  }
  @container (max-width: 520px) {
    .metrics {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
  }
  @container (max-width: 760px) {
    .main { grid-template-columns: minmax(0, 1fr); gap: var(--space-5); }
    h2 { font-size: clamp(var(--text-xl), 9.8cqw, var(--text-2xl)); }
    .art { max-width: 460px; }
    .quality { padding-inline-end: var(--space-2); }
    .device { font-size: var(--text-md); }
  }
  @container (max-width: 360px) {
    .main { gap: var(--space-4); }
    .quality { font-size: var(--text-sm); }
    .quality, .values { column-gap: var(--space-2); }
    .values > span::before { margin-inline-end: var(--space-2); }
  }
</style>
