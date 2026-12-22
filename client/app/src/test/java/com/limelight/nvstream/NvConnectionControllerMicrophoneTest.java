package com.limelight.nvstream;

import android.app.Application;
import com.limelight.binding.audio.MicrophoneCapture;
import com.limelight.binding.audio.MicrophoneStatus;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.NvApp;
import com.limelight.nvstream.jni.MoonBridge;
import com.limelight.preferences.PreferenceConfiguration;
import org.junit.After;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.annotation.Implementation;
import org.robolectric.annotation.Implements;
import org.robolectric.shadows.ShadowAudioRecord;
import org.robolectric.util.ReflectionHelpers;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.TimeUnit;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.concurrent.atomic.AtomicReference;
import static org.junit.Assert.*;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class,
        shadows = NvConnectionControllerMicrophoneTest.MicrophoneBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class NvConnectionControllerMicrophoneTest {
    @Implements(MoonBridge.class)
    public static class MicrophoneBridge {
        static int stateQueries;
        @Implementation protected static void __staticInitializer__() { }
        @Implementation protected static int getMicrophoneState() {
            stateQueries++;
            return MoonBridge.MIC_STATE_READY;
        }
    }

    @Test public void reconnectMuteSnapshotPreservesTheLocalChoiceWithoutNativeQueries() {
        Connection connection = new Connection(73);
        ReflectionHelpers.setField(connection, "nativeConnected", false);
        int queries = MicrophoneBridge.stateQueries;
        assertFalse(connection.isMicrophoneMutedForReconnect());
        connection.setMicrophoneMuted(true);
        assertTrue(connection.isMicrophoneMutedForReconnect());
        connection.setMicrophoneMuted(false);
        assertFalse(connection.isMicrophoneMutedForReconnect());
        assertEquals(queries, MicrophoneBridge.stateQueries);
        assertTrue(connection.captures.isEmpty());
    }

    @Test public void reconnectMuteSnapshotIncludesDeniedUsbCaptureAndOtherReadyOwners() {
        Connection connection = new Connection(73);
        ReflectionHelpers.setField(connection, "nativeConnected", false);
        ReflectionHelpers.setField(connection, "micEnabled", false);
        ReflectionHelpers.setField(connection, "micPermitted", false);
        int queries = MicrophoneBridge.stateQueries;
        Object muted = new Object(), ready = new Object();
        connection.controllerMicrophoneState(muted, true, false, true);
        assertFalse(connection.isMicrophoneMuted());
        assertTrue(connection.isMicrophoneMutedForReconnect());
        connection.controllerMicrophoneState(muted, false, false, true);
        connection.controllerMicrophoneState(ready, true, true, false);
        assertTrue(connection.isMicrophoneMutedForReconnect());
        connection.controllerMicrophoneState(muted, false, false, false);
        assertFalse(connection.isMicrophoneMutedForReconnect());
        connection.controllerMicrophoneState(muted, false, false, true);
        connection.releaseControllerMicrophone(muted);
        assertTrue(connection.isMicrophoneMutedForReconnect());
        connection.setMicrophoneMuted(false);
        assertFalse(connection.isMicrophoneMutedForReconnect());
        assertEquals(queries, MicrophoneBridge.stateQueries);
        assertTrue(connection.captures.isEmpty());
    }

    @Test public void negotiationAndUnavailableUsbCaptureKeepTheOrdinaryMicrophone() {
        Connection connection = new Connection(73);
        connection.startOrdinary();
        Object pad = new Object();
        connection.controllerMicrophoneState(pad, false, false, false);
        connection.controllerMicrophoneState(pad, true, false, false);
        assertEquals(1, connection.captures.size());
        assertTrue(connection.latest().running);
        connection.controllerMicrophoneState(pad, true, true, false);
        assertFalse(connection.latest().running);
        assertEquals(MicrophoneStatus.SENDING, connection.getMicrophoneStatus());
        connection.controllerMicrophoneState(pad, true, false, false);
        assertEquals(2, connection.captures.size());
        assertTrue(connection.latest().running);
        connection.releaseControllerMicrophone(pad);
        assertEquals(2, connection.captures.size());
    }

    @Test public void oneRetiringControllerCannotReplaceAnotherControllersMicrophone() {
        Connection connection = new Connection(73);
        connection.startOrdinary();
        Object first = new Object(), second = new Object();
        connection.controllerMicrophoneState(first, true, true, false);
        connection.controllerMicrophoneState(second, true, true, false);
        connection.releaseControllerMicrophone(first);
        connection.releaseControllerMicrophone(first);
        assertEquals(1, connection.captures.size());
        assertFalse(connection.latest().running);
        connection.releaseControllerMicrophone(second);
        assertEquals(2, connection.captures.size());
        assertTrue(connection.latest().running);
    }

    @Test public void hostMuteAndUserMuteDoNotStartPhoneCapture() {
        Connection connection = new Connection(73);
        connection.startOrdinary();
        Object pad = new Object();
        connection.controllerMicrophoneState(pad, true, true, false);
        connection.controllerMicrophoneState(pad, true, false, true);
        assertEquals(1, connection.captures.size());
        assertFalse(connection.latest().running);
        assertEquals(MicrophoneStatus.MUTED, connection.getMicrophoneStatus());
        connection.setMicrophoneMuted(true);
        connection.controllerMicrophoneState(pad, true, false, false);
        assertEquals(1, connection.captures.size());
        assertEquals(MicrophoneStatus.MUTED, connection.getMicrophoneStatus());
    }

    @Test public void captureDenialKeepsHostMuteUntilTheHostExplicitlyUnmutes() {
        Connection connection = new Connection(73);
        connection.startOrdinary();
        Object pad = new Object();
        connection.controllerMicrophoneState(pad, true, true, false);
        connection.controllerMicrophoneState(pad, true, false, true);
        connection.controllerMicrophoneState(pad, false, false, true);
        connection.controllerMicrophoneState(pad, false, false, true);
        assertEquals(1, connection.captures.size());
        assertFalse(connection.latest().running);
        assertEquals(MicrophoneStatus.MUTED, connection.getMicrophoneStatus());

        connection.controllerMicrophoneState(pad, false, false, false);
        assertEquals(2, connection.captures.size());
        assertTrue(connection.latest().running);
        assertEquals(MicrophoneStatus.SENDING, connection.getMicrophoneStatus());
    }

    @Test public void captureDenialAndDetachKeepHostMuteUntilStreamMenuUnmute() {
        Connection connection = new Connection(73);
        connection.startOrdinary();
        Object pad = new Object();
        connection.controllerMicrophoneState(pad, true, true, false);
        connection.controllerMicrophoneState(pad, true, false, true);
        connection.controllerMicrophoneState(pad, false, false, true);
        connection.releaseControllerMicrophone(pad);
        connection.releaseControllerMicrophone(pad);
        assertEquals(1, connection.captures.size());
        assertFalse(connection.latest().running);
        assertTrue(connection.isMicrophoneMuted());
        assertEquals(MicrophoneStatus.MUTED, connection.getMicrophoneStatus());

        connection.setMicrophoneMuted(false);
        assertEquals(2, connection.captures.size());
        assertTrue(connection.latest().running);
        assertEquals(MicrophoneStatus.SENDING, connection.getMicrophoneStatus());
    }

    @Test public void permissionLossRevokedInputAndTeardownCannotRestartPhoneCapture() {
        for (int reason = 0; reason < 3; reason++) {
            Connection connection = new Connection(73);
            connection.startOrdinary();
            Object pad = new Object();
            connection.controllerMicrophoneState(pad, true, true, false);
            if (reason == 0) connection.permitted = false; // Permission/AppOps/global microphone mute.
            else if (reason == 1) {
                ComputerDetails denied = new ComputerDetails(); denied.permission = 0;
                ReflectionHelpers.setField(connection, "hostDetails", denied);
            } else ReflectionHelpers.setField(connection, "stopRequested", true);
            connection.controllerMicrophoneState(pad, true, false, false);
            connection.releaseControllerMicrophone(pad);
            assertEquals(1, connection.captures.size());
            assertFalse(connection.latest().running);
        }
    }

    @Test public void remoteMonitorCannotAcquireAControllerMicrophone() {
        Connection connection = new Connection(2147483505);
        connection.controllerMicrophoneState(new Object(), true, true, false);
        assertTrue(connection.captures.isEmpty());
        assertFalse(ReflectionHelpers.callInstanceMethod(connection, "controllerMicrophoneOwnsRoute"));
        assertFalse(connection.controllerMicrophoneEnabled());
    }

    @Test public void remoteMonitorNeverOpensThePhoneMicrophoneWhateverTheSetting() {
        Connection connection = new Connection(2147483505);
        PreferenceConfiguration prefs = new PreferenceConfiguration();
        prefs.enableMic = true;
        connection.readMicrophoneSettings(prefs);
        assertFalse(ReflectionHelpers.getField(connection, "micEnabled"));
        assertFalse(ReflectionHelpers.getField(connection, "micPermitted"));
        connection.startOrdinary();
        connection.setMicrophoneMuted(false);
        assertTrue(connection.captures.isEmpty());
        assertEquals(MicrophoneStatus.OFF, connection.getMicrophoneStatus());
    }

    @Test public void microphoneOnlySendsTheMicrophoneWithTheSettingOff() {
        PreferenceConfiguration prefs = new PreferenceConfiguration();
        prefs.enableMic = false;
        assertTrue(NvConnection.microphoneWanted(prefs, NvApp.micOnly("Microphone only")));
        // Nothing plays on the device in Microphone only: no echo to cancel, whatever the setting.
        com.limelight.binding.audio.MicProcessing chosen = new com.limelight.binding.audio.MicProcessing(
                com.limelight.binding.audio.MicProcessing.Echo.ON, false, true, 120);
        com.limelight.binding.audio.MicProcessing micOnly =
                NvConnection.microphoneProcessing(chosen, NvApp.micOnly("Microphone only"));
        assertEquals(com.limelight.binding.audio.MicProcessing.Echo.OFF, micOnly.echo);
        assertEquals(chosen.noiseSuppression, micOnly.noiseSuppression);
        assertEquals(chosen.automaticGain, micOnly.automaticGain);
        assertEquals(chosen.gainPercent, micOnly.gainPercent);
        assertSame(chosen, NvConnection.microphoneProcessing(chosen, new NvApp("Test", 73, false)));
        assertFalse(NvConnection.microphoneWanted(prefs, new NvApp("Test", 73, false)));
        prefs.enableMic = true;
        assertFalse(NvConnection.microphoneWanted(prefs, new NvApp("Monitor", 2147483505, false)));
    }

    @Test public void keyboardOnlyAccessKeepsTheOrdinaryMicrophoneAvailable() {
        Connection connection = new Connection(73);
        ComputerDetails keyboardOnly = new ComputerDetails(); keyboardOnly.permission = 1 << 12;
        ReflectionHelpers.setField(connection, "hostDetails", keyboardOnly);
        assertTrue(connection.canSendInput());
        assertFalse(connection.controllerMicrophonePermitted());
        assertFalse(connection.beginControllerMicrophone());
        connection.setMicrophoneMuted(false);
        assertEquals(1, connection.captures.size());
        assertTrue(connection.latest().running);
        connection.controllerMicrophoneState(new Object(), true, true, false);
        assertFalse(ReflectionHelpers.callInstanceMethod(connection, "controllerMicrophoneOwnsRoute"));
        assertEquals(1, connection.captures.size());
        assertTrue(connection.latest().running);
    }

    @Test public void losingControllerPermissionRestoresTheOrdinaryMicrophoneForKeyboardAccess() {
        Connection connection = new Connection(73);
        connection.startOrdinary();
        Object pad = new Object();
        connection.controllerMicrophoneState(pad, true, true, false);
        assertFalse(connection.latest().running);
        ComputerDetails keyboardOnly = new ComputerDetails(); keyboardOnly.permission = 1 << 12;
        ReflectionHelpers.setField(connection, "hostDetails", keyboardOnly);
        connection.controllerMicrophoneState(pad, true, true, false);
        assertFalse(connection.controllerMicrophoneEnabled());
        assertFalse(ReflectionHelpers.callInstanceMethod(connection, "controllerMicrophoneOwnsRoute"));
        assertEquals(2, connection.captures.size());
        assertTrue(connection.latest().running);
    }

    @Test public void unavailableUsbMicCanRecoverAfterUnmuteAndPermissionRestoration() {
        Connection connection = new Connection(73);
        connection.startOrdinary();
        Object pad = new Object();
        connection.controllerMicrophoneState(pad, true, true, false);
        connection.setMicrophoneMuted(true);
        connection.controllerMicrophoneState(pad, true, false, false);
        connection.setMicrophoneMuted(false);
        assertEquals(2, connection.captures.size());
        assertTrue(connection.latest().running);
        connection.controllerMicrophoneState(pad, true, true, false);
        connection.permitted = false;
        connection.controllerMicrophoneState(pad, true, false, false);
        assertEquals(2, connection.captures.size());
        connection.permitted = true;
        connection.controllerMicrophoneState(pad, true, false, false);
        assertEquals(3, connection.captures.size());
        assertTrue(connection.latest().running);
    }

    @Test public void retiringAHostMutedControllerRequiresExplicitUnmuteForFallback() {
        Connection connection = new Connection(73);
        connection.startOrdinary();
        Object pad = new Object();
        connection.controllerMicrophoneState(pad, true, true, false);
        connection.controllerMicrophoneState(pad, true, false, true);
        connection.releaseControllerMicrophone(pad);
        assertEquals(1, connection.captures.size());
        assertTrue(connection.isMicrophoneMuted());
        assertEquals(MicrophoneStatus.MUTED, connection.getMicrophoneStatus());
        connection.setMicrophoneMuted(false);
        assertEquals(2, connection.captures.size());
        assertTrue(connection.latest().running);
    }

    @Test public void aMicrophoneThatFailsMidStreamMutesSaysSoAndUnmuteOpensAFreshOne() {
        Connection connection = new Connection(73);
        int[] notices = {0};
        connection.setMicrophoneNoticeListener(() -> notices[0]++);
        connection.startOrdinary();
        assertEquals(MicrophoneStatus.SENDING, connection.getMicrophoneStatus());
        connection.latest().failOnItsOwn();
        assertTrue(connection.isMicrophoneMuted());
        assertEquals("The mute control stays offered", MicrophoneStatus.MUTED, connection.getMicrophoneStatus());
        assertEquals(1, notices[0]);
        assertTrue(connection.takeMicrophoneFailure());
        assertFalse("Said once", connection.takeMicrophoneFailure());
        assertNull("Not reported as missing effects", connection.takeMicrophoneNotice());

        connection.setMicrophoneMuted(false);
        assertEquals(2, connection.captures.size());
        assertTrue(connection.latest().running);
        assertEquals(MicrophoneStatus.SENDING, connection.getMicrophoneStatus());

        // A second failure after the retry is said again.
        connection.latest().failOnItsOwn();
        assertEquals(2, notices[0]);
        assertTrue(connection.takeMicrophoneFailure());
    }

    @Test public void aFailedPhoneMicrophoneLetsTheUsbFallbackRunAfterUnmute() {
        Connection connection = new Connection(73);
        connection.startOrdinary();
        connection.latest().failOnItsOwn();
        Object pad = new Object();
        connection.controllerMicrophoneState(pad, true, true, false);
        connection.releaseControllerMicrophone(pad);
        assertEquals("Still muted, nothing opens by itself", 1, connection.captures.size());
        connection.setMicrophoneMuted(false);
        assertEquals(2, connection.captures.size());
        assertTrue(connection.latest().running);
    }

    @Test public void aStoppedOrReplacedCaptureReportingLateChangesNothing() {
        Connection connection = new Connection(73);
        int[] notices = {0};
        connection.setMicrophoneNoticeListener(() -> notices[0]++);
        connection.startOrdinary();
        Capture first = connection.latest();
        Object pad = new Object();
        connection.controllerMicrophoneState(pad, true, true, false);
        connection.releaseControllerMicrophone(pad);
        assertEquals(2, connection.captures.size());
        first.failOnItsOwn();
        assertFalse(connection.isMicrophoneMuted());
        assertTrue(connection.latest().running);
        assertEquals(0, notices[0]);
        assertFalse(connection.takeMicrophoneFailure());
    }

    @Test public void usbWorkerRouteTransitionsDoNotWaitForTheNativeConnectionLock() throws Exception {
        Connection connection = new Connection(73);
        connection.startOrdinary();
        Object pad = new Object();
        ExecutorService worker = Executors.newSingleThreadExecutor();
        try {
            synchronized (MoonBridge.class) {
                worker.submit(() -> connection.controllerMicrophoneState(pad, true, true, false))
                        .get(1, TimeUnit.SECONDS);
                worker.submit(() -> connection.releaseControllerMicrophone(pad)).get(1, TimeUnit.SECONDS);
            }
            assertEquals(2, connection.captures.size());
            assertTrue(connection.latest().running);
        } finally { worker.shutdownNow(); }
    }

    @Test public void micButtonShowsImmediatelyOnNormalStartAndMidStreamControllerAttachWithoutPolling() {
        org.robolectric.android.controller.ActivityController<com.limelight.ui.UiNavigationTest.Screen> activity =
                org.robolectric.Robolectric.buildActivity(com.limelight.ui.UiNavigationTest.Screen.class).setup().visible();
        try {
            android.widget.FrameLayout frame = new android.widget.FrameLayout(activity.get());
            activity.get().setContentView(frame, new android.widget.FrameLayout.LayoutParams(1600, 720));

            Connection ordinary = new Connection(73);
            int[] notices = {0};
            ordinary.setMicrophoneNoticeListener(() -> notices[0]++);
            com.limelight.ui.MicButton button = new com.limelight.ui.MicButton(activity.get(), new com.limelight.ui.MicButton.Host() {
                @Override public boolean offered() { return ordinary.getMicrophoneStatus().canMute(); }
                @Override public boolean muted() { return ordinary.isMicrophoneMuted(); }
                @Override public void setMuted(boolean muted) { ordinary.setMicrophoneMuted(muted); }
                @Override public float topRowBottom() { return Float.NaN; }
            });
            frame.addView(button, button.layoutParams());
            button.setSuppressed(false);
            org.robolectric.shadows.ShadowLooper.idleMainLooper();
            assertEquals("MicButton starts GONE before startMicrophone()", android.view.View.GONE, button.getVisibility());
            assertFalse("Poll stays paused while GONE",
                    (boolean) ReflectionHelpers.getField(button, "pollScheduled"));

            ordinary.setMicrophoneStateListener(() -> activity.get().runOnUiThread(button::refresh));
            ordinary.startOrdinary();
            org.robolectric.shadows.ShadowLooper.idleMainLooper();
            assertEquals("MicButton must appear immediately when startMicrophone succeeds",
                    android.view.View.VISIBLE, button.getVisibility());
            assertEquals("Normal mic start must not trigger notice alerts", 0, notices[0]);

            // Simulate a stream before any phone mic capture is open and a controller mic attaches mid-stream.
            Connection controllerOnly = new Connection(74);
            com.limelight.ui.MicButton controllerButton = new com.limelight.ui.MicButton(activity.get(), new com.limelight.ui.MicButton.Host() {
                @Override public boolean offered() { return controllerOnly.getMicrophoneStatus().canMute(); }
                @Override public boolean muted() { return controllerOnly.isMicrophoneMuted(); }
                @Override public void setMuted(boolean muted) { controllerOnly.setMicrophoneMuted(muted); }
                @Override public float topRowBottom() { return Float.NaN; }
            });
            frame.addView(controllerButton, controllerButton.layoutParams());
            controllerButton.setSuppressed(false);
            org.robolectric.shadows.ShadowLooper.idleMainLooper();
            assertEquals(android.view.View.GONE, controllerButton.getVisibility());

            int[] stateEvents = {0};
            controllerOnly.setMicrophoneStateListener(() -> {
                stateEvents[0]++;
                activity.get().runOnUiThread(controllerButton::refresh);
            });
            int afterRegister = stateEvents[0];
            Object pad = new Object();
            controllerOnly.controllerMicrophoneState(pad, true, true, false);
            org.robolectric.shadows.ShadowLooper.idleMainLooper();
            assertEquals("MicButton must appear immediately on mid-stream controller mic attach",
                    android.view.View.VISIBLE, controllerButton.getVisibility());
            assertEquals("Mute microphone", controllerButton.getContentDescription());
            int afterAttach = stateEvents[0];
            assertTrue(afterAttach > afterRegister);

            // Duplicate identical controller state must not emit redundant notifications.
            controllerOnly.controllerMicrophoneState(pad, true, true, false);
            assertEquals(afterAttach, stateEvents[0]);

            // Controller/local mute toggle updates MicButton state immediately.
            controllerOnly.setMicrophoneMuted(true);
            org.robolectric.shadows.ShadowLooper.idleMainLooper();
            assertEquals("Unmute microphone", controllerButton.getContentDescription());
        } finally {
            activity.close();
        }
    }

    @After
    public void clearAudioRecordSource() {
        ShadowAudioRecord.clearSource();
    }

    @Test public void stopMicrophoneRacingBeforeStartDoesNotOrphanCaptureThread() throws Exception {
        ShadowAudioRecord.setSource(new ShadowAudioRecord.AudioRecordSource() {
            @Override public int readInShortArray(short[] data, int offset, int size, boolean blocking) {
                try {
                    Thread.sleep(MicrophoneCapture.FRAME_MS);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
                return size;
            }
        });
        RealLifecycleConnection connection = new RealLifecycleConnection(73);
        ExecutorService worker = Executors.newSingleThreadExecutor();
        try {
            connection.nextBeforeStart.set(() -> {
                try {
                    worker.submit(() -> NvConnectionAudio.stopMicrophone(connection)).get(5, TimeUnit.SECONDS);
                } catch (Exception e) {
                    throw new RuntimeException(e);
                }
            });
            connection.startOrdinary();
            assertEquals(1, connection.realCaptures.size());
            RaceCapture capture = connection.realCaptures.get(0);
            assertFalse("orphaned MicrophoneCapture must be stopped", capture.isCapturing());
            assertNull("orphaned capture thread must terminate and clear", ReflectionHelpers.getField(capture, "thread"));
            assertFalse(connection.isMicrophoneCapturing());
            assertNull(ReflectionHelpers.getField(connection, "microphone"));
        } finally {
            for (RaceCapture capture : connection.realCaptures) {
                capture.stop();
            }
            worker.shutdownNow();
        }
    }

    @Test public void controllerAttachAndDetachRacingBeforeStartStopsOrphanWithoutClobberingReplacement() throws Exception {
        ShadowAudioRecord.setSource(new ShadowAudioRecord.AudioRecordSource() {
            @Override public int readInShortArray(short[] data, int offset, int size, boolean blocking) {
                try {
                    Thread.sleep(MicrophoneCapture.FRAME_MS);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
                return size;
            }
        });
        RealLifecycleConnection connection = new RealLifecycleConnection(73);
        ExecutorService worker = Executors.newSingleThreadExecutor();
        Object pad = new Object();
        try {
            connection.nextBeforeStart.set(() -> {
                try {
                    worker.submit(() -> {
                        connection.controllerMicrophoneState(pad, true, true, false);
                        connection.controllerMicrophoneState(pad, true, false, false);
                    }).get(5, TimeUnit.SECONDS);
                } catch (Exception e) {
                    throw new RuntimeException(e);
                }
            });
            connection.startOrdinary();
            assertEquals(2, connection.realCaptures.size());
            RaceCapture first = connection.realCaptures.get(0);
            RaceCapture second = connection.realCaptures.get(1);
            assertFalse("orphaned first capture must be stopped", first.isCapturing());
            assertNull("orphaned first thread must terminate and clear", ReflectionHelpers.getField(first, "thread"));
            assertTrue("replacement capture must remain active", second.isCapturing());
            assertSame(second, ReflectionHelpers.getField(connection, "microphone"));
            assertTrue(connection.isMicrophoneCapturing());
        } finally {
            NvConnectionAudio.stopMicrophone(connection);
            for (RaceCapture capture : connection.realCaptures) {
                capture.stop();
            }
            worker.shutdownNow();
        }
    }

    @Test public void stopRequestedBeforePostStartRecheckClearsOwnershipAndStopsCapture() throws Exception {
        ShadowAudioRecord.setSource(new ShadowAudioRecord.AudioRecordSource() {
            @Override public int readInShortArray(short[] data, int offset, int size, boolean blocking) {
                try {
                    Thread.sleep(MicrophoneCapture.FRAME_MS);
                } catch (InterruptedException e) {
                    Thread.currentThread().interrupt();
                }
                return size;
            }
        });
        RealLifecycleConnection connection = new RealLifecycleConnection(73);
        AtomicInteger notifications = new AtomicInteger();
        AtomicBoolean heldLockInListener = new AtomicBoolean();
        connection.setMicrophoneStateListener(() -> {
            if (Thread.holdsLock(connection)) {
                heldLockInListener.set(true);
            }
            notifications.incrementAndGet();
        });
        int initialNotifications = notifications.get();
        ExecutorService worker = Executors.newSingleThreadExecutor();
        try {
            connection.nextBeforeStart.set(() -> {
                try {
                    worker.submit(() -> {
                        synchronized (connection) {
                            ReflectionHelpers.setField(connection, "stopRequested", true);
                        }
                    }).get(5, TimeUnit.SECONDS);
                } catch (Exception e) {
                    throw new RuntimeException(e);
                }
            });
            connection.startOrdinary();
            assertEquals(1, connection.realCaptures.size());
            RaceCapture capture = connection.realCaptures.get(0);
            assertFalse("capture must stop when stopRequested becomes true", capture.isCapturing());
            assertNull(ReflectionHelpers.getField(capture, "thread"));
            assertNull(ReflectionHelpers.getField(connection, "microphone"));
            assertFalse("micStateListener must not fire under synchronized (conn)", heldLockInListener.get());
            assertTrue("clearing orphaned microphone ownership must notify state listeners",
                    notifications.get() > initialNotifications);
        } finally {
            for (RaceCapture capture : connection.realCaptures) {
                capture.stop();
            }
            worker.shutdownNow();
        }
    }

    private static class RealLifecycleConnection extends NvConnection {
        final List<RaceCapture> realCaptures = new ArrayList<>();
        final AtomicReference<Runnable> nextBeforeStart = new AtomicReference<>();

        RealLifecycleConnection(int appId) {
            super(null, new ComputerDetails.AddressTuple("127.0.0.1", 47989), 47984, "test",
                    new StreamConfiguration.Builder().setApp(new NvApp("Test", appId, false)).build(), null, null);
            ReflectionHelpers.setField(this, "micEnabled", true);
            ReflectionHelpers.setField(this, "micPermitted", true);
            ReflectionHelpers.setField(this, "nativeConnected", true);
        }

        @Override boolean microphoneCapturePermitted() { return canSendInput(); }

        @Override MicrophoneCapture createMicrophoneCapture(boolean muted, MicrophoneCapture.FailureListener failed) {
            RaceCapture capture = new RaceCapture(muted, failed, nextBeforeStart.getAndSet(null));
            realCaptures.add(capture);
            return capture;
        }

        void startOrdinary() { ReflectionHelpers.callInstanceMethod(this, "startMicrophone"); }
    }

    private static class RaceCapture extends MicrophoneCapture {
        private final Runnable beforeStart;

        RaceCapture(boolean muted, MicrophoneCapture.FailureListener failed, Runnable beforeStart) {
            super((pcm, samples) -> 0, muted, com.limelight.binding.audio.MicProcessing.DEFAULT, null, null, failed);
            this.beforeStart = beforeStart;
        }

        @Override public void start() {
            if (beforeStart != null) {
                beforeStart.run();
            }
            super.start();
        }
    }

    private static class Connection extends NvConnection {
        boolean permitted = true;
        final List<Capture> captures = new ArrayList<>();
        Connection(int appId) {
            super(null, new ComputerDetails.AddressTuple("127.0.0.1", 47989), 47984, "test",
                    new StreamConfiguration.Builder().setApp(new NvApp("Test", appId, false)).build(), null, null);
            ReflectionHelpers.setField(this, "micEnabled", true);
            ReflectionHelpers.setField(this, "micPermitted", true);
            ReflectionHelpers.setField(this, "nativeConnected", true);
        }
        @Override boolean microphoneCapturePermitted() { return permitted && canSendInput(); }
        @Override MicrophoneCapture createMicrophoneCapture(boolean muted, MicrophoneCapture.FailureListener failed) {
            Capture capture = new Capture(muted, failed); captures.add(capture); return capture;
        }
        void startOrdinary() { ReflectionHelpers.callInstanceMethod(this, "startMicrophone"); }
        Capture latest() { return captures.get(captures.size() - 1); }
    }

    private static class Capture extends MicrophoneCapture {
        boolean running;
        final MicrophoneCapture.FailureListener failed;
        Capture(boolean muted, MicrophoneCapture.FailureListener failed) {
            super((pcm, length) -> 0, muted);
            this.failed = failed;
        }
        @Override public synchronized void start() { running = true; }
        @Override public void stop() { running = false; }
        @Override public boolean isCapturing() { return running; }
        // What the capture thread does when recording fails on its own: release, then report.
        void failOnItsOwn() { running = false; failed.failed(this); }
    }
}
