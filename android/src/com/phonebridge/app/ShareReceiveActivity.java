package com.phonebridge.app;

import android.app.Activity;
import android.content.ClipData;
import android.content.Intent;
import android.net.Uri;
import android.os.Bundle;
import android.widget.Toast;
import java.util.ArrayList;

/**
 * Appears directly in Android's Share Sheet & Direct Share ("노트북으로 보내기")
 * for photos, videos, PDFs, documents, ZIPs, any file, and text/URLs!
 * Opens InputStreams in-process while the temporary URI grant is held by this Activity,
 * then hands the already-open descriptors directly to PhoneBridgeService so Android 15/16
 * never rejects URI re-granting or revokes grants mid-transfer on large files.
 */
public final class ShareReceiveActivity extends Activity {
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        Intent intent = getIntent();
        if (intent == null) {
            finish();
            return;
        }

        String action = intent.getAction();
        ArrayList<Uri> uris = new ArrayList<>();

        if (Intent.ACTION_SEND.equals(action)) {
            Uri streamUri = intent.getParcelableExtra(Intent.EXTRA_STREAM);
            if (streamUri != null) {
                uris.add(streamUri);
            } else if (intent.getClipData() != null && intent.getClipData().getItemCount() > 0) {
                Uri cu = intent.getClipData().getItemAt(0).getUri();
                if (cu != null) uris.add(cu);
            }
        } else if (Intent.ACTION_SEND_MULTIPLE.equals(action)) {
            ArrayList<Uri> list = intent.getParcelableArrayListExtra(Intent.EXTRA_STREAM);
            if (list != null) {
                for (Uri u : list) {
                    if (u != null && !uris.contains(u)) uris.add(u);
                }
            }
            if (uris.isEmpty() && intent.getClipData() != null) {
                ClipData cd = intent.getClipData();
                for (int i = 0; i < cd.getItemCount(); i++) {
                    Uri cu = cd.getItemAt(i).getUri();
                    if (cu != null && !uris.contains(cu)) uris.add(cu);
                }
            }
        }

        if (!uris.isEmpty()) {
            openAndDispatchAsync(uris);
            return;
        }

        if (Intent.ACTION_SEND.equals(action)) {
            String text = intent.getStringExtra(Intent.EXTRA_TEXT);
            if (text != null && !text.isEmpty()) {
                Intent svc = new Intent(this, PhoneBridgeService.class);
                svc.setAction(PhoneBridgeService.ACTION_SHARE_TEXT);
                svc.putExtra("text", text);
                try {
                    startForegroundService(svc);
                    Toast.makeText(this, "노트북 클립보드로 전송했습니다", Toast.LENGTH_SHORT).show();
                } catch (Exception e) {
                    android.util.Log.w("PhoneBridge", "share text failed: " + e.getMessage());
                    Toast.makeText(this, "전송 실패: " + e.getMessage(), Toast.LENGTH_SHORT).show();
                }
            }
        }
        finish();
    }

    private void openAndDispatchAsync(ArrayList<Uri> uris) {
        new Thread(() -> {
            ArrayList<PhotoStore.OpenedStream> opened = new ArrayList<>(uris.size());
            String lastErr = null;
            for (Uri u : uris) {
                try {
                    opened.add(PhotoStore.openUri(this, u));
                } catch (Exception e) {
                    lastErr = e.getMessage();
                    android.util.Log.w("PhoneBridge", "open share uri failed (" + u + "): " + lastErr);
                }
            }
            if (!opened.isEmpty()) {
                PhoneBridgeService.enqueueSharedStreams(opened);
                Intent svc = new Intent(this, PhoneBridgeService.class);
                svc.setAction(PhoneBridgeService.ACTION_DRAIN_SHARED);
                try {
                    startForegroundService(svc);
                    runOnUiThread(this::finish);
                } catch (Exception e) {
                    for (PhotoStore.OpenedStream os : opened) os.close();
                    final String msg = e.getMessage();
                    android.util.Log.w("PhoneBridge", "start service for share failed: " + msg);
                    runOnUiThread(() -> {
                        Toast.makeText(this, "전송 실패: " + msg, Toast.LENGTH_SHORT).show();
                        finish();
                    });
                }
            } else {
                final String msg = lastErr != null ? lastErr : "파일을 열 수 없습니다";
                runOnUiThread(() -> {
                    Toast.makeText(this, "전송 실패: " + msg, Toast.LENGTH_SHORT).show();
                    finish();
                });
            }
        }, "pb-share-open").start();
    }
}
