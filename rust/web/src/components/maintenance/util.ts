import { errorMessage } from '../../lib/errors';

export { errorMessage as reason };

export function sleep(ms: number): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, ms));
}

/** An RFC 3339 time from the host in local form; unparsable values are shown as they are. */
export function localTime(value: string): string {
  const time = Date.parse(value);
  return Number.isNaN(time) ? value : new Date(time).toLocaleString();
}
