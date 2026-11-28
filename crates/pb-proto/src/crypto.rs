use aes_gcm::{
    aead::{Aead, KeyInit, Payload},
    Aes256Gcm, Nonce,
};
use hkdf::Hkdf;
use hmac::{Hmac, Mac};
use sha2::{Digest, Sha256};
use std::io;

pub type HmacSha256 = Hmac<Sha256>;

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut buf = [0u8; N];
    getrandom::getrandom(&mut buf).expect("OS CSPRNG unavailable");
    buf
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    let out = h.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

pub fn hmac_sha256(key: &[u8], parts: &[&[u8]]) -> [u8; 32] {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts any key size");
    for p in parts {
        mac.update(p);
    }
    let res = mac.finalize().into_bytes();
    let mut out = [0u8; 32];
    out.copy_from_slice(&res);
    out
}

pub fn verify_hmac(key: &[u8], parts: &[&[u8]], expected: &[u8; 32]) -> bool {
    let mut mac = <HmacSha256 as Mac>::new_from_slice(key).expect("HMAC accepts any key size");
    for p in parts {
        mac.update(p);
    }
    mac.verify_slice(expected).is_ok()
}

pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Stretched pairing KDF (PBKDF2-HMAC-SHA256, 60,000 rounds) to harden 6-digit pairing codes against offline brute-force.
pub fn pairing_key_from_code(code: &str) -> [u8; 32] {
    let pass = code.trim().as_bytes();
    let salt = b"PB01-PAIR-KDF-v1\x00\x00\x00\x01"; // block index 1 appended
    let mut u = hmac_sha256(pass, &[salt]);
    let mut out = u;
    for _ in 1..60_000 {
        u = hmac_sha256(pass, &[&u]);
        for i in 0..32 {
            out[i] ^= u[i];
        }
    }
    out
}

pub fn encrypt_pairing_secret(
    pair_key: &[u8; 32],
    server_nonce: &[u8; 32],
    new_secret: &[u8; 32],
) -> io::Result<Vec<u8>> {
    let cipher = Aes256Gcm::new_from_slice(pair_key).map_err(|_| io::Error::other("bad key"))?;
    let nonce = Nonce::from_slice(&server_nonce[..12]);
    cipher
        .encrypt(
            nonce,
            Payload {
                msg: new_secret,
                aad: b"PB01-NEW-SECRET",
            },
        )
        .map_err(|_| io::Error::other("encrypt failed"))
}

pub fn decrypt_pairing_secret(
    pair_key: &[u8; 32],
    server_nonce: &[u8; 32],
    ct: &[u8],
) -> io::Result<[u8; 32]> {
    let cipher = Aes256Gcm::new_from_slice(pair_key).map_err(|_| io::Error::other("bad key"))?;
    let nonce = Nonce::from_slice(&server_nonce[..12]);
    let pt = cipher
        .decrypt(
            nonce,
            Payload {
                msg: ct,
                aad: b"PB01-NEW-SECRET",
            },
        )
        .map_err(|_| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                "pair secret decrypt failed",
            )
        })?;
    if pt.len() != 32 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid secret length",
        ));
    }
    let mut out = [0u8; 32];
    out.copy_from_slice(&pt);
    Ok(out)
}

pub struct SessionCipher {
    tx_cipher: Aes256Gcm,
    rx_cipher: Aes256Gcm,
    tx_iv_prefix: [u8; 4],
    rx_iv_prefix: [u8; 4],
    tx_seq: u64,
    rx_last_seq: u64,
}

impl SessionCipher {
    /// Derive directional AES-256-GCM session keys via HKDF-SHA256.
    /// `is_server == true`: tx = s2c, rx = c2s.
    /// `is_server == false`: tx = c2s, rx = s2c.
    pub fn derive(
        secret: &[u8; 32],
        client_nonce: &[u8; 32],
        server_nonce: &[u8; 32],
        is_server: bool,
    ) -> Self {
        let mut salt = [0u8; 64];
        salt[..32].copy_from_slice(client_nonce);
        salt[32..].copy_from_slice(server_nonce);

        let hk = Hkdf::<Sha256>::new(Some(&salt), secret);
        let mut c2s_key = [0u8; 32];
        let mut s2c_key = [0u8; 32];
        let mut c2s_iv = [0u8; 4];
        let mut s2c_iv = [0u8; 4];

        hk.expand(b"PB01-C2S-KEY", &mut c2s_key)
            .expect("hkdf expand");
        hk.expand(b"PB01-S2C-KEY", &mut s2c_key)
            .expect("hkdf expand");
        hk.expand(b"PB01-C2S-IV", &mut c2s_iv).expect("hkdf expand");
        hk.expand(b"PB01-S2C-IV", &mut s2c_iv).expect("hkdf expand");

        let (tx_key, rx_key, tx_iv, rx_iv) = if is_server {
            (s2c_key, c2s_key, s2c_iv, c2s_iv)
        } else {
            (c2s_key, s2c_key, c2s_iv, s2c_iv)
        };

        Self {
            tx_cipher: Aes256Gcm::new_from_slice(&tx_key).expect("aes256 key"),
            rx_cipher: Aes256Gcm::new_from_slice(&rx_key).expect("aes256 key"),
            tx_iv_prefix: tx_iv,
            rx_iv_prefix: rx_iv,
            tx_seq: 0,
            rx_last_seq: 0,
        }
    }

    /// Encrypts plaintext and returns `[8B seq_be][ciphertext + 16B tag]`.
    pub fn seal(&mut self, plaintext: &[u8]) -> io::Result<Vec<u8>> {
        self.tx_seq = self
            .tx_seq
            .checked_add(1)
            .ok_or_else(|| io::Error::other("tx seq overflow"))?;
        let seq_be = self.tx_seq.to_be_bytes();
        let mut nonce_bytes = [0u8; 12];
        nonce_bytes[..4].copy_from_slice(&self.tx_iv_prefix);
        nonce_bytes[4..].copy_from_slice(&seq_be);

        let ct = self
            .tx_cipher
            .encrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: plaintext,
                    aad: &seq_be,
                },
            )
            .map_err(|_| io::Error::other("aead seal failed"))?;

        let mut out = Vec::with_capacity(8 + ct.len());
        out.extend_from_slice(&seq_be);
        out.extend_from_slice(&ct);
        Ok(out)
    }

    /// Decrypts `[8B seq_be][ciphertext + 16B tag]` with strict anti-replay check.
    pub fn open(&mut self, sealed: &[u8]) -> io::Result<Vec<u8>> {
        if sealed.len() < 8 + 16 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "frame too short",
            ));
        }
        let mut seq_be = [0u8; 8];
        seq_be.copy_from_slice(&sealed[..8]);
        let seq = u64::from_be_bytes(seq_be);
        if seq <= self.rx_last_seq {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "replayed or out-of-order sequence",
            ));
        }
        let mut nonce_bytes = [0u8; 12];
        nonce_bytes[..4].copy_from_slice(&self.rx_iv_prefix);
        nonce_bytes[4..].copy_from_slice(&seq_be);

        let pt = self
            .rx_cipher
            .decrypt(
                Nonce::from_slice(&nonce_bytes),
                Payload {
                    msg: &sealed[8..],
                    aad: &seq_be,
                },
            )
            .map_err(|_| io::Error::new(io::ErrorKind::PermissionDenied, "aead auth failed"))?;

        self.rx_last_seq = seq;
        Ok(pt)
    }
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        s.push(HEX[(b >> 4) as usize] as char);
        s.push(HEX[(b & 0x0f) as usize] as char);
    }
    s
}

pub fn hex_decode(s: &str) -> Option<Vec<u8>> {
    let b = s.trim().as_bytes();
    if !b.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(b.len() / 2);
    for chunk in b.as_chunks::<2>().0 {
        let hi = from_hex(chunk[0])?;
        let lo = from_hex(chunk[1])?;
        out.push((hi << 4) | lo);
    }
    Some(out)
}

fn from_hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}
