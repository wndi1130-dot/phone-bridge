package com.phonebridge.app;

import android.accessibilityservice.AccessibilityService;
import android.view.accessibility.AccessibilityEvent;
import java.util.List;

/**
 * Quiet, high-precision Android 10-16 copy detector.
 * ONLY triggers on explicit copy/cut actions or explicit "copied" toasts —
 * strictly ignoring paste toasts, PhoneBridge's own messages, and unrelated UI taps
 * so Android's "PhoneBridge pasted from clipboard" system toast never pops up spuriously.
 */
public final class ClipboardAccessibilityService extends AccessibilityService {
    private static volatile boolean RUNNING = false;

    public static boolean isRunning() {
        return RUNNING;
    }

    @Override
    protected void onServiceConnected() {
        super.onServiceConnected();
        RUNNING = true;
        PhoneBridgeService svc = PhoneBridgeService.getInstance();
        if (svc != null) {
            svc.notifyClipModeChanged();
        } else if (Prefs.isPaired(this)) {
            try {
                startForegroundService(new android.content.Intent(this, PhoneBridgeService.class));
            } catch (Exception e) {
                android.util.Log.w("PhoneBridge", "acc FGS self-heal failed: " + e.getMessage());
            }
        }
    }

    @Override
    public void onAccessibilityEvent(AccessibilityEvent event) {
        if (event == null) return;
        CharSequence pkgCs = event.getPackageName();
        String pkg = pkgCs != null ? pkgCs.toString() : "";
        if ("com.phonebridge.app".equals(pkg)) return;

        PhoneBridgeService svc = PhoneBridgeService.getInstance();
        if (svc == null || !PhoneBridgeService.IS_CONNECTED) return;
        ClipboardHelper ch = svc.getClipHelper();
        if (ch == null) return;

        String all = collectText(event);
        // Never self-trigger on Android's "PhoneBridge pasted from clipboard" notice or any paste action
        if (all.contains("phonebridge") || all.contains("붙여넣") || all.contains("pasted") || all.contains("paste")) {
            return;
        }

        int type = event.getEventType();
        if (type == AccessibilityEvent.TYPE_NOTIFICATION_STATE_CHANGED
                || type == AccessibilityEvent.TYPE_ANNOUNCEMENT) {
            if (isExplicitCopiedToast(all)) {
                ch.triggerBackgroundRead(90, false);
            }
        } else if (type == AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED) {
            CharSequence clsCs = event.getClassName();
            String cls = clsCs != null ? clsCs.toString().toLowerCase() : "";
            boolean isClipOverlay = pkg.contains("clipboard")
                    || ("com.android.systemui".equals(pkg) && cls.contains("clipboard"))
                    || ("com.android.systemui".equals(pkg) && isExplicitCopiedToast(all));
            if (isClipOverlay) {
                ch.triggerBackgroundRead(100, false);
            }
        } else if (type == AccessibilityEvent.TYPE_VIEW_CLICKED) {
            if (isExplicitCopyButton(all)) {
                ch.triggerBackgroundRead(140, true);
            }
        }
    }

    static boolean isExplicitCopiedToast(String lo) {
        if (lo == null || lo.isEmpty()) return false;
        return lo.contains("복사했") || lo.contains("복사됨") || lo.contains("복사되었")
                || lo.contains("복사됐") || lo.contains("복사 완료") || lo.contains("복사완료")
                || lo.contains("클립보드에 저장") || lo.contains("클립보드에 추가")
                || lo.contains("copied") || lo.contains("saved to clipboard")
                || lo.contains("added to clipboard") || lo.contains("cut to clipboard");
    }

    static boolean isExplicitCopyButton(String lo) {
        if (lo == null || lo.isEmpty() || lo.length() > 48) return false;
        return lo.contains("복사") || lo.contains("잘라내기")
                || containsAsciiWord(lo, "copy")
                || containsAsciiWord(lo, "cut");
    }

    private static boolean containsAsciiWord(String text, String word) {
        int wlen = word.length();
        int idx = text.indexOf(word);
        while (idx >= 0) {
            boolean leftOk = idx == 0 || !Character.isLetterOrDigit(text.charAt(idx - 1));
            int end = idx + wlen;
            boolean rightOk = end == text.length() || !Character.isLetterOrDigit(text.charAt(end));
            if (leftOk && rightOk) return true;
            idx = text.indexOf(word, idx + 1);
        }
        return false;
    }

    private static String collectText(AccessibilityEvent event) {
        StringBuilder sb = new StringBuilder();
        CharSequence desc = event.getContentDescription();
        if (desc != null) sb.append(desc).append(' ');
        List<CharSequence> texts = event.getText();
        if (texts != null) {
            for (CharSequence cs : texts) {
                if (cs != null) sb.append(cs).append(' ');
            }
        }
        return sb.toString().trim().toLowerCase();
    }

    @Override
    public void onInterrupt() {}

    @Override
    public void onDestroy() {
        RUNNING = false;
        PhoneBridgeService svc = PhoneBridgeService.getInstance();
        if (svc != null) {
            svc.notifyClipModeChanged();
        }
        super.onDestroy();
    }
}
