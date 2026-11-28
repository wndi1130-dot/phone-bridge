use crate::config::{host_computer_name, monotonic_ms, unix_ms, PairedDevice};
use crate::state::{
    ActiveSession, ClipCommand, ClipHistoryItem, DaemonState, PendingStream, PriorityQueue,
    TransferRecord,
};
use pb_proto::shm::{TRANSPORT_BLUETOOTH, TRANSPORT_TAILSCALE, TRANSPORT_USB, TRANSPORT_WIFI};
use pb_proto::{
    crypto, op, read_raw_frame, write_raw_frame, Channel, ClientHello, HelloInfo,
    IncrementalFrameReader, Message, PhotoStreamStart, ServerHello, FLAG_AUTH_PAIRED,
    FLAG_AUTH_PAIRING, STATUS_BAD_PAIR_CODE, STATUS_OK, STATUS_RATE_LIMITED, STATUS_UNKNOWN_DEVICE,
};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

pub trait TransportIo: Read + Write + Send + Sync + Sized + 'static {
    fn set_read_timeout_dur(&mut self, dur: Option<Duration>);
    fn set_write_timeout_dur(&mut self, dur: Option<Duration>);
    fn clone_writer(&self) -> io::Result<Self>;
    fn shutdown_io(&self);
}

impl TransportIo for TcpStream {
    fn set_read_timeout_dur(&mut self, dur: Option<Duration>) {
        let _ = self.set_read_timeout(dur);
    }
    fn set_write_timeout_dur(&mut self, dur: Option<Duration>) {
        let _ = self.set_write_timeout(dur);
    }
    fn clone_writer(&self) -> io::Result<Self> {
        self.try_clone()
    }
    fn shutdown_io(&self) {
        let _ = self.shutdown(std::net::Shutdown::Both);
    }
}

pub fn spawn_listeners(state: Arc<DaemonState>) {
    let tcp_port = state.config.lock().unwrap().tcp_port;

    // 1. TCP listener (Phone -> Laptop) — blocking accept = 0 wakeups/sec, 0.00% idle CPU
    let st_tcp = state.clone();
    std::thread::Builder::new()
        .name("tcp-accept".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let bind_addr = format!("0.0.0.0:{tcp_port}");
            let Ok(listener) = TcpListener::bind(&bind_addr) else {
                return;
            };
            for incoming in listener.incoming() {
                if st_tcp.shutdown_all.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(stream) = incoming {
                    let Ok(peer) = stream.peer_addr() else {
                        continue;
                    };
                    let st = st_tcp.clone();
                    std::thread::Builder::new()
                        .name("phone-sess".into())
                        .stack_size(512 * 1024)
                        .spawn(move || handle_client(st, stream, peer))
                        .ok();
                }
            }
        })
        .ok();

    // 2. UDP discovery responder (LAN auto-discovery)
    let st_udp = state.clone();
    std::thread::Builder::new()
        .name("udp-disc".into())
        .stack_size(128 * 1024)
        .spawn(move || run_udp_discovery(st_udp, tcp_port))
        .ok();

    // 3. Heartbeat & shared-memory refresher
    let st_hb = state.clone();
    std::thread::Builder::new()
        .name("heartbeat".into())
        .stack_size(128 * 1024)
        .spawn(move || run_heartbeat(st_hb))
        .ok();

    // 4. Firewall-proof outbound LAN dialer (works even when Windows Wi-Fi profile is Public!)
    //    Zero packets when already connected; when disconnected, sends signed outbound UDP probe
    //    and opens outbound TCP to the paired phone's listener.
    let st_dial = state.clone();
    std::thread::Builder::new()
        .name("lan-dialer".into())
        .stack_size(256 * 1024)
        .spawn(move || run_outbound_lan_dialer(st_dial, tcp_port))
        .ok();
}

fn subnet_broadcasts() -> Vec<String> {
    let mut addrs = Vec::new();
    for ip in crate::config::local_ipv4_addresses() {
        if ip
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(crate::config::is_tailscale_cgnat)
        {
            continue;
        }
        let octs: Vec<&str> = ip.split('.').collect();
        if octs.len() == 4 {
            addrs.push(format!("{}.{}.{}.255", octs[0], octs[1], octs[2]));
        }
    }
    addrs.push("255.255.255.255".to_string());
    addrs
}

fn run_outbound_lan_dialer(state: Arc<DaemonState>, port: u16) {
    while !state.shutdown_all.load(Ordering::Relaxed) {
        // Also probe Wi-Fi gently every 12s when on Bluetooth so we seamlessly upgrade back to Wi-Fi!
        if let Some(s) = state.current_session() {
            if s.transport != TRANSPORT_BLUETOOTH {
                std::thread::sleep(Duration::from_secs(2));
                continue;
            }
            std::thread::sleep(Duration::from_secs(12));
        }
        let (devices, active_id) = {
            let c = state.config.lock().unwrap();
            (c.devices.clone(), c.active_device_id.clone())
        };
        let target_devices: Vec<PairedDevice> = match &active_id {
            Some(aid) => devices
                .into_iter()
                .filter(|d| &d.device_id == aid)
                .collect(),
            None => devices,
        };
        if target_devices.is_empty() {
            std::thread::sleep(Duration::from_secs(3));
            continue;
        }

        if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
            let _ = sock.set_broadcast(true);
            let _ = sock.set_read_timeout(Some(Duration::from_millis(600)));
            let nonce_hex = crypto::hex_encode(&crypto::random_bytes::<8>());
            let bcasts = subnet_broadcasts();

            for dev in &target_devices {
                let Some(sec) = dev.secret_bytes() else {
                    continue;
                };
                let tag = pb_proto::discovery_tag(&sec, b"PBSCAN1", &dev.device_id, &nonce_hex);
                let pkt = format!("PBSCAN1|{}|{}|{}", dev.device_id, nonce_hex, tag);
                for b in &bcasts {
                    let _ = sock.send_to(pkt.as_bytes(), format!("{b}:{port}"));
                }
            }

            let mut buf = [0u8; 512];
            if let Ok((n, src)) = sock.recv_from(&mut buf) {
                if let Ok(msg) = std::str::from_utf8(&buf[..n]) {
                    // PBPHONE1|<device_id>|<port>|<reply_tag>
                    let parts: Vec<&str> = msg.trim().split('|').collect();
                    if parts.len() == 4 && parts[0] == "PBPHONE1" {
                        let dev_id = parts[1];
                        let phone_port: u16 = parts[2].parse().unwrap_or(port);
                        let reply_tag = parts[3];
                        let valid = target_devices.iter().any(|d| {
                            d.device_id == dev_id
                                && d.secret_bytes().is_some_and(|sec| {
                                    let exp = pb_proto::discovery_tag(
                                        &sec,
                                        b"PBPHONE1",
                                        dev_id,
                                        &nonce_hex,
                                    );
                                    crypto::ct_eq(exp.as_bytes(), reply_tag.as_bytes())
                                })
                        });
                        let can_upgrade = state
                            .current_session()
                            .is_none_or(|s| s.transport == TRANSPORT_BLUETOOTH);
                        if valid && can_upgrade {
                            let target = SocketAddr::new(src.ip(), phone_port);
                            if let Ok(stream) =
                                TcpStream::connect_timeout(&target, Duration::from_millis(1200))
                            {
                                let st = state.clone();
                                std::thread::Builder::new()
                                    .name("phone-out".into())
                                    .stack_size(512 * 1024)
                                    .spawn(move || handle_client(st, stream, target))
                                    .ok();
                                std::thread::sleep(Duration::from_secs(2));
                                continue;
                            }
                        }
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(1500));
    }
}

fn run_udp_discovery(state: Arc<DaemonState>, port: u16) {
    let Ok(sock) = UdpSocket::bind(format!("0.0.0.0:{port}")) else {
        return;
    };
    let mut buf = [0u8; 512];
    let my_name = host_computer_name();

    while !state.shutdown_all.load(Ordering::Relaxed) {
        let Ok((n, src)) = sock.recv_from(&mut buf) else {
            continue;
        };
        let Ok(msg) = std::str::from_utf8(&buf[..n]) else {
            continue;
        };
        // Format: PBDISC1|<device_id>|<nonce_hex>|<tag_hex>
        let parts: Vec<&str> = msg.trim().split('|').collect();
        if parts.len() != 4 || parts[0] != "PBDISC1" {
            continue;
        }
        let (dev_id, nonce_hex, tag) = (parts[1], parts[2], parts[3]);
        let secret = {
            let cfg = state.config.lock().unwrap();
            cfg.find_device(dev_id).and_then(|d| d.secret_bytes())
        };
        let Some(sec) = secret else { continue };
        let expected = pb_proto::discovery_tag(&sec, b"PBDISC1", dev_id, nonce_hex);
        if !crypto::ct_eq(expected.as_bytes(), tag.as_bytes()) {
            continue;
        }
        let reply_tag = pb_proto::discovery_tag(&sec, b"PBHERE1", dev_id, nonce_hex);
        let reply = format!("PBHERE1|{port}|{my_name}|{reply_tag}");
        let _ = sock.send_to(reply.as_bytes(), src);
    }
}

fn run_heartbeat(state: Arc<DaemonState>) {
    let mut idle_ticks: u32 = 0;
    while !state.shutdown_all.load(Ordering::Relaxed) {
        std::thread::sleep(Duration::from_secs(5));
        idle_ticks = idle_ticks.wrapping_add(1);

        if let Some(sess) = state.current_session() {
            let now_mono = monotonic_ms();
            let last_rx = sess.last_rx_mono_ms.load(Ordering::Relaxed);
            // Dead peer detection: 25s monotonic with zero incoming bytes -> force-abort zombie session
            if now_mono.saturating_sub(last_rx) > 25_000 {
                sess.shutdown.store(true, Ordering::SeqCst);
                sess.out_tx.close();
                (sess.shutdown_io)();
            } else {
                let ts = now_mono.to_be_bytes().to_vec();
                sess.out_tx.push(Message::new(
                    Channel::Control,
                    op::PING,
                    state.alloc_req_id(),
                    ts,
                ));
            }
        }
        state.publish_shm();
        // Periodically trim working set after bursts so idle RAM stays ~4-6 MB
        if idle_ticks.is_multiple_of(6) {
            unsafe {
                windows_sys::Win32::System::Threading::SetProcessWorkingSetSize(
                    windows_sys::Win32::System::Threading::GetCurrentProcess(),
                    usize::MAX,
                    usize::MAX,
                );
            }
        }
    }
}

pub fn transport_priority(t: u32) -> u8 {
    match t {
        TRANSPORT_USB => 3,
        TRANSPORT_WIFI | TRANSPORT_TAILSCALE => 2,
        TRANSPORT_BLUETOOTH => 1,
        _ => 0,
    }
}

fn classify_transport(peer: SocketAddr, hint: u8) -> u32 {
    if peer.ip().is_loopback() || hint as u32 == TRANSPORT_USB {
        return TRANSPORT_USB;
    }
    if let IpAddr::V4(v4) = peer.ip() {
        if crate::config::is_tailscale_cgnat(v4) {
            return TRANSPORT_TAILSCALE;
        }
    }
    TRANSPORT_WIFI
}

fn handle_client(state: Arc<DaemonState>, stream: TcpStream, peer: SocketAddr) {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_nodelay(true);
    let hint_t = classify_transport(peer, 0);
    handle_client_io(state, stream, hint_t);
}

pub fn handle_client_io<S: TransportIo>(
    state: Arc<DaemonState>,
    mut stream: S,
    base_transport: u32,
) {
    stream.set_read_timeout_dur(Some(Duration::from_secs(10)));
    stream.set_write_timeout_dur(Some(Duration::from_secs(10)));

    // 1. Read ClientHello
    let Ok(ch_raw) = read_raw_frame(&mut stream) else {
        return;
    };
    let Ok(ch) = ClientHello::decode(&ch_raw) else {
        return;
    };

    let server_nonce = crypto::random_bytes::<32>();
    let server_name = host_computer_name();

    // 2. Authenticate either paired device or active 6-digit pairing session
    let (active_secret, auth_key, enc_new_secret, newly_paired) = if ch.flags == FLAG_AUTH_PAIRED {
        let (found, allowed) = {
            let cfg = state.config.lock().unwrap();
            let allowed = cfg
                .active_device_id
                .as_ref()
                .is_none_or(|aid| aid == &ch.device_id);
            (cfg.find_device(&ch.device_id), allowed)
        };
        let Some(dev) = (if allowed {
            found.and_then(|d| d.secret_bytes())
        } else {
            None
        }) else {
            let sh = ServerHello {
                status: STATUS_UNKNOWN_DEVICE,
                server_nonce,
                server_mac: [0u8; 32],
                server_name,
                encrypted_new_secret: None,
            };
            let _ = write_raw_frame(&mut stream, &sh.encode());
            return;
        };
        (dev, dev, None, false)
    } else if ch.flags == FLAG_AUTH_PAIRING {
        // Allow pairing new devices or re-pairing an existing device when a valid 6-digit code
        // is actively open (protected by PBKDF2-60k + 5-attempt lockout + 5-min TTL + ClientAuth MAC).
        let (active_code, rate_limited) = {
            let mut p = state.pairing.lock().unwrap();
            match p.as_ref() {
                Some(ap) if ap.is_valid() => (Some(ap.code.clone()), false),
                Some(ap) if ap.failed_attempts >= 5 => {
                    *p = None;
                    (None, true)
                }
                _ => {
                    *p = None;
                    (None, false)
                }
            }
        };
        let Some(code) = active_code else {
            let sh = ServerHello {
                status: if rate_limited {
                    STATUS_RATE_LIMITED
                } else {
                    STATUS_BAD_PAIR_CODE
                },
                server_nonce,
                server_mac: [0u8; 32],
                server_name,
                encrypted_new_secret: None,
            };
            let _ = write_raw_frame(&mut stream, &sh.encode());
            return;
        };
        let pair_key = crypto::pairing_key_from_code(&code);
        let new_secret = crypto::random_bytes::<32>();
        let Ok(enc) = crypto::encrypt_pairing_secret(&pair_key, &server_nonce, &new_secret) else {
            return;
        };
        (new_secret, pair_key, Some(enc), true)
    } else {
        return;
    };

    let server_mac = crypto::hmac_sha256(
        &auth_key,
        &[
            b"PB01-SERVER",
            &ch.client_nonce,
            &server_nonce,
            ch.device_id.as_bytes(),
        ],
    );
    let sh = ServerHello {
        status: STATUS_OK,
        server_nonce,
        server_mac,
        server_name,
        encrypted_new_secret: enc_new_secret,
    };
    if write_raw_frame(&mut stream, &sh.encode()).is_err() {
        return;
    }

    // 3. Read ClientAuth (32B MAC under active_secret)
    let Ok(ca_raw) = read_raw_frame(&mut stream) else {
        if newly_paired {
            if let Some(ap) = state.pairing.lock().unwrap().as_mut() {
                ap.failed_attempts = ap.failed_attempts.saturating_add(1);
            }
        }
        return;
    };
    if ca_raw.len() != 32 {
        if newly_paired {
            if let Some(ap) = state.pairing.lock().unwrap().as_mut() {
                ap.failed_attempts = ap.failed_attempts.saturating_add(1);
            }
        }
        return;
    }
    let mut ca = [0u8; 32];
    ca.copy_from_slice(&ca_raw);
    let ok = crypto::verify_hmac(
        &active_secret,
        &[
            b"PB01-CLIENT",
            &server_nonce,
            &ch.client_nonce,
            ch.device_id.as_bytes(),
        ],
        &ca,
    );
    if !ok {
        if newly_paired {
            if let Some(ap) = state.pairing.lock().unwrap().as_mut() {
                ap.failed_attempts = ap.failed_attempts.saturating_add(1);
            }
        }
        return;
    }

    // Persist newly paired or updated device metadata
    {
        let mut cfg = state.config.lock().unwrap();
        cfg.upsert_device(PairedDevice {
            device_id: ch.device_id.clone(),
            name: ch.device_name.clone(),
            secret_hex: crypto::hex_encode(&active_secret),
            last_seen_ms: unix_ms(),
        });
    }
    if newly_paired {
        *state.pairing.lock().unwrap() = None;
    }

    // 4. Derive AES-256-GCM directional session ciphers
    let cipher_tx =
        crypto::SessionCipher::derive(&active_secret, &ch.client_nonce, &server_nonce, true);
    let mut cipher_rx =
        crypto::SessionCipher::derive(&active_secret, &ch.client_nonce, &server_nonce, true);

    let Ok(mut write_stream) = stream.clone_writer() else {
        return;
    };
    let Ok(killer_stream) = stream.clone_writer() else {
        return;
    };
    let shutdown_io: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
        killer_stream.shutdown_io();
    });
    stream.set_read_timeout_dur(Some(Duration::from_secs(2)));
    write_stream.set_write_timeout_dur(Some(Duration::from_secs(15)));

    let transport = if base_transport == TRANSPORT_BLUETOOTH {
        TRANSPORT_BLUETOOTH
    } else if ch.transport_hint as u32 == TRANSPORT_USB {
        TRANSPORT_USB
    } else {
        base_transport
    };
    let session_id = state.next_session_id.fetch_add(1, Ordering::Relaxed);
    let out_tx = Arc::new(PriorityQueue::new());
    let shutdown = Arc::new(AtomicBool::new(false));
    let now_unix = unix_ms();
    let now_mono = monotonic_ms();

    let sess = Arc::new(ActiveSession {
        session_id,
        device_id: ch.device_id.clone(),
        device_name: ch.device_name.clone(),
        transport,
        out_tx: out_tx.clone(),
        shutdown: shutdown.clone(),
        shutdown_io: shutdown_io.clone(),
        connected_at_ms: now_unix,
        last_rx_mono_ms: AtomicU64::new(now_mono),
        rtt_ms: AtomicU32::new(1),
        battery_pct: AtomicU32::new(0xFF),
        clip_read_mode: std::sync::Mutex::new("unknown".into()),
        model: std::sync::Mutex::new(ch.device_name.clone()),
    });

    // Replace previous session cleanly, refusing downgrade if a higher-priority session is alive
    {
        let mut slot = state.session.lock().unwrap();
        if let Some(old) = slot.as_ref() {
            let old_alive =
                now_mono.saturating_sub(old.last_rx_mono_ms.load(Ordering::Relaxed)) < 10_000;
            if old_alive && transport_priority(transport) < transport_priority(old.transport) {
                stream.shutdown_io();
                return;
            }
        }
        if let Some(old) = slot.replace(sess.clone()) {
            old.shutdown.store(true, Ordering::SeqCst);
            old.out_tx.close();
            (old.shutdown_io)();
        }
    }
    state.thumb_cache.lock().unwrap().clear();
    state.photo_version.fetch_add(1, Ordering::Relaxed);
    state.publish_shm();

    // Send immediate initial ping to measure RTT (monotonic ms)
    out_tx.push(Message::new(
        Channel::Control,
        op::PING,
        state.alloc_req_id(),
        now_mono.to_be_bytes().to_vec(),
    ));

    // Spawn priority writer thread
    let w_queue = out_tx.clone();
    let w_stop = shutdown.clone();
    let writer_handle = std::thread::Builder::new()
        .name("phone-tx".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            let mut cipher = cipher_tx;
            while let Some(msg) = w_queue.pop_blocking() {
                if w_stop.load(Ordering::Relaxed) {
                    break;
                }
                let pt = msg.encode();
                let Ok(sealed) = cipher.seal(&pt) else {
                    w_stop.store(true, Ordering::SeqCst);
                    break;
                };
                if write_raw_frame(&mut write_stream, &sealed).is_err() {
                    w_stop.store(true, Ordering::SeqCst);
                    break;
                }
            }
            write_stream.shutdown_io();
        })
        .ok();

    // Reader loop using IncrementalFrameReader so 2s timeouts NEVER desync stream framing
    let mut frame_reader = IncrementalFrameReader::new();
    while !shutdown.load(Ordering::Relaxed) && !state.shutdown_all.load(Ordering::Relaxed) {
        match frame_reader.read_frame(&mut stream, || {
            sess.last_rx_mono_ms
                .store(monotonic_ms(), Ordering::Relaxed);
        }) {
            Ok(sealed) => {
                let Ok(pt) = cipher_rx.open(&sealed) else {
                    break;
                };
                let Ok(msg) = Message::decode(&pt) else {
                    break;
                };
                sess.last_rx_mono_ms
                    .store(monotonic_ms(), Ordering::Relaxed);
                dispatch_incoming(&state, &sess, msg);
            }
            Err(e)
                if e.kind() == io::ErrorKind::WouldBlock || e.kind() == io::ErrorKind::TimedOut =>
            {
                continue;
            }
            Err(_) => break,
        }
    }

    // Cleanup session
    shutdown.store(true, Ordering::SeqCst);
    out_tx.close();
    stream.shutdown_io();
    if let Some(h) = writer_handle {
        let _ = h.join();
    }

    let mut cleared_current = false;
    {
        let mut slot = state.session.lock().unwrap();
        if slot
            .as_ref()
            .is_some_and(|cur| cur.session_id == session_id)
        {
            *slot = None;
            cleared_current = true;
        }
    }
    state.cleanup_session_streams(session_id, "session closed");
    if cleared_current {
        state.fail_all_waiters("phone disconnected");
        state.publish_shm();
    }
}

fn dispatch_incoming(state: &Arc<DaemonState>, sess: &Arc<ActiveSession>, msg: Message) {
    match msg.opcode {
        op::PING => {
            sess.out_tx.push(Message::new(
                Channel::Control,
                op::PONG,
                msg.req_id,
                msg.body,
            ));
        }
        op::PONG => {
            if msg.body.len() == 8 {
                let sent = u64::from_be_bytes(msg.body[..8].try_into().unwrap());
                let rtt = monotonic_ms().saturating_sub(sent).min(9999) as u32;
                sess.rtt_ms.store(rtt, Ordering::Relaxed);
                state.publish_shm();
            }
        }
        op::HELLO_INFO => {
            if let Ok(info) = serde_json::from_slice::<HelloInfo>(&msg.body) {
                state.update_hello_info(&info);
            }
        }
        op::ERROR => {
            let err_text = String::from_utf8_lossy(&msg.body).to_string();
            if let Some((_, tx)) = state.rpc_waiters.lock().unwrap().remove(&msg.req_id) {
                let _ = tx.send(Err(err_text.clone()));
            }
            if let Some((_, _, tx)) = state.pull_copy_modes.lock().unwrap().remove(&msg.req_id) {
                let _ = tx.send(Err(err_text));
            }
        }
        op::CLIP_TEXT => {
            if msg.body.len() < 32 {
                return;
            }
            let sync_on = state.config.lock().unwrap().clipboard_sync_enabled;
            if !sync_on {
                return;
            }
            let mut hash = [0u8; 32];
            hash.copy_from_slice(&msg.body[..32]);
            let Ok(text) = String::from_utf8(msg.body[32..].to_vec()) else {
                return;
            };
            let canonical = text.replace("\r\n", "\n");
            let calc_hash = crypto::sha256(canonical.as_bytes());
            // Echo suppression check
            if let Some((sh, at)) = *state.last_sent_clip.lock().unwrap() {
                if sh == calc_hash && at.elapsed().as_millis() < 2500 {
                    return;
                }
            }
            state.record_remote_clip_hash(calc_hash);
            state.enqueue_clip_cmd(ClipCommand::SetText {
                text: canonical.clone(),
                sha256: calc_hash,
            });
            state.clip_rx_count.fetch_add(1, Ordering::Relaxed);
            state.publish_shm();
            let id = state.next_clip_id.fetch_add(1, Ordering::Relaxed);
            let preview: String = canonical.chars().take(120).collect();
            state.record_clip_history(
                ClipHistoryItem {
                    id,
                    direction: "phone_to_pc".into(),
                    kind: "text".into(),
                    preview,
                    full_text: Some(canonical.clone()),
                    size_bytes: canonical.len(),
                    sha256_hex: crypto::hex_encode(&calc_hash),
                    timestamp_ms: unix_ms(),
                },
                None,
            );
            let mut ack = Vec::with_capacity(33);
            ack.extend_from_slice(&hash);
            ack.push(1);
            sess.out_tx.push(Message::new(
                Channel::Clipboard,
                op::CLIP_ACK,
                msg.req_id,
                ack,
            ));
        }
        op::CLIP_IMAGE => {
            if msg.body.len() <= 32 {
                return;
            }
            let (sync_on, img_on) = {
                let c = state.config.lock().unwrap();
                (c.clipboard_sync_enabled, c.clipboard_image_sync)
            };
            if !sync_on || !img_on {
                return;
            }
            let mut hash = [0u8; 32];
            hash.copy_from_slice(&msg.body[..32]);
            let img_bytes = msg.body[32..].to_vec();
            let calc_hash = crypto::sha256(&img_bytes);
            if let Some((sh, at)) = *state.last_sent_clip.lock().unwrap() {
                if sh == calc_hash && at.elapsed().as_millis() < 2500 {
                    return;
                }
            }
            state.record_remote_clip_hash(calc_hash);
            state.enqueue_clip_cmd(ClipCommand::SetImage {
                bytes: img_bytes.clone(),
                sha256: calc_hash,
            });
            state.clip_rx_count.fetch_add(1, Ordering::Relaxed);
            state.publish_shm();
            let id = state.next_clip_id.fetch_add(1, Ordering::Relaxed);
            state.record_clip_history(
                ClipHistoryItem {
                    id,
                    direction: "phone_to_pc".into(),
                    kind: "image".into(),
                    preview: format!("[이미지 {} KB]", img_bytes.len() / 1024),
                    full_text: None,
                    size_bytes: img_bytes.len(),
                    sha256_hex: crypto::hex_encode(&calc_hash),
                    timestamp_ms: unix_ms(),
                },
                Some(img_bytes),
            );
            let mut ack = Vec::with_capacity(33);
            ack.extend_from_slice(&hash);
            ack.push(1);
            sess.out_tx.push(Message::new(
                Channel::Clipboard,
                op::CLIP_ACK,
                msg.req_id,
                ack,
            ));
        }
        op::PHOTO_LIST_RESP | op::PHOTO_THUMB_RESP | op::PHOTO_STREAM_ACK => {
            if let Some((_, tx)) = state.rpc_waiters.lock().unwrap().remove(&msg.req_id) {
                let _ = tx.send(Ok(msg.body));
            }
        }
        op::PHOTO_CHANGED => {
            state.photo_version.fetch_add(1, Ordering::Relaxed);
        }
        op::PHOTO_STREAM_START => {
            handle_stream_start(state, sess.session_id, msg.req_id, &msg.body)
        }
        op::PHOTO_STREAM_CHUNK => handle_stream_chunk(state, sess, msg.req_id, &msg.body),
        op::PHOTO_STREAM_END => handle_stream_end(state, msg.req_id, &msg.body),
        op::PHOTO_STREAM_CANCEL => {
            let reason = String::from_utf8_lossy(&msg.body).to_string();
            if let Some((_, tx)) = state.rpc_waiters.lock().unwrap().remove(&msg.req_id) {
                let _ = tx.send(Err(reason.clone()));
            }
            if let Some(mut st) = state.active_streams.lock().unwrap().remove(&msg.req_id) {
                let path = st.part_path.clone();
                let tx = st.done_tx.take();
                drop(st);
                let _ = fs::remove_file(&path);
                if let Some(tx) = tx {
                    let _ = tx.send(Err(reason));
                }
            }
        }
        _ => {}
    }
}

const MAX_PHOTO_STREAM_BYTES: u64 = 2 * 1024 * 1024 * 1024; // 2 GiB safety cap (photos, videos, PDFs, ZIPs)

fn is_image_file(mime: &str, name: &str) -> bool {
    if mime.starts_with("image/") {
        return true;
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "jpg" | "jpeg" | "png" | "webp" | "heic" | "heif" | "gif" | "bmp"
    )
}

fn dest_dir_for_stream(state: &DaemonState, start: &PhotoStreamStart) -> PathBuf {
    let photo_dir = PathBuf::from(&state.config.lock().unwrap().save_dir);
    if start.direction == "push" && !is_image_file(&start.mime, &start.name) {
        let base = std::env::var_os("USERPROFILE")
            .map(PathBuf::from)
            .unwrap_or(photo_dir);
        base.join("Downloads").join("PhoneBridge")
    } else {
        photo_dir
    }
}

fn is_windows_reserved(stem: &str) -> bool {
    matches!(
        stem.to_ascii_uppercase().as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("photo.jpg");
    let clean: String = base
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' | '\0'..='\x1f' => '_',
            _ => c,
        })
        .collect();
    let trimmed = clean.trim_matches(|c| c == '.' || c == ' ');
    let stem = Path::new(trimmed)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    let ext = Path::new(trimmed)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    if trimmed.is_empty() || stem.is_empty() || is_windows_reserved(stem) {
        return format!("photo_{}.jpg", unix_ms());
    }
    // Cap filename length to keep paths safely below legacy MAX_PATH even with Korean UTF-16 names
    let capped_stem: String = stem.chars().take(120).collect();
    let capped_ext: String = ext.chars().take(16).collect();
    if capped_ext.is_empty() {
        capped_stem
    } else {
        format!("{capped_stem}.{capped_ext}")
    }
}

fn unique_dest_path(dir: &Path, clean_name: &str) -> PathBuf {
    let first = dir.join(clean_name);
    if !first.exists() {
        return first;
    }
    let stem = Path::new(clean_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("photo");
    let ext = Path::new(clean_name)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("");
    for i in 2..10_000 {
        let cand = if ext.is_empty() {
            dir.join(format!("{stem} ({i})"))
        } else {
            dir.join(format!("{stem} ({i}).{ext}"))
        };
        if !cand.exists() {
            return cand;
        }
    }
    if ext.is_empty() {
        dir.join(format!("{stem}_{}", unix_ms()))
    } else {
        dir.join(format!("{stem}_{}.{ext}", unix_ms()))
    }
}

fn handle_stream_start(state: &Arc<DaemonState>, session_id: u64, req_id: u32, body: &[u8]) {
    let Ok(start) = serde_json::from_slice::<PhotoStreamStart>(body) else {
        return;
    };
    let auto_copy = state.config.lock().unwrap().auto_copy_received_photo;
    let save_dir = dest_dir_for_stream(state, &start);
    let _ = fs::create_dir_all(&save_dir);
    let part_path = save_dir.join(format!(".pb_part_{}_{}.tmp", req_id, unix_ms()));
    // Only consume pull_copy_modes for genuine "pull" streams (never for phone-initiated "push")
    let pull_info = if start.direction == "pull" {
        state.pull_copy_modes.lock().unwrap().remove(&req_id)
    } else {
        None
    };
    let (copy_mode, done_tx) = match pull_info {
        Some((_, cm, tx)) => (cm, Some(tx)),
        None => (
            if auto_copy {
                "image".into()
            } else {
                "none".into()
            },
            None,
        ),
    };
    match File::create(&part_path) {
        Ok(file) => {
            if let Some(mut old) = state.active_streams.lock().unwrap().insert(
                req_id,
                PendingStream {
                    session_id,
                    start,
                    part_path,
                    file,
                    hasher: Sha256::new(),
                    received: 0,
                    copy_mode,
                    done_tx,
                },
            ) {
                let old_path = old.part_path.clone();
                let old_tx = old.done_tx.take();
                drop(old);
                let _ = fs::remove_file(&old_path);
                if let Some(tx) = old_tx {
                    let _ = tx.send(Err("superseded stream".into()));
                }
            }
        }
        Err(e) => {
            if let Some(tx) = done_tx {
                let _ = tx.send(Err(format!("create file failed: {e}")));
            }
        }
    }
}

fn handle_stream_chunk(
    state: &Arc<DaemonState>,
    sess: &Arc<ActiveSession>,
    req_id: u32,
    body: &[u8],
) {
    if body.len() < 8 {
        return;
    }
    let chunk = &body[8..];
    let abort_reason: Option<String> = {
        let mut map = state.active_streams.lock().unwrap();
        if let Some(st) = map.get_mut(&req_id) {
            if st.received.saturating_add(chunk.len() as u64) > MAX_PHOTO_STREAM_BYTES {
                Some("file exceeds 2 GiB safety cap".into())
            } else if let Err(e) = st.file.write_all(chunk) {
                Some(format!("disk write failed: {e}"))
            } else {
                st.hasher.update(chunk);
                st.received += chunk.len() as u64;
                None
            }
        } else {
            None
        }
    };
    if let Some(reason) = abort_reason {
        if let Some(mut st) = state.active_streams.lock().unwrap().remove(&req_id) {
            let path = st.part_path.clone();
            let tx = st.done_tx.take();
            drop(st);
            let _ = fs::remove_file(&path);
            if let Some(tx) = tx {
                let _ = tx.send(Err(reason.clone()));
            }
        }
        sess.out_tx.push(Message::new(
            Channel::Control,
            op::ERROR,
            req_id,
            reason.into_bytes(),
        ));
    }
}

fn handle_stream_end(state: &Arc<DaemonState>, req_id: u32, body: &[u8]) {
    let Some(mut st) = state.active_streams.lock().unwrap().remove(&req_id) else {
        return;
    };
    let _ = st.file.flush();
    drop(st.file);

    if body.len() != 32 {
        let _ = fs::remove_file(&st.part_path);
        if let Some(tx) = st.done_tx.take() {
            let _ = tx.send(Err("missing sha256 digest".into()));
        }
        return;
    }
    let actual = st.hasher.finalize();
    if actual.as_slice() != body {
        let _ = fs::remove_file(&st.part_path);
        if let Some(tx) = st.done_tx.take() {
            let _ = tx.send(Err("SHA-256 mismatch".into()));
        }
        return;
    }

    // Rename inside the exact same directory where part_path was created (safe even if save_dir changed mid-transfer)
    let save_dir = st
        .part_path
        .parent()
        .map(PathBuf::from)
        .unwrap_or_else(|| dest_dir_for_stream(state, &st.start));
    let _ = fs::create_dir_all(&save_dir);
    let clean = sanitize_filename(&st.start.name);
    let dest = unique_dest_path(&save_dir, &clean);
    if let Err(e) = fs::rename(&st.part_path, &dest) {
        let _ = fs::remove_file(&st.part_path);
        if let Some(tx) = st.done_tx.take() {
            let _ = tx.send(Err(format!("rename failed: {e}")));
        }
        return;
    }

    let dest_str = dest.to_string_lossy().to_string();
    if st.copy_mode == "image" && is_image_file(&st.start.mime, &clean) {
        if let Ok(bytes) = fs::read(&dest) {
            let h = crypto::sha256(&bytes);
            state.enqueue_clip_cmd(ClipCommand::SetImage { bytes, sha256: h });
        }
    } else if st.copy_mode == "files" {
        state.enqueue_clip_cmd(ClipCommand::SetFiles {
            paths: vec![dest_str.clone()],
        });
    }

    // Show clickable Windows 11 notification toast when phone pushes via Share Sheet!
    if st.start.direction == "push" {
        let sz_str = if st.received >= 1024 * 1024 {
            format!("{:.1} MB", st.received as f64 / (1024.0 * 1024.0))
        } else {
            format!("{} KB", (st.received / 1024).max(1))
        };
        let folder_hint = if is_image_file(&st.start.mime, &clean) {
            "사진\\PhoneBridge"
        } else {
            "다운로드\\PhoneBridge"
        };
        state.enqueue_clip_cmd(ClipCommand::NotifyReceived {
            title: "PhoneBridge — 휴대폰 파일 도착".into(),
            body: format!("{clean} ({sz_str})\n{folder_hint}에 저장됨 · 클릭해 열기"),
            saved_path: dest_str.clone(),
        });
    }

    let rec = TransferRecord {
        photo_id: st.start.id,
        name: clean,
        saved_path: dest_str,
        size_bytes: st.received,
        sha256_hex: crypto::hex_encode(&actual),
        direction: st.start.direction.clone(),
        timestamp_ms: unix_ms(),
    };
    state.record_transfer(rec.clone());
    if let Some(tx) = st.done_tx.take() {
        let _ = tx.send(Ok(rec));
    }
}

pub fn guess_mime_from_name(name: &str) -> &'static str {
    let ext = Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "webp" => "image/webp",
        "gif" => "image/gif",
        "heic" | "heif" => "image/heic",
        "bmp" => "image/bmp",
        "pdf" => "application/pdf",
        "mp4" => "video/mp4",
        "mov" => "video/quicktime",
        "mkv" => "video/x-matroska",
        "webm" => "video/webm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "m4a" => "audio/mp4",
        "zip" => "application/zip",
        "7z" => "application/x-7z-compressed",
        "txt" | "md" | "log" => "text/plain",
        "csv" => "text/csv",
        "json" => "application/json",
        "apk" => "application/vnd.android.package-archive",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "hwp" | "hwpx" => "application/haansofthwp",
        _ => "application/octet-stream",
    }
}

/// Streams a local laptop file to the connected phone in 64 KiB AES-256-GCM chunks
/// with bounded 1 MiB backpressure and end-to-end SHA-256 verification ACK.
pub fn push_file_to_phone(
    state: &Arc<DaemonState>,
    path: &Path,
) -> Result<pb_proto::FilePushAck, String> {
    // Wait up to 5s on cold-start (--send-file auto-launched daemon) for phone session to come up
    let mut sess_opt = state.current_session();
    if sess_opt.is_none() {
        for _ in 0..25 {
            if state.shutdown_all.load(Ordering::Relaxed) {
                break;
            }
            std::thread::sleep(Duration::from_millis(200));
            sess_opt = state.current_session();
            if sess_opt.is_some() {
                break;
            }
        }
    }
    let Some(sess) = sess_opt else {
        return Err("휴대폰에 연결되어 있지 않습니다".into());
    };
    let meta = fs::metadata(path).map_err(|e| format!("파일 열기 실패: {e}"))?;
    if !meta.is_file() {
        return Err("폴더가 아닌 일반 파일만 전송할 수 있습니다".into());
    }
    let size = meta.len();
    if size > MAX_PHOTO_STREAM_BYTES {
        return Err("2 GB를 초과하는 파일은 전송할 수 없습니다".into());
    }
    let clean_name = sanitize_filename(
        path.file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("file.bin"),
    );
    let mime = guess_mime_from_name(&clean_name).to_string();
    let modified = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or_else(|| (unix_ms() / 1000) as i64);

    let mut file = File::open(path).map_err(|e| format!("파일 읽기 실패: {e}"))?;
    let req_id = state.alloc_req_id();
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    state
        .rpc_waiters
        .lock()
        .unwrap()
        .insert(req_id, (sess.session_id, tx));

    let start_msg = PhotoStreamStart {
        id: unix_ms() as i64,
        name: clean_name.clone(),
        size,
        modified,
        mime,
        direction: "pc_to_phone".into(),
    };
    let start_body = serde_json::to_vec(&start_msg).unwrap();
    if !sess.out_tx.push(Message::new(
        Channel::PhotoStream,
        op::PHOTO_STREAM_START,
        req_id,
        start_body,
    )) {
        state.rpc_waiters.lock().unwrap().remove(&req_id);
        return Err("전송 시작 중 연결이 끊어졌습니다".into());
    }

    let mut hasher = Sha256::new();
    let mut buf = [0u8; 65536];
    let mut offset: u64 = 0;
    let mut chunks_sent: u64 = 0;
    loop {
        // Check for early rejection (e.g., phone storage full) every 16 chunks (1 MiB)
        if chunks_sent.is_multiple_of(16) {
            if let Ok(early) = rx.try_recv() {
                return match early {
                    Err(e) => Err(format!("휴대폰 수신 거절: {e}")),
                    Ok(_) => Err("예기치 않은 조기 응답".into()),
                };
            }
        }
        let n = match std::io::Read::read(&mut file, &mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                let _ = sess.out_tx.push(Message::new(
                    Channel::PhotoStream,
                    op::PHOTO_STREAM_CANCEL,
                    req_id,
                    format!("read failed: {e}").into_bytes(),
                ));
                state.rpc_waiters.lock().unwrap().remove(&req_id);
                return Err(format!("파일 읽기 오류: {e}"));
            }
        };
        hasher.update(&buf[..n]);
        let mut body = Vec::with_capacity(8 + n);
        body.extend_from_slice(&offset.to_be_bytes());
        body.extend_from_slice(&buf[..n]);
        if !sess.out_tx.push(Message::new(
            Channel::PhotoStream,
            op::PHOTO_STREAM_CHUNK,
            req_id,
            body,
        )) {
            state.rpc_waiters.lock().unwrap().remove(&req_id);
            return Err("전송 중 연결이 끊어졌습니다".into());
        }
        offset += n as u64;
        chunks_sent += 1;
    }

    let digest = hasher.finalize();
    let expected_hex = crypto::hex_encode(&digest);
    if !sess.out_tx.push(Message::new(
        Channel::PhotoStream,
        op::PHOTO_STREAM_END,
        req_id,
        digest.to_vec(),
    )) {
        state.rpc_waiters.lock().unwrap().remove(&req_id);
        return Err("전송 마무리 중 연결이 끊어졌습니다".into());
    }

    let timeout_secs = 60 + (size / (1024 * 1024)).min(240);
    let raw = match rx.recv_timeout(Duration::from_secs(timeout_secs)) {
        Ok(Ok(b)) => b,
        Ok(Err(e)) => return Err(format!("휴대폰 수신 실패: {e}")),
        Err(_) => {
            state.rpc_waiters.lock().unwrap().remove(&req_id);
            return Err("휴대폰 수신 확인 시간 초과".into());
        }
    };
    let ack: pb_proto::FilePushAck =
        serde_json::from_slice(&raw).map_err(|e| format!("수신 응답 파싱 실패: {e}"))?;
    if !ack.ok || !ack.sha256.eq_ignore_ascii_case(&expected_hex) {
        return Err("SHA-256 무결성 검증 불일치".into());
    }

    state.record_transfer(TransferRecord {
        photo_id: start_msg.id,
        name: ack.name.clone(),
        saved_path: format!("휴대폰/{}/{}", ack.folder, ack.name),
        size_bytes: ack.size,
        sha256_hex: ack.sha256.clone(),
        direction: "pc_to_phone".into(),
        timestamp_ms: unix_ms(),
    });
    Ok(ack)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_images_and_general_files_correctly() {
        assert!(is_image_file("image/jpeg", "IMG_001.jpg"));
        assert!(is_image_file("application/octet-stream", "photo.HEIC"));
        assert!(is_image_file("application/octet-stream", "shot.png"));
        assert!(!is_image_file("application/pdf", "report.pdf"));
        assert!(!is_image_file("video/mp4", "clip.mp4"));
        assert!(!is_image_file("application/zip", "archive.zip"));
        assert!(!is_image_file("application/octet-stream", "document.hwpx"));
    }

    #[test]
    fn guesses_common_mime_types() {
        assert_eq!(guess_mime_from_name("doc.PDF"), "application/pdf");
        assert_eq!(guess_mime_from_name("pic.JPG"), "image/jpeg");
        assert_eq!(guess_mime_from_name("clip.mp4"), "video/mp4");
        assert_eq!(guess_mime_from_name("memo.hwpx"), "application/haansofthwp");
        assert_eq!(
            guess_mime_from_name("unknown.xyz"),
            "application/octet-stream"
        );
    }

    #[test]
    fn transport_priority_prevents_bt_downgrade() {
        assert!(transport_priority(TRANSPORT_USB) > transport_priority(TRANSPORT_WIFI));
        assert!(transport_priority(TRANSPORT_WIFI) > transport_priority(TRANSPORT_BLUETOOTH));
        assert!(transport_priority(TRANSPORT_TAILSCALE) > transport_priority(TRANSPORT_BLUETOOTH));
    }

    #[test]
    fn sanitize_filename_caps_long_korean_and_reserved() {
        let long_kor = format!("{}.pdf", "한".repeat(200));
        let clean = sanitize_filename(&long_kor);
        assert!(clean.ends_with(".pdf"));
        assert!(clean.chars().count() <= 125);
        assert!(sanitize_filename("CON.txt").starts_with("photo_"));
    }
}
