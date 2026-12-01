package com.phonebridge.app;

import android.Manifest;
import android.content.ClipData;
import android.content.ClipDescription;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.pm.PackageManager;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.PixelFormat;
import android.net.Uri;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.provider.Settings;
import android.view.Gravity;
import android.view.View;
import android.view.WindowManager;
import java.io.BufferedReader;
import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.io.InputStreamReader;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Multi-tier Android 10-16 bidirectional clipboard engine:
 *  - PC -> Phone: Direct ClipboardManager.setPrimaryClip (text + ClipFileProvider PNG image),
 *    with 20ms transparent overlay fallback if background write is throttled.
 *  - Phone -> PC:
 *      1) ClipboardManager.OnPrimaryClipChangedListener (instant when permitted/foreground)
 *      2) Logcat ClipboardService/SemClipboard watcher (when READ_LOGS granted via 1-click USB setup)
 *      3) AccessibilityService copy trigger (works wirelessly without ADB!)
 *      4) 20ms 1x1 transparent focusable TYPE_APPLICATION_OVERLAY pulse to legally satisfy Android 10+
 *         window-focus requirement for background getPrimaryClip()!
 *      5) Foreground capture fallback via Notification button / Quick Settings Tile / Share.
 */
public final class ClipboardHelper {
    public interface Listener {
        void onLocalClipText(String text, byte[] sha256);
        void onLocalClipImage(byte[] pngBytes, byte[] sha256);
    }

    private final Context ctx;
    private final Listener listener;
    private final Handler main = new Handler(Looper.getMainLooper());
    private final ClipboardManager cm;
    private final AtomicBoolean running = new AtomicBoolean(false);
    private final AtomicBoolean overlayBusy = new AtomicBoolean(false);

    private volatile byte[] lastRemoteHash = null;
    private volatile long lastRemoteAt = 0L;
    private volatile byte[] lastSentHash = null;
    private volatile long lastSentAt = 0L;
    private volatile long lastTriggerAt = 0L;
    private volatile long lastCapturedAt = 0L;
    private volatile long lastSeenClipTimestamp = 0L;

    private Runnable pendingReadTask = null;
    private Runnable pendingRetryTask = null;
    private Thread logcatThread;
    private Process logcatProc;
    private final ClipboardManager.OnPrimaryClipChangedListener sysListener = this::onSystemClipChanged;

    public ClipboardHelper(Context ctx, Listener listener) {
        this.ctx = ctx.getApplicationContext();
        this.listener = listener;
        this.cm = (ClipboardManager) this.ctx.getSystemService(Context.CLIPBOARD_SERVICE);
    }

    public boolean isLogcatWatcherActive() {
        // Android 13+ (API 33+) gates cross-UID logcat behind LogcatManagerService interactive consent,
        // so background READ_LOGS cannot read system_server / SystemUI clipboard events.
        if (Build.VERSION.SDK_INT >= 33) return false;
        return ctx.checkSelfPermission(Manifest.permission.READ_LOGS) == PackageManager.PERMISSION_GRANTED;
    }

    public String describeReadMode() {
        boolean overlay = Settings.canDrawOverlays(ctx);
        boolean logs = isLogcatWatcherActive();
        boolean acc = ClipboardAccessibilityService.isRunning();
        if (overlay && acc && logs) return "auto(overlay+acc+logs)";
        if (overlay && acc) return "auto(overlay+acc)";
        if (overlay && logs) return "auto(overlay+logs)";
        if (overlay) return "overlay-only(acc-off)";
        if (acc) return "accessibility";
        return "manual(tile/notif)";
    }

    public void start() {
        if (!running.compareAndSet(false, true)) return;
        main.post(() -> {
            recordCurrentClipTimestamp();
            try {
                if (cm != null) cm.addPrimaryClipChangedListener(sysListener);
            } catch (Exception ignored) {}
        });
        startLogcatWatcherIfPermitted();
    }

    public void stop() {
        if (!running.compareAndSet(true, false)) return;
        main.post(() -> {
            if (pendingReadTask != null) {
                main.removeCallbacks(pendingReadTask);
                pendingReadTask = null;
            }
            if (pendingRetryTask != null) {
                main.removeCallbacks(pendingRetryTask);
                pendingRetryTask = null;
            }
            try {
                if (cm != null) cm.removePrimaryClipChangedListener(sysListener);
            } catch (Exception ignored) {}
        });
        if (logcatProc != null) {
            try { logcatProc.destroy(); } catch (Exception ignored) {}
            logcatProc = null;
        }
        if (logcatThread != null) {
            logcatThread.interrupt();
            logcatThread = null;
        }
    }

    private void startLogcatWatcherIfPermitted() {
        if (!isLogcatWatcherActive()) {
            return;
        }
        logcatThread = new Thread(() -> {
            while (running.get()) {
                Process p = null;
                try {
                    p = new ProcessBuilder(
                            "logcat", "-T", "1", "-v", "tag",
                            "ClipboardService:V", "SemClipboardToastController:V",
                            "SemClipboardService:V", "SemClipboard:V",
                            "ClipboardEx:V", "ClipboardManager:V", "SecClipboard:V", "*:S"
                    ).redirectErrorStream(true).start();
                    logcatProc = p;
                    try (BufferedReader br = new BufferedReader(new InputStreamReader(p.getInputStream()))) {
                        String line;
                        while (running.get() && (line = br.readLine()) != null) {
                            String lo = line.toLowerCase();
                            if (lo.contains("com.phonebridge.app") || lo.contains("denying clipboard access")) {
                                continue;
                            }
                            boolean isCopyEvent =
                                    lo.contains("copy toast is shown")
                                    || lo.contains("setprimaryclip")
                                    || lo.contains("adddata")
                                    || (lo.contains("clip") && (lo.contains("copy") || lo.contains("save")));
                            if (isCopyEvent) {
                                if (System.currentTimeMillis() - lastRemoteAt < 600) continue;
                                triggerBackgroundRead(90, false);
                            }
                        }
                    }
                } catch (Exception ignored) {
                    try { Thread.sleep(2000); } catch (InterruptedException e) { break; }
                } finally {
                    if (p != null) {
                        try { p.destroy(); } catch (Exception ignored) {}
                    }
                    if (logcatProc == p) logcatProc = null;
                }
            }
        }, "pb-logcat-clip");
        logcatThread.setDaemon(true);
        logcatThread.start();
    }

    private void onSystemClipChanged() {
        if (System.currentTimeMillis() - lastRemoteAt < 350) return;
        if (!readNowAndEmit()) {
            triggerBackgroundRead(60, false);
        }
    }

    public void triggerBackgroundRead(long delayMs) {
        triggerBackgroundRead(delayMs, false);
    }

    public void triggerBackgroundRead(long delayMs, boolean retryIfUnchanged) {
        long now = System.currentTimeMillis();
        if (now - lastRemoteAt < 600) return;
        if (now - lastCapturedAt < 500) return;
        if (now - lastTriggerAt < 180) return;
        lastTriggerAt = now;

        main.post(() -> {
            if (!running.get()) return;
            if (pendingRetryTask != null) {
                main.removeCallbacks(pendingRetryTask);
                pendingRetryTask = null;
            }
            if (pendingReadTask != null) {
                main.removeCallbacks(pendingReadTask);
            }
            final Runnable task = () -> {
                pendingReadTask = null;
                if (!running.get()) return;
                if (System.currentTimeMillis() - lastRemoteAt < 600) return;
                if (System.currentTimeMillis() - lastCapturedAt < 500) return;
                if (readNowAndEmit()) return;
                if (Settings.canDrawOverlays(ctx)) {
                    readViaTransientOverlay(retryIfUnchanged);
                }
            };
            pendingReadTask = task;
            main.postDelayed(task, Math.max(0L, delayMs));
        });
    }

    public void readInForegroundNow() {
        main.post(() -> readNowAndEmit(false));
    }

    public boolean readNowAndEmit() {
        return readNowAndEmit(false);
    }

    public boolean readNowAndEmit(boolean force) {
        if (cm == null) return false;
        try {
            // Check metadata FIRST: getPrimaryClipDescription() NEVER triggers Android 12-16's
            // "PhoneBridge pasted from clipboard" system toast!
            ClipDescription desc = cm.getPrimaryClipDescription();
            if (desc == null) return false;
            CharSequence lbl = desc.getLabel();
            long ts = desc.getTimestamp();
            if (!force) {
                if ("PhoneBridge".equals(lbl) || "PhoneBridge Image".equals(lbl)) {
                    if (ts > 0) lastSeenClipTimestamp = ts;
                    return true;
                }
                if (ts > 0 && ts == lastSeenClipTimestamp) {
                    // Clipboard unchanged since last read -> skip getPrimaryClip() so zero toast appears!
                    return true;
                }
            }

            ClipData clip = cm.getPrimaryClip();
            if (clip == null || clip.getItemCount() == 0) return false;
            if (ts > 0) lastSeenClipTimestamp = ts;
            boolean ok = processClipData(clip, force);
            if (ok) {
                lastCapturedAt = System.currentTimeMillis();
            }
            return ok;
        } catch (Exception e) {
            return false;
        }
    }

    private boolean processClipData(ClipData clip, boolean force) {
        ClipData.Item item = clip.getItemAt(0);
        if (item == null) return false;

        // 1. Check image URI first if MIME is image/*
        Uri uri = item.getUri();
        ClipDescription desc = clip.getDescription();
        boolean isImage = uri != null && (
                (desc != null && (desc.hasMimeType("image/*") || desc.hasMimeType("image/png") || desc.hasMimeType("image/jpeg")))
                || (ctx.getContentResolver().getType(uri) != null && ctx.getContentResolver().getType(uri).startsWith("image/"))
        );
        if (isImage) {
            try {
                BitmapFactory.Options bounds = new BitmapFactory.Options();
                bounds.inJustDecodeBounds = true;
                try (InputStream is = ctx.getContentResolver().openInputStream(uri)) {
                    if (is != null) BitmapFactory.decodeStream(is, null, bounds);
                }
                int sample = 1;
                int maxDim = Math.max(bounds.outWidth, bounds.outHeight);
                while (maxDim / sample > 2048) sample *= 2;
                BitmapFactory.Options opts = new BitmapFactory.Options();
                opts.inSampleSize = sample;
                Bitmap bmp = null;
                try (InputStream is = ctx.getContentResolver().openInputStream(uri)) {
                    if (is != null) bmp = BitmapFactory.decodeStream(is, null, opts);
                }
                if (bmp != null) {
                    ByteArrayOutputStream baos = new ByteArrayOutputStream();
                    try {
                        bmp.compress(Bitmap.CompressFormat.PNG, 100, baos);
                    } finally {
                        bmp.recycle();
                    }
                    byte[] png = baos.toByteArray();
                    if (png.length > 0 && png.length <= 10 * 1024 * 1024) {
                        emitImageIfNew(png, force);
                        return true;
                    }
                }
            } catch (Exception ignored) {}
        }

        // 2. Text
        CharSequence cs = item.coerceToText(ctx);
        if (cs != null) {
            String text = cs.toString().replace("\r\n", "\n");
            if (!text.isEmpty() && text.length() <= 1_000_000) {
                emitTextIfNew(text, force);
                return true;
            }
        }
        return false;
    }

    private void emitTextIfNew(String text, boolean force) {
        byte[] hash = CryptoProtocol.sha256(text.getBytes(StandardCharsets.UTF_8));
        long now = System.currentTimeMillis();
        if (!force) {
            if (lastRemoteHash != null && Arrays.equals(lastRemoteHash, hash) && now - lastRemoteAt < 3000) return;
            if (lastSentHash != null && Arrays.equals(lastSentHash, hash) && now - lastSentAt < 1200) return;
        }
        lastSentHash = hash;
        lastSentAt = now;
        listener.onLocalClipText(text, hash);
    }

    private void emitImageIfNew(byte[] png, boolean force) {
        byte[] hash = CryptoProtocol.sha256(png);
        long now = System.currentTimeMillis();
        if (!force) {
            if (lastRemoteHash != null && Arrays.equals(lastRemoteHash, hash) && now - lastRemoteAt < 3000) return;
            if (lastSentHash != null && Arrays.equals(lastSentHash, hash) && now - lastSentAt < 1500) return;
        }
        lastSentHash = hash;
        lastSentAt = now;
        listener.onLocalClipImage(png, hash);
    }

    /**
     * Spawns a 1x1 invisible focusable TYPE_APPLICATION_OVERLAY view for ~20ms to acquire window focus,
     * reads the Android 10+ protected clipboard cleanly, and removes the view immediately.
     */
    private void readViaTransientOverlay(boolean retryIfUnchanged) {
        if (!running.get() || !overlayBusy.compareAndSet(false, true)) return;
        WindowManager wm = (WindowManager) ctx.getSystemService(Context.WINDOW_SERVICE);
        if (wm == null) {
            overlayBusy.set(false);
            return;
        }
        int type = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                ? WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY
                : WindowManager.LayoutParams.TYPE_PHONE;
        WindowManager.LayoutParams lp = new WindowManager.LayoutParams(
                1, 1, type,
                WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL
                        | WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH
                        | WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN,
                PixelFormat.TRANSLUCENT
        );
        lp.gravity = Gravity.TOP | Gravity.START;
        lp.x = 0;
        lp.y = 0;

        final AtomicBoolean done = new AtomicBoolean(false);
        final View probe = new View(ctx) {
            @Override
            public void onWindowFocusChanged(boolean hasWindowFocus) {
                super.onWindowFocusChanged(hasWindowFocus);
                if (hasWindowFocus && done.compareAndSet(false, true)) {
                    ClipData captured = null;
                    long capturedTs = 0L;
                    boolean unchanged = false;
                    try {
                        if (cm != null) {
                            ClipDescription desc = cm.getPrimaryClipDescription();
                            if (desc != null) {
                                CharSequence lbl = desc.getLabel();
                                long ts = desc.getTimestamp();
                                boolean own = "PhoneBridge".equals(lbl) || "PhoneBridge Image".equals(lbl);
                                boolean same = ts > 0 && ts == lastSeenClipTimestamp;
                                if (own) {
                                    if (ts > 0) lastSeenClipTimestamp = ts;
                                } else if (same) {
                                    unchanged = true;
                                } else {
                                    captured = cm.getPrimaryClip();
                                    capturedTs = ts;
                                }
                            }
                        }
                    } catch (Exception ignored) {}

                    final View self = this;
                    final ClipData clipToSend = captured;
                    final long tsToSend = capturedTs;
                    final boolean wasUnchanged = unchanged;
                    main.post(() -> {
                        try { wm.removeViewImmediate(self); } catch (Exception ignored) {}
                        overlayBusy.set(false);
                        if (clipToSend != null && clipToSend.getItemCount() > 0) {
                            if (pendingRetryTask != null) {
                                main.removeCallbacks(pendingRetryTask);
                                pendingRetryTask = null;
                            }
                            if (tsToSend > 0) lastSeenClipTimestamp = tsToSend;
                            if (processClipData(clipToSend, false)) {
                                lastCapturedAt = System.currentTimeMillis();
                            }
                        } else if (wasUnchanged && retryIfUnchanged && running.get()) {
                            if (pendingRetryTask != null) {
                                main.removeCallbacks(pendingRetryTask);
                            }
                            final Runnable retry = () -> {
                                pendingRetryTask = null;
                                if (!running.get()) return;
                                long now = System.currentTimeMillis();
                                if (now - lastRemoteAt < 600 || now - lastCapturedAt < 500) return;
                                if (readNowAndEmit()) return;
                                if (Settings.canDrawOverlays(ctx)) {
                                    readViaTransientOverlay(false);
                                }
                            };
                            pendingRetryTask = retry;
                            main.postDelayed(retry, 350);
                        }
                    });
                }
            }
        };
        probe.setFocusable(true);
        probe.setFocusableInTouchMode(true);

        boolean added = false;
        try {
            wm.addView(probe, lp);
            added = true;
            probe.requestFocus();
            // Safety timeout: always remove overlay within 220ms even if focus is denied (e.g. lockscreen)
            main.postDelayed(() -> {
                if (done.compareAndSet(false, true)) {
                    try { wm.removeViewImmediate(probe); } catch (Exception ignored) {}
                    overlayBusy.set(false);
                }
            }, 220);
        } catch (Exception e) {
            if (added) {
                try { wm.removeViewImmediate(probe); } catch (Exception ignored) {}
            }
            overlayBusy.set(false);
        }
    }

    public void applyRemoteText(String text, byte[] hash) {
        String canonical = text.replace("\r\n", "\n");
        byte[] calc = (hash != null && hash.length == 32)
                ? hash
                : CryptoProtocol.sha256(canonical.getBytes(StandardCharsets.UTF_8));
        lastRemoteHash = calc;
        lastRemoteAt = System.currentTimeMillis();

        main.post(() -> {
            if (cm == null) return;
            try {
                cm.setPrimaryClip(ClipData.newPlainText("PhoneBridge", canonical));
                recordCurrentClipTimestamp();
            } catch (Exception e) {
                if (Settings.canDrawOverlays(ctx)) {
                    writeViaTransientOverlay(ClipData.newPlainText("PhoneBridge", canonical));
                }
            }
        });
    }

    public void applyRemoteImage(byte[] pngBytes, byte[] hash) {
        byte[] calc = (hash != null && hash.length == 32) ? hash : CryptoProtocol.sha256(pngBytes);
        lastRemoteHash = calc;
        lastRemoteAt = System.currentTimeMillis();

        main.post(() -> {
            if (cm == null) return;
            try {
                Uri uri = ClipFileProvider.saveClipboardImage(ctx, pngBytes);
                ClipData clip = ClipData.newUri(ctx.getContentResolver(), "PhoneBridge Image", uri);
                try {
                    cm.setPrimaryClip(clip);
                    recordCurrentClipTimestamp();
                } catch (Exception e) {
                    if (Settings.canDrawOverlays(ctx)) {
                        writeViaTransientOverlay(clip);
                    }
                }
            } catch (Exception ignored) {}
        });
    }

    /**
     * Reads current clipboard text or image URI (using transient overlay if in background).
     * Invokes callback on main thread with "URI:<uri>" or "TEXT:<text>" or "".
     */
    public void dumpCurrentClipboard(java.util.function.Consumer<String> cb) {
        main.post(() -> {
            String direct = formatCurrentClip();
            if (direct != null) {
                cb.accept(direct);
                return;
            }
            if (!Settings.canDrawOverlays(ctx)) {
                cb.accept("");
                return;
            }
            WindowManager wm = (WindowManager) ctx.getSystemService(Context.WINDOW_SERVICE);
            if (wm == null) {
                cb.accept("");
                return;
            }
            WindowManager.LayoutParams lp = new WindowManager.LayoutParams(
                    1, 1, WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
                    WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL
                            | WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH
                            | WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN,
                    PixelFormat.TRANSLUCENT
            );
            lp.gravity = Gravity.TOP | Gravity.START;
            final AtomicBoolean done = new AtomicBoolean(false);
            final View probe = new View(ctx) {
                @Override
                public void onWindowFocusChanged(boolean hasFocus) {
                    super.onWindowFocusChanged(hasFocus);
                    if (hasFocus && done.compareAndSet(false, true)) {
                        String val = formatCurrentClip();
                        final View self = this;
                        main.post(() -> {
                            try { wm.removeViewImmediate(self); } catch (Exception ignored) {}
                            cb.accept(val != null ? val : "");
                        });
                    }
                }
            };
            probe.setFocusable(true);
            probe.setFocusableInTouchMode(true);
            boolean added = false;
            try {
                wm.addView(probe, lp);
                added = true;
                probe.requestFocus();
                main.postDelayed(() -> {
                    if (done.compareAndSet(false, true)) {
                        try { wm.removeViewImmediate(probe); } catch (Exception ignored) {}
                        cb.accept("");
                    }
                }, 300);
            } catch (Exception e) {
                if (added) {
                    try { wm.removeViewImmediate(probe); } catch (Exception ignored) {}
                }
                cb.accept("");
            }
        });
    }

    private String formatCurrentClip() {
        if (cm == null) return null;
        try {
            ClipData clip = cm.getPrimaryClip();
            if (clip == null || clip.getItemCount() == 0) return null;
            ClipData.Item item = clip.getItemAt(0);
            if (item == null) return null;
            if (item.getUri() != null) return "URI:" + item.getUri().toString();
            CharSequence cs = item.coerceToText(ctx);
            return cs != null ? ("TEXT:" + cs.toString()) : "";
        } catch (Exception e) {
            return null;
        }
    }

    private void recordCurrentClipTimestamp() {
        try {
            if (cm != null) {
                ClipDescription d = cm.getPrimaryClipDescription();
                if (d != null && d.getTimestamp() > 0) {
                    lastSeenClipTimestamp = d.getTimestamp();
                }
            }
        } catch (Exception ignored) {}
    }

    private void writeViaTransientOverlay(ClipData clip) {
        if (!overlayBusy.compareAndSet(false, true)) {
            main.postDelayed(() -> writeViaTransientOverlay(clip), 80);
            return;
        }
        WindowManager wm = (WindowManager) ctx.getSystemService(Context.WINDOW_SERVICE);
        if (wm == null) {
            overlayBusy.set(false);
            return;
        }
        WindowManager.LayoutParams lp = new WindowManager.LayoutParams(
                1, 1, WindowManager.LayoutParams.TYPE_APPLICATION_OVERLAY,
                WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL
                        | WindowManager.LayoutParams.FLAG_WATCH_OUTSIDE_TOUCH,
                PixelFormat.TRANSLUCENT
        );
        lp.gravity = Gravity.TOP | Gravity.START;
        final AtomicBoolean done = new AtomicBoolean(false);
        final View probe = new View(ctx) {
            @Override
            public void onWindowFocusChanged(boolean hasWindowFocus) {
                super.onWindowFocusChanged(hasWindowFocus);
                if (hasWindowFocus && done.compareAndSet(false, true)) {
                    try {
                        if (cm != null) {
                            cm.setPrimaryClip(clip);
                            recordCurrentClipTimestamp();
                        }
                    } catch (Exception ignored) {}
                    final View self = this;
                    main.post(() -> {
                        try { wm.removeViewImmediate(self); } catch (Exception ignored) {}
                        overlayBusy.set(false);
                    });
                }
            }
        };
        probe.setFocusable(true);
        probe.setFocusableInTouchMode(true);
        boolean added = false;
        try {
            wm.addView(probe, lp);
            added = true;
            probe.requestFocus();
            main.postDelayed(() -> {
                if (done.compareAndSet(false, true)) {
                    try { wm.removeViewImmediate(probe); } catch (Exception ignored) {}
                    overlayBusy.set(false);
                }
            }, 220);
        } catch (Exception e) {
            if (added) {
                try { wm.removeViewImmediate(probe); } catch (Exception ignored) {}
            }
            overlayBusy.set(false);
        }
    }
}
