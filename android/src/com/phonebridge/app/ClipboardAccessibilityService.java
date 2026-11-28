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
        if (type == AccessibilityEvent.TYPE_NOTIFICATION_STATE_CHANGED) {
            if (isExplicitCopiedToast(all)) {
                ch.triggerBackgroundRead(90);
            }
        } else if (type == AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED) {
            CharSequence clsCs = event.getClassName();
            String cls = clsCs != null ? clsCs.toString().toLowerCase() : "";
            boolean isClipOverlay = pkg.contains("clipboard")
                    || ("com.android.systemui".equals(pkg) && cls.contains("clipboard"))
                    || ("com.android.systemui".equals(pkg) && isExplicitCopiedToast(all));
            if (isClipOverlay) {
                ch.triggerBackgroundRead(100);
            }
        } else if (type == AccessibilityEvent.TYPE_VIEW_CLICKED) {
            if (isExplicitCopyButton(all)) {
                ch.triggerBackgroundRead(140);
            }
        }
    }

    private static boolean isExplicitCopiedToast(String lo) {
        if (lo.isEmpty()) return false;
        return lo.contains("복사했") || lo.contains("복사됨") || lo.contains("복사되었")
                || lo.contains("복사 완료") || lo.contains("copied");
    }

    private static boolean isExplicitCopyButton(String lo) {
        if (lo.isEmpty() || lo.length() > 48) return false;
        return lo.contains("복사") || lo.contains("잘라내기")
                || lo.equals("copy") || lo.startsWith("copy ") || lo.endsWith(" copy")
                || lo.equals("cut");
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
        super.onDestroy();
    }
}
