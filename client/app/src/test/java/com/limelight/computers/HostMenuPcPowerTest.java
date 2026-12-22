package com.limelight.computers;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNotNull;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertSame;
import static org.junit.Assert.assertTrue;

import android.app.Application;
import android.os.Looper;
import android.view.KeyEvent;

import com.limelight.R;
import com.limelight.grid.PcGridAdapter;
import com.limelight.nativeapi.HostEndpoint;
import com.limelight.nativeapi.KnownCapabilities;
import com.limelight.nativeapi.KnownUpdates;
import com.limelight.nativeapi.NativeApiClient;
import com.limelight.nvstream.http.ComputerDetails;
import com.limelight.nvstream.http.HostCapabilities;
import com.limelight.nvstream.http.TestHosts;
import com.limelight.ui.ActionSheet;
import com.limelight.ui.ToolbarIconTintTest;

import com.google.android.material.button.MaterialButton;

import org.junit.Before;
import org.junit.Test;
import org.junit.runner.RunWith;
import org.robolectric.Robolectric;
import org.robolectric.RobolectricTestRunner;
import org.robolectric.Shadows;
import org.robolectric.android.controller.ActivityController;
import org.robolectric.annotation.Config;

import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.TimeUnit;

/**
 * Restart PC, Shut down PC and Update the PC's host in a PC's menu: only where the host's capabilities, as last read,
 * list power.restart, power.shutdown and update. Without the grant, Restart PC alone is shown with the
 * reason, as on desktop; the update only with Host control and a newer release to install.
 */
@RunWith(RobolectricTestRunner.class)
@Config(sdk = 29, application = Application.class)
public class HostMenuPcPowerTest {
    private static final HostCapabilities.Feature RESTART = HostCapabilities.Feature.PC_RESTART;
    private static final HostCapabilities.Feature SHUTDOWN = HostCapabilities.Feature.PC_SHUTDOWN;
    private static final PcGridAdapter.RowState READY = PcGridAdapter.RowState.READY;

    private static ComputerDetails pc() {
        ComputerDetails details = new ComputerDetails();
        details.uuid = "pc";
        details.name = "PC";
        details.state = ComputerDetails.State.ONLINE;
        details.caps = TestHosts.caps("<root status_code=\"200\"><RustHostVersion>3.3.0</RustHostVersion>"
                + "<PairStatus>1</PairStatus><NativeApiVersion>1</NativeApiVersion></root>");
        return details;
    }

    private static String capabilities(String features, boolean restartShutdown, boolean hostControl) {
        return capabilities(features, restartShutdown, hostControl, false);
    }

    private static String capabilities(String features, boolean restartShutdown, boolean hostControl, boolean sleep) {
        return "{\"ok\":{\"api_version\":1,\"host\":{\"name\":\"PC\",\"version\":\"3.3.0\",\"unique_id\":\"U\"},"
                + "\"features\":[" + features + "],\"permissions\":{\"list\":true,\"view\":true,\"launch\":true,"
                + "\"host_control\":" + hostControl + ",\"restart_shutdown\":" + restartShutdown
                + ",\"sleep\":" + sleep + "}}}";
    }

    private static NativeApiClient api(String envelope) {
        return new NativeApiClient((host, op, argument) -> envelope,
                new HostEndpoint("pc", "10.0.0.2", 47989, 47984, "pem", "unique", new byte[1], new byte[1]));
    }

    /** Reads the capabilities the way the PC list's poll does, so the menu learns them. */
    private static void read(String envelope) throws Exception {
        api(envelope).capabilities();
    }

    /** An update op's envelope, with the verdicts native_api.rs adds from the shared rules. */
    private static String update(String phase, String offered, boolean installingNow) {
        return "{\"ok\":{\"current_version\":\"3.3.0\",\"latest_version\":\"v3.4.0\",\"phase\":\"" + phase
                + "\",\"install_supported\":true,\"error\":null,\"waiting_for\":null,\"install_now\":" + installingNow
                + ",\"offered\":" + (offered == null ? "null" : "\"" + offered + "\"") + ",\"installing_now\":"
                + installingNow + ",\"in_progress\":" + !phase.equals("idle") + ",\"failed\":false,\"failure\":null}}";
    }

    private static void readUpdate(String phase, String offered, boolean installingNow) throws Exception {
        api(update(phase, offered, installingNow)).hostUpdate();
    }

    private static void readUpdate(String offered) throws Exception {
        readUpdate("idle", offered, false);
    }

    @Before
    public void forget() {
        KnownCapabilities.clear();
        KnownUpdates.clear();
    }

    @Test
    public void aHostOfferingThemToThisDeviceShowsBoth() throws Exception {
        read(capabilities("\"power.restart\",\"power.shutdown\"", true, false));
        assertEquals(HostMenu.SleepEntry.ENABLED, HostMenu.pcPowerEntry(pc(), READY, RESTART));
        assertEquals(HostMenu.SleepEntry.ENABLED, HostMenu.pcPowerEntry(pc(), PcGridAdapter.RowState.RUNNING, SHUTDOWN));
    }

    @Test
    public void withoutTheGrantBothAreWithheldWithTheReason() throws Exception {
        read(capabilities("\"power.restart\",\"power.shutdown\"", false, true));
        assertEquals(HostMenu.SleepEntry.DISABLED, HostMenu.pcPowerEntry(pc(), READY, RESTART));
        assertEquals(HostMenu.SleepEntry.DISABLED, HostMenu.pcPowerEntry(pc(), READY, SHUTDOWN));
    }

    @Test
    public void anUnreadOfflineOrOlderHostShowsNeither() throws Exception {
        // Not read in this process: the entries wait for the poll rather than guess.
        assertEquals(HostMenu.SleepEntry.HIDDEN, HostMenu.pcPowerEntry(pc(), READY, RESTART));
        read(capabilities("\"power.restart\",\"power.shutdown\"", true, true));
        assertEquals(HostMenu.SleepEntry.HIDDEN, HostMenu.pcPowerEntry(pc(), PcGridAdapter.RowState.OFFLINE, RESTART));
        assertEquals(HostMenu.SleepEntry.HIDDEN, HostMenu.pcPowerEntry(pc(), PcGridAdapter.RowState.NOT_PAIRED, SHUTDOWN));
        // A host before them lists neither feature; its grant field is missing too.
        read(capabilities("\"library\"", false, true));
        assertEquals(HostMenu.SleepEntry.HIDDEN, HostMenu.pcPowerEntry(pc(), READY, RESTART));
        assertEquals(HostMenu.SleepEntry.HIDDEN, HostMenu.pcPowerEntry(pc(), READY, SHUTDOWN));
    }

    @Test
    public void theUpdateNeedsTheFeatureHostControlAndANewerRelease() throws Exception {
        readUpdate("3.4.0");
        read(capabilities("\"update\"", false, true));
        assertEquals("3.4.0", HostMenu.updateOffer(pc(), READY));
        assertNull(HostMenu.updateOffer(pc(), PcGridAdapter.RowState.OFFLINE));
        read(capabilities("\"update\"", false, false));
        assertNull("Installing takes Host control", HostMenu.updateOffer(pc(), READY));
        read(capabilities("\"library\"", false, true));
        assertNull(HostMenu.updateOffer(pc(), READY));
        read(capabilities("\"update\"", false, true));
        // Nothing newer, or not an installed service: the shared rule offers none.
        readUpdate(null);
        assertNull(HostMenu.updateOffer(pc(), READY));
    }

    @Test
    public void installNowStaysOfferedWhileAnAutomaticUpdateWaitsButNotOnceItInstallsNow() throws Exception {
        read(capabilities("\"update\"", false, true));
        // An automatic update waiting for an idle PC, as while another device streams: Install now helps.
        for (String phase : new String[] {"waiting", "downloading", "ready"}) {
            readUpdate(phase, "3.4.0", false);
            assertEquals(phase, "3.4.0", HostMenu.updateOffer(pc(), READY));
            readUpdate(phase, "3.4.0", true);
            assertNull(phase + " as an Install now", HostMenu.updateOffer(pc(), READY));
        }
        readUpdate("installing", "3.4.0", true);
        assertNull(HostMenu.updateOffer(pc(), READY));
        // This device's install, on a host that doesn't say install_now: hidden until the next read, as desktop.
        api(update("ready", "3.4.0", false)).installHostUpdate();
        assertNull(HostMenu.updateOffer(pc(), READY));
        readUpdate("ready", "3.4.0", false);
        assertEquals("3.4.0", HostMenu.updateOffer(pc(), READY));
    }

    @Test
    public void powerAndUpdateNeedAnExplicitChoiceOnTheirOwnPage() throws Exception {
        try (ActivityController<ToolbarIconTintTest.Screen> controller =
                     Robolectric.buildActivity(ToolbarIconTintTest.Screen.class).setup().visible()) {
            ToolbarIconTintTest.Screen screen = controller.get();
            List<Integer> chosen = new ArrayList<>();
            read(capabilities("\"power.restart\",\"power.shutdown\",\"update\"", true, true));
            readUpdate("3.4.0");
            for (int label : new int[]{R.string.host_menu_restart, R.string.host_menu_shutdown, R.string.host_menu_update}) {
                ActionSheet menu = HostMenu.build(screen, pc(), READY, null, chosen::add);
                menu.show();
                assertNull(HostMenuFixture.button(menu, label));
                int before = chosen.size();
                HostMenuFixture.open(menu, label == R.string.host_menu_update
                        ? R.string.host_menu_manage : R.string.control_center_power);
                assertEquals(before, chosen.size());
                MaterialButton entry = HostMenuFixture.button(menu, label);
                assertNotNull(entry);
                assertEquals(1f, entry.getAlpha(), 0f);
                assertEquals(screen.getString(label), entry.getText().toString());
                entry.performClick();
                Shadows.shadowOf(Looper.getMainLooper()).idle();
                assertFalse(menu.isShowing());
            }
            assertEquals(List.of(HostMenu.RESTART, HostMenu.SHUT_DOWN, HostMenu.UPDATE_HOST), chosen);
        }
    }

    @Test
    @Config(qualifiers = "w960dp-h540dp-land-television-night-xhdpi")
    public void repeatedOkIsSafeWhenShutdownIsTheOnlyPowerAction() throws Exception {
        try (ActivityController<ToolbarIconTintTest.Screen> controller =
                     Robolectric.buildActivity(ToolbarIconTintTest.Screen.class).setup().visible()) {
            ToolbarIconTintTest.Screen screen = controller.get();
            for (boolean allowed : new boolean[]{true, false}) {
                read(capabilities("\"power.shutdown\"", allowed, false));
                List<Integer> chosen = new ArrayList<>();
                ActionSheet menu = HostMenu.build(screen, pc(), READY, null, chosen::add);
                menu.show();
                Shadows.shadowOf(Looper.getMainLooper()).idleFor(400, TimeUnit.MILLISECONDS);
                MaterialButton power = HostMenuFixture.button(menu, R.string.control_center_power);
                assertTrue(power.requestFocusFromTouch());
                HostMenuFixture.open(menu, R.string.control_center_power);
                Shadows.shadowOf(Looper.getMainLooper()).idleFor(400, TimeUnit.MILLISECONDS);
                assertSame(menu.findViewById(R.id.action_sheet_back), menu.getCurrentFocus());
                assertNull(HostMenuFixture.button(menu, R.string.host_menu_restart));
                assertNull(HostMenuFixture.button(menu, R.string.host_administration_menu));
                MaterialButton shutdown = HostMenuFixture.button(menu, R.string.host_menu_shutdown);
                assertNotNull(shutdown);
                String reason = screen.getString(R.string.host_feature_reason_restart_shutdown_permission);
                assertEquals(!allowed, shutdown.getText().toString().contains(reason));
                menu.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DPAD_CENTER));
                menu.dispatchKeyEvent(new KeyEvent(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_DPAD_CENTER));
                Shadows.shadowOf(Looper.getMainLooper()).idleFor(400, TimeUnit.MILLISECONDS);
                assertSame(power, menu.getCurrentFocus());
                assertTrue(chosen.isEmpty());
                menu.dismiss();
            }
        }
    }

    @Test
    public void withoutTheGrantOnlyALockedRestartWithTheReasonIsListed() throws Exception {
        try (ActivityController<ToolbarIconTintTest.Screen> controller =
                     Robolectric.buildActivity(ToolbarIconTintTest.Screen.class).setup().visible()) {
            ToolbarIconTintTest.Screen screen = controller.get();
            List<Integer> chosen = new ArrayList<>();
            read(capabilities("\"power.restart\",\"power.shutdown\"", false, false));
            ActionSheet menu = HostMenu.build(screen, pc(), READY, null, chosen::add);
            menu.show();
            HostMenuFixture.open(menu, R.string.control_center_power);
            MaterialButton restart = HostMenuFixture.button(menu, R.string.host_menu_restart);
            assertNotNull(restart);
            assertNull(HostMenuFixture.button(menu, R.string.host_menu_shutdown));
            assertEquals(1f, restart.getAlpha(), 0f);
            String reason = screen.getString(R.string.host_feature_reason_restart_shutdown_permission);
            assertTrue("The reason is shown", restart.getText().toString().contains(reason));
            // Still reachable: choosing it asks the host again.
            restart.performClick();
            Shadows.shadowOf(Looper.getMainLooper()).idle();
            assertEquals(List.of(HostMenu.RESTART), chosen);
        }
    }

    @Test
    public void hibernateFollowsPowerHibernateFeatureAndSleepGrant() throws Exception {
        try (ActivityController<ToolbarIconTintTest.Screen> controller =
                     Robolectric.buildActivity(ToolbarIconTintTest.Screen.class).setup().visible()) {
            ToolbarIconTintTest.Screen screen = controller.get();

            // Enabled when host lists power.hibernate and grants sleep (even without restart_shutdown).
            List<Integer> chosen = new ArrayList<>();
            read(capabilities("\"power.hibernate\"", false, false, true));
            ActionSheet enabledMenu = HostMenu.build(screen, pc(), READY, null, chosen::add);
            enabledMenu.show();
            HostMenuFixture.open(enabledMenu, R.string.control_center_power);
            MaterialButton hib = HostMenuFixture.button(enabledMenu, R.string.host_menu_hibernate);
            assertNotNull(hib);
            assertEquals(1f, hib.getAlpha(), 0f);
            hib.performClick();
            Shadows.shadowOf(Looper.getMainLooper()).idle();
            assertEquals(List.of(HostMenu.HIBERNATE), chosen);
            enabledMenu.dismiss();

            // Locked with sleep permission reason when sleep grant is off and Sleep PC is absent.
            read(capabilities("\"power.hibernate\"", false, false, false));
            ActionSheet lockedMenu = HostMenu.build(screen, pc(), READY, null, id -> { });
            lockedMenu.show();
            HostMenuFixture.open(lockedMenu, R.string.control_center_power);
            MaterialButton locked = HostMenuFixture.button(lockedMenu, R.string.host_menu_hibernate);
            assertNotNull(locked);
            assertEquals(1f, locked.getAlpha(), 0f);
            assertTrue(locked.getText().toString().contains(screen.getString(R.string.host_feature_reason_sleep_permission)));
            lockedMenu.dismiss();

            // Hidden when host does not advertise power.hibernate.
            read(capabilities("\"power.restart\"", true, false, true));
            ActionSheet hiddenMenu = HostMenu.build(screen, pc(), READY, null, id -> { });
            hiddenMenu.show();
            HostMenuFixture.open(hiddenMenu, R.string.control_center_power);
            assertNull(HostMenuFixture.button(hiddenMenu, R.string.host_menu_hibernate));
            hiddenMenu.dismiss();
        }
    }
}
