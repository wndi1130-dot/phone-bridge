package com.phonebridge.app;

import android.Manifest;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.bluetooth.BluetoothAdapter;
import android.bluetooth.BluetoothManager;
import android.bluetooth.BluetoothServerSocket;
import android.bluetooth.BluetoothSocket;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.PackageManager;
import android.database.ContentObserver;
import android.database.Cursor;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.Uri;
import android.os.BatteryManager;
import android.os.Build;
import android.os.Environment;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.provider.MediaStore;
import java.io.BufferedOutputStream;
import java.io.Closeable;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;
import java.net.DatagramPacket;
import java.net.DatagramSocket;
import java.net.InetAddress;
import java.net.InetSocketAddress;
import java.net.ServerSocket;
import java.net.Socket;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.List;
import java.util.Locale;
import java.util.Map;
import java.util.UUID;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import java.util.concurrent.Semaphore;
import java.util.concurrent.atomic.AtomicBoolean;
import java.util.concurrent.atomic.AtomicInteger;
import org.json.JSONObject;

public final class PhoneBridgeService extends Service implements ClipboardHelper.Listener {
    public static final String CHANNEL_ID = "phonebridge_service_v2";
    public static final String CHANNEL_TRANSFERS = "phonebridge_transfers_v2";
    public static final int NOTIF_ID = 1001;
    private static final int TRANSFER_NOTIF_ID = 2001;
    private long lastTransferNotifAt = 0L;
    private int recentTransferBatchCount = 0;
    private static final long MAX_INBOUND_FILE_BYTES = 2L * 1024L * 1024L * 1024L;
    public static final String ACTION_RECONNECT = "com.phonebridge.app.ACTION_RECONNECT";
    public static final String ACTION_SEND_CLIP = "com.phonebridge.app.ACTION_SEND_CLIP";
    public static final String ACTION_PAIR_CODE = "com.phonebridge.app.ACTION_PAIR_CODE";
    public static final String ACTION_SHARE_URIS = "com.phonebridge.app.ACTION_SHARE_URIS";
    public static final String ACTION_DRAIN_SHARED = "com.phonebridge.app.ACTION_DRAIN_SHARED";
    public static final String ACTION_SHARE_TEXT = "com.phonebridge.app.ACTION_SHARE_TEXT";
    private static final UUID BT_SERVICE_UUID = UUID.fromString("7b5c9f10-4b2a-4e8c-9a1d-3f0e8c2d4782");
    private static final ConcurrentLinkedQueue<PhotoStore.OpenedStream> PENDING_SHARED = new ConcurrentLinkedQueue<>();

    public static void enqueueSharedStreams(List<PhotoStore.OpenedStream> streams) {
        if (streams != null) {
            PENDING_SHARED.addAll(streams);
        }
    }

    private static volatile PhoneBridgeService INSTANCE;
    public static volatile boolean IS_CONNECTED = false;
    public static volatile String CURRENT_TRANSPORT = "대기 중";
    public static volatile String STATUS_DETAIL = "연결 준비 중";
    public static volatile int LAST_RTT_MS = 0;

    public static PhoneBridgeService getInstance() {
        return INSTANCE;
    }

    private static final class PendingPair {
        final String host;
        final int port;
        final String code;
        PendingPair(String host, int port, String code) {
            this.host = host;
            this.port = port > 0 ? port : CryptoProtocol.DEFAULT_PORT;
            this.code = code;
        }
    }

    private static final class PriorityOutbox {
        private static final int MAX_STREAM_QUEUED = 16;
        @SuppressWarnings("unchecked")
        private final ArrayDeque<CryptoProtocol.Message>[] queues = new ArrayDeque[]{
                new ArrayDeque<>(), new ArrayDeque<>(), new ArrayDeque<>(), new ArrayDeque<>()
        };
        private boolean closed = false;

        synchronized boolean push(CryptoProtocol.Message m) {
            int idx = Math.max(0, Math.min(3, m.channel));
            while (!closed && idx == CryptoProtocol.CH_PHOTO_STREAM && queues[idx].size() >= MAX_STREAM_QUEUED) {
                try { wait(); } catch (InterruptedException e) { return false; }
            }
            if (closed) return false;
            queues[idx].addLast(m);
            notifyAll();
            return true;
        }

        synchronized CryptoProtocol.Message popBlocking() throws InterruptedException {
            while (true) {
                for (int i = 0; i < queues.length; i++) {
                    if (!queues[i].isEmpty()) {
                        CryptoProtocol.Message m = queues[i].removeFirst();
                        if (i == CryptoProtocol.CH_PHOTO_STREAM) notifyAll();
                        return m;
                    }
                }
                if (closed) return null;
                wait();
            }
        }

        synchronized void close() {
            closed = true;
            notifyAll();
        }
    }

    private static final class IncomingFile {
        final String requestedName;
        final String mime;
        final String folderLabel;
        final boolean isImage;
        final Uri mediaUri;
        final File legacyPartFile;
        final File legacyFinalFile;
        final BufferedOutputStream out;
        final MessageDigest sha;
        long received = 0;

        IncomingFile(String requestedName, String mime, String folderLabel, boolean isImage,
                     Uri mediaUri, File legacyPartFile, File legacyFinalFile, OutputStream rawOut) throws Exception {
            this.requestedName = requestedName;
            this.mime = mime;
            this.folderLabel = folderLabel;
            this.isImage = isImage;
            this.mediaUri = mediaUri;
            this.legacyPartFile = legacyPartFile;
            this.legacyFinalFile = legacyFinalFile;
            this.out = new BufferedOutputStream(rawOut, 65536);
            this.sha = MessageDigest.getInstance("SHA-256");
        }

        void abort(ContentResolver cr) {
            try { out.close(); } catch (Exception ignored) {}
            if (mediaUri != null) {
                try { cr.delete(mediaUri, null, null); } catch (Exception ignored) {}
            }
            if (legacyPartFile != null) {
                try { legacyPartFile.delete(); } catch (Exception ignored) {}
            }
        }
    }

    private static final class SessionHandle {
        final Closeable closeable;
        final PriorityOutbox outbox = new PriorityOutbox();
        final byte transportHint;
        final String transport;
        final Map<Integer, IncomingFile> incomingFiles = new HashMap<>();
        SessionHandle(Closeable closeable, byte transportHint, String transport) {
            this.closeable = closeable;
            this.transportHint = transportHint;
            this.transport = transport;
        }
        void close() {
            outbox.close();
            try { closeable.close(); } catch (Exception ignored) {}
        }
    }

    private final AtomicBoolean running = new AtomicBoolean(false);
    private final AtomicInteger reqSeq = new AtomicInteger(1);
    private final Object reconnectSignal = new Object();
    private final Object sessionLock = new Object();
    private final Semaphore inboundPermits = new Semaphore(4);
    private final ExecutorService photoExec = Executors.newFixedThreadPool(2);

    private ClipboardHelper clipHelper;
    private ContentObserver mediaObserver;
    private ConnectivityManager.NetworkCallback netCallback;
    private Thread connThread;
    private Thread lanUdpThread;
    private Thread lanTcpThread;
    private Thread btThread;
    private volatile DatagramSocket lanUdpSock;
    private volatile ServerSocket lanTcpServer;
    private volatile BluetoothServerSocket btServer;
    private volatile SessionHandle activeSession;
    private volatile PendingPair pendingPair;

    @Override
    public void onCreate() {
        super.onCreate();
        INSTANCE = this;
        createNotificationChannel();
        startForeground(NOTIF_ID, buildNotification("연결 준비 중..."));

        clipHelper = new ClipboardHelper(this, this);
        clipHelper.start();

        mediaObserver = new ContentObserver(new Handler(Looper.getMainLooper())) {
            private long lastPush = 0;
            @Override
            public void onChange(boolean selfChange) {
                long now = System.currentTimeMillis();
                if (now - lastPush < 800) return;
                lastPush = now;
                sendToActive(new CryptoProtocol.Message(
                        CryptoProtocol.CH_PHOTO_RPC,
                        CryptoProtocol.OP_PHOTO_CHANGED,
                        reqSeq.getAndIncrement(),
                        "{\"reason\":\"media_observer\"}".getBytes(StandardCharsets.UTF_8)
                ));
            }
        };
        try {
            getContentResolver().registerContentObserver(
                    MediaStore.Images.Media.EXTERNAL_CONTENT_URI, true, mediaObserver);
        } catch (Exception ignored) {}

        try {
            ConnectivityManager cm = (ConnectivityManager) getSystemService(Context.CONNECTIVITY_SERVICE);
            if (cm != null) {
                netCallback = new ConnectivityManager.NetworkCallback() {
                    @Override
                    public void onAvailable(Network network) {
                        nudgeReconnect();
                    }
                };
                cm.registerDefaultNetworkCallback(netCallback);
            }
        } catch (Exception ignored) {}

        running.set(true);
        publishDirectShareShortcut();
        connThread = new Thread(this::connectionLoop, "pb-conn");
        connThread.start();
        lanUdpThread = new Thread(this::lanUdpResponderLoop, "pb-lan-udp");
        lanUdpThread.setDaemon(true);
        lanUdpThread.start();
        lanTcpThread = new Thread(this::lanTcpListenerLoop, "pb-lan-tcp");
        lanTcpThread.setDaemon(true);
        lanTcpThread.start();
        btThread = new Thread(this::btRfcommListenerLoop, "pb-bt-srv");
        btThread.setDaemon(true);
        btThread.start();
    }

    @Override
    public void onTimeout(int startId, int fgsType) {
        stopSelf(startId);
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent != null) {
            String act = intent.getAction();
            if (ACTION_RECONNECT.equals(act)) {
                closeActiveSession();
                nudgeReconnect();
            } else if (ACTION_SEND_CLIP.equals(act)) {
                if (clipHelper != null) clipHelper.readInForegroundNow();
            } else if (ACTION_PAIR_CODE.equals(act)) {
                String h = intent.getStringExtra("host");
                int p = intent.getIntExtra("port", CryptoProtocol.DEFAULT_PORT);
                String c = intent.getStringExtra("code");
                if (h != null && c != null) {
                    pendingPair = new PendingPair(h, p, c);
                    closeActiveSession();
                    nudgeReconnect();
                }
            } else if (ACTION_SHARE_TEXT.equals(act)) {
                String txt = intent.getStringExtra("text");
                if (txt != null && !txt.isEmpty()) {
                    byte[] h = CryptoProtocol.sha256(txt.getBytes(StandardCharsets.UTF_8));
                    onLocalClipText(txt, h);
                }
            } else if (ACTION_DRAIN_SHARED.equals(act)) {
                Handler mainH = new Handler(Looper.getMainLooper());
                photoExec.execute(() -> {
                    ArrayList<PhotoStore.OpenedStream> batch = new ArrayList<>();
                    PhotoStore.OpenedStream item;
                    while ((item = PENDING_SHARED.poll()) != null) {
                        batch.add(item);
                    }
                    if (batch.isEmpty()) return;

                    SessionHandle sess = activeSession;
                    if (sess == null) {
                        nudgeReconnect();
                        for (int i = 0; i < 25 && sess == null; i++) {
                            try { Thread.sleep(200); } catch (InterruptedException ignored) { break; }
                            sess = activeSession;
                        }
                    }
                    if (sess == null) {
                        for (PhotoStore.OpenedStream os : batch) os.close();
                        mainH.post(() -> android.widget.Toast.makeText(
                                this, "노트북에 연결되어 있지 않습니다", android.widget.Toast.LENGTH_SHORT).show());
                        return;
                    }

                    int okCount = 0;
                    for (PhotoStore.OpenedStream os : batch) {
                        try {
                            PhotoStore.streamOpened(os, System.currentTimeMillis(),
                                    reqSeq.getAndIncrement(), "push", sess.outbox::push);
                            okCount++;
                        } catch (Exception e) {
                            os.close();
                            android.util.Log.w("PhoneBridge", "share push failed (" + os.name + "): " + e.getMessage());
                        }
                    }
                    final int done = okCount;
                    final int total = batch.size();
                    mainH.post(() -> android.widget.Toast.makeText(
                            this,
                            done == total
                                    ? ("✓ 노트북으로 " + done + "개 전송 완료")
                                    : ("전송 완료 " + done + "/" + total + "개"),
                            android.widget.Toast.LENGTH_SHORT
                    ).show());
                });
            } else if (ACTION_SHARE_URIS.equals(act)) {
                ArrayList<Uri> uris = intent.getParcelableArrayListExtra("uris");
                SessionHandle sess = activeSession;
                if (uris != null && sess != null) {
                    Handler mainH = new Handler(Looper.getMainLooper());
                    photoExec.execute(() -> {
                        int okCount = 0;
                        for (Uri u : uris) {
                            try {
                                PhotoStore.streamPhotoUri(this, u, System.currentTimeMillis(),
                                        reqSeq.getAndIncrement(), "push", sess.outbox::push);
                                okCount++;
                            } catch (Exception e) {
                                android.util.Log.w("PhoneBridge", "share push failed: " + e.getMessage());
                            }
                        }
                        final int done = okCount;
                        final int total = uris.size();
                        mainH.post(() -> android.widget.Toast.makeText(
                                this,
                                done == total
                                        ? ("✓ 노트북으로 " + done + "개 전송 완료")
                                        : ("전송 완료 " + done + "/" + total + "개"),
                                android.widget.Toast.LENGTH_SHORT
                        ).show());
                    });
                } else if (uris != null) {
                    new Handler(Looper.getMainLooper()).post(() -> android.widget.Toast.makeText(
                            this, "노트북에 연결되어 있지 않습니다", android.widget.Toast.LENGTH_SHORT).show());
                }
            }
        }
        return START_STICKY;
    }

    @Override
    public void onDestroy() {
        running.set(false);
        INSTANCE = null;
        IS_CONNECTED = false;
        closeActiveSession();
        if (lanUdpSock != null) { try { lanUdpSock.close(); } catch (Exception ignored) {} }
        if (lanTcpServer != null) { try { lanTcpServer.close(); } catch (Exception ignored) {} }
        if (btServer != null) { try { btServer.close(); } catch (Exception ignored) {} }
        nudgeReconnect();
        if (clipHelper != null) clipHelper.stop();
        if (mediaObserver != null) {
            try { getContentResolver().unregisterContentObserver(mediaObserver); } catch (Exception ignored) {}
        }
        if (netCallback != null) {
            try {
                ConnectivityManager cm = (ConnectivityManager) getSystemService(Context.CONNECTIVITY_SERVICE);
                if (cm != null) cm.unregisterNetworkCallback(netCallback);
            } catch (Exception ignored) {}
        }
        photoExec.shutdownNow();
        super.onDestroy();
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    public ClipboardHelper getClipHelper() {
        return clipHelper;
    }

    public void notifyClipModeChanged() {
        SessionHandle sess = activeSession;
        if (sess != null) {
            sendHelloInfo(sess);
        }
        sendBroadcast(new Intent("com.phonebridge.app.STATUS_CHANGED").setPackage(getPackageName()));
    }

    public void nudgeReconnect() {
        synchronized (reconnectSignal) {
            reconnectSignal.notifyAll();
        }
    }

    private boolean sendToActive(CryptoProtocol.Message msg) {
        SessionHandle s = activeSession;
        return s != null && s.outbox.push(msg);
    }

    private void closeActiveSession() {
        SessionHandle old;
        synchronized (sessionLock) {
            old = activeSession;
            activeSession = null;
            IS_CONNECTED = false;
        }
        if (old != null) old.close();
    }

    private void updateStatus(boolean connected, String transport, String detail) {
        IS_CONNECTED = connected;
        CURRENT_TRANSPORT = transport;
        STATUS_DETAIL = detail;
        NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm != null) {
            nm.notify(NOTIF_ID, buildNotification(detail));
        }
        sendBroadcast(new Intent("com.phonebridge.app.STATUS_CHANGED").setPackage(getPackageName()));
    }

    private void publishDirectShareShortcut() {
        if (Build.VERSION.SDK_INT < 29) return;
        try {
            android.content.pm.ShortcutManager sm = getSystemService(android.content.pm.ShortcutManager.class);
            if (sm == null) return;
            String host = Prefs.getHostName(this);
            String label = (host != null && !host.isEmpty()) ? (host + "로 보내기") : "노트북으로 보내기";
            java.util.Set<String> cats = new java.util.HashSet<>();
            cats.add("com.phonebridge.app.category.SEND_TO_PC");
            android.content.pm.ShortcutInfo sc = new android.content.pm.ShortcutInfo.Builder(this, "send_to_pc")
                    .setShortLabel(label)
                    .setLongLabel("노트북으로 바로 보내기 (PhoneBridge)")
                    .setIcon(android.graphics.drawable.Icon.createWithResource(this, R.drawable.ic_phone_bridge))
                    .setIntent(new Intent(this, ShareReceiveActivity.class).setAction(Intent.ACTION_SEND))
                    .setCategories(cats)
                    .setLongLived(true)
                    .setRank(0)
                    .build();
            sm.pushDynamicShortcut(sc);
        } catch (Exception ignored) {}
    }

    private void createNotificationChannel() {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
            if (nm != null) {
                // Remove old noisy channels so Android respects the quieter importance levels
                try { nm.deleteNotificationChannel("phonebridge_service"); } catch (Exception ignored) {}
                try { nm.deleteNotificationChannel("phonebridge_transfers"); } catch (Exception ignored) {}

                NotificationChannel ch = new NotificationChannel(
                        CHANNEL_ID, "PhoneBridge 연결 상태 (조용함)", NotificationManager.IMPORTANCE_MIN);
                ch.setShowBadge(false);
                ch.enableVibration(false);
                ch.setSound(null, null);
                nm.createNotificationChannel(ch);

                NotificationChannel tr = new NotificationChannel(
                        CHANNEL_TRANSFERS, "노트북 파일 수신 (무음)", NotificationManager.IMPORTANCE_LOW);
                tr.setShowBadge(false);
                tr.enableVibration(false);
                tr.setSound(null, null);
                nm.createNotificationChannel(tr);
            }
        }
    }

    private void showReceivedFileNotification(String name, String folderLabel, long sizeBytes, Uri uri, String mime) {
        try {
            NotificationManager nm = (NotificationManager) getSystemService(Context.NOTIFICATION_SERVICE);
            if (nm == null) return;
            long now = System.currentTimeMillis();
            if (now - lastTransferNotifAt < 5000) {
                recentTransferBatchCount++;
            } else {
                recentTransferBatchCount = 1;
            }
            lastTransferNotifAt = now;

            String sz = sizeBytes >= (1024L * 1024L)
                    ? String.format(Locale.US, "%.1f MB", sizeBytes / (1024.0 * 1024.0))
                    : (Math.max(1L, sizeBytes / 1024L) + " KB");
            String title = recentTransferBatchCount > 1
                    ? ("노트북에서 파일 " + recentTransferBatchCount + "개 도착")
                    : "노트북에서 파일 도착";

            PendingIntent pi = null;
            if (uri != null) {
                Intent view = new Intent(Intent.ACTION_VIEW);
                view.setDataAndType(uri, mime != null && !mime.isEmpty() ? mime : "*/*");
                view.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_ACTIVITY_NEW_TASK);
                pi = PendingIntent.getActivity(this, TRANSFER_NOTIF_ID, view, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
            }

            Notification.Builder b = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                    ? new Notification.Builder(this, CHANNEL_TRANSFERS)
                    : new Notification.Builder(this);
            b.setContentTitle(title)
                    .setContentText(name + " (" + sz + ") · " + folderLabel)
                    .setSmallIcon(R.drawable.ic_phone_bridge)
                    .setOnlyAlertOnce(true)
                    .setAutoCancel(true);
            if (pi != null) b.setContentIntent(pi);
            nm.notify(TRANSFER_NOTIF_ID, b.build());
        } catch (Exception e) {
            android.util.Log.w("PhoneBridge", "received file notification failed: " + e.getMessage());
        }
    }

    private Notification buildNotification(String text) {
        Intent openIntent = new Intent(this, MainActivity.class);
        PendingIntent openPi = PendingIntent.getActivity(this, 0, openIntent, PendingIntent.FLAG_IMMUTABLE);

        Intent sendClipIntent = new Intent(this, ClipboardCaptureActivity.class);
        PendingIntent sendPi = PendingIntent.getActivity(this, 1, sendClipIntent, PendingIntent.FLAG_IMMUTABLE);

        Notification.Builder b = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                ? new Notification.Builder(this, CHANNEL_ID)
                : new Notification.Builder(this);
        b.setContentTitle("PhoneBridge")
                .setContentText(text)
                .setSmallIcon(R.drawable.ic_phone_bridge)
                .setOngoing(true)
                .setOnlyAlertOnce(true)
                .setContentIntent(openPi)
                .addAction(new Notification.Action.Builder(null, "PC로 클립보드 보내기", sendPi).build());
        return b.build();
    }

    private void connectionLoop() {
        long backoffMs = 400;
        while (running.get()) {
            PendingPair pp = pendingPair;
            if (pp != null) {
                pendingPair = null;
                try {
                    updateStatus(false, "페어링", "노트북과 페어링 중...");
                    connectAndRun(pp.host, pp.port, (byte) 2, pp.code);
                    backoffMs = 400;
                    continue;
                } catch (Exception e) {
                    updateStatus(false, "실패", "페어링 실패: " + e.getMessage());
                }
            }

            SessionHandle cur = activeSession;
            if (cur != null) {
                // If already on USB/Wi-Fi/Tailscale, sleep silently. If on Bluetooth, gently check USB/Wi-Fi upgrade every 10s.
                if (cur.transportHint != 4) {
                    waitBackoff(2000);
                    continue;
                }
                waitBackoff(10_000);
                if (!running.get() || activeSession == null || activeSession.transportHint != 4) continue;
                try {
                    connectAndRun("127.0.0.1", Prefs.getPort(this), (byte) 1, null);
                    backoffMs = 400;
                } catch (Exception ignored) {}
                continue;
            }

            if (!Prefs.isPaired(this)) {
                updateStatus(false, "미연결", "노트북과 페어링이 필요합니다");
                waitBackoff(3000);
                continue;
            }

            int port = Prefs.getPort(this);
            List<Target> targets = buildCandidateTargets(port);
            boolean connectedAny = false;
            for (Target t : targets) {
                if (!running.get() || pendingPair != null || activeSession != null) break;
                try {
                    connectAndRun(t.host, t.port, t.transportHint, null);
                    connectedAny = true;
                    backoffMs = 400;
                    break;
                } catch (Exception e) {
                    android.util.Log.w("PhoneBridge", "connect " + t.host + ":" + t.port + " failed: " + e.getMessage());
                }
            }

            if (!connectedAny && activeSession == null && running.get()) {
                String discovered = udpDiscoverLaptop(port);
                if (discovered != null && activeSession == null) {
                    Prefs.updatePrimaryHost(this, discovered);
                    try {
                        connectAndRun(discovered, port, (byte) 2, null);
                        backoffMs = 400;
                        continue;
                    } catch (Exception ignored) {}
                }
                if (activeSession == null) {
                    updateStatus(false, "재연결 중", "노트북 찾는 중 (USB / Wi-Fi / BT)...");
                    waitBackoff(backoffMs);
                    backoffMs = Math.min(backoffMs * 2, 4000);
                }
            }
        }
    }

    private static final class Target {
        final String host;
        final int port;
        final byte transportHint;
        Target(String h, int p, byte t) { this.host = h; this.port = p; this.transportHint = t; }
    }

    private static boolean isTailscaleCgnat(String ip) {
        if (ip == null) return false;
        String[] parts = ip.split("\\.");
        if (parts.length != 4) return false;
        try {
            int o0 = Integer.parseInt(parts[0]);
            int o1 = Integer.parseInt(parts[1]);
            return o0 == 100 && (o1 & 0xC0) == 64;
        } catch (NumberFormatException ignored) {
            return false;
        }
    }

    private List<Target> buildCandidateTargets(int port) {
        List<Target> list = new ArrayList<>();
        list.add(new Target("127.0.0.1", port, (byte) 1));
        for (String ip : Prefs.getHosts(this)) {
            byte hint = isTailscaleCgnat(ip) ? (byte) 3 : (byte) 2;
            list.add(new Target(ip, port, hint));
        }
        return list;
    }

    private String udpDiscoverLaptop(int port) {
        byte[] secret = Prefs.getSecretBytes(this);
        if (secret == null) return null;
        String devId = Prefs.getDeviceId(this);
        String nonce = CryptoProtocol.hexEncode(CryptoProtocol.randomBytes(8));
        String tag = CryptoProtocol.discoveryTag(secret, "PBDISC1", devId, nonce);
        byte[] probe = ("PBDISC1|" + devId + "|" + nonce + "|" + tag).getBytes(StandardCharsets.UTF_8);

        try (DatagramSocket ds = new DatagramSocket()) {
            ds.setBroadcast(true);
            ds.setSoTimeout(700);
            DatagramPacket pkt = new DatagramPacket(probe, probe.length, InetAddress.getByName("255.255.255.255"), port);
            ds.send(pkt);
            byte[] rx = new byte[512];
            DatagramPacket resp = new DatagramPacket(rx, rx.length);
            ds.receive(resp);
            String msg = new String(resp.getData(), 0, resp.getLength(), StandardCharsets.UTF_8).trim();
            String[] parts = msg.split("\\|");
            if (parts.length == 4 && "PBHERE1".equals(parts[0])) {
                String expected = CryptoProtocol.discoveryTag(secret, "PBHERE1", devId, nonce);
                if (CryptoProtocol.ctEqualsStr(expected, parts[3])) {
                    return resp.getAddress().getHostAddress();
                }
            }
        } catch (Exception ignored) {}
        return null;
    }

    private void waitBackoff(long ms) {
        synchronized (reconnectSignal) {
            try { reconnectSignal.wait(ms); } catch (InterruptedException ignored) {}
        }
    }

    private void lanUdpResponderLoop() {
        while (running.get()) {
            try (DatagramSocket ds = new DatagramSocket(null)) {
                ds.setReuseAddress(true);
                ds.bind(new InetSocketAddress(Prefs.getPort(this)));
                lanUdpSock = ds;
                byte[] buf = new byte[512];
                while (running.get()) {
                    DatagramPacket pkt = new DatagramPacket(buf, buf.length);
                    ds.receive(pkt);
                    byte[] secret = Prefs.getSecretBytes(this);
                    if (secret == null) continue;
                    String msg = new String(pkt.getData(), 0, pkt.getLength(), StandardCharsets.UTF_8).trim();
                    String[] parts = msg.split("\\|");
                    if (parts.length != 4 || !"PBSCAN1".equals(parts[0])) continue;
                    String devId = Prefs.getDeviceId(this);
                    if (!devId.equals(parts[1])) continue;
                    String expected = CryptoProtocol.discoveryTag(secret, "PBSCAN1", devId, parts[2]);
                    if (!CryptoProtocol.ctEqualsStr(expected, parts[3])) continue;
                    String replyTag = CryptoProtocol.discoveryTag(secret, "PBPHONE1", devId, parts[2]);
                    int lanTcpPort = Prefs.getPort(this) + 3; // 47823 avoids colliding with adb reverse tcp:47820
                    byte[] resp = ("PBPHONE1|" + devId + "|" + lanTcpPort + "|" + replyTag)
                            .getBytes(StandardCharsets.UTF_8);
                    ds.send(new DatagramPacket(resp, resp.length, pkt.getAddress(), pkt.getPort()));
                }
            } catch (Exception ignored) {
                try { Thread.sleep(2000); } catch (InterruptedException e) { break; }
            }
        }
    }

    private void lanTcpListenerLoop() {
        while (running.get()) {
            int lanTcpPort = Prefs.getPort(this) + 3;
            try (ServerSocket srv = new ServerSocket()) {
                srv.setReuseAddress(true);
                srv.bind(new InetSocketAddress(lanTcpPort));
                lanTcpServer = srv;
                while (running.get()) {
                    Socket sock = srv.accept();
                    SessionHandle cur = activeSession;
                    boolean allowUpgrade = (cur == null || cur.transportHint == 4);
                    if (!Prefs.isPaired(this) || !allowUpgrade || !inboundPermits.tryAcquire()) {
                        try { sock.close(); } catch (Exception ignored) {}
                        continue;
                    }
                    new Thread(() -> {
                        try {
                            sock.setTcpNoDelay(true);
                            sock.setKeepAlive(true);
                            sock.setSoTimeout(20_000);
                            runAuthenticatedStreams(
                                    sock.getInputStream(), sock.getOutputStream(), sock,
                                    (byte) 2, null, sock.getInetAddress().getHostAddress(), lanTcpPort);
                        } catch (Exception e) {
                            android.util.Log.w("PhoneBridge", "inbound laptop session ended: " + e.getMessage());
                        } finally {
                            inboundPermits.release();
                        }
                    }, "pb-in-sess").start();
                }
            } catch (Exception ignored) {
                try { Thread.sleep(2000); } catch (InterruptedException e) { break; }
            }
        }
    }

    /**
     * Bluetooth RFCOMM server: lets the paired laptop connect directly when phone is on 5G/LTE data + VPN
     * and laptop is on Wi-Fi (zero Wi-Fi/router/cloud/VPN conflict!).
     */
    private void btRfcommListenerLoop() {
        while (running.get()) {
            if (Build.VERSION.SDK_INT >= 31
                    && checkSelfPermission(Manifest.permission.BLUETOOTH_CONNECT) != PackageManager.PERMISSION_GRANTED) {
                try { Thread.sleep(5000); } catch (InterruptedException e) { break; }
                continue;
            }
            BluetoothManager bm = (BluetoothManager) getSystemService(Context.BLUETOOTH_SERVICE);
            BluetoothAdapter adapter = bm != null ? bm.getAdapter() : null;
            if (adapter == null || !adapter.isEnabled()) {
                try { Thread.sleep(4000); } catch (InterruptedException e) { break; }
                continue;
            }
            try (BluetoothServerSocket srv = adapter.listenUsingInsecureRfcommWithServiceRecord("PhoneBridge", BT_SERVICE_UUID)) {
                btServer = srv;
                while (running.get()) {
                    BluetoothSocket bs = srv.accept();
                    if (!Prefs.isPaired(this) || activeSession != null || !inboundPermits.tryAcquire()) {
                        try { bs.close(); } catch (Exception ignored) {}
                        continue;
                    }
                    new Thread(() -> {
                        try {
                            runAuthenticatedStreams(
                                    bs.getInputStream(), bs.getOutputStream(), bs,
                                    (byte) 4, null, "bluetooth", 0);
                        } catch (Exception e) {
                            android.util.Log.w("PhoneBridge", "bt session ended: " + e.getMessage());
                        } finally {
                            inboundPermits.release();
                        }
                    }, "pb-bt-sess").start();
                }
            } catch (Exception e) {
                android.util.Log.w("PhoneBridge", "bt listener sleep: " + e.getMessage());
                try { Thread.sleep(4000); } catch (InterruptedException ie) { break; }
            } finally {
                btServer = null;
            }
        }
    }

    private void connectAndRun(String host, int port, byte transportHint, String pairingCode) throws Exception {
        Socket sock = new Socket();
        int connectTimeout = "127.0.0.1".equals(host) ? 350 : 1200;
        sock.connect(new InetSocketAddress(host, port), connectTimeout);
        sock.setTcpNoDelay(true);
        sock.setKeepAlive(true);
        sock.setSoTimeout(20_000);
        runAuthenticatedStreams(sock.getInputStream(), sock.getOutputStream(), sock, transportHint, pairingCode, host, port);
    }

    private void runAuthenticatedStreams(
            InputStream rawIn,
            OutputStream rawOut,
            Closeable closeable,
            byte transportHint,
            String pairingCode,
            String host,
            int port
    ) throws Exception {
        String tName = transportHint == 1 ? "USB" : (transportHint == 3 ? "Tailscale" : (transportHint == 4 ? "Bluetooth" : "Wi-Fi"));
        SessionHandle mySession = new SessionHandle(closeable, transportHint, tName);
        boolean registered = false;

        try {
            DataInputStream in = new DataInputStream(rawIn);
            DataOutputStream out = new DataOutputStream(rawOut);

            String deviceId = Prefs.getDeviceId(this);
            String deviceName = Prefs.getDeviceName();
            byte[] clientNonce = CryptoProtocol.randomBytes(32);
            boolean isPairing = pairingCode != null;
            byte flags = isPairing ? CryptoProtocol.FLAG_AUTH_PAIRING : CryptoProtocol.FLAG_AUTH_PAIRED;

            CryptoProtocol.writeRawFrame(out,
                    CryptoProtocol.encodeClientHello(flags, clientNonce, deviceId, deviceName, transportHint));

            CryptoProtocol.ServerHello sh = CryptoProtocol.ServerHello.decode(CryptoProtocol.readRawFrame(in));
            if (sh.status != CryptoProtocol.STATUS_OK) {
                throw new IOException("Handshake rejected status=" + sh.status);
            }

            byte[] authKey = isPairing
                    ? CryptoProtocol.pairingKeyFromCode(pairingCode)
                    : Prefs.getSecretBytes(this);
            if (authKey == null) throw new IOException("No paired key");

            byte[] expectedMac = CryptoProtocol.hmacSha256(
                    authKey,
                    "PB01-SERVER".getBytes(StandardCharsets.UTF_8),
                    clientNonce,
                    sh.serverNonce,
                    deviceId.getBytes(StandardCharsets.UTF_8)
            );
            if (!CryptoProtocol.ctEquals(expectedMac, sh.serverMac)) {
                throw new IOException("Server MAC verification failed");
            }

            byte[] activeSecret;
            if (isPairing) {
                if (sh.encryptedNewSecret == null) throw new IOException("Missing new secret");
                activeSecret = CryptoProtocol.decryptPairingSecret(authKey, sh.serverNonce, sh.encryptedNewSecret);
                Prefs.savePairing(this, deviceId, CryptoProtocol.hexEncode(activeSecret), host, port, sh.serverName);
            } else {
                activeSecret = authKey;
            }

            byte[] clientMac = CryptoProtocol.hmacSha256(
                    activeSecret,
                    "PB01-CLIENT".getBytes(StandardCharsets.UTF_8),
                    sh.serverNonce,
                    clientNonce,
                    deviceId.getBytes(StandardCharsets.UTF_8)
            );
            CryptoProtocol.writeRawFrame(out, clientMac);

            CryptoProtocol.SessionCipher txCipher = CryptoProtocol.SessionCipher.deriveClient(activeSecret, clientNonce, sh.serverNonce);
            CryptoProtocol.SessionCipher rxCipher = CryptoProtocol.SessionCipher.deriveClient(activeSecret, clientNonce, sh.serverNonce);

            SessionHandle prev;
            synchronized (sessionLock) {
                prev = activeSession;
                activeSession = mySession;
                registered = true;
            }
            if (prev != null) prev.close();

            updateStatus(true, tName, sh.serverName + " 연결됨 (" + tName + ")");
            sendHelloInfo(mySession);

            Thread writer = new Thread(() -> {
                try {
                    CryptoProtocol.Message m;
                    while ((m = mySession.outbox.popBlocking()) != null) {
                        byte[] sealed = txCipher.seal(m.encode());
                        CryptoProtocol.writeRawFrame(out, sealed);
                    }
                } catch (Exception ignored) {
                    try { closeable.close(); } catch (Exception ignored2) {}
                }
            }, "pb-tx");
            writer.start();

            try {
                while (running.get()) {
                    byte[] sealed = CryptoProtocol.readRawFrame(in);
                    byte[] pt = rxCipher.open(sealed);
                    CryptoProtocol.Message msg = CryptoProtocol.Message.decode(pt);
                    handleMessage(mySession, msg);
                }
            } finally {
                ContentResolver cr = getContentResolver();
                for (IncomingFile f : mySession.incomingFiles.values()) {
                    f.abort(cr);
                }
                mySession.incomingFiles.clear();
                mySession.close();
                try { writer.join(1000); } catch (InterruptedException ignored) {}
            }
        } finally {
            mySession.close();
            if (registered) {
                boolean wasCurrent = false;
                synchronized (sessionLock) {
                    if (activeSession == mySession) {
                        activeSession = null;
                        wasCurrent = true;
                    }
                }
                if (wasCurrent) {
                    updateStatus(false, "끊김", "연결이 끊겨 재연결 중...");
                }
            }
            nudgeReconnect();
        }
    }

    private void sendHelloInfo(SessionHandle sess) {
        try {
            Intent bat = registerReceiver(null, new IntentFilter(Intent.ACTION_BATTERY_CHANGED));
            int pct = -1;
            if (bat != null) {
                int lvl = bat.getIntExtra(BatteryManager.EXTRA_LEVEL, -1);
                int sc = bat.getIntExtra(BatteryManager.EXTRA_SCALE, 100);
                if (lvl >= 0 && sc > 0) pct = (lvl * 100) / sc;
            }
            JSONObject obj = new JSONObject();
            obj.put("battery", pct);
            obj.put("android_sdk", Build.VERSION.SDK_INT);
            obj.put("clip_read_mode", clipHelper != null ? clipHelper.describeReadMode() : "unknown");
            obj.put("model", Prefs.getDeviceName());
            sess.outbox.push(new CryptoProtocol.Message(
                    CryptoProtocol.CH_CONTROL,
                    CryptoProtocol.OP_HELLO_INFO,
                    reqSeq.getAndIncrement(),
                    obj.toString().getBytes(StandardCharsets.UTF_8)
            ));
        } catch (Exception ignored) {}
    }

    private void handleMessage(SessionHandle sess, CryptoProtocol.Message msg) {
        switch (msg.opcode) {
            case CryptoProtocol.OP_PING:
                sess.outbox.push(new CryptoProtocol.Message(CryptoProtocol.CH_CONTROL, CryptoProtocol.OP_PONG, msg.reqId, msg.body));
                break;
            case CryptoProtocol.OP_PONG:
                if (msg.body.length == 8) {
                    long sent = ByteBuffer.wrap(msg.body).getLong();
                    LAST_RTT_MS = (int) Math.max(0, Math.min(9999, System.currentTimeMillis() - sent));
                }
                break;
            case CryptoProtocol.OP_CLIP_TEXT:
                if (msg.body.length >= 32 && clipHelper != null) {
                    byte[] hash = Arrays.copyOfRange(msg.body, 0, 32);
                    String text = new String(msg.body, 32, msg.body.length - 32, StandardCharsets.UTF_8);
                    clipHelper.applyRemoteText(text, hash);
                }
                break;
            case CryptoProtocol.OP_CLIP_IMAGE:
                if (msg.body.length > 32 && clipHelper != null) {
                    byte[] hash = Arrays.copyOfRange(msg.body, 0, 32);
                    byte[] img = Arrays.copyOfRange(msg.body, 32, msg.body.length);
                    clipHelper.applyRemoteImage(img, hash);
                }
                break;
            case CryptoProtocol.OP_PHOTO_LIST_REQ:
                photoExec.execute(() -> {
                    try {
                        JSONObject q = new JSONObject(new String(msg.body, StandardCharsets.UTF_8));
                        int offset = q.optInt("offset", 0);
                        int limit = q.optInt("limit", 60);
                        String bucket = q.optString("bucket", "");
                        byte[] resp = PhotoStore.listPhotosJson(this, offset, limit, bucket);
                        sess.outbox.push(new CryptoProtocol.Message(CryptoProtocol.CH_PHOTO_RPC, CryptoProtocol.OP_PHOTO_LIST_RESP, msg.reqId, resp));
                    } catch (Exception e) {
                        sendError(sess, msg.reqId, "list failed: " + e.getMessage());
                    }
                });
                break;
            case CryptoProtocol.OP_PHOTO_THUMB_REQ:
                photoExec.execute(() -> {
                    try {
                        JSONObject q = new JSONObject(new String(msg.body, StandardCharsets.UTF_8));
                        long id = q.getLong("id");
                        int size = q.optInt("size", 280);
                        byte[] jpg = PhotoStore.loadThumbnail(this, id, size);
                        byte[] body = new byte[8 + jpg.length];
                        ByteBuffer.wrap(body, 0, 8).putLong(id);
                        System.arraycopy(jpg, 0, body, 8, jpg.length);
                        sess.outbox.push(new CryptoProtocol.Message(CryptoProtocol.CH_PHOTO_RPC, CryptoProtocol.OP_PHOTO_THUMB_RESP, msg.reqId, body));
                    } catch (Exception e) {
                        sendError(sess, msg.reqId, "thumb failed: " + e.getMessage());
                    }
                });
                break;
            case CryptoProtocol.OP_PHOTO_GET_REQ:
                photoExec.execute(() -> {
                    try {
                        JSONObject q = new JSONObject(new String(msg.body, StandardCharsets.UTF_8));
                        long id = q.getLong("id");
                        PhotoStore.streamPhotoById(this, id, msg.reqId, sess.outbox::push);
                    } catch (Exception e) {
                        sess.outbox.push(new CryptoProtocol.Message(
                                CryptoProtocol.CH_PHOTO_STREAM,
                                CryptoProtocol.OP_PHOTO_STREAM_CANCEL,
                                msg.reqId,
                                ("stream failed: " + e.getMessage()).getBytes(StandardCharsets.UTF_8)
                        ));
                    }
                });
                break;
            case CryptoProtocol.OP_PHOTO_STREAM_START:
                handleIncomingStreamStart(sess, msg.reqId, msg.body);
                break;
            case CryptoProtocol.OP_PHOTO_STREAM_CHUNK:
                handleIncomingStreamChunk(sess, msg.reqId, msg.body);
                break;
            case CryptoProtocol.OP_PHOTO_STREAM_END:
                handleIncomingStreamEnd(sess, msg.reqId, msg.body);
                break;
            case CryptoProtocol.OP_PHOTO_STREAM_CANCEL: {
                IncomingFile f = sess.incomingFiles.remove(msg.reqId);
                if (f != null) f.abort(getContentResolver());
                break;
            }
            default:
                break;
        }
    }

    private static boolean isImageFile(String mime, String name) {
        if (mime != null && mime.toLowerCase(Locale.ROOT).startsWith("image/")) return true;
        if (name == null) return false;
        int dot = name.lastIndexOf('.');
        if (dot < 0) return false;
        String ext = name.substring(dot + 1).toLowerCase(Locale.ROOT);
        return ext.equals("jpg") || ext.equals("jpeg") || ext.equals("png")
                || ext.equals("webp") || ext.equals("heic") || ext.equals("heif")
                || ext.equals("gif") || ext.equals("bmp");
    }

    private static String sanitizeInboundFilename(String raw) {
        if (raw == null || raw.trim().isEmpty()) return "file_" + System.currentTimeMillis() + ".bin";
        String base = raw.replace('\\', '/');
        int slash = base.lastIndexOf('/');
        if (slash >= 0) base = base.substring(slash + 1);
        String clean = base.replaceAll("[<>:\"/\\\\|?*\\x00-\\x1F]", "_").trim();
        while (clean.startsWith(".")) clean = clean.substring(1);
        if (clean.isEmpty()) clean = "file_" + System.currentTimeMillis() + ".bin";
        return clean;
    }

    private void handleIncomingStreamStart(SessionHandle sess, int reqId, byte[] body) {
        ContentResolver cr = getContentResolver();
        IncomingFile prev = sess.incomingFiles.remove(reqId);
        if (prev != null) prev.abort(cr);
        try {
            JSONObject meta = new JSONObject(new String(body, StandardCharsets.UTF_8));
            String name = sanitizeInboundFilename(meta.optString("name", "file.bin"));
            String mime = meta.optString("mime", "application/octet-stream");
            if (mime == null || mime.isEmpty()) mime = "application/octet-stream";
            boolean isImg = isImageFile(mime, name);

            IncomingFile inc;
            if (Build.VERSION.SDK_INT >= 29) {
                ContentValues cv = new ContentValues();
                cv.put(MediaStore.MediaColumns.DISPLAY_NAME, name);
                cv.put(MediaStore.MediaColumns.MIME_TYPE, mime);
                cv.put(MediaStore.MediaColumns.IS_PENDING, 1);
                Uri collection;
                String folderLabel;
                if (isImg) {
                    collection = MediaStore.Images.Media.EXTERNAL_CONTENT_URI;
                    cv.put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_PICTURES + "/PhoneBridge");
                    folderLabel = "Pictures/PhoneBridge";
                } else {
                    collection = MediaStore.Downloads.EXTERNAL_CONTENT_URI;
                    cv.put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DOWNLOADS + "/PhoneBridge");
                    folderLabel = "Download/PhoneBridge";
                }
                Uri uri = cr.insert(collection, cv);
                if (uri == null) throw new IOException("MediaStore insert failed");
                OutputStream os = cr.openOutputStream(uri);
                if (os == null) {
                    try { cr.delete(uri, null, null); } catch (Exception ignored) {}
                    throw new IOException("Cannot open MediaStore output stream");
                }
                inc = new IncomingFile(name, mime, folderLabel, isImg, uri, null, null, os);
            } else {
                String dirType = isImg ? Environment.DIRECTORY_PICTURES : Environment.DIRECTORY_DOWNLOADS;
                String folderLabel = isImg ? "Pictures/PhoneBridge" : "Download/PhoneBridge";
                File dir = new File(Environment.getExternalStoragePublicDirectory(dirType), "PhoneBridge");
                dir.mkdirs();
                File part = new File(dir, ".pb_part_" + reqId + "_" + System.currentTimeMillis() + ".tmp");
                File target = new File(dir, name);
                inc = new IncomingFile(name, mime, folderLabel, isImg, null, part, target, new FileOutputStream(part));
            }
            sess.incomingFiles.put(reqId, inc);
        } catch (Exception e) {
            android.util.Log.w("PhoneBridge", "incoming stream start failed: " + e.getMessage());
            sendError(sess, reqId, "start failed: " + e.getMessage());
        }
    }

    private void handleIncomingStreamChunk(SessionHandle sess, int reqId, byte[] body) {
        if (body.length < 8) return;
        IncomingFile inc = sess.incomingFiles.get(reqId);
        if (inc == null) return;
        int len = body.length - 8;
        if (inc.received + len > MAX_INBOUND_FILE_BYTES) {
            sess.incomingFiles.remove(reqId);
            inc.abort(getContentResolver());
            sendError(sess, reqId, "file exceeds 2 GiB limit");
            return;
        }
        try {
            inc.out.write(body, 8, len);
            inc.sha.update(body, 8, len);
            inc.received += len;
        } catch (Exception e) {
            sess.incomingFiles.remove(reqId);
            inc.abort(getContentResolver());
            sendError(sess, reqId, "write failed: " + e.getMessage());
        }
    }

    private void handleIncomingStreamEnd(SessionHandle sess, int reqId, byte[] body) {
        ContentResolver cr = getContentResolver();
        IncomingFile inc = sess.incomingFiles.remove(reqId);
        if (inc == null) {
            sendError(sess, reqId, "unknown stream");
            return;
        }
        try {
            inc.out.flush();
            inc.out.close();
            if (body.length != 32) {
                inc.abort(cr);
                sendError(sess, reqId, "missing sha256");
                return;
            }
            byte[] actual = inc.sha.digest();
            if (!MessageDigest.isEqual(actual, body)) {
                inc.abort(cr);
                sendError(sess, reqId, "sha256 mismatch");
                return;
            }

            String finalName = inc.requestedName;
            String uriStr = "";
            if (inc.mediaUri != null) {
                ContentValues done = new ContentValues();
                done.put(MediaStore.MediaColumns.IS_PENDING, 0);
                cr.update(inc.mediaUri, done, null, null);
                uriStr = inc.mediaUri.toString();
                try (Cursor c = cr.query(inc.mediaUri, new String[]{MediaStore.MediaColumns.DISPLAY_NAME}, null, null, null)) {
                    if (c != null && c.moveToFirst()) {
                        String dn = c.getString(0);
                        if (dn != null && !dn.isEmpty()) finalName = dn;
                    }
                } catch (Exception ignored) {}
            } else if (inc.legacyPartFile != null && inc.legacyFinalFile != null) {
                File dest = inc.legacyFinalFile;
                if (!inc.legacyPartFile.renameTo(dest)) {
                    inc.abort(cr);
                    sendError(sess, reqId, "rename failed");
                    return;
                }
                uriStr = Uri.fromFile(dest).toString();
            }

            String shaHex = CryptoProtocol.hexEncode(actual);
            JSONObject ack = new JSONObject();
            ack.put("ok", true);
            ack.put("name", finalName);
            ack.put("folder", inc.folderLabel);
            ack.put("uri", uriStr);
            ack.put("size", inc.received);
            ack.put("sha256", shaHex);
            sess.outbox.push(new CryptoProtocol.Message(
                    CryptoProtocol.CH_PHOTO_STREAM,
                    CryptoProtocol.OP_PHOTO_STREAM_ACK,
                    reqId,
                    ack.toString().getBytes(StandardCharsets.UTF_8)
            ));

            final String fName = finalName;
            final String fFolder = inc.folderLabel;
            final long fSize = inc.received;
            final Uri fUri = inc.mediaUri;
            final String fMime = inc.mime;
            new Handler(Looper.getMainLooper()).post(() ->
                    showReceivedFileNotification(fName, fFolder, fSize, fUri, fMime));
        } catch (Exception e) {
            inc.abort(cr);
            android.util.Log.w("PhoneBridge", "incoming stream end failed: " + e.getMessage());
            sendError(sess, reqId, "finalize failed: " + e.getMessage());
        }
    }

    private void sendError(SessionHandle sess, int reqId, String err) {
        sess.outbox.push(new CryptoProtocol.Message(
                CryptoProtocol.CH_CONTROL,
                CryptoProtocol.OP_ERROR,
                reqId,
                err.getBytes(StandardCharsets.UTF_8)
        ));
    }

    @Override
    public void onLocalClipText(String text, byte[] sha256) {
        byte[] txtB = text.getBytes(StandardCharsets.UTF_8);
        byte[] body = new byte[32 + txtB.length];
        System.arraycopy(sha256, 0, body, 0, 32);
        System.arraycopy(txtB, 0, body, 32, txtB.length);
        sendToActive(new CryptoProtocol.Message(CryptoProtocol.CH_CLIPBOARD, CryptoProtocol.OP_CLIP_TEXT, reqSeq.getAndIncrement(), body));
    }

    @Override
    public void onLocalClipImage(byte[] pngBytes, byte[] sha256) {
        byte[] body = new byte[32 + pngBytes.length];
        System.arraycopy(sha256, 0, body, 0, 32);
        System.arraycopy(pngBytes, 0, body, 32, pngBytes.length);
        sendToActive(new CryptoProtocol.Message(CryptoProtocol.CH_CLIPBOARD, CryptoProtocol.OP_CLIP_IMAGE, reqSeq.getAndIncrement(), body));
    }
}
