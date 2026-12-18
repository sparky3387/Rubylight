package com.limelight.binding.input;

import android.os.Handler;
import android.os.Looper;

import com.limelight.nativeapi.NativeApiClient;
import com.limelight.nativeapi.NativeSession;

import java.util.function.Supplier;

/**
 * While streaming, polls the host's {@code session} and, with Gamepad at login on, reports the
 * Windows secure-desktop state (lock / PIN / UAC) to the {@link ControllerHandler}. The handler
 * then drops controller mouse emulation so the pad is a gamepad that can type the PIN.
 *
 * <p>Over the classic GameStream path "mouse mode" is entirely client-side; the host cannot
 * un-mouse the pad on its own. The host only tells us the secure desktop is up (a
 * {@code secure_desktop} flag on the session reply) and we react here.
 *
 * <p>{@link NativeApiClient#session()} is a blocking HTTP call, so the poll runs on its own daemon
 * thread and posts results to the main thread. A host without the flag simply reports false.
 */
public final class LoginGamepadGuard {
    private static final long POLL_MS = 1500;

    private final ControllerHandler controllerHandler;
    private final Supplier<NativeApiClient> client;
    private final Handler main = new Handler(Looper.getMainLooper());

    private volatile boolean running;
    private Thread thread;

    public LoginGamepadGuard(ControllerHandler controllerHandler, Supplier<NativeApiClient> client) {
        this.controllerHandler = controllerHandler;
        this.client = client;
    }

    /** Begins polling. A no-op when already running or when Gamepad at login is off. */
    public void start() {
        if (running || !controllerHandler.prefConfig.gamepadAtLogin) {
            return;
        }
        running = true;
        thread = new Thread(this::loop, "login-gamepad-guard");
        thread.setDaemon(true);
        thread.start();
    }

    /** Stops polling and clears the forced state. Safe to call more than once. */
    public void stop() {
        running = false;
        Thread t = thread;
        thread = null;
        if (t != null) {
            t.interrupt();
        }
        main.post(() -> controllerHandler.setLoginGamepadForced(false));
    }

    private void loop() {
        while (running) {
            boolean secure = false;
            try {
                NativeApiClient c = client.get();
                if (c != null) {
                    NativeSession s = c.session();
                    secure = s != null && s.secureDesktop;
                }
            } catch (Throwable t) {
                // A host without the secure_desktop flag, a transient HTTP error, or a torn-down
                // connection: treat as "not at the secure desktop" and keep polling.
            }
            final boolean forced = secure;
            main.post(() -> controllerHandler.setLoginGamepadForced(forced));
            try {
                Thread.sleep(POLL_MS);
            } catch (InterruptedException e) {
                break;
            }
        }
    }
}
