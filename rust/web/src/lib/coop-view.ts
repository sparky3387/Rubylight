import { PERM, type Client, type CoopEnd, type CoopGame, type CoopInstall, type CoopSession, type CoopSessions, type CoopStatus } from './api';
import { neutral } from './neutral';

/**
 * What the game page's Play together panel shows for one app, from `GET /api/coop`. Pure, so every
 * state is checked from fixtures (CoopView.test.mjs) without a host.
 *
 * The three states of the brief: `setup` (co-op isn't set up), `handler` (no handler for this game, or
 * the game not added in Nucleus Co-op yet) and `ready`. Around them: `hidden` (the app starts nothing,
 * or the host is older), `unavailable` (this PC can't run co-op: setting it up would be for nothing),
 * `launcher` (a launcher's link starts the app, so no handler can match it), `failed` (the folder chosen
 * can't run Nucleus Co-op, and why), `broken` (the handlers didn't load), `taken` (another app of the same
 * name already lists the co-op entry, so the library shows this one's nowhere), `anti_cheat` (the game
 * ships anti-cheat, so neither co-op nor background streams hook it) and `refused` (Rubylight's own handler
 * never starts it: a game on a network share, Windows' own program, a missing .exe, a game that needs
 * administrator rights on an account Windows doesn't elevate), shown alike. `handler` and `ready` also say
 * how a background stream runs: as the signed-in user or as administrator. On an account Windows doesn't
 * elevate, `ready` says instead that the game's handler can't run there, for co-op or alone, and
 * `handler` says why Open Nucleus Co-op on this PC is refused before it is pressed: each one sentence
 * with what the user can do.
 */
export type PlayTogetherView =
  | { kind: 'hidden' }
  | { kind: 'unavailable'; reason: string }
  | { kind: 'launcher'; text: string }
  | { kind: 'setup'; text: string }
  | { kind: 'failed'; title: string; error: string }
  | { kind: 'broken'; error: string }
  | { kind: 'checking' }
  | { kind: 'handler'; added: boolean; text: string; steps: string; runs: string | null; openRefusal: string | null }
  | { kind: 'taken'; reason: string }
  | { kind: 'anti_cheat'; reason: string }
  | { kind: 'ready'; players: string; entry: string; start: string; runs: string | null; refusal: string | null };

/** Megabytes as the release page counts them, kept on one line. */
export function megabytes(bytes: number): string {
  return `${Math.round(bytes / 1_000_000)}\u00a0MB`;
}

/** The host's reasons are clauses; the panel shows them as sentences, with the co-op helper unnamed. */
export function sentence(text: string): string {
  const said = neutral(text);
  return /[.!?…]$/.test(said) ? said : `${said}.`;
}

/**
 * The release the user downloads from its page and unpacks: Rubylight downloads nothing. The host names it
 * (`nucleus::install::RELEASE_PAGE`); these are the same for a host that doesn't.
 */
export function nucleusRelease(status: CoopStatus): { version: string; page: string } {
  const release = status.install.release;
  return release?.page
    ? { version: release.version, page: release.page }
    : { version: '2.4.2', page: 'https://github.com/SplitScreen-Me/splitscreenme-nucleus/releases/tag/v2.4.2' };
}

/**
 * Where to unpack it: Nucleus Co-op runs elevated, so the host runs it only from a folder that just
 * administrators may change, which a folder under Program Files is.
 */
export const UNPACK_WHERE = 'Unpacked in a folder under C:\\Program Files, which only administrators can change.';

/** Why the folder chosen can't run Nucleus Co-op, as a title; the host's reason says more. */
export function folderTitle(problem: CoopInstall['problem']): string {
  switch (problem) {
    case 'missing':
      return 'The co-op helper isn’t in the folder chosen';
    case 'version':
      return 'The folder chosen holds another version of the co-op helper';
    case 'untrusted':
      return 'Rubylight won’t run the co-op helper from the folder chosen';
    case 'blocked':
      return 'Windows still blocks the folder chosen';
    default:
      return 'The co-op helper can’t run';
  }
}

/**
 * The title over the host's reason when choosing or forgetting a folder was refused: 409 while a co-op
 * session runs, the folder's own check (or a `#` in its path) otherwise.
 */
export function refusalTitle(status: number | undefined, forgetting: boolean): string {
  if (status === 409) return 'The co-op helper is in use';
  return forgetting ? 'The folder wasn’t forgotten' : 'This folder can’t run the co-op helper';
}

/** Games are added in a copy of Nucleus Co-op; another copy starts without them. */
export const EARLIER_COPY_GAMES = 'Games added in the earlier copy stay in it; this folder starts without them.';

/** The copy an earlier Rubylight installed runs: none chosen yet, or the one chosen isn't the pinned release. */
export function earlierCopyRuns(install: CoopInstall): boolean {
  return install.state === 'installed' || Boolean(install.notice);
}

/** A background stream run elevated: every hub handler, and Rubylight's own for a game that needs it. */
export const RUNS_ELEVATED = 'A background stream runs it as administrator.';

/** A background stream run as the signed-in user: Rubylight's own handler for a game that needs nothing more. */
export const RUNS_AS_USER = 'A background stream runs it without administrator rights.';

/**
 * How a background stream of the game runs, from the host's `runs`. The console doesn't walk the game's
 * folder; the launch does, and elevates if the signed-in user can't change it. Null when the host
 * doesn't say (an older host, a Steam link checked at launch).
 */
export function runsText(game: CoopGame): string | null {
  if (game.runs === 'user') return RUNS_AS_USER;
  return game.runs === 'elevated' ? RUNS_ELEVATED : null;
}

/**
 * Why an account Windows doesn't elevate has no administrator rights, and what to do or what still works: the
 * host's words (`Account::no_elevation`). An administrator under Windows' Administrator protection gains
 * nothing by signing in as one, and Rubylight never asks anyone to turn a Windows security feature off.
 */
const STILL_RUNS = 'games Rubylight adds itself still stream if they need no administrator rights';
export const NO_ELEVATION = {
  standard: 'Windows doesn’t give this account any: sign in to Windows on this PC as an administrator',
  game: `Windows’ Administrator protection keeps them from Rubylight, so the co-op helper can’t run this game on this PC; ${STILL_RUNS}`,
  open: `Windows’ Administrator protection keeps them from Rubylight, so the co-op helper can’t open on this PC; ${STILL_RUNS}`,
};

/** Why Open Nucleus Co-op on this PC can't work on an account Windows doesn't elevate, and what to do. */
export function openRefused(status: CoopStatus): string {
  const why = status.admin_protection === true ? NO_ELEVATION.open : NO_ELEVATION.standard;
  return `The co-op helper needs administrator rights, and ${why}.`;
}

/** Why a game with its hub handler added can't start on an account Windows doesn't elevate, and what to do. */
export function handlerRefused(name: string, status: CoopStatus): string {
  const why = status.admin_protection === true ? NO_ELEVATION.game : NO_ELEVATION.standard;
  return `${name}’s handler needs administrator rights, and ${why}.`;
}

export function gameOf(status: CoopStatus, app: string): CoopGame | undefined {
  return status.games?.find((game) => game.app === app);
}

/** Older hosts reported an automatic helper decision. Require the owner's explicit selection too. */
export function helperForBackground(status: CoopStatus | null): boolean {
  return status?.mode?.mode === 'nucleus' && status.mode.setting?.trim().toLowerCase() === 'coop_helper';
}

export function playTogether(status: CoopStatus, app: string): PlayTogetherView {
  const helper = helperForBackground(status);
  const game = gameOf(status, app);
  // An older host lists no games; an app without an .exe has no co-op.
  if (!game || game.status === 'no_executable') return { kind: 'hidden' };
  if (!status.available) {
    return { kind: 'unavailable', reason: sentence(status.reason ?? 'The co-op helper can’t run on this PC') };
  }
  if (game.status === 'launcher') {
    return {
      kind: 'launcher',
      text: `Co-op finds a game by its .exe, and ${game.name} starts through a launcher. To play it together, set the command above to the game’s .exe.`,
    };
  }
  switch (status.install.state) {
    case 'missing':
      return {
        kind: 'setup',
        text: helper
          ? 'Play this game together, or play it while someone uses this PC.'
          : 'Set up the co-op helper to play this game together.',
      };
    case 'failed':
      return {
        kind: 'failed',
        title: folderTitle(status.install.problem),
        error: sentence(status.install.error ?? 'The co-op helper’s folder could not be checked'),
      };
  }
  if (status.catalog_error) return { kind: 'broken', error: neutral(status.catalog_error) };
  const name = game.name;
  // The host refuses Open Nucleus Co-op on this PC; older hosts don't say.
  const openRefusal = status.elevates === false && status.open_refusal ? openRefused(status) : null;
  switch (game.status) {
    case 'ready': {
      const players = game.players ?? 1;
      // The host refuses the game's handler on an account Windows doesn't elevate; older hosts don't say.
      const refusal = status.elevates === false && game.reason ? handlerRefused(name, status) : null;
      return {
        kind: 'ready',
        players: `Up to ${players} ${players === 1 ? 'player' : 'players'}.`,
        entry: game.entry,
        start: `Start “${game.entry}” from Nightjar or Moonlight. Each device that starts it next joins as the next player.`,
        // The hub handler runs it, and a hub handler always runs elevated.
        runs: refusal || !helper ? null : RUNS_ELEVATED,
        refusal,
      };
    }
    case 'taken':
      return { kind: 'taken', reason: sentence(game.reason ?? `Another app already lists as “${game.entry}”: rename one of them`) };
    case 'anti_cheat':
      return {
        kind: 'anti_cheat',
        reason: sentence(game.reason ?? `${name} uses anti-cheat, and Rubylight never hooks a game with anti-cheat`),
      };
    case 'refused':
      return {
        kind: 'anti_cheat',
        reason: sentence(game.reason ?? `Rubylight can’t start ${name} in the background`),
      };
    case 'no_handler':
      return {
        kind: 'handler',
        added: false,
        text: helper
          ? `${name} streams in the background without a handler. To play it together, the co-op helper needs one.`
          : `To play ${name} together, the co-op helper needs a handler.`,
        steps: `The co-op helper opens on the PC’s screen. There, search its handler hub for ${name}, download the handler, then add the game. This panel moves on by itself.`,
        runs: helper ? runsText(game) : null,
        openRefusal,
      };
    case 'not_added':
      return {
        kind: 'handler',
        added: true,
        text: `The co-op helper has a handler for ${name}, but the game isn’t added yet.`,
        steps: `The co-op helper opens on the PC’s screen. There, add ${name} once, choosing the .exe this app starts. This panel moves on by itself.`,
        runs: helper ? runsText(game) : null,
        openRefusal,
      };
    default:
      return { kind: 'checking' };
  }
}

/** The panel polls while something changes on its own: a handler being added on the PC. */
export function pollsView(view: PlayTogetherView): boolean {
  return view.kind === 'handler' || view.kind === 'checking';
}

/** The limits, said where co-op is ready. */
export const COOP_LIMITS = 'Controllers only: keyboard and mouse don’t reach the game. A paired device that can play games joins unless “Can join co-op games” is off on its page under Devices.';

// ---------- Home: one card per live co-op game ----------

/** "Can join co-op games" as stored: true, false, or null when the device never set it. */
export function storedCoopJoin(value: unknown): boolean | null {
  if (value === undefined || value === null) return null;
  // As the host reads it (coop::may_join): true and "true" join, anything else set keeps the device out.
  return value === true || value === 'true';
}

/**
 * Whether a device may join co-op games, as the host decides: joining is a launch of the co-op entry,
 * so it needs Launch apps; never set, it follows Launch apps, and set to false it keeps the device out.
 */
export function joinsCoop(perm: number, stored: unknown): boolean {
  return (perm & PERM.LAUNCH_APPS) !== 0 && (storedCoopJoin(stored) ?? true);
}

/** The library entry a co-op game starts from (the host's `nucleus::ENTRY_SUFFIX`). */
export function entryName(title: string): string {
  return `${title} (Co-op)`;
}

/** The co-op games running now: the ones Home invites players to. */
export function liveCoop(status: CoopSessions | null): CoopSession[] {
  return (status?.sessions ?? []).filter((session) => session.kind === 'coop' && session.phase !== 'ended');
}

/**
 * Home's cards: each running co-op game, and each background stream (one device's own game while
 * someone uses the PC), which only offers End.
 */
export function homeSessions(status: CoopSessions | null): CoopSession[] {
  return (status?.sessions ?? []).filter((session) => session.phase !== 'ended');
}

/** The session that ended last, while the host still lists it (a minute): Home says why it ended. */
export function lastEnded(status: CoopSessions | null): CoopSession | null {
  const ended = (status?.sessions ?? []).filter((session) => session.phase === 'ended' && session.end);
  return ended.reduce<CoopSession | null>((last, session) => (!last || session.id > last.id ? session : last), null);
}

const endings: Record<CoopEnd['reason'], string> = {
  ended: 'It was ended from this console or by the host.',
  empty: 'Every player left and none came back in time.',
  crashed: 'A game instance or the co-op helper exited',
  failed: 'The co-op helper did not start the game',
};

/** Why a session ended, with what stopped when the host says. A newer reason still shows. */
export function endText(end: CoopEnd): string {
  const why = endings[end.reason] ?? `It ended (${end.reason}).`;
  return end.detail ? sentence(`${why.replace(/\.$/, '')}: ${end.detail}`) : sentence(why);
}

/** The ended banner's title: "Co-op in Portal 2 ended" or "The background stream of Portal 2 ended". */
export function endedTitle(session: CoopSession): string {
  return session.kind === 'background' ? `The background stream of ${session.title} ended` : `Co-op in ${session.title} ended`;
}

/** The ended banner's tone: a crash or a failed start is a problem, the rest is news. */
export function endedTone(end: CoopEnd | null): 'danger' | 'info' {
  return end?.reason === 'crashed' || end?.reason === 'failed' ? 'danger' : 'info';
}

/** Minutes and seconds, as a countdown reads: 1:05, 0:09. */
export function clock(seconds: number): string {
  const whole = Math.max(0, Math.ceil(seconds));
  return `${Math.floor(whole / 60)}:${String(whole % 60).padStart(2, '0')}`;
}

export interface Seat {
  slot: number;
  /** "Player 1": the number Nucleus Co-op and the controller show. */
  label: string;
  /** The device's name; null for a free slot. */
  name: string | null;
  device: string | null;
  /** While the device's stream is gone: how long it keeps the slot. */
  away: string | null;
  /** The same without "Away, ", beside the card's Away badge: "keeps the slot for 1:24". */
  keeps: string | null;
}

/**
 * Each slot of a session, seated or free. An away device keeps its slot for the host's 120 s grace;
 * `elapsed` seconds since the session was read count it down between polls.
 */
export function seats(session: CoopSession, elapsed = 0): Seat[] {
  return session.players.map((player) => {
    const keeps = !player.device || !player.away
      ? null
      : typeof player.rejoin_in === 'number'
        ? `keeps the slot for ${clock(player.rejoin_in - elapsed)}`
        : 'keeps the slot for 2 minutes';
    return {
      slot: player.slot,
      label: `Player ${player.slot + 1}`,
      name: player.device ? (player.name ?? 'Unnamed device') : null,
      device: player.device,
      away: keeps && `Away, ${keeps}`,
      keeps,
    };
  });
}

/** "2 of 4 players · 2 free slots". */
export function headcount(session: CoopSession): string {
  const seated = session.players.filter((player) => player.device).length;
  const free = session.players.length - seated;
  const slots = free === 0 ? 'no free slot' : free === 1 ? '1 free slot' : `${free} free slots`;
  return `${seated} of ${session.players.length} ${session.players.length === 1 ? 'player' : 'players'} · ${slots}`;
}

export interface Invitee {
  uuid: string;
  name: string;
  /** Already allowed: it only has to start the game. */
  canJoin: boolean;
}

/**
 * Paired devices that could take a free slot: on, allowed to launch apps (a watch-only device can't
 * start the co-op entry), not seated in this game (an away device keeps its slot and comes back
 * by itself) and not removed from it (the host refuses its return). Empty while the game has no free slot.
 */
export function invitees(session: CoopSession, clients: Client[]): Invitee[] {
  if (!session.players.some((player) => !player.device)) return [];
  const seated = new Set(session.players.flatMap((player) => (player.device ? [player.device] : [])));
  const removed = new Set(session.kicked ?? []);
  return clients
    .filter(
      (client) =>
        client.enabled !== false &&
        ((client.perm ?? 0) & PERM.LAUNCH_APPS) !== 0 &&
        !seated.has(client.uuid) &&
        !removed.has(client.uuid),
    )
    .map((client) => ({ uuid: client.uuid, name: client.name, canJoin: joinsCoop(client.perm ?? 0, client.coop_join) }));
}

/** What a device does to join once it may. */
export function joinSteps(session: CoopSession): string {
  return `Open Nightjar or Moonlight on it and pick “${entryName(session.title)}”.`;
}

export interface Confirmation {
  title: string;
  message: string;
  confirm: string;
  danger: boolean;
}

export function removeConfirmation(seat: Seat): Confirmation {
  const name = seat.name ?? seat.label;
  return { title: `Remove ${name}?`, message: `${name} leaves the game and can’t rejoin this session.`, confirm: 'Remove', danger: true };
}

export function endConfirmation(session: CoopSession): Confirmation {
  if (session.kind === 'background') {
    const who = session.players.find((player) => player.device)?.name ?? 'The device';
    return {
      title: `End the background stream of ${session.title}?`,
      message: `Ends ${who}’s stream and closes ${session.title} on this PC.`,
      confirm: 'End stream',
      danger: true,
    };
  }
  return {
    title: `End co-op in ${session.title}?`,
    message: `Ends every player’s stream and closes ${session.title} on this PC.`,
    confirm: 'End co-op',
    danger: true,
  };
}

/** Beside Close Nucleus Co-op once the game is ready: the window the console opened is still on the PC's screen. */
export const OPEN_ON_PC = 'The co-op helper is still open on the PC’s screen. Co-op closes it when a game starts.';

/** For a console opened away from the PC: what happens where. */
export const AWAY_FROM_PC = 'The co-op helper opens on the PC’s own screen, not on this device. This page shows the game as ready once its handler is in.';
