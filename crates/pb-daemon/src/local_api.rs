//! Authenticated local HTTP/1.1 API on `127.0.0.1:47821` for `PhoneBridge.exe` UI and automated testing,
//! plus an on-demand temporary APK download endpoint on `0.0.0.0:47822` ONLY while pairing mode is active.

use crate::adb_watch::{discover_usb_devices_cli, find_apk_path, provision_usb_device};
use crate::config::{
    host_computer_name, local_ipv4_addresses, unix_ms, ActivePairing, PairedDevice,
};
use crate::state::{ClipCommand, ClipHistoryItem, DaemonState, TransferRecord};
use pb_proto::{
    crypto, op, Channel, Message, PhotoGetReq, PhotoListReq, PhotoListResp, PhotoThumbReq,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::windows::process::CommandExt;
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const APK_SERVE_PORT: u16 = 47822;

static APK_SERVER_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn spawn_local_api(state: Arc<DaemonState>) {
    let ui_port = state.config.lock().unwrap().ui_port;
    std::thread::Builder::new()
        .name("local-api".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let Ok(listener) = TcpListener::bind(format!("127.0.0.1:{ui_port}")) else {
                return;
            };
            for incoming in listener.incoming() {
                if state.shutdown_all.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(stream) = incoming {
                    let st = state.clone();
                    std::thread::Builder::new()
                        .name("api-req".into())
                        .stack_size(256 * 1024)
                        .spawn(move || handle_http(st, stream))
                        .ok();
                }
            }
        })
        .ok();
}

fn ensure_apk_server(state: Arc<DaemonState>) {
    if APK_SERVER_ACTIVE
        .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
        .is_err()
    {
        return;
    }
    std::thread::Builder::new()
        .name("apk-serve".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            if let Ok(listener) = TcpListener::bind(format!("0.0.0.0:{APK_SERVE_PORT}")) {
                let _ = listener.set_nonblocking(true);
                while !state.shutdown_all.load(Ordering::Relaxed) {
                    let still_pairing = state
                        .pairing
                        .lock()
                        .unwrap()
                        .as_ref()
                        .is_some_and(|p| p.is_valid());
                    if !still_pairing {
                        break;
                    }
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            std::thread::spawn(move || {
                                let _ = stream.set_nonblocking(false);
                                let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
                                let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
                                let mut buf = [0u8; 1024];
                                let _ = stream.read(&mut buf);
                                if let Some(apk) = find_apk_path().and_then(|p| std::fs::read(p).ok()) {
                                    let hdr = format!(
                                        "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.android.package-archive\r\nContent-Disposition: attachment; filename=\"PhoneBridge.apk\"\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                        apk.len()
                                    );
                                    let _ = stream.write_all(hdr.as_bytes());
                                    let _ = stream.write_all(&apk);
                                } else {
                                    let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n");
                                }
                            });
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        Err(_) => break,
                    }
                }
            }
            APK_SERVER_ACTIVE.store(false, Ordering::SeqCst);
        })
        .ok();
}

struct HttpReq {
    method: String,
    path: String,
    query: String,
    token: String,
    body: Vec<u8>,
}

fn read_http_request(stream: &mut TcpStream) -> Option<HttpReq> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::with_capacity(2048);
    let mut tmp = [0u8; 2048];
    let header_end;
    loop {
        let n = stream.read(&mut tmp).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
        if buf.len() > 64 * 1024 {
            return None;
        }
    }
    let header_str = std::str::from_utf8(&buf[..header_end]).ok()?;
    let mut lines = header_str.lines();
    let req_line = lines.next()?;
    let mut parts = req_line.split_whitespace();
    let method = parts.next()?.to_string();
    let full_path = parts.next()?.to_string();
    let (path, query) = match full_path.split_once('?') {
        Some((p, q)) => (p.to_string(), q.to_string()),
        None => (full_path, String::new()),
    };

    let mut content_len = 0usize;
    let mut token = String::new();
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            if k.eq_ignore_ascii_case("content-length") {
                content_len = v.trim().parse().unwrap_or(0);
            } else if k.eq_ignore_ascii_case("x-pb-token") {
                token = v.trim().to_string();
            }
        }
    }
    if content_len > 16 * 1024 * 1024 {
        return None;
    }
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_len {
        let need = (content_len - body.len()).min(tmp.len());
        let n = stream.read(&mut tmp[..need]).ok()?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_len);
    Some(HttpReq {
        method,
        path,
        query,
        token,
        body,
    })
}

fn send_resp(stream: &mut TcpStream, status: &str, content_type: &str, body: &[u8]) {
    let hdr = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(hdr.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn send_json(stream: &mut TcpStream, status: &str, val: &serde_json::Value) {
    let b = serde_json::to_vec(val).unwrap_or_else(|_| b"{}".to_vec());
    send_resp(stream, status, "application/json; charset=utf-8", &b);
}

fn parse_query_param(q: &str, key: &str) -> Option<String> {
    for pair in q.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(url_decode(v));
            }
        }
    }
    None
}

fn url_decode(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(val) =
                u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16)
            {
                out.push(val);
                i += 3;
                continue;
            }
        } else if b[i] == b'+' {
            out.push(b' ');
            i += 1;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn rpc_call(
    state: &Arc<DaemonState>,
    channel: Channel,
    opcode: u8,
    body: Vec<u8>,
    timeout: Duration,
) -> Result<Vec<u8>, String> {
    let Some(sess) = state.current_session() else {
        return Err("phone not connected".into());
    };
    let req_id = state.alloc_req_id();
    let (tx, rx) = mpsc::sync_channel(1);
    state
        .rpc_waiters
        .lock()
        .unwrap()
        .insert(req_id, (sess.session_id, tx));
    if !sess
        .out_tx
        .push(Message::new(channel, opcode, req_id, body))
    {
        state.rpc_waiters.lock().unwrap().remove(&req_id);
        return Err("phone not connected".into());
    }
    match rx.recv_timeout(timeout) {
        Ok(res) => res,
        Err(_) => {
            state.rpc_waiters.lock().unwrap().remove(&req_id);
            Err("request timed out".into())
        }
    }
}

fn handle_http(state: Arc<DaemonState>, mut stream: TcpStream) {
    let Some(req) = read_http_request(&mut stream) else {
        return;
    };

    if req.path == "/health" {
        send_json(
            &mut stream,
            "200 OK",
            &json!({ "ok": true, "pid": std::process::id() }),
        );
        return;
    }
    if !crypto::ct_eq(req.token.as_bytes(), state.api_token.as_bytes()) {
        send_json(
            &mut stream,
            "401 Unauthorized",
            &json!({ "error": "unauthorized" }),
        );
        return;
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/api/status") => {
            let cfg = state.config.lock().unwrap().clone();
            let sess = state.current_session();
            let ips = local_ipv4_addresses();
            let usb = state.usb_devices.lock().unwrap().clone();
            let pairing = state.pairing.lock().unwrap().as_ref().and_then(|p| {
                if p.is_valid() {
                    let qr_json = json!({
                        "v": 1,
                        "ips": ips,
                        "port": cfg.tcp_port,
                        "code": p.code,
                        "name": host_computer_name(),
                    })
                    .to_string();
                    let apk_url = ips
                        .first()
                        .map(|ip| format!("http://{ip}:{APK_SERVE_PORT}/PhoneBridge.apk"))
                        .unwrap_or_default();
                    Some(json!({
                        "code": p.code,
                        "expires_unix_ms": p.expires_unix_ms,
                        "qr_payload": qr_json,
                        "apk_url": apk_url,
                    }))
                } else {
                    None
                }
            });
            let conn = sess.as_ref().map(|s| {
                let transport_name = match s.transport {
                    1 => "USB",
                    2 => "Wi-Fi",
                    3 => "Tailscale",
                    4 => "Bluetooth",
                    _ => "Unknown",
                };
                json!({
                    "device_id": s.device_id,
                    "device_name": s.device_name,
                    "model": s.model.lock().unwrap().clone(),
                    "transport": transport_name,
                    "transport_code": s.transport,
                    "rtt_ms": s.rtt_ms.load(Ordering::Relaxed),
                    "battery_pct": s.battery_pct.load(Ordering::Relaxed),
                    "clip_read_mode": s.clip_read_mode.lock().unwrap().clone(),
                    "connected_at_ms": s.connected_at_ms,
                })
            });
            let transfers: Vec<TransferRecord> = state
                .recent_transfers
                .lock()
                .unwrap()
                .iter()
                .cloned()
                .collect();
            send_json(
                &mut stream,
                "200 OK",
                &json!({
                    "connected": sess.is_some(),
                    "session": conn,
                    "paired_devices": cfg.devices.iter().map(|d| json!({"device_id": d.device_id, "name": d.name, "last_seen_ms": d.last_seen_ms})).collect::<Vec<_>>(),
                    "usb_devices": usb,
                    "local_ips": ips,
                    "tcp_port": cfg.tcp_port,
                    "save_dir": cfg.save_dir,
                    "clipboard_sync_enabled": cfg.clipboard_sync_enabled,
                    "clipboard_image_sync": cfg.clipboard_image_sync,
                    "auto_copy_received_photo": cfg.auto_copy_received_photo,
                    "clip_tx_count": state.clip_tx_count.load(Ordering::Relaxed),
                    "clip_rx_count": state.clip_rx_count.load(Ordering::Relaxed),
                    "photo_rx_count": state.photo_rx_count.load(Ordering::Relaxed),
                    "photo_version": state.photo_version.load(Ordering::Relaxed),
                    "pairing": pairing,
                    "recent_transfers": transfers,
                }),
            );
        }
        ("GET", "/api/clipboard/history") => {
            let items: Vec<ClipHistoryItem> =
                state.clip_history.lock().unwrap().iter().cloned().collect();
            send_json(&mut stream, "200 OK", &json!({ "items": items }));
        }
        ("POST", "/api/clipboard/send") => {
            #[derive(Deserialize)]
            struct Body {
                text: String,
            }
            let Ok(b) = serde_json::from_slice::<Body>(&req.body) else {
                send_json(
                    &mut stream,
                    "400 Bad Request",
                    &json!({ "error": "invalid json" }),
                );
                return;
            };
            let canonical = b.text.replace("\r\n", "\n");
            let hash = crypto::sha256(canonical.as_bytes());
            *state.last_sent_clip.lock().unwrap() = Some((hash, Instant::now()));
            let mut payload = Vec::with_capacity(32 + canonical.len());
            payload.extend_from_slice(&hash);
            payload.extend_from_slice(canonical.as_bytes());
            let sent = state.send_to_phone(Message::new(
                Channel::Clipboard,
                op::CLIP_TEXT,
                state.alloc_req_id(),
                payload,
            ));
            if sent {
                state.clip_tx_count.fetch_add(1, Ordering::Relaxed);
                state.publish_shm();
                let id = state.next_clip_id.fetch_add(1, Ordering::Relaxed);
                let preview: String = canonical.chars().take(120).collect();
                state.record_clip_history(
                    ClipHistoryItem {
                        id,
                        direction: "pc_to_phone".into(),
                        kind: "text".into(),
                        preview,
                        full_text: Some(canonical.clone()),
                        size_bytes: canonical.len(),
                        sha256_hex: crypto::hex_encode(&hash),
                        timestamp_ms: unix_ms(),
                    },
                    None,
                );
                send_json(
                    &mut stream,
                    "200 OK",
                    &json!({ "ok": true, "sha256": crypto::hex_encode(&hash) }),
                );
            } else {
                send_json(
                    &mut stream,
                    "503 Service Unavailable",
                    &json!({ "error": "phone not connected" }),
                );
            }
        }
        ("POST", "/api/clipboard/copy_local") => {
            #[derive(Deserialize)]
            struct Body {
                id: u64,
            }
            let Ok(b) = serde_json::from_slice::<Body>(&req.body) else {
                send_json(
                    &mut stream,
                    "400 Bad Request",
                    &json!({ "error": "invalid json" }),
                );
                return;
            };
            let found = state
                .clip_history
                .lock()
                .unwrap()
                .iter()
                .find(|x| x.id == b.id)
                .cloned();
            if let Some(item) = found {
                if let Some(txt) = item.full_text {
                    let h = crypto::sha256(txt.as_bytes());
                    state.enqueue_clip_cmd(ClipCommand::SetText {
                        text: txt,
                        sha256: h,
                    });
                    send_json(&mut stream, "200 OK", &json!({ "ok": true }));
                    return;
                } else if let Some(img) = state
                    .clip_image_cache
                    .lock()
                    .unwrap()
                    .get(&item.id)
                    .cloned()
                {
                    let h = crypto::sha256(&img);
                    state.enqueue_clip_cmd(ClipCommand::SetImage {
                        bytes: img,
                        sha256: h,
                    });
                    send_json(&mut stream, "200 OK", &json!({ "ok": true }));
                    return;
                }
            }
            send_json(
                &mut stream,
                "404 Not Found",
                &json!({ "error": "item not found" }),
            );
        }
        ("POST", "/api/settings") => {
            #[derive(Deserialize)]
            struct Body {
                clipboard_sync_enabled: Option<bool>,
                clipboard_image_sync: Option<bool>,
                auto_copy_received_photo: Option<bool>,
                save_dir: Option<String>,
            }
            if let Ok(b) = serde_json::from_slice::<Body>(&req.body) {
                let mut cfg = state.config.lock().unwrap();
                if let Some(v) = b.clipboard_sync_enabled {
                    cfg.clipboard_sync_enabled = v;
                }
                if let Some(v) = b.clipboard_image_sync {
                    cfg.clipboard_image_sync = v;
                }
                if let Some(v) = b.auto_copy_received_photo {
                    cfg.auto_copy_received_photo = v;
                }
                if let Some(v) = b.save_dir {
                    if !v.trim().is_empty() {
                        let _ = std::fs::create_dir_all(&v);
                        cfg.save_dir = v;
                    }
                }
                let _ = cfg.save();
                send_json(&mut stream, "200 OK", &json!({ "ok": true }));
            } else {
                send_json(
                    &mut stream,
                    "400 Bad Request",
                    &json!({ "error": "invalid json" }),
                );
            }
        }
        ("GET", "/api/photos") => {
            let offset = parse_query_param(&req.query, "offset")
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            let limit = parse_query_param(&req.query, "limit")
                .and_then(|s| s.parse().ok())
                .unwrap_or(60);
            let bucket = parse_query_param(&req.query, "bucket").unwrap_or_default();
            let payload = serde_json::to_vec(&PhotoListReq {
                offset,
                limit,
                bucket,
            })
            .unwrap();
            match rpc_call(
                &state,
                Channel::PhotoRpc,
                op::PHOTO_LIST_REQ,
                payload,
                Duration::from_secs(10),
            ) {
                Ok(raw) => {
                    if let Ok(resp) = serde_json::from_slice::<PhotoListResp>(&raw) {
                        send_json(&mut stream, "200 OK", &serde_json::to_value(resp).unwrap());
                    } else {
                        send_resp(
                            &mut stream,
                            "200 OK",
                            "application/json; charset=utf-8",
                            &raw,
                        );
                    }
                }
                Err(e) => send_json(
                    &mut stream,
                    "503 Service Unavailable",
                    &json!({ "error": e }),
                ),
            }
        }
        ("GET", p) if p.starts_with("/api/photo/thumb/") => {
            let id_str = &p["/api/photo/thumb/".len()..];
            let Ok(photo_id) = id_str.parse::<i64>() else {
                send_json(
                    &mut stream,
                    "400 Bad Request",
                    &json!({ "error": "bad id" }),
                );
                return;
            };
            if let Some(cached) = state.thumb_cache.lock().unwrap().get(photo_id) {
                send_resp(&mut stream, "200 OK", "image/jpeg", &cached);
                return;
            }
            let size = parse_query_param(&req.query, "size")
                .and_then(|s| s.parse().ok())
                .unwrap_or(280);
            let payload = serde_json::to_vec(&PhotoThumbReq { id: photo_id, size }).unwrap();
            match rpc_call(
                &state,
                Channel::PhotoRpc,
                op::PHOTO_THUMB_REQ,
                payload,
                Duration::from_secs(10),
            ) {
                Ok(raw) if raw.len() > 8 => {
                    let jpeg = raw[8..].to_vec();
                    state
                        .thumb_cache
                        .lock()
                        .unwrap()
                        .put(photo_id, jpeg.clone());
                    send_resp(&mut stream, "200 OK", "image/jpeg", &jpeg);
                }
                Ok(_) => send_json(
                    &mut stream,
                    "404 Not Found",
                    &json!({ "error": "empty thumb" }),
                ),
                Err(e) => send_json(
                    &mut stream,
                    "503 Service Unavailable",
                    &json!({ "error": e }),
                ),
            }
        }
        ("POST", "/api/photo/save") => {
            #[derive(Deserialize)]
            struct Body {
                ids: Vec<i64>,
                #[serde(default)]
                copy_mode: String, // "none" | "image" | "files"
            }
            #[derive(Serialize)]
            struct Resp {
                saved: Vec<TransferRecord>,
                errors: Vec<String>,
            }
            let Ok(b) = serde_json::from_slice::<Body>(&req.body) else {
                send_json(
                    &mut stream,
                    "400 Bad Request",
                    &json!({ "error": "invalid json" }),
                );
                return;
            };
            let mut saved = Vec::new();
            let mut errors = Vec::new();
            let single_img_copy = b.copy_mode == "image" && b.ids.len() == 1;
            for &id in &b.ids {
                let Some(sess) = state.current_session() else {
                    errors.push(format!("photo {id}: phone disconnected"));
                    continue;
                };
                let req_id = state.alloc_req_id();
                let (tx, rx) = mpsc::sync_channel(1);
                let per_item_mode = if single_img_copy { "image" } else { "none" };
                state
                    .pull_copy_modes
                    .lock()
                    .unwrap()
                    .insert(req_id, (sess.session_id, per_item_mode.to_string(), tx));
                let payload = serde_json::to_vec(&PhotoGetReq { id }).unwrap();
                if !sess.out_tx.push(Message::new(
                    Channel::PhotoRpc,
                    op::PHOTO_GET_REQ,
                    req_id,
                    payload,
                )) {
                    state.pull_copy_modes.lock().unwrap().remove(&req_id);
                    errors.push(format!("photo {id}: phone disconnected"));
                    continue;
                }
                match rx.recv_timeout(Duration::from_secs(60)) {
                    Ok(Ok(rec)) => saved.push(rec),
                    Ok(Err(e)) => errors.push(format!("photo {id}: {e}")),
                    Err(_) => {
                        state.pull_copy_modes.lock().unwrap().remove(&req_id);
                        errors.push(format!("photo {id}: timeout"));
                    }
                }
            }
            if b.copy_mode == "files" && !saved.is_empty() {
                let paths: Vec<String> = saved.iter().map(|r| r.saved_path.clone()).collect();
                state.enqueue_clip_cmd(ClipCommand::SetFiles { paths });
            } else if b.copy_mode == "image" && !single_img_copy && !saved.is_empty() {
                // Multi-photo clipboard copy (including partial success where 1 of N succeeded!)
                if saved.len() == 1 {
                    if let Ok(bytes) = std::fs::read(&saved[0].saved_path) {
                        let h = crypto::sha256(&bytes);
                        state.enqueue_clip_cmd(ClipCommand::SetImage { bytes, sha256: h });
                    }
                } else {
                    let paths: Vec<String> = saved.iter().map(|r| r.saved_path.clone()).collect();
                    state.enqueue_clip_cmd(ClipCommand::SetFiles { paths });
                }
            }
            send_json(
                &mut stream,
                "200 OK",
                &serde_json::to_value(Resp { saved, errors }).unwrap(),
            );
        }
        ("POST", "/api/files/send") => {
            #[derive(Deserialize)]
            struct Body {
                paths: Vec<String>,
                #[serde(default)]
                notify: bool,
            }
            #[derive(Serialize)]
            struct Resp {
                sent: Vec<pb_proto::FilePushAck>,
                errors: Vec<String>,
            }
            let Ok(b) = serde_json::from_slice::<Body>(&req.body) else {
                send_json(
                    &mut stream,
                    "400 Bad Request",
                    &json!({ "error": "invalid json" }),
                );
                return;
            };
            if b.paths.is_empty() {
                send_json(
                    &mut stream,
                    "400 Bad Request",
                    &json!({ "error": "no paths" }),
                );
                return;
            }
            let mut sent = Vec::new();
            let mut errors = Vec::new();
            for p_str in &b.paths {
                let p = std::path::Path::new(p_str);
                match crate::transport::push_file_to_phone(&state, p) {
                    Ok(ack) => sent.push(ack),
                    Err(e) => errors.push(format!(
                        "{}: {e}",
                        p.file_name().and_then(|s| s.to_str()).unwrap_or(p_str)
                    )),
                }
            }
            if b.notify {
                if !sent.is_empty() {
                    let total_bytes: u64 = sent.iter().map(|x| x.size).sum();
                    let sz_str = if total_bytes >= 1024 * 1024 {
                        format!("{:.1} MB", total_bytes as f64 / (1024.0 * 1024.0))
                    } else {
                        format!("{} KB", (total_bytes / 1024).max(1))
                    };
                    let body_txt = if sent.len() == 1 {
                        format!("{} ({}) → 휴대폰 {}", sent[0].name, sz_str, sent[0].folder)
                    } else {
                        format!("{}개 파일 ({}) → 휴대폰 저장 완료", sent.len(), sz_str)
                    };
                    state.enqueue_clip_cmd(ClipCommand::NotifyReceived {
                        title: "PhoneBridge — 휴대폰으로 전송 완료".into(),
                        body: body_txt,
                        saved_path: String::new(),
                    });
                } else {
                    state.enqueue_clip_cmd(ClipCommand::NotifyReceived {
                        title: "PhoneBridge — 휴대폰 전송 실패".into(),
                        body: errors.join(", "),
                        saved_path: String::new(),
                    });
                }
            }
            let status = if sent.is_empty() {
                "503 Service Unavailable"
            } else {
                "200 OK"
            };
            send_json(
                &mut stream,
                status,
                &serde_json::to_value(Resp { sent, errors }).unwrap(),
            );
        }
        ("POST", "/api/pairing/start") => {
            // Also refresh USB devices when opening pairing modal so plugged-in phone appears immediately
            let usb_found = discover_usb_devices_cli();
            if !usb_found.is_empty() {
                *state.usb_devices.lock().unwrap() = usb_found;
            }
            let ap = ActivePairing::generate(300);
            let cfg = state.config.lock().unwrap().clone();
            let ips = local_ipv4_addresses();
            let qr_payload = json!({
                "v": 1,
                "ips": ips,
                "port": cfg.tcp_port,
                "code": ap.code,
                "name": host_computer_name(),
            })
            .to_string();
            let apk_url = ips
                .first()
                .map(|ip| format!("http://{ip}:{APK_SERVE_PORT}/PhoneBridge.apk"))
                .unwrap_or_default();
            let code = ap.code.clone();
            let exp = ap.expires_unix_ms;
            *state.pairing.lock().unwrap() = Some(ap);
            ensure_apk_server(state.clone());
            send_json(
                &mut stream,
                "200 OK",
                &json!({
                    "code": code,
                    "expires_unix_ms": exp,
                    "qr_payload": qr_payload,
                    "apk_url": apk_url,
                }),
            );
        }
        ("POST", "/api/pairing/stop") => {
            *state.pairing.lock().unwrap() = None;
            send_json(&mut stream, "200 OK", &json!({ "ok": true }));
        }
        ("POST", "/api/usb/setup") => {
            #[derive(Deserialize)]
            struct Body {
                serial: Option<String>,
            }
            let serial = serde_json::from_slice::<Body>(&req.body)
                .ok()
                .and_then(|b| b.serial)
                .or_else(|| state.usb_devices.lock().unwrap().first().cloned())
                .or_else(|| {
                    let found = discover_usb_devices_cli();
                    if !found.is_empty() {
                        *state.usb_devices.lock().unwrap() = found.clone();
                    }
                    found.into_iter().next()
                });
            let Some(ser) = serial else {
                send_json(
                    &mut stream,
                    "400 Bad Request",
                    &json!({ "error": "USB로 연결된 휴대폰이 없습니다" }),
                );
                return;
            };
            match provision_usb_device(&state, &ser) {
                Ok(msg) => send_json(
                    &mut stream,
                    "200 OK",
                    &json!({ "ok": true, "message": msg }),
                ),
                Err(e) => send_json(
                    &mut stream,
                    "500 Internal Server Error",
                    &json!({ "error": e }),
                ),
            }
        }
        ("POST", "/api/device/add_direct") => {
            #[derive(Deserialize)]
            struct Body {
                device_id: String,
                name: String,
                secret_hex: String,
            }
            let Ok(b) = serde_json::from_slice::<Body>(&req.body) else {
                send_json(
                    &mut stream,
                    "400 Bad Request",
                    &json!({ "error": "invalid json" }),
                );
                return;
            };
            state.config.lock().unwrap().upsert_device(PairedDevice {
                device_id: b.device_id,
                name: b.name,
                secret_hex: b.secret_hex,
                last_seen_ms: unix_ms(),
            });
            state.publish_shm();
            send_json(&mut stream, "200 OK", &json!({ "ok": true }));
        }
        ("POST", "/api/quit") => {
            state.shutdown_all.store(true, Ordering::SeqCst);
            state.publish_shm();
            send_json(&mut stream, "200 OK", &json!({ "ok": true }));
            let hwnd = state.clip_hwnd.load(Ordering::Relaxed) as *mut std::ffi::c_void;
            if !hwnd.is_null() {
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                        hwnd,
                        windows_sys::Win32::UI::WindowsAndMessaging::WM_CLOSE,
                        0,
                        0,
                    );
                }
            }
            let st_exit = state.clone();
            std::thread::spawn(move || {
                // Wait up to 400ms for Win32 clipboard thread to NIM_DELETE tray icon cleanly
                for _ in 0..20 {
                    if st_exit.clip_hwnd.load(Ordering::Acquire) == 0 {
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
                std::process::exit(0);
            });
        }
        ("POST", "/api/open_folder") => {
            #[derive(Deserialize)]
            struct Body {
                select_path: Option<String>,
            }
            let sel = serde_json::from_slice::<Body>(&req.body)
                .ok()
                .and_then(|b| b.select_path);
            let save_dir = state.config.lock().unwrap().save_dir.clone();
            let _ = std::fs::create_dir_all(&save_dir);
            if let Some(p) = sel {
                let _ = Command::new("explorer.exe")
                    .raw_arg(format!("/select,\"{p}\""))
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn();
            } else {
                let _ = Command::new("explorer.exe")
                    .arg(&save_dir)
                    .creation_flags(CREATE_NO_WINDOW)
                    .spawn();
            }
            send_json(&mut stream, "200 OK", &json!({ "ok": true }));
        }
        _ => send_json(
            &mut stream,
            "404 Not Found",
            &json!({ "error": "not found" }),
        ),
    }
}
