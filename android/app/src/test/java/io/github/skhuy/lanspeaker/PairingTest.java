package io.github.skhuy.lanspeaker;

import static org.junit.Assert.*;

import java.util.concurrent.CompletableFuture;
import java.util.concurrent.TimeUnit;
import javax.net.ssl.SSLException;
import okhttp3.Request;
import okhttp3.Response;
import okhttp3.WebSocket;
import okhttp3.WebSocketListener;
import org.junit.Assume;
import org.junit.Test;

public final class PairingTest {
    @Test public void requiresHttpsAndKeepsFingerprintOutOfRequests() {
        String fingerprint = "fb".repeat(32);
        var pairing = Pairing.parse("https://192.168.1.6:8766/#sha256=" + fingerprint);
        assertEquals("https://192.168.1.6:8766/ws/audio", pairing.socketUrl.toString());
        assertThrows(IllegalArgumentException.class,
                () -> Pairing.parse("http://192.168.1.6:8765/#sha256=" + fingerprint));
        assertThrows(IllegalArgumentException.class,
                () -> Pairing.parse("https://192.168.1.6:8766/"));
    }

    @Test public void acceptsAnAddressWithoutAFragmentWhenTheFingerprintIsSuppliedSeparately() {
        String address = "https://192.168.1.6:8766";
        String hex = "ab".repeat(32);
        var separate = Pairing.parse(address, "#SHA256=" + "AB:".repeat(31) + "AB");
        assertEquals(address + "/", separate.address());
        assertEquals(hex, separate.fingerprintHex());
        assertEquals(address + "/#sha256=" + hex, separate.code());
        assertEquals(separate.socketUrl, Pairing.parse(separate.code()).socketUrl);
        assertEquals(hex, Pairing.parse(address, "ab".repeat(16) + "\n" + "ab".repeat(16))
                .fingerprintHex());
    }

    @Test public void rejectsIncompleteOrConflictingFingerprints() {
        String address = "https://192.168.1.6:8766/";
        String hex = "ab".repeat(32);
        assertThrows(IllegalArgumentException.class, () -> Pairing.parse(address, hex.substring(2)));
        assertThrows(IllegalArgumentException.class, () -> Pairing.parse(address + "#sha256=abcd", hex));
        assertThrows(IllegalArgumentException.class,
                () -> Pairing.parse(address + "#sha256=" + hex, "ba".repeat(32)));
        assertEquals(hex, Pairing.parse(address + "#sha256=" + hex, hex).fingerprintHex());
    }

    @Test public void connectsToWindowsWithExactFingerprintAndRejectsWrongFingerprint()
            throws Exception {
        String code = System.getenv("LAN_SPEAKER_TEST_PAIRING");
        Assume.assumeTrue(code != null && !code.isEmpty());
        var parsed = Pairing.parse(code);
        var pairing = Pairing.parse(parsed.address(), parsed.fingerprintHex());
        var connected = new CompletableFuture<String>();
        var client = pairing.createClient();
        var websocket = client.newWebSocket(new Request.Builder().url(pairing.socketUrl).build(),
                new WebSocketListener() {
                    @Override public void onOpen(WebSocket socket, Response response) {
                        socket.send("{\"type\":\"ping\",\"t0\":123}");
                    }

                    @Override public void onMessage(WebSocket socket, String message) {
                        if (message.contains("\"pong\"")) connected.complete(message);
                    }

                    @Override public void onFailure(WebSocket socket, Throwable error, Response response) {
                        connected.completeExceptionally(error);
                    }
                });
        try {
            assertTrue(connected.get(10, TimeUnit.SECONDS).contains("\"t0\":123"));
        } finally {
            websocket.cancel();
            client.dispatcher().executorService().shutdown();
        }

        var wrong = Pairing.parse(code.substring(0, code.indexOf('#')) + "#sha256=" + "00".repeat(32));
        var rejected = new CompletableFuture<Throwable>();
        var untrusted = wrong.createClient();
        var rejectedSocket = untrusted.newWebSocket(new Request.Builder().url(wrong.socketUrl).build(),
                new WebSocketListener() {
                    @Override public void onOpen(WebSocket socket, Response response) {
                        rejected.completeExceptionally(new AssertionError("Incorrect fingerprint accepted"));
                    }

                    @Override public void onFailure(WebSocket socket, Throwable error, Response response) {
                        rejected.complete(error);
                    }
                });
        try {
            assertTrue(rejected.get(10, TimeUnit.SECONDS) instanceof SSLException);
        } finally {
            rejectedSocket.cancel();
            untrusted.dispatcher().executorService().shutdown();
        }
    }
}
