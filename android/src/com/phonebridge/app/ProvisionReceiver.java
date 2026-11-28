package com.phonebridge.app;

import android.content.BroadcastReceiver;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;

/**
 * Protected by android.permission.DUMP (held only by ADB shell / system, never ordinary apps).
 * Used by PhoneBridge 1-click USB provisioning & automated E2E verification.
 */
public final class ProvisionReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context context, Intent intent) {
        if (intent == null) return;
        String act = intent.getAction();
        if ("com.phonebridge.app.ACTION_PROVISION".equals(act)) {
            String devId = intent.getStringExtra("device_id");
            String secret = intent.getStringExtra("secret_hex");
            String hosts = intent.getStringExtra("hosts");
            String hostName = intent.getStringExtra("host_name");
            int port = intent.getIntExtra("port", CryptoProtocol.DEFAULT_PORT);
            if (devId != null && secret != null && secret.length() == 64 && CryptoProtocol.hexDecode(secret) != null) {
                Prefs.savePairing(context, devId, secret, hosts, port, hostName);
                try {
                    Intent svc = new Intent(context, PhoneBridgeService.class);
                    svc.setAction(PhoneBridgeService.ACTION_RECONNECT);
                    context.startForegroundService(svc);
                } catch (Exception e) {
                    android.util.Log.w("PhoneBridge", "Provision FGS failed: " + e.getMessage());
                }
            }
        } else if ("com.phonebridge.app.ACTION_TEST_CLIP".equals(act)) {
            String op = intent.getStringExtra("op");
            if ("set".equals(op)) {
                String text = intent.getStringExtra("text");
                if (text != null) {
                    ClipboardManager cm = (ClipboardManager) context.getSystemService(Context.CLIPBOARD_SERVICE);
                    if (cm != null) {
                        cm.setPrimaryClip(ClipData.newPlainText("Test", text));
                    }
                    PhoneBridgeService svc = PhoneBridgeService.getInstance();
                    if (svc != null && svc.getClipHelper() != null) {
                        svc.getClipHelper().triggerBackgroundRead(50);
                    }
                }
            } else if ("dump".equals(op)) {
                PendingResult pr = goAsync();
                PhoneBridgeService svc = PhoneBridgeService.getInstance();
                if (svc != null && svc.getClipHelper() != null) {
                    svc.getClipHelper().dumpCurrentClipboard(val -> {
                        pr.setResultData(val);
                        pr.finish();
                    });
                } else {
                    pr.setResultData("");
                    pr.finish();
                }
            }
        }
    }
}
