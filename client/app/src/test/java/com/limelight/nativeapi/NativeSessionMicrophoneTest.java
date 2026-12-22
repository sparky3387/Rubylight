package com.limelight.nativeapi;

import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import com.limelight.nvstream.jni.Json;

import org.junit.Test;

/** GET /session tells Microphone only when another device's microphone plays on the PC. */
public class NativeSessionMicrophoneTest {
    @Test
    public void thePcsSessionSaysWhenTheMicrophoneIsBusy() {
        String session = "{\"revision\":1,\"state\":\"streaming\",\"owner\":\"you\",\"app\":null,"
                + "\"game_running\":false,\"actions\":[]";
        assertTrue(NativeSession.parse(
                Json.parseObject(session + ",\"microphone_busy\":true}")).microphoneBusy);
        // Absent from older hosts and whenever it plays.
        assertFalse(NativeSession.parse(Json.parseObject(session + "}")).microphoneBusy);
    }
}
