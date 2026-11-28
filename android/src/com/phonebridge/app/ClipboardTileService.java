package com.phonebridge.app;

import android.content.Intent;
import android.os.Build;
import android.service.quicksettings.Tile;
import android.service.quicksettings.TileService;

public final class ClipboardTileService extends TileService {
    @Override
    public void onStartListening() {
        super.onStartListening();
        Tile t = getQsTile();
        if (t != null) {
            t.setState(PhoneBridgeService.IS_CONNECTED ? Tile.STATE_ACTIVE : Tile.STATE_INACTIVE);
            t.setLabel("PC로 복사");
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                t.setSubtitle(PhoneBridgeService.IS_CONNECTED ? PhoneBridgeService.CURRENT_TRANSPORT : "미연결");
            }
            t.updateTile();
        }
    }

    @Override
    public void onClick() {
        super.onClick();
        Intent i = new Intent(this, ClipboardCaptureActivity.class);
        i.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        if (Build.VERSION.SDK_INT >= 34) {
            android.app.PendingIntent pi = android.app.PendingIntent.getActivity(
                    this, 200, i, android.app.PendingIntent.FLAG_IMMUTABLE);
            startActivityAndCollapse(pi);
        } else {
            startActivityAndCollapse(i);
        }
    }
}
