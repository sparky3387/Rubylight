/**
 * What the play and work pages' stats readouts show, read from the browser's own `getStats()`.
 *
 * Nothing here reaches the host: the numbers are the browser's count of what it received and
 * decoded. Frame rate, bitrate, packet loss, decode time, and dropped-frame delta come from two
 * looks a moment apart, so the first look leaves those null. Pure, so Play.test.mjs and
 * AgentOverlayAndStats.test.mjs test it in Node.
 */

/** One entry of an `RTCStatsReport`, as far as the readouts inspect it. */
export type Stat = {
  type?: string;
  kind?: string;
  id?: string;
  bytesReceived?: number;
  framesDecoded?: number;
  framesDropped?: number;
  framesPerSecond?: number;
  frameWidth?: number;
  frameHeight?: number;
  packetsLost?: number;
  packetsReceived?: number;
  jitter?: number;
  totalDecodeTime?: number;
  chroma?: string;
  chromaSubsampling?: string;
  refreshHz?: number;
  codecId?: string;
  mimeType?: string;
  sdpFmtpLine?: string;
  state?: string;
  nominated?: boolean;
  currentRoundTripTime?: number;
};

export type StatsReport = { forEach(visit: (stat: Stat) => void): void };

/** What one look counted, kept for the next look's rates and deltas. */
export type Look = {
  at: number;
  bytes: number;
  frames: number;
  packetsLost: number | null;
  packetsReceived: number | null;
  framesDropped: number | null;
  totalDecodeTime: number | null;
};

export type StreamStats = {
  /** Frames decoded per second since the last look; null on the first. */
  fps: number | null;
  /** Megabits per second received since the last look; null on the first. */
  mbps: number | null;
  /** Round trip to the PC in milliseconds; null when the browser does not say. */
  rttMs: number | null;
  /** The codec the browser decodes, as it names it: "H265", "AV1". Empty when unknown. */
  codec: string;
  width: number;
  height: number;
  /** Packet loss percentage over the last interval; null on the first look or if unsupported. */
  lossPercent: number | null;
  /** Receiver jitter in milliseconds; null when the browser does not report it. */
  jitterMs: number | null;
  /** Average decode time per frame in milliseconds since the last look; null if unsupported. */
  decodeMs: number | null;
  /** Frames dropped since the last look; null on the first look or if unsupported. */
  framesDropped: number | null;
  /** Chroma subsampling hint (e.g. "4:4:4", "4:2:0"); null when unsupported by the browser. */
  chroma: string | null;
  /** Reported refresh/cadence rate in Hz; null when unsupported by the browser. */
  refreshHz: number | null;
};

function finiteNonNegative(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) && value >= 0 ? value : null;
}

function finiteNumber(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

function detectChroma(inbound: Stat, fmtp: string): string | null {
  const direct =
    typeof inbound.chroma === 'string' && inbound.chroma.trim()
      ? inbound.chroma.trim()
      : typeof inbound.chromaSubsampling === 'string' && inbound.chromaSubsampling.trim()
        ? inbound.chromaSubsampling.trim()
        : '';
  if (direct) return direct;
  if (!fmtp) return null;
  if (/\b4:4:4\b|chroma\s*=\s*444/i.test(fmtp)) return '4:4:4';
  if (/\b4:2:2\b|chroma\s*=\s*422/i.test(fmtp)) return '4:2:2';
  if (/\b4:2:0\b|chroma\s*=\s*420/i.test(fmtp)) return '4:2:0';
  return null;
}

/** The video's numbers from `report`, with rates against `previous` (the look before, if any). */
export function readStats(report: StatsReport, previous: Look | null, now: number): { look: Look | null; stats: StreamStats } {
  let video: Stat | null = null;
  let rtt: number | null = null;
  let singleCodec: Stat | null = null;
  let codecs: Map<string, Stat> | null = null;
  report.forEach((stat) => {
    const type = stat.type;
    if (type === 'inbound-rtp') {
      if (stat.kind === 'video') video = stat;
    } else if (type === 'codec') {
      if (stat.id && stat.mimeType) {
        if (codecs) {
          codecs.set(stat.id, stat);
        } else if (!singleCodec) {
          singleCodec = stat;
        } else {
          codecs = new Map<string, Stat>();
          codecs.set(singleCodec.id!, singleCodec);
          codecs.set(stat.id, stat);
        }
      }
    } else if (type === 'candidate-pair' && (stat.nominated || stat.state === 'succeeded') && typeof stat.currentRoundTripTime === 'number') {
      rtt = stat.currentRoundTripTime * 1000;
    }
  });
  const inbound = video as Stat | null;
  const stats: StreamStats = {
    fps: null,
    mbps: null,
    rttMs: rtt,
    codec: '',
    width: 0,
    height: 0,
    lossPercent: null,
    jitterMs: null,
    decodeMs: null,
    framesDropped: null,
    chroma: null,
    refreshHz: null,
  };
  if (!inbound) return { look: null, stats };
  const look: Look = {
    at: now,
    bytes: inbound.bytesReceived ?? 0,
    frames: inbound.framesDecoded ?? 0,
    packetsLost: finiteNumber(inbound.packetsLost),
    packetsReceived: finiteNonNegative(inbound.packetsReceived),
    framesDropped: finiteNonNegative(inbound.framesDropped),
    totalDecodeTime: finiteNonNegative(inbound.totalDecodeTime),
  };
  const wantedCodecId = inbound.codecId ?? '';
  const codecStat: Stat | undefined = codecs
    ? (codecs as Map<string, Stat>).get(wantedCodecId)
    : singleCodec && (singleCodec as Stat).id === wantedCodecId
      ? (singleCodec as Stat)
      : undefined;
  const rawMime = codecStat?.mimeType ?? '';
  stats.codec = rawMime.length >= 6 && rawMime.slice(0, 6).toLowerCase() === 'video/' ? rawMime.slice(6).toUpperCase() : rawMime.toUpperCase();
  stats.width = inbound.frameWidth ?? 0;
  stats.height = inbound.frameHeight ?? 0;
  const jitter = finiteNonNegative(inbound.jitter);
  stats.jitterMs = jitter !== null ? jitter * 1000 : null;
  stats.chroma = detectChroma(inbound, codecStat?.sdpFmtpLine ?? '');
  const reportedHz = finiteNonNegative(inbound.refreshHz) ?? finiteNonNegative(inbound.framesPerSecond);
  stats.refreshHz = reportedHz !== null && reportedHz > 0 ? reportedHz : null;
  const seconds = previous ? (now - previous.at) / 1000 : 0;
  // A new stream counts from zero again: no rate across the restart.
  if (previous && seconds > 0 && look.bytes >= previous.bytes && look.frames >= previous.frames) {
    const deltaFrames = look.frames - previous.frames;
    stats.fps = deltaFrames / seconds;
    stats.mbps = ((look.bytes - previous.bytes) * 8) / seconds / 1_000_000;
    if (
      look.packetsLost !== null &&
      look.packetsReceived !== null &&
      previous.packetsLost !== null &&
      previous.packetsReceived !== null &&
      look.packetsLost >= previous.packetsLost &&
      look.packetsReceived >= previous.packetsReceived
    ) {
      const deltaLost = look.packetsLost - previous.packetsLost;
      const deltaReceived = look.packetsReceived - previous.packetsReceived;
      const total = deltaLost + deltaReceived;
      stats.lossPercent = total > 0 ? Math.min(100, Math.max(0, (deltaLost / total) * 100)) : 0;
    }
    if (
      look.framesDropped !== null &&
      previous.framesDropped !== null &&
      look.framesDropped >= previous.framesDropped
    ) {
      stats.framesDropped = look.framesDropped - previous.framesDropped;
    }
    if (
      look.totalDecodeTime !== null &&
      previous.totalDecodeTime !== null &&
      look.totalDecodeTime >= previous.totalDecodeTime &&
      deltaFrames > 0
    ) {
      stats.decodeMs = ((look.totalDecodeTime - previous.totalDecodeTime) / deltaFrames) * 1000;
    }
  }
  return { look, stats };
}

/** A capsule value in words: a dash until the browser has a number. */
export function statText(value: number | null, digits = 0): string {
  return value === null || !Number.isFinite(value) ? '–' : value.toFixed(digits);
}

export interface StreamDiagnosticsInput {
  stats: StreamStats | null;
  /** Requested/negotiated codec label (e.g. "HEVC", "AV1", "H.264"). */
  codec?: string;
  /** Requested/negotiated width in pixels. */
  width?: number;
  /** Requested/negotiated height in pixels. */
  height?: number;
  /** Requested/negotiated target frame rate in fps. */
  fps?: number;
  /** Fallback pre-formatted picture label when structured fields are unavailable. */
  picture?: string;
}

function normalizeCodecDisplay(raw: string): string {
  const cleaned = raw.trim();
  if (!cleaned) return '';
  const lower = cleaned.toLowerCase();
  if (lower === 'h265' || lower === 'hevc') return 'HEVC';
  if (lower === 'h264' || lower === 'h.264' || lower === 'avc') return 'H.264';
  if (lower === 'av1') return 'AV1';
  return cleaned;
}

/**
 * Formats concise human-readable stream metrics for 1-click diagnostics copy.
 * Strictly contains numeric telemetry and negotiated codec/resolution/FPS —
 * never connection IDs, tokens, IP addresses, or credentials.
 */
export function formatStreamDiagnostics(input: StreamDiagnosticsInput): string {
  const { stats } = input;
  const codec = normalizeCodecDisplay(stats?.codec || input.codec || '');
  const width = stats?.width && stats.width > 0 ? Math.round(stats.width) : input.width && input.width > 0 ? Math.round(input.width) : 0;
  const height = stats?.height && stats.height > 0 ? Math.round(stats.height) : input.height && input.height > 0 ? Math.round(input.height) : 0;
  const targetFps =
    typeof input.fps === 'number' && Number.isFinite(input.fps) && input.fps > 0
      ? Math.round(input.fps)
      : stats?.refreshHz && stats.refreshHz > 0
        ? Math.round(stats.refreshHz)
        : 0;

  let streamSpec = '';
  if (codec || (width > 0 && height > 0) || targetFps > 0) {
    const dims = width > 0 && height > 0 ? `${width}×${height}` : height > 0 ? `${height}p` : '';
    const rate = targetFps > 0 ? `@ ${targetFps} fps` : '';
    streamSpec = [codec, dims, rate].filter(Boolean).join(' ');
  } else if (input.picture?.trim()) {
    streamSpec = input.picture.trim();
  }

  const parts = [
    streamSpec ? `Stream: ${streamSpec}` : '',
    `FPS: ${statText(stats?.fps ?? null)}`,
    `Bitrate: ${statText(stats?.mbps ?? null, 1)} Mbps`,
    `RTT: ${statText(stats?.rttMs ?? null)} ms`,
  ].filter(Boolean);

  if (stats?.lossPercent !== null && stats?.lossPercent !== undefined) {
    parts.push(`Loss: ${statText(stats.lossPercent, 1)}%`);
  }
  if (stats?.decodeMs !== null && stats?.decodeMs !== undefined) {
    parts.push(`Decode: ${statText(stats.decodeMs, 1)} ms`);
  }
  if (stats?.framesDropped !== null && stats?.framesDropped !== undefined) {
    parts.push(`Dropped: ${statText(stats.framesDropped)}`);
  }

  return `Rubylight stream diagnostics | ${parts.join(' | ')}`;
}
