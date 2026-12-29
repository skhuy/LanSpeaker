package io.github.skhuy.lanspeaker;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import okio.ByteString;

final class WireAudio {
    static final int RESUME = 2;
    private static final int AUD2_HEADER = 24;
    private static final int MIC1_HEADER = 16;

    record Mix(String channel, float gain, boolean muted) {
        static final Mix DEFAULT = new Mix("stereo", 1f, false);
    }

    record Packet(int rate, int flags, float[] stereo) {}

    static Packet readSpeaker(ByteString bytes, Mix mix) {
        if (bytes.size() <= AUD2_HEADER || bytes.size() > 128 * 1024
                || (bytes.size() - AUD2_HEADER) % 8 != 0) return null;
        ByteBuffer data = bytes.asByteBuffer().order(ByteOrder.LITTLE_ENDIAN);
        if (data.getInt() != 0x32445541) return null; // AUD2
        data.position(16);
        int rate = data.getInt();
        int channels = data.getShort();
        int flags = Short.toUnsignedInt(data.getShort());
        if (rate < 8_000 || rate > 192_000 || channels != 2) return null;

        float[] stereo = new float[data.remaining() / Float.BYTES];
        if (!mix.muted()) {
            for (int index = 0; index < stereo.length; index += 2) {
                float left = finite(data.getFloat());
                float right = finite(data.getFloat());
                switch (mix.channel()) {
                    case "left" -> right = left;
                    case "right" -> left = right;
                    case "mono" -> left = right = (left + right) * 0.5f;
                    default -> { }
                }
                stereo[index] = clamp(left * mix.gain());
                stereo[index + 1] = clamp(right * mix.gain());
            }
        }
        return new Packet(rate, flags, stereo);
    }

    static ByteString writeMicrophone(int sequence, int rate, short[] samples, int count) {
        ByteBuffer data = ByteBuffer.allocate(MIC1_HEADER + count * Float.BYTES)
                .order(ByteOrder.LITTLE_ENDIAN);
        data.putInt(0x3143494d); // MIC1
        data.putInt(sequence);
        data.putInt(rate);
        data.putShort((short) 1);
        data.putShort((short) 0);
        for (int index = 0; index < count; index++) {
            data.putFloat(samples[index] / 32768f);
        }
        return ByteString.of(data.array());
    }

    private static float finite(float sample) {
        return Float.isFinite(sample) ? sample : 0f;
    }

    private static float clamp(float sample) {
        return Math.max(-1f, Math.min(1f, sample));
    }
}
