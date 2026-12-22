package com.limelight.binding.input.driver;

/** Versioned, little-endian controller audio messages. */
final class DualSenseAudioPacket {
    static final int SPEAKER = 0x5533, MICROPHONE = 0x5534, CONTROL = 0x5535;
    static final int HEADER_SIZE = 12;

    static int id(byte[] p) { return p == null || p.length < 4 ? -1 : (p[2] & 255) | ((p[3] & 255) << 8); }
    static boolean validPcm(byte[] p) {
        if (p == null || p.length < HEADER_SIZE || p[0] != 1 || p[1] != 1 || id(p) >= 16 || p[10] != 0 || p[11] != 0) return false;
        int frames = (p[8] & 255) | ((p[9] & 255) << 8);
        return frames > 0 && frames <= 240 && p.length == HEADER_SIZE + frames * 4;
    }
    static int sequence(byte[] p) {
        return (p[4] & 0xFF) | ((p[5] & 0xFF) << 8) | ((p[6] & 0xFF) << 16) | ((p[7] & 0xFF) << 24);
    }
    static boolean writePcm(int id, int sequence, byte[] pcm, int length, byte[] out) {
        if (id < 0 || id >= 16 || pcm == null || out == null || length <= 0 || length > pcm.length
                || length > 960 || (length & 3) != 0 || out.length < HEADER_SIZE + length) {
            return false;
        }
        out[0] = 1;
        out[1] = 1;
        out[2] = (byte) id;
        out[3] = (byte) (id >>> 8);
        out[4] = (byte) sequence;
        out[5] = (byte) (sequence >>> 8);
        out[6] = (byte) (sequence >>> 16);
        out[7] = (byte) (sequence >>> 24);
        int frames = length >>> 2;
        out[8] = (byte) frames;
        out[9] = (byte) (frames >>> 8);
        out[10] = 0;
        out[11] = 0;
        System.arraycopy(pcm, 0, out, HEADER_SIZE, length);
        return true;
    }
    static byte[] pcm(int id, int sequence, byte[] pcm, int length) {
        if (id < 0 || id >= 16 || pcm == null || length <= 0 || length > pcm.length || length > 960 || (length & 3) != 0) return null;
        byte[] out = new byte[HEADER_SIZE + length];
        writePcm(id, sequence, pcm, length, out);
        return out;
    }
    static byte[] status(int id, int flags) { return new byte[] {1,1,(byte)id,0,(byte)flags,0,0,0}; }
    static boolean validControl(byte[] p) {
        return p != null && id(p) >= 0 && id(p) < 16 && p[0] == 1 &&
                ((p[1] == 2 && p.length == 12 && (p[4] & 15) == 0 && (p[5] & ~3) == 0) ||
                 (p[1] == 3 && p.length == 8 && (p[4] & ~15) == 0 && p[5] == 0 && p[6] == 0 && p[7] == 0));
    }
}
