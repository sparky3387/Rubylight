// The PC's toast and tray open /devices?pair=pin and /devices?pair=qr.
// The PIN link also works before the device has sent its request.
export type PairTarget = 'pin' | 'waiting' | 'qr' | 'allow';

export function pairLinkTarget(want: string | null, waiting: number, qr: boolean, off = false): PairTarget | null {
  if (want === 'pin') return off ? 'allow' : waiting > 0 ? 'pin' : 'waiting';
  if (want === 'qr') return !off && qr ? 'qr' : 'allow';
  return null;
}
