//! Crisp, double-buffered 32bpp DIB 2D canvas + GDI text renderer for PhoneBridge.exe.

use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::RECT;
use windows_sys::Win32::Graphics::Gdi::*;

#[derive(Clone, Copy, Debug, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && px < self.x + self.w && py >= self.y && py < self.y + self.h
    }
}

pub struct DecodedThumb {
    pub w: u32,
    pub h: u32,
    /// BGRA pixels (top-down)
    pub bgra: Vec<u32>,
}

impl DecodedThumb {
    pub fn from_jpeg(bytes: &[u8], target: u32) -> Option<Self> {
        let img = image::load_from_memory(bytes).ok()?;
        let cropped = img.resize_to_fill(target, target, image::imageops::FilterType::Triangle);
        let rgba = cropped.to_rgba8();
        let (w, h) = (rgba.width(), rgba.height());
        let mut bgra = Vec::with_capacity((w * h) as usize);
        for px in rgba.as_raw().as_chunks::<4>().0 {
            bgra.push(0xFF00_0000 | (px[0] as u32) << 16 | (px[1] as u32) << 8 | px[2] as u32);
        }
        Some(Self { w, h, bgra })
    }
}

pub struct Canvas {
    pub dc: HDC,
    bmp: HBITMAP,
    old: HGDIOBJ,
    old_font: HGDIOBJ,
    bits: *mut u32,
    pub w: i32,
    pub h: i32,
    pub scale: f32,
    pub f_title: HFONT,
    pub f_body: HFONT,
    pub f_bold: HFONT,
    pub f_small: HFONT,
    pub f_big_code: HFONT,
}

fn make_font(px: i32, weight: i32, name: &str) -> HFONT {
    let mut lf: LOGFONTW = unsafe { zeroed() };
    lf.lfHeight = -px;
    lf.lfWeight = weight;
    lf.lfQuality = CLEARTYPE_QUALITY as _;
    for (dst, ch) in lf.lfFaceName.iter_mut().zip(name.encode_utf16()) {
        *dst = ch;
    }
    unsafe { CreateFontIndirectW(&lf) }
}

impl Canvas {
    pub fn new(w: i32, h: i32, dpi: u32) -> Self {
        let w = w.max(1);
        let h = h.max(1);
        let scale = dpi as f32 / 96.0;
        let sp = |v: f32| (v * scale).round() as i32;
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let mut bi: BITMAPINFO = zeroed();
            bi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bi.bmiHeader.biWidth = w;
            bi.bmiHeader.biHeight = -h;
            bi.bmiHeader.biPlanes = 1;
            bi.bmiHeader.biBitCount = 32;
            let mut bits = null_mut();
            let bmp = CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            assert!(!bmp.is_null() && !bits.is_null(), "CreateDIBSection failed");
            let old = SelectObject(dc, bmp);
            let f_body = make_font(sp(13.0), FW_NORMAL as i32, "Malgun Gothic");
            let old_font = SelectObject(dc, f_body);
            SetBkMode(dc, TRANSPARENT as _);
            Self {
                dc,
                bmp,
                old,
                old_font,
                bits: bits as *mut u32,
                w,
                h,
                scale,
                f_title: make_font(sp(17.0), FW_SEMIBOLD as i32, "Malgun Gothic"),
                f_body,
                f_bold: make_font(sp(13.0), FW_SEMIBOLD as i32, "Malgun Gothic"),
                f_small: make_font(sp(11.5), FW_NORMAL as i32, "Malgun Gothic"),
                f_big_code: make_font(sp(28.0), FW_BOLD as i32, "Consolas"),
            }
        }
    }

    pub fn s(&self, v: f32) -> i32 {
        (v * self.scale).round() as i32
    }

    pub fn pixels(&mut self) -> &mut [u32] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h) as usize) }
    }

    pub fn clear(&mut self, rgb: u32) {
        self.pixels().fill(0xFF00_0000 | rgb);
    }

    pub fn fill_rect(&mut self, r: Rect, rgb: u32) {
        let x0 = r.x.max(0);
        let y0 = r.y.max(0);
        let x1 = (r.x + r.w).min(self.w);
        let y1 = (r.y + r.h).min(self.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let col = 0xFF00_0000 | rgb;
        let w = self.w;
        let px = self.pixels();
        for y in y0..y1 {
            let row = (y * w) as usize;
            px[row + x0 as usize..row + x1 as usize].fill(col);
        }
    }

    pub fn fill_rect_alpha(&mut self, r: Rect, rgb: u32, alpha: u8) {
        let x0 = r.x.max(0);
        let y0 = r.y.max(0);
        let x1 = (r.x + r.w).min(self.w);
        let y1 = (r.y + r.h).min(self.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let a = alpha as u32;
        let inv = 255 - a;
        let (sr, sg, sb) = (rgb >> 16 & 0xFF, rgb >> 8 & 0xFF, rgb & 0xFF);
        let w = self.w;
        let px = self.pixels();
        for y in y0..y1 {
            let row = (y * w) as usize;
            for p in &mut px[row + x0 as usize..row + x1 as usize] {
                let dr = *p >> 16 & 0xFF;
                let dg = *p >> 8 & 0xFF;
                let db = *p & 0xFF;
                let rr = (dr * inv + sr * a) / 255;
                let rg = (dg * inv + sg * a) / 255;
                let rb = (db * inv + sb * a) / 255;
                *p = 0xFF00_0000 | rr << 16 | rg << 8 | rb;
            }
        }
    }

    pub fn fill_round_rect(&mut self, r: Rect, radius: f32, rgb: u32, border: Option<(u32, f32)>) {
        if r.w <= 0 || r.h <= 0 {
            return;
        }
        let rad = radius.min(r.w as f32 * 0.5).min(r.h as f32 * 0.5);
        let x0 = r.x.max(0);
        let y0 = r.y.max(0);
        let x1 = (r.x + r.w).min(self.w);
        let y1 = (r.y + r.h).min(self.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let cx = r.x as f32 + r.w as f32 * 0.5;
        let cy = r.y as f32 + r.h as f32 * 0.5;
        let hx = r.w as f32 * 0.5 - rad;
        let hy = r.h as f32 * 0.5 - rad;

        let (fr, fg, fb) = (
            (rgb >> 16 & 0xFF) as f32,
            (rgb >> 8 & 0xFF) as f32,
            (rgb & 0xFF) as f32,
        );
        let (br, bg, bb, bw) = match border {
            Some((bc, t)) => (
                (bc >> 16 & 0xFF) as f32,
                (bc >> 8 & 0xFF) as f32,
                (bc & 0xFF) as f32,
                t,
            ),
            None => (0.0, 0.0, 0.0, 0.0),
        };
        let w = self.w;
        let px = self.pixels();
        for y in y0..y1 {
            let fy = y as f32 + 0.5;
            let dy = (fy - cy).abs() - hy;
            let row = (y * w) as usize;
            for x in x0..x1 {
                let fx = x as f32 + 0.5;
                let dx = (fx - cx).abs() - hx;
                let d = dx.max(0.0).hypot(dy.max(0.0)) + dx.max(dy).min(0.0) - rad;
                if d > 0.75 {
                    continue;
                }
                let outer_cov = (0.5 - d).clamp(0.0, 1.0);
                let (cr, cg, cb) = if bw > 0.0 && d > -bw - 0.5 {
                    let b_mix = (d + bw + 0.5).clamp(0.0, 1.0);
                    (
                        fr * (1.0 - b_mix) + br * b_mix,
                        fg * (1.0 - b_mix) + bg * b_mix,
                        fb * (1.0 - b_mix) + bb * b_mix,
                    )
                } else {
                    (fr, fg, fb)
                };
                let dst = &mut px[row + x as usize];
                if outer_cov >= 0.999 {
                    *dst = 0xFF00_0000 | (cr as u32) << 16 | (cg as u32) << 8 | (cb as u32);
                } else {
                    let keep = 1.0 - outer_cov;
                    let rr = ((*dst >> 16 & 0xFF) as f32 * keep + cr * outer_cov) as u32;
                    let rg = ((*dst >> 8 & 0xFF) as f32 * keep + cg * outer_cov) as u32;
                    let rb = ((*dst & 0xFF) as f32 * keep + cb * outer_cov) as u32;
                    *dst = 0xFF00_0000 | rr << 16 | rg << 8 | rb;
                }
            }
        }
    }

    pub fn draw_circle(&mut self, cx: f32, cy: f32, r: f32, rgb: u32) {
        let x0 = ((cx - r - 1.0).floor() as i32).max(0);
        let y0 = ((cy - r - 1.0).floor() as i32).max(0);
        let x1 = ((cx + r + 1.0).ceil() as i32).min(self.w);
        let y1 = ((cy + r + 1.0).ceil() as i32).min(self.h);
        let (cr, cg, cb) = (
            (rgb >> 16 & 0xFF) as f32,
            (rgb >> 8 & 0xFF) as f32,
            (rgb & 0xFF) as f32,
        );
        let w = self.w;
        let px = self.pixels();
        for y in y0..y1 {
            let row = (y * w) as usize;
            for x in x0..x1 {
                let d = (x as f32 + 0.5 - cx).hypot(y as f32 + 0.5 - cy);
                let cov = (r + 0.5 - d).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let p = &mut px[row + x as usize];
                let keep = 1.0 - cov;
                let rr = ((*p >> 16 & 0xFF) as f32 * keep + cr * cov) as u32;
                let rg = ((*p >> 8 & 0xFF) as f32 * keep + cg * cov) as u32;
                let rb = ((*p & 0xFF) as f32 * keep + cb * cov) as u32;
                *p = 0xFF00_0000 | rr << 16 | rg << 8 | rb;
            }
        }
    }

    pub fn blit_thumb(&mut self, thumb: &DecodedThumb, r: Rect, clip_top: i32, clip_bottom: i32) {
        if r.w <= 0 || r.h <= 0 || thumb.w == 0 || thumb.h == 0 {
            return;
        }
        let x0 = r.x.max(0);
        let y0 = r.y.max(clip_top).max(0);
        let x1 = (r.x + r.w).min(self.w);
        let y1 = (r.y + r.h).min(clip_bottom).min(self.h);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let w = self.w;
        let px = self.pixels();
        let tw = thumb.w as i32;
        let th = thumb.h as i32;
        for y in y0..y1 {
            let sy = (((y - r.y) * th) / r.h).clamp(0, th - 1) as usize;
            let dst_row = (y * w) as usize;
            let src_row = sy * (thumb.w as usize);
            for x in x0..x1 {
                let sx = (((x - r.x) * tw) / r.w).clamp(0, tw - 1) as usize;
                px[dst_row + x as usize] = thumb.bgra[src_row + sx];
            }
        }
    }

    pub fn draw_text(&self, text: &str, r: Rect, font: HFONT, rgb: u32, flags: u32) {
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut wr = RECT {
            left: r.x,
            top: r.y,
            right: r.x + r.w,
            bottom: r.y + r.h,
        };
        // Win32 COLORREF is 0x00BBGGRR
        let colorref = ((rgb & 0xFF) << 16) | (rgb & 0xFF00) | ((rgb >> 16) & 0xFF);
        unsafe {
            SelectObject(self.dc, font);
            SetTextColor(self.dc, colorref);
            DrawTextW(
                self.dc,
                wide.as_ptr() as *mut u16,
                wide.len() as i32,
                &mut wr,
                flags | DT_NOPREFIX,
            );
            GdiFlush();
        }
    }

    pub fn draw_qr(&mut self, payload: &str, box_rect: Rect) {
        let Ok(code) = qrcode::QrCode::new(payload.as_bytes()) else {
            return;
        };
        self.fill_round_rect(box_rect, self.s(10.0) as f32, 0xFFFFFF, None);
        let n = code.width() as i32;
        let quiet = 3;
        let total = n + quiet * 2;
        let side = box_rect.w.min(box_rect.h);
        let cell = (side / total).max(2);
        let drawn = cell * total;
        let ox = box_rect.x + (box_rect.w - drawn) / 2;
        let oy = box_rect.y + (box_rect.h - drawn) / 2;
        for y in 0..n {
            for x in 0..n {
                if code[(x as usize, y as usize)] == qrcode::Color::Dark {
                    self.fill_rect(
                        Rect::new(ox + (x + quiet) * cell, oy + (y + quiet) * cell, cell, cell),
                        0x111318,
                    );
                }
            }
        }
    }

    pub fn present(&self, target_dc: HDC) {
        unsafe {
            BitBlt(target_dc, 0, 0, self.w, self.h, self.dc, 0, 0, SRCCOPY);
        }
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old_font);
            SelectObject(self.dc, self.old);
            DeleteObject(self.bmp);
            DeleteObject(self.f_title);
            DeleteObject(self.f_body);
            DeleteObject(self.f_bold);
            DeleteObject(self.f_small);
            DeleteObject(self.f_big_code);
            DeleteDC(self.dc);
        }
    }
}
