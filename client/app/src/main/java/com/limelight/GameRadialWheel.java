/**
 * Stream-session coordinator for the Gamepad "Hold Start" 8-sector radial quick wheel.
 * Bridges {@link StartRadialWheelState}, {@link RadialQuickWheelView}, controller input routing,
 * and {@link Game} actions including the 2-second cancelable disconnect confirmation countdown.
 */
package com.limelight;

import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.os.SystemClock;
import android.view.KeyEvent;
import android.view.View;

import com.limelight.binding.input.ControllerHandler;
import com.limelight.binding.input.StartRadialWheelState;
import com.limelight.ui.RadialQuickWheelView;
import com.limelight.ui.StreamMenu;

/** Manages the radial quick wheel lifecycle, timers, controller updates, and sector dispatch. */
final class GameRadialWheel implements ControllerHandler.RadialWheelHost {
    private static final long COUNTDOWN_TICK_MS = 50L;

    private final Game game;
    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private final StartRadialWheelState state = new StartRadialWheelState();
    private final Object holdTimerLock = new Object();
    private RadialQuickWheelView view;
    private Runnable pendingHoldRunnable;

    private final Runnable disconnectTickRunnable = new Runnable() {
        @Override
        public void run() {
            long now = SystemClock.uptimeMillis();
            if (!state.isDisconnectCountdownActive()) {
                return;
            }
            if (state.pollDisconnectCountdownComplete(now)) {
                hideView();
                if (game.foreground && !game.isFinishing() && !game.isDestroyed()) {
                    game.menuActions.leaveStreamFromController();
                }
                return;
            }
            if (view != null) {
                view.setDisconnectCountdown(true, state.disconnectRemainingMs(now), state.disconnectProgress(now));
            }
            mainHandler.postDelayed(this, COUNTDOWN_TICK_MS);
        }
    };

    GameRadialWheel(Game game) {
        this.game = game;
    }

    void bindView(RadialQuickWheelView wheelView) {
        this.view = wheelView;
        if (wheelView == null) {
            return;
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.VANILLA_ICE_CREAM) {
            wheelView.setRequestedFrameRate(View.REQUESTED_FRAME_RATE_CATEGORY_NO_PREFERENCE);
        }
        wheelView.setListener(new RadialQuickWheelView.Listener() {
            @Override
            public void onTouchSelectSector(int sectorIndex) {
                if (state.isWheelOpen()) {
                    StartRadialWheelState.Sector sector = StartRadialWheelState.Sector.fromIndex(sectorIndex);
                    if (sector != null && !isSectorAvailable(sector)) {
                        return;
                    }
                    dismiss(true);
                    if (sector != null) {
                        executeSector(sector);
                    }
                }
            }

            @Override
            public void onTouchCancel() {
                if (state.isDisconnectCountdownActive()) {
                    cancelDisconnectCountdown();
                } else {
                    dismiss(true);
                }
            }
        });
    }

    boolean isEnabled() {
        return game.prefConfig != null
                && game.prefConfig.gamepadRadialWheel
                && game.foreground
                && game.connected
                && game.streamMenu == null
                && !game.isHidingOverlays
                && !game.keyboardInput.isPcKeyboardVisible();
    }

    @Override
    public boolean isOverlayVisible() {
        return state.isOverlayVisible();
    }

    @Override
    public boolean isWheelOpen() {
        return state.isWheelOpen();
    }

    boolean isDisconnectCountdownActive() {
        return state.isDisconnectCountdownActive();
    }

    /** Called by {@link com.limelight.binding.input.ControllerHandler} when Start goes down. */
    @Override
    public StartRadialWheelState.StartDownAction onStartDown(Object owner, boolean repeat) {
        StartRadialWheelState.StartDownAction action = state.onStartDown(isEnabled(), owner, repeat);
        if (action == StartRadialWheelState.StartDownAction.HOLD_START) {
            Runnable hold = new Runnable() {
                @Override
                public void run() {
                    synchronized (holdTimerLock) {
                        if (pendingHoldRunnable != this) {
                            return;
                        }
                        pendingHoldRunnable = null;
                    }
                    if (!isEnabled()) {
                        state.dismiss(true);
                        return;
                    }
                    if (state.onHoldExpired(owner)) {
                        openWheelUi();
                    }
                }
            };
            synchronized (holdTimerLock) {
                if (pendingHoldRunnable != null) {
                    mainHandler.removeCallbacks(pendingHoldRunnable);
                }
                pendingHoldRunnable = hold;
                mainHandler.postDelayed(hold, StartRadialWheelState.HOLD_DELAY_MS);
            }
        } else if (state.consumeCountdownCanceledByStart()) {
            // Start press canceled an active disconnect countdown (safe from any controller thread).
            cancelDisconnectTimer();
            hideView();
        }
        return action;
    }

    /** Called when another button is pressed while Start is waiting for its hold timer. */
    @Override
    public boolean onChord(Object owner) {
        if (state.onChord(owner)) {
            cancelHoldTimer();
            return true;
        }
        return false;
    }

    /** Called when Start is released. */
    @Override
    public StartRadialWheelState.StartUpAction onStartUp(Object owner) {
        cancelHoldTimer();
        StartRadialWheelState.StartUpAction action = state.onStartUp(owner);
        if (action == StartRadialWheelState.StartUpAction.COMMIT_SECTOR) {
            StartRadialWheelState.Sector sector = state.lastCommittedSector();
            if (sector == StartRadialWheelState.Sector.DISCONNECT) {
                startDisconnectCountdown();
            } else {
                hideView();
                if (sector != null && isSectorAvailable(sector)) {
                    executeSector(sector);
                }
            }
        } else if (action == StartRadialWheelState.StartUpAction.CANCEL) {
            hideView();
        }
        return action;
    }

    /** Updates highlighted sector from stick deflection while the wheel is open. */
    @Override
    public void onStickInput(float x, float y) {
        if (state.updateFromStick(x, y)) {
            syncViewSelection();
        }
    }

    /** Updates highlighted sector from D-pad hat axes while the wheel is open. */
    @Override
    public void onHatInput(float hatX, float hatY) {
        if (state.updateFromHat(hatX, hatY)) {
            syncViewSelection();
        }
    }

    /** Updates highlighted sector from digital D-pad or cancels countdown on B/Back. */
    @Override
    public boolean onButtonWhileOverlayVisible(int keyCode, boolean down) {
        if (state.isDisconnectCountdownActive()) {
            if (down && (keyCode == KeyEvent.KEYCODE_BUTTON_B
                    || keyCode == KeyEvent.KEYCODE_BACK
                    || keyCode == KeyEvent.KEYCODE_ESCAPE
                    || keyCode == KeyEvent.KEYCODE_BUTTON_START)) {
                cancelDisconnectCountdown();
            }
            return true;
        }
        if (!state.isWheelOpen()) {
            return false;
        }
        boolean up = keyCode == KeyEvent.KEYCODE_DPAD_UP || keyCode == KeyEvent.KEYCODE_DPAD_UP_LEFT
                || keyCode == KeyEvent.KEYCODE_DPAD_UP_RIGHT;
        boolean dn = keyCode == KeyEvent.KEYCODE_DPAD_DOWN || keyCode == KeyEvent.KEYCODE_DPAD_DOWN_LEFT
                || keyCode == KeyEvent.KEYCODE_DPAD_DOWN_RIGHT;
        boolean lt = keyCode == KeyEvent.KEYCODE_DPAD_LEFT || keyCode == KeyEvent.KEYCODE_DPAD_UP_LEFT
                || keyCode == KeyEvent.KEYCODE_DPAD_DOWN_LEFT;
        boolean rt = keyCode == KeyEvent.KEYCODE_DPAD_RIGHT || keyCode == KeyEvent.KEYCODE_DPAD_UP_RIGHT
                || keyCode == KeyEvent.KEYCODE_DPAD_DOWN_RIGHT;
        if (up || dn || lt || rt) {
            if (state.updateFromDpadKey(up, dn, lt, rt, down)) {
                syncViewSelection();
            }
        } else if (down && (keyCode == KeyEvent.KEYCODE_BUTTON_B || keyCode == KeyEvent.KEYCODE_BACK)) {
            dismiss(true);
        }
        return true;
    }

    /** Cancels an active 2-second disconnect confirmation countdown. */
    boolean cancelDisconnectCountdown() {
        cancelDisconnectTimer();
        boolean canceled = state.cancelDisconnectCountdown();
        hideView();
        return canceled;
    }

    /** Cleanly dismisses the wheel on pause, disconnect, focus loss, PiP, or menu open. */
    @Override
    public void dismiss(boolean keepSwallowingIfHeld) {
        cancelHoldTimer();
        cancelDisconnectTimer();
        state.dismiss(keepSwallowingIfHeld);
        hideView();
    }

    private void openWheelUi() {
        // The hold timer runs on main. Clear touch slots and their resends before neutralizing the host.
        if (game.modernController != null) game.modernController.releaseInput();
        if (game.controllerHandler != null) {
            // Release all held game inputs so zero interference reaches the host while wheel is open.
            game.controllerHandler.releaseInput();
        }
        runOnMain(() -> {
            if (view == null || !state.isWheelOpen()) {
                return;
            }
            boolean screenshotAvailable = isSectorAvailable(StartRadialWheelState.Sector.SCREENSHOT);
            boolean dvrAvailable = isSectorAvailable(StartRadialWheelState.Sector.SAVE_CLIP);
            boolean micAvailable = isSectorAvailable(StartRadialWheelState.Sector.MIC_MUTE);
            boolean micMuted = game.conn != null && game.conn.isMicrophoneMuted();
            view.refreshDefaultLabels(screenshotAvailable, dvrAvailable, micAvailable, micMuted);
            view.setSelectedSector(state.selectedSector());
            view.setVisibility(View.VISIBLE);
            view.bringToFront();
        });
    }

    private boolean isSectorAvailable(StartRadialWheelState.Sector sector) {
        if (sector == null) return false;
        switch (sector) {
            case SCREENSHOT:
                return game.app != null
                        && game.app.getRole() != com.limelight.nvstream.http.NvApp.Role.INPUT_ONLY
                        && StreamScreenshot.isSupported();
            case SAVE_CLIP:
                return game.streamDvr != null && game.streamDvr.isActive();
            case MIC_MUTE:
                return game.conn != null && game.conn.getMicrophoneStatus().canMute();
            default:
                return true;
        }
    }

    private void startDisconnectCountdown() {
        long now = SystemClock.uptimeMillis();
        state.startDisconnectCountdown(now);
        cancelDisconnectTimer();
        runOnMain(() -> {
            if (view == null || !state.isDisconnectCountdownActive()) {
                return;
            }
            view.setDisconnectCountdown(true, StartRadialWheelState.DISCONNECT_COUNTDOWN_MS, 0f);
            view.setVisibility(View.VISIBLE);
            view.bringToFront();
            mainHandler.postDelayed(disconnectTickRunnable, COUNTDOWN_TICK_MS);
        });
    }

    private void executeSector(StartRadialWheelState.Sector sector) {
        runOnMain(() -> {
            if (!game.foreground || !game.connected || game.isFinishing() || game.isDestroyed()) {
                return;
            }
            switch (sector) {
                case CONTROL_CENTER:
                    game.showStreamMenuFromController();
                    break;
                case MOUSE_EMULATION:
                    if (game.controllerHandler != null) {
                        game.controllerHandler.toggleMouseEmulationFromMenu();
                    }
                    break;
                case KEYBOARD:
                    game.keyboardInput.togglePcKeyboard();
                    break;
                case HUD_CYCLE:
                    game.overlays.cyclePerformanceOverlay();
                    break;
                case SCREENSHOT:
                    if (isSectorAvailable(StartRadialWheelState.Sector.SCREENSHOT)) {
                        game.menuActions.captureStreamScreenshot();
                    }
                    break;
                case SAVE_CLIP:
                    if (game.streamDvr != null && game.streamDvr.isActive()) {
                        game.streamDvr.choose(StreamMenu.Item.SAVE_CLIP);
                    }
                    break;
                case MIC_MUTE:
                    if (game.conn != null && game.conn.getMicrophoneStatus().canMute()) {
                        game.menuActions.toggleMicrophoneMuteFromWheel();
                    }
                    break;
                case DISCONNECT:
                    startDisconnectCountdown();
                    break;
            }
        });
    }

    private void syncViewSelection() {
        int sector = state.selectedSector();
        runOnMain(() -> {
            if (view != null && state.isWheelOpen()) {
                view.setSelectedSector(sector);
            }
        });
    }

    private void hideView() {
        runOnMain(() -> {
            if (game.modernController != null) game.modernController.refreshGyro();
            if (view != null) {
                view.setVisibility(View.GONE);
            }
        });
    }

    private void cancelHoldTimer() {
        synchronized (holdTimerLock) {
            Runnable hold = pendingHoldRunnable;
            if (hold != null) {
                mainHandler.removeCallbacks(hold);
                pendingHoldRunnable = null;
            }
        }
    }

    private void cancelDisconnectTimer() {
        mainHandler.removeCallbacks(disconnectTickRunnable);
    }

    private void runOnMain(Runnable action) {
        if (Looper.myLooper() == Looper.getMainLooper()) {
            action.run();
        } else {
            mainHandler.post(action);
        }
    }
}
