#![windows_subsystem = "windows"]

mod ipc;
mod render;

use ipc::{ClipItem, PairingInfo, StatusResp};
use pb_proto::{AlbumInfo, PhotoItem};
use render::{Canvas, DecodedThumb, Rect};
use std::collections::{HashMap, HashSet};
use std::mem::zeroed;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::mpsc;
use std::time::Instant;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::UI::Controls::Dialogs::{
    GetOpenFileNameW, OFN_ALLOWMULTISELECT, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
    OPENFILENAMEW,
};
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const WM_APP_EVENT: u32 = WM_APP + 1;
const TIMER_POLL: usize = 1;

// Modern Windows 11 dark palette
const BG: u32 = 0x111419;
const SURFACE: u32 = 0x181C24;
const CARD: u32 = 0x1F242F;
const CARD_HOVER: u32 = 0x262D3B;
const BORDER: u32 = 0x2B3343;
const ACCENT: u32 = 0x3B82F6;
const ACCENT_HOVER: u32 = 0x5596FF;
const UP: u32 = 0x4CD68A;
const WARN: u32 = 0xFFC83D;
const DOWN: u32 = 0xFF5C5C;
const TEXT: u32 = 0xF3F5F9;
const TEXT_SUB: u32 = 0x98A3B8;
const TEXT_MUTED: u32 = 0x626E84;

#[allow(clippy::large_enum_variant)]
enum BgEvent {
    Status(Result<StatusResp, String>),
    History(Vec<ClipItem>),
    Photos(u64, Result<(Vec<AlbumInfo>, Vec<PhotoItem>, u32), String>),
    Thumb(i64, Option<DecodedThumb>),
    SaveDone(Result<ipc::SaveResp, String>),
    SendFilesDone(Result<ipc::SendFilesResp, String>),
    PairingStarted(Result<PairingInfo, String>),
    UsbSetupDone(Result<String, String>),
}

#[derive(Clone, Debug)]
enum Action {
    Refresh,
    SendFilesPicker,
    OpenFolder(Option<String>),
    TogglePairModal,
    ClosePairModal,
    SelectAlbum(String),
    TogglePhoto(i64),
    SelectAll,
    ClearSelection,
    SaveSelected(&'static str),
    ToggleClipSync,
    CopyClipItem(u64),
    StartUsbSetup(Option<String>),
    CopyApkUrl(String),
}

struct HitZone {
    rect: Rect,
    action: Action,
}

struct UiApp {
    hwnd: HWND,
    token: String,
    dpi: u32,
    w: i32,
    h: i32,
    canvas: Option<Canvas>,
    ev_tx: mpsc::Sender<BgEvent>,
    ev_rx: mpsc::Receiver<BgEvent>,

    status: StatusResp,
    daemon_ok: bool,
    poll_inflight: bool,
    last_photo_version: u64,
    was_connected: bool,

    albums: Vec<AlbumInfo>,
    active_bucket: String,
    photos: Vec<PhotoItem>,
    photos_gen: u64,
    total_photos: u32,
    thumbs: HashMap<i64, DecodedThumb>,
    thumb_inflight: HashSet<i64>,
    thumb_failed: HashSet<i64>,
    selected: HashSet<i64>,
    scroll_y: i32,
    max_scroll: i32,

    clip_items: Vec<ClipItem>,
    show_pair_modal: bool,
    pairing_info: Option<PairingInfo>,
    busy_text: Option<String>,
    toast: Option<(String, bool, Option<String>, Instant)>, // msg, is_err, open_path, at

    mouse_x: i32,
    mouse_y: i32,
    hits: Vec<HitZone>,
    last_click: Option<(i64, Instant)>,
}

static APP_PTR: AtomicPtr<UiApp> = AtomicPtr::new(null_mut());

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn post_wakeup(hwnd: HWND) {
    if !hwnd.is_null() {
        unsafe { PostMessageW(hwnd, WM_APP_EVENT, 0, 0) };
    }
}

impl UiApp {
    fn new(hwnd: HWND) -> Self {
        let (ev_tx, ev_rx) = mpsc::channel();
        let token = ipc::load_token();
        Self {
            hwnd,
            token,
            dpi: 96,
            w: 1060,
            h: 700,
            canvas: None,
            ev_tx,
            ev_rx,
            status: StatusResp::default(),
            daemon_ok: false,
            poll_inflight: false,
            last_photo_version: 0,
            was_connected: false,
            albums: Vec::new(),
            active_bucket: String::new(),
            photos: Vec::new(),
            photos_gen: 0,
            total_photos: 0,
            thumbs: HashMap::new(),
            thumb_inflight: HashSet::new(),
            thumb_failed: HashSet::new(),
            selected: HashSet::new(),
            scroll_y: 0,
            max_scroll: 0,
            clip_items: Vec::new(),
            show_pair_modal: false,
            pairing_info: None,
            busy_text: None,
            toast: None,
            mouse_x: -1,
            mouse_y: -1,
            hits: Vec::new(),
            last_click: None,
        }
    }

    fn invalidate(&self) {
        unsafe { InvalidateRect(self.hwnd, null(), 0) };
    }

    fn set_toast(&mut self, msg: String, is_err: bool, open_path: Option<String>) {
        self.toast = Some((msg, is_err, open_path, Instant::now()));
        self.invalidate();
    }

    fn poll_daemon(&mut self) {
        if self.poll_inflight {
            return;
        }
        self.poll_inflight = true;
        let tx = self.ev_tx.clone();
        let tok = self.token.clone();
        let hwnd = self.hwnd as usize;
        std::thread::spawn(move || {
            let st = ipc::get_status(&tok);
            let hist = ipc::get_clip_history(&tok).unwrap_or_default();
            let _ = tx.send(BgEvent::Status(st));
            let _ = tx.send(BgEvent::History(hist));
            post_wakeup(hwnd as HWND);
        });
    }

    fn fetch_photos(&mut self) {
        self.photos_gen = self.photos_gen.wrapping_add(1);
        let gen = self.photos_gen;
        let tx = self.ev_tx.clone();
        let tok = self.token.clone();
        let bucket = self.active_bucket.clone();
        let hwnd = self.hwnd as usize;
        std::thread::spawn(move || {
            let res = ipc::get_photos(&tok, &bucket, 80).map(|r| (r.albums, r.items, r.total));
            let _ = tx.send(BgEvent::Photos(gen, res));
            post_wakeup(hwnd as HWND);
        });
    }

    fn request_visible_thumbs(&mut self) {
        if !self.status.connected {
            return;
        }
        // Queue up to 6 concurrent thumbnail fetches (skipping already failed IDs to avoid retry storms)
        let mut launched = 0;
        for item in &self.photos {
            if self.thumbs.contains_key(&item.id)
                || self.thumb_inflight.contains(&item.id)
                || self.thumb_failed.contains(&item.id)
            {
                continue;
            }
            if self.thumb_inflight.len() >= 6 || launched >= 6 {
                break;
            }
            self.thumb_inflight.insert(item.id);
            launched += 1;
            let id = item.id;
            let tx = self.ev_tx.clone();
            let tok = self.token.clone();
            let hwnd = self.hwnd as usize;
            std::thread::spawn(move || {
                let decoded = ipc::get_thumb(&tok, id)
                    .ok()
                    .and_then(|b| DecodedThumb::from_jpeg(&b, 200));
                let _ = tx.send(BgEvent::Thumb(id, decoded));
                post_wakeup(hwnd as HWND);
            });
        }
    }

    fn drain_events(&mut self) {
        let mut dirty = false;
        while let Ok(ev) = self.ev_rx.try_recv() {
            dirty = true;
            match ev {
                BgEvent::Status(Ok(st)) => {
                    self.poll_inflight = false;
                    self.daemon_ok = true;
                    let newly_conn = st.connected && !self.was_connected;
                    let ver_changed = st.connected && st.photo_version != self.last_photo_version;
                    self.was_connected = st.connected;
                    self.last_photo_version = st.photo_version;
                    if let Some(p) = st.pairing.clone() {
                        self.pairing_info = Some(p);
                    }
                    self.status = st;
                    if newly_conn || ver_changed {
                        self.thumbs.clear();
                        self.thumb_inflight.clear();
                        self.thumb_failed.clear();
                        self.fetch_photos();
                        if newly_conn && self.show_pair_modal {
                            self.show_pair_modal = false;
                            self.set_toast("휴대폰이 연결되었습니다!".into(), false, None);
                        }
                    }
                }
                BgEvent::Status(Err(_)) => {
                    self.poll_inflight = false;
                    self.daemon_ok = false;
                    self.token = ipc::load_token();
                }
                BgEvent::History(items) => {
                    self.clip_items = items;
                }
                BgEvent::Photos(gen, Ok((albums, items, total))) => {
                    if gen != self.photos_gen {
                        continue;
                    }
                    self.albums = albums;
                    self.photos = items;
                    self.total_photos = total;
                    self.request_visible_thumbs();
                }
                BgEvent::Photos(gen, Err(e)) => {
                    if gen == self.photos_gen && self.status.connected {
                        self.set_toast(format!("사진 불러오기 오류: {e}"), true, None);
                    }
                }
                BgEvent::Thumb(id, dec) => {
                    self.thumb_inflight.remove(&id);
                    if let Some(t) = dec {
                        self.thumbs.insert(id, t);
                    } else {
                        self.thumb_failed.insert(id);
                    }
                    self.request_visible_thumbs();
                }
                BgEvent::SaveDone(res) => {
                    self.busy_text = None;
                    match res {
                        Ok(r) if !r.saved.is_empty() => {
                            let first_path = r.saved.first().map(|x| x.saved_path.clone());
                            let total_kb: u64 =
                                r.saved.iter().map(|x| x.size_bytes).sum::<u64>() / 1024;
                            let msg = format!(
                                "✓ {}장 전달 완료 ({} KB, SHA-256 검증)",
                                r.saved.len(),
                                total_kb.max(1)
                            );
                            self.set_toast(msg, false, first_path);
                        }
                        Ok(r) => {
                            let err = r.errors.join(", ");
                            self.set_toast(format!("전송 실패: {err}"), true, None);
                        }
                        Err(e) => self.set_toast(format!("전송 오류: {e}"), true, None),
                    }
                }
                BgEvent::SendFilesDone(res) => {
                    self.busy_text = None;
                    match res {
                        Ok(r) if !r.sent.is_empty() => {
                            let total_kb: u64 = r.sent.iter().map(|x| x.size).sum::<u64>() / 1024;
                            let msg = if r.sent.len() == 1 {
                                format!(
                                    "✓ 휴대폰으로 전송 완료: {} ({} KB · {})",
                                    r.sent[0].name,
                                    total_kb.max(1),
                                    r.sent[0].folder
                                )
                            } else {
                                format!(
                                    "✓ 휴대폰으로 {}개 파일 전송 완료 ({} KB, SHA-256 검증)",
                                    r.sent.len(),
                                    total_kb.max(1)
                                )
                            };
                            self.set_toast(msg, false, None);
                        }
                        Ok(r) => {
                            let err = r.errors.join(", ");
                            self.set_toast(format!("휴대폰 전송 실패: {err}"), true, None);
                        }
                        Err(e) => self.set_toast(format!("휴대폰 전송 오류: {e}"), true, None),
                    }
                }
                BgEvent::PairingStarted(res) => {
                    self.busy_text = None;
                    match res {
                        Ok(p) => self.pairing_info = Some(p),
                        Err(e) => self.set_toast(format!("페어링 시작 실패: {e}"), true, None),
                    }
                }
                BgEvent::UsbSetupDone(res) => {
                    self.busy_text = None;
                    match res {
                        Ok(msg) => {
                            self.set_toast(format!("✓ {msg}"), false, None);
                            self.poll_daemon();
                        }
                        Err(e) => self.set_toast(format!("USB 설정 실패: {e}"), true, None),
                    }
                }
            }
        }
        if let Some((_, _, _, at)) = &self.toast {
            if at.elapsed().as_secs() > 8 {
                self.toast = None;
                dirty = true;
            }
        }
        if dirty {
            self.invalidate();
        }
    }

    fn execute(&mut self, act: Action) {
        match act {
            Action::Refresh => {
                self.thumbs.clear();
                self.thumb_inflight.clear();
                self.thumb_failed.clear();
                self.poll_daemon();
                if self.status.connected {
                    self.fetch_photos();
                }
            }
            Action::SendFilesPicker => {
                // Handled in WM_LBUTTONUP outside &mut UiApp borrow to prevent modal re-entrancy UB
            }
            Action::OpenFolder(sel) => {
                let tok = self.token.clone();
                std::thread::spawn(move || ipc::open_folder(&tok, sel.as_deref()));
            }
            Action::TogglePairModal => {
                self.show_pair_modal = !self.show_pair_modal;
                if self.show_pair_modal {
                    self.busy_text = Some("페어링 코드 생성 중...".into());
                    let tx = self.ev_tx.clone();
                    let tok = self.token.clone();
                    let hwnd = self.hwnd as usize;
                    std::thread::spawn(move || {
                        let _ = tx.send(BgEvent::PairingStarted(ipc::start_pairing(&tok)));
                        post_wakeup(hwnd as HWND);
                    });
                } else {
                    let tok = self.token.clone();
                    std::thread::spawn(move || ipc::stop_pairing(&tok));
                }
                self.invalidate();
            }
            Action::ClosePairModal => {
                self.show_pair_modal = false;
                let tok = self.token.clone();
                std::thread::spawn(move || ipc::stop_pairing(&tok));
                self.invalidate();
            }
            Action::SelectAlbum(b) => {
                self.active_bucket = b;
                self.scroll_y = 0;
                self.selected.clear();
                self.fetch_photos();
                self.invalidate();
            }
            Action::TogglePhoto(id) => {
                // Double-click => instant save + clipboard image copy!
                if let Some((prev, at)) = self.last_click {
                    if prev == id && at.elapsed().as_millis() < 420 {
                        self.last_click = None;
                        self.start_save(vec![id], "image");
                        return;
                    }
                }
                self.last_click = Some((id, Instant::now()));
                if !self.selected.remove(&id) {
                    self.selected.insert(id);
                }
                self.invalidate();
            }
            Action::SelectAll => {
                for p in &self.photos {
                    self.selected.insert(p.id);
                }
                self.invalidate();
            }
            Action::ClearSelection => {
                self.selected.clear();
                self.invalidate();
            }
            Action::SaveSelected(mode) => {
                if self.selected.is_empty() {
                    self.set_toast("먼저 전송할 사진을 선택하세요".into(), true, None);
                    return;
                }
                let ids: Vec<i64> = self
                    .photos
                    .iter()
                    .filter(|p| self.selected.contains(&p.id))
                    .map(|p| p.id)
                    .collect();
                self.start_save(ids, mode);
            }
            Action::ToggleClipSync => {
                let next = !self.status.clipboard_sync_enabled;
                self.status.clipboard_sync_enabled = next;
                let tok = self.token.clone();
                std::thread::spawn(move || ipc::toggle_clip_sync(&tok, next));
                self.invalidate();
            }
            Action::CopyClipItem(id) => {
                let tok = self.token.clone();
                std::thread::spawn(move || ipc::copy_history_local(&tok, id));
                self.set_toast("✓ PC 클립보드에 복사했습니다".into(), false, None);
            }
            Action::StartUsbSetup(serial) => {
                self.busy_text = Some("USB로 APK 설치 · 권한 부여 · 자동 페어링 중...".into());
                let tx = self.ev_tx.clone();
                let tok = self.token.clone();
                let hwnd = self.hwnd as usize;
                std::thread::spawn(move || {
                    let _ = tx.send(BgEvent::UsbSetupDone(ipc::usb_setup(
                        &tok,
                        serial.as_deref(),
                    )));
                    post_wakeup(hwnd as HWND);
                });
                self.invalidate();
            }
            Action::CopyApkUrl(url) => {
                if copy_text_to_windows_clipboard(self.hwnd, &url) {
                    self.set_toast(format!("✓ APK 주소가 복사되었습니다: {url}"), false, None);
                } else {
                    self.set_toast(format!("주소: {url}"), false, None);
                }
            }
        }
    }

    fn start_save(&mut self, ids: Vec<i64>, mode: &'static str) {
        self.busy_text = Some(format!("사진 {}장 전송 및 SHA-256 검증 중...", ids.len()));
        let tx = self.ev_tx.clone();
        let tok = self.token.clone();
        let hwnd = self.hwnd as usize;
        std::thread::spawn(move || {
            let _ = tx.send(BgEvent::SaveDone(ipc::save_photos(&tok, &ids, mode)));
            post_wakeup(hwnd as HWND);
        });
        self.invalidate();
    }

    fn start_send_files(&mut self, paths: Vec<String>) {
        let valid: Vec<String> = paths
            .into_iter()
            .filter(|p| std::path::Path::new(p).is_file())
            .collect();
        if valid.is_empty() {
            self.set_toast(
                "폴더가 아닌 일반 파일을 선택하거나 드래그하세요".into(),
                true,
                None,
            );
            return;
        }
        if !self.status.connected {
            self.set_toast("휴대폰에 연결되어 있지 않습니다".into(), true, None);
            return;
        }
        self.busy_text = Some(format!(
            "휴대폰으로 파일 {}개 전송 및 SHA-256 검증 중...",
            valid.len()
        ));
        let tx = self.ev_tx.clone();
        let tok = self.token.clone();
        let hwnd = self.hwnd as usize;
        std::thread::spawn(move || {
            let _ = tx.send(BgEvent::SendFilesDone(ipc::send_files(&tok, &valid)));
            post_wakeup(hwnd as HWND);
        });
        self.invalidate();
    }

    fn render(&mut self, hdc: HDC) {
        if self.canvas.as_ref().is_none_or(|c| {
            c.w != self.w || c.h != self.h || (c.scale * 96.0).round() as u32 != self.dpi
        }) {
            self.canvas = Some(Canvas::new(self.w, self.h, self.dpi));
        }
        let mut c = self.canvas.take().unwrap();
        self.hits.clear();

        let scale = c.scale;
        let s = |v: f32| (v * scale).round() as i32;
        c.clear(BG);

        // === TOP HEADER BAR ===
        let hdr_h = s(56.0);
        c.fill_rect(Rect::new(0, 0, self.w, hdr_h), SURFACE);
        c.fill_rect(Rect::new(0, hdr_h - 1, self.w, 1), BORDER);

        // Status dot + title + session pill
        let dot_color = if !self.daemon_ok {
            TEXT_MUTED
        } else if self.status.connected {
            let rtt = self.status.session.as_ref().map(|x| x.rtt_ms).unwrap_or(0);
            if rtt > 350 {
                WARN
            } else {
                UP
            }
        } else {
            DOWN
        };
        c.draw_circle(s(24.0) as f32, hdr_h as f32 * 0.5, s(5.5) as f32, dot_color);
        c.draw_text(
            "PhoneBridge",
            Rect::new(s(38.0), 0, s(130.0), hdr_h),
            c.f_title,
            TEXT,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );

        let badge_text = if !self.daemon_ok {
            "데몬 연결 중...".to_string()
        } else if let Some(sess) = &self.status.session {
            let bat = if sess.battery_pct <= 100 {
                format!(" · 배터리 {}%", sess.battery_pct)
            } else {
                String::new()
            };
            format!(
                "{} · {} {}ms{}",
                sess.model, sess.transport, sess.rtt_ms, bat
            )
        } else if !self.status.usb_devices.is_empty() {
            format!(
                "USB 휴대폰 감지됨 ({}) — 연결 대기",
                self.status.usb_devices[0]
            )
        } else {
            "연결된 휴대폰 없음".to_string()
        };
        // Right header buttons (compute right-to-left first so badge never overlaps)
        let mut bx = self.w - s(16.0);
        let btn_h = s(32.0);
        let btn_y = (hdr_h - btn_h) / 2;

        let pair_w = s(110.0);
        bx -= pair_w;
        let pair_r = Rect::new(bx, btn_y, pair_w, btn_h);
        let hover_pair = !self.show_pair_modal && pair_r.contains(self.mouse_x, self.mouse_y);
        c.fill_round_rect(
            pair_r,
            s(7.0) as f32,
            if hover_pair { ACCENT_HOVER } else { ACCENT },
            None,
        );
        c.draw_text(
            "+ 새 폰 연결",
            pair_r,
            c.f_bold,
            0xFFFFFF,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        if !self.show_pair_modal {
            self.hits.push(HitZone {
                rect: pair_r,
                action: Action::TogglePairModal,
            });
        }

        let dir_w = s(82.0);
        bx -= dir_w + s(8.0);
        let dir_r = Rect::new(bx, btn_y, dir_w, btn_h);
        let hover_dir = !self.show_pair_modal && dir_r.contains(self.mouse_x, self.mouse_y);
        c.fill_round_rect(
            dir_r,
            s(7.0) as f32,
            if hover_dir { CARD_HOVER } else { CARD },
            Some((BORDER, 1.0)),
        );
        c.draw_text(
            "저장 폴더",
            dir_r,
            c.f_body,
            TEXT,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        if !self.show_pair_modal {
            self.hits.push(HitZone {
                rect: dir_r,
                action: Action::OpenFolder(None),
            });
        }

        let send_w = s(94.0);
        bx -= send_w + s(8.0);
        let send_r = Rect::new(bx, btn_y, send_w, btn_h);
        let hover_send = !self.show_pair_modal && send_r.contains(self.mouse_x, self.mouse_y);
        c.fill_round_rect(
            send_r,
            s(7.0) as f32,
            if hover_send { CARD_HOVER } else { CARD },
            Some((
                if self.status.connected {
                    ACCENT
                } else {
                    BORDER
                },
                1.0,
            )),
        );
        c.draw_text(
            "파일 보내기",
            send_r,
            c.f_bold,
            if self.status.connected {
                TEXT
            } else {
                TEXT_MUTED
            },
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        if !self.show_pair_modal {
            self.hits.push(HitZone {
                rect: send_r,
                action: Action::SendFilesPicker,
            });
        }

        let ref_w = s(72.0);
        bx -= ref_w + s(8.0);
        let ref_r = Rect::new(bx, btn_y, ref_w, btn_h);
        let hover_ref = !self.show_pair_modal && ref_r.contains(self.mouse_x, self.mouse_y);
        c.fill_round_rect(
            ref_r,
            s(7.0) as f32,
            if hover_ref { CARD_HOVER } else { CARD },
            Some((BORDER, 1.0)),
        );
        c.draw_text(
            "새로고침",
            ref_r,
            c.f_body,
            TEXT,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        if !self.show_pair_modal {
            self.hits.push(HitZone {
                rect: ref_r,
                action: Action::Refresh,
            });
        }

        let badge_w = (bx - s(12.0) - s(164.0)).clamp(s(140.0), s(340.0));
        let badge_r = Rect::new(s(164.0), s(14.0), badge_w, s(28.0));
        c.fill_round_rect(badge_r, s(14.0) as f32, CARD, Some((BORDER, 1.0)));
        c.draw_text(
            &badge_text,
            Rect::new(
                badge_r.x + s(12.0),
                badge_r.y,
                badge_r.w - s(24.0),
                badge_r.h,
            ),
            c.f_small,
            if self.status.connected {
                TEXT
            } else {
                TEXT_SUB
            },
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );

        // === BODY SPLIT: LEFT PHOTO GALLERY + RIGHT CLIPBOARD SIDEBAR ===
        let side_w = s(310.0).min(self.w / 3);
        let main_w = self.w - side_w;
        let body_y = hdr_h;
        let foot_h = s(58.0);

        // Right sidebar background & divider
        c.fill_rect(Rect::new(main_w, body_y, side_w, self.h - body_y), SURFACE);
        c.fill_rect(Rect::new(main_w, body_y, 1, self.h - body_y), BORDER);

        // --- LEFT: ALBUM BAR ---
        let album_h = s(44.0);
        let mut ax = s(16.0);
        let ay = body_y + s(8.0);
        let pill_h = s(28.0);
        let mut pills: Vec<(String, String)> =
            vec![(String::new(), format!("전체 ({})", self.total_photos))];
        for a in self.albums.iter().take(6) {
            pills.push((a.name.clone(), format!("{} ({})", a.name, a.count)));
        }
        for (key, label) in pills {
            let pw = s(24.0) + (label.chars().count() as i32) * s(8.2);
            if ax + pw > main_w - s(12.0) {
                break;
            }
            let pr = Rect::new(ax, ay, pw, pill_h);
            let active = self.active_bucket == key;
            let hover = !self.show_pair_modal && pr.contains(self.mouse_x, self.mouse_y);
            c.fill_round_rect(
                pr,
                s(14.0) as f32,
                if active {
                    ACCENT
                } else if hover {
                    CARD_HOVER
                } else {
                    CARD
                },
                if active { None } else { Some((BORDER, 1.0)) },
            );
            c.draw_text(
                &label,
                pr,
                if active { c.f_bold } else { c.f_small },
                if active { 0xFFFFFF } else { TEXT_SUB },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            if !self.show_pair_modal {
                self.hits.push(HitZone {
                    rect: pr,
                    action: Action::SelectAlbum(key),
                });
            }
            ax += pw + s(8.0);
        }

        // --- LEFT: PHOTO THUMBNAIL GRID ---
        let grid_top = body_y + album_h;
        let grid_bottom = self.h - foot_h;
        let pad = s(16.0);
        let gap = s(10.0);
        let avail_w = (main_w - pad * 2).max(s(160.0));
        let cols = ((avail_w + gap) / s(148.0)).clamp(2, 6);
        let tile = (avail_w - gap * (cols - 1)) / cols;
        let rows = ((self.photos.len() as i32) + cols - 1) / cols;
        let content_h = rows * (tile + gap) + pad;
        self.max_scroll = (content_h - (grid_bottom - grid_top)).max(0);
        self.scroll_y = self.scroll_y.clamp(0, self.max_scroll);

        if !self.status.connected {
            let msg_r = Rect::new(pad, grid_top + s(80.0), main_w - pad * 2, s(120.0));
            c.fill_round_rect(msg_r, s(12.0) as f32, CARD, Some((BORDER, 1.0)));
            c.draw_text(
                "휴대폰 연결 대기 중",
                Rect::new(msg_r.x, msg_r.y + s(22.0), msg_r.w, s(28.0)),
                c.f_title,
                TEXT,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            c.draw_text(
                "같은 Wi-Fi에 연결하거나 USB를 꽂으면 자동으로 붙습니다.\n새 휴대폰은 오른쪽 위 [+ 새 폰 연결]을 누르세요.",
                Rect::new(msg_r.x + s(16.0), msg_r.y + s(56.0), msg_r.w - s(32.0), s(48.0)),
                c.f_body,
                TEXT_SUB,
                DT_CENTER | DT_WORDBREAK,
            );
        } else if self.photos.is_empty() {
            c.draw_text(
                "표시할 휴대폰 사진이 없습니다",
                Rect::new(pad, grid_top + s(60.0), main_w - pad * 2, s(32.0)),
                c.f_body,
                TEXT_SUB,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
        } else {
            for (idx, item) in self.photos.iter().enumerate() {
                let col = (idx as i32) % cols;
                let row = (idx as i32) / cols;
                let x = pad + col * (tile + gap);
                let y = grid_top + s(4.0) + row * (tile + gap) - self.scroll_y;
                if y + tile < grid_top || y > grid_bottom {
                    continue;
                }
                let tr = Rect::new(x, y, tile, tile);
                let is_sel = self.selected.contains(&item.id);
                let is_hov = !self.show_pair_modal
                    && tr.contains(self.mouse_x, self.mouse_y)
                    && self.mouse_y >= grid_top
                    && self.mouse_y < grid_bottom;

                c.fill_rect(tr, CARD);
                if let Some(th) = self.thumbs.get(&item.id) {
                    c.blit_thumb(th, tr, grid_top, grid_bottom);
                } else if y >= grid_top && y + tile <= grid_bottom {
                    c.draw_text(
                        "...",
                        tr,
                        c.f_small,
                        TEXT_MUTED,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                }

                // Bottom gradient label strip
                let lbl_h = s(22.0);
                let lbl_r = Rect::new(x, y + tile - lbl_h, tile, lbl_h);
                if lbl_r.y >= grid_top && lbl_r.y + lbl_r.h <= grid_bottom {
                    c.fill_rect_alpha(lbl_r, 0x0A0D12, 170);
                    c.draw_text(
                        &item.name,
                        Rect::new(lbl_r.x + s(6.0), lbl_r.y, lbl_r.w - s(12.0), lbl_r.h),
                        c.f_small,
                        TEXT,
                        DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                    );
                }

                // Selection border & badge
                if is_sel || is_hov {
                    let bcol = if is_sel { ACCENT } else { 0x64748B };
                    let bt = if is_sel { s(3.0) } else { s(1.5) };
                    let cy0 = y.max(grid_top);
                    let cy1 = (y + tile).min(grid_bottom);
                    if y >= grid_top {
                        c.fill_rect(Rect::new(x, y, tile, bt), bcol);
                    }
                    if y + tile <= grid_bottom {
                        c.fill_rect(Rect::new(x, y + tile - bt, tile, bt), bcol);
                    }
                    if cy1 > cy0 {
                        c.fill_rect(Rect::new(x, cy0, bt, cy1 - cy0), bcol);
                        c.fill_rect(Rect::new(x + tile - bt, cy0, bt, cy1 - cy0), bcol);
                    }
                }
                if is_sel && y + s(24.0) <= grid_bottom && y >= grid_top {
                    let cx = (x + tile - s(16.0)) as f32;
                    let cy = (y + s(16.0)) as f32;
                    c.draw_circle(cx, cy, s(10.0) as f32, ACCENT);
                    c.draw_text(
                        "✓",
                        Rect::new(x + tile - s(26.0), y + s(6.0), s(20.0), s(20.0)),
                        c.f_bold,
                        0xFFFFFF,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );
                }

                if !self.show_pair_modal {
                    let hit_y0 = y.max(grid_top);
                    let hit_y1 = (y + tile).min(grid_bottom);
                    if hit_y1 > hit_y0 {
                        self.hits.push(HitZone {
                            rect: Rect::new(x, hit_y0, tile, hit_y1 - hit_y0),
                            action: Action::TogglePhoto(item.id),
                        });
                    }
                }
            }
        }

        // --- LEFT: BOTTOM TRANSFER ACTION BAR ---
        c.fill_rect(Rect::new(0, grid_bottom, main_w, foot_h), SURFACE);
        c.fill_rect(Rect::new(0, grid_bottom, main_w, 1), BORDER);

        let sel_n = self.selected.len();
        let sel_label = if let Some(b) = &self.busy_text {
            b.clone()
        } else if sel_n > 0 {
            format!("{sel_n}장 선택됨")
        } else {
            "클릭: 선택 · 더블클릭: 복사 · 파일 드래그→폰 전송".to_string()
        };
        let save_w = s(126.0);
        let copy_w = s(112.0);
        let all_w = s(76.0);
        let buttons_left = main_w - s(16.0) - save_w - s(8.0) - copy_w - s(8.0) - all_w - s(12.0);
        let label_w = (buttons_left - s(16.0)).max(s(80.0));
        c.draw_text(
            &sel_label,
            Rect::new(s(16.0), grid_bottom, label_w, foot_h),
            c.f_body,
            if sel_n > 0 { TEXT } else { TEXT_SUB },
            DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
        );

        let fy = grid_bottom + (foot_h - s(34.0)) / 2;
        let fh = s(34.0);
        let mut fx = main_w - s(16.0);

        // Primary Save CTA
        fx -= save_w;
        let save_r = Rect::new(fx, fy, save_w, fh);
        let hov_save = !self.show_pair_modal && save_r.contains(self.mouse_x, self.mouse_y);
        c.fill_round_rect(
            save_r,
            s(7.0) as f32,
            if sel_n > 0 {
                if hov_save {
                    ACCENT_HOVER
                } else {
                    ACCENT
                }
            } else {
                CARD
            },
            if sel_n > 0 { None } else { Some((BORDER, 1.0)) },
        );
        let save_txt = if sel_n > 0 {
            format!("바로 저장 ({sel_n})")
        } else {
            "바로 저장".into()
        };
        c.draw_text(
            &save_txt,
            save_r,
            c.f_bold,
            if sel_n > 0 { 0xFFFFFF } else { TEXT_MUTED },
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        if !self.show_pair_modal {
            self.hits.push(HitZone {
                rect: save_r,
                action: Action::SaveSelected("none"),
            });
        }

        // Copy to Clipboard CTA
        fx -= copy_w + s(8.0);
        let copy_r = Rect::new(fx, fy, copy_w, fh);
        let hov_copy = !self.show_pair_modal && copy_r.contains(self.mouse_x, self.mouse_y);
        c.fill_round_rect(
            copy_r,
            s(7.0) as f32,
            if hov_copy { CARD_HOVER } else { CARD },
            Some((if sel_n > 0 { ACCENT } else { BORDER }, 1.0)),
        );
        c.draw_text(
            "클립보드 복사",
            copy_r,
            c.f_bold,
            if sel_n > 0 { TEXT } else { TEXT_MUTED },
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        if !self.show_pair_modal {
            self.hits.push(HitZone {
                rect: copy_r,
                action: Action::SaveSelected("image"),
            });
        }

        // Select All / Clear toggle
        fx -= all_w + s(8.0);
        let all_r = Rect::new(fx, fy, all_w, fh);
        let hov_all = !self.show_pair_modal && all_r.contains(self.mouse_x, self.mouse_y);
        c.fill_round_rect(
            all_r,
            s(7.0) as f32,
            if hov_all { CARD_HOVER } else { CARD },
            Some((BORDER, 1.0)),
        );
        c.draw_text(
            if sel_n > 0 {
                "선택 해제"
            } else {
                "전체 선택"
            },
            all_r,
            c.f_small,
            TEXT_SUB,
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        if !self.show_pair_modal {
            self.hits.push(HitZone {
                rect: all_r,
                action: if sel_n > 0 {
                    Action::ClearSelection
                } else {
                    Action::SelectAll
                },
            });
        }

        // --- RIGHT SIDEBAR: BIDIRECTIONAL CLIPBOARD ---
        let sx = main_w + s(14.0);
        let sw = side_w - s(28.0);
        let mut sy = body_y + s(14.0);

        c.draw_text(
            "양방향 클립보드",
            Rect::new(sx, sy, sw - s(80.0), s(24.0)),
            c.f_bold,
            TEXT,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );

        let tog_r = Rect::new(main_w + side_w - s(86.0), sy, s(72.0), s(24.0));
        let sync_on = self.status.clipboard_sync_enabled;
        c.fill_round_rect(
            tog_r,
            s(12.0) as f32,
            if sync_on { 0x1B3B2B } else { CARD },
            Some((if sync_on { UP } else { BORDER }, 1.0)),
        );
        c.draw_text(
            if sync_on { "ON" } else { "OFF" },
            tog_r,
            c.f_bold,
            if sync_on { UP } else { TEXT_MUTED },
            DT_CENTER | DT_VCENTER | DT_SINGLELINE,
        );
        if !self.show_pair_modal {
            self.hits.push(HitZone {
                rect: tog_r,
                action: Action::ToggleClipSync,
            });
        }
        sy += s(30.0);

        let stats_txt = format!(
            "PC→폰 {}건  ·  폰→PC {}건",
            self.status.clip_tx_count, self.status.clip_rx_count
        );
        c.draw_text(
            &stats_txt,
            Rect::new(sx, sy, sw, s(20.0)),
            c.f_small,
            TEXT_SUB,
            DT_LEFT | DT_VCENTER | DT_SINGLELINE,
        );
        sy += s(26.0);

        if self.clip_items.is_empty() {
            let empty_r = Rect::new(sx, sy, sw, s(76.0));
            c.fill_round_rect(empty_r, s(8.0) as f32, CARD, Some((BORDER, 1.0)));
            c.draw_text(
                "노트북이나 휴대폰에서 복사하면\n여기에 실시간으로 표시됩니다.",
                Rect::new(
                    empty_r.x + s(10.0),
                    empty_r.y + s(14.0),
                    empty_r.w - s(20.0),
                    s(48.0),
                ),
                c.f_small,
                TEXT_MUTED,
                DT_CENTER | DT_WORDBREAK,
            );
        } else {
            for item in self.clip_items.iter().take(12) {
                let ch = s(64.0);
                if sy + ch > self.h - s(12.0) {
                    break;
                }
                let cr = Rect::new(sx, sy, sw, ch);
                let hov = !self.show_pair_modal && cr.contains(self.mouse_x, self.mouse_y);
                c.fill_round_rect(
                    cr,
                    s(8.0) as f32,
                    if hov { CARD_HOVER } else { CARD },
                    Some((BORDER, 1.0)),
                );
                let is_from_phone = item.direction == "phone_to_pc";
                let dir_badge = if is_from_phone {
                    "폰 → PC"
                } else {
                    "PC → 폰"
                };
                c.draw_text(
                    dir_badge,
                    Rect::new(cr.x + s(10.0), cr.y + s(6.0), s(80.0), s(16.0)),
                    c.f_small,
                    if is_from_phone { UP } else { ACCENT_HOVER },
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                );
                let sz_txt = if item.size_bytes >= 1024 {
                    format!("{} KB · 클릭해 다시 복사", item.size_bytes / 1024)
                } else {
                    format!("{} B · 클릭해 다시 복사", item.size_bytes)
                };
                c.draw_text(
                    &sz_txt,
                    Rect::new(cr.x + s(78.0), cr.y + s(6.0), cr.w - s(88.0), s(16.0)),
                    c.f_small,
                    TEXT_MUTED,
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE,
                );
                let clean_prev = item.preview.replace('\n', " ");
                c.draw_text(
                    &clean_prev,
                    Rect::new(cr.x + s(10.0), cr.y + s(26.0), cr.w - s(20.0), s(32.0)),
                    c.f_small,
                    TEXT,
                    DT_LEFT | DT_WORDBREAK | DT_END_ELLIPSIS,
                );
                if !self.show_pair_modal {
                    self.hits.push(HitZone {
                        rect: cr,
                        action: Action::CopyClipItem(item.id),
                    });
                }
                sy += ch + s(8.0);
            }
        }

        // === TOAST BANNER ===
        if let Some((msg, is_err, open_path, _)) = self.toast.clone() {
            let tw = s(440.0).min(main_w - s(32.0));
            let th = s(38.0);
            let tx = (main_w - tw) / 2;
            let ty = grid_bottom - th - s(12.0);
            let tr = Rect::new(tx, ty, tw, th);
            c.fill_round_rect(
                tr,
                s(8.0) as f32,
                if is_err { 0x3A1D22 } else { 0x163226 },
                Some((if is_err { DOWN } else { UP }, 1.2)),
            );
            c.draw_text(
                &msg,
                Rect::new(tr.x + s(14.0), tr.y, tr.w - s(96.0), tr.h),
                c.f_bold,
                TEXT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
            );
            if let Some(p) = open_path {
                let or = Rect::new(
                    tr.x + tr.w - s(82.0),
                    tr.y + s(6.0),
                    s(72.0),
                    tr.h - s(12.0),
                );
                c.fill_round_rect(or, s(5.0) as f32, UP, None);
                c.draw_text(
                    "폴더 열기",
                    or,
                    c.f_bold,
                    0x0B1510,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
                if !self.show_pair_modal {
                    self.hits.push(HitZone {
                        rect: or,
                        action: Action::OpenFolder(Some(p)),
                    });
                }
            }
        }

        // === NEW PHONE PAIRING MODAL (USB 1-CLICK + WIFI QR) ===
        if self.show_pair_modal {
            c.fill_rect_alpha(Rect::new(0, 0, self.w, self.h), 0x06080C, 195);
            let mw = s(640.0).min(self.w - s(40.0));
            let mh = s(470.0).min(self.h - s(40.0));
            let mx = (self.w - mw) / 2;
            let my = (self.h - mh) / 2;
            let mr = Rect::new(mx, my, mw, mh);
            c.fill_round_rect(mr, s(12.0) as f32, SURFACE, Some((BORDER, 1.5)));

            c.draw_text(
                "새 휴대폰 연결 (본 휴대폰 원클릭 설정)",
                Rect::new(mx + s(22.0), my + s(16.0), mw - s(90.0), s(28.0)),
                c.f_title,
                TEXT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
            let close_r = Rect::new(mx + mw - s(44.0), my + s(14.0), s(30.0), s(30.0));
            c.fill_round_rect(close_r, s(6.0) as f32, CARD, Some((BORDER, 1.0)));
            c.draw_text(
                "✕",
                close_r,
                c.f_bold,
                TEXT_SUB,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            self.hits.push(HitZone {
                rect: close_r,
                action: Action::ClosePairModal,
            });

            // Section 1: USB 1-Click Setup
            let usb_box = Rect::new(mx + s(22.0), my + s(56.0), mw - s(44.0), s(112.0));
            c.fill_round_rect(usb_box, s(10.0) as f32, CARD, Some((ACCENT, 1.2)));
            c.draw_text(
                "방법 1 (추천 · 15초) — USB 케이블 원클릭 자동 설치 + 권한 + 페어링",
                Rect::new(
                    usb_box.x + s(14.0),
                    usb_box.y + s(10.0),
                    usb_box.w - s(28.0),
                    s(22.0),
                ),
                c.f_bold,
                ACCENT_HOVER,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );
            let usb_desc = if let Some(ser) = self.status.usb_devices.first() {
                format!("USB 휴대폰 감지됨 ({ser})! 아래 버튼을 누르면 앱 설치 · 권한 부여 · 페어링이 자동으로 끝납니다.")
            } else {
                "본 휴대폰을 USB로 연결하고 'USB 디버깅 허용'을 누르면 자동으로 감지됩니다."
                    .to_string()
            };
            c.draw_text(
                &usb_desc,
                Rect::new(
                    usb_box.x + s(14.0),
                    usb_box.y + s(34.0),
                    usb_box.w - s(28.0),
                    s(30.0),
                ),
                c.f_small,
                TEXT_SUB,
                DT_LEFT | DT_WORDBREAK,
            );
            let usb_btn = Rect::new(usb_box.x + s(14.0), usb_box.y + s(68.0), s(260.0), s(32.0));
            let has_usb = !self.status.usb_devices.is_empty();
            c.fill_round_rect(
                usb_btn,
                s(7.0) as f32,
                if has_usb { UP } else { 0x2A3242 },
                None,
            );
            c.draw_text(
                if has_usb {
                    "USB로 앱 설치 + 자동 연결 시작"
                } else {
                    "USB 휴대폰 연결 대기 중..."
                },
                usb_btn,
                c.f_bold,
                if has_usb { 0x0A1811 } else { TEXT_MUTED },
                DT_CENTER | DT_VCENTER | DT_SINGLELINE,
            );
            if has_usb {
                self.hits.push(HitZone {
                    rect: usb_btn,
                    action: Action::StartUsbSetup(self.status.usb_devices.first().cloned()),
                });
            }

            // Section 2: Wi-Fi Pairing (Code + QR + APK link)
            let wifi_box = Rect::new(mx + s(22.0), my + s(182.0), mw - s(44.0), mh - s(204.0));
            c.fill_round_rect(wifi_box, s(10.0) as f32, CARD, Some((BORDER, 1.0)));
            c.draw_text(
                "방법 2 (무선) — Wi-Fi 페어링 코드 · APK 무선 다운로드",
                Rect::new(
                    wifi_box.x + s(14.0),
                    wifi_box.y + s(10.0),
                    wifi_box.w - s(28.0),
                    s(22.0),
                ),
                c.f_bold,
                TEXT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE,
            );

            if let Some(p) = &self.pairing_info {
                let qr_sz = (wifi_box.h - s(52.0)).min(s(190.0));
                let qr_r = Rect::new(wifi_box.x + s(16.0), wifi_box.y + s(40.0), qr_sz, qr_sz);
                c.draw_qr(&p.qr_payload, qr_r);

                let ix = qr_r.x + qr_r.w + s(20.0);
                let iw = wifi_box.x + wifi_box.w - ix - s(16.0);
                c.draw_text(
                    "6자리 페어링 코드 (5분 유효)",
                    Rect::new(ix, qr_r.y, iw, s(20.0)),
                    c.f_small,
                    TEXT_SUB,
                    DT_LEFT | DT_SINGLELINE,
                );
                let spaced = format!(
                    "{} {}",
                    &p.code[..3.min(p.code.len())],
                    &p.code[3.min(p.code.len())..]
                );
                c.draw_text(
                    &spaced,
                    Rect::new(ix, qr_r.y + s(22.0), iw, s(40.0)),
                    c.f_big_code,
                    UP,
                    DT_LEFT | DT_VCENTER | DT_SINGLELINE,
                );

                let ip_line = format!(
                    "노트북 주소: {}:{}",
                    self.status
                        .local_ips
                        .first()
                        .map(|s| s.as_str())
                        .unwrap_or("127.0.0.1"),
                    self.status.tcp_port
                );
                c.draw_text(
                    &ip_line,
                    Rect::new(ix, qr_r.y + s(72.0), iw, s(22.0)),
                    c.f_body,
                    TEXT,
                    DT_LEFT | DT_SINGLELINE,
                );
                c.draw_text(
                    &format!("APK 무선 설치:\n{}", p.apk_url),
                    Rect::new(ix, qr_r.y + s(102.0), iw, s(48.0)),
                    c.f_small,
                    TEXT_SUB,
                    DT_LEFT | DT_WORDBREAK,
                );
                let cp_r = Rect::new(ix, qr_r.y + s(152.0), s(160.0), s(28.0));
                c.fill_round_rect(cp_r, s(6.0) as f32, SURFACE, Some((BORDER, 1.0)));
                c.draw_text(
                    "APK 주소 확인",
                    cp_r,
                    c.f_small,
                    TEXT,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                );
                self.hits.push(HitZone {
                    rect: cp_r,
                    action: Action::CopyApkUrl(p.apk_url.clone()),
                });
            } else {
                c.draw_text(
                    "페어링 코드 생성 중...",
                    Rect::new(
                        wifi_box.x + s(16.0),
                        wifi_box.y + s(60.0),
                        wifi_box.w - s(32.0),
                        s(28.0),
                    ),
                    c.f_body,
                    TEXT_SUB,
                    DT_LEFT | DT_SINGLELINE,
                );
            }
        }

        c.present(hdc);
        self.canvas = Some(c);
    }
}

fn copy_text_to_windows_clipboard(hwnd: HWND, text: &str) -> bool {
    const CF_UNICODETEXT: u32 = 13;
    let utf16: Vec<u16> = text.encode_utf16().chain(Some(0)).collect();
    let byte_len = utf16.len() * 2;
    unsafe {
        if OpenClipboard(hwnd) == 0 {
            return false;
        }
        EmptyClipboard();
        let h = GlobalAlloc(GMEM_MOVEABLE, byte_len);
        let ok = if !h.is_null() {
            let p = GlobalLock(h) as *mut u16;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(utf16.as_ptr(), p, utf16.len());
                GlobalUnlock(h);
                if SetClipboardData(CF_UNICODETEXT, h).is_null() {
                    GlobalFree(h);
                    false
                } else {
                    true
                }
            } else {
                GlobalFree(h);
                false
            }
        } else {
            false
        };
        CloseClipboard();
        ok
    }
}

fn pick_files_dialog(hwnd: HWND) -> Vec<String> {
    let filter_w: Vec<u16> = "모든 파일 (*.*)\0*.*\0사진·동영상\0*.jpg;*.jpeg;*.png;*.webp;*.heic;*.gif;*.mp4;*.mov\0문서·PDF·압축\0*.pdf;*.hwp;*.hwpx;*.doc;*.docx;*.xls;*.xlsx;*.ppt;*.pptx;*.zip;*.txt\0\0"
        .encode_utf16()
        .collect();
    let title_w = wide("휴대폰으로 보낼 파일 선택 (다중 선택 가능)");
    let mut file_buf: Vec<u16> = vec![0u16; 32768];
    let mut ofn: OPENFILENAMEW = unsafe { zeroed() };
    ofn.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    ofn.hwndOwner = hwnd;
    ofn.lpstrFilter = filter_w.as_ptr();
    ofn.nFilterIndex = 1;
    ofn.lpstrFile = file_buf.as_mut_ptr();
    ofn.nMaxFile = file_buf.len() as u32;
    ofn.lpstrTitle = title_w.as_ptr();
    ofn.Flags = OFN_ALLOWMULTISELECT | OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_NOCHANGEDIR;

    let ok = unsafe { GetOpenFileNameW(&mut ofn) };
    if ok == 0 {
        return Vec::new();
    }
    let mut parts: Vec<String> = Vec::new();
    let mut start = 0usize;
    while start < file_buf.len() {
        let mut end = start;
        while end < file_buf.len() && file_buf[end] != 0 {
            end += 1;
        }
        if end == start {
            break;
        }
        parts.push(String::from_utf16_lossy(&file_buf[start..end]));
        start = end + 1;
    }
    match parts.len() {
        0 => Vec::new(),
        1 => parts,
        _ => {
            let dir = std::path::Path::new(&parts[0]);
            parts[1..]
                .iter()
                .map(|name| dir.join(name).to_string_lossy().to_string())
                .collect()
        }
    }
}

fn extract_dropped_files(hdrop: HDROP) -> Vec<String> {
    let mut out = Vec::new();
    unsafe {
        let count = DragQueryFileW(hdrop, 0xFFFF_FFFF, null_mut(), 0);
        for i in 0..count {
            let len = DragQueryFileW(hdrop, i, null_mut(), 0);
            if len == 0 {
                continue;
            }
            let mut buf = vec![0u16; len as usize + 1];
            let got = DragQueryFileW(hdrop, i, buf.as_mut_ptr(), buf.len() as u32);
            if got > 0 {
                out.push(String::from_utf16_lossy(&buf[..got as usize]));
            }
        }
        DragFinish(hdrop);
    }
    out
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ptr = APP_PTR.load(Ordering::Acquire);
    match msg {
        WM_SIZE => {
            if !ptr.is_null() {
                let app = &mut *ptr;
                app.w = (lp as usize & 0xFFFF) as i16 as i32;
                app.h = ((lp as usize >> 16) & 0xFFFF) as i16 as i32;
                app.dpi = GetDpiForWindow(hwnd).max(96);
                app.invalidate();
            }
            0
        }
        WM_DPICHANGED => {
            if !ptr.is_null() {
                (*ptr).dpi = ((wp & 0xFFFF) as u32).max(96);
            }
            let suggested = *(lp as *const RECT);
            SetWindowPos(
                hwnd,
                null_mut(),
                suggested.left,
                suggested.top,
                suggested.right - suggested.left,
                suggested.bottom - suggested.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
            InvalidateRect(hwnd, null(), 0);
            0
        }
        WM_TIMER => {
            if !ptr.is_null() && wp == TIMER_POLL {
                (*ptr).poll_daemon();
            }
            0
        }
        WM_APP_EVENT => {
            if !ptr.is_null() {
                (*ptr).drain_events();
            }
            0
        }
        WM_MOUSEMOVE => {
            if !ptr.is_null() {
                let app = &mut *ptr;
                app.mouse_x = (lp as usize & 0xFFFF) as i16 as i32;
                app.mouse_y = ((lp as usize >> 16) & 0xFFFF) as i16 as i32;
                app.invalidate();
            }
            0
        }
        WM_LBUTTONUP => {
            let mut open_picker = false;
            if !ptr.is_null() {
                let app = &mut *ptr;
                let x = (lp as usize & 0xFFFF) as i16 as i32;
                let y = ((lp as usize >> 16) & 0xFFFF) as i16 as i32;
                let hit = app
                    .hits
                    .iter()
                    .rev()
                    .find(|h| h.rect.contains(x, y))
                    .map(|h| h.action.clone());
                if let Some(act) = hit {
                    if matches!(act, Action::SendFilesPicker) {
                        if !app.status.connected {
                            app.set_toast(
                                "먼저 휴대폰이 연결되어야 전송할 수 있습니다".into(),
                                true,
                                None,
                            );
                        } else {
                            open_picker = true;
                        }
                    } else {
                        app.execute(act);
                    }
                }
            }
            // Run modal GetOpenFileNameW strictly OUTSIDE any &mut UiApp borrow so nested WM_TIMER/WM_PAINT
            // re-entrancy into wnd_proc never aliases &mut UiApp!
            if open_picker {
                let paths = pick_files_dialog(hwnd);
                let ptr_after = APP_PTR.load(Ordering::Acquire);
                if !ptr_after.is_null() && !paths.is_empty() {
                    (*ptr_after).start_send_files(paths);
                }
            }
            0
        }
        WM_MOUSEWHEEL => {
            if !ptr.is_null() {
                let app = &mut *ptr;
                let delta = ((wp >> 16) & 0xFFFF) as i16 as i32;
                app.scroll_y = (app.scroll_y - delta / 2).clamp(0, app.max_scroll);
                app.invalidate();
            }
            0
        }
        WM_DROPFILES => {
            let paths = extract_dropped_files(wp as HDROP);
            if !ptr.is_null() && !paths.is_empty() {
                (*ptr).start_send_files(paths);
            }
            0
        }
        WM_ERASEBKGND => 1,
        WM_PAINT => {
            let mut ps: PAINTSTRUCT = zeroed();
            let hdc = BeginPaint(hwnd, &mut ps);
            if !ptr.is_null() {
                (*ptr).render(hdc);
            }
            EndPaint(hwnd, &ps);
            0
        }
        WM_GETMINMAXINFO => {
            let dpi = GetDpiForWindow(hwnd).max(96) as f32 / 96.0;
            let mmi = &mut *(lp as *mut MINMAXINFO);
            mmi.ptMinTrackSize.x = (840.0 * dpi).round() as i32;
            mmi.ptMinTrackSize.y = (540.0 * dpi).round() as i32;
            0
        }
        WM_DESTROY => {
            KillTimer(hwnd, TIMER_POLL);
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

fn main() {
    let cls_w = wide("PhoneBridgeMainWindow");
    let title_w = wide("PhoneBridge");

    // Focus existing window if already open
    unsafe {
        let existing = FindWindowW(cls_w.as_ptr(), null());
        if !existing.is_null() {
            ShowWindow(existing, SW_RESTORE);
            SetForegroundWindow(existing);
            return;
        }
    }

    ipc::ensure_daemon_running();

    unsafe {
        let hinst = GetModuleHandleW(null());
        let mut wc: WNDCLASSW = zeroed();
        wc.style = CS_HREDRAW | CS_VREDRAW;
        wc.lpfnWndProc = Some(wnd_proc);
        wc.hInstance = hinst;
        wc.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
        // MAKEINTRESOURCEW(1) refers to icon resource ID 1 in app.rc (not a pointer dereference)
        #[allow(clippy::manual_dangling_ptr)]
        {
            wc.hIcon = LoadIconW(hinst, 1usize as *const u16);
        }
        wc.lpszClassName = cls_w.as_ptr();
        RegisterClassW(&wc);

        let hwnd = CreateWindowExW(
            0,
            cls_w.as_ptr(),
            title_w.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            1060,
            700,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if hwnd.is_null() {
            return;
        }

        // Enable drag-and-drop files onto the PhoneBridge window to send straight to phone
        DragAcceptFiles(hwnd, 1);

        // Enable Windows 11 dark title bar
        let dark: i32 = 1;
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE as u32,
            &dark as *const _ as _,
            std::mem::size_of::<i32>() as u32,
        );

        let mut app = Box::new(UiApp::new(hwnd));
        app.dpi = GetDpiForWindow(hwnd).max(96);
        // Scale initial physical window size cleanly on HiDPI displays (125%/150%/200%)
        if app.dpi > 96 {
            let scale = app.dpi as f32 / 96.0;
            let sw = (1060.0 * scale).round() as i32;
            let sh = (700.0 * scale).round() as i32;
            SetWindowPos(hwnd, null_mut(), 0, 0, sw, sh, SWP_NOMOVE | SWP_NOZORDER);
        }
        let mut rc: RECT = zeroed();
        GetClientRect(hwnd, &mut rc);
        app.w = rc.right - rc.left;
        app.h = rc.bottom - rc.top;

        APP_PTR.store(&mut *app, Ordering::Release);
        app.poll_daemon();
        SetTimer(hwnd, TIMER_POLL, 1500, None);

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        APP_PTR.store(null_mut(), Ordering::Release);
    }
}
