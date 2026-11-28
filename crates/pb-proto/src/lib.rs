pub mod crypto;
pub mod shm;

use serde::{Deserialize, Serialize};
use std::io::{self, Read, Write};

pub const MAGIC: &[u8; 4] = b"PB01";
pub const DEFAULT_TCP_PORT: u16 = 47820;
pub const DEFAULT_UI_PORT: u16 = 47821;
pub const MAX_FRAME_LEN: usize = 20 * 1024 * 1024; // 20 MiB cap per frame

pub const FLAG_AUTH_PAIRED: u8 = 0x00;
pub const FLAG_AUTH_PAIRING: u8 = 0x01;

pub const STATUS_OK: u8 = 0x00;
pub const STATUS_UNKNOWN_DEVICE: u8 = 0x01;
pub const STATUS_BAD_PAIR_CODE: u8 = 0x02;
pub const STATUS_RATE_LIMITED: u8 = 0x03;

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Channel {
    Control = 0,
    Clipboard = 1,
    PhotoRpc = 2,
    PhotoStream = 3,
}

impl Channel {
    pub fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Control),
            1 => Some(Self::Clipboard),
            2 => Some(Self::PhotoRpc),
            3 => Some(Self::PhotoStream),
            _ => None,
        }
    }
}

pub mod op {
    pub const PING: u8 = 0x01;
    pub const PONG: u8 = 0x02;
    pub const HELLO_INFO: u8 = 0x03;
    pub const ERROR: u8 = 0x04;

    pub const CLIP_TEXT: u8 = 0x10;
    pub const CLIP_IMAGE: u8 = 0x11;
    pub const CLIP_ACK: u8 = 0x12;

    pub const PHOTO_LIST_REQ: u8 = 0x20;
    pub const PHOTO_LIST_RESP: u8 = 0x21;
    pub const PHOTO_THUMB_REQ: u8 = 0x22;
    pub const PHOTO_THUMB_RESP: u8 = 0x23;
    pub const PHOTO_GET_REQ: u8 = 0x24;
    pub const PHOTO_CHANGED: u8 = 0x25;

    pub const PHOTO_STREAM_START: u8 = 0x30;
    pub const PHOTO_STREAM_CHUNK: u8 = 0x31;
    pub const PHOTO_STREAM_END: u8 = 0x32;
    pub const PHOTO_STREAM_CANCEL: u8 = 0x33;
    pub const PHOTO_STREAM_ACK: u8 = 0x34;
}

#[derive(Clone, Debug)]
pub struct Message {
    pub channel: Channel,
    pub opcode: u8,
    pub req_id: u32,
    pub body: Vec<u8>,
}

impl Message {
    pub fn new(channel: Channel, opcode: u8, req_id: u32, body: Vec<u8>) -> Self {
        Self {
            channel,
            opcode,
            req_id,
            body,
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(6 + self.body.len());
        out.push(self.channel as u8);
        out.push(self.opcode);
        out.extend_from_slice(&self.req_id.to_be_bytes());
        out.extend_from_slice(&self.body);
        out
    }

    pub fn decode(data: &[u8]) -> io::Result<Self> {
        if data.len() < 6 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "message too short",
            ));
        }
        let channel = Channel::from_u8(data[0])
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unknown channel"))?;
        let opcode = data[1];
        let req_id = u32::from_be_bytes([data[2], data[3], data[4], data[5]]);
        Ok(Self {
            channel,
            opcode,
            req_id,
            body: data[6..].to_vec(),
        })
    }
}

pub fn write_raw_frame<W: Write>(w: &mut W, payload: &[u8]) -> io::Result<()> {
    if payload.len() > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "frame too large",
        ));
    }
    let len = (payload.len() as u32).to_be_bytes();
    w.write_all(&len)?;
    w.write_all(payload)?;
    w.flush()
}

pub fn read_raw_frame<R: Read>(r: &mut R) -> io::Result<Vec<u8>> {
    let mut len_buf = [0u8; 4];
    r.read_exact(&mut len_buf)?;
    let len = u32::from_be_bytes(len_buf) as usize;
    if len == 0 || len > MAX_FRAME_LEN {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid frame length",
        ));
    }
    let mut buf = vec![0u8; len];
    r.read_exact(&mut buf)?;
    Ok(buf)
}

/// Partial-read preserving frame reader safe across socket `TimedOut`/`WouldBlock` interruptions.
/// Prevents stream desynchronization when large frames span multiple read timeouts (e.g. Bluetooth RFCOMM).
pub struct IncrementalFrameReader {
    hdr: [u8; 4],
    hdr_pos: usize,
    payload: Vec<u8>,
    payload_pos: usize,
}

impl IncrementalFrameReader {
    pub fn new() -> Self {
        Self {
            hdr: [0u8; 4],
            hdr_pos: 0,
            payload: Vec::new(),
            payload_pos: 0,
        }
    }

    /// Reads until one complete frame is assembled or returns `Err(WouldBlock | TimedOut)` while
    /// preserving all bytes consumed so far. Invokes `on_progress` whenever >= 1 byte arrives.
    pub fn read_frame<R: Read, F: FnMut()>(
        &mut self,
        r: &mut R,
        mut on_progress: F,
    ) -> io::Result<Vec<u8>> {
        while self.hdr_pos < 4 {
            match r.read(&mut self.hdr[self.hdr_pos..4]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "eof while reading frame header",
                    ));
                }
                Ok(n) => {
                    self.hdr_pos += n;
                    on_progress();
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }

        if self.payload.is_empty() {
            let len = u32::from_be_bytes(self.hdr) as usize;
            if len == 0 || len > MAX_FRAME_LEN {
                self.reset();
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "invalid frame length",
                ));
            }
            self.payload = vec![0u8; len];
            self.payload_pos = 0;
        }

        while self.payload_pos < self.payload.len() {
            match r.read(&mut self.payload[self.payload_pos..]) {
                Ok(0) => {
                    self.reset();
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "eof while reading frame payload",
                    ));
                }
                Ok(n) => {
                    self.payload_pos += n;
                    on_progress();
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }

        self.hdr_pos = 0;
        self.payload_pos = 0;
        Ok(std::mem::take(&mut self.payload))
    }

    pub fn reset(&mut self) {
        self.hdr_pos = 0;
        self.payload.clear();
        self.payload_pos = 0;
    }
}

impl Default for IncrementalFrameReader {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug)]
pub struct ClientHello {
    pub flags: u8,
    pub client_nonce: [u8; 32],
    pub device_id: String,
    pub device_name: String,
    pub transport_hint: u8,
}

impl ClientHello {
    pub fn encode(&self) -> Vec<u8> {
        let id_b = self.device_id.as_bytes();
        let nm_b = self.device_name.as_bytes();
        let mut out = Vec::with_capacity(4 + 1 + 32 + 2 + id_b.len() + 2 + nm_b.len() + 1);
        out.extend_from_slice(MAGIC);
        out.push(self.flags);
        out.extend_from_slice(&self.client_nonce);
        out.extend_from_slice(&(id_b.len() as u16).to_be_bytes());
        out.extend_from_slice(id_b);
        out.extend_from_slice(&(nm_b.len() as u16).to_be_bytes());
        out.extend_from_slice(nm_b);
        out.push(self.transport_hint);
        out
    }

    pub fn decode(data: &[u8]) -> io::Result<Self> {
        if data.len() < 4 + 1 + 32 + 2 + 2 + 1 || &data[..4] != MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bad ClientHello",
            ));
        }
        let flags = data[4];
        let mut client_nonce = [0u8; 32];
        client_nonce.copy_from_slice(&data[5..37]);
        let mut pos = 37;

        let id_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2;
        if pos + id_len + 2 > data.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated device_id",
            ));
        }
        let device_id = String::from_utf8(data[pos..pos + id_len].to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "utf8 device_id"))?;
        pos += id_len;

        let nm_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2;
        if pos + nm_len + 1 > data.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated device_name",
            ));
        }
        let device_name = String::from_utf8(data[pos..pos + nm_len].to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "utf8 device_name"))?;
        pos += nm_len;

        let transport_hint = data[pos];
        Ok(Self {
            flags,
            client_nonce,
            device_id,
            device_name,
            transport_hint,
        })
    }
}

#[derive(Clone, Debug)]
pub struct ServerHello {
    pub status: u8,
    pub server_nonce: [u8; 32],
    pub server_mac: [u8; 32],
    pub server_name: String,
    pub encrypted_new_secret: Option<Vec<u8>>,
}

impl ServerHello {
    pub fn encode(&self) -> Vec<u8> {
        let nm_b = self.server_name.as_bytes();
        let sec_len = self
            .encrypted_new_secret
            .as_ref()
            .map(|v| v.len())
            .unwrap_or(0);
        let mut out = Vec::with_capacity(4 + 1 + 32 + 32 + 2 + nm_b.len() + 2 + sec_len);
        out.extend_from_slice(MAGIC);
        out.push(self.status);
        out.extend_from_slice(&self.server_nonce);
        out.extend_from_slice(&self.server_mac);
        out.extend_from_slice(&(nm_b.len() as u16).to_be_bytes());
        out.extend_from_slice(nm_b);
        out.extend_from_slice(&(sec_len as u16).to_be_bytes());
        if let Some(sec) = &self.encrypted_new_secret {
            out.extend_from_slice(sec);
        }
        out
    }

    pub fn decode(data: &[u8]) -> io::Result<Self> {
        if data.len() < 4 + 1 + 32 + 32 + 2 + 2 || &data[..4] != MAGIC {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bad ServerHello",
            ));
        }
        let status = data[4];
        let mut server_nonce = [0u8; 32];
        server_nonce.copy_from_slice(&data[5..37]);
        let mut server_mac = [0u8; 32];
        server_mac.copy_from_slice(&data[37..69]);
        let mut pos = 69;

        let nm_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2;
        if pos + nm_len + 2 > data.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated server_name",
            ));
        }
        let server_name = String::from_utf8(data[pos..pos + nm_len].to_vec())
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "utf8 server_name"))?;
        pos += nm_len;

        let sec_len = u16::from_be_bytes([data[pos], data[pos + 1]]) as usize;
        pos += 2;
        if pos + sec_len > data.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "truncated new_secret",
            ));
        }
        let encrypted_new_secret = if sec_len > 0 {
            Some(data[pos..pos + sec_len].to_vec())
        } else {
            None
        };
        Ok(Self {
            status,
            server_nonce,
            server_mac,
            server_name,
            encrypted_new_secret,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HelloInfo {
    pub battery: i32,
    pub android_sdk: i32,
    pub clip_read_mode: String,
    pub model: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PhotoListReq {
    pub offset: u32,
    pub limit: u32,
    pub bucket: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AlbumInfo {
    pub name: String,
    pub count: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PhotoItem {
    pub id: i64,
    pub name: String,
    pub bucket: String,
    pub size: u64,
    pub width: u32,
    pub height: u32,
    pub modified: i64,
    pub mime: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PhotoListResp {
    pub total: u32,
    pub albums: Vec<AlbumInfo>,
    pub items: Vec<PhotoItem>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PhotoThumbReq {
    pub id: i64,
    pub size: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PhotoGetReq {
    pub id: i64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PhotoStreamStart {
    pub id: i64,
    pub name: String,
    pub size: u64,
    pub modified: i64,
    pub mime: String,
    pub direction: String, // "pull" | "push" | "pc_to_phone"
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FilePushAck {
    pub ok: bool,
    pub name: String,
    pub folder: String,
    pub uri: String,
    pub size: u64,
    pub sha256: String,
}

/// Build UDP discovery probe/response signature.
pub fn discovery_tag(secret: &[u8; 32], kind: &[u8], device_id: &str, nonce_hex: &str) -> String {
    let mac = crypto::hmac_sha256(secret, &[kind, device_id.as_bytes(), nonce_hex.as_bytes()]);
    crypto::hex_encode(&mac[..16])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incremental_frame_reader_survives_partial_timeouts() {
        struct FlakyReader {
            data: Vec<u8>,
            pos: usize,
            step: usize,
        }
        impl Read for FlakyReader {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.step += 1;
                if self.step % 2 == 1 {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "simulated 2s timeout",
                    ));
                }
                if self.pos >= self.data.len() {
                    return Ok(0);
                }
                let take = 2.min(buf.len()).min(self.data.len() - self.pos);
                buf[..take].copy_from_slice(&self.data[self.pos..self.pos + take]);
                self.pos += take;
                Ok(take)
            }
        }

        let mut wire = Vec::new();
        write_raw_frame(&mut wire, b"hello-bt-frame-1").unwrap();
        write_raw_frame(&mut wire, b"second-frame-2222").unwrap();

        let mut r = FlakyReader {
            data: wire,
            pos: 0,
            step: 0,
        };
        let mut reader = IncrementalFrameReader::new();
        let mut progress_hits = 0usize;

        let mut got = Vec::new();
        for _ in 0..2 {
            loop {
                match reader.read_frame(&mut r, || progress_hits += 1) {
                    Ok(f) => {
                        got.push(f);
                        break;
                    }
                    Err(e) if e.kind() == io::ErrorKind::TimedOut => continue,
                    Err(e) => panic!("unexpected error: {e}"),
                }
            }
        }
        assert_eq!(got[0], b"hello-bt-frame-1");
        assert_eq!(got[1], b"second-frame-2222");
        assert!(progress_hits >= 10);
    }

    #[test]
    fn roundtrip_aead_and_reject_replay_and_tamper() {
        let secret = crypto::random_bytes::<32>();
        let cn = crypto::random_bytes::<32>();
        let sn = crypto::random_bytes::<32>();

        let mut srv = crypto::SessionCipher::derive(&secret, &cn, &sn, true);
        let mut cli = crypto::SessionCipher::derive(&secret, &cn, &sn, false);

        let m1 = Message::new(
            Channel::Clipboard,
            op::CLIP_TEXT,
            42,
            "안녕하세요 🚀".into(),
        );
        let sealed1 = cli.seal(&m1.encode()).unwrap();
        let opened1 = srv.open(&sealed1).unwrap();
        let dec1 = Message::decode(&opened1).unwrap();
        assert_eq!(dec1.req_id, 42);
        assert_eq!(dec1.body, "안녕하세요 🚀".as_bytes());

        // Replay must fail!
        assert!(srv.open(&sealed1).is_err());

        // Tampered ciphertext must fail!
        let m2 = Message::new(Channel::Control, op::PING, 2, vec![1, 2, 3, 4]);
        let mut sealed2 = cli.seal(&m2.encode()).unwrap();
        let last = sealed2.len() - 1;
        sealed2[last] ^= 0x01;
        assert!(srv.open(&sealed2).is_err());

        // Valid next frame still succeeds because failed frame didn't advance rx_last_seq!
        let m3 = Message::new(Channel::Control, op::PING, 3, vec![9, 8, 7]);
        let sealed3 = cli.seal(&m3.encode()).unwrap();
        let opened3 = srv.open(&sealed3).unwrap();
        assert_eq!(Message::decode(&opened3).unwrap().body, vec![9, 8, 7]);
    }

    #[test]
    fn pairing_secret_wrap_unwrap() {
        let pair_key = crypto::pairing_key_from_code("482913");
        let sn = crypto::random_bytes::<32>();
        let sec = crypto::random_bytes::<32>();
        let ct = crypto::encrypt_pairing_secret(&pair_key, &sn, &sec).unwrap();
        let pt = crypto::decrypt_pairing_secret(&pair_key, &sn, &ct).unwrap();
        assert_eq!(pt, sec);
        let wrong_key = crypto::pairing_key_from_code("000000");
        assert!(crypto::decrypt_pairing_secret(&wrong_key, &sn, &ct).is_err());
    }

    #[test]
    fn handshake_wire_roundtrip() {
        let ch = ClientHello {
            flags: FLAG_AUTH_PAIRED,
            client_nonce: [7u8; 32],
            device_id: "dev-123".into(),
            device_name: "TestPhone".into(),
            transport_hint: shm::TRANSPORT_USB as u8,
        };
        let dec = ClientHello::decode(&ch.encode()).unwrap();
        assert_eq!(dec.device_id, "dev-123");
        assert_eq!(dec.device_name, "TestPhone");
        assert_eq!(dec.transport_hint, 1);

        let sh = ServerHello {
            status: STATUS_OK,
            server_nonce: [9u8; 32],
            server_mac: [3u8; 32],
            server_name: "LAPTOP".into(),
            encrypted_new_secret: Some(vec![0xAA; 48]),
        };
        let sdec = ServerHello::decode(&sh.encode()).unwrap();
        assert_eq!(sdec.server_name, "LAPTOP");
        assert_eq!(sdec.encrypted_new_secret.unwrap().len(), 48);
    }
}
