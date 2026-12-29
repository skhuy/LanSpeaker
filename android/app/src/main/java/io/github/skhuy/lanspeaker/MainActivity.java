package io.github.skhuy.lanspeaker;

import android.Manifest;
import android.app.Activity;
import android.content.ComponentName;
import android.content.Intent;
import android.content.ServiceConnection;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.os.Build;
import android.os.Bundle;
import android.os.IBinder;
import android.text.InputType;
import android.view.View;
import android.view.WindowInsets;
import android.widget.Button;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.Switch;
import android.widget.TextView;
import android.widget.Toast;
import com.google.zxing.integration.android.IntentIntegrator;
import java.io.BufferedReader;
import java.io.IOException;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.List;

public final class MainActivity extends Activity {
    private static final int AUDIO_PERMISSIONS = 14;
    private static final int MUTED = Color.rgb(168, 180, 195);
    private static final int ACCENT = Color.rgb(128, 224, 208);
    private AudioService.SessionBinder session;
    private EditText addressField;
    private EditText fingerprintField;
    private Switch speaker;
    private Switch mic;
    private TextView status;
    private Button start;
    private Button stop;
    private Button scan;
    private boolean bound;
    private final ServiceConnection connection = new ServiceConnection() {
        @Override public void onServiceConnected(ComponentName name, IBinder service) {
            session = (AudioService.SessionBinder) service;
            session.observe(MainActivity.this::renderState);
        }

        @Override public void onServiceDisconnected(ComponentName name) {
            session = null;
            renderState(new AudioService.State(false, "未连接"));
        }
    };

    @Override public void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        var prefs = getSharedPreferences("lanspeaker", MODE_PRIVATE);
        ScrollView scroll = new ScrollView(this);
        scroll.setFillViewport(true);
        scroll.setOnApplyWindowInsetsListener((view, insets) -> {
            if (Build.VERSION.SDK_INT >= 30) {
                var bars = insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.ime());
                view.setPadding(bars.left, bars.top, bars.right, bars.bottom);
            }
            return insets;
        });

        LinearLayout content = column(24);
        content.setFocusableInTouchMode(true);
        scroll.addView(content);
        TextView title = text("LanSpeaker", 34, Color.WHITE);
        title.setTypeface(null, Typeface.BOLD);
        add(content, title, 12);
        add(content, text("无线音响和麦克风", 15, MUTED), 4);

        LinearLayout card = column(16);
        rounded(card, Color.rgb(26, 39, 52), 18);
        add(content, card, 24);
        TextView connectionLabel = text("连接电脑", 18, Color.WHITE);
        connectionLabel.setTypeface(null, Typeface.BOLD);
        add(card, connectionLabel, 0);
        scan = new Button(this);
        scan.setText("扫描配对码");
        scan.setVisibility(getPackageManager().hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY)
                ? View.VISIBLE : View.GONE);
        scan.setOnClickListener(view -> new IntentIntegrator(this)
                .setDesiredBarcodeFormats(IntentIntegrator.QR_CODE)
                .setPrompt("扫描 Windows 主控台「安卓 App」配对码")
                .setBeepEnabled(false)
                .initiateScan());
        add(card, scan, 8);
        addressField = new EditText(this);
        addressField.setId(R.id.server_address);
        addressField.setTextSize(14);
        addressField.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_VARIATION_URI);
        addressField.setHint("电脑 HTTPS 地址");
        add(card, addressField, 8);
        fingerprintField = new EditText(this);
        fingerprintField.setId(R.id.certificate_fingerprint);
        fingerprintField.setTextSize(14);
        fingerprintField.setInputType(InputType.TYPE_CLASS_TEXT | InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
                | InputType.TYPE_TEXT_FLAG_MULTI_LINE);
        fingerprintField.setMaxLines(4);
        fingerprintField.setHint("电脑证书指纹（SHA-256）");
        add(card, fingerprintField, 8);
        add(card, text("也可以把 Windows 主控台复制的完整配对链接粘贴到地址栏。", 13, MUTED), 4);
        add(card, text("手机和电脑需连在同一局域网。", 13, MUTED), 4);
        showSavedPairing(prefs.getString("pairing", ""));

        speaker = new Switch(this);
        speaker.setText("播放电脑声音");
        speaker.setChecked(prefs.getBoolean("speaker", true));
        add(card, speaker, 20);
        mic = new Switch(this);
        mic.setText("使用手机麦克风");
        mic.setChecked(prefs.getBoolean("mic", false));
        add(card, mic, 12);

        status = text("未连接", 15, ACCENT);
        status.setAccessibilityLiveRegion(View.ACCESSIBILITY_LIVE_REGION_POLITE);
        add(content, status, 20);
        start = new Button(this);
        start.setText("开始音频会话");
        start.setBackgroundTintList(android.content.res.ColorStateList.valueOf(ACCENT));
        start.setTextColor(Color.rgb(17, 25, 35));
        start.setOnClickListener(view -> requestSession());
        add(content, start, 8);
        stop = new Button(this);
        stop.setText("停止会话");
        stop.setOnClickListener(view -> startService(
                new Intent(this, AudioService.class).setAction(AudioService.STOP)));
        add(content, stop, 8);
        add(content, text("会话开始后可以锁屏。可在通知中停止会话。", 13, MUTED), 12);

        setContentView(scroll);
        renderState(new AudioService.State(false, "未连接"));
    }

    @Override public void onStart() {
        super.onStart();
        bound = bindService(new Intent(this, AudioService.class), connection, BIND_AUTO_CREATE);
    }

    @Override public void onStop() {
        if (session != null) session.observe(null);
        session = null;
        if (bound) unbindService(connection);
        bound = false;
        super.onStop();
    }

    @Override protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        var result = IntentIntegrator.parseActivityResult(requestCode, resultCode, data);
        if (result == null || result.getContents() == null) return;
        try {
            Pairing pairing = Pairing.parse(result.getContents());
            addressField.setText(pairing.address());
            fingerprintField.setText(pairing.fingerprintHex());
            Toast.makeText(this, "已读取配对码，点「开始音频会话」连接。", Toast.LENGTH_SHORT).show();
        } catch (IllegalArgumentException invalid) {
            Toast.makeText(this, "请扫描 Windows 主控台「安卓 App」配对码。", Toast.LENGTH_LONG).show();
        }
    }

    private void requestSession() {
        if (readPairing() == null) return;
        if (!speaker.isChecked() && !mic.isChecked()) {
            status.setText("请选择音响或麦克风");
            return;
        }

        List<String> permissions = new ArrayList<>();
        if (mic.isChecked() && !hasPermission(Manifest.permission.RECORD_AUDIO)) {
            permissions.add(Manifest.permission.RECORD_AUDIO);
        }
        var prefs = getSharedPreferences("lanspeaker", MODE_PRIVATE);
        if (Build.VERSION.SDK_INT >= 33 && !hasPermission(Manifest.permission.POST_NOTIFICATIONS)
                && !prefs.getBoolean("notifications_requested", false)) {
            permissions.add(Manifest.permission.POST_NOTIFICATIONS);
            prefs.edit().putBoolean("notifications_requested", true).apply();
        }
        if (permissions.isEmpty()) beginSession();
        else requestPermissions(permissions.toArray(new String[0]), AUDIO_PERMISSIONS);
    }

    @Override public void onRequestPermissionsResult(int request, String[] permissions, int[] results) {
        super.onRequestPermissionsResult(request, permissions, results);
        if (request != AUDIO_PERMISSIONS) return;
        if (results.length == 0) return;
        if (mic.isChecked() && !hasPermission(Manifest.permission.RECORD_AUDIO)) {
            status.setText("麦克风未授权。可在系统设置中授权，或关闭麦克风后仅播放。");
            return;
        }
        beginSession();
    }

    private boolean hasPermission(String permission) {
        return checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED;
    }

    private void beginSession() {
        Pairing pairing = readPairing();
        if (pairing == null) return;
        addressField.setText(pairing.address());
        fingerprintField.setText(pairing.fingerprintHex());
        String code = pairing.code();
        getSharedPreferences("lanspeaker", MODE_PRIVATE).edit().putString("pairing", code)
                .putBoolean("speaker", speaker.isChecked()).putBoolean("mic", mic.isChecked()).apply();
        startForegroundService(new Intent(this, AudioService.class).setAction(AudioService.START)
                .putExtra("pairing", code).putExtra("speaker", speaker.isChecked())
                .putExtra("mic", mic.isChecked()));
        renderState(new AudioService.State(true, "正在启动…"));
    }

    private void renderState(AudioService.State state) {
        status.setText(state.status());
        start.setVisibility(state.active() ? View.GONE : View.VISIBLE);
        stop.setVisibility(state.active() ? View.VISIBLE : View.GONE);
        addressField.setEnabled(!state.active());
        fingerprintField.setEnabled(!state.active());
        scan.setEnabled(!state.active());
        speaker.setEnabled(!state.active());
        mic.setEnabled(!state.active());
    }

    private Pairing readPairing() {
        try {
            return Pairing.parse(addressField.getText().toString(), fingerprintField.getText().toString());
        } catch (IllegalArgumentException invalid) {
            status.setText(invalid.getMessage());
            return null;
        }
    }

    private void showSavedPairing(String saved) {
        String code = saved;
        if (code.isEmpty()) {
            // Optional local build asset. A general APK has no preconfigured computer.
            try (var reader = new BufferedReader(new InputStreamReader(
                    getAssets().open("initial-pairing.txt"), StandardCharsets.UTF_8))) {
                code = reader.readLine();
            } catch (IOException missing) {
                return;
            }
        }
        try {
            Pairing pairing = Pairing.parse(code);
            addressField.setText(pairing.address());
            fingerprintField.setText(pairing.fingerprintHex());
        } catch (IllegalArgumentException invalid) {
            addressField.setText(code);
        }
    }

    private LinearLayout column(int padding) {
        LinearLayout layout = new LinearLayout(this);
        layout.setOrientation(LinearLayout.VERTICAL);
        int px = dp(padding);
        layout.setPadding(px, px, px, px);
        return layout;
    }

    private TextView text(String value, int size, int color) {
        TextView view = new TextView(this);
        view.setText(value);
        view.setTextSize(size);
        view.setTextColor(color);
        return view;
    }

    private void add(LinearLayout parent, View child, int margin) {
        LinearLayout.LayoutParams params = new LinearLayout.LayoutParams(-1, -2);
        params.topMargin = dp(margin);
        parent.addView(child, params);
    }

    private void rounded(View view, int color, int radius) {
        GradientDrawable background = new GradientDrawable();
        background.setColor(color);
        background.setCornerRadius(dp(radius));
        view.setBackground(background);
    }

    private int dp(int value) {
        return Math.round(value * getResources().getDisplayMetrics().density);
    }
}
