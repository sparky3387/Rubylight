/**
 * Focused regression test for Wave 7 LOW finding AAU-54 in {@link MicOnlyService}:
 * clearing {@code lastMessage} on teardown and rejecting stale connection listener callbacks.
 */
package com.limelight.mic;

import android.app.Application;
import android.os.Looper;

import com.limelight.nvstream.NvConnection;
import com.limelight.nvstream.StreamConfiguration;
import com.limelight.nvstream.http.ComputerDetails;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.Shadows;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import java.lang.reflect.Constructor;

import static org.junit.Assert.*;

/** Regression tests for AAU-54 in {@code com.limelight.mic}. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class MicLowFixesTest {
    private static NvConnection dummyConnection() {
        return new NvConnection(null, new ComputerDetails.AddressTuple("127.0.0.1", 47989),
                47984, "uid", new StreamConfiguration.Builder().build(), null, null);
    }

    @Test
    public void aau54_teardownClearsLastMessageAndStaleListenerCallbacksAreIgnored() throws Exception {
        var controller = Robolectric.buildService(MicOnlyService.class).create();
        MicOnlyService service = controller.get();
        try {
            NvConnection active = dummyConnection();
            NvConnection stale = dummyConnection();
            ReflectionHelpers.setField(service, "connection", active);

            Constructor<?> listenerCtor = Class.forName("com.limelight.mic.MicOnlyService$Listener")
                    .getDeclaredConstructor(MicOnlyService.class, NvConnection.class);
            listenerCtor.setAccessible(true);
            Object activeListener = listenerCtor.newInstance(service, active);
            Object staleListener = listenerCtor.newInstance(service, stale);

            ReflectionHelpers.callInstanceMethod(activeListener, "displayMessage",
                    ReflectionHelpers.ClassParameter.from(String.class, "Active mic error"));
            Shadows.shadowOf(Looper.getMainLooper()).idle();
            assertEquals("Active mic error", ReflectionHelpers.getField(service, "lastMessage"));

            // Callback from an older/stale connection must not clobber active connection state.
            ReflectionHelpers.callInstanceMethod(staleListener, "displayMessage",
                    ReflectionHelpers.ClassParameter.from(String.class, "Stale mic error"));
            Shadows.shadowOf(Looper.getMainLooper()).idle();
            assertEquals("Active mic error", ReflectionHelpers.getField(service, "lastMessage"));

            ReflectionHelpers.callInstanceMethod(service, "teardown",
                    ReflectionHelpers.ClassParameter.from(String.class, null));
            Shadows.shadowOf(Looper.getMainLooper()).idle();
            assertNull("teardown must clear stale lastMessage",
                    ReflectionHelpers.getField(service, "lastMessage"));
        } finally {
            controller.destroy();
        }
    }
}
