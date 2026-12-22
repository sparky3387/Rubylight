package com.limelight.console;

import androidx.annotation.StringRes;

import com.limelight.R;
import com.limelight.computers.GameAction;
import com.limelight.nativeapi.ConsoleSnapshot;
import com.limelight.nativeapi.NativeSession;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;

/**
 * What a game's detail screen offers, from the host's last library and session: play or resume, and how
 * to end a game that runs. Close game needs the host_control permission of this device on the host;
 * without it the screen offers the classic Quit, which works for any paired device.
 */
public final class GameDetailModel {
    public enum State { IDLE, RUNNING, SUSPENDED }

    public enum EndAction {
        NONE,
        /** The native API's Close game (needs host control). */
        CLOSE_GAME,
        /** The classic Quit through /cancel. */
        QUIT
    }

    public final String hostUuid;
    public final String hostName;
    public final String title;
    public final int appId;
    /** How the host lists the game; null when its library does not (any more). */
    public final ConsoleSnapshot.Source source;
    public final State state;
    public final boolean hostOnline;
    public final EndAction endAction;
    /** The title of another game that runs on the host and would be replaced by playing this one; else null. */
    public final String otherRunningTitle;
    /** The game behind {@link #otherRunningTitle}, to resume it instead; meaningful only when that title is set. */
    public final int otherRunningAppId;
    /** How the host lists that game; null when its library does not. */
    public final ConsoleSnapshot.Source otherRunningSource;
    /** The host's list was read just now, so a game it leaves out ({@link #source} null) is really not on it. */
    public final boolean libraryRead;
    /** A game on the host is another device's stream: it is not this device's to take over unasked. */
    public final boolean playingElsewhere;
    /** The host has a session to tell of and it could not be read: nobody knows yet whose game runs there. */
    public final boolean sessionUnread;

    private GameDetailModel(String hostUuid, String hostName, String title, int appId, ConsoleSnapshot.Source source,
                            State state, boolean hostOnline, EndAction endAction, String otherRunningTitle,
                            int otherRunningAppId, ConsoleSnapshot.Source otherRunningSource, boolean libraryRead,
                            boolean playingElsewhere, boolean sessionUnread) {
        this.hostUuid = hostUuid;
        this.hostName = hostName;
        this.title = title;
        this.appId = appId;
        this.source = source;
        this.state = state;
        this.hostOnline = hostOnline;
        this.endAction = endAction;
        this.otherRunningTitle = otherRunningTitle;
        this.otherRunningAppId = otherRunningAppId;
        this.otherRunningSource = otherRunningSource;
        this.libraryRead = libraryRead;
        this.playingElsewhere = playingElsewhere;
        this.sessionUnread = sessionUnread;
    }

    /** Resume when the game runs or is suspended on this host, Play otherwise. */
    public boolean resumes() {
        return state != State.IDLE;
    }

    NvApp app() {
        return CoverLoaders.appOf(title, appId, source);
    }

    /** A suspended native session can be absent from serverinfo. A different reported game always wins. */
    boolean stillRunning(NvApp expected, ComputerDetails pc) {
        return resumes() && GameAction.sameApp(expected, app())
                && (!pc.hasRunningGame() || expected.matchesRunningApp(pc.runningGameId, pc.runningGameUuid));
    }

    /** Why a host that answers cannot start the game: its library says it is not installed, or not startable. */
    public enum Blocked { NONE, NOT_INSTALLED, NOT_LAUNCHABLE }

    /** What the host's library says against starting the game; a game that runs or is suspended can be resumed. */
    public Blocked blocked() {
        if (source == null || state != State.IDLE) return Blocked.NONE;
        if (Boolean.FALSE.equals(source.installed)) return Blocked.NOT_INSTALLED;
        if (Boolean.FALSE.equals(source.launchable)) return Blocked.NOT_LAUNCHABLE;
        return Blocked.NONE;
    }

    public boolean canStart() {
        return hostOnline && blocked() == Blocked.NONE;
    }

    /**
     * The game page's note for a game its host cannot start ("Not installed on Living-room PC"), formatted with
     * {@link #hostName}; 0 when nothing stands against starting it.
     */
    @StringRes
    public int blockedNote() {
        switch (blocked()) {
            case NOT_INSTALLED:
                return R.string.console_detail_not_installed;
            case NOT_LAUNCHABLE:
                return R.string.console_detail_not_launchable;
            default:
                return 0;
        }
    }

    /** The host is away: Play wakes it first and starts the game once it answers. */
    public boolean canWake() {
        return !hostOnline;
    }

    /**
     * @param fallbackTitle shown when the host's library does not list the game
     * @param hostOnline    whether the host answers now
     * @param nativeHost    whether the host has the native API
     * @param hostControl   whether this device has host control there; unknown (not read) counts as no
     */
    public static GameDetailModel of(ConsoleSnapshot snapshot, String hostUuid, int appId, String fallbackTitle,
                                     String fallbackHostName, boolean hostOnline, boolean nativeHost,
                                     boolean hostControl) {
        return of(snapshot, hostUuid, appId, fallbackTitle, fallbackHostName, hostOnline, nativeHost, hostControl, null);
    }

    /**
     * @param fallbackTitle      shown when the host's library does not list the game
     * @param hostOnline         whether the host answers now
     * @param nativeHost         whether the host has the native API
     * @param hostControl        whether this device has host control there; unknown (not read) counts as no
     * @param hostReportsRunning whether {@code serverinfo} reports a running game to this device, or null when
     *                           {@code serverinfo} has not been read. On a native host, {@code /library} marks the
     *                           current game running for every device while {@code serverinfo} names it only to its
     *                           owner; when {@code serverinfo} reports nothing and no session is active here, the
     *                           page offers Play (joining or taking it over) instead of Resume, while keeping Quit game.
     */
    public static GameDetailModel of(ConsoleSnapshot snapshot, String hostUuid, int appId, String fallbackTitle,
                                     String fallbackHostName, boolean hostOnline, boolean nativeHost,
                                     boolean hostControl, Boolean hostReportsRunning) {
        ConsoleSnapshot.Host host = snapshot.host(hostUuid);
        ConsoleSnapshot.Source source = null;
        String otherRunning = null;
        int otherRunningId = 0;
        ConsoleSnapshot.Source otherRunningSource = null;
        if (host != null) {
            for (ConsoleSnapshot.Source candidate : host.sources) {
                if (candidate.appId == appId) {
                    source = candidate;
                } else if (candidate.running && otherRunning == null) {
                    otherRunning = candidate.title;
                    otherRunningId = candidate.appId;
                    otherRunningSource = candidate;
                }
            }
        }
        State state = State.IDLE;
        NativeSession session = host == null ? null : host.session;
        boolean runsForOtherDevice = false;
        if (session != null && session.isActive()) {
            if (session.app.appId == appId) {
                state = session.state == NativeSession.State.SUSPENDED ? State.SUSPENDED : State.RUNNING;
                otherRunning = null;
            } else {
                otherRunning = session.app.title;
                otherRunningId = session.app.appId;
                otherRunningSource = null;
                for (ConsoleSnapshot.Source candidate : host.sources) {
                    if (candidate.appId == otherRunningId) {
                        otherRunningSource = candidate;
                    }
                }
            }
        } else if (source != null && source.running) {
            // /library marks the host's current game running for every device, while serverinfo
            // names it only to its owner and /session hides another device's app. Offer Play
            // (joining or taking it over on the PC) instead of Resume, while keeping Quit game.
            runsForOtherDevice = hostOnline
                    && ((session != null && session.heldByOtherDevice())
                        || (nativeHost && Boolean.FALSE.equals(hostReportsRunning)));
            if (!runsForOtherDevice) {
                state = State.RUNNING;
            }
        }
        if (!hostOnline) {
            // A saved library's running flag is old news; nothing can be resumed or closed on a host that is away.
            state = State.IDLE;
            runsForOtherDevice = false;
            otherRunning = null;
        }
        if (state != State.IDLE || runsForOtherDevice) {
            otherRunning = null;
        }
        EndAction end = (state == State.IDLE && !runsForOtherDevice) ? EndAction.NONE
                : nativeHost && hostControl ? EndAction.CLOSE_GAME : EndAction.QUIT;
        return new GameDetailModel(hostUuid, host != null ? host.name : fallbackHostName,
                source != null ? source.title : fallbackTitle, appId, source, state, hostOnline, end, otherRunning,
                otherRunning == null ? 0 : otherRunningId, otherRunning == null ? null : otherRunningSource,
                host != null && (host.status == ConsoleSnapshot.Status.LIVE || host.status == ConsoleSnapshot.Status.CLASSIC),
                hostOnline && session != null && session.heldByOtherDevice(),
                hostOnline && nativeHost && session == null && (host == null || host.status != ConsoleSnapshot.Status.CLASSIC));
    }
}
