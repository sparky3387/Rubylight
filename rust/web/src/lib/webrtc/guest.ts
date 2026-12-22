// The guest page's client (docs/browser-guests.md): its socket at `/guest/signal` sends the
// invite token first, takes the host's offer for the owner's stream and answers it. Picture and
// sound come as in the console's Stream page; what the guest may send follows the invite: a
// view-only guest sends nothing, a controller guest its pads, and with keyboard and mouse also the
// `input` channel. The host checks all of it again.
import { Pads, releasedPad, rumble, type PadMessage, type PadSnapshot } from './gamepad';
import { browserOffer, stereoAnswer } from './client';
import { Held, INPUT_LABEL, INPUT_OPTIONS, MoveQueue, type InputMessage } from './input';
import { guestFailure, offeredAddress, watchConnection } from './reach';

export const GUEST_PROTOCOL = 'rubylight.guest.v1';

export type Permission = 'view' | 'controller' | 'controller-keyboard-mouse';

/** What the host's offer says about the stream the guest joins. */
export type Joined = { name: string; permission: Permission; codec: string; width: number; height: number; fps: number };

/**
 * How a guest's stream ended or why it did not start. `wait`: the link still works and the page
 * joins again by itself (the owner is not streaming yet, or the owner's stream ended); `final`:
 * the link opens nothing any more.
 */
export type Ending = { code: string; message: string; wait: boolean; final: boolean };

export function guestSignalUrl(page: { protocol: string; host: string }): string {
  return `${page.protocol === 'https:' ? 'wss' : 'ws'}://${page.host}/guest/signal`;
}

/** The token in the link's fragment, which never reaches a server log; null when it is not one. */
export function inviteToken(hash: string): string | null {
  const match = /^#?([0-9a-f]{32})$/.exec(hash.trim().toLowerCase());
  return match ? match[1]! : null;
}

export const gamepads = (permission: Permission) => permission !== 'view';
export const keyboardMouse = (permission: Permission) => permission === 'controller-keyboard-mouse';

type Receiver = RTCRtpReceiver & { jitterBufferTarget?: number | null; playoutDelayHint?: number | null };

/** No playout delay: the host sends each frame the moment it exists. */
export function noPlayoutDelay(receiver: Receiver) {
  if ('jitterBufferTarget' in receiver) receiver.jitterBufferTarget = 0;
  if ('playoutDelayHint' in receiver) receiver.playoutDelayHint = 0;
}

/** How long a join may take to reach an offer before it is given up and retried. */
export const JOIN_TIMEOUT_MS = 15_000;
/** How long the `input` channel may take to open once the picture connected. */
export const INPUT_OPEN_TIMEOUT_MS = 10_000;

/** The mimeType a guest offer's codec name decodes with, for the preflight below. */
const CODEC_MIME: Readonly<Record<string, string>> = {
  'H.264': 'video/h264',
  HEVC: 'video/h265',
  AV1: 'video/av1',
};

/**
 * Whether this browser can play a stream of `codec` before any answer is sent: the owner's
 * codec is offered to guests without negotiation, and the host refuses a changed one, so a
 * browser that cannot decode it says so at once instead of failing on the answer. When the
 * browser cannot list its codecs (`null`/`undefined`) the stream is attempted and the
 * negotiation decides, as before. An H.264 entry counts only with the profile the host
 * offers (`42e0…`), matching `receivableCodecs` in the console client.
 */
export function guestCodecSupported(
  codec: string,
  capabilities: RTCRtpCapabilities | null | undefined = safeVideoCapabilities(),
): boolean {
  if (!capabilities) return true;
  const mime = CODEC_MIME[codec];
  if (!mime) return false;
  return (capabilities.codecs ?? []).some((c) => {
    if (c.mimeType.toLowerCase() !== mime) return false;
    if (mime !== 'video/h264') return true;
    const fmtp = (c as { sdpFmtpLine?: string }).sdpFmtpLine?.toLowerCase();
    const profile = fmtp ? /profile-level-id=([0-9a-f]{6})/.exec(fmtp)?.[1] : undefined;
    return !profile || profile.startsWith('42e0');
  });
}

function safeVideoCapabilities(): RTCRtpCapabilities | null {
  try {
    const receiver = (globalThis as { RTCRtpReceiver?: { getCapabilities?: (kind: string) => RTCRtpCapabilities | null } }).RTCRtpReceiver;
    return receiver?.getCapabilities?.('video') ?? null;
  } catch {
    return null;
  }
}

/** The ending a guest sees when its browser cannot decode the owner's codec. */
export function unsupportedCodecEnding(codec: string): Ending {
  return {
    code: 'unsupported-codec',
    message: `This browser cannot play the host's ${codec} stream. Ask the host to switch the stream to H.264, then join again.`,
    wait: false,
    final: false,
  };
}

const LOST = guestFailure('lost', null);
const REFUSED = 'The host refused this page’s connection.';
/** What the host says of a link that opens nothing; its guest port answers 404 once no link works. */
const INVALID_LINK = 'This invite link does not work: it expired, the host withdrew it, or it was copied incompletely.';

/** The status the guest page's own address answers with now. */
type Probe = () => Promise<number>;
const pageStatus: Probe = () => fetch(location.pathname, { method: 'HEAD', cache: 'no-store' }).then((response) => response.status);

/** The host's `error` or `ended` message as the page shows it. */
export function ending(message: { type?: unknown; code?: unknown; reason?: unknown; message?: unknown }): Ending {
  const code = String((message.type === 'ended' ? message.reason : message.code) ?? 'connection-lost');
  const text = typeof message.message === 'string' && message.message ? message.message : LOST;
  // A lost connection also waits: the page rejoins with backoff while the token still works
  // (the host answers a dead token with `invalid-link`, which is final and stops the loop).
  return {
    code,
    message: text,
    wait: code === 'not-streaming' || code === 'ended' || code === 'connection-lost' || code === 'timeout',
    final: code === 'invalid-link' || code === 'revoked',
  };
}

type Socket = Pick<WebSocket, 'send' | 'close' | 'protocol'> & {
  onopen: ((event: Event) => void) | null;
  onclose: ((event: CloseEvent) => void) | null;
  onerror: ((event: Event) => void) | null;
  onmessage: ((event: MessageEvent) => void) | null;
};
type SocketFactory = (url: string, protocols: string[]) => Socket;

/** One guest's socket and stream. */
export class GuestStream {
  joined: Joined | null = null;
  /** Called once, when the stream ended or never started. */
  onended: ((ending: Ending) => void) | null = null;
  /** Binary host cursor frames (`0x5541` shapes, `0x5542` positions) fanned out from the owner's stream. */
  oncursor: ((data: ArrayBuffer) => void) | null = null;
  private pc: RTCPeerConnection | null = null;
  private renegotiating: Promise<void> = Promise.resolve();
  private input: RTCDataChannel | null = null;
  private control: RTCDataChannel | null = null;
  private pad: RTCDataChannel | null = null;
  private held = new Held();
  private pads = new Pads();
  private moves = new MoveQueue(
    (message) => this.sendNow(message),
    () => this.input?.bufferedAmount ?? 0,
  );
  private joinTimer: ReturnType<typeof setTimeout> | undefined;
  private inputTimer: ReturnType<typeof setTimeout> | undefined;
  private over = false;

  private constructor(private ws: Socket) {}

  /**
   * Opens the socket and joins with `token`; plays the stream in `media` once the host offers
   * it. `onstreaming` runs when the picture connected. A socket that never opened asks `probe`
   * why, since a browser does not say: a 404 means no link works on the host any more.
   */
  static join(
    token: string,
    name: string,
    media: MediaStream,
    onstreaming: (stream: GuestStream) => void,
    url = guestSignalUrl(location),
    open: SocketFactory = (u, p) => new WebSocket(u, p),
    probe: Probe = pageStatus,
  ): GuestStream {
    const stream = new GuestStream(open(url, [GUEST_PROTOCOL]));
    const ws = stream.ws;
    let opened = false;
    ws.onopen = () => {
      opened = true;
      if (ws.protocol !== GUEST_PROTOCOL) {
        stream.end({ code: 'protocol', message: `The host answered with the subprotocol "${ws.protocol}", not ${GUEST_PROTOCOL}.`, wait: false, final: false });
        return;
      }
      ws.send(JSON.stringify({ type: 'join', token, name }));
    };
    let refused = false;
    const notOpened = () => {
      if (refused) return;
      refused = true;
      const end = (status?: number) =>
        stream.end(
          status === 404
            ? { code: 'invalid-link', message: INVALID_LINK, wait: false, final: true }
            : { code: 'refused', message: REFUSED, wait: false, final: false },
        );
      probe().then(end, () => end());
    };
    ws.onerror = () => {
      if (!opened) notOpened();
    };
    ws.onclose = () => (opened ? stream.end(ending({})) : notOpened());
    ws.onmessage = (event) => {
      let message: Record<string, unknown>;
      try {
        message = JSON.parse(String(event.data)) as Record<string, unknown>;
      } catch {
        return;
      }
      if (message.type === 'offer') {
        clearTimeout(stream.joinTimer);
        if (stream.pc) {
          void stream.renegotiate(String(message.sdp ?? ''));
        } else {
          stream.answer(message, media).catch((error: unknown) => {
            stream.end({ code: 'browser', message: `This browser could not play the stream: ${error instanceof Error ? error.message : String(error)}`, wait: false, final: false });
          });
        }
      } else if (message.type === 'streaming') {
        void stream.streaming().then(
          () => !stream.over && onstreaming(stream),
          () => stream.end({ code: 'input', message: 'The host closed the input channel.', wait: false, final: false }),
        );
      } else if (message.type === 'error' || message.type === 'ended') {
        stream.end(ending(message));
      }
    };
    // A socket that never opens (or opens and hears nothing) is given up on: the same probe
    // mapping as a refused socket says why, and an opened-but-silent socket ends as a timeout
    // the page retries with backoff while the token still works.
    stream.joinTimer = setTimeout(() => {
      if (stream.over) return;
      if (!opened) {
        ws.onopen = ws.onmessage = ws.onerror = ws.onclose = null;
        ws.close();
        notOpened();
      } else {
        stream.end({ code: 'timeout', message: 'The host did not send its stream in time. Check your network and join again.', wait: true, final: false });
      }
    }, JOIN_TIMEOUT_MS);
    return stream;
  }

  private async answer(offer: Record<string, unknown>, media: MediaStream) {
    const permission = String(offer.permission) as Permission;
    this.joined = {
      name: String(offer.name ?? ''),
      permission,
      codec: String(offer.codec ?? ''),
      width: Number(offer.width) || 0,
      height: Number(offer.height) || 0,
      fps: Number(offer.fps) || 0,
    };
    // Preflight before answering: the owner's codec comes without negotiation, so a browser
    // that cannot decode it ends here with the codec named instead of a refused answer.
    if (!guestCodecSupported(this.joined.codec)) {
      this.end(unsupportedCodecEnding(this.joined.codec));
      return;
    }
    const pc = (this.pc = new RTCPeerConnection({ iceServers: [] }));
    // Trickle ICE: candidates go over the socket as they appear (the host buffers the ones
    // that beat its answer), and keep flowing across an ICE restart on this connection.
    pc.onicecandidate = (event) => {
      const candidate = event.candidate;
      if (!candidate || this.over) return;
      try {
        this.ws.send(JSON.stringify({ type: 'candidate', candidate: candidate.candidate }));
      } catch {
        // The socket is gone; the close handler says so.
      }
    };
    pc.ontrack = (event) => {
      noPlayoutDelay(event.receiver);
      media.addTrack(event.track);
    };
    pc.ondatachannel = (event) => {
      if (event.channel.label === 'control') {
        this.control = event.channel;
        event.channel.binaryType = 'arraybuffer';
        event.channel.onmessage = (message) => {
          if (typeof message.data === 'string') {
            rumble(message.data);
          } else if (message.data instanceof ArrayBuffer) {
            this.oncursor?.(message.data);
          } else if (ArrayBuffer.isView(message.data)) {
            const view = message.data;
            this.oncursor?.(view.buffer.slice(view.byteOffset, view.byteOffset + view.byteLength) as ArrayBuffer);
          } else if (typeof Blob !== 'undefined' && message.data instanceof Blob) {
            void message.data
              .arrayBuffer()
              .then((buf) => {
                if (!this.over) this.oncursor?.(buf);
              })
              .catch(() => {});
          }
        };
      } else if (event.channel.label === 'gamepad') this.pad = event.channel;
    };
    await pc.setRemoteDescription({ type: 'offer', sdp: browserOffer(String(offer.sdp)) });
    const answer = await pc.createAnswer();
    await pc.setLocalDescription({ type: 'answer', sdp: stereoAnswer(answer.sdp ?? '') });
    if (this.over) return;
    const offered = offeredAddress(String(offer.sdp));
    watchConnection(pc, () => {}, (why) => this.end({ code: 'connection-lost', message: guestFailure(why, offered), wait: true, final: false }));
    this.ws.send(JSON.stringify({ type: 'answer', sdp: pc.localDescription?.sdp }));
  }

  /** The picture connected: open the `input` channel when the invite allows keyboard and mouse. */
  private async streaming() {
    clearTimeout(this.joinTimer);
    if (this.input || this.over || !this.pc || !this.joined || !keyboardMouse(this.joined.permission)) return;
    const input = this.pc.createDataChannel(INPUT_LABEL, INPUT_OPTIONS);
    this.input = input;
    await new Promise<void>((resolve, reject) => {
      clearTimeout(this.inputTimer);
      this.inputTimer = setTimeout(() => reject(new Error('input channel did not open in time')), INPUT_OPEN_TIMEOUT_MS);
      input.onopen = () => {
        clearTimeout(this.inputTimer);
        this.inputTimer = undefined;
        resolve();
      };
      input.onclose = () => {
        clearTimeout(this.inputTimer);
        this.inputTimer = undefined;
        reject(new Error('closed'));
      };
    });
    if (this.over || this.input !== input) return;
    input.onclose = () => this.end({ code: 'input', message: 'The host closed the input channel.', wait: false, final: false });
  }

  /** The browser's own WebRTC statistics for the live stream, or null when idle. */
  async stats(): Promise<RTCStatsReport | null> {
    if (!this.pc || this.over) return null;
    try {
      return await this.pc.getStats();
    } catch {
      return null;
    }
  }

  /** Keyboard and mouse, when the invite allows them; dropped otherwise. Motion is coalesced. */
  send(message: InputMessage | null) {
    if (!message || this.input?.readyState !== 'open') return;
    this.moves.push(message);
  }

  private sendNow(message: InputMessage) {
    if (this.input?.readyState !== 'open') return;
    this.held.track(message);
    this.input.send(JSON.stringify(message));
  }

  releaseAll() {
    for (const message of this.held.releaseAll()) this.send(message);
  }

  /** Sends what changed on this browser's pads, when the invite allows them; `idle` sends them released. */
  pollPads(pads: readonly (PadSnapshot | null)[], now: number, idle = false) {
    if (!this.joined || !gamepads(this.joined.permission) || this.control?.readyState !== 'open' || this.pad?.readyState !== 'open') return;
    const input = idle ? pads.map((pad) => pad && releasedPad(pad)) : pads;
    const { control, gamepad } = this.pads.poll(input, now);
    for (const message of control) this.control.send(JSON.stringify(message));
    for (const message of gamepad) this.pad.send(JSON.stringify(message));
  }

  /** Leaves the owner's stream; the page says nothing more. */
  leave() {
    if (this.over) return;
    this.releaseAll();
    this.unplug();
    try {
      this.ws.send(JSON.stringify({ type: 'leave' }));
    } catch {
      // The socket is gone already.
    }
    this.onended = null;
    this.end(ending({}));
  }

  private unplug() {
    if (this.control?.readyState !== 'open') return;
    for (const message of this.pads.release() as PadMessage[]) this.control.send(JSON.stringify(message));
  }

  /** Answers a host-initiated ICE-restart offer on the live guest peer connection. */
  private renegotiate(sdp: string): Promise<void> {
    const pc = this.pc;
    if (!pc || this.over || !sdp) return Promise.resolve();
    const next = this.renegotiating.then(async () => {
      if (this.pc !== pc || this.over) return;
      try {
        await pc.setRemoteDescription({ type: 'offer', sdp: browserOffer(sdp) });
        const answer = await pc.createAnswer();
        await pc.setLocalDescription({ type: 'answer', sdp: stereoAnswer(answer.sdp ?? '') });
        if (this.pc === pc && !this.over) {
          this.ws.send(JSON.stringify({ type: 'answer', sdp: pc.localDescription?.sdp }));
        }
      } catch (error) {
        if (this.pc === pc && !this.over) {
          // The restart is unanswerable: end as a lost connection the page rejoins (with
          // backoff, while the token works) instead of freezing on a dead peer connection.
          const detail = error instanceof Error ? error.message : String(error);
          console.warn('Guest WebRTC ICE restart renegotiation failed:', error);
          this.end({
            code: 'connection-lost',
            message: `The connection to the host could not be restored (its ICE restart answer failed: ${detail}). Check your network — this page joins again.`,
            wait: true,
            final: false,
          });
        }
      }
    });
    this.renegotiating = next.catch(() => {});
    return next;
  }

  private end(why: Ending) {
    if (this.over) return;
    this.over = true;
    clearTimeout(this.joinTimer);
    clearTimeout(this.inputTimer);
    this.inputTimer = undefined;
    this.held.releaseAll();
    this.moves.clear();
    this.renegotiating = Promise.resolve();
    this.ws.onopen = this.ws.onmessage = this.ws.onerror = this.ws.onclose = null;
    this.ws.close();
    if (this.input) {
      this.input.onopen = null;
      this.input.onclose = null;
    }
    this.input?.close?.();
    if (this.pc) {
      this.pc.onicecandidate = null;
      this.pc.ontrack = null;
      this.pc.ondatachannel = null;
    }
    this.pc?.close();
    this.pc = this.input = this.control = this.pad = null;
    this.onended?.(why);
  }
}
