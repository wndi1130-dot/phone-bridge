#![allow(dead_code)]
use pb_proto::{AlbumInfo, PhotoItem};
use serde::{Deserialize, Serialize};
use std::io::{Read, Write};
use std::net::TcpStream;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

#[derive(Clone, Debug, Default, Deserialize)]
pub struct SessionInfo {
    pub device_id: String,
    pub device_name: String,
    pub model: String,
    pub transport: String,
    pub transport_code: u32,
    pub rtt_ms: u32,
    pub battery_pct: u32,
    pub clip_read_mode: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct PairingInfo {
    pub code: String,
    pub expires_unix_ms: u64,
    pub qr_payload: String,
    pub apk_url: String,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct StatusResp {
    pub connected: bool,
    pub session: Option<SessionInfo>,
    pub usb_devices: Vec<String>,
    pub local_ips: Vec<String>,
    pub tcp_port: u16,
    pub save_dir: String,
    pub clipboard_sync_enabled: bool,
    pub clipboard_image_sync: bool,
    pub auto_copy_received_photo: bool,
    pub clip_tx_count: u32,
    pub clip_rx_count: u32,
    pub photo_rx_count: u32,
    pub photo_version: u64,
    pub pairing: Option<PairingInfo>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ClipItem {
    pub id: u64,
    pub direction: String,
    pub kind: String,
    pub preview: String,
    pub size_bytes: usize,
    pub timestamp_ms: u64,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ClipHistoryResp {
    pub items: Vec<ClipItem>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct PhotosResp {
    pub total: u32,
    pub albums: Vec<AlbumInfo>,
    pub items: Vec<PhotoItem>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct TransferRecord {
    pub photo_id: i64,
    pub name: String,
    pub saved_path: String,
    pub size_bytes: u64,
    pub sha256_hex: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SaveResp {
    pub saved: Vec<TransferRecord>,
    pub errors: Vec<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SendFilesResp {
    pub sent: Vec<pb_proto::FilePushAck>,
    pub errors: Vec<String>,
}

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("PhoneBridge")
}

pub fn load_token() -> String {
    std::fs::read_to_string(data_dir().join("api.token"))
        .unwrap_or_default()
        .trim()
        .to_string()
}

pub fn ensure_daemon_running() {
    if http_request("GET", "/health", "", None, Duration::from_millis(250)).is_ok() {
        return;
    }
    let candidates = [
        std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(|d| d.join("phone-bridge-daemon.exe")))
            .unwrap_or_default(),
        data_dir().join("phone-bridge-daemon.exe"),
    ];
    for c in candidates {
        if c.exists() {
            let _ = Command::new(&c).creation_flags(CREATE_NO_WINDOW).spawn();
            for _ in 0..20 {
                std::thread::sleep(Duration::from_millis(80));
                if http_request("GET", "/health", "", None, Duration::from_millis(200)).is_ok() {
                    return;
                }
            }
            break;
        }
    }
}

pub fn http_request(
    method: &str,
    path: &str,
    token: &str,
    body: Option<&[u8]>,
    timeout: Duration,
) -> Result<(u16, Vec<u8>), String> {
    let addr = format!("127.0.0.1:{}", pb_proto::DEFAULT_UI_PORT);
    let mut s = TcpStream::connect_timeout(&addr.parse().unwrap(), Duration::from_millis(500))
        .map_err(|e| format!("daemon connect: {e}"))?;
    let _ = s.set_read_timeout(Some(timeout));
    let _ = s.set_write_timeout(Some(Duration::from_secs(5)));

    let b = body.unwrap_or(&[]);
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nX-PB-Token: {token}\r\nContent-Length: {}\r\nConnection: close\r\n",
        b.len()
    );
    if !b.is_empty() {
        req.push_str("Content-Type: application/json\r\n");
    }
    req.push_str("\r\n");
    s.write_all(req.as_bytes()).map_err(|e| e.to_string())?;
    if !b.is_empty() {
        s.write_all(b).map_err(|e| e.to_string())?;
    }
    let _ = s.flush();

    let mut raw = Vec::new();
    s.read_to_end(&mut raw).map_err(|e| e.to_string())?;
    let Some(hdr_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return Err("malformed http response".into());
    };
    let hdr_str = std::str::from_utf8(&raw[..hdr_end]).unwrap_or("");
    let code = hdr_str
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(500);
    Ok((code, raw[hdr_end + 4..].to_vec()))
}

pub fn get_status(token: &str) -> Result<StatusResp, String> {
    let (code, body) = http_request("GET", "/api/status", token, None, Duration::from_secs(3))?;
    if code != 200 {
        return Err(format!("status HTTP {code}"));
    }
    serde_json::from_slice(&body).map_err(|e| e.to_string())
}

pub fn get_clip_history(token: &str) -> Result<Vec<ClipItem>, String> {
    let (code, body) = http_request(
        "GET",
        "/api/clipboard/history",
        token,
        None,
        Duration::from_secs(3),
    )?;
    if code != 200 {
        return Err(format!("history HTTP {code}"));
    }
    let r: ClipHistoryResp = serde_json::from_slice(&body).map_err(|e| e.to_string())?;
    Ok(r.items)
}

pub fn get_photos(token: &str, bucket: &str, limit: u32) -> Result<PhotosResp, String> {
    let enc = url_encode(bucket);
    let path = format!("/api/photos?offset=0&limit={limit}&bucket={enc}");
    let (code, body) = http_request("GET", &path, token, None, Duration::from_secs(12))?;
    if code != 200 {
        return Err(format!("photos HTTP {code}"));
    }
    serde_json::from_slice(&body).map_err(|e| e.to_string())
}

pub fn get_thumb(token: &str, id: i64) -> Result<Vec<u8>, String> {
    let path = format!("/api/photo/thumb/{id}?size=280");
    let (code, body) = http_request("GET", &path, token, None, Duration::from_secs(12))?;
    if code != 200 {
        return Err(format!("thumb HTTP {code}"));
    }
    Ok(body)
}

pub fn save_photos(token: &str, ids: &[i64], copy_mode: &str) -> Result<SaveResp, String> {
    #[derive(Serialize)]
    struct Req<'a> {
        ids: &'a [i64],
        copy_mode: &'a str,
    }
    let body = serde_json::to_vec(&Req { ids, copy_mode }).unwrap();
    let (code, resp) = http_request(
        "POST",
        "/api/photo/save",
        token,
        Some(&body),
        Duration::from_secs(120),
    )?;
    if code != 200 {
        return Err(format!("save HTTP {code}"));
    }
    serde_json::from_slice(&resp).map_err(|e| e.to_string())
}

pub fn send_files(token: &str, paths: &[String]) -> Result<SendFilesResp, String> {
    #[derive(Serialize)]
    struct Req<'a> {
        paths: &'a [String],
        notify: bool,
    }
    let body = serde_json::to_vec(&Req {
        paths,
        notify: false,
    })
    .unwrap();
    let (code, resp) = http_request(
        "POST",
        "/api/files/send",
        token,
        Some(&body),
        Duration::from_secs(300),
    )?;
    if let Ok(parsed) = serde_json::from_slice::<SendFilesResp>(&resp) {
        return Ok(parsed);
    }
    if code != 200 {
        return Err(format!("send HTTP {code}"));
    }
    Err("invalid send response".into())
}

pub fn start_pairing(token: &str) -> Result<PairingInfo, String> {
    let (code, body) = http_request(
        "POST",
        "/api/pairing/start",
        token,
        Some(b"{}"),
        Duration::from_secs(5),
    )?;
    if code != 200 {
        return Err(format!("pairing HTTP {code}"));
    }
    serde_json::from_slice(&body).map_err(|e| e.to_string())
}

pub fn stop_pairing(token: &str) {
    let _ = http_request(
        "POST",
        "/api/pairing/stop",
        token,
        Some(b"{}"),
        Duration::from_secs(2),
    );
}

pub fn usb_setup(token: &str, serial: Option<&str>) -> Result<String, String> {
    let payload = match serial {
        Some(s) => serde_json::json!({ "serial": s }).to_string(),
        None => "{}".to_string(),
    };
    let (code, body) = http_request(
        "POST",
        "/api/usb/setup",
        token,
        Some(payload.as_bytes()),
        Duration::from_secs(60),
    )?;
    let v: serde_json::Value = serde_json::from_slice(&body).unwrap_or_default();
    if code == 200 {
        Ok(v["message"]
            .as_str()
            .unwrap_or("설치 및 연결 완료")
            .to_string())
    } else {
        Err(v["error"].as_str().unwrap_or("USB 설정 실패").to_string())
    }
}

pub fn toggle_clip_sync(token: &str, enabled: bool) {
    let payload = serde_json::json!({ "clipboard_sync_enabled": enabled }).to_string();
    let _ = http_request(
        "POST",
        "/api/settings",
        token,
        Some(payload.as_bytes()),
        Duration::from_secs(3),
    );
}

pub fn copy_history_local(token: &str, id: u64) {
    let payload = serde_json::json!({ "id": id }).to_string();
    let _ = http_request(
        "POST",
        "/api/clipboard/copy_local",
        token,
        Some(payload.as_bytes()),
        Duration::from_secs(3),
    );
}

pub fn open_folder(token: &str, select: Option<&str>) {
    let payload = match select {
        Some(p) => serde_json::json!({ "select_path": p }).to_string(),
        None => "{}".to_string(),
    };
    let _ = http_request(
        "POST",
        "/api/open_folder",
        token,
        Some(payload.as_bytes()),
        Duration::from_secs(3),
    );
}

fn url_encode(s: &str) -> String {
    let mut out = String::new();
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}
