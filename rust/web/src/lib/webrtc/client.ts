// The Stream page's protocol v2 client: H.264, HEVC or AV1 and stereo Opus from the host's offer,
// keyboard and mouse on the `input` channel. Ported from rust/tests/webrtc_client/client.js;
// surround, HDR and gamepads come later (docs/webrtc.md, "Stream in the console").
import { Held, INPUT_LABEL, INPUT_OPTIONS, MoveQueue, type InputMessage } from './input';
import { consoleFailure, offeredAddress, watchConnection } from './reach';
import { Signalling, SignallingError, signalUrl, type Message } from './signalling';

/** Stereo sound; surround comes later. */
const CHANNELS = 2;

export type Codec = 'av1' | 'hevc' | 'h264';

/** The codecs in the order the page prefers them: the best picture per bit first. */
export const CODECS: readonly { id: Codec; name: string; mimeType: string }[] = [
  { id: 'av1', name: 'AV1', mimeType: 'video/av1' },
  { id: 'hevc', name: 'HEVC', mimeType: 'video/h265' },
  { id: 'h264', name: 'H.264', mimeType: 'video/h264' },
];

export const codecName = (codec: Codec) => CODECS.find((c) => c.id === codec)!.name;

/** What the page asks the host for. */
export type Choice = { codec: Codec; width: number; height: number; fps: number };

/** One resolution and codec both sides can do, with the frame rates the host's encoder takes. */
export type StreamOption = { codec: Codec; width: number; height: number; frameRates: number[]; bitrateKbps: number };

export type AppEntry = { id: string; title: string; artworkAvailable: boolean; running: boolean };

type VideoMode = { width: number; height: number; frameRates: number[]; codecs: string[]; defaultBitrateKbps: number };
type CodecFrameRates = { width: number; height: number; codec: string; frameRates: number[] };
export type Capabilities = {
  videoModes?: VideoMode[];
  extensions?: {
    input?: { label: string; version: number; keyboard: boolean; mouse: boolean };
    codecFrameRates?: CodecFrameRates[];
  };
};

/**
 * The codecs this browser can receive over WebRTC, in the page's order. A browser without
 * `getCapabilities` gets H.264 assumed: the offer/answer negotiation, not an empty list, is
 * what settles it, so such a browser reaches the host instead of a dead end. Where the
 * browser does list profiles, an entry counts only when its `sdpFmtpLine` profile is one the
 * host's strict answer accepts (H.264 `42e0…`; HEVC profile-id 1 or 2): a mimeType alone
 * would offer a codec this page then cannot answer for.
 */
export function receivableCodecs(capabilities: RTCRtpCapabilities | null | undefined): Codec[] {
  if (!capabilities) return ['h264'];
  const codecs = capabilities.codecs ?? [];
  const supported = (mimeType: string, profileOk?: (fmtp: string) => boolean) =>
    codecs.some((c) => {
      if (c.mimeType.toLowerCase() !== mimeType) return false;
      const fmtp = (c as { sdpFmtpLine?: string }).sdpFmtpLine?.toLowerCase();
      return !fmtp || !profileOk || profileOk(fmtp);
    });
  return CODECS.filter((c) =>
    supported(
      c.mimeType,
      c.id === 'h264'
        ? (fmtp) => {
            const match = /profile-level-id=([0-9a-f]{6})/.exec(fmtp);
            return !match || match[1]!.startsWith('42e0');
          }
        : c.id === 'hevc'
          ? (fmtp) => {
              const match = /profile-id=(\d+)/.exec(fmtp);
              return !match || match[1] === '1' || match[1] === '2';
            }
          : undefined,
    ),
  ).map((c) => c.id);
}

/**
 * Every resolution and codec the host offers and the browser receives. A codec's frame rates come
 * from `codecFrameRates` when the host lists them there, which may take a codec the mode's own
 * list leaves out. Throws when the host does not take keyboard and mouse: there is no fallback.
 */
export function streamOptions(capabilities: Capabilities, receivable: readonly Codec[]): StreamOption[] {
  const input = capabilities.extensions?.input;
  if (input?.label !== INPUT_LABEL || !input.keyboard || !input.mouse) {
    throw new SignallingError('The host does not take keyboard and mouse from the console.');
  }
  const options: StreamOption[] = [];
  for (const mode of capabilities.videoModes ?? []) {
    for (const codec of receivable) {
      const listed = capabilities.extensions?.codecFrameRates?.find((c) => c.width === mode.width && c.height === mode.height && c.codec === codec);
      const frameRates = listed?.frameRates ?? (mode.codecs.includes(codec) ? mode.frameRates : []);
      if (frameRates.length) {
        options.push({ codec, width: mode.width, height: mode.height, frameRates: [...frameRates].sort((a, b) => a - b), bitrateKbps: mode.defaultBitrateKbps });
      }
    }
  }
  return options;
}

/** The option `choice` names, when both sides can do it. */
export function optionFor(options: readonly StreamOption[], choice: Choice): StreamOption | undefined {
  return options.find((o) => o.codec === choice.codec && o.width === choice.width && o.height === choice.height && o.frameRates.includes(choice.fps));
}

/**
 * The saved choice when it still works; otherwise the first of `preferred` (the codecs the
 * browser decodes in hardware first) at 1080p and 60 fps, or the nearest the host offers.
 */
export function defaultChoice(options: readonly StreamOption[], preferred: readonly Codec[], saved?: Choice | null): Choice | null {
  if (saved && optionFor(options, saved)) return saved;
  const order = [...preferred, ...CODECS.map((c) => c.id).filter((c) => !preferred.includes(c))];
  for (const codec of order) {
    const choice = fitChoice(options, { codec, width: 1920, height: 1080, fps: 60 });
    if (choice) return choice;
  }
  return null;
}

/**
 * `wanted`'s codec at the offered resolution nearest to `wanted`'s, and its frame rate or the
 * fastest below it (the slowest when none is). Null when the codec is not offered at all.
 */
export function fitChoice(options: readonly StreamOption[], wanted: Choice): Choice | null {
  const distance = (o: StreamOption) => Math.abs(o.width * o.height - wanted.width * wanted.height);
  const option = options.filter((o) => o.codec === wanted.codec).sort((a, b) => distance(a) - distance(b))[0];
  if (!option) return null;
  const fps = option.frameRates.filter((f) => f <= wanted.fps).pop() ?? option.frameRates[0]!;
  return { codec: wanted.codec, width: option.width, height: option.height, fps };
}

/**
 * The receivable codecs this browser decodes in hardware, from Media Capabilities: those make
 * the default. Empty when the browser cannot say.
 */
export async function hardwareCodecs(receivable: readonly Codec[]): Promise<Codec[]> {
  const info = navigator.mediaCapabilities;
  if (!info?.decodingInfo) return [];
  const checks = receivable.map(async (codec) => {
    try {
      const contentType = CODECS.find((c) => c.id === codec)!.mimeType;
      const result = await info.decodingInfo({
        type: 'webrtc',
        video: { contentType, width: 1920, height: 1080, bitrate: 20_000_000, framerate: 60 },
      } as MediaDecodingConfiguration);
      return result.supported && result.powerEfficient ? codec : null;
    } catch {
      return null;
    }
  });
  return (await Promise.all(checks)).filter((c): c is Codec => c !== null);
}

/**
 * The host's offer without `a=imageattr`: the host adds it for Samsung's TVs, a browser does not
 * need it, and Firefox refuses its ranges (`[1920:1920]`, issue 66) with "Min is not smaller
 * than max".
 */
export function browserOffer(sdp: string): string {
  return sdp.replace(/^a=imageattr:[^\r\n]*\r?\n/gm, '');
}

/**
 * The answer with `stereo=1` on its Opus format: Chromium decodes from its own description, and
 * plays a stereo stream as one channel without it. Throws when the answer has no stereo Opus.
 */
export function stereoAnswer(sdp: string): string {
  const opus = /^a=rtpmap:(\d+) opus\/48000\/2\r?$/im.exec(sdp);
  if (!opus) throw new SignallingError('The browser answered without stereo Opus audio.');
  const type = opus[1];
  const fmtp = new RegExp(`^a=fmtp:${type} [^\\r\\n]*`, 'm');
  if (!fmtp.test(sdp)) return sdp.replace(/^a=rtpmap:\d+ opus\/48000\/2(?=\r?$)/im, (line) => `${line}\r\na=fmtp:${type} stereo=1;sprop-stereo=1`);
  return sdp.replace(fmtp, (line) => (/(^|[ ;])stereo=1/.test(line) ? line : `${line};stereo=1;sprop-stereo=1`));
}

type Receiver = RTCRtpReceiver & { jitterBufferTarget?: number | null; playoutDelayHint?: number | null };

/** No playout delay: the host sends each frame the moment it exists. */
function noPlayoutDelay(receiver: Receiver) {
  if ('jitterBufferTarget' in receiver) receiver.jitterBufferTarget = 0;
  if ('playoutDelayHint' in receiver) receiver.playoutDelayHint = 0;
}

const CONNECT_TIMEOUT_MS = 60_000;
/** Quitting waits for the stream and the app to stop on the host. */
const QUIT_TIMEOUT_MS = 60_000;
/** The requests of a stream: an error about one of them ends it. */
const STREAM_REQUESTS = ['start-session', 'answer'];
function withTimeout<T>(promises: readonly Promise<T>[], ms: number, what: string): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined;
  const expired = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new SignallingError(`${what} did not happen within ${ms / 1000} s.`)), ms);
  });
  return Promise.race([...promises, expired]).finally(() => clearTimeout(timer));
}

/** Why the socket closed, with the host's reason when it gave one. */
export function closedMessage(reason: string): string {
  return reason ? `The host closed the stream connection: ${reason}.` : 'The host closed the stream connection.';
}

/** The console's stream socket, and the stream it runs. */
export class ConsoleStream {
  capabilities: Capabilities = {};
  private pc: RTCPeerConnection | null = null;
  private sessionId: unknown = null;
  private renegotiating: Promise<void> = Promise.resolve();
  private input: RTCDataChannel | null = null;
  protected control: RTCDataChannel | null = null;
  private cursorRequested: { enabled: boolean; wantPosition: boolean } | null = null;
  private held = new Held();
  /** Motion coalescing/backpressure, so a flood of pointermoves cannot queue seconds behind. */
  private moves = new MoveQueue(
    (message) => this.sendNow(message),
    () => this.input?.bufferedAmount ?? 0,
  );
  private stopListening: (() => void) | null = null;
  /** Rejects the start in progress. */
  private abort: ((error: Error) => void) | null = null;
  /** The current start: a late event of an earlier one is ignored. */
  private run: object | null = null;
  /**
   * The stream ended on its own: the host stopped it, the connection failed, or the socket
   * closed (`closed`, and the page must connect again).
   */
  onended: ((reason: string, closed: boolean) => void) | null = null;
  /** Binary host cursor frames (`0x5541` shapes, `0x5542` positions) on the `control` channel. */
  oncursor: ((data: ArrayBuffer) => void) | null = null;
  /** The browser blocked unmuted autoplay (`NotAllowedError`), so playback retried muted. */
  onmuted: (() => void) | null = null;

  protected constructor(protected sig: Signalling) {
    sig.onclose = () => this.end(closedMessage(sig.closeReason), false);
  }

  /** Text message on the host's `control` DataChannel (e.g. gamepad rumble in PlayStream). */
  protected onControlText(_text: string) {}

  /** Non-`control` DataChannel offered by the host (e.g. `gamepad` in PlayStream). */
  protected onDataChannel(_channel: RTCDataChannel) {}

  /** Releases subclass-owned input state (e.g. virtual gamepads) before teardown. */
  protected releaseExtra() {}

  /** The stream's peer connection exists; listens for the host's `control` (and subclass) channels. */
  protected opened(pc: RTCPeerConnection) {
    this.control = null;
    pc.ondatachannel = (event) => {
      if (event.channel.label === 'control') {
        const ch = (this.control = event.channel);
        ch.binaryType = 'arraybuffer';
        const sendPending = () => {
          if (this.control === ch && this.cursorRequested && ch.readyState === 'open') {
            ch.send(JSON.stringify({ type: 'cursor-shape-request', ...this.cursorRequested }));
          }
        };
        ch.onopen = sendPending;
        sendPending();
        ch.onmessage = (message) => {
          if (typeof message.data === 'string') {
            this.onControlText(message.data);
          } else if (message.data instanceof ArrayBuffer) {
            this.oncursor?.(message.data);
          } else if (ArrayBuffer.isView(message.data)) {
            const view = message.data;
            this.oncursor?.(view.buffer.slice(view.byteOffset, view.byteOffset + view.byteLength) as ArrayBuffer);
          } else if (typeof Blob !== 'undefined' && message.data instanceof Blob) {
            void message.data.arrayBuffer().then((buf) => this.oncursor?.(buf));
          }
        };
      } else {
        this.onDataChannel(event.channel);
      }
    };
  }

  /** Asks the host to stream binary cursor shapes/positions over `control` (no-op on older hosts). */
  requestCursorShapes(enabled: boolean, wantPosition = true) {
    this.cursorRequested = enabled ? { enabled, wantPosition } : null;
    if (this.control?.readyState === 'open') {
      this.control.send(JSON.stringify({ type: 'cursor-shape-request', enabled, wantPosition }));
    }
  }

  /** Opens the console's socket, which the host has signed in already. */
  static async connect(csrf: string, url = signalUrl(location)): Promise<ConsoleStream> {
    const sig = await Signalling.open(url, csrf);
    try {
      await sig.expect('authenticated');
      const stream = new ConsoleStream(sig);
      stream.capabilities = (await sig.expect('capabilities')) as Capabilities;
      return stream;
    } catch (error) {
      sig.close();
      throw error;
    }
  }

  /** Whether the socket is gone. */
  get closed(): boolean {
    return this.sig.closed;
  }

  async apps(): Promise<AppEntry[]> {
    return ((await this.sig.request('get-apps', {}, 'apps')).apps ?? []) as AppEntry[];
  }

  /**
   * Starts `appId` and plays it in `video`; resolves once the input channel is open. A failure
   * stops the half-started session on the host before it rejects. Call it from the click: up to
   * `video.play()` it runs within the user's gesture, which Safari needs to play sound.
   */
  async start(appId: string, choice: Choice, video: HTMLVideoElement, status: (text: string) => void): Promise<void> {
    const receivable = receivableCodecs(RTCRtpReceiver.getCapabilities?.('video'));
    const option = optionFor(streamOptions(this.capabilities, receivable), choice);
    if (!option) {
      throw new SignallingError(`This browser and the host cannot stream ${codecName(choice.codec)} at ${choice.width}×${choice.height} and ${choice.fps} fps.`);
    }
    const run = (this.run = {});
    let fail: (error: Error) => void = () => {};
    const failed = new Promise<never>((_, reject) => (fail = reject));
    failed.catch(() => {});
    this.abort = fail;
    const media = new MediaStream();
    video.srcObject = media;
    const handlePlayError = (error: unknown) => {
      if (this.run !== run) return;
      const message = `The browser did not play the stream: ${String(error)}`;
      fail(new SignallingError(message));
      if (this.input) this.end(message, true);
    };
    video.play().catch((error: unknown) => {
      if (this.run !== run) return;
      if ((error as { name?: string } | null)?.name === 'NotAllowedError' && !video.muted) {
        video.muted = true;
        this.onmuted?.();
        video.play().catch(handlePlayError);
        return;
      }
      handlePlayError(error);
    });
    try {
      await this.connectStream(appId, { ...choice, bitrateKbps: option.bitrateKbps }, media, status, failed, fail);
    } catch (error) {
      // stop() or end() has told the host already when they ended the start.
      if (this.abort === fail) {
        this.abort = null;
        this.teardown();
        if (!this.sig.closed) this.sig.send('stop-session');
      }
      throw error;
    }
    this.abort = null;
  }

  private async connectStream(
    appId: string,
    choice: Choice & { bitrateKbps: number },
    media: MediaStream,
    status: (text: string) => void,
    failed: Promise<never>,
    fail: (error: Error) => void,
  ) {
    this.stopListening = this.sig.on((message: Message) => {
      if (message.type === 'error' && STREAM_REQUESTS.includes(String(message.requestType))) {
        const error = new SignallingError(String(message.message ?? message.code), String(message.code ?? ''));
        fail(error);
        if (this.input) this.end(error.message, true);
      } else if (message.type === 'session-status') {
        const text = message.message ? `: ${String(message.message)}` : '';
        if (message.state === 'error') {
          fail(new SignallingError(`The host could not stream${text}.`));
          this.end(`The host ended the stream${text}.`, false);
        } else if (message.state === 'idle' && this.input) this.end(`The stream ended${text}.`, false);
        else status(`Host: ${String(message.state)}${text}`);
      } else if (message.type === 'candidate' && this.pc && this.sessionId !== null && message.sessionId === this.sessionId && typeof message.candidate === 'string') {
        // The host trickles almost never (its candidates ride in the offer), but a candidate
        // on a restarted pair is accepted the same way.
        void this.pc.addIceCandidate({ candidate: message.candidate, sdpMid: typeof message.mid === 'string' ? message.mid : '0' }).catch(() => {});
      } else if (message.type === 'offer' && this.pc && this.sessionId !== null && message.sessionId === this.sessionId && typeof message.sdp === 'string') {
        void this.renegotiate(this.pc, this.sessionId, message.sdp);
      }
    });
    const { width, height, fps, codec, bitrateKbps } = choice;
    status('Starting the app…');
    const video = { width, height, fps, codec, bitrateKbps, hdr: false };
    const offer = await Promise.race([this.sig.request('start-session', { appId, video, audio: { channels: CHANNELS } }, 'offer', CONNECT_TIMEOUT_MS), failed]);
    const sessionId = offer.sessionId;
    const pc = (this.pc = new RTCPeerConnection({ iceServers: [] }));
    this.opened(pc);
    // Trickle ICE: the host gathers candidates for dual-stack and roaming paths and takes
    // ours the same way (`Command::Candidate` in the session actor). Candidates found before
    // the answer are buffered host-side; these keep flowing over the socket as they appear,
    // including across an ICE restart on this same peer connection.
    pc.onicecandidate = (event) => {
      const candidate = event.candidate;
      if (!candidate || this.pc !== pc || this.sig.closed) return;
      try {
        this.sig.send('candidate', { sessionId, candidate: candidate.candidate, mid: candidate.sdpMid ?? '0' });
      } catch {
        // The socket closed as the candidate appeared; the connection watch says why.
      }
    };
    pc.ontrack = (event) => {
      noPlayoutDelay(event.receiver);
      media.addTrack(event.track);
    };
    const ensureLive = () => {
      if (this.pc !== pc || this.sig.closed) {
        throw new SignallingError(this.sig.closed ? closedMessage(this.sig.closeReason) : 'The stream was stopped.');
      }
    };
    status('Connecting…');
    await pc.setRemoteDescription({ type: 'offer', sdp: browserOffer(String(offer.sdp)) });
    ensureLive();
    const answer = await pc.createAnswer();
    ensureLive();
    await pc.setLocalDescription({ type: 'answer', sdp: stereoAnswer(answer.sdp ?? '') });
    ensureLive();
    const offered = offeredAddress(String(offer.sdp));
    const connected = new Promise<void>((resolve) => {
      watchConnection(pc, resolve, (why) => {
        const message = consoleFailure(why, offered);
        // The host's log says only that the page stopped the stream; this says why.
        if (!this.sig.closed) {
          this.sig.send('client-log', { lines: [`connection failed: ${why}, offered ${offered?.address}:${offered?.port}, ${navigator.userAgent}`] });
        }
        fail(new SignallingError(message));
        this.end(message, true);
      });
    });
    this.sessionId = sessionId;
    this.sig.send('answer', { sessionId, sdp: pc.localDescription?.sdp });
    await withTimeout([connected, failed], CONNECT_TIMEOUT_MS, 'The peer connection');
    ensureLive();
    const input = pc.createDataChannel(INPUT_LABEL, INPUT_OPTIONS);
    this.input = input;
    await withTimeout(
      [
        new Promise<void>((resolve, reject) => {
          input.onopen = () => resolve();
          input.onclose = () => reject(new SignallingError('The host closed the input channel.'));
        }),
        failed,
      ],
      10_000,
      'Opening the input channel',
    );
    ensureLive();
    input.onclose = () => this.end('The host closed the input channel.', true);
    status('');
  }

  /** The browser's own numbers for the stream that plays, or null. Asking reaches the browser only, never the host. */
  async stats(): Promise<RTCStatsReport | null> {
    return (await this.pc?.getStats()) ?? null;
  }

  /** Sends one input message; dropped when no stream runs. Motion is coalesced per frame. */
  send(message: InputMessage | null) {
    if (!message || this.input?.readyState !== 'open') return;
    this.moves.push(message);
  }

  private sendNow(message: InputMessage) {
    if (this.input?.readyState !== 'open') return;
    this.held.track(message);
    this.input.send(JSON.stringify(message));
  }

  /** Lets go of every key and button the host holds for this page. */
  releaseAll() {
    for (const message of this.held.releaseAll()) this.send(message);
  }

  /** Ends the stream; the app keeps running on the host. */
  disconnect() {
    if (this.drop() && !this.sig.closed) this.sig.send('stop-session');
  }

  /**
   * Ends the stream and quits the app on the host; resolves once the host says it stopped.
   * Rejects with the host's reason when it did not.
   */
  async quit(): Promise<void> {
    this.drop();
    // stop-host-session ends this connection's stream too.
    let reply = await this.sig.request('stop-host-session', {}, 'host-session-status', QUIT_TIMEOUT_MS);
    while (reply.state !== 'stopped') {
      if (reply.state === 'failed') {
        throw new SignallingError(reply.message ? `The host did not quit the app: ${String(reply.message)}.` : 'The host did not quit the app.');
      }
      reply = await this.sig.expect('host-session-status', QUIT_TIMEOUT_MS, 'stop-host-session');
    }
  }

  /** Stops the stream and closes the socket, when the page goes away. */
  close() {
    this.sig.onclose = null;
    this.disconnect();
    this.sig.close();
  }

  /** Ends the stream or the start in progress on this side; false when there was none. */
  private drop(): boolean {
    const starting = this.abort;
    if (!this.pc && !starting) return false;
    this.abort = null;
    this.releaseAll();
    this.releaseExtra();
    this.teardown();
    starting?.(new SignallingError('The stream was stopped.'));
    return true;
  }

  /** The stream ended without the page asking; `tellHost` when the host may not know yet. */
  private end(reason: string, tellHost: boolean) {
    if (!this.pc && !this.sig.closed) return;
    if (tellHost && !this.sig.closed) this.sig.send('stop-session');
    // The start in progress rejects on its own; the host knows already.
    this.abort = null;
    this.teardown();
    this.onended?.(reason, this.sig.closed);
  }

  /** Answers a host-initiated ICE-restart offer on the live peer connection without tearing down the stream. */
  private renegotiate(pc: RTCPeerConnection, sessionId: unknown, sdp: string): Promise<void> {
    const next = this.renegotiating.then(async () => {
      if (this.pc !== pc || this.sig.closed) return;
      try {
        await pc.setRemoteDescription({ type: 'offer', sdp: browserOffer(sdp) });
        const answer = await pc.createAnswer();
        await pc.setLocalDescription({ type: 'answer', sdp: stereoAnswer(answer.sdp ?? '') });
        if (this.pc === pc && !this.sig.closed) {
          this.sig.send('answer', { sessionId, sdp: pc.localDescription?.sdp });
        }
      } catch (error) {
        if (this.pc === pc && !this.sig.closed) {
          // A restart the browser cannot answer leaves a dead peer connection: say so where
          // the host log reads it, then end the stream so the page rejoins instead of
          // showing a frozen picture over a connection that will never come back.
          const detail = error instanceof Error ? error.message : String(error);
          console.warn('WebRTC ICE restart renegotiation failed:', error);
          try {
            this.sig.send('client-log', { lines: [`ICE restart renegotiation failed: ${detail}`] });
          } catch {
            // The socket closed as the failure surfaced.
          }
          this.end('The connection to the host could not be restored (its ICE restart answer failed). Start the stream again.', true);
        }
      }
    });
    this.renegotiating = next.catch(() => {});
    return next;
  }

  private teardown() {
    this.run = null;
    this.sessionId = null;
    this.held.releaseAll();
    this.moves.clear();
    this.renegotiating = Promise.resolve();
    this.stopListening?.();
    this.stopListening = null;
    if (this.input) {
      this.input.onopen = null;
      this.input.onclose = null;
    }
    this.input?.close();
    this.input = null;
    if (this.control) {
      this.control.onopen = null;
      this.control.onmessage = null;
    }
    this.control = null;
    if (this.pc) {
      this.pc.onicecandidate = null;
      this.pc.ontrack = null;
      this.pc.ondatachannel = null;
    }
    this.pc?.close();
    this.pc = null;
  }
}
