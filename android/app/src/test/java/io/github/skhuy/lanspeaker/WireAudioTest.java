package io.github.skhuy.lanspeaker;

import static org.junit.Assert.*;

import java.nio.ByteBuffer;
import java.nio.ByteOrder;
import okio.ByteString;
import org.junit.Test;

public final class WireAudioTest {
    @Test public void readsPlaybackPacketsAndRespectsWindowsControls() {
        ByteBuffer fixture = ByteBuffer.allocate(40).order(ByteOrder.LITTLE_ENDIAN);
        fixture.putInt(0x32445541).putInt(7).putDouble(50.5);
        fixture.putInt(48000).putShort((short) 2).putShort((short) 3);
        fixture.putFloat(0.25f).putFloat(0.5f).putFloat(Float.NaN).putFloat(-0.5f);
        ByteString bytes = ByteString.of(fixture.array());
        var left = WireAudio.readSpeaker(bytes, new WireAudio.Mix("left", 2, false));
        assertEquals(48000, left.rate());
        assertEquals(3, left.flags());
        assertArrayEquals(new float[]{0.5f, 0.5f, 0, 0}, left.stereo(), 0);
        var muted = WireAudio.readSpeaker(bytes, new WireAudio.Mix("stereo", 1, true));
        assertArrayEquals(new float[4], muted.stereo(), 0);
        assertNull(WireAudio.readSpeaker(bytes.substring(0, 31), WireAudio.Mix.DEFAULT));
    }

    @Test public void sendsMonoFloatMicrophonePacketsInWindowsFormat() {
        ByteBuffer data = WireAudio.writeMicrophone(9, 48000,
                new short[]{Short.MIN_VALUE, 16384, 0}, 2)
                .asByteBuffer().order(ByteOrder.LITTLE_ENDIAN);
        assertEquals(24, data.remaining());
        assertEquals(0x3143494d, data.getInt());
        assertEquals(9, data.getInt());
        assertEquals(48000, data.getInt());
        assertEquals(1, data.getShort());
        assertEquals(0, data.getShort());
        assertEquals(-1f, data.getFloat(), 0);
        assertEquals(0.5f, data.getFloat(), 0);
    }
}
