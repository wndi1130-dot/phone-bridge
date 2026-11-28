package com.phonebridge.app;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

public final class BootReceiver extends BroadcastReceiver {
    @Override
    public void onReceive(Context context, Intent intent) {
        if (Prefs.isPaired(context)) {
            try {
                context.startForegroundService(new Intent(context, PhoneBridgeService.class));
            } catch (Exception e) {
                android.util.Log.w("PhoneBridge", "Boot FGS deferred: " + e.getMessage());
            }
        }
    }
}
