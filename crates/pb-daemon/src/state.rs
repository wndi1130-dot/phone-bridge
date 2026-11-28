use crate::config::{monotonic_ms, ActivePairing, Config};
use crate::shm_writer::ShmWriter;
use pb_proto::shm::{
    SharedStatus, SHM_MAGIC, SHM_VERSION, STATE_CONNECTED, STATE_DISCONNECTED, STATE_OFF,
    STATE_SHAKY, TRANSPORT_NONE,
};
use pb_proto::{HelloInfo, Message};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::time::Instant;

pub const MAX_CLIP_HISTORY: usize = 30;
pub const MAX_CLIP_IMAGE_CACHE_BYTES: usize = 24 * 1024 * 1024;
pub const MAX_THUMB_CACHE: usize = 120;
const MAX_REMOTE_CLIP_RING: usize = 8;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClipHistoryItem {
    pub id: u64,
    pub direction: String, // "pc_to_phone" | "phone_to_pc"
    pub kind: String,      // "text" | "image"
    pub preview: String,
    pub full_text: Option<String>,
    pub size_bytes: usize,
    pub sha256_hex: String,
    pub timestamp_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct TransferRecord {
    pub photo_id: i64,
    pub name: String,
    pub saved_path: String,
    pub size_bytes: u64,
    pub sha256_hex: String,
    pub direction: String,
    pub timestamp_ms: u64,
}

pub struct PriorityQueue {
    queues: Mutex<([VecDeque<Message>; 4], bool)>, // bool = closed
    cv: Condvar,
}

impl PriorityQueue {
    pub fn new() -> Self {
        Self {
            queues: Mutex::new((
                [
                    VecDeque::new(),
                    VecDeque::new(),
                    VecDeque::new(),
                    VecDeque::new(),
                ],
                false,
            )),
            cv: Condvar::new(),
        }
    }

    pub fn push(&self, msg: Message) -> bool {
        const MAX_STREAM_QUEUED: usize = 16; // 1 MiB peak RAM cap even for 2 GiB video transfers
        let prio = (msg.channel as usize).min(3);
        let mut g = self.queues.lock().unwrap();
        while !g.1 && prio == 3 && g.0[3].len() >= MAX_STREAM_QUEUED {
            g = self.cv.wait(g).unwrap();
        }
        if g.1 {
            return false;
        }
        g.0[prio].push_back(msg);
        self.cv.notify_all();
        true
    }

    pub fn pop_blocking(&self) -> Option<Message> {
        let mut g = self.queues.lock().unwrap();
        loop {
            for (idx, q) in g.0.iter_mut().enumerate() {
                if let Some(m) = q.pop_front() {
                    if idx == 3 {
                        self.cv.notify_all();
                    }
                    return Some(m);
                }
            }
            if g.1 {
                return None;
            }
            g = self.cv.wait(g).unwrap();
        }
    }

    pub fn close(&self) {
        let mut g = self.queues.lock().unwrap();
        g.1 = true;
        self.cv.notify_all();
    }
}

pub struct ActiveSession {
    pub session_id: u64,
    pub device_id: String,
    pub device_name: String,
    pub transport: u32,
    pub out_tx: Arc<PriorityQueue>,
    pub shutdown: Arc<AtomicBool>,
    pub shutdown_io: Arc<dyn Fn() + Send + Sync>,
    pub connected_at_ms: u64,
    pub last_rx_mono_ms: AtomicU64,
    pub rtt_ms: AtomicU32,
    pub battery_pct: AtomicU32,
    pub clip_read_mode: Mutex<String>,
    pub model: Mutex<String>,
}

pub struct PendingStream {
    pub session_id: u64,
    pub start: pb_proto::PhotoStreamStart,
    pub part_path: std::path::PathBuf,
    pub file: std::fs::File,
    pub hasher: sha2::Sha256,
    pub received: u64,
    pub copy_mode: String,
    pub done_tx: Option<mpsc::SyncSender<Result<TransferRecord, String>>>,
}

pub struct ThumbCache {
    map: HashMap<i64, Vec<u8>>,
    order: VecDeque<i64>,
}

impl ThumbCache {
    pub fn new() -> Self {
        Self {
            map: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    pub fn get(&self, id: i64) -> Option<Vec<u8>> {
        self.map.get(&id).cloned()
    }

    pub fn put(&mut self, id: i64, bytes: Vec<u8>) {
        if let std::collections::hash_map::Entry::Occupied(mut e) = self.map.entry(id) {
            e.insert(bytes);
            return;
        }
        while self.order.len() >= MAX_THUMB_CACHE {
            if let Some(old) = self.order.pop_front() {
                self.map.remove(&old);
            }
        }
        self.order.push_back(id);
        self.map.insert(id, bytes);
    }

    pub fn clear(&mut self) {
        self.map.clear();
        self.order.clear();
    }
}

pub enum ClipCommand {
    SetText {
        text: String,
        sha256: [u8; 32],
    },
    SetImage {
        bytes: Vec<u8>,
        sha256: [u8; 32],
    },
    SetFiles {
        paths: Vec<String>,
    },
    NotifyReceived {
        title: String,
        body: String,
        saved_path: String,
    },
}

type RpcWaiterMap = HashMap<u32, (u64, mpsc::SyncSender<Result<Vec<u8>, String>>)>;
type PullCopyModeMap = HashMap<
    u32,
    (
        u64,
        String,
        mpsc::SyncSender<Result<TransferRecord, String>>,
    ),
>;

pub struct DaemonState {
    pub config: Mutex<Config>,
    pub api_token: String,
    pub shm: Option<ShmWriter>,
    pub shutdown_all: AtomicBool,
    pub session: Mutex<Option<Arc<ActiveSession>>>,
    pub next_session_id: AtomicU64,
    pub next_req_id: AtomicU32,
    pub next_clip_id: AtomicU64,
    pub clip_tx_count: AtomicU32,
    pub clip_rx_count: AtomicU32,
    pub photo_rx_count: AtomicU32,
    pub photo_version: AtomicU64,
    pub clip_history: Mutex<VecDeque<ClipHistoryItem>>,
    pub clip_image_cache: Mutex<HashMap<u64, Vec<u8>>>,
    pub recent_transfers: Mutex<VecDeque<TransferRecord>>,
    pub rpc_waiters: Mutex<RpcWaiterMap>,
    pub active_streams: Mutex<HashMap<u32, PendingStream>>,
    pub pull_copy_modes: Mutex<PullCopyModeMap>,
    pub thumb_cache: Mutex<ThumbCache>,
    pub usb_devices: Mutex<Vec<String>>,
    pub pairing: Mutex<Option<ActivePairing>>,
    pub clip_cmd_tx: Mutex<Option<mpsc::Sender<ClipCommand>>>,
    pub clip_hwnd: AtomicU64,
    pub last_remote_clips: Mutex<VecDeque<([u8; 32], Instant)>>,
    pub last_sent_clip: Mutex<Option<([u8; 32], Instant)>>,
}

impl DaemonState {
    pub fn new(config: Config, api_token: String) -> Arc<Self> {
        let shm = ShmWriter::create();
        let st = Arc::new(Self {
            config: Mutex::new(config),
            api_token,
            shm,
            shutdown_all: AtomicBool::new(false),
            session: Mutex::new(None),
            next_session_id: AtomicU64::new(1),
            next_req_id: AtomicU32::new(2), // Even IDs for PC (2, 4, 6...); odd IDs for Android (1, 3, 5...)
            next_clip_id: AtomicU64::new(1),
            clip_tx_count: AtomicU32::new(0),
            clip_rx_count: AtomicU32::new(0),
            photo_rx_count: AtomicU32::new(0),
            photo_version: AtomicU64::new(1),
            clip_history: Mutex::new(VecDeque::new()),
            clip_image_cache: Mutex::new(HashMap::new()),
            recent_transfers: Mutex::new(VecDeque::new()),
            rpc_waiters: Mutex::new(HashMap::new()),
            active_streams: Mutex::new(HashMap::new()),
            pull_copy_modes: Mutex::new(HashMap::new()),
            thumb_cache: Mutex::new(ThumbCache::new()),
            usb_devices: Mutex::new(Vec::new()),
            pairing: Mutex::new(None),
            clip_cmd_tx: Mutex::new(None),
            clip_hwnd: AtomicU64::new(0),
            last_remote_clips: Mutex::new(VecDeque::with_capacity(MAX_REMOTE_CLIP_RING)),
            last_sent_clip: Mutex::new(None),
        });
        st.publish_shm();
        st
    }

    /// Allocates even `req_id` values (`2, 4, 6, ...`) so PC-initiated requests never collide
    /// with Android-initiated odd `req_id` values (`1, 3, 5, ...`).
    pub fn alloc_req_id(&self) -> u32 {
        loop {
            let v = self.next_req_id.fetch_add(2, Ordering::Relaxed) & !1;
            if v != 0 {
                return v;
            }
        }
    }

    pub fn record_remote_clip_hash(&self, hash: [u8; 32]) {
        let mut ring = self.last_remote_clips.lock().unwrap();
        let now = Instant::now();
        ring.retain(|(_, at)| at.elapsed().as_millis() < 5000);
        ring.push_front((hash, now));
        while ring.len() > MAX_REMOTE_CLIP_RING {
            ring.pop_back();
        }
    }

    pub fn is_recent_remote_clip(&self, hash: &[u8; 32], window_ms: u128) -> bool {
        let ring = self.last_remote_clips.lock().unwrap();
        ring.iter()
            .any(|(h, at)| h == hash && at.elapsed().as_millis() < window_ms)
    }

    pub fn current_session(&self) -> Option<Arc<ActiveSession>> {
        self.session.lock().unwrap().clone()
    }

    pub fn send_to_phone(&self, msg: Message) -> bool {
        if let Some(s) = self.current_session() {
            s.out_tx.push(msg)
        } else {
            false
        }
    }

    pub fn record_clip_history(&self, item: ClipHistoryItem, image_bytes: Option<Vec<u8>>) {
        let mut h = self.clip_history.lock().unwrap();
        let mut imgs = self.clip_image_cache.lock().unwrap();
        if let Some(b) = image_bytes {
            imgs.insert(item.id, b);
        }
        h.push_front(item);
        while h.len() > MAX_CLIP_HISTORY {
            if let Some(removed) = h.pop_back() {
                imgs.remove(&removed.id);
            }
        }
        // Cap cached clipboard images at 24 MiB total RAM by evicting oldest image entries first
        let mut total_bytes: usize = imgs.values().map(|v| v.len()).sum();
        if total_bytes > MAX_CLIP_IMAGE_CACHE_BYTES {
            for old in h.iter().rev() {
                if total_bytes <= MAX_CLIP_IMAGE_CACHE_BYTES {
                    break;
                }
                if let Some(removed) = imgs.remove(&old.id) {
                    total_bytes = total_bytes.saturating_sub(removed.len());
                }
            }
        }
    }

    pub fn record_transfer(&self, rec: TransferRecord) {
        self.photo_rx_count.fetch_add(1, Ordering::Relaxed);
        let mut q = self.recent_transfers.lock().unwrap();
        q.push_front(rec);
        while q.len() > 30 {
            q.pop_back();
        }
        self.publish_shm();
    }

    pub fn update_hello_info(&self, info: &HelloInfo) {
        if let Some(s) = self.current_session() {
            let bat = if info.battery >= 0 && info.battery <= 100 {
                info.battery as u32
            } else {
                0xFF
            };
            s.battery_pct.store(bat, Ordering::Relaxed);
            *s.clip_read_mode.lock().unwrap() = info.clip_read_mode.clone();
            *s.model.lock().unwrap() = info.model.clone();
        }
        self.publish_shm();
    }

    pub fn publish_shm(&self) {
        let Some(shm) = &self.shm else { return };
        if self.shutdown_all.load(Ordering::Relaxed) {
            shm.write(&SharedStatus {
                magic: SHM_MAGIC,
                version: SHM_VERSION,
                pid: 0,
                state: STATE_OFF,
                ..Default::default()
            });
            return;
        }
        let now = monotonic_ms();
        let has_paired = !self.config.lock().unwrap().devices.is_empty();
        let (state, transport, rtt_ms, battery_pct) = match self.current_session() {
            Some(s) => {
                let last_rx = s.last_rx_mono_ms.load(Ordering::Relaxed);
                let rtt = s.rtt_ms.load(Ordering::Relaxed);
                let age = now.saturating_sub(last_rx);
                let st = if age > 12_000 || rtt > 350 {
                    STATE_SHAKY
                } else {
                    STATE_CONNECTED
                };
                (st, s.transport, rtt, s.battery_pct.load(Ordering::Relaxed))
            }
            None => {
                let st = if has_paired {
                    STATE_DISCONNECTED
                } else {
                    STATE_OFF
                };
                (st, TRANSPORT_NONE, 0, 0xFF)
            }
        };
        shm.write(&SharedStatus {
            magic: SHM_MAGIC,
            version: SHM_VERSION,
            pid: std::process::id(),
            state,
            transport,
            rtt_ms,
            heartbeat_ms: now,
            clip_tx_count: self.clip_tx_count.load(Ordering::Relaxed),
            clip_rx_count: self.clip_rx_count.load(Ordering::Relaxed),
            photo_rx_count: self.photo_rx_count.load(Ordering::Relaxed),
            battery_pct,
            seq: 0,
            _reserved: [0; 3],
        });
    }

    pub fn enqueue_clip_cmd(&self, cmd: ClipCommand) {
        if let Some(tx) = self.clip_cmd_tx.lock().unwrap().as_ref() {
            let _ = tx.send(cmd);
            let hwnd = self.clip_hwnd.load(Ordering::Relaxed) as *mut std::ffi::c_void;
            if !hwnd.is_null() {
                unsafe {
                    windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
                        hwnd,
                        crate::clipboard::WM_APP_CLIP_CMD,
                        0,
                        0,
                    );
                }
            }
        }
    }

    pub fn cleanup_session_streams(&self, session_id: u64, reason: &str) {
        {
            let mut s = self.active_streams.lock().unwrap();
            let keys: Vec<u32> = s
                .iter()
                .filter(|(_, st)| st.session_id == session_id)
                .map(|(&k, _)| k)
                .collect();
            for k in keys {
                if let Some(mut st) = s.remove(&k) {
                    let path = st.part_path.clone();
                    let tx = st.done_tx.take();
                    drop(st); // Close file handle BEFORE deleting (critical on FAT32/exFAT/SMB)
                    let _ = std::fs::remove_file(&path);
                    if let Some(tx) = tx {
                        let _ = tx.send(Err(reason.to_string()));
                    }
                }
            }
        }
        {
            let mut w = self.rpc_waiters.lock().unwrap();
            let keys: Vec<u32> = w
                .iter()
                .filter(|(_, (sid, _))| *sid == session_id)
                .map(|(&k, _)| k)
                .collect();
            for k in keys {
                if let Some((_, tx)) = w.remove(&k) {
                    let _ = tx.send(Err(reason.to_string()));
                }
            }
        }
        {
            let mut p = self.pull_copy_modes.lock().unwrap();
            let keys: Vec<u32> = p
                .iter()
                .filter(|(_, (sid, _, _))| *sid == session_id)
                .map(|(&k, _)| k)
                .collect();
            for k in keys {
                if let Some((_, _, tx)) = p.remove(&k) {
                    let _ = tx.send(Err(reason.to_string()));
                }
            }
        }
    }

    pub fn fail_all_waiters(&self, reason: &str) {
        let mut w = self.rpc_waiters.lock().unwrap();
        for (_, (_, tx)) in w.drain() {
            let _ = tx.send(Err(reason.to_string()));
        }
        let mut p = self.pull_copy_modes.lock().unwrap();
        for (_, (_, _, tx)) in p.drain() {
            let _ = tx.send(Err(reason.to_string()));
        }
        let mut s = self.active_streams.lock().unwrap();
        for (_, mut st) in s.drain() {
            let path = st.part_path.clone();
            let tx = st.done_tx.take();
            drop(st);
            let _ = std::fs::remove_file(&path);
            if let Some(tx) = tx {
                let _ = tx.send(Err(reason.to_string()));
            }
        }
    }
}
