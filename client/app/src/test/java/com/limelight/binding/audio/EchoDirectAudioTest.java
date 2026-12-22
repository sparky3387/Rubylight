package com.limelight.binding.audio;

import com.limelight.nvstream.jni.NightjarJni;

import org.junit.Test;
import org.robolectric.util.ReflectionHelpers;

import static org.junit.Assert.*;

public class EchoDirectAudioTest {
    private static final class DirectHarness extends AndroidAudioRenderer {
        int queuedFrames = 480; // 10 ms at 48 kHz
        int directWrites;
        int arrayWrites;
        int submitCalls;
        int arraySubmitCalls;
        boolean lastWantEchoMs;

        DirectHarness() {
            this(null);
        }

        DirectHarness(HeadphoneSink sink) {
            super(null, false, sink);
            ReflectionHelpers.setField(this, "nativeAudio", 1L);
            ReflectionHelpers.setField(this, "channels", 2);
            ReflectionHelpers.setField(this, "sampleRate", EchoCanceller.RATE);
            ReflectionHelpers.setField(this, "reserveFrames", 960);
            ReflectionHelpers.setField(this, "bufferPolicy", new AudioBufferPolicy(192, 768, 384, 0, 0));
            ReflectionHelpers.setField(this, "lastBufferCheckMs", Long.MAX_VALUE);
            ReflectionHelpers.setField(this, "nextDropReportAt", Long.MAX_VALUE);
        }

        @Override long submitDirectNativeAudio(long handle, long pcmPtr, int frames, int pendingMs,
                                               int reserveFrames, int lateBoundMs, int trimAfterMs,
                                               boolean wantEchoMs, boolean needsFallback) {
            submitCalls++;
            lastWantEchoMs = wantEchoMs;
            if (pendingMs >= 100) {
                return AndroidAudioDirectTest.pack(NATIVE_DIRECT_LATE_DROPPED, queuedFrames, 0);
            }
            int echoMs = wantEchoMs ? (int)((long)queuedFrames * 1000 / sampleRate) : 0;
            return AndroidAudioDirectTest.pack(NATIVE_DIRECT_DONE, queuedFrames, echoMs);
        }

        @Override long submitArrayNativeAudio(long handle, short[] samples, int length, int pendingMs,
                                              int reserveFrames, int lateBoundMs, int trimAfterMs,
                                              boolean needsFallback) {
            arraySubmitCalls++;
            return AndroidAudioDirectTest.pack(NATIVE_DIRECT_DONE, queuedFrames, 0);
        }

        @Override
        int writeNativeAudioDirect(long pcmPtr, int frames) {
            directWrites++;
            return NATIVE_WRITE_DONE;
        }

        @Override
        int writeNativeAudio(short[] audioData, int length) {
            arrayWrites++;
            return NATIVE_WRITE_DONE;
        }

        @Override
        long uptimeMillis() {
            return 1000L;
        }
    }

    @Test
    public void directAAudioEncodesQueuedMsForRustEchoOnlyWhenCancellerActive() {
        NightjarJni.ensureLibraryLoaded();
        assertFalse(EchoCanceller.isActive());

        DirectHarness renderer = new DirectHarness();
        assertEquals(1, renderer.playDecodedAudioDirect(0x1234L, 480, 5));
        assertEquals(1, renderer.submitCalls);
        assertFalse(renderer.lastWantEchoMs);
        assertEquals(0, renderer.directWrites);
        assertEquals(0, renderer.arrayWrites);

        EchoCanceller canceller = EchoCanceller.open();
        assertNotNull(canceller);
        try {
            assertTrue(EchoCanceller.isActive());
            renderer.queuedFrames = 960; // 20 ms at 48 kHz
            int code = renderer.playDecodedAudioDirect(0x1234L, 480, 5);
            assertTrue("Active AEC3 requests echo ms in the single native call", renderer.lastWantEchoMs);
            assertEquals("Active AEC3 must keep direct AAudio and pack queued ms", 3, code & 3);
            assertEquals(20, code >> 2);
            assertEquals(2, renderer.submitCalls);
            assertEquals(0, renderer.directWrites);
            assertEquals(0, renderer.arrayWrites);
        } finally {
            canceller.close();
        }

        assertFalse(EchoCanceller.isActive());
        assertEquals(1, renderer.playDecodedAudioDirect(0x1234L, 480, 5));
        assertFalse(renderer.lastWantEchoMs);
        assertEquals(3, renderer.submitCalls);
    }

    @Test
    public void lateDropDirectPacketDoesNotReportEchoReferenceTag() {
        NightjarJni.ensureLibraryLoaded();
        DirectHarness renderer = new DirectHarness();
        EchoCanceller canceller = EchoCanceller.open();
        assertNotNull(canceller);
        try {
            // pendingMs=100 exceeds dropLate ceiling; the native crossing reports the drop.
            renderer.queuedFrames = 1920;
            int code = renderer.playDecodedAudioDirect(0x1234L, 480, 100);
            assertEquals(1, code);
            assertEquals(1, renderer.submitCalls);
            assertTrue(renderer.lastWantEchoMs);
            assertEquals(0, renderer.directWrites);
            assertEquals(Long.valueOf(1), ReflectionHelpers.<Long>getField(renderer, "lateDropped"));
        } finally {
            canceller.close();
        }
    }

    @Test
    public void crossfadeArrayPacketAfterDirectTrimFeedsActiveEchoReference() {
        NightjarJni.ensureLibraryLoaded();
        DirectHarness renderer = new DirectHarness();
        EchoCanceller canceller = EchoCanceller.open();
        assertNotNull(canceller);
        try {
            short[] head = new short[480];
            java.util.Arrays.fill(head, (short) 1000);
            short[] packet = new short[480];
            java.util.Arrays.fill(packet, (short) -1000);
            ReflectionHelpers.setField(renderer, "trimHead", head);
            ReflectionHelpers.setField(renderer, "trimHeadSamples", 480);
            assertEquals(0, renderer.playDecodedAudioDirect(0x1234L, 480, 5));
            renderer.playDecodedAudio(packet, 480, 5);
            assertEquals(1, renderer.arraySubmitCalls);
            assertEquals(0, renderer.submitCalls);
            assertEquals(0, (int) ReflectionHelpers.getField(renderer, "trimHeadSamples"));
            assertEquals(1000, packet[0]);
            assertEquals(0, packet[240]);
        } finally {
            canceller.close();
        }
    }
}
