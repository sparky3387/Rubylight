/**
 * Tests batched multi-touch ACTION_MOVE delivery through {@link GameNativeTouchSender}: one
 * {@code sendTouchEvents} JNI crossing, scratch-array reuse, and single-event fallback.
 */
package com.limelight;

import android.app.Application;
import android.view.InputDevice;
import android.view.MotionEvent;
import android.view.View;

import com.limelight.nvstream.NvConnection;
import com.limelight.nvstream.StreamConfiguration;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.jni.MoonBridge;
import com.limelight.preferences.PreferenceConfiguration;
import com.limelight.ui.StreamView;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;

import static org.junit.Assert.*;

/**
 * Tests batched multi-touch ACTION_MOVE sends through {@link GameNativeTouchSender}:
 * one {@code sendTouchEvents} crossing in sample-major order, reusable scratch arrays,
 * single-event fallback on {@code LI_ERR_UNSUPPORTED}, and unchanged single-event paths.
 */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class,
        shadows = PcViewLifecycleTest.NoNativeMoonBridge.class,
        instrumentedPackages = "com.limelight.nvstream.jni")
public class GameNativeTouchSenderTest {

    private static String packet(byte event, int pointer, float x, float y, float pressure,
                                 float major, float minor, short rotation) {
        return event + ":" + pointer + ":" + x + ":" + y + ":" + pressure + ":" + major + ":"
                + minor + ":" + rotation;
    }

    private static final class RecordingConnection extends NvConnection {
        final List<String> single = new ArrayList<>();
        final List<String> batched = new ArrayList<>();
        int singleCalls;
        int batchCalls;
        int batchCount;
        int batchResult;
        int singleResult;
        int[] batchIds;
        float[] batchXs;
        byte[] batchEventsRef;
        int[] batchIdsRef;

        RecordingConnection() {
            super(null, new ComputerDetails.AddressTuple("127.0.0.1", 47989), 47984, "test",
                    new StreamConfiguration.Builder().build(), null, null);
        }

        @Override public boolean canSendInput() { return true; }

        @Override public int sendTouchEvent(byte event, int pointer, float x, float y, float pressure,
                                            float major, float minor, short rotation) {
            singleCalls++;
            single.add(packet(event, pointer, x, y, pressure, major, minor, rotation));
            return singleResult;
        }

        @Override public int sendTouchEvents(byte[] events, int[] ids, float[] xs, float[] ys,
                                             float[] pressures, float[] majors, float[] minors,
                                             short[] rotations, int count) {
            batchCalls++;
            batchCount = count;
            batchIds = Arrays.copyOf(ids, count);
            batchXs = Arrays.copyOf(xs, count);
            batchEventsRef = events;
            batchIdsRef = ids;
            if (batchResult == MoonBridge.LI_ERR_UNSUPPORTED) {
                return batchResult;
            }
            for (int i = 0; i < count; i++) {
                batched.add(packet(events[i], ids[i], xs[i], ys[i], pressures[i], majors[i],
                        minors[i], rotations[i]));
            }
            return batchResult;
        }
    }

    private static Game game(RecordingConnection connection) {
        Game game = Robolectric.buildActivity(Game.class).get();
        ReflectionHelpers.setField(game, "conn", connection);
        ReflectionHelpers.setField(game, "prefConfig", new PreferenceConfiguration());
        StreamView stream = new StreamView(game);
        stream.layout(0, 0, 800, 400);
        ReflectionHelpers.setField(game, "streamView", stream);
        return game;
    }

    // Samples are oldest first; the first becomes the event's historical sample 0 and each later
    // one is appended with addBatch, so the final sample is the event's current one.
    private static MotionEvent moveEvent(int[] ids, float[][]... samples) {
        int pointers = ids.length;
        MotionEvent.PointerProperties[] properties = new MotionEvent.PointerProperties[pointers];
        for (int i = 0; i < pointers; i++) {
            properties[i] = new MotionEvent.PointerProperties();
            properties[i].id = ids[i];
            properties[i].toolType = MotionEvent.TOOL_TYPE_FINGER;
        }
        MotionEvent.PointerCoords[] coords = new MotionEvent.PointerCoords[pointers];
        for (int i = 0; i < pointers; i++) {
            coords[i] = new MotionEvent.PointerCoords();
            coords[i].x = samples[0][i][0];
            coords[i].y = samples[0][i][1];
            coords[i].pressure = samples[0][i][2];
        }
        long time = 1000;
        MotionEvent event = MotionEvent.obtain(time, time, MotionEvent.ACTION_MOVE, pointers,
                properties, coords, 0, 0, 1f, 1f, 0, 0, InputDevice.SOURCE_TOUCHSCREEN, 0);
        for (int s = 1; s < samples.length; s++) {
            MotionEvent.PointerCoords[] batch = new MotionEvent.PointerCoords[pointers];
            for (int i = 0; i < pointers; i++) {
                batch[i] = new MotionEvent.PointerCoords();
                batch[i].x = samples[s][i][0];
                batch[i].y = samples[s][i][1];
                batch[i].pressure = samples[s][i][2];
            }
            event.addBatch(time + s * 10L, batch, 0);
        }
        return event;
    }

    private static MotionEvent singleEvent(int action, int pointerId, float x, float y) {
        MotionEvent.PointerProperties[] properties = {new MotionEvent.PointerProperties()};
        properties[0].id = pointerId;
        properties[0].toolType = MotionEvent.TOOL_TYPE_FINGER;
        MotionEvent.PointerCoords[] coords = {new MotionEvent.PointerCoords()};
        coords[0].x = x;
        coords[0].y = y;
        coords[0].pressure = 0.5f;
        return MotionEvent.obtain(1000, 1010, action, 1, properties, coords, 0, 0, 1f, 1f,
                0, 0, InputDevice.SOURCE_TOUCHSCREEN, 0);
    }

    @Test
    public void threePointersThreeSamplesUseOneBatchedCallInSampleMajorOrder() {
        RecordingConnection connection = new RecordingConnection();
        Game game = game(connection);
        int[] ids = {0, 3, 7};
        float[][] s0 = {{80, 100, .1f}, {120, 100, .2f}, {160, 100, .3f}};
        float[][] s1 = {{240, 120, .4f}, {280, 120, .5f}, {320, 120, .6f}};
        float[][] s2 = {{400, 140, .7f}, {440, 140, .8f}, {480, 140, .9f}};
        float[][][] samples = {s0, s1, s2};
        MotionEvent event = moveEvent(ids, samples);
        try {
            assertEquals(2, event.getHistorySize());
            assertTrue(GameNativeTouchSender.trySendTouchEvent(game, null, event));
        } finally {
            event.recycle();
        }
        assertEquals(1, connection.batchCalls);
        assertEquals(0, connection.singleCalls);
        assertEquals(9, connection.batchCount);
        assertEquals(9, connection.batched.size());
        int[] expectedIds = {0, 3, 7, 0, 3, 7, 0, 3, 7};
        for (int i = 0; i < 9; i++) {
            String entry = connection.batched.get(i);
            assertTrue(entry, entry.startsWith(MoonBridge.LI_TOUCH_EVENT_MOVE + ":"
                    + expectedIds[i] + ":"));
        }
        // Sample 0's three pointers come before sample 1's, and sample 2's last.
        assertEquals(80 / 800f, connection.batchXs[0], .000001f);
        assertEquals(120 / 800f, connection.batchXs[1], .000001f);
        assertEquals(160 / 800f, connection.batchXs[2], .000001f);
        assertEquals(240 / 800f, connection.batchXs[3], .000001f);
        assertEquals(280 / 800f, connection.batchXs[4], .000001f);
        assertEquals(320 / 800f, connection.batchXs[5], .000001f);
        assertEquals(400 / 800f, connection.batchXs[6], .000001f);
        assertEquals(440 / 800f, connection.batchXs[7], .000001f);
        assertEquals(480 / 800f, connection.batchXs[8], .000001f);

        // A second same-sized event reuses the thread-local scratch arrays without reallocating.
        byte[] firstEvents = connection.batchEventsRef;
        int[] firstIds = connection.batchIdsRef;
        MotionEvent again = moveEvent(ids, samples);
        try {
            assertTrue(GameNativeTouchSender.trySendTouchEvent(game, null, again));
        } finally {
            again.recycle();
        }
        assertEquals(2, connection.batchCalls);
        assertSame(firstEvents, connection.batchEventsRef);
        assertSame(firstIds, connection.batchIdsRef);
    }

    @Test
    public void unsupportedBatchFallsBackToSingleEventsInTheSameOrder() {
        RecordingConnection connection = new RecordingConnection();
        Game game = game(connection);
        int[] ids = {0, 3, 7};
        float[][] s0 = {{80, 100, .1f}, {120, 100, .2f}, {160, 100, .3f}};
        float[][] s1 = {{240, 120, .4f}, {280, 120, .5f}, {320, 120, .6f}};
        float[][] s2 = {{400, 140, .7f}, {440, 140, .8f}, {480, 140, .9f}};
        float[][][] samples = {s0, s1, s2};
        MotionEvent event = moveEvent(ids, samples);
        try {
            connection.batchResult = MoonBridge.LI_ERR_UNSUPPORTED;
            assertTrue(GameNativeTouchSender.trySendTouchEvent(game, null, event));
        } finally {
            event.recycle();
        }
        assertEquals(1, connection.batchCalls);
        assertEquals(9, connection.singleCalls);
        int[] expectedIds = {0, 3, 7, 0, 3, 7, 0, 3, 7};
        // The batch that was refused was in sample-major order; the fallback sends the same order.
        assertArrayEquals(expectedIds, connection.batchIds);
        for (int i = 0; i < 9; i++) {
            assertTrue(connection.single.get(i), connection.single.get(i).startsWith(
                    MoonBridge.LI_TOUCH_EVENT_MOVE + ":" + expectedIds[i] + ":"));
        }
        assertTrue(connection.single.get(0).startsWith(MoonBridge.LI_TOUCH_EVENT_MOVE + ":0:0.1:0.25:"));
        assertTrue(connection.single.get(3).startsWith(MoonBridge.LI_TOUCH_EVENT_MOVE + ":0:0.3:0.3:"));
        assertTrue(connection.single.get(6).startsWith(MoonBridge.LI_TOUCH_EVENT_MOVE + ":0:0.5:0.35:"));

        // When the host refuses single touch too, the event is not handled.
        RecordingConnection refusing = new RecordingConnection();
        Game refusingGame = game(refusing);
        refusing.batchResult = MoonBridge.LI_ERR_UNSUPPORTED;
        refusing.singleResult = MoonBridge.LI_ERR_UNSUPPORTED;
        MotionEvent retry = moveEvent(ids, samples);
        try {
            assertFalse(GameNativeTouchSender.trySendTouchEvent(refusingGame, null, retry));
        } finally {
            retry.recycle();
        }
        assertEquals(1, refusing.batchCalls);
        assertEquals(1, refusing.singleCalls);
    }

    @Test
    public void singleMoveAndNonMoveEventsKeepTheirSingleEventPaths() {
        RecordingConnection connection = new RecordingConnection();
        Game game = game(connection);
        MotionEvent simpleMove = singleEvent(MotionEvent.ACTION_MOVE, 5, 200, 100);
        try {
            assertTrue(GameNativeTouchSender.trySendTouchEvent(game, null, simpleMove));
        } finally {
            simpleMove.recycle();
        }
        assertEquals(0, connection.batchCalls);
        assertEquals(1, connection.singleCalls);
        assertTrue(connection.single.get(0).startsWith(MoonBridge.LI_TOUCH_EVENT_MOVE + ":5:"));

        // A single pointer with historical samples is a multi-sample batch.
        MotionEvent historical = moveEvent(new int[] {0},
                new float[][][]{{{80, 100, .1f}}, {{160, 120, .2f}}, {{240, 140, .3f}}});
        try {
            assertTrue(GameNativeTouchSender.trySendTouchEvent(game, null, historical));
        } finally {
            historical.recycle();
        }
        assertEquals(1, connection.batchCalls);
        assertEquals(3, connection.batchCount);
        assertEquals(1, connection.singleCalls);

        // Down, up, cancel and hover stay on the single-event API.
        for (int action : new int[] {MotionEvent.ACTION_DOWN, MotionEvent.ACTION_UP,
                MotionEvent.ACTION_CANCEL, MotionEvent.ACTION_HOVER_MOVE,
                MotionEvent.ACTION_HOVER_EXIT}) {
            MotionEvent event = singleEvent(action, 2, 100, 50);
            try {
                assertTrue(GameNativeTouchSender.trySendTouchEvent(game, null, event));
            } finally {
                event.recycle();
            }
        }
        assertEquals(1, connection.batchCalls);
        assertEquals(6, connection.singleCalls);
        assertTrue(connection.single.get(1).startsWith(MoonBridge.LI_TOUCH_EVENT_DOWN + ":2:"));
        assertTrue(connection.single.get(2).startsWith(MoonBridge.LI_TOUCH_EVENT_UP + ":2:"));
        assertTrue(connection.single.get(3).startsWith(MoonBridge.LI_TOUCH_EVENT_CANCEL_ALL + ":0:"));
        assertTrue(connection.single.get(4).startsWith(MoonBridge.LI_TOUCH_EVENT_HOVER + ":2:"));
        assertTrue(connection.single.get(5).startsWith(MoonBridge.LI_TOUCH_EVENT_HOVER_LEAVE + ":2:"));
    }
}
