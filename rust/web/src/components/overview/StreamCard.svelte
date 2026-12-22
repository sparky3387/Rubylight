<script lang="ts">
  import Badge from '../Badge.svelte';
  import Button from '../Button.svelte';
  import { CODEC_NAMES, type StreamSession, type StutterStageId } from '../../lib/api';
  import { duration, ms } from '../../lib/format';
  import TelemetrySparklines from './TelemetrySparklines.svelte';
  import { colorFormat, pipelinePhases, traces } from './studio-telemetry';

  let {
    stream,
    busy = false,
    stale = false,
    ondisconnect,
  }: { stream: StreamSession; busy?: boolean; stale?: boolean; ondisconnect: (stream: StreamSession) => void } = $props();

  const stopping = $derived(stream.state === 'STOPPING');
  const perf = $derived(stream.performance);
  // No frames in the last two seconds: the averages are zeros, not measurements.
  const measured = $derived(perf.sample_frames > 0);
  // A still picture sends only repeats, which have no present to time from.
  const presentToSent = $derived(
    measured && perf.stages && perf.stages.frames > 0 ? perf.stages.present_to_sent : null,
  );
  const codec = $derived((CODEC_NAMES as readonly string[])[stream.video_format] ?? 'Unknown video format');
  const color = $derived(colorFormat(stream));
  const mbps = $derived(stream.encoder_bitrate_kbps / 1000);
  const starved = $derived(
    stream.pyrowave_minimum_kbps != null && stream.encoder_bitrate_kbps < stream.pyrowave_minimum_kbps,
  );
  const belowRecommended = $derived(
    stream.pyrowave_recommended_kbps != null && stream.encoder_bitrate_kbps < stream.pyrowave_recommended_kbps,
  );
  const limited = $derived(
    stream.link_rate && (stream.link_rate.state === 'limited' || stream.link_rate.state === 'floor')
      ? stream.link_rate
      : null,
  );
  const rate = (kbps: number) => (kbps / 1000).toFixed(kbps < 10_000 ? 1 : 0);
  const minimum = $derived(Math.ceil((stream.pyrowave_minimum_kbps ?? 0) / 1000));
  const recommended = $derived(Math.ceil((stream.pyrowave_recommended_kbps ?? 0) / 1000));
  const trend = $derived(perf.history.map((sample) => sample.host_processing_mean_ms));
  const peak = $derived(trend.length ? Math.max(...trend) : 0);
  let expanded = $state(false);

  const timing = (value: number) => (measured ? ms(value) : '–');
  const pipeline = $derived(stream.pipeline_rates ?? null);
  const hz = (mhz: number | null) => (mhz == null ? '–' : (mhz / 1000).toFixed(mhz < 100_000 ? 1 : 0));
  const encoders: Record<string, string> = {
    amf: 'AMD AMF',
    nvenc: 'NVIDIA NVENC',
    qsv: 'Intel Quick Sync',
    pyrowave: 'PyroWave',
  };
  const stutter = $derived(stream.stutter ?? null);
  // Null when no stage stands out: no stage's id is null.
  const lostStage = $derived(stutter?.stages.find((stage) => stage.id === stutter?.dominant) ?? null);
  const stageWords: Record<StutterStageId, string> = {
    capture: 'capture',
    convert: 'conversion',
    encode: 'encoding',
    packetize: 'packetizing',
    send: 'sending',
  };
</script>

<article class="stream" aria-label="Stream to {stream.device_name}">
  <header>
    <div class="who">
      <h3>{stream.device_name || 'Unnamed device'}</h3>
      {#if stopping}
        <Badge tone="warn">Stopping</Badge>
      {:else}
        <Badge tone="live">Live</Badge>
      {/if}
      {#if stream.guest != null}<Badge>Guest</Badge>{/if}
      {#if limited}
        <Badge tone="warn">
          {#if limited.reason === 'send_losses'}
            Bitrate limited by the PC (it could not send fast enough):
          {:else}
            Bitrate limited by the network:
          {/if}
          <span class="num">{rate(stream.encoder_bitrate_kbps)}</span> of
          <span class="num">{rate(limited.ceiling_kbps)}</span> Mbps{#if limited.encoder_floor_kbps}
            (the encoder cannot go lower){/if}
          {#if limited.reason === 'queue'}(video was held back in a queue){/if}
        </Badge>
      {/if}
    </div>
    <Button size="sm" {busy} disabled={stopping} onclick={() => ondisconnect(stream)}>
      Disconnect<span class="visually-hidden"> {stream.device_name}</span>
    </Button>
  </header>

  <ul class="spec">
    <li class="num">
      {stream.width}×{stream.height} at {stream.fps} fps{#if stream.display_width && stream.display_height && (stream.display_width !== stream.width || stream.display_height !== stream.height)}
        (display {stream.display_width}×{stream.display_height}){/if}
    </li>
    <li>{codec}</li>
    {#if color}<li>{color}</li>{/if}
    {#if stream.encoder}<li>Encoder: {encoders[stream.encoder] ?? 'Other encoder'}</li>{/if}
    {#if stream.hdr}<li><abbr title="High dynamic range">HDR</abbr></li>{/if}
    {#if stream.vrr}<li><abbr title="Variable refresh rate">VRR</abbr></li>{/if}
    <li class="num">{mbps.toFixed(mbps < 100 ? 1 : 0)} Mbps</li>
    <li><span>Connected for <span class="num">{duration(stream.uptime_seconds)}</span></span></li>
  </ul>

  {#each stream.warnings ?? [] as warning (warning.code)}
    <p class="note warn" role="status">{warning.message}</p>
  {/each}

  {#if starved || belowRecommended}
    <p class="note warn" class:danger={starved} role="status">
      {#if starved}
        PyroWave is below the level where the project's test scenes kept detail: below <span class="num">{minimum}</span> Mbps, text and textures may lose detail.
      {:else}
        PyroWave bitrate is below recommended: text and textures may lose detail.
      {/if}
      Try <span class="num">{recommended}</span> Mbps or more at this resolution and frame rate, with spare network capacity.
      Quality depends on the picture. Raise the bitrate in Moonlight, or use HEVC or AV1.
    </p>
  {/if}

  <details class="performance" bind:open={expanded}>
    <summary>Stream details & performance</summary>
    {#if expanded}
      <div class="charts">
        <TelemetrySparklines traces={traces(stream)} phases={pipelinePhases(perf.stages, measured)} {stale} />
      </div>
    {/if}
  <dl class="metrics">
    <div>
      <dt>Frame rate</dt>
      <dd class="value num">{measured ? `${Math.round(perf.fps)} fps` : '–'}</dd>
      <dd class="sub">
        Target <span class="num">{stream.fps}</span>
        {#if stream.requested_fps && stream.requested_fps !== stream.fps}
          (the device asked for <span class="num">{stream.requested_fps}</span>; Use the launch frame rate is on)
        {/if}
      </dd>
    </div>
    <div>
      <dt>Encoding time</dt>
      <dd class="value num">{timing(perf.encode_p95_ms)}</dd>
      <dd class="sub">95% of frames are faster</dd>
    </div>
    <div>
      <dt>Host processing</dt>
      <dd class="value num">{timing(perf.host_processing_mean_ms)}</dd>
      <dd class="sub">Average; 99% below <span class="num">{timing(perf.host_processing_p99_ms)}</span></dd>
      {#if trend.length > 1}
        <dd class="sub">Peak <span class="num">{ms(peak)}</span> over the last {duration(trend.length)}</dd>
      {:else}
        <dd class="sub">Collecting samples…</dd>
      {/if}
    </div>
    <div>
      <dt>Frame age</dt>
      <dd class="value num">{timing(perf.frame_age_mean_ms)}</dd>
      <dd class="sub">Average</dd>
    </div>
    <div class="whole">
      <dt>Present to sent</dt>
      <dd class="value num">{presentToSent ? ms(presentToSent.mean_ms) : '–'}</dd>
      <dd class="sub">
        {#if presentToSent}
          Average from Windows' present to the last packet sent, for new pictures; 99% below
          <span class="num">{ms(presentToSent.p99_ms)}</span>.
        {:else}
          From Windows' present to the last packet sent.
          {#if measured}No new pictures in the last <span class="num">{perf.stages?.window_seconds ?? 5}</span> seconds.{/if}
        {/if}
      </dd>
    </div>
    {#if stutter && stutter.pictures > 0}
      <div class="whole">
        <dt>Where pictures lost time</dt>
        <dd class="value">{lostStage ? `${lostStage.percent}% in ${stageWords[lostStage.id]}` : '–'}</dd>
        <dd class="sub">
          {#if stutter.late_pictures > 0}
            <span class="num">{stutter.late_pictures}</span> of
            <span class="num">{stutter.pictures}</span> new pictures took longer than this stream's usual path and
            lost <span class="num">{ms(stutter.lost_ms)}</span>{#if lostStage}, {lostStage.percent}% of it in {stageWords[lostStage.id]}{/if}.
          {:else}
            No new picture took longer than this stream's usual path from Windows' present to the host's last packet.
          {/if}
          The game's own intervals, the network and the device are outside this
          measure{#if pipeline}; a late or missing game picture shows as fewer source frames and more repeats in
          Pipeline frame rates{/if}.
        </dd>
      </div>
    {/if}
    {#if pipeline}
      <div class="whole">
        <dt>Pipeline frame rates</dt>
        <dd class="value num">
          {hz(pipeline.source_mhz)} → {hz(pipeline.capture_mhz)} → {hz(pipeline.submit_mhz)} → {hz(pipeline.output_mhz)} fps
        </dd>
        <dd class="sub">
          Shown by the display, captured, encoded and sent over the last
          <span class="num">{(pipeline.window_ms / 1000).toFixed(1)}</span> s;
          <span class="num">{hz(pipeline.repeat_mhz)}</span> fps repeated an unchanged picture.
        </dd>
      </div>
    {/if}
  </dl>
  {#if !measured && !stopping}
    <p class="note muted">No frames sent in the last 2 seconds.</p>
  {/if}

  </details>
</article>

<style>
  .stream {
    container-type: inline-size;
    display: grid;
    gap: var(--space-3);
    padding: var(--space-4);
  }
  header {
    display: flex;
    justify-content: space-between;
    align-items: center;
    gap: var(--space-3);
    flex-wrap: wrap;
  }
  .who {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: var(--space-2);
    min-width: 0;
  }
  h3 {
    font-size: var(--text-md);
    overflow-wrap: anywhere;
  }
  /* Spaced, not dotted: a separator left at the end of a wrapped line reads as noise. */
  .spec {
    display: flex;
    flex-wrap: wrap;
    align-items: center;
    gap: 2px var(--space-4);
    margin: 0;
    padding: 0;
    list-style: none;
    font-size: var(--text-sm);
    color: var(--ink-2);
  }
  .spec li {
    display: flex;
    align-items: center;
  }
  .metrics {
    display: grid;
    grid-template-columns: repeat(4, minmax(0, 1fr));
    margin: 0;
    border: 1px solid var(--line);
    border-radius: var(--radius);
    overflow: hidden;
  }
  @container (max-width: 520px) {
    .metrics {
      grid-template-columns: repeat(2, minmax(0, 1fr));
    }
  }
  .metrics .whole {
    grid-column: 1 / -1;
  }
  .metrics div {
    padding: var(--space-2) var(--space-3);
    box-shadow: var(--rule-grid);
  }
  dt {
    font-size: var(--text-xs);
    color: var(--muted);
  }
  dd {
    margin: 0;
  }
  .value {
    font-size: var(--text-md);
    line-height: 1.3;
  }
  .sub {
    font-size: var(--text-xs);
    color: var(--muted);
  }
  .sub .num {
    white-space: nowrap;
  }
  .note {
    font-size: var(--text-sm);
  }
  .warn {
    margin: 0;
    padding: var(--space-2) var(--space-3);
    border-radius: var(--radius);
    background: var(--warn-soft);
    color: var(--warn);
  }
  .danger {
    background: var(--danger-soft);
    color: var(--danger);
  }
  .charts {
    display: grid;
    gap: var(--space-4);
    margin-block: var(--space-2) var(--space-4);
  }
</style>
