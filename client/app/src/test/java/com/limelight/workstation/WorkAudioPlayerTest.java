/** Offline tests for Work AudioTrack playback grants and immediate teardown ordering. */
package com.limelight.workstation;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import androidx.annotation.NonNull;

import org.junit.Test;

import java.lang.reflect.Field;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Collection;
import java.util.List;
import java.util.function.LongSupplier;

/** Verifies playback gating, non-blocking writes, bounded buffers and pause/flush/release. */
public class WorkAudioPlayerTest {
    private static final class FakeSink implements WorkAudioPlayer.AudioSink {
        final List<String> events = new ArrayList<>();
        final List<short[]> writes = new ArrayList<>();
        boolean writeFails;
        boolean startFails;
        int capacity = Integer.MAX_VALUE;
        int maxPerCall = Integer.MAX_VALUE;
        int forcedReturn = Integer.MIN_VALUE;
        Runnable onStart;
        Runnable onWrite;

        @Override
        public void start() {
            events.add("start");
            if (onStart != null) onStart.run();
            if (startFails) throw new IllegalStateException("no audio device");
        }

        @Override
        public void write(@NonNull short[] samples, int offset, int count) {
            int accepted = writeNonBlocking(samples, offset, count);
            if (accepted != count) throw new IllegalStateException("short sink write");
        }

        @Override
        public int writeNonBlocking(@NonNull short[] samples, int offset, int count) {
            events.add("write:" + count);
            if (writeFails) throw new IllegalStateException("write failed");
            if (onWrite != null) onWrite.run();
            if (forcedReturn != Integer.MIN_VALUE) return forcedReturn;
            int accepted = Math.min(count, maxPerCall);
            if (capacity != Integer.MAX_VALUE) accepted = Math.min(accepted, capacity);
            if (capacity != Integer.MAX_VALUE) capacity -= accepted;
            if (accepted > 0) {
                writes.add(Arrays.copyOfRange(samples, offset, offset + accepted));
            }
            return accepted;
        }

        @Override
        public void pauseAndFlush() {
            events.add("pause+flush");
        }

        @Override
        public void release() {
            events.add("release");
        }
    }

    private static final class FakeFactory implements WorkAudioPlayer.SinkFactory {
        final List<FakeSink> sinks = new ArrayList<>();
        boolean startFails;
        boolean writeFails;
        int capacity = Integer.MAX_VALUE;
        int maxPerCall = Integer.MAX_VALUE;
        int forcedReturn = Integer.MIN_VALUE;
        Runnable onStart;
        Runnable onWrite;

        @NonNull
        @Override
        public WorkAudioPlayer.AudioSink create() {
            FakeSink sink = new FakeSink();
            sink.startFails = startFails;
            sink.writeFails = writeFails;
            sink.capacity = capacity;
            sink.maxPerCall = maxPerCall;
            sink.forcedReturn = forcedReturn;
            sink.onStart = onStart;
            sink.onWrite = onWrite;
            sinks.add(sink);
            return sink;
        }
    }

    private static short[] concatenated(List<short[]> chunks) {
        int total = 0;
        for (short[] chunk : chunks) total += chunk.length;
        short[] result = new short[total];
        int position = 0;
        for (short[] chunk : chunks) {
            System.arraycopy(chunk, 0, result, position, chunk.length);
            position += chunk.length;
        }
        return result;
    }

    private static short[] block(short marker) {
        short[] samples = new short[WorkAudioPlayer.MAX_BLOCK_SAMPLES];
        Arrays.fill(samples, marker);
        return samples;
    }

    private static List<short[]> pendingCopies(WorkAudioPlayer player) {
        try {
            Field queueField = WorkAudioPlayer.class.getDeclaredField("pending");
            queueField.setAccessible(true);
            Collection<?> queue = (Collection<?>) queueField.get(player);
            List<short[]> copies = new ArrayList<>();
            for (Object entry : queue) {
                Field samplesField = entry.getClass().getDeclaredField("samples");
                samplesField.setAccessible(true);
                copies.add((short[]) samplesField.get(entry));
            }
            return copies;
        } catch (ReflectiveOperationException failure) {
            throw new AssertionError(failure);
        }
    }

    private static void assertAllZero(short[] samples) {
        for (short sample : samples) {
            assertEquals("Pending PCM copy must be wiped", 0, sample);
        }
    }

    @Test
    public void disabledPlayerIgnoresBlocksWipesCallerSamplesAndOnlyStartsOnGrantedPlayback() {
        FakeFactory factory = new FakeFactory();
        WorkAudioPlayer player = new WorkAudioPlayer(factory);
        short[] disabledSamples = new short[]{1, 2, 3, 4};
        player.playBlock(disabledSamples);
        assertArrayEquals("Samples passed to a disabled player must be wiped",
                new short[4], disabledSamples);
        assertTrue(factory.sinks.isEmpty());
        assertFalse(player.isPlaying());
        assertFalse(player.isEnabled());

        player.setPlaybackEnabled(true);
        assertTrue(player.isEnabled());
        assertFalse("Lazy start until first block arrives", player.isPlaying());
        player.playBlock(new short[]{10, 20, 30, 40});
        assertEquals(1, factory.sinks.size());
        FakeSink sink = factory.sinks.get(0);
        assertEquals(Arrays.asList("start", "write:4"), sink.events);
        assertEquals(4, sink.writes.get(0).length);
        assertTrue(player.isPlaying());
    }

    @Test
    public void revokingGrantPausesFlushesThenReleasesImmediatelyAndIgnoresLaterBlocks() {
        FakeFactory factory = new FakeFactory();
        WorkAudioPlayer player = new WorkAudioPlayer(factory);
        player.setPlaybackEnabled(true);
        player.playBlock(new short[]{1, 2});
        FakeSink sink = factory.sinks.get(0);

        player.setPlaybackEnabled(false);
        assertEquals(Arrays.asList("start", "write:2", "pause+flush", "release"), sink.events);
        assertFalse(player.isPlaying());
        assertFalse(player.isEnabled());

        player.playBlock(new short[]{3, 4});
        assertEquals(1, factory.sinks.size());
        assertEquals(1, sink.writes.size());
    }

    @Test
    public void clearAndReleaseAlsoCallPauseFlushAndRelease() {
        FakeFactory factory = new FakeFactory();
        WorkAudioPlayer player = new WorkAudioPlayer(factory);
        player.setPlaybackEnabled(true);
        player.playBlock(new short[]{5, 6});
        FakeSink sink = factory.sinks.get(0);
        player.clear();
        assertEquals(Arrays.asList("start", "write:2", "pause+flush", "release"), sink.events);
        assertFalse(player.isEnabled());
        assertFalse(player.isPlaying());
        player.clear();
        assertEquals("Idempotent clear never double-releases", 4, sink.events.size());

        player.setPlaybackEnabled(true);
        player.playBlock(new short[]{7, 8});
        assertEquals(2, factory.sinks.size());
        FakeSink second = factory.sinks.get(1);
        player.release();
        assertEquals(Arrays.asList("start", "write:2", "pause+flush", "release"), second.events);
    }

    @Test
    public void writeAndStartFailuresReleaseTheBrokenSinkWithoutCrashing() {
        FakeFactory factory = new FakeFactory();
        factory.writeFails = true;
        WorkAudioPlayer player = new WorkAudioPlayer(factory);
        player.setPlaybackEnabled(true);
        player.playBlock(new short[]{1, 2});
        FakeSink first = factory.sinks.get(0);
        assertEquals(Arrays.asList("start", "write:2", "pause+flush", "release"), first.events);
        assertFalse(player.isPlaying());
        assertTrue(player.isEnabled());

        // Next block creates a fresh sink and succeeds once writes work again.
        factory.writeFails = false;
        player.playBlock(new short[]{3, 4});
        assertEquals(2, factory.sinks.size());
        assertEquals(Arrays.asList("start", "write:2"), factory.sinks.get(1).events);

        factory.startFails = true;
        WorkAudioPlayer failingStart = new WorkAudioPlayer(factory);
        failingStart.setPlaybackEnabled(true);
        failingStart.playBlock(new short[]{5, 6});
        FakeSink failed = factory.sinks.get(factory.sinks.size() - 1);
        assertEquals(Arrays.asList("start", "pause+flush", "release"), failed.events);
        assertFalse(failingStart.isPlaying());
    }

    @Test
    public void partialAndZeroWritesKeepExactlyOrderedUnwrittenSamples() {
        FakeFactory factory = new FakeFactory();
        factory.capacity = 3;
        WorkAudioPlayer player = new WorkAudioPlayer(factory);
        player.setPlaybackEnabled(true);

        player.playBlock(new short[]{1, 2, 3, 4});
        FakeSink sink = factory.sinks.get(0);
        assertEquals(Arrays.asList("start", "write:4", "write:1"), sink.events);
        assertEquals(1, sink.writes.size());
        assertArrayEquals(new short[]{1, 2, 3}, sink.writes.get(0));
        assertEquals(1, pendingCopies(player).size());

        // Sink is full: the next block queues behind the first block's remainder.
        player.playBlock(new short[]{5, 6, 7, 8});
        assertEquals(Arrays.asList("start", "write:4", "write:1", "write:1"), sink.events);
        assertEquals(2, pendingCopies(player).size());

        // Once space returns, the partial head and queued block drain before the new block.
        sink.capacity = 100;
        player.playBlock(new short[]{9, 10});
        assertArrayEquals(new short[]{1, 2, 3, 4, 5, 6, 7, 8, 9, 10},
                concatenated(sink.writes));
        assertTrue("No pending copy survives after a complete drain",
                pendingCopies(player).isEmpty());
    }

    @Test
    public void partialWritesCompleteWithinOneBlockWhenSinkMakesProgress() {
        FakeFactory factory = new FakeFactory();
        factory.capacity = 10;
        factory.maxPerCall = 1;
        WorkAudioPlayer player = new WorkAudioPlayer(factory);
        player.setPlaybackEnabled(true);
        player.playBlock(new short[]{1, 2, 3, 4});
        FakeSink sink = factory.sinks.get(0);
        assertEquals(4, sink.writes.size());
        player.playBlock(new short[]{5, 6, 7, 8});
        assertArrayEquals(new short[]{1, 2, 3, 4, 5, 6, 7, 8},
                concatenated(sink.writes));
        assertTrue(pendingCopies(player).isEmpty());
    }

    @Test
    public void pendingQueueIsBoundedAndDropsAndWipesOldestBlocks() {
        final long[] now = {1_000_000_000L};
        LongSupplier clock = () -> now[0];
        FakeFactory factory = new FakeFactory();
        factory.capacity = 0;
        WorkAudioPlayer player = new WorkAudioPlayer(factory, clock);
        player.setPlaybackEnabled(true);

        player.playBlock(block((short) 1));
        short[] firstCopy = pendingCopies(player).get(0);
        assertArrayEquals(block((short) 1), firstCopy);

        // Nine more 5 ms blocks exceed the eight-block pending bound; the oldest drops.
        for (int i = 2; i <= 10; i++) player.playBlock(block((short) i));
        assertAllZero(firstCopy);
        List<short[]> retained = pendingCopies(player);
        assertEquals(WorkAudioPlayer.MAX_PENDING_BLOCKS, retained.size());
        for (int i = 0; i < retained.size(); i++) {
            assertEquals("Oldest blocks are dropped first", (short) (i + 3),
                    retained.get(i)[0]);
        }

        // Drain the retained blocks plus one new block in order without touching dropped ones.
        now[0] += 1_000_000L;
        FakeSink sink = factory.sinks.get(0);
        sink.capacity = Integer.MAX_VALUE;
        player.playBlock(new short[]{99, 100});
        short[] written = concatenated(sink.writes);
        assertEquals(WorkAudioPlayer.MAX_PENDING_BLOCKS * WorkAudioPlayer.MAX_BLOCK_SAMPLES + 2,
                written.length);
        for (int i = 0; i < WorkAudioPlayer.MAX_PENDING_BLOCKS; i++) {
            assertEquals((short) (i + 3), written[i * WorkAudioPlayer.MAX_BLOCK_SAMPLES]);
        }
        assertArrayEquals(new short[]{99, 100},
                Arrays.copyOfRange(written, written.length - 2, written.length));
    }

    @Test
    public void pendingSamplesExpireAtThe50MsDeadline() {
        final long[] now = {5_000_000_000L};
        LongSupplier clock = () -> now[0];
        FakeFactory factory = new FakeFactory();
        factory.capacity = 0;
        WorkAudioPlayer player = new WorkAudioPlayer(factory, clock);
        player.setPlaybackEnabled(true);
        player.playBlock(new short[]{1, 12, 23, 34});
        short[] copy = pendingCopies(player).get(0);
        assertArrayEquals(new short[]{1, 12, 23, 34}, copy);

        now[0] += WorkAudioPlayer.PENDING_DEADLINE_NANOS;
        FakeSink sink = factory.sinks.get(0);
        sink.capacity = Integer.MAX_VALUE;
        player.playBlock(new short[]{45, 56, 67, 78});
        assertAllZero(copy);
        assertTrue(pendingCopies(player).isEmpty());
        assertArrayEquals(new short[]{45, 56, 67, 78}, concatenated(sink.writes));
    }

    @Test
    public void revokingGrantWipesPendingCopiesAndNeverPlaysThemAfterReenable() {
        FakeFactory factory = new FakeFactory();
        factory.capacity = 0;
        WorkAudioPlayer player = new WorkAudioPlayer(factory);
        player.setPlaybackEnabled(true);
        player.playBlock(new short[]{1, 2, 3, 4});
        FakeSink sink = factory.sinks.get(0);
        List<short[]> copies = pendingCopies(player);
        assertEquals(1, copies.size());
        short[] pendingCopy = copies.get(0);

        player.setPlaybackEnabled(false);
        assertEquals(Arrays.asList("start", "write:4", "pause+flush", "release"), sink.events);
        assertFalse(player.isPlaying());
        assertFalse(player.isEnabled());
        assertAllZero(pendingCopy);
        assertTrue(pendingCopies(player).isEmpty());

        factory.capacity = Integer.MAX_VALUE;
        player.setPlaybackEnabled(true);
        player.playBlock(new short[]{9, 10});
        assertEquals(2, factory.sinks.size());
        assertEquals(0, sink.writes.size());
        assertEquals(1, factory.sinks.get(1).writes.size());
        assertArrayEquals(new short[]{9, 10}, concatenated(factory.sinks.get(1).writes));
    }

    @Test
    public void clearAndReleaseAlsoWipePendingSamples() {
        FakeFactory factory = new FakeFactory();
        factory.capacity = 0;
        WorkAudioPlayer player = new WorkAudioPlayer(factory);
        player.setPlaybackEnabled(true);
        player.playBlock(new short[]{1, 2, 3, 4});
        short[] first = pendingCopies(player).get(0);
        player.clear();
        assertAllZero(first);
        assertTrue(pendingCopies(player).isEmpty());

        player.setPlaybackEnabled(true);
        player.playBlock(new short[]{5, 6, 7, 8});
        short[] second = pendingCopies(player).get(0);
        player.release();
        assertAllZero(second);
        assertTrue(pendingCopies(player).isEmpty());
    }

    @Test
    public void writeFailureDropsAndWipesPendingAudioAndRecoversWithAFreshSink() {
        FakeFactory factory = new FakeFactory();
        factory.capacity = 0;
        WorkAudioPlayer player = new WorkAudioPlayer(factory);
        player.setPlaybackEnabled(true);
        player.playBlock(new short[]{1, 2, 3, 4});
        FakeSink first = factory.sinks.get(0);
        short[] pendingCopy = pendingCopies(player).get(0);

        first.capacity = 100;
        first.writeFails = true;
        player.playBlock(new short[]{5, 6, 7, 8});
        assertTrue(first.events.contains("pause+flush"));
        assertTrue(first.events.contains("release"));
        assertTrue("The failed write must not buffer blocks for a dead sink",
                first.writes.isEmpty());
        assertFalse(player.isPlaying());
        assertTrue(player.isEnabled());
        assertAllZero(pendingCopy);
        assertTrue(pendingCopies(player).isEmpty());

        factory.capacity = Integer.MAX_VALUE;
        player.playBlock(new short[]{9, 10});
        assertEquals(2, factory.sinks.size());
        assertEquals(1, factory.sinks.get(1).writes.size());
        assertArrayEquals(new short[]{9, 10},
                concatenated(factory.sinks.get(1).writes));
    }

    @Test
    public void invalidNonBlockingWriteCountsAreHardFailures() {
        FakeFactory factory = new FakeFactory();
        factory.forcedReturn = -2;
        WorkAudioPlayer player = new WorkAudioPlayer(factory);
        player.setPlaybackEnabled(true);
        player.playBlock(new short[]{1, 2});
        FakeSink negative = factory.sinks.get(0);
        assertEquals(Arrays.asList("start", "write:2", "pause+flush", "release"),
                negative.events);
        assertFalse(player.isPlaying());
        assertTrue(player.isEnabled());
        assertTrue(pendingCopies(player).isEmpty());

        factory.forcedReturn = 3;
        player.playBlock(new short[]{3, 4});
        FakeSink overreported = factory.sinks.get(1);
        assertEquals(Arrays.asList("start", "write:2", "pause+flush", "release"),
                overreported.events);
        assertFalse(player.isPlaying());
        assertTrue(pendingCopies(player).isEmpty());
    }

    @Test
    public void expiredBlockIsDroppedAndWipedBeforeSinkStartAndWrite() {
        final long[] now = {1_000_000_000L};
        FakeFactory factory = new FakeFactory();
        WorkAudioPlayer player = new WorkAudioPlayer(factory, () -> now[0]);
        player.setPlaybackEnabled(true);

        short[] stale = {1, 2, 3, 4};
        player.playBlock(stale, 0, stale.length, now[0] - 1);
        assertTrue("Expired audio must not open a sink", factory.sinks.isEmpty());
        assertArrayEquals("Expired caller samples must be wiped", new short[4], stale);
        assertTrue(pendingCopies(player).isEmpty());
        assertFalse(player.isPlaying());
    }

    @Test
    public void slowSinkOpenDropsAndWipesSamplesWhoseOriginalDeadlineExpired() {
        final long[] now = {2_000_000_000L};
        FakeFactory factory = new FakeFactory();
        factory.onStart = () -> now[0] += 60_000_000L;
        WorkAudioPlayer player = new WorkAudioPlayer(factory, () -> now[0]);
        player.setPlaybackEnabled(true);

        short[] samples = {1, 2, 3, 4};
        player.playBlock(samples, 0, samples.length, now[0] + 50_000_000L);
        assertEquals(1, factory.sinks.size());
        FakeSink sink = factory.sinks.get(0);
        assertEquals(Arrays.asList("start", "pause+flush", "release"), sink.events);
        assertTrue("No sample may be written after a slow open exceeded its deadline",
                sink.writes.isEmpty());
        assertArrayEquals("Samples expired during the slow open must be wiped",
                new short[4], samples);
        assertFalse(player.isPlaying());
        assertTrue(pendingCopies(player).isEmpty());
    }

    @Test
    public void retryPendingDrainsFinalPartialBlockWithoutNewPlayBlock() {
        final long[] now = {3_000_000_000L};
        FakeFactory factory = new FakeFactory();
        factory.capacity = 2;
        WorkAudioPlayer player = new WorkAudioPlayer(factory, () -> now[0]);
        player.setPlaybackEnabled(true);

        short[] samples = {1, 2, 3, 4};
        player.playBlock(samples, 0, samples.length, now[0] + 50_000_000L);
        FakeSink sink = factory.sinks.get(0);
        assertArrayEquals(new short[]{1, 2}, concatenated(sink.writes));
        assertEquals(1, pendingCopies(player).size());

        sink.capacity = 100;
        now[0] += 5_000_000L;
        player.retryPending();
        assertArrayEquals("Pending samples drain even when poll returned no new audio",
                new short[]{1, 2, 3, 4}, concatenated(sink.writes));
        assertTrue(pendingCopies(player).isEmpty());
    }

    @Test
    public void pendingRetryExpiresAtTheOriginalBlockDeadline() {
        final long[] now = {4_000_000_000L};
        FakeFactory factory = new FakeFactory();
        factory.capacity = 2;
        WorkAudioPlayer player = new WorkAudioPlayer(factory, () -> now[0]);
        player.setPlaybackEnabled(true);

        short[] samples = {1, 2, 3, 4};
        player.playBlock(samples, 0, samples.length, now[0] + 50_000_000L);
        FakeSink sink = factory.sinks.get(0);
        short[] pendingCopy = pendingCopies(player).get(0);
        assertArrayEquals(new short[]{3, 4}, pendingCopy);

        sink.capacity = 100;
        now[0] += 50_000_000L;
        player.retryPending();
        assertAllZero(pendingCopy);
        assertTrue(pendingCopies(player).isEmpty());
        assertArrayEquals("Expired remainder must not be written on a later retry",
                new short[]{1, 2}, concatenated(sink.writes));
    }

    @Test
    public void partialWritesStopAtTheOriginalDeadline() {
        final long[] now = {5_000_000_000L};
        FakeFactory factory = new FakeFactory();
        factory.maxPerCall = 2;
        factory.onWrite = () -> now[0] += 60_000_000L;
        WorkAudioPlayer player = new WorkAudioPlayer(factory, () -> now[0]);
        player.setPlaybackEnabled(true);

        short[] samples = {1, 2, 3, 4};
        player.playBlock(samples, 0, samples.length, now[0] + 50_000_000L);
        FakeSink sink = factory.sinks.get(0);
        assertArrayEquals(new short[]{1, 2}, concatenated(sink.writes));
        assertEquals(Arrays.asList("start", "write:4"), sink.events);
        assertArrayEquals("Unwritten samples past the deadline are wiped",
                new short[]{1, 2, 0, 0}, samples);
        assertTrue(pendingCopies(player).isEmpty());
    }
}
