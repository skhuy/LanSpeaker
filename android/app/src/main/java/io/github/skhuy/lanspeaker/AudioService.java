package io.github.skhuy.lanspeaker;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Binder;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.PowerManager;
import android.os.SystemClock;
import java.security.GeneralSecurityException;
import java.util.UUID;
import java.util.function.Consumer;
import javax.net.ssl.SSLException;
import okhttp3.OkHttpClient;
import okhttp3.Request;
import okhttp3.Response;
import okhttp3.WebSocket;
import okhttp3.WebSocketListener;
import okio.ByteString;
import org.json.JSONException;
import org.json.JSONObject;

public final class AudioService extends Service {
    static final String START = "io.github.skhuy.lanspeaker.START";
    static final String STOP = "io.github.skhuy.lanspeaker.STOP";
    private static final String CHANNEL = "audio_session";
    private static final int NOTIFICATION_ID = 1;
    private final Handler handler = new Handler(Looper.getMainLooper());
    private final SessionBinder binder = new SessionBinder();
    private PowerManager.WakeLock cpuLock;
    private boolean active;
    private boolean wantsSpeaker;
    private boolean wantsMic;
    private boolean ready;
    private int retryDelayMs = 1000;
    private String status = "未连接";
    private Consumer<State> observer;
    private Pairing pairing;
    private OkHttpClient client;
    private volatile WebSocket socket;
    private volatile AudioStreams.Speaker speaker;
    private AudioStreams.Microphone microphone;

    record State(boolean active, String status) {}

    final class SessionBinder extends Binder {
        void observe(Consumer<State> listener) {
            observer = listener;
            if (listener != null) listener.accept(new State(active, status));
        }
    }

    @Override public IBinder onBind(Intent intent) {
        return binder;
    }

    @Override public void onCreate() {
        super.onCreate();
        NotificationChannel channel = new NotificationChannel(CHANNEL, "LanSpeaker 音频会话",
                NotificationManager.IMPORTANCE_LOW);
        getSystemService(NotificationManager.class).createNotificationChannel(channel);
    }

    @Override public int onStartCommand(Intent intent, int flags, int startId) {
        String action = intent == null ? null : intent.getAction();
        if (STOP.equals(action)) {
            finish("已停止");
        } else if (START.equals(action) && !active) {
            try {
                startSession(intent);
            } catch (GeneralSecurityException | RuntimeException failure) {
                finish("无法启动会话：" + failure.getMessage());
            }
        }
        return START_NOT_STICKY;
    }

    private void startSession(Intent intent) throws GeneralSecurityException {
        wantsSpeaker = intent.getBooleanExtra("speaker", false);
        wantsMic = intent.getBooleanExtra("mic", false);
        int types = 0;
        if (wantsSpeaker) types |= ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK;
        if (wantsMic) types |= ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE;
        if (types == 0) throw new IllegalArgumentException("请开启音响或麦克风");

        status = "正在连接电脑…";
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            startForeground(NOTIFICATION_ID, notification(), types);
        } else {
            startForeground(NOTIFICATION_ID, notification());
        }
        active = true;
        pairing = Pairing.parse(intent.getStringExtra("pairing"));
        client = pairing.createClient();
        PowerManager power = getSystemService(PowerManager.class);
        cpuLock = power.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "LanSpeaker:audio");
        // The user explicitly starts the session and can end it from the ongoing notification.
        cpuLock.acquire();
        publish(status);
        retryDelayMs = 1000;
        connect();
    }

    private void connect() {
        if (!active) return;
        Request request = new Request.Builder().url(pairing.socketUrl).build();
        socket = client.newWebSocket(request, new WebSocketListener() {
            @Override public void onOpen(WebSocket connection, Response response) {
                handler.post(() -> {
                    if (socket != connection) return;
                    String deviceId = getPreferencesId();
                    send(connection, "hello", "deviceId", deviceId, "name", Build.MODEL,
                            "ua", "LanSpeaker Android");
                });
            }

            @Override public void onMessage(WebSocket connection, String message) {
                handler.post(() -> {
                    if (socket == connection) handleMessage(connection, message);
                });
            }

            @Override public void onMessage(WebSocket connection, ByteString packet) {
                AudioStreams.Speaker output = speaker;
                if (socket == connection && output != null) output.enqueue(packet);
            }

            @Override public void onClosing(WebSocket connection, int code, String reason) {
                handler.post(() -> disconnected(connection, null));
            }

            @Override public void onClosed(WebSocket connection, int code, String reason) {
                handler.post(() -> disconnected(connection, null));
            }

            @Override public void onFailure(WebSocket connection, Throwable failure, Response response) {
                handler.post(() -> disconnected(connection, failure));
            }
        });
        handler.postDelayed(connectTimeout, 10_000);
    }

    private final Runnable connectTimeout = () -> {
        if (!ready && socket != null) disconnected(socket, null);
    };

    private void handleMessage(WebSocket connection, String message) {
        try {
            JSONObject data = new JSONObject(message);
            switch (data.optString("type")) {
                case "init" -> {
                    if (ready) return;
                    ready = true;
                    retryDelayMs = 1000;
                    handler.removeCallbacks(connectTimeout);
                    Consumer<String> onError = error -> handler.post(() -> {
                        if (socket == connection) finish(error);
                    });
                    if (wantsSpeaker) {
                        speaker = new AudioStreams.Speaker(onError);
                        configureSpeaker(data);
                    }
                    send(connection, "stats", "playing", wantsSpeaker);
                    if (wantsMic) {
                        publish("电脑已连接，正在启动麦克风…");
                        microphone = new AudioStreams.Microphone(connection, wantsSpeaker,
                                () -> handler.post(() -> {
                                    if (socket == connection) publish(connectedStatus());
                                }), onError);
                    } else {
                        publish(connectedStatus());
                    }
                    handler.post(heartbeat);
                }
                case "config" -> configureSpeaker(data);
                case "pong" -> {
                    long elapsed = SystemClock.elapsedRealtime() - data.optLong("t0");
                    if (elapsed >= 0 && elapsed < 15_000) {
                        send(connection, "stats", "rtt_ms", elapsed, "playing", wantsSpeaker);
                    }
                }
                default -> { }
            }
        } catch (JSONException ignored) {
            // An unsupported message must not interrupt a live audio session.
        }
    }

    private final Runnable heartbeat = new Runnable() {
        @Override public void run() {
            if (socket == null || !ready) return;
            send(socket, "ping", "t0", SystemClock.elapsedRealtime());
            handler.postDelayed(this, 3000);
        }
    };

    private void configureSpeaker(JSONObject data) {
        AudioStreams.Speaker output = speaker;
        JSONObject config = data.optJSONObject("config");
        if (output == null || config == null) return;
        float gain = (float) Math.min(2.5, Math.max(0, config.optDouble("volume", 1)));
        output.configure(new WireAudio.Mix(config.optString("channel_mode", "stereo"), gain,
                config.optBoolean("muted")), data.optInt("globalLatencyMs", 50));
    }

    private void disconnected(WebSocket connection, Throwable failure) {
        if (!active || socket != connection) return;
        closeConnection();
        if (failure instanceof SSLException) {
            finish("无法验证电脑证书，请重新获取配对地址");
            return;
        }
        publish("连接中断，正在重连…");
        handler.postDelayed(this::connect, retryDelayMs);
        retryDelayMs = Math.min(retryDelayMs * 2, 8000);
    }

    private void closeConnection() {
        handler.removeCallbacks(connectTimeout);
        handler.removeCallbacks(heartbeat);
        WebSocket connection = socket;
        socket = null;
        ready = false;
        if (microphone != null) {
            microphone.close();
            microphone = null;
        }
        if (speaker != null) {
            speaker.close();
            speaker = null;
        }
        if (connection != null) connection.cancel();
    }

    private void finish(String reason) {
        cleanUp();
        publish(reason);
        stopSelf();
    }

    private void cleanUp() {
        active = false;
        handler.removeCallbacksAndMessages(null);
        closeConnection();
        if (client != null) {
            client.connectionPool().evictAll();
            client.dispatcher().executorService().shutdown();
            client = null;
        }
        if (cpuLock != null && cpuLock.isHeld()) cpuLock.release();
        cpuLock = null;
        stopForeground(STOP_FOREGROUND_REMOVE);
    }

    @Override public void onDestroy() {
        cleanUp();
        super.onDestroy();
    }

    private String getPreferencesId() {
        var prefs = getSharedPreferences("lanspeaker", MODE_PRIVATE);
        String deviceId = prefs.getString("device_id", null);
        if (deviceId != null) return deviceId;
        deviceId = "android-" + UUID.randomUUID();
        prefs.edit().putString("device_id", deviceId).apply();
        return deviceId;
    }

    private String connectedStatus() {
        if (wantsSpeaker && wantsMic) return "已连接 · 音响和麦克风运行中";
        return wantsSpeaker ? "已连接 · 音响运行中" : "已连接 · 麦克风运行中";
    }

    private void publish(String message) {
        status = message;
        if (observer != null) observer.accept(new State(active, status));
        if (active) getSystemService(NotificationManager.class).notify(NOTIFICATION_ID, notification());
    }

    private Notification notification() {
        int flags = PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE;
        PendingIntent open = PendingIntent.getActivity(this, 1,
                new Intent(this, MainActivity.class).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP), flags);
        PendingIntent stop = PendingIntent.getService(this, 2,
                new Intent(this, AudioService.class).setAction(STOP), flags);
        return new Notification.Builder(this, CHANNEL).setSmallIcon(R.drawable.ic_speaker)
                .setContentTitle("LanSpeaker").setContentText(status)
                .setContentIntent(open).setOnlyAlertOnce(true).setOngoing(true)
                .addAction(new Notification.Action.Builder(null, "停止", stop).build()).build();
    }

    private static void send(WebSocket connection, String type, Object... fields) {
        try {
            JSONObject data = new JSONObject().put("type", type);
            for (int index = 0; index < fields.length; index += 2) {
                data.put((String) fields[index], fields[index + 1]);
            }
            connection.send(data.toString());
        } catch (JSONException failure) {
            throw new IllegalArgumentException(failure);
        }
    }
}
