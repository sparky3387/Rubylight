/**
 * Zero-allocation snapshot-backed {@link java.util.concurrent.ConcurrentMap} implementations for
 * controller hot paths (200–1000 Hz input, gyro, touch, haptics, and USB audio routing).
 *
 * <p>Every map mutation refreshes an immutable volatile snapshot so callers can iterate arrays and
 * perform primitive {@code int}/{@code short} lookups without allocating {@code ValueIterator}s or
 * boxing {@link Integer}/{@link Short} keys. Collection views ({@link #entrySet()},
 * {@link #keySet()}, {@link #values()}) are unmodifiable so callers cannot mutate the backing map
 * behind the snapshot's back.
 */
package com.limelight.binding.input;

import java.util.AbstractMap;
import java.util.Arrays;
import java.util.Collection;
import java.util.Collections;
import java.util.Map;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.ConcurrentMap;
import java.util.function.BiConsumer;
import java.util.function.BiFunction;
import java.util.function.Function;
import java.util.function.IntFunction;

/**
 * Snapshot-backed concurrent maps keyed by Android device id ({@code int}) or controller slot
 * ({@code short} in {@code 0..15}).
 */
final class ControllerSnapshotMaps {
    private ControllerSnapshotMaps() {
    }

    static final class IntMap<V> extends AbstractMap<Integer, V> implements ConcurrentMap<Integer, V> {
        private static final int LINEAR_SCAN_LIMIT = 16;

        private static final class Snapshot<V> {
            final int[] keys;
            final V[] values;
            final int version;

            Snapshot(int[] keys, V[] values, int version) {
                this.keys = keys;
                this.values = values;
                this.version = version;
            }
        }

        private final ConcurrentHashMap<Integer, V> backing = new ConcurrentHashMap<>();
        private final Object snapshotLock = new Object();
        private final IntFunction<V[]> arrayFactory;
        private volatile Snapshot<V> snapshot;

        IntMap(IntFunction<V[]> arrayFactory) {
            this.arrayFactory = arrayFactory;
            this.snapshot = new Snapshot<>(new int[0], arrayFactory.apply(0), 0);
        }

        V[] valuesSnapshot() {
            return snapshot.values;
        }

        int version() {
            return snapshot.version;
        }

        V getInt(int key) {
            Snapshot<V> snap = snapshot;
            int[] keys = snap.keys;
            if (keys.length <= LINEAR_SCAN_LIMIT) {
                for (int i = 0; i < keys.length; i++) {
                    if (keys[i] == key) {
                        return snap.values[i];
                    }
                }
                return null;
            }
            return backing.get(key);
        }

        boolean containsKeyInt(int key) {
            return getInt(key) != null;
        }

        @Override
        public int size() {
            return backing.size();
        }

        @Override
        public boolean isEmpty() {
            return snapshot.values.length == 0;
        }

        @Override
        public boolean containsKey(Object key) {
            return backing.containsKey(key);
        }

        @Override
        public boolean containsValue(Object value) {
            return backing.containsValue(value);
        }

        @Override
        public V get(Object key) {
            return backing.get(key);
        }

        @Override
        public V getOrDefault(Object key, V defaultValue) {
            return backing.getOrDefault(key, defaultValue);
        }

        @Override
        public void forEach(BiConsumer<? super Integer, ? super V> action) {
            backing.forEach(action);
        }

        @Override
        public Set<Map.Entry<Integer, V>> entrySet() {
            return Collections.unmodifiableMap(backing).entrySet();
        }

        @Override
        public Set<Integer> keySet() {
            return Collections.unmodifiableSet(backing.keySet());
        }

        @Override
        public Collection<V> values() {
            return Collections.unmodifiableCollection(backing.values());
        }

        private void refreshLocked() {
            int n = backing.size();
            if (n == 0) {
                snapshot = new Snapshot<>(new int[0], arrayFactory.apply(0), snapshot.version + 1);
                return;
            }
            int[] keys = new int[n];
            V[] vals = arrayFactory.apply(n);
            int i = 0;
            for (Map.Entry<Integer, V> entry : backing.entrySet()) {
                if (i == keys.length) {
                    int grown = keys.length + Math.max(4, keys.length >> 1);
                    keys = Arrays.copyOf(keys, grown);
                    vals = Arrays.copyOf(vals, grown);
                }
                keys[i] = entry.getKey();
                vals[i] = entry.getValue();
                i++;
            }
            if (i != keys.length) {
                keys = Arrays.copyOf(keys, i);
                vals = Arrays.copyOf(vals, i);
            }
            snapshot = new Snapshot<>(keys, vals, snapshot.version + 1);
        }

        @Override
        public V put(Integer key, V value) {
            synchronized (snapshotLock) {
                V prev = backing.put(key, value);
                refreshLocked();
                return prev;
            }
        }

        @Override
        public V putIfAbsent(Integer key, V value) {
            synchronized (snapshotLock) {
                V prev = backing.putIfAbsent(key, value);
                if (prev == null) {
                    refreshLocked();
                }
                return prev;
            }
        }

        @Override
        public void putAll(Map<? extends Integer, ? extends V> m) {
            synchronized (snapshotLock) {
                boolean hadEntries = false;
                try {
                    hadEntries = !m.isEmpty();
                    backing.putAll(m);
                } finally {
                    if (hadEntries || backing.size() != snapshot.values.length) {
                        refreshLocked();
                    }
                }
            }
        }

        @Override
        public V remove(Object key) {
            synchronized (snapshotLock) {
                V prev = backing.remove(key);
                if (prev != null) {
                    refreshLocked();
                }
                return prev;
            }
        }

        @Override
        public boolean remove(Object key, Object value) {
            synchronized (snapshotLock) {
                boolean removed = backing.remove(key, value);
                if (removed) {
                    refreshLocked();
                }
                return removed;
            }
        }

        @Override
        public V replace(Integer key, V value) {
            synchronized (snapshotLock) {
                V prev = backing.replace(key, value);
                if (prev != null) {
                    refreshLocked();
                }
                return prev;
            }
        }

        @Override
        public boolean replace(Integer key, V oldValue, V newValue) {
            synchronized (snapshotLock) {
                boolean replaced = backing.replace(key, oldValue, newValue);
                if (replaced) {
                    refreshLocked();
                }
                return replaced;
            }
        }

        @Override
        public void replaceAll(BiFunction<? super Integer, ? super V, ? extends V> function) {
            synchronized (snapshotLock) {
                try {
                    backing.replaceAll(function);
                } finally {
                    refreshLocked();
                }
            }
        }

        @Override
        public void clear() {
            synchronized (snapshotLock) {
                if (!backing.isEmpty() || snapshot.values.length != 0) {
                    backing.clear();
                    refreshLocked();
                }
            }
        }

        @Override
        public V computeIfAbsent(Integer key, Function<? super Integer, ? extends V> mappingFunction) {
            synchronized (snapshotLock) {
                V before = backing.get(key);
                V after = backing.computeIfAbsent(key, mappingFunction);
                if (after != before) {
                    refreshLocked();
                }
                return after;
            }
        }

        @Override
        public V computeIfPresent(Integer key, BiFunction<? super Integer, ? super V, ? extends V> remappingFunction) {
            synchronized (snapshotLock) {
                V before = backing.get(key);
                V after = backing.computeIfPresent(key, remappingFunction);
                if (after != before) {
                    refreshLocked();
                }
                return after;
            }
        }

        @Override
        public V compute(Integer key, BiFunction<? super Integer, ? super V, ? extends V> remappingFunction) {
            synchronized (snapshotLock) {
                V before = backing.get(key);
                V after = backing.compute(key, remappingFunction);
                if (after != before) {
                    refreshLocked();
                }
                return after;
            }
        }

        @Override
        public V merge(Integer key, V value, BiFunction<? super V, ? super V, ? extends V> remappingFunction) {
            synchronized (snapshotLock) {
                V before = backing.get(key);
                V after = backing.merge(key, value, remappingFunction);
                if (after != before) {
                    refreshLocked();
                }
                return after;
            }
        }
    }

    static final class SlotMap<V> extends AbstractMap<Short, V> implements ConcurrentMap<Short, V> {
        private static final int SLOT_COUNT = ControllerHandler.MAX_GAMEPADS;

        private static final class Snapshot<V> {
            final V[] values;
            final V[] bySlot;

            Snapshot(V[] values, V[] bySlot) {
                this.values = values;
                this.bySlot = bySlot;
            }
        }

        private final ConcurrentHashMap<Short, V> backing = new ConcurrentHashMap<>();
        private final Object snapshotLock = new Object();
        private final IntFunction<V[]> arrayFactory;
        private volatile Snapshot<V> snapshot;

        SlotMap(IntFunction<V[]> arrayFactory) {
            this.arrayFactory = arrayFactory;
            this.snapshot = new Snapshot<>(arrayFactory.apply(0), arrayFactory.apply(SLOT_COUNT));
        }

        V[] valuesSnapshot() {
            return snapshot.values;
        }

        V[] bySlotSnapshot() {
            return snapshot.bySlot;
        }

        V getSlot(short slot) {
            if (slot >= 0 && slot < SLOT_COUNT) {
                return snapshot.bySlot[slot];
            }
            return backing.get(slot);
        }

        @Override
        public int size() {
            return backing.size();
        }

        @Override
        public boolean isEmpty() {
            return snapshot.values.length == 0;
        }

        @Override
        public boolean containsKey(Object key) {
            return backing.containsKey(key);
        }

        @Override
        public boolean containsValue(Object value) {
            return backing.containsValue(value);
        }

        @Override
        public V get(Object key) {
            return backing.get(key);
        }

        @Override
        public V getOrDefault(Object key, V defaultValue) {
            return backing.getOrDefault(key, defaultValue);
        }

        @Override
        public void forEach(BiConsumer<? super Short, ? super V> action) {
            backing.forEach(action);
        }

        @Override
        public Set<Map.Entry<Short, V>> entrySet() {
            return Collections.unmodifiableMap(backing).entrySet();
        }

        @Override
        public Set<Short> keySet() {
            return Collections.unmodifiableSet(backing.keySet());
        }

        @Override
        public Collection<V> values() {
            return Collections.unmodifiableCollection(backing.values());
        }

        boolean removeValue(V target) {
            synchronized (snapshotLock) {
                boolean removed = backing.values().removeIf(v -> v == target);
                if (removed) {
                    refreshLocked();
                }
                return removed;
            }
        }

        private static <V> boolean hasAnySlot(V[] bySlot) {
            for (V value : bySlot) {
                if (value != null) {
                    return true;
                }
            }
            return false;
        }

        private void refreshLocked() {
            int n = backing.size();
            V[] bySlot = arrayFactory.apply(SLOT_COUNT);
            if (n == 0) {
                snapshot = new Snapshot<>(arrayFactory.apply(0), bySlot);
                return;
            }
            V[] vals = arrayFactory.apply(n);
            int i = 0;
            for (Map.Entry<Short, V> entry : backing.entrySet()) {
                short slot = entry.getKey();
                V val = entry.getValue();
                if (slot >= 0 && slot < SLOT_COUNT) {
                    bySlot[slot] = val;
                }
                if (i == vals.length) {
                    vals = Arrays.copyOf(vals, vals.length + Math.max(4, vals.length >> 1));
                }
                vals[i++] = val;
            }
            if (i != vals.length) {
                vals = Arrays.copyOf(vals, i);
            }
            snapshot = new Snapshot<>(vals, bySlot);
        }

        @Override
        public V put(Short key, V value) {
            synchronized (snapshotLock) {
                V prev = backing.put(key, value);
                refreshLocked();
                return prev;
            }
        }

        @Override
        public V putIfAbsent(Short key, V value) {
            synchronized (snapshotLock) {
                V prev = backing.putIfAbsent(key, value);
                if (prev == null) {
                    refreshLocked();
                }
                return prev;
            }
        }

        @Override
        public void putAll(Map<? extends Short, ? extends V> m) {
            synchronized (snapshotLock) {
                boolean hadEntries = false;
                try {
                    hadEntries = !m.isEmpty();
                    backing.putAll(m);
                } finally {
                    if (hadEntries || backing.size() != snapshot.values.length) {
                        refreshLocked();
                    }
                }
            }
        }

        @Override
        public V remove(Object key) {
            synchronized (snapshotLock) {
                V prev = backing.remove(key);
                if (prev != null) {
                    refreshLocked();
                }
                return prev;
            }
        }

        @Override
        public boolean remove(Object key, Object value) {
            synchronized (snapshotLock) {
                boolean removed = backing.remove(key, value);
                if (removed) {
                    refreshLocked();
                }
                return removed;
            }
        }

        @Override
        public V replace(Short key, V value) {
            synchronized (snapshotLock) {
                V prev = backing.replace(key, value);
                if (prev != null) {
                    refreshLocked();
                }
                return prev;
            }
        }

        @Override
        public boolean replace(Short key, V oldValue, V newValue) {
            synchronized (snapshotLock) {
                boolean replaced = backing.replace(key, oldValue, newValue);
                if (replaced) {
                    refreshLocked();
                }
                return replaced;
            }
        }

        @Override
        public void replaceAll(BiFunction<? super Short, ? super V, ? extends V> function) {
            synchronized (snapshotLock) {
                try {
                    backing.replaceAll(function);
                } finally {
                    refreshLocked();
                }
            }
        }

        @Override
        public void clear() {
            synchronized (snapshotLock) {
                if (!backing.isEmpty() || snapshot.values.length != 0 || hasAnySlot(snapshot.bySlot)) {
                    backing.clear();
                    refreshLocked();
                }
            }
        }

        @Override
        public V computeIfAbsent(Short key, Function<? super Short, ? extends V> mappingFunction) {
            synchronized (snapshotLock) {
                V before = backing.get(key);
                V after = backing.computeIfAbsent(key, mappingFunction);
                if (after != before) {
                    refreshLocked();
                }
                return after;
            }
        }

        @Override
        public V computeIfPresent(Short key, BiFunction<? super Short, ? super V, ? extends V> remappingFunction) {
            synchronized (snapshotLock) {
                V before = backing.get(key);
                V after = backing.computeIfPresent(key, remappingFunction);
                if (after != before) {
                    refreshLocked();
                }
                return after;
            }
        }

        @Override
        public V compute(Short key, BiFunction<? super Short, ? super V, ? extends V> remappingFunction) {
            synchronized (snapshotLock) {
                V before = backing.get(key);
                V after = backing.compute(key, remappingFunction);
                if (after != before) {
                    refreshLocked();
                }
                return after;
            }
        }

        @Override
        public V merge(Short key, V value, BiFunction<? super V, ? super V, ? extends V> remappingFunction) {
            synchronized (snapshotLock) {
                V before = backing.get(key);
                V after = backing.merge(key, value, remappingFunction);
                if (after != before) {
                    refreshLocked();
                }
                return after;
            }
        }
    }
}
