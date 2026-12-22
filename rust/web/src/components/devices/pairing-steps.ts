// The pairing flow's three steps and the one sentence that says what to do now. The step follows
// what the host reports: a PIN request that waits, a device that just paired. Nothing is timed.

export type PairingStage = 'code' | 'confirm' | 'ready';

export interface PairingFacts {
  /** The device that paired while the panel was open. */
  welcome?: string | null;
  /** Names of the devices whose PIN request waits. */
  pending?: string[];
  /** A submitted PIN is still awaiting a result from the device. */
  sent?: boolean;
  /** Pairing is turned off on this PC. */
  off?: boolean;
  /** A QR code shows (Nightjar scans it). */
  qr?: boolean;
}

/** Where the flow stands. */
export function pairingStage({ welcome, pending = [], sent = false, off = false }: PairingFacts): PairingStage {
  if (welcome) return 'ready';
  return !off && (pending.length > 0 || sent) ? 'confirm' : 'code';
}

export interface PairingStep {
  id: PairingStage;
  title: string;
  state: 'done' | 'now' | 'next';
}

const TITLES: [PairingStage, string][] = [['code', 'Start pairing'], ['confirm', 'Confirm device'], ['ready', 'Paired']];

/**
 * The rail: every step before the current one is done. Once a device is ready, all are. While
 * pairing is off no code shows, so no step is the current one.
 */
export function pairingSteps(stage: PairingStage, off = false): PairingStep[] {
  const at = off && stage === 'code' ? -1 : TITLES.findIndex(([id]) => id === stage);
  return TITLES.map(([id, title], index) => ({
    id,
    title,
    state: index < at || stage === 'ready' ? 'done' : index === at ? 'now' : 'next',
  }));
}

/** One plain sentence for the current step. */
export function pairingLead(facts: PairingFacts): string {
  const stage = pairingStage(facts);
  if (stage === 'ready') return `${facts.welcome} is paired.`;
  if (stage === 'confirm') {
    const pending = facts.pending ?? [];
    if (!pending.length) return 'Check the result on your device. It will appear here once it pairs.';
    // Keep device-supplied names with their source addresses in the requests.
    return pending.length === 1
      ? 'Check the request below. Enter the four-digit PIN only if you recognize the device.'
      : `${pending.length} devices are waiting. Enter a PIN only for a device you recognize.`;
  }
  if (facts.off) return 'Pairing is off, so no new device can join. Devices already paired keep working.';
  return facts.qr
    ? 'In Nightjar, scan the QR code or choose this PC to get a PIN. Moonlight and Artemis also use a PIN.'
    : 'Choose this PC in Nightjar, Moonlight or Artemis to get a PIN.';
}
