package com.phonebridge.app;

import android.app.Activity;
import android.content.Intent;
import android.os.Bundle;
import android.widget.Toast;

/**
 * Translucent 1-frame foreground activity triggered by:
 *  - Persistent notification button ("PC로 클립보드 보내기")
 *  - Quick Settings Tile ("PC로 복사")
 *  - Android text selection menu (ACTION_PROCESS_TEXT)
 * Legally holds window focus on every Android version with zero special permissions.
 */
public final class ClipboardCaptureActivity extends Activity {
    private boolean handled = false;

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Intent intent = getIntent();
        if (intent != null && Intent.ACTION_PROCESS_TEXT.equals(intent.getAction())) {
            CharSequence text = intent.getCharSequenceExtra(Intent.EXTRA_PROCESS_TEXT);
            if (text != null && text.length() > 0) {
                Intent svc = new Intent(this, PhoneBridgeService.class);
                svc.setAction(PhoneBridgeService.ACTION_SHARE_TEXT);
                svc.putExtra("text", text.toString());
                startForegroundService(svc);
                Toast.makeText(this, "노트북으로 복사했습니다", Toast.LENGTH_SHORT).show();
                handled = true;
                finish();
            }
        }
    }

    @Override
    public void onWindowFocusChanged(boolean hasFocus) {
        super.onWindowFocusChanged(hasFocus);
        if (hasFocus && !handled) {
            handled = true;
            PhoneBridgeService svc = PhoneBridgeService.getInstance();
            if (svc != null && svc.getClipHelper() != null) {
                boolean ok = svc.getClipHelper().readNowAndEmit(true);
                Toast.makeText(this, ok ? "노트북 클립보드로 전송됨" : "전송할 클립보드 내용이 없습니다", Toast.LENGTH_SHORT).show();
            } else {
                startForegroundService(new Intent(this, PhoneBridgeService.class).setAction(PhoneBridgeService.ACTION_SEND_CLIP));
            }
            finish();
        }
    }
}
