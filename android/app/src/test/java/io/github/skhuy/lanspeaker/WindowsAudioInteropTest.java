package io.github.skhuy.lanspeaker;

import static org.junit.Assert.*;

import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import okhttp3.OkHttpClient;
import okhttp3.Request;
import okhttp3.RequestBody;
import okhttp3.Response;
import okhttp3.WebSocket;
import okhttp3.WebSocketListener;
import okio.ByteString;
import org.junit.Assume;
import org.junit.Test;

public final class WindowsAudioInteropTest {
    @Test public void decodesWindowsAudioAndWindowsRegistersAndroidMicPackets() throws Exception {
        String http = System.getenv("LAN_SPEAKER_ISOLATED_TEST_HTTP");
        String code = System.getenv("LAN_SPEAKER_TEST_PAIRING");
        Assume.assumeTrue(http != null && code != null);
        var desktop = new OkHttpClient();
        // The test host is a separate instance with its mic output muted.
        try (var response = desktop.newCall(new Request.Builder().url(http + "/api/global")
                .post(RequestBody.create("{\"test_tone\":\"left\"}",
                        okhttp3.MediaType.get("application/json"))).build()).execute()) {
            assertTrue(response.isSuccessful());
        }

        var pairing = Pairing.parse(code);
        var client = pairing.createClient();
        var receivedTone = new CompletableFuture<WireAudio.Packet>();
        var websocket = client.newWebSocket(new Request.Builder().url(pairing.socketUrl).build(),
                new WebSocketListener() {
                    @Override public void onOpen(WebSocket socket, Response response) {
                        socket.send("{\"type\":\"hello\",\"deviceId\":\"android-interop-test\"}");
                    }

                    @Override public void onMessage(WebSocket socket, String message) {
                        if (message.contains("\"init\"")) {
                            short[] input = {8192, 8192, 8192, 8192};
                            socket.send(WireAudio.writeMicrophone(0, 48000, input, input.length));
                        }
                    }

                    @Override public void onMessage(WebSocket socket, ByteString bytes) {
                        var packet = WireAudio.readSpeaker(bytes, WireAudio.Mix.DEFAULT);
                        if (packet != null && (packet.flags() & 1) != 0) receivedTone.complete(packet);
                    }

                    @Override public void onFailure(WebSocket socket, Throwable error, Response response) {
                        receivedTone.completeExceptionally(error);
                    }
                });
        try {
            var tone = receivedTone.get(10, TimeUnit.SECONDS);
            assertTrue(tone.stereo().length >= 2);
            boolean detected = false;
            for (int attempt = 0; attempt < 20 && !detected; attempt++) {
                try (var response = desktop.newCall(new Request.Builder()
                        .url(http + "/api/info").build()).execute()) {
                    assertTrue(response.isSuccessful());
                    String info = response.body().string();
                    detected = info.contains("\"id\":\"android-interop-test\"")
                            && info.contains("\"mic_active\":true");
                }
                if (!detected) Thread.sleep(100);
            }
            assertTrue("Windows should show an active microphone", detected);
        } finally {
            websocket.cancel();
            client.dispatcher().executorService().shutdown();
            desktop.dispatcher().executorService().shutdown();
            desktop.connectionPool().evictAll();
        }
    }
}
