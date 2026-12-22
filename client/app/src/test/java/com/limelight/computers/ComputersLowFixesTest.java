/**
 * Focused regression tests for Wave 7 LOW Android findings in {@code com.limelight.computers}:
 * AAU-46 pairing cleanup generation checks and AAU-52 capability lookup caching in {@link HostMenu}.
 */
package com.limelight.computers;

import android.app.Application;

import com.limelight.grid.PcGridAdapter;
import com.limelight.nativeapi.KnownCapabilities;
import com.limelight.nativeapi.KnownUpdates;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.HostCapabilities;
import com.limelight.nvstream.http.TestHosts;
import com.limelight.ui.ToolbarIconTintTest;

import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;
import org.robolectric.util.ReflectionHelpers;

import static org.junit.Assert.*;

/** Regression tests for AAU-46 and AAU-52 in {@code com.limelight.computers}. */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class ComputersLowFixesTest {
    private static final HostActions.Callbacks NO_OP_CALLBACKS = new HostActions.Callbacks() {
        @Override public ComputerManagerService.ComputerManagerBinder binder() { return null; }
        @Override public boolean isForeground() { return true; }
        @Override public void onPaired(ComputerDetails computer) { }
        @Override public void onRemoved(ComputerDetails computer) { }
        @Override public void onRenamed(ComputerDetails computer) { }
        @Override public void onWakeSent(ComputerDetails computer) { }
        @Override public void pausePolling() { }
        @Override public void resumePolling() { }
    };

    @Before
    public void setUp() {
        KnownCapabilities.clear();
        KnownUpdates.clear();
    }

    @Test
    public void aau46_clearPairingRequestRespectsGenerationAndHandleOwnership() {
        try (ActivityController<ToolbarIconTintTest.Screen> controller =
                     Robolectric.buildActivity(ToolbarIconTintTest.Screen.class).setup()) {
            HostActions actions = new HostActions(controller.get(), NO_OP_CALLBACKS);
            try {
                Long handle = 42L;
                ReflectionHelpers.setField(actions, "pairingRequest", handle);
                ReflectionHelpers.setField(actions, "pairingGeneration", 5);

                // Wrong generation must not clear active slot.
                actions.clearPairingRequest(4, 42L);
                assertEquals(handle, ReflectionHelpers.getField(actions, "pairingRequest"));

                // Wrong handle must not clear active slot.
                actions.clearPairingRequest(5, 99L);
                assertEquals(handle, ReflectionHelpers.getField(actions, "pairingRequest"));

                // Matching generation and handle clears the slot cleanly before clientDestroy.
                actions.clearPairingRequest(5, 42L);
                assertNull(ReflectionHelpers.getField(actions, "pairingRequest"));
            } finally {
                actions.destroy();
            }
        }
    }

    @Test
    public void aau52_hostMenuBuildCachesCapabilityResolutionConsistently() {
        try (ActivityController<ToolbarIconTintTest.Screen> controller =
                     Robolectric.buildActivity(ToolbarIconTintTest.Screen.class).setup()) {
            ComputerDetails pc = new ComputerDetails();
            pc.uuid = "pc-menu-test";
            pc.name = "PC";
            pc.state = ComputerDetails.State.ONLINE;
            pc.caps = TestHosts.caps("<root status_code=\"200\"><RustHostVersion>3.3.0</RustHostVersion>"
                    + "<PairStatus>1</PairStatus><NativeApiVersion>1</NativeApiVersion></root>");

            com.limelight.ui.ActionSheet built = HostMenu.build(
                    controller.get(), pc, PcGridAdapter.RowState.READY, "uid", id -> { });
            assertNotNull(built);
            built.dismiss();
            assertEquals(HostMenu.SleepEntry.HIDDEN, HostMenu.pcPowerEntry(
                    pc, PcGridAdapter.RowState.READY, HostCapabilities.Feature.PC_RESTART));
            assertEquals(HostMenu.SleepEntry.HIDDEN, HostMenu.pcPowerEntry(
                    pc, PcGridAdapter.RowState.READY, HostCapabilities.Feature.PC_SHUTDOWN));
            assertFalse(ReflectionHelpers.<Boolean>callStaticMethod(HostMenu.class, "hasKnownCapability",
                    ReflectionHelpers.ClassParameter.from(ComputerDetails.class, pc),
                    ReflectionHelpers.ClassParameter.from(PcGridAdapter.RowState.class, PcGridAdapter.RowState.READY),
                    ReflectionHelpers.ClassParameter.from(HostCapabilities.Feature.class, HostCapabilities.Feature.PC_RESTART)));
            assertFalse(ReflectionHelpers.<Boolean>callStaticMethod(HostMenu.class, "hasKnownCapability",
                    ReflectionHelpers.ClassParameter.from(ComputerDetails.class, pc),
                    ReflectionHelpers.ClassParameter.from(PcGridAdapter.RowState.class, PcGridAdapter.RowState.OFFLINE),
                    ReflectionHelpers.ClassParameter.from(HostCapabilities.Feature.class, HostCapabilities.Feature.SLEEP)));
        }
    }
}
