use crate::config::unix_ms;
use crate::state::{ClipCommand, ClipHistoryItem, DaemonState};
use image::ImageFormat;
use pb_proto::{crypto, op, Channel, Message};
use std::io::Cursor;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicPtr, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{GlobalFree, HGLOBAL, HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{BITMAPINFOHEADER, BI_BITFIELDS, BI_RGB};
use windows_sys::Win32::System::DataExchange::{
    AddClipboardFormatListener, CloseClipboard, EmptyClipboard, GetClipboardData,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW,
    RemoveClipboardFormatListener, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows_sys::Win32::UI::Shell::{
    Shell_NotifyIconW, DROPFILES, NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO,
    NIIF_NOSOUND, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, LoadIconW,
    PostQuitMessage, RegisterClassW, IDI_INFORMATION, MSG, WM_APP, WM_CLIPBOARDUPDATE, WM_CLOSE,
    WM_DESTROY, WM_POWERBROADCAST, WNDCLASSW, WS_POPUP,
};

pub const WM_APP_CLIP_CMD: u32 = WM_APP + 10;
const WM_APP_TRAY: u32 = WM_APP + 11;
const NIN_BALLOONUSERCLICK: usize = 0x0405;
const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const CF_HDROP: u32 = 15;
const CF_DIBV5: u32 = 17;
const MAX_TEXT_BYTES: usize = 2 * 1024 * 1024;
const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
const ECHO_SUPPRESS_MS: u128 = 2500;
const SELF_DEDUP_MS: u128 = 500;

struct ClipContext {
    state: Arc<DaemonState>,
    cmd_rx: mpsc::Receiver<ClipCommand>,
    fmt_png: u32,
    tray_added: bool,
    last_notify_path: Option<String>,
}

static CTX_PTR: AtomicPtr<ClipContext> = AtomicPtr::new(null_mut());

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn open_clipboard_retry(hwnd: HWND) -> bool {
    for _ in 0..10 {
        if unsafe { OpenClipboard(hwnd) } != 0 {
            return true;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    false
}

fn read_clipboard_text() -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
            return None;
        }
        let h = GetClipboardData(CF_UNICODETEXT) as HGLOBAL;
        if h.is_null() {
            return None;
        }
        let size = GlobalSize(h);
        if !(2..=MAX_TEXT_BYTES * 2).contains(&size) {
            return None;
        }
        let ptr = GlobalLock(h) as *const u16;
        if ptr.is_null() {
            return None;
        }
        let slice = std::slice::from_raw_parts(ptr, size / 2);
        let len = slice.iter().position(|&c| c == 0).unwrap_or(slice.len());
        let text = String::from_utf16_lossy(&slice[..len]);
        GlobalUnlock(h);
        if text.is_empty() || text.len() > MAX_TEXT_BYTES {
            return None;
        }
        Some(text)
    }
}

fn read_clipboard_png(fmt_png: u32) -> Option<Vec<u8>> {
    unsafe {
        if fmt_png != 0 && IsClipboardFormatAvailable(fmt_png) != 0 {
            let h = GetClipboardData(fmt_png) as HGLOBAL;
            if !h.is_null() {
                let sz = GlobalSize(h);
                if sz > 16 && sz <= MAX_IMAGE_BYTES {
                    let ptr = GlobalLock(h) as *const u8;
                    if !ptr.is_null() {
                        let out = std::slice::from_raw_parts(ptr, sz).to_vec();
                        GlobalUnlock(h);
                        return Some(out);
                    }
                }
            }
        }
        // Fallback: CF_DIB / CF_DIBV5 -> encode to PNG
        let fmt = if IsClipboardFormatAvailable(CF_DIB) != 0 {
            CF_DIB
        } else if IsClipboardFormatAvailable(CF_DIBV5) != 0 {
            CF_DIBV5
        } else {
            return None;
        };
        let h = GetClipboardData(fmt) as HGLOBAL;
        if h.is_null() {
            return None;
        }
        let sz = GlobalSize(h);
        if sz < size_of::<BITMAPINFOHEADER>() || sz > 64 * 1024 * 1024 {
            return None;
        }
        let ptr = GlobalLock(h) as *const u8;
        if ptr.is_null() {
            return None;
        }
        let raw = std::slice::from_raw_parts(ptr, sz).to_vec();
        GlobalUnlock(h);
        dib_to_png(&raw)
    }
}

fn dib_to_png(raw: &[u8]) -> Option<Vec<u8>> {
    if raw.len() < size_of::<BITMAPINFOHEADER>() {
        return None;
    }
    let hdr = unsafe { std::ptr::read_unaligned(raw.as_ptr() as *const BITMAPINFOHEADER) };
    let hdr_size = hdr.biSize as usize;
    if hdr_size < size_of::<BITMAPINFOHEADER>() || hdr_size > raw.len() {
        return None;
    }
    let w = hdr.biWidth;
    let h_signed = hdr.biHeight;
    if w <= 0 || w > 8192 || h_signed == 0 || h_signed.unsigned_abs() > 8192 {
        return None;
    }
    let h = h_signed.unsigned_abs() as usize;
    let wu = w as usize;
    let top_down = h_signed < 0;
    let bpp = hdr.biBitCount;
    if bpp != 24 && bpp != 32 {
        return None;
    }
    let mut pixel_offset = hdr_size;
    if hdr.biCompression == BI_BITFIELDS && hdr_size == 40 {
        pixel_offset += 12;
    } else if hdr.biCompression != BI_RGB && hdr.biCompression != BI_BITFIELDS {
        return None;
    }
    if hdr.biClrUsed > 0 {
        pixel_offset += (hdr.biClrUsed as usize) * 4;
    }
    let stride = (wu * (bpp as usize)).div_ceil(32) * 4;
    if pixel_offset + stride * h > raw.len() {
        return None;
    }
    let pixels = &raw[pixel_offset..];
    let mut rgba = vec![0u8; wu * h * 4];
    let mut any_nonzero_alpha = false;
    for row in 0..h {
        let src_row = if top_down { row } else { h - 1 - row };
        let src = &pixels[src_row * stride..];
        let dst = &mut rgba[row * wu * 4..];
        for x in 0..wu {
            if bpp == 32 {
                let b = src[x * 4];
                let g = src[x * 4 + 1];
                let r = src[x * 4 + 2];
                let a = src[x * 4 + 3];
                if a != 0 {
                    any_nonzero_alpha = true;
                }
                dst[x * 4] = r;
                dst[x * 4 + 1] = g;
                dst[x * 4 + 2] = b;
                dst[x * 4 + 3] = a;
            } else {
                let b = src[x * 3];
                let g = src[x * 3 + 1];
                let r = src[x * 3 + 2];
                dst[x * 4] = r;
                dst[x * 4 + 1] = g;
                dst[x * 4 + 2] = b;
                dst[x * 4 + 3] = 255;
            }
        }
    }
    if bpp == 32 && !any_nonzero_alpha {
        for px in rgba.as_chunks_mut::<4>().0 {
            px[3] = 255;
        }
    }
    let img = image::RgbaImage::from_raw(wu as u32, h as u32, rgba)?;
    let mut out = Cursor::new(Vec::new());
    img.write_to(&mut out, ImageFormat::Png).ok()?;
    let bytes = out.into_inner();
    if bytes.len() <= MAX_IMAGE_BYTES {
        Some(bytes)
    } else {
        None
    }
}

fn alloc_global(bytes: &[u8]) -> HGLOBAL {
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes.len());
        if h.is_null() {
            return null_mut();
        }
        let ptr = GlobalLock(h) as *mut u8;
        if ptr.is_null() {
            GlobalFree(h);
            return null_mut();
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
        GlobalUnlock(h);
        h
    }
}

fn normalize_crlf(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    let mut prev_cr = false;
    for ch in s.chars() {
        if ch == '\n' && !prev_cr {
            out.push('\r');
        }
        out.push(ch);
        prev_cr = ch == '\r';
    }
    out
}

fn set_windows_text(hwnd: HWND, text: &str) -> bool {
    if !open_clipboard_retry(hwnd) {
        return false;
    }
    let norm = normalize_crlf(text);
    let utf16: Vec<u16> = norm.encode_utf16().chain(Some(0)).collect();
    let bytes = unsafe { std::slice::from_raw_parts(utf16.as_ptr() as *const u8, utf16.len() * 2) };
    unsafe {
        EmptyClipboard();
        let h = alloc_global(bytes);
        let ok = if !h.is_null() {
            if SetClipboardData(CF_UNICODETEXT, h).is_null() {
                GlobalFree(h);
                false
            } else {
                true
            }
        } else {
            false
        };
        CloseClipboard();
        ok
    }
}

fn set_windows_image(hwnd: HWND, fmt_png: u32, img_bytes: &[u8], state: &DaemonState) -> bool {
    if img_bytes.len() > MAX_IMAGE_BYTES {
        return false;
    }
    let Ok(dyn_img) = image::load_from_memory(img_bytes) else {
        return false;
    };
    let rgba = dyn_img.to_rgba8();
    let (w, h) = (rgba.width() as usize, rgba.height() as usize);
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        return false;
    }
    // Encode clean PNG and register its EXACT SHA-256 hash BEFORE writing to clipboard
    // so WM_CLIPBOARDUPDATE never echoes the re-encoded PNG back to the phone!
    let mut png_buf = Cursor::new(Vec::new());
    let has_png = rgba.write_to(&mut png_buf, ImageFormat::Png).is_ok();
    let png_bytes = png_buf.into_inner();
    if has_png {
        state.record_remote_clip_hash(crypto::sha256(&png_bytes));
    }

    // Build 32bpp bottom-up CF_DIB for universal Windows app paste compatibility
    let mut dib = Vec::with_capacity(size_of::<BITMAPINFOHEADER>() + w * h * 4);
    let hdr = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: w as i32,
        biHeight: h as i32, // positive = bottom-up
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        biSizeImage: (w * h * 4) as u32,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };
    let hdr_bytes = unsafe {
        std::slice::from_raw_parts(&hdr as *const _ as *const u8, size_of::<BITMAPINFOHEADER>())
    };
    dib.extend_from_slice(hdr_bytes);
    let raw = rgba.as_raw();
    for row in (0..h).rev() {
        let row_slice = &raw[row * w * 4..(row + 1) * w * 4];
        for px in row_slice.as_chunks::<4>().0 {
            dib.push(px[2]); // B
            dib.push(px[1]); // G
            dib.push(px[0]); // R
            dib.push(px[3]); // A
        }
    }

    if !open_clipboard_retry(hwnd) {
        return false;
    }
    unsafe {
        EmptyClipboard();
        let mut ok = false;
        let hdib = alloc_global(&dib);
        if !hdib.is_null() {
            if SetClipboardData(CF_DIB, hdib).is_null() {
                GlobalFree(hdib);
            } else {
                ok = true;
            }
        }
        if has_png && fmt_png != 0 {
            let hpng = alloc_global(&png_bytes);
            if !hpng.is_null() {
                if SetClipboardData(fmt_png, hpng).is_null() {
                    GlobalFree(hpng);
                } else {
                    ok = true;
                }
            }
        }
        CloseClipboard();
        ok
    }
}

fn set_windows_files(hwnd: HWND, paths: &[String]) -> bool {
    if paths.is_empty() || !open_clipboard_retry(hwnd) {
        return false;
    }
    let mut wide_paths: Vec<u16> = Vec::new();
    for p in paths {
        wide_paths.extend(p.encode_utf16());
        wide_paths.push(0);
    }
    wide_paths.push(0); // double NUL terminator

    let df = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        pt: windows_sys::Win32::Foundation::POINT { x: 0, y: 0 },
        fNC: 0,
        fWide: 1,
    };
    let mut buf = Vec::with_capacity(size_of::<DROPFILES>() + wide_paths.len() * 2);
    let df_bytes =
        unsafe { std::slice::from_raw_parts(&df as *const _ as *const u8, size_of::<DROPFILES>()) };
    buf.extend_from_slice(df_bytes);
    let w_bytes = unsafe {
        std::slice::from_raw_parts(wide_paths.as_ptr() as *const u8, wide_paths.len() * 2)
    };
    buf.extend_from_slice(w_bytes);

    unsafe {
        EmptyClipboard();
        let h = alloc_global(&buf);
        let ok = if !h.is_null() {
            if SetClipboardData(CF_HDROP, h).is_null() {
                GlobalFree(h);
                false
            } else {
                true
            }
        } else {
            false
        };
        CloseClipboard();
        ok
    }
}

fn handle_clipboard_update(hwnd: HWND, ctx: &ClipContext) {
    let (sync_enabled, image_enabled) = {
        let c = ctx.state.config.lock().unwrap();
        (c.clipboard_sync_enabled, c.clipboard_image_sync)
    };
    if !sync_enabled {
        return;
    }
    if !open_clipboard_retry(hwnd) {
        return;
    }
    let text = read_clipboard_text();
    let img = if text.is_none() && image_enabled {
        read_clipboard_png(ctx.fmt_png)
    } else {
        None
    };
    unsafe { CloseClipboard() };

    if let Some(t) = text {
        // Normalize CRLF -> LF for consistent cross-platform hashing
        let canonical = t.replace("\r\n", "\n");
        let hash = crypto::sha256(canonical.as_bytes());
        if should_suppress(&ctx.state, &hash) {
            return;
        }
        *ctx.state.last_sent_clip.lock().unwrap() = Some((hash, Instant::now()));
        let mut body = Vec::with_capacity(32 + canonical.len());
        body.extend_from_slice(&hash);
        body.extend_from_slice(canonical.as_bytes());
        let sent = ctx.state.send_to_phone(Message::new(
            Channel::Clipboard,
            op::CLIP_TEXT,
            ctx.state.alloc_req_id(),
            body,
        ));
        if sent {
            ctx.state.clip_tx_count.fetch_add(1, Ordering::Relaxed);
            ctx.state.publish_shm();
            let id = ctx.state.next_clip_id.fetch_add(1, Ordering::Relaxed);
            let preview: String = canonical.chars().take(120).collect();
            ctx.state.record_clip_history(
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
        }
    } else if let Some(png_bytes) = img {
        let hash = crypto::sha256(&png_bytes);
        if should_suppress(&ctx.state, &hash) {
            return;
        }
        *ctx.state.last_sent_clip.lock().unwrap() = Some((hash, Instant::now()));
        let mut body = Vec::with_capacity(32 + png_bytes.len());
        body.extend_from_slice(&hash);
        body.extend_from_slice(&png_bytes);
        let sent = ctx.state.send_to_phone(Message::new(
            Channel::Clipboard,
            op::CLIP_IMAGE,
            ctx.state.alloc_req_id(),
            body,
        ));
        if sent {
            ctx.state.clip_tx_count.fetch_add(1, Ordering::Relaxed);
            ctx.state.publish_shm();
            let id = ctx.state.next_clip_id.fetch_add(1, Ordering::Relaxed);
            ctx.state.record_clip_history(
                ClipHistoryItem {
                    id,
                    direction: "pc_to_phone".into(),
                    kind: "image".into(),
                    preview: format!("[이미지 {} KB]", png_bytes.len() / 1024),
                    full_text: None,
                    size_bytes: png_bytes.len(),
                    sha256_hex: crypto::hex_encode(&hash),
                    timestamp_ms: unix_ms(),
                },
                Some(png_bytes),
            );
        }
    }
}

fn should_suppress(state: &DaemonState, hash: &[u8; 32]) -> bool {
    if state.is_recent_remote_clip(hash, ECHO_SUPPRESS_MS) {
        return true;
    }
    if let Some((sh, at)) = *state.last_sent_clip.lock().unwrap() {
        if &sh == hash && at.elapsed().as_millis() < SELF_DEDUP_MS {
            return true;
        }
    }
    false
}

fn copy_wide_fixed<const N: usize>(dst: &mut [u16; N], s: &str) {
    dst.fill(0);
    for (d, ch) in dst.iter_mut().take(N - 1).zip(s.encode_utf16()) {
        *d = ch;
    }
}

fn show_arrival_toast(
    hwnd: HWND,
    ctx: &mut ClipContext,
    title: &str,
    body: &str,
    saved_path: String,
) {
    ctx.last_notify_path = if saved_path.is_empty() {
        None
    } else {
        Some(saved_path)
    };
    unsafe {
        let mut nid: NOTIFYICONDATAW = zeroed();
        nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        nid.hWnd = hwnd;
        nid.uID = 1;
        nid.uCallbackMessage = WM_APP_TRAY;
        nid.hIcon = LoadIconW(null_mut(), IDI_INFORMATION);
        copy_wide_fixed(&mut nid.szTip, "PhoneBridge");
        copy_wide_fixed(&mut nid.szInfoTitle, title);
        copy_wide_fixed(&mut nid.szInfo, body);
        nid.dwInfoFlags = NIIF_INFO | NIIF_NOSOUND;
        if !ctx.tray_added {
            nid.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_INFO;
            if Shell_NotifyIconW(NIM_ADD, &nid) != 0 {
                ctx.tray_added = true;
            }
        } else {
            nid.uFlags = NIF_INFO;
            Shell_NotifyIconW(NIM_MODIFY, &nid);
        }
    }
}

fn process_commands(hwnd: HWND, ctx: &mut ClipContext) {
    while let Ok(cmd) = ctx.cmd_rx.try_recv() {
        match cmd {
            ClipCommand::SetText { text, sha256 } => {
                ctx.state.record_remote_clip_hash(sha256);
                let _ = set_windows_text(hwnd, &text);
            }
            ClipCommand::SetImage { bytes, sha256 } => {
                ctx.state.record_remote_clip_hash(sha256);
                let _ = set_windows_image(hwnd, ctx.fmt_png, &bytes, &ctx.state);
            }
            ClipCommand::SetFiles { paths } => {
                let _ = set_windows_files(hwnd, &paths);
            }
            ClipCommand::NotifyReceived {
                title,
                body,
                saved_path,
            } => {
                show_arrival_toast(hwnd, ctx, &title, &body, saved_path);
            }
        }
    }
}

unsafe extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let ctx_ptr = CTX_PTR.load(Ordering::Acquire);
    match msg {
        WM_CLIPBOARDUPDATE => {
            if !ctx_ptr.is_null() {
                handle_clipboard_update(hwnd, &*ctx_ptr);
            }
            0
        }
        WM_APP_CLIP_CMD => {
            if !ctx_ptr.is_null() {
                process_commands(hwnd, &mut *ctx_ptr);
            }
            0
        }
        WM_APP_TRAY => {
            if lp as usize == NIN_BALLOONUSERCLICK && !ctx_ptr.is_null() {
                if let Some(p) = (*ctx_ptr).last_notify_path.clone() {
                    use std::os::windows::process::CommandExt;
                    let _ = std::process::Command::new("explorer.exe")
                        .raw_arg(format!("/select,\"{p}\""))
                        .creation_flags(0x0800_0000)
                        .spawn();
                }
            }
            0
        }
        WM_POWERBROADCAST => {
            if !ctx_ptr.is_null() {
                let ctx = &*ctx_ptr;
                ctx.state.publish_shm();
            }
            1
        }
        WM_CLOSE => {
            if !ctx_ptr.is_null() {
                let ctx = &mut *ctx_ptr;
                if ctx.tray_added {
                    let mut nid: NOTIFYICONDATAW = zeroed();
                    nid.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
                    nid.hWnd = hwnd;
                    nid.uID = 1;
                    Shell_NotifyIconW(NIM_DELETE, &nid);
                    ctx.tray_added = false;
                }
                ctx.state.shutdown_all.store(true, Ordering::SeqCst);
                ctx.state.publish_shm();
            }
            RemoveClipboardFormatListener(hwnd);
            DestroyWindow(hwnd);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

/// Runs the Win32 clipboard listener & daemon control message loop on the current thread.
pub fn run_message_loop(state: Arc<DaemonState>) {
    let (tx, rx) = mpsc::channel();
    *state.clip_cmd_tx.lock().unwrap() = Some(tx);

    unsafe {
        let hinst = GetModuleHandleW(null());
        let cls_name = wide("PhoneBridgeDaemonCtl");
        let mut wc: WNDCLASSW = zeroed();
        wc.lpfnWndProc = Some(wnd_proc);
        wc.hInstance = hinst;
        wc.lpszClassName = cls_name.as_ptr();
        RegisterClassW(&wc);

        let title = wide("PhoneBridgeDaemon");
        // Hidden top-level WS_POPUP window so WM_POWERBROADCAST (sleep/wake) and FindWindowW(--quit) both work.
        let hwnd = CreateWindowExW(
            0,
            cls_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            hinst,
            null(),
        );
        if hwnd.is_null() {
            return;
        }
        state.clip_hwnd.store(hwnd as u64, Ordering::Release);
        let png_name = wide("PNG");
        let fmt_png = RegisterClipboardFormatW(png_name.as_ptr());

        let mut ctx = Box::new(ClipContext {
            state: state.clone(),
            cmd_rx: rx,
            fmt_png,
            tray_added: false,
            last_notify_path: None,
        });
        CTX_PTR.store(&mut *ctx, Ordering::Release);

        AddClipboardFormatListener(hwnd);

        let mut msg: MSG = zeroed();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            DispatchMessageW(&msg);
        }

        CTX_PTR.store(null_mut(), Ordering::Release);
        state.clip_hwnd.store(0, Ordering::Release);
    }
}
