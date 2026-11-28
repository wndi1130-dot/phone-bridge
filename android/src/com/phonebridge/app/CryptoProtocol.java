package com.phonebridge.app;

import java.io.ByteArrayOutputStream;
import java.io.DataInputStream;
import java.io.DataOutputStream;
import java.io.IOException;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import java.security.SecureRandom;
import java.util.Arrays;
import javax.crypto.Cipher;
import javax.crypto.Mac;
import javax.crypto.spec.GCMParameterSpec;
import javax.crypto.spec.SecretKeySpec;

public final class CryptoProtocol {
    public static final byte[] MAGIC = new byte[]{'P', 'B', '0', '1'};
    public static final int DEFAULT_PORT = 47820;
    public static final int MAX_FRAME_LEN = 20 * 1024 * 1024;

    public static final byte FLAG_AUTH_PAIRED = 0x00;
    public static final byte FLAG_AUTH_PAIRING = 0x01;

    public static final byte STATUS_OK = 0x00;

    public static final int CH_CONTROL = 0;
    public static final int CH_CLIPBOARD = 1;
    public static final int CH_PHOTO_RPC = 2;
    public static final int CH_PHOTO_STREAM = 3;

    public static final int OP_PING = 0x01;
    public static final int OP_PONG = 0x02;
    public static final int OP_HELLO_INFO = 0x03;
    public static final int OP_ERROR = 0x04;

    public static final int OP_CLIP_TEXT = 0x10;
    public static final int OP_CLIP_IMAGE = 0x11;
    public static final int OP_CLIP_ACK = 0x12;

    public static final int OP_PHOTO_LIST_REQ = 0x20;
    public static final int OP_PHOTO_LIST_RESP = 0x21;
    public static final int OP_PHOTO_THUMB_REQ = 0x22;
    public static final int OP_PHOTO_THUMB_RESP = 0x23;
    public static final int OP_PHOTO_GET_REQ = 0x24;
    public static final int OP_PHOTO_CHANGED = 0x25;

    public static final int OP_PHOTO_STREAM_START = 0x30;
    public static final int OP_PHOTO_STREAM_CHUNK = 0x31;
    public static final int OP_PHOTO_STREAM_END = 0x32;
    public static final int OP_PHOTO_STREAM_CANCEL = 0x33;
    public static final int OP_PHOTO_STREAM_ACK = 0x34;

    private static final SecureRandom RNG = new SecureRandom();

    public static byte[] randomBytes(int n) {
        byte[] b = new byte[n];
        RNG.nextBytes(b);
        return b;
    }

    public static byte[] sha256(byte[] data) {
        try {
            MessageDigest md = MessageDigest.getInstance("SHA-256");
            return md.digest(data);
        } catch (Exception e) {
            throw new RuntimeException(e);
        }
    }

    public static byte[] hmacSha256(byte[] key, byte[]... parts) {
        try {
            Mac mac = Mac.getInstance("HmacSHA256");
            mac.init(new SecretKeySpec(key, "HmacSHA256"));
            for (byte[] p : parts) {
                mac.update(p);
            }
            return mac.doFinal();
        } catch (Exception e) {
            throw new RuntimeException(e);
        }
    }

    /**
     * Stretched pairing KDF (PBKDF2-HMAC-SHA256, 60,000 rounds) matching Rust pb-proto::crypto::pairing_key_from_code.
     */
    public static byte[] pairingKeyFromCode(String code) {
        byte[] pass = code.trim().getBytes(StandardCharsets.UTF_8);
        byte[] salt = new byte[]{
                'P','B','0','1','-','P','A','I','R','-','K','D','F','-','v','1',
                0, 0, 0, 1
        };
        byte[] u = hmacSha256(pass, salt);
        byte[] out = Arrays.copyOf(u, 32);
        for (int iter = 1; iter < 60000; iter++) {
            u = hmacSha256(pass, u);
            for (int i = 0; i < 32; i++) {
                out[i] ^= u[i];
            }
        }
        return out;
    }

    public static boolean ctEquals(byte[] a, byte[] b) {
        return MessageDigest.isEqual(a, b);
    }

    public static boolean ctEqualsStr(String a, String b) {
        if (a == null || b == null) return false;
        return MessageDigest.isEqual(a.getBytes(StandardCharsets.UTF_8), b.getBytes(StandardCharsets.UTF_8));
    }

    public static byte[] decryptPairingSecret(byte[] pairKey, byte[] serverNonce, byte[] ct) throws Exception {
        Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
        byte[] iv = Arrays.copyOfRange(serverNonce, 0, 12);
        c.init(Cipher.DECRYPT_MODE, new SecretKeySpec(pairKey, "AES"), new GCMParameterSpec(128, iv));
        c.updateAAD("PB01-NEW-SECRET".getBytes(StandardCharsets.UTF_8));
        byte[] pt = c.doFinal(ct);
        if (pt.length != 32) {
            throw new IOException("Invalid pairing secret length");
        }
        return pt;
    }

    public static byte[] hkdfExtract(byte[] salt, byte[] ikm) {
        return hmacSha256(salt, ikm);
    }

    public static byte[] hkdfExpand(byte[] prk, byte[] info, int len) {
        try {
            Mac mac = Mac.getInstance("HmacSHA256");
            mac.init(new SecretKeySpec(prk, "HmacSHA256"));
            byte[] out = new byte[len];
            byte[] t = new byte[0];
            int copied = 0;
            byte counter = 1;
            while (copied < len) {
                mac.reset();
                mac.update(t);
                mac.update(info);
                mac.update(counter++);
                t = mac.doFinal();
                int take = Math.min(t.length, len - copied);
                System.arraycopy(t, 0, out, copied, take);
                copied += take;
            }
            return out;
        } catch (Exception e) {
            throw new RuntimeException(e);
        }
    }

    public static String hexEncode(byte[] b) {
        char[] hex = "0123456789abcdef".toCharArray();
        char[] out = new char[b.length * 2];
        for (int i = 0; i < b.length; i++) {
            int v = b[i] & 0xFF;
            out[i * 2] = hex[v >>> 4];
            out[i * 2 + 1] = hex[v & 0x0F];
        }
        return new String(out);
    }

    public static byte[] hexDecode(String s) {
        if (s == null) return null;
        String t = s.trim();
        if ((t.length() & 1) != 0) return null;
        int n = t.length() / 2;
        byte[] out = new byte[n];
        for (int i = 0; i < n; i++) {
            int hi = Character.digit(t.charAt(i * 2), 16);
            int lo = Character.digit(t.charAt(i * 2 + 1), 16);
            if (hi < 0 || lo < 0) return null;
            out[i] = (byte) ((hi << 4) | lo);
        }
        return out;
    }

    public static String discoveryTag(byte[] secret, String kind, String deviceId, String nonceHex) {
        byte[] mac = hmacSha256(
                secret,
                kind.getBytes(StandardCharsets.UTF_8),
                deviceId.getBytes(StandardCharsets.UTF_8),
                nonceHex.getBytes(StandardCharsets.UTF_8)
        );
        return hexEncode(Arrays.copyOfRange(mac, 0, 16));
    }

    public static void writeRawFrame(DataOutputStream out, byte[] payload) throws IOException {
        if (payload.length > MAX_FRAME_LEN) throw new IOException("Frame too large");
        out.writeInt(payload.length);
        out.write(payload);
        out.flush();
    }

    public static byte[] readRawFrame(DataInputStream in) throws IOException {
        int len = in.readInt();
        if (len <= 0 || len > MAX_FRAME_LEN) throw new IOException("Invalid frame len: " + len);
        byte[] buf = new byte[len];
        in.readFully(buf);
        return buf;
    }

    public static byte[] encodeClientHello(byte flags, byte[] clientNonce, String deviceId, String deviceName, byte transportHint) {
        byte[] idB = deviceId.getBytes(StandardCharsets.UTF_8);
        byte[] nmB = deviceName.getBytes(StandardCharsets.UTF_8);
        ByteArrayOutputStream baos = new ByteArrayOutputStream(4 + 1 + 32 + 2 + idB.length + 2 + nmB.length + 1);
        try {
            DataOutputStream dos = new DataOutputStream(baos);
            dos.write(MAGIC);
            dos.writeByte(flags);
            dos.write(clientNonce);
            dos.writeShort(idB.length);
            dos.write(idB);
            dos.writeShort(nmB.length);
            dos.write(nmB);
            dos.writeByte(transportHint);
        } catch (IOException ignored) {}
        return baos.toByteArray();
    }

    public static final class ServerHello {
        public final byte status;
        public final byte[] serverNonce;
        public final byte[] serverMac;
        public final String serverName;
        public final byte[] encryptedNewSecret;

        private ServerHello(byte status, byte[] serverNonce, byte[] serverMac, String serverName, byte[] encryptedNewSecret) {
            this.status = status;
            this.serverNonce = serverNonce;
            this.serverMac = serverMac;
            this.serverName = serverName;
            this.encryptedNewSecret = encryptedNewSecret;
        }

        public static ServerHello decode(byte[] data) throws IOException {
            if (data.length < 4 + 1 + 32 + 32 + 2 + 2) throw new IOException("Short ServerHello");
            for (int i = 0; i < 4; i++) {
                if (data[i] != MAGIC[i]) throw new IOException("Bad ServerHello magic");
            }
            ByteBuffer bb = ByteBuffer.wrap(data);
            bb.position(4);
            byte status = bb.get();
            byte[] sn = new byte[32];
            bb.get(sn);
            byte[] mac = new byte[32];
            bb.get(mac);
            int nmLen = bb.getShort() & 0xFFFF;
            byte[] nmB = new byte[nmLen];
            bb.get(nmB);
            String serverName = new String(nmB, StandardCharsets.UTF_8);
            int secLen = bb.getShort() & 0xFFFF;
            byte[] sec = null;
            if (secLen > 0) {
                sec = new byte[secLen];
                bb.get(sec);
            }
            return new ServerHello(status, sn, mac, serverName, sec);
        }
    }

    public static final class Message {
        public final int channel;
        public final int opcode;
        public final int reqId;
        public final byte[] body;

        public Message(int channel, int opcode, int reqId, byte[] body) {
            this.channel = channel;
            this.opcode = opcode;
            this.reqId = reqId;
            this.body = body != null ? body : new byte[0];
        }

        public byte[] encode() {
            ByteBuffer bb = ByteBuffer.allocate(6 + body.length);
            bb.put((byte) channel);
            bb.put((byte) opcode);
            bb.putInt(reqId);
            bb.put(body);
            return bb.array();
        }

        public static Message decode(byte[] data) throws IOException {
            if (data.length < 6) throw new IOException("Short message");
            ByteBuffer bb = ByteBuffer.wrap(data);
            int ch = bb.get() & 0xFF;
            int op = bb.get() & 0xFF;
            int reqId = bb.getInt();
            byte[] body = Arrays.copyOfRange(data, 6, data.length);
            return new Message(ch, op, reqId, body);
        }
    }

    public static final class SessionCipher {
        private final SecretKeySpec txKey;
        private final SecretKeySpec rxKey;
        private final byte[] txIvPrefix;
        private final byte[] rxIvPrefix;
        private long txSeq = 0;
        private long rxLastSeq = 0;

        private SessionCipher(byte[] txKey, byte[] rxKey, byte[] txIvPrefix, byte[] rxIvPrefix) {
            this.txKey = new SecretKeySpec(txKey, "AES");
            this.rxKey = new SecretKeySpec(rxKey, "AES");
            this.txIvPrefix = txIvPrefix;
            this.rxIvPrefix = rxIvPrefix;
        }

        public static SessionCipher deriveClient(byte[] secret, byte[] clientNonce, byte[] serverNonce) {
            byte[] salt = new byte[64];
            System.arraycopy(clientNonce, 0, salt, 0, 32);
            System.arraycopy(serverNonce, 0, salt, 32, 32);
            byte[] prk = hkdfExtract(salt, secret);
            byte[] c2sKey = hkdfExpand(prk, "PB01-C2S-KEY".getBytes(StandardCharsets.UTF_8), 32);
            byte[] s2cKey = hkdfExpand(prk, "PB01-S2C-KEY".getBytes(StandardCharsets.UTF_8), 32);
            byte[] c2sIv = hkdfExpand(prk, "PB01-C2S-IV".getBytes(StandardCharsets.UTF_8), 4);
            byte[] s2cIv = hkdfExpand(prk, "PB01-S2C-IV".getBytes(StandardCharsets.UTF_8), 4);
            return new SessionCipher(c2sKey, s2cKey, c2sIv, s2cIv);
        }

        public synchronized byte[] seal(byte[] plaintext) throws Exception {
            txSeq++;
            byte[] seqBytes = ByteBuffer.allocate(8).putLong(txSeq).array();
            byte[] nonce = new byte[12];
            System.arraycopy(txIvPrefix, 0, nonce, 0, 4);
            System.arraycopy(seqBytes, 0, nonce, 4, 8);

            Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
            c.init(Cipher.ENCRYPT_MODE, txKey, new GCMParameterSpec(128, nonce));
            c.updateAAD(seqBytes);
            byte[] ct = c.doFinal(plaintext);

            byte[] out = new byte[8 + ct.length];
            System.arraycopy(seqBytes, 0, out, 0, 8);
            System.arraycopy(ct, 0, out, 8, ct.length);
            return out;
        }

        public synchronized byte[] open(byte[] sealed) throws Exception {
            if (sealed.length < 8 + 16) throw new IOException("Sealed frame too short");
            byte[] seqBytes = Arrays.copyOfRange(sealed, 0, 8);
            long seq = ByteBuffer.wrap(seqBytes).getLong();
            if (seq <= rxLastSeq) throw new IOException("Replay rejected");

            byte[] nonce = new byte[12];
            System.arraycopy(rxIvPrefix, 0, nonce, 0, 4);
            System.arraycopy(seqBytes, 0, nonce, 4, 8);

            Cipher c = Cipher.getInstance("AES/GCM/NoPadding");
            c.init(Cipher.DECRYPT_MODE, rxKey, new GCMParameterSpec(128, nonce));
            c.updateAAD(seqBytes);
            byte[] pt = c.doFinal(sealed, 8, sealed.length - 8);
            rxLastSeq = seq;
            return pt;
        }
    }
}
