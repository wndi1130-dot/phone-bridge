package com.phonebridge.app;

import android.content.ContentProvider;
import android.content.ContentValues;
import android.content.Context;
import android.database.Cursor;
import android.database.MatrixCursor;
import android.net.Uri;
import android.os.ParcelFileDescriptor;
import android.provider.OpenableColumns;
import java.io.File;
import java.io.FileNotFoundException;
import java.io.FileOutputStream;
import java.io.IOException;
import java.util.Arrays;
import java.util.concurrent.atomic.AtomicInteger;

public final class ClipFileProvider extends ContentProvider {
    public static final String AUTHORITY = "com.phonebridge.app.clipprovider";
    private static final AtomicInteger SEQ = new AtomicInteger(0);

    public static Uri saveClipboardImage(Context ctx, byte[] pngBytes) throws IOException {
        File dir = new File(ctx.getCacheDir(), "clip");
        if (!dir.exists()) dir.mkdirs();
        // Prune older cached clipboard images (keep max 5)
        File[] existing = dir.listFiles();
        if (existing != null && existing.length > 5) {
            Arrays.sort(existing, (a, b) -> Long.compare(a.lastModified(), b.lastModified()));
            for (int i = 0; i < existing.length - 5; i++) {
                existing[i].delete();
            }
        }
        String name = "clip_" + System.currentTimeMillis() + "_" + SEQ.incrementAndGet() + ".png";
        File f = new File(dir, name);
        try (FileOutputStream fos = new FileOutputStream(f)) {
            fos.write(pngBytes);
        }
        return Uri.parse("content://" + AUTHORITY + "/" + name);
    }

    @Override
    public boolean onCreate() {
        return true;
    }

    private File resolveFile(Uri uri) throws FileNotFoundException {
        String seg = uri.getLastPathSegment();
        if (seg == null || seg.isEmpty() || ".".equals(seg) || "..".equals(seg)
                || seg.contains("..") || seg.contains("/") || seg.contains("\\")) {
            throw new FileNotFoundException("Invalid uri");
        }
        File dir = new File(getContext().getCacheDir(), "clip");
        File f = new File(dir, seg);
        try {
            String dirCanon = dir.getCanonicalPath() + File.separator;
            String fileCanon = f.getCanonicalPath();
            if (!fileCanon.startsWith(dirCanon) || !f.isFile()) {
                throw new FileNotFoundException("Not a valid clip file");
            }
        } catch (IOException e) {
            throw new FileNotFoundException("Invalid clip path");
        }
        return f;
    }

    @Override
    public ParcelFileDescriptor openFile(Uri uri, String mode) throws FileNotFoundException {
        return ParcelFileDescriptor.open(resolveFile(uri), ParcelFileDescriptor.MODE_READ_ONLY);
    }

    @Override
    public String getType(Uri uri) {
        return "image/png";
    }

    @Override
    public Cursor query(Uri uri, String[] projection, String selection, String[] selectionArgs, String sortOrder) {
        try {
            File f = resolveFile(uri);
            String[] cols = projection != null ? projection : new String[]{OpenableColumns.DISPLAY_NAME, OpenableColumns.SIZE};
            MatrixCursor mc = new MatrixCursor(cols);
            Object[] row = new Object[cols.length];
            for (int i = 0; i < cols.length; i++) {
                if (OpenableColumns.DISPLAY_NAME.equals(cols[i])) row[i] = f.getName();
                else if (OpenableColumns.SIZE.equals(cols[i])) row[i] = f.length();
            }
            mc.addRow(row);
            return mc;
        } catch (FileNotFoundException e) {
            return new MatrixCursor(new String[0]);
        }
    }

    @Override public Uri insert(Uri uri, ContentValues values) { return null; }
    @Override public int delete(Uri uri, String selection, String[] selectionArgs) { return 0; }
    @Override public int update(Uri uri, ContentValues values, String selection, String[] selectionArgs) { return 0; }
}
