/** Gyro layout compatibility, reference integrity and rate conversion. */
package com.limelight.binding.input.pad;

import org.junit.Test;

import java.util.Arrays;
import java.util.Collections;

import static org.junit.Assert.*;

public class PadGyroTest {
    private static final String LEGACY = "v1|zone=zone1,look_mouse,0.5000,0.0000,1.0000,1.0000,0,0,0.85,0.08,100,0,linear,none";

    @Test public void indicatorRemainsField14AndOffWritesNoSuffix() {
        for (String legacy : new String[]{LEGACY, LEGACY + ",0", LEGACY + ",61"}) {
            PadLayout layout = PadLayout.parse(legacy);
            assertEquals(legacy, layout.serialize());
            assertFalse(PadCustomButtonCodec.toJson(layout).contains("gyro"));
            PadTouchZone zone = layout.touchZone("zone1");
            zone.gyro = PadGyroConfig.always();
            String wire = legacy + (legacy.equals(LEGACY) ? "," : "") + ",g1:a:100:0";
            assertEquals(wire, layout.serialize());
            assertEquals(wire, PadLayout.parse(wire).serialize());
            assertEquals(zone.indicatorOpacity, PadLayout.parse(wire).touchZone(zone.id).indicatorOpacity);
            zone.gyro = null;
            assertEquals(legacy, layout.serialize());
        }
    }

    @Test public void holdReferencesSurviveCopyAndBothCodecsButNeverRebindToReusedIds() {
        PadLayout layout = PadLayout.parse(LEGACY);
        layout.addCustomButton(new PadCustomButton("fire"));
        layout.addCustomButton(new PadCustomButton("zoom"));
        PadTouchZone zone = layout.touchZone("zone1");
        zone.gyro = PadGyroConfig.always().tune(175, true).hold(Arrays.asList("fire", "zoom"));
        String saved = layout.serialize();
        assertEquals(saved, PadLayout.parse(saved).serialize());
        PadLayout copy = layout.copy();
        assertEquals(PadLayoutCodec.WireMatch.SAME, PadLayoutCodec.compareWire(copy, layout));
        copy.removeCustomButton("fire");
        copy.addCustomButton(new PadCustomButton("fire"));
        assertEquals(Collections.singletonList("zoom"), copy.touchZone(zone.id).gyro.buttons);
        copy.removeCustomButton("zoom");
        assertNull(copy.touchZone(zone.id).gyro);
        assertEquals(saved, layout.serialize());
        copy.copyFrom(layout);
        copy.touchZone(zone.id).gyro = zone.gyro.tune(150, true);
        assertEquals(PadLayoutCodec.WireMatch.DIFFERENT, PadLayoutCodec.compareWire(copy, layout));
        assertTrue(PadCustomButtonCodec.applyJson(copy, PadCustomButtonCodec.toJson(layout)));
        assertEquals(saved, copy.serialize());
        copy.clearCustomButtons();
        assertNull(copy.touchZone(zone.id).gyro);
        assertNull(PadLayout.parse(saved + saved.substring(saved.indexOf("|kbm="))).touchZone(zone.id).gyro);
    }

    @Test public void malformedAndAmbiguousOwnershipFailsClosed() {
        for (String tail : new String[]{"g1:a:100:1:fire", "g1:h:100:0", "g1:h:100:0:missing",
                "g1:h:100:0:bad id", "g1:a:999:0", "g1:a:100:x", "g1:a:100:1,more", "g2:a:100:0"}) {
            assertEquals(LEGACY, PadLayout.parse(LEGACY + ",," + tail).serialize());
        }
        String enabled = LEGACY + ",,g1:a:100:0";
        assertNull(PadGyroConfig.owner(PadLayout.parse(enabled.replace("look_mouse", "move_stick"))));
        PadLayout two = PadLayout.parse(enabled + enabled.substring(2).replace("zone1", "zone2"));
        assertFalse(two.serialize().contains("g1:"));
        PadGyroConfig.select(two, two.touchZone("zone1"), PadGyroConfig.always());
        PadGyroConfig.select(two, two.touchZone("zone2"), PadGyroConfig.always());
        assertNull(two.touchZone("zone1").gyro);
        assertEquals("zone2", PadGyroConfig.owner(PadLayout.parse(two.serialize())).id);
    }

    private static class Mouse implements PadTouchZoneHandler.PointerOut {
        int x, y;
        @Override public void move(int dx, int dy) { x += dx; y += dy; }
        @Override public void tap(int button) { fail("Gyro generated a tap"); }
    }

    @Test public void rotationFractionalMouseIntegrationAndAccelerationAreRateIndependent() {
        int[][] expected = {{-40, -20}, {-20, 40}, {40, 20}, {20, -40}};
        for (int hz : new int[]{50, 100, 200}) {
            for (int rotation = 0; rotation < 4; rotation++) {
                for (boolean invert : new boolean[]{false, true}) {
                    PadTouchZone zone = new PadTouchZone();
                    zone.gyro = PadGyroConfig.always();
                    zone.invertY = invert;
                    Mouse mouse = new Mouse();
                    PadGyroAim aim = new PadGyroAim(zone, mouse, null);
                    for (int i = 0; i <= hz; i++) aim.sample(1 + i * (1_000_000_000L / hz), rotation, .02f, .04f);
                    assertEquals(expected[rotation][0], mouse.x);
                    assertEquals(expected[rotation][1] * (invert ? -1 : 1), mouse.y);
                }
            }
            PadTouchZone zone = new PadTouchZone();
            zone.gyro = PadGyroConfig.always().tune(200, true);
            Mouse mouse = new Mouse();
            PadGyroAim aim = new PadGyroAim(zone, mouse, null);
            for (int i = 0; i <= hz; i++) aim.sample(1 + i * (1_000_000_000L / hz), 0, 0, -1);
            assertEquals(3000, mouse.x);
        }
    }

    @Test public void stickUsesRateAndResetsOnInvalidOrDiscontinuousTime() {
        PadTouchZone zone = new PadTouchZone();
        zone.kind = PadTouchZone.Kind.LOOK_STICK;
        zone.gyro = PadGyroConfig.always();
        float[] stick = new float[2];
        PadGyroAim aim = new PadGyroAim(zone, null, (right, x, y) -> {
            assertTrue(right);
            stick[0] = x;
            stick[1] = y;
        });
        aim.sample(1, 0, 1, -1);
        aim.sample(10_000_001, 0, 1, -1);
        assertArrayEquals(new float[]{.5f, .5f}, stick, 0);
        aim.sample(15_000_001, 0, 1, -1);
        assertArrayEquals(new float[]{.5f, .5f}, stick, 0);
        aim.sample(200_000_001, 0, 1, -1);
        assertArrayEquals(new float[2], stick, 0);
        aim.sample(210_000_001, 0, 4, -3);
        assertArrayEquals(new float[]{.6f, .8f}, stick, .0001f);
        aim.sample(220_000_001, 0, Float.NaN, 0);
        assertArrayEquals(new float[2], stick, 0);
        aim.sample(230_000_001, 0, 1, 0);
        aim.sample(240_000_001, 0, 1, 0);
        aim.sample(235_000_001, 0, 1, 0);
        assertArrayEquals(new float[2], stick, 0);
    }
}
