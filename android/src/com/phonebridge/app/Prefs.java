package com.phonebridge.app;

import android.content.Context;
import android.content.SharedPreferences;
import android.os.Build;
import java.util.ArrayList;
import java.util.List;
import java.util.UUID;

public final class Prefs {
    private static final String NAME = "phonebridge_prefs";

    private static SharedPreferences sp(Context ctx) {
        return ctx.getApplicationContext().getSharedPreferences(NAME, Context.MODE_PRIVATE);
    }

    public static String getDeviceId(Context ctx) {
        SharedPreferences p = sp(ctx);
        String id = p.getString("device_id", null);
        if (id == null || id.isEmpty()) {
            id = "android-" + UUID.randomUUID().toString().substring(0, 12);
            p.edit().putString("device_id", id).apply();
        }
        return id;
    }

    public static void setDeviceId(Context ctx, String id) {
        sp(ctx).edit().putString("device_id", id).apply();
    }

    public static String getSecretHex(Context ctx) {
        return sp(ctx).getString("secret_hex", "");
    }

    public static byte[] getSecretBytes(Context ctx) {
        String h = getSecretHex(ctx);
        if (h == null || h.length() != 64) return null;
        return CryptoProtocol.hexDecode(h);
    }

    public static boolean isPaired(Context ctx) {
        return getSecretBytes(ctx) != null;
    }

    public static void savePairing(Context ctx, String deviceId, String secretHex, String hostsCsv, int port, String hostName) {
        sp(ctx).edit()
                .putString("device_id", deviceId)
                .putString("secret_hex", secretHex)
                .putString("hosts_csv", hostsCsv != null ? hostsCsv : "")
                .putInt("port", port > 0 ? port : CryptoProtocol.DEFAULT_PORT)
                .putString("host_name", hostName != null ? hostName : "Windows-PC")
                .apply();
    }

    public static void updatePrimaryHost(Context ctx, String ip) {
        if (ip == null || ip.isEmpty() || "127.0.0.1".equals(ip)) return;
        List<String> list = getHosts(ctx);
        list.remove(ip);
        list.add(0, ip);
        while (list.size() > 6) list.remove(list.size() - 1);
        StringBuilder sb = new StringBuilder();
        for (int i = 0; i < list.size(); i++) {
            if (i > 0) sb.append(',');
            sb.append(list.get(i));
        }
        sp(ctx).edit().putString("hosts_csv", sb.toString()).apply();
    }

    public static List<String> getHosts(Context ctx) {
        String csv = sp(ctx).getString("hosts_csv", "");
        List<String> out = new ArrayList<>();
        if (csv != null && !csv.isEmpty()) {
            for (String s : csv.split(",")) {
                String t = s.trim();
                if (!t.isEmpty() && !out.contains(t)) out.add(t);
            }
        }
        return out;
    }

    public static int getPort(Context ctx) {
        return sp(ctx).getInt("port", CryptoProtocol.DEFAULT_PORT);
    }

    public static String getHostName(Context ctx) {
        return sp(ctx).getString("host_name", "Windows-PC");
    }

    public static String getDeviceName() {
        String model = Build.MODEL != null ? Build.MODEL.trim() : "Android";
        return model;
    }
}
