package io.github.skhuy.lanspeaker;

import java.security.GeneralSecurityException;
import java.security.MessageDigest;
import java.security.cert.CertificateException;
import java.security.cert.X509Certificate;
import java.util.concurrent.TimeUnit;
import javax.net.ssl.SSLContext;
import javax.net.ssl.TrustManager;
import javax.net.ssl.X509TrustManager;
import okhttp3.HttpUrl;
import okhttp3.OkHttpClient;
import okio.ByteString;

final class Pairing {
    private final HttpUrl endpoint;
    final HttpUrl socketUrl;
    private final ByteString fingerprint;

    private Pairing(HttpUrl endpoint, ByteString fingerprint) {
        this.endpoint = endpoint;
        this.socketUrl = endpoint.newBuilder().encodedPath("/ws/audio").build();
        this.fingerprint = fingerprint;
    }

    static Pairing parse(String code) {
        return parse(code, "");
    }

    static Pairing parse(String address, String enteredFingerprint) {
        HttpUrl url = address == null ? null : HttpUrl.parse(address.trim());
        if (url == null || !url.isHttps() || !url.username().isEmpty() || !url.password().isEmpty()
                || !url.encodedPath().equals("/") || url.query() != null) {
            throw new IllegalArgumentException("请输入电脑的 HTTPS 地址（例如 https://192.168.1.10:8766）");
        }
        String fragment = url.fragment();
        String fromAddress = fragment == null || fragment.isEmpty() ? ""
                : normalizeFingerprint(fragment, true);
        String separate = normalizeFingerprint(enteredFingerprint, false);
        if (!fromAddress.isEmpty() && !separate.isEmpty()
                && !fromAddress.equalsIgnoreCase(separate)) {
            throw new IllegalArgumentException("两处证书指纹不一致。请核对或清空单独的指纹栏");
        }
        String hex = fromAddress.isEmpty() ? separate : fromAddress;
        if (hex.isEmpty()) {
            throw new IllegalArgumentException("请在证书指纹栏粘贴电脑的 64 位 SHA-256 指纹");
        }
        return new Pairing(url.newBuilder().fragment(null).build(), ByteString.decodeHex(hex));
    }

    private static String normalizeFingerprint(String value, boolean requirePrefix) {
        String compact = value.replaceAll("[\\s\\p{Z}]+", "");
        if (compact.isEmpty() && !requirePrefix) return "";
        if (compact.startsWith("#")) compact = compact.substring(1);
        if (compact.regionMatches(true, 0, "sha256=", 0, "sha256=".length())) {
            compact = compact.substring("sha256=".length());
        } else if (requirePrefix) {
            throw new IllegalArgumentException("链接中的证书指纹应以 #sha256= 开头");
        }
        if (compact.matches("(?:[0-9a-fA-F]{2}:){31}[0-9a-fA-F]{2}")) {
            compact = compact.replace(":", "");
        }
        if (!compact.matches("[0-9a-fA-F]{64}")) {
            throw new IllegalArgumentException("证书指纹应包含完整的 64 位十六进制字符");
        }
        return compact;
    }

    String address() {
        return endpoint.toString();
    }

    String fingerprintHex() {
        return fingerprint.hex();
    }

    String code() {
        return endpoint.newBuilder().fragment("sha256=" + fingerprintHex()).build().toString();
    }

    OkHttpClient createClient() throws GeneralSecurityException {
        // LanSpeaker serves a self-signed certificate. Trust only the certificate
        // fingerprint copied from the Windows computer. OkHttp also checks the hostname.
        X509TrustManager trust = new X509TrustManager() {
            @Override public X509Certificate[] getAcceptedIssuers() {
                return new X509Certificate[0];
            }

            @Override public void checkClientTrusted(X509Certificate[] chain, String authType)
                    throws CertificateException {
                throw new CertificateException("Client certificates are not used");
            }

            @Override public void checkServerTrusted(X509Certificate[] chain, String authType)
                    throws CertificateException {
                if (chain == null || chain.length == 0) {
                    throw new CertificateException("Server did not send a certificate");
                }
                X509Certificate cert = chain[0];
                cert.checkValidity();
                ByteString presented = ByteString.of(cert.getEncoded()).sha256();
                if (!MessageDigest.isEqual(fingerprint.toByteArray(), presented.toByteArray())) {
                    throw new CertificateException("LanSpeaker certificate fingerprint changed");
                }
            }
        };
        SSLContext context = SSLContext.getInstance("TLS");
        context.init(null, new TrustManager[]{trust}, null);
        return new OkHttpClient.Builder()
                .sslSocketFactory(context.getSocketFactory(), trust)
                .followRedirects(false)
                .pingInterval(10, TimeUnit.SECONDS)
                .connectTimeout(6, TimeUnit.SECONDS)
                .build();
    }
}
