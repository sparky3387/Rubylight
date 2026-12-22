/**
 * Unit tests for {@link ControllerSnapshotMaps.IntMap} and {@link ControllerSnapshotMaps.SlotMap}
 * covering {@code replaceAll}, unmodifiable collection views, and {@code clear()} snapshot hygiene.
 */
package com.limelight.binding.input;

import org.junit.Test;
import org.robolectric.util.ReflectionHelpers;

import java.util.Iterator;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.concurrent.atomic.AtomicInteger;

import static org.junit.Assert.*;

/**
 * Verifies snapshot consistency and closed mutation bypasses on {@link ControllerSnapshotMaps}.
 */
public class ControllerSnapshotMapsTest {

    @Test
    public void intMapReplaceAllRefreshesSnapshotAndVersion() {
        ControllerSnapshotMaps.IntMap<String> map = new ControllerSnapshotMaps.IntMap<>(String[]::new);
        map.put(1, "alpha");
        map.put(2, "beta");
        int versionBefore = map.version();

        map.replaceAll((k, v) -> v.toUpperCase() + ":" + k);

        assertTrue("replaceAll must bump snapshot version", map.version() > versionBefore);
        assertEquals("ALPHA:1", map.getInt(1));
        assertEquals("BETA:2", map.getInt(2));
        String[] snap = map.valuesSnapshot();
        assertEquals(2, snap.length);
        assertTrue(java.util.Arrays.asList(snap).contains("ALPHA:1"));
        assertTrue(java.util.Arrays.asList(snap).contains("BETA:2"));
    }

    @Test
    public void intMapCollectionViewsRejectMutationsWithoutDesyncingSnapshot() {
        ControllerSnapshotMaps.IntMap<String> map = new ControllerSnapshotMaps.IntMap<>(String[]::new);
        map.put(10, "ten");
        map.put(20, "twenty");
        int versionBefore = map.version();

        // entrySet() iterator remove, setValue, remove, clear
        Iterator<Map.Entry<Integer, String>> entryIt = map.entrySet().iterator();
        assertTrue(entryIt.hasNext());
        Map.Entry<Integer, String> firstEntry = entryIt.next();
        assertThrows(UnsupportedOperationException.class, entryIt::remove);
        assertThrows(UnsupportedOperationException.class, () -> firstEntry.setValue("hacked"));
        assertThrows(UnsupportedOperationException.class, () -> map.entrySet().remove(firstEntry));
        assertThrows(UnsupportedOperationException.class, () -> map.entrySet().clear());

        // keySet() remove, iterator remove, clear
        Iterator<Integer> keyIt = map.keySet().iterator();
        assertTrue(keyIt.hasNext());
        keyIt.next();
        assertThrows(UnsupportedOperationException.class, keyIt::remove);
        assertThrows(UnsupportedOperationException.class, () -> map.keySet().remove(10));
        assertThrows(UnsupportedOperationException.class, () -> map.keySet().clear());

        // values() remove, iterator remove, removeIf, clear
        Iterator<String> valIt = map.values().iterator();
        assertTrue(valIt.hasNext());
        valIt.next();
        assertThrows(UnsupportedOperationException.class, valIt::remove);
        assertThrows(UnsupportedOperationException.class, () -> map.values().remove("ten"));
        assertThrows(UnsupportedOperationException.class, () -> map.values().removeIf(v -> true));
        assertThrows(UnsupportedOperationException.class, () -> map.values().clear());

        // Map and snapshot remain completely intact and synchronized.
        assertEquals(versionBefore, map.version());
        assertEquals(2, map.size());
        assertEquals(2, map.valuesSnapshot().length);
        assertEquals("ten", map.getInt(10));
        assertEquals("twenty", map.getInt(20));
    }

    @Test
    public void intMapClearRefreshesEvenIfBackingAlreadyEmptyWithStaleSnapshot() {
        ControllerSnapshotMaps.IntMap<String> map = new ControllerSnapshotMaps.IntMap<>(String[]::new);
        map.put(7, "stale");
        int versionBefore = map.version();

        // Simulate a stale snapshot while backing map is already empty.
        java.util.concurrent.ConcurrentHashMap<Integer, String> backing =
                ReflectionHelpers.getField(map, "backing");
        backing.clear();
        assertEquals(1, map.valuesSnapshot().length);

        map.clear();

        assertEquals(0, map.valuesSnapshot().length);
        assertTrue(map.isEmpty());
        assertNull(map.getInt(7));
        assertTrue("clear() must refresh stale snapshot and bump version", map.version() > versionBefore);
    }

    @Test
    public void slotMapReplaceAllViewsAndClearKeepSnapshotsInSync() {
        ControllerSnapshotMaps.SlotMap<String> map = new ControllerSnapshotMaps.SlotMap<>(String[]::new);
        map.put((short) 0, "p1");
        map.put((short) 2, "p3");

        map.replaceAll((slot, v) -> v + "-updated");
        assertEquals("p1-updated", map.getSlot((short) 0));
        assertEquals("p3-updated", map.getSlot((short) 2));
        assertEquals("p1-updated", map.bySlotSnapshot()[0]);
        assertEquals("p3-updated", map.bySlotSnapshot()[2]);
        assertEquals(2, map.valuesSnapshot().length);

        // Collection views reject all mutation attempts.
        Iterator<Map.Entry<Short, String>> entryIt = map.entrySet().iterator();
        Map.Entry<Short, String> entry = entryIt.next();
        assertThrows(UnsupportedOperationException.class, entryIt::remove);
        assertThrows(UnsupportedOperationException.class, () -> entry.setValue("mutated"));
        assertThrows(UnsupportedOperationException.class, () -> map.keySet().remove((short) 0));
        assertThrows(UnsupportedOperationException.class, () -> map.values().remove("p1-updated"));
        assertThrows(UnsupportedOperationException.class, () -> map.values().removeIf(v -> true));

        assertEquals(2, map.size());
        assertEquals(2, map.valuesSnapshot().length);

        // Simulate stale snapshot with empty backing map -> clear() must still wipe both values & bySlot.
        java.util.concurrent.ConcurrentHashMap<Short, String> backing =
                ReflectionHelpers.getField(map, "backing");
        backing.clear();
        assertEquals(2, map.valuesSnapshot().length);
        assertNotNull(map.bySlotSnapshot()[0]);

        map.clear();
        assertTrue(map.isEmpty());
        assertEquals(0, map.valuesSnapshot().length);
        assertNull(map.getSlot((short) 0));
        assertNull(map.getSlot((short) 2));
        for (String slotVal : map.bySlotSnapshot()) {
            assertNull(slotVal);
        }
    }

    @Test
    public void intMapReplaceAllRefreshesSnapshotWhenBiFunctionThrowsMidway() {
        ControllerSnapshotMaps.IntMap<String> map = new ControllerSnapshotMaps.IntMap<>(String[]::new);
        map.put(1, "alpha");
        map.put(2, "beta");
        int versionBefore = map.version();

        AtomicInteger calls = new AtomicInteger();
        int[] mutatedKey = new int[] {-1};
        assertThrows(IllegalStateException.class, () -> map.replaceAll((k, v) -> {
            if (calls.incrementAndGet() == 1) {
                mutatedKey[0] = k;
                return v.toUpperCase();
            }
            throw new IllegalStateException("fail on second entry");
        }));

        int changedKey = mutatedKey[0];
        int unchangedKey = changedKey == 1 ? 2 : 1;
        String expectedChanged = changedKey == 1 ? "ALPHA" : "BETA";
        String expectedUnchanged = unchangedKey == 1 ? "alpha" : "beta";

        assertTrue("snapshot version must bump after partial replaceAll", map.version() > versionBefore);
        assertEquals(expectedChanged, map.get(changedKey));
        assertEquals(expectedChanged, map.getInt(changedKey));
        assertEquals(expectedUnchanged, map.get(unchangedKey));
        assertEquals(expectedUnchanged, map.getInt(unchangedKey));
        String[] snap = map.valuesSnapshot();
        assertEquals(2, snap.length);
        assertTrue(java.util.Arrays.asList(snap).contains(expectedChanged));
        assertTrue(java.util.Arrays.asList(snap).contains(expectedUnchanged));
    }

    @Test
    public void intMapPutAllRefreshesSnapshotWhenPartialMutationThrows() {
        ControllerSnapshotMaps.IntMap<String> map = new ControllerSnapshotMaps.IntMap<>(String[]::new);
        map.put(1, "initial");
        int versionBefore = map.version();

        LinkedHashMap<Integer, String> partial = new LinkedHashMap<>();
        partial.put(1, "overwritten");
        partial.put(2, "inserted");
        partial.put(3, null); // ConcurrentHashMap rejects null value mid-putAll.

        assertThrows(NullPointerException.class, () -> map.putAll(partial));

        assertTrue("snapshot version must bump after partial putAll", map.version() > versionBefore);
        assertEquals(2, map.size());
        assertEquals("overwritten", map.getInt(1));
        assertEquals("inserted", map.getInt(2));
        assertNull(map.getInt(3));
        String[] snap = map.valuesSnapshot();
        assertEquals(2, snap.length);
        assertTrue(java.util.Arrays.asList(snap).contains("overwritten"));
        assertTrue(java.util.Arrays.asList(snap).contains("inserted"));

        int versionAfter = map.version();
        assertThrows(NullPointerException.class, () -> map.putAll(null));
        assertEquals(versionAfter, map.version());
    }

    @Test
    public void slotMapReplaceAllRefreshesSnapshotWhenBiFunctionThrowsMidway() {
        ControllerSnapshotMaps.SlotMap<String> map = new ControllerSnapshotMaps.SlotMap<>(String[]::new);
        map.put((short) 0, "p1");
        map.put((short) 1, "p2");

        AtomicInteger calls = new AtomicInteger();
        short[] mutatedSlot = new short[] {-1};
        assertThrows(IllegalStateException.class, () -> map.replaceAll((slot, v) -> {
            if (calls.incrementAndGet() == 1) {
                mutatedSlot[0] = slot;
                return v + "-updated";
            }
            throw new IllegalStateException("fail on second slot");
        }));

        short changedSlot = mutatedSlot[0];
        short unchangedSlot = changedSlot == 0 ? (short) 1 : (short) 0;
        String expectedChanged = changedSlot == 0 ? "p1-updated" : "p2-updated";
        String expectedUnchanged = unchangedSlot == 0 ? "p1" : "p2";

        assertEquals(expectedChanged, map.get(changedSlot));
        assertEquals(expectedChanged, map.getSlot(changedSlot));
        assertEquals(expectedChanged, map.bySlotSnapshot()[changedSlot]);
        assertEquals(expectedUnchanged, map.get(unchangedSlot));
        assertEquals(expectedUnchanged, map.getSlot(unchangedSlot));
        assertEquals(expectedUnchanged, map.bySlotSnapshot()[unchangedSlot]);
        String[] snap = map.valuesSnapshot();
        assertEquals(2, snap.length);
        assertTrue(java.util.Arrays.asList(snap).contains(expectedChanged));
        assertTrue(java.util.Arrays.asList(snap).contains(expectedUnchanged));
    }

    @Test
    public void slotMapPutAllRefreshesSnapshotWhenPartialMutationThrows() {
        ControllerSnapshotMaps.SlotMap<String> map = new ControllerSnapshotMaps.SlotMap<>(String[]::new);
        map.put((short) 0, "old0");

        LinkedHashMap<Short, String> partial = new LinkedHashMap<>();
        partial.put((short) 0, "new0");
        partial.put((short) 2, "new2");
        partial.put((short) 3, null); // ConcurrentHashMap rejects null value mid-putAll.

        assertThrows(NullPointerException.class, () -> map.putAll(partial));

        assertEquals(2, map.size());
        assertEquals("new0", map.getSlot((short) 0));
        assertEquals("new2", map.getSlot((short) 2));
        assertNull(map.getSlot((short) 3));
        assertEquals("new0", map.bySlotSnapshot()[0]);
        assertEquals("new2", map.bySlotSnapshot()[2]);
        assertNull(map.bySlotSnapshot()[3]);
        String[] snap = map.valuesSnapshot();
        assertEquals(2, snap.length);
        assertTrue(java.util.Arrays.asList(snap).contains("new0"));
        assertTrue(java.util.Arrays.asList(snap).contains("new2"));

        assertThrows(NullPointerException.class, () -> map.putAll(null));
    }
}
