package com.phonebridge.app;

import android.content.ContentResolver;
import android.content.ContentUris;
import android.content.Context;
import android.database.Cursor;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.net.Uri;
import android.os.Build;
import android.provider.MediaStore;
import android.util.LruCache;
import android.util.Size;
import java.io.ByteArrayOutputStream;
import java.io.InputStream;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import org.json.JSONArray;
import org.json.JSONObject;

public final class PhotoStore {
    private static final LruCache<Long, byte[]> THUMB_CACHE = new LruCache<Long, byte[]>(4 * 1024 * 1024) {
        @Override
        protected int sizeOf(Long key, byte[] value) {
            return value.length;
        }
    };

    public static byte[] listPhotosJson(Context ctx, int offset, int limit, String bucketFilter) throws Exception {
        offset = Math.max(0, offset);
        limit = Math.max(1, Math.min(limit, 500));
        ContentResolver cr = ctx.getContentResolver();
        Uri uri = MediaStore.Images.Media.EXTERNAL_CONTENT_URI;
        String[] proj = new String[]{
                MediaStore.Images.Media._ID,
                MediaStore.Images.Media.DISPLAY_NAME,
                MediaStore.Images.Media.BUCKET_DISPLAY_NAME,
                MediaStore.Images.Media.SIZE,
                MediaStore.Images.Media.WIDTH,
                MediaStore.Images.Media.HEIGHT,
                MediaStore.Images.Media.DATE_MODIFIED,
                MediaStore.Images.Media.MIME_TYPE
        };

        Map<String, Integer> albumCounts = new LinkedHashMap<>();
        List<JSONObject> matched = new ArrayList<>();
        int totalAll = 0;

        try (Cursor c = cr.query(uri, proj, null, null, MediaStore.Images.Media.DATE_MODIFIED + " DESC")) {
            if (c != null) {
                int iId = c.getColumnIndexOrThrow(MediaStore.Images.Media._ID);
                int iName = c.getColumnIndexOrThrow(MediaStore.Images.Media.DISPLAY_NAME);
                int iBucket = c.getColumnIndexOrThrow(MediaStore.Images.Media.BUCKET_DISPLAY_NAME);
                int iSize = c.getColumnIndexOrThrow(MediaStore.Images.Media.SIZE);
                int iW = c.getColumnIndexOrThrow(MediaStore.Images.Media.WIDTH);
                int iH = c.getColumnIndexOrThrow(MediaStore.Images.Media.HEIGHT);
                int iMod = c.getColumnIndexOrThrow(MediaStore.Images.Media.DATE_MODIFIED);
                int iMime = c.getColumnIndexOrThrow(MediaStore.Images.Media.MIME_TYPE);

                while (c.moveToNext()) {
                    long size = c.getLong(iSize);
                    if (size <= 0) continue;
                    String bucket = c.getString(iBucket);
                    if (bucket == null || bucket.isEmpty()) bucket = "기타";
                    albumCounts.put(bucket, albumCounts.getOrDefault(bucket, 0) + 1);
                    totalAll++;

                    if (bucketFilter != null && !bucketFilter.isEmpty() && !bucketFilter.equals(bucket)) {
                        continue;
                    }
                    if (matched.size() < offset + limit) {
                        JSONObject item = new JSONObject();
                        item.put("id", c.getLong(iId));
                        item.put("name", c.getString(iName) != null ? c.getString(iName) : "photo.jpg");
                        item.put("bucket", bucket);
                        item.put("size", size);
                        item.put("width", c.getInt(iW));
                        item.put("height", c.getInt(iH));
                        item.put("modified", c.getLong(iMod));
                        item.put("mime", c.getString(iMime) != null ? c.getString(iMime) : "image/jpeg");
                        matched.add(item);
                    }
                }
            }
        }

        JSONArray albumsArr = new JSONArray();
        for (Map.Entry<String, Integer> e : albumCounts.entrySet()) {
            JSONObject a = new JSONObject();
            a.put("name", e.getKey());
            a.put("count", e.getValue());
            albumsArr.put(a);
        }

        JSONArray itemsArr = new JSONArray();
        for (int i = offset; i < matched.size() && itemsArr.length() < limit; i++) {
            itemsArr.put(matched.get(i));
        }

        JSONObject root = new JSONObject();
        root.put("total", totalAll);
        root.put("albums", albumsArr);
        root.put("items", itemsArr);
        return root.toString().getBytes(StandardCharsets.UTF_8);
    }

    public static byte[] loadThumbnail(Context ctx, long photoId, int sizePx) throws Exception {
        byte[] cached = THUMB_CACHE.get(photoId);
        if (cached != null) return cached;

        Uri uri = ContentUris.withAppendedId(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, photoId);
        ContentResolver cr = ctx.getContentResolver();
        int target = Math.max(120, Math.min(sizePx, 480));
        Bitmap bmp = null;

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            try {
                bmp = cr.loadThumbnail(uri, new Size(target, target), null);
            } catch (Exception ignored) {}
        }
        if (bmp == null) {
            BitmapFactory.Options bounds = new BitmapFactory.Options();
            bounds.inJustDecodeBounds = true;
            try (InputStream is = cr.openInputStream(uri)) {
                BitmapFactory.decodeStream(is, null, bounds);
            }
            int sample = 1;
            int maxDim = Math.max(bounds.outWidth, bounds.outHeight);
            while (maxDim / sample > target * 2) sample *= 2;
            BitmapFactory.Options opts = new BitmapFactory.Options();
            opts.inSampleSize = sample;
            try (InputStream is = cr.openInputStream(uri)) {
                bmp = BitmapFactory.decodeStream(is, null, opts);
            }
        }
        if (bmp == null) return new byte[0];

        ByteArrayOutputStream baos = new ByteArrayOutputStream(16384);
        try {
            bmp.compress(Bitmap.CompressFormat.JPEG, 78, baos);
        } finally {
            bmp.recycle();
        }
        byte[] jpg = baos.toByteArray();
        THUMB_CACHE.put(photoId, jpg);
        return jpg;
    }

    public interface StreamSender {
        boolean send(CryptoProtocol.Message msg) throws Exception;
    }

    public static final class OpenedStream implements java.io.Closeable {
        public final String name;
        public final long size;
        public final long modified;
        public final String mime;
        public final InputStream stream;

        public OpenedStream(String name, long size, long modified, String mime, InputStream stream) {
            this.name = name;
            this.size = size;
            this.modified = modified;
            this.mime = mime;
            this.stream = stream;
        }

        @Override
        public void close() {
            try { stream.close(); } catch (Exception ignored) {}
        }
    }

    public static OpenedStream openUri(Context ctx, Uri uri) throws Exception {
        ContentResolver cr = ctx.getContentResolver();
        String name = null;
        long size = 0;
        long modified = System.currentTimeMillis() / 1000L;
        String mime = cr.getType(uri);
        if (mime == null || mime.isEmpty()) mime = "application/octet-stream";

        try (Cursor c = cr.query(uri, null, null, null, null)) {
            if (c != null && c.moveToFirst()) {
                int iName = c.getColumnIndex(MediaStore.MediaColumns.DISPLAY_NAME);
                int iSize = c.getColumnIndex(MediaStore.MediaColumns.SIZE);
                int iMod = c.getColumnIndex(MediaStore.MediaColumns.DATE_MODIFIED);
                if (iName >= 0 && c.getString(iName) != null && !c.getString(iName).isEmpty()) {
                    name = c.getString(iName);
                }
                if (iSize >= 0) size = c.getLong(iSize);
                if (iMod >= 0 && c.getLong(iMod) > 0) modified = c.getLong(iMod);
            }
        } catch (Exception ignored) {}

        if (name == null || name.isEmpty()) {
            String seg = uri.getLastPathSegment();
            if (seg != null && !seg.isEmpty()) {
                int slash = seg.lastIndexOf('/');
                name = slash >= 0 ? seg.substring(slash + 1) : seg;
            }
        }
        if (name == null || name.isEmpty()) {
            String ext = android.webkit.MimeTypeMap.getSingleton().getExtensionFromMimeType(mime);
            name = "file_" + System.currentTimeMillis() + (ext != null ? ("." + ext) : ".bin");
        }
        if ("application/octet-stream".equals(mime) && name.contains(".")) {
            String ext = name.substring(name.lastIndexOf('.') + 1).toLowerCase(java.util.Locale.ROOT);
            String guessed = android.webkit.MimeTypeMap.getSingleton().getMimeTypeFromExtension(ext);
            if (guessed != null && !guessed.isEmpty()) mime = guessed;
        }

        InputStream is = cr.openInputStream(uri);
        if (is == null) throw new java.io.IOException("Cannot open stream for " + uri);
        return new OpenedStream(name, size, modified, mime, is);
    }

    public static void streamOpened(OpenedStream os, long photoId, int reqId, String direction, StreamSender sender) throws Exception {
        try (OpenedStream res = os) {
            JSONObject meta = new JSONObject();
            meta.put("id", photoId);
            meta.put("name", res.name);
            meta.put("size", res.size);
            meta.put("modified", res.modified);
            meta.put("mime", res.mime);
            meta.put("direction", direction);
            if (!sender.send(new CryptoProtocol.Message(
                    CryptoProtocol.CH_PHOTO_STREAM,
                    CryptoProtocol.OP_PHOTO_STREAM_START,
                    reqId,
                    meta.toString().getBytes(StandardCharsets.UTF_8)
            ))) {
                throw new java.io.IOException("Session closed before stream start");
            }

            MessageDigest sha = MessageDigest.getInstance("SHA-256");
            byte[] buf = new byte[65536];
            long offset = 0;
            int n;
            while ((n = res.stream.read(buf)) > 0) {
                sha.update(buf, 0, n);
                byte[] body = new byte[8 + n];
                ByteBuffer.wrap(body, 0, 8).putLong(offset);
                System.arraycopy(buf, 0, body, 8, n);
                if (!sender.send(new CryptoProtocol.Message(
                        CryptoProtocol.CH_PHOTO_STREAM,
                        CryptoProtocol.OP_PHOTO_STREAM_CHUNK,
                        reqId,
                        body
                ))) {
                    throw new java.io.IOException("Session closed during stream");
                }
                offset += n;
            }

            sender.send(new CryptoProtocol.Message(
                    CryptoProtocol.CH_PHOTO_STREAM,
                    CryptoProtocol.OP_PHOTO_STREAM_END,
                    reqId,
                    sha.digest()
            ));
        }
    }

    public static void streamPhotoById(Context ctx, long photoId, int reqId, StreamSender sender) throws Exception {
        Uri uri = ContentUris.withAppendedId(MediaStore.Images.Media.EXTERNAL_CONTENT_URI, photoId);
        streamPhotoUri(ctx, uri, photoId, reqId, "pull", sender);
    }

    public static void streamPhotoUri(Context ctx, Uri uri, long photoId, int reqId, String direction, StreamSender sender) throws Exception {
        OpenedStream os = openUri(ctx, uri);
        streamOpened(os, photoId, reqId, direction, sender);
    }
}
