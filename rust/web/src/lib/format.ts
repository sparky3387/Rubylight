// Formatting shared by the pages.

export function duration(seconds: number): string {
  if (seconds < 60) return `${Math.floor(seconds)} s`;
  const minutes = Math.floor(seconds / 60);
  if (minutes < 60) return `${minutes} min`;
  const hours = Math.floor(minutes / 60);
  return `${hours} h ${minutes % 60} min`;
}

/** Where a pairing request came from, as the host's tray says it: loopback is this PC, which for a
 * device elsewhere means a tunnel or proxy on it; an internet play tunnel's range is the internet. */
export function pairingSource(address: string): string {
  // Play over the internet connects each device from its own 127.77.x.y or 127.78.x.y.
  if (address.startsWith('127.77.') || address.startsWith('127.78.')) return 'a device over the internet';
  return address === '::1' || address.startsWith('127.') ? 'this PC (a tunnel or proxy)' : address;
}

export function bytes(value: number): string {
  if (value < 1024) return `${value} B`;
  if (value < 1024 ** 2) return `${(value / 1024).toFixed(1)} KB`;
  if (value < 1024 ** 3) return `${(value / 1024 ** 2).toFixed(1)} MB`;
  return `${(value / 1024 ** 3).toFixed(2)} GB`;
}

export function ms(value: number): string {
  return `${value.toFixed(value < 10 ? 1 : 0)} ms`;
}

/** Unix seconds as a local date and time. */
export function when(unix: number): string {
  if (!unix) return 'never';
  return new Date(unix * 1000).toLocaleString();
}

/** "3 min ago" for recent times, otherwise the date. */
export function ago(unix: number): string {
  const seconds = Date.now() / 1000 - unix;
  if (seconds < 90) return 'just now';
  if (seconds < 3600) return `${Math.round(seconds / 60)} min ago`;
  if (seconds < 86400) return `${Math.round(seconds / 3600)} h ago`;
  return new Date(unix * 1000).toLocaleDateString();
}

let polling = 0;

/**
 * Whether a request starting now comes from a `poll` task. Such requests carry
 * `X-Rubylight-Poll: 1`, so a page left open doesn't keep the PC awake (sleep
 * after idle). Only requests a task starts before its first `await` count.
 */
export function polled(): boolean {
  return polling > 0;
}

/** Run `task` as a poll: for a page's own timer outside `poll`. */
export function marked<T>(task: () => T): T {
  polling++;
  try {
    return task();
  } finally {
    polling--;
  }
}

/**
 * Poll `task` every `interval` ms while the page is visible; returns a stop function.
 * A task that throws is reported to `onError` when given, so the page can show a
 * "couldn't refresh" state instead of silently keeping stale data; without it the
 * error is swallowed as before (most tasks carry their own error state).
 */
export function poll(task: () => Promise<unknown> | void, interval: number, onError?: (error: unknown) => void): () => void {
  let timer: ReturnType<typeof setTimeout> | undefined;
  let stopped = false;
  const run = async () => {
    if (stopped) return;
    if (document.visibilityState === 'visible') {
      try {
        await marked(task);
      } catch (error) {
        // The page shows its own error state; onError lets it say so out loud.
        try {
          onError?.(error);
        } catch {
          // A broken error handler must not stop the poll.
        }
      }
    }
    if (!stopped) timer = setTimeout(run, interval);
  };
  void run();
  return () => {
    stopped = true;
    if (timer !== undefined) {
      clearTimeout(timer);
      timer = undefined;
    }
  };
}
