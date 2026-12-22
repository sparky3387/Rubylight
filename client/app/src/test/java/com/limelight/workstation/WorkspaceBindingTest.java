/** Tests the lifetime of the Android workspace view across native callbacks. */
package com.limelight.workstation;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNull;

import android.app.Application;
import android.view.View;

import com.limelight.nvstream.jni.NightjarJni;

import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.RuntimeEnvironment;
import org.robolectric.annotation.Config;

import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.concurrent.atomic.AtomicReference;

@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class WorkspaceBindingTest {
    private static final String READY = "{\"version\":\"1\",\"state\":\"ready\","
            + "\"can_save\":false,\"can_update\":false,\"can_restore\":false,\"entries\":[]}";

    @Test
    public void malformedAndRetiredProjectionsClearTheScreenAndLateWakesDoNothing() {
        List<String> calls = new ArrayList<>();
        AtomicReference<String> result = new AtomicReference<>(READY);
        WorkspaceBinding binding = new WorkspaceBinding(RuntimeEnvironment.getApplication(),
                17, (handle, action) -> {
                    assertEquals(17, handle);
                    calls.add(action);
                    return result.get();
                });
        assertEquals(View.VISIBLE, binding.panel().getVisibility());
        for (String invalid : new String[] {"{", null}) {
            result.set(invalid);
            binding.refresh();
            assertEquals(View.GONE, binding.panel().getVisibility());
            result.set(READY);
            binding.refresh();
            assertEquals(View.VISIBLE, binding.panel().getVisibility());
        }
        binding.close();
        binding.refresh();
        binding.close();
        assertEquals(View.GONE, binding.panel().getVisibility());
        assertEquals(Arrays.asList("open", "view", "view", "view", "view"), calls);
    }

    @Test
    public void unknownOrClosedHandleCannotCreateAnAttachment() {
        assertNull(NightjarJni.workspacePanel(0, "open"));
        assertNull(NightjarJni.workspacePanel(Long.MAX_VALUE, "view"));
        try (WorkspaceBinding binding = new WorkspaceBinding(RuntimeEnvironment.getApplication(), 0,
                (handle, action) -> { throw new AssertionError("no native handle"); })) {
            binding.refresh();
            assertEquals(View.GONE, binding.panel().getVisibility());
        }
    }
}
