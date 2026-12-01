package com.phonebridge.app;

import android.Manifest;
import android.app.Activity;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.graphics.Typeface;
import android.graphics.drawable.GradientDrawable;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.PowerManager;
import android.provider.Settings;
import android.text.InputType;
import android.view.Gravity;
import android.view.View;
import android.widget.Button;
import android.widget.EditText;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.TextView;
import android.widget.Toast;

public final class MainActivity extends Activity {
    private TextView statusTitle;
    private TextView statusSub;
    private View statusDot;
    private TextView permSummary;
    private EditText ipInput;
    private EditText codeInput;

    private final BroadcastReceiver statusRx = new BroadcastReceiver() {
        @Override
        public void onReceive(Context context, Intent intent) {
            refreshUi();
        }
    };

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);

        ScrollView scroll = new ScrollView(this);
        scroll.setBackgroundColor(Color.parseColor("#111419"));

        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        int pad = dp(20);
        root.setPadding(pad, dp(36), pad, dp(32));
        scroll.addView(root);

        // Header
        TextView title = new TextView(this);
        title.setText("PhoneBridge");
        title.setTextColor(Color.parseColor("#F3F5F9"));
        title.setTextSize(26);
        title.setTypeface(null, Typeface.BOLD);
        root.addView(title);

        TextView subtitle = new TextView(this);
        subtitle.setText("초경량 로컬 양방향 클립보드 · 사진 즉시 전달");
        subtitle.setTextColor(Color.parseColor("#98A3B8"));
        subtitle.setTextSize(13);
        subtitle.setPadding(0, dp(4), 0, dp(18));
        root.addView(subtitle);

        // Status card
        LinearLayout statusCard = makeCard();
        LinearLayout statusRow = new LinearLayout(this);
        statusRow.setOrientation(LinearLayout.HORIZONTAL);
        statusRow.setGravity(Gravity.CENTER_VERTICAL);

        statusDot = new View(this);
        LinearLayout.LayoutParams dotLp = new LinearLayout.LayoutParams(dp(14), dp(14));
        dotLp.rightMargin = dp(10);
        statusDot.setLayoutParams(dotLp);
        statusRow.addView(statusDot);

        statusTitle = new TextView(this);
        statusTitle.setTextColor(Color.parseColor("#F3F5F9"));
        statusTitle.setTextSize(17);
        statusTitle.setTypeface(null, Typeface.BOLD);
        statusRow.addView(statusTitle);
        statusCard.addView(statusRow);

        statusSub = new TextView(this);
        statusSub.setTextColor(Color.parseColor("#98A3B8"));
        statusSub.setTextSize(13);
        statusSub.setPadding(0, dp(6), 0, dp(12));
        statusCard.addView(statusSub);

        LinearLayout btnRow = new LinearLayout(this);
        btnRow.setOrientation(LinearLayout.HORIZONTAL);
        Button sendClipBtn = makeButton("PC로 클립보드 보내기", "#3B82F6", "#FFFFFF");
        sendClipBtn.setOnClickListener(v -> {
            PhoneBridgeService svc = PhoneBridgeService.getInstance();
            if (svc != null && PhoneBridgeService.IS_CONNECTED && svc.getClipHelper() != null
                    && svc.getClipHelper().readNowAndEmit(true)) {
                Toast.makeText(this, "노트북으로 전송했습니다!", Toast.LENGTH_SHORT).show();
            } else {
                Toast.makeText(this, "클립보드가 비어 있거나 연결 대기 중입니다", Toast.LENGTH_SHORT).show();
            }
        });
        LinearLayout.LayoutParams b1 = new LinearLayout.LayoutParams(0, dp(42), 1f);
        b1.rightMargin = dp(8);
        btnRow.addView(sendClipBtn, b1);

        Button reconBtn = makeButton("재연결", "#262D3B", "#F3F5F9");
        reconBtn.setOnClickListener(v -> {
            startForegroundService(new Intent(this, PhoneBridgeService.class).setAction(PhoneBridgeService.ACTION_RECONNECT));
            Toast.makeText(this, "재연결 시도 중...", Toast.LENGTH_SHORT).show();
        });
        btnRow.addView(reconBtn, new LinearLayout.LayoutParams(dp(92), dp(42)));
        statusCard.addView(btnRow);
        root.addView(statusCard);

        // Wireless Pairing Card (for main phone Wi-Fi pairing)
        LinearLayout pairCard = makeCard();
        TextView pTitle = new TextView(this);
        pTitle.setText("노트북과 무선 연결 (Wi-Fi 페어링)");
        pTitle.setTextColor(Color.parseColor("#F3F5F9"));
        pTitle.setTextSize(15);
        pTitle.setTypeface(null, Typeface.BOLD);
        pTitle.setPadding(0, 0, 0, dp(8));
        pairCard.addView(pTitle);

        ipInput = makeInput("노트북 IP (예: 203.0.113.10)", InputType.TYPE_CLASS_TEXT);
        if (!Prefs.getHosts(this).isEmpty()) {
            ipInput.setText(Prefs.getHosts(this).get(0));
        }
        pairCard.addView(ipInput);

        codeInput = makeInput("노트북 화면의 6자리 코드 입력", InputType.TYPE_CLASS_NUMBER);
        pairCard.addView(codeInput);

        Button pairBtn = makeButton("페어링 및 연결", "#4CD68A", "#0A1811");
        pairBtn.setOnClickListener(v -> {
            String host = ipInput.getText().toString().trim();
            String code = codeInput.getText().toString().trim();
            if (host.isEmpty() || code.length() != 6) {
                Toast.makeText(this, "노트북 IP와 6자리 코드를 입력하세요", Toast.LENGTH_SHORT).show();
                return;
            }
            Intent svc = new Intent(this, PhoneBridgeService.class);
            svc.setAction(PhoneBridgeService.ACTION_PAIR_CODE);
            svc.putExtra("host", host);
            svc.putExtra("port", CryptoProtocol.DEFAULT_PORT);
            svc.putExtra("code", code);
            startForegroundService(svc);
            Toast.makeText(this, "노트북에 연결 중...", Toast.LENGTH_SHORT).show();
        });
        LinearLayout.LayoutParams pbLp = new LinearLayout.LayoutParams(LinearLayout.LayoutParams.MATCH_PARENT, dp(42));
        pbLp.topMargin = dp(8);
        pairCard.addView(pairBtn, pbLp);
        root.addView(pairCard);

        // Permissions Checklist Card
        LinearLayout permCard = makeCard();
        TextView permTitle = new TextView(this);
        permTitle.setText("백그라운드 안정성 · 권한 설정");
        permTitle.setTextColor(Color.parseColor("#F3F5F9"));
        permTitle.setTextSize(15);
        permTitle.setTypeface(null, Typeface.BOLD);
        permCard.addView(permTitle);

        permSummary = new TextView(this);
        permSummary.setTextColor(Color.parseColor("#98A3B8"));
        permSummary.setTextSize(12.5f);
        permSummary.setPadding(0, dp(6), 0, dp(10));
        permCard.addView(permSummary);

        Button grantRuntime = makeButton("1. 사진 · 알림 권한 허용", "#262D3B", "#F3F5F9");
        grantRuntime.setOnClickListener(v -> requestRuntimePerms());
        permCard.addView(grantRuntime, makeBtnMargin());

        Button grantOverlay = makeButton("2. 다른 앱 위에 표시 (자동 클립보드 핵심)", "#262D3B", "#F3F5F9");
        grantOverlay.setOnClickListener(v -> {
            Intent i = new Intent(Settings.ACTION_MANAGE_OVERLAY_PERMISSION, Uri.parse("package:" + getPackageName()));
            startActivity(i);
        });
        permCard.addView(grantOverlay, makeBtnMargin());

        Button grantAcc = makeButton("3. 접근성 설정 (무선 백그라운드 복사 감지)", "#262D3B", "#F3F5F9");
        grantAcc.setOnClickListener(v -> startActivity(new Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS)));
        permCard.addView(grantAcc, makeBtnMargin());

        Button grantBattery = makeButton("4. 배터리 최적화 제외 (끊김 방지)", "#262D3B", "#F3F5F9");
        grantBattery.setOnClickListener(v -> {
            Intent i = new Intent(Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS, Uri.parse("package:" + getPackageName()));
            try { startActivity(i); } catch (Exception ignored) {}
        });
        permCard.addView(grantBattery, makeBtnMargin());

        root.addView(permCard);
        setContentView(scroll);

        if (Prefs.isPaired(this)) {
            startForegroundService(new Intent(this, PhoneBridgeService.class));
        }
    }

    private void requestRuntimePerms() {
        java.util.List<String> perms = new java.util.ArrayList<>();
        if (Build.VERSION.SDK_INT >= 33) {
            perms.add(Manifest.permission.READ_MEDIA_IMAGES);
            perms.add(Manifest.permission.POST_NOTIFICATIONS);
        } else {
            perms.add(Manifest.permission.READ_EXTERNAL_STORAGE);
        }
        requestPermissions(perms.toArray(new String[0]), 101);
    }

    @Override
    protected void onResume() {
        super.onResume();
        IntentFilter f = new IntentFilter("com.phonebridge.app.STATUS_CHANGED");
        if (Build.VERSION.SDK_INT >= 33) {
            registerReceiver(statusRx, f, Context.RECEIVER_NOT_EXPORTED);
        } else {
            registerReceiver(statusRx, f);
        }
        // Automatically sync current clipboard whenever user opens the app
        PhoneBridgeService svc = PhoneBridgeService.getInstance();
        if (svc != null && svc.getClipHelper() != null) {
            svc.getClipHelper().readInForegroundNow();
        }
        refreshUi();
    }

    @Override
    protected void onPause() {
        super.onPause();
        try { unregisterReceiver(statusRx); } catch (Exception ignored) {}
    }

    private void refreshUi() {
        boolean conn = PhoneBridgeService.IS_CONNECTED;
        GradientDrawable dot = new GradientDrawable();
        dot.setShape(GradientDrawable.OVAL);
        dot.setColor(Color.parseColor(conn ? "#4CD68A" : (Prefs.isPaired(this) ? "#FF5C5C" : "#626E84")));
        statusDot.setBackground(dot);

        statusTitle.setText(conn ? ("연결됨 · " + PhoneBridgeService.CURRENT_TRANSPORT) : "연결 대기 중");
        statusSub.setText(PhoneBridgeService.STATUS_DETAIL + "\n기기 ID: " + Prefs.getDeviceId(this));

        boolean photoOk = Build.VERSION.SDK_INT >= 34
                ? (checkSelfPermission(Manifest.permission.READ_MEDIA_IMAGES) == PackageManager.PERMISSION_GRANTED
                   || checkSelfPermission("android.permission.READ_MEDIA_VISUAL_USER_SELECTED") == PackageManager.PERMISSION_GRANTED)
                : (Build.VERSION.SDK_INT >= 33
                   ? checkSelfPermission(Manifest.permission.READ_MEDIA_IMAGES) == PackageManager.PERMISSION_GRANTED
                   : checkSelfPermission(Manifest.permission.READ_EXTERNAL_STORAGE) == PackageManager.PERMISSION_GRANTED);
        boolean ovOk = Settings.canDrawOverlays(this);
        PhoneBridgeService svc = PhoneBridgeService.getInstance();
        boolean logsOk = svc != null && svc.getClipHelper() != null
                ? svc.getClipHelper().isLogcatWatcherActive()
                : (Build.VERSION.SDK_INT < 33
                   && checkSelfPermission(Manifest.permission.READ_LOGS) == PackageManager.PERMISSION_GRANTED);
        boolean accOk = ClipboardAccessibilityService.isRunning();
        PowerManager pm = (PowerManager) getSystemService(Context.POWER_SERVICE);
        boolean batOk = pm != null && pm.isIgnoringBatteryOptimizations(getPackageName());

        String clipDetectLabel;
        if (accOk && ovOk) {
            clipDetectLabel = "✓ 자동 (접근성)";
        } else if (logsOk && ovOk) {
            clipDetectLabel = "✓ 자동 (READ_LOGS)";
        } else if (!accOk && Build.VERSION.SDK_INT >= 33) {
            clipDetectLabel = "✗ 접근성 꺼짐 (3번 설정 필요)";
        } else if (!ovOk) {
            clipDetectLabel = "✗ 오버레이 필요 (2번 설정)";
        } else {
            clipDetectLabel = "수동 (알림/타일)";
        }

        permSummary.setText(
                "사진 접근: " + (photoOk ? "✓ 허용" : "✗ 필요")
                        + "  |  오버레이: " + (ovOk ? "✓ 허용" : "✗ 필요")
                        + "\n복사 감지: " + clipDetectLabel
                        + "  |  배터리 제외: " + (batOk ? "✓ 허용" : "권장")
        );
    }

    private LinearLayout makeCard() {
        LinearLayout ll = new LinearLayout(this);
        ll.setOrientation(LinearLayout.VERTICAL);
        GradientDrawable bg = new GradientDrawable();
        bg.setColor(Color.parseColor("#181C24"));
        bg.setCornerRadius(dp(12));
        bg.setStroke(dp(1), Color.parseColor("#2B3343"));
        ll.setBackground(bg);
        int p = dp(16);
        ll.setPadding(p, p, p, p);
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lp.bottomMargin = dp(14);
        ll.setLayoutParams(lp);
        return ll;
    }

    private EditText makeInput(String hint, int inputType) {
        EditText et = new EditText(this);
        et.setHint(hint);
        et.setHintTextColor(Color.parseColor("#626E84"));
        et.setTextColor(Color.parseColor("#F3F5F9"));
        et.setInputType(inputType);
        et.setSingleLine(true);
        GradientDrawable bg = new GradientDrawable();
        bg.setColor(Color.parseColor("#111419"));
        bg.setCornerRadius(dp(8));
        bg.setStroke(dp(1), Color.parseColor("#2B3343"));
        et.setBackground(bg);
        et.setPadding(dp(12), dp(10), dp(12), dp(10));
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, LinearLayout.LayoutParams.WRAP_CONTENT);
        lp.bottomMargin = dp(8);
        et.setLayoutParams(lp);
        return et;
    }

    private Button makeButton(String text, String bgHex, String fgHex) {
        Button b = new Button(this);
        b.setText(text);
        b.setAllCaps(false);
        b.setTextColor(Color.parseColor(fgHex));
        b.setTextSize(13.5f);
        b.setTypeface(null, Typeface.BOLD);
        GradientDrawable bg = new GradientDrawable();
        bg.setColor(Color.parseColor(bgHex));
        bg.setCornerRadius(dp(8));
        b.setBackground(bg);
        return b;
    }

    private LinearLayout.LayoutParams makeBtnMargin() {
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(
                LinearLayout.LayoutParams.MATCH_PARENT, dp(40));
        lp.bottomMargin = dp(8);
        return lp;
    }

    private int dp(int v) {
        return Math.round(v * getResources().getDisplayMetrics().density);
    }
}
