use std::fs;
use std::path::Path;

/// Generate a crisp 32x32 32bpp RGBA ICO icon (rounded dark-blue tile with sleek white phone + green dot).
fn ensure_icon(path: &Path) {
    let w = 32usize;
    let h = 32usize;
    let mut pixels = vec![0u8; w * h * 4]; // BGRA bottom-up

    for y in 0..h {
        for x in 0..w {
            let fx = x as f32 + 0.5;
            let fy = y as f32 + 0.5;
            // Rounded square background (r=7)
            let dx = (fx - 16.0).abs() - 9.0;
            let dy = (fy - 16.0).abs() - 9.0;
            let dist = (dx.max(0.0).hypot(dy.max(0.0))) + dx.max(dy).min(0.0) - 6.0;
            let bg_a = (0.5 - dist).clamp(0.0, 1.0);
            if bg_a <= 0.0 {
                continue;
            }
            // Gradient dark slate-blue -> electric blue
            let t = fy / 32.0;
            let mut r = 24.0 * (1.0 - t) + 37.0 * t;
            let mut g = 38.0 * (1.0 - t) + 99.0 * t;
            let mut b = 66.0 * (1.0 - t) + 235.0 * t;

            // Smartphone silhouette centered at (15, 16), size 12x20
            let pdx = (fx - 14.5).abs() - 4.2;
            let pdy = (fy - 16.0).abs() - 8.2;
            let pdist = (pdx.max(0.0).hypot(pdy.max(0.0))) + pdx.max(pdy).min(0.0) - 2.0;
            if pdist < 0.5 && pdist > -1.8 {
                let cov = ((0.5 - pdist).min(pdist + 1.8)).clamp(0.0, 1.0);
                r = r * (1.0 - cov) + 245.0 * cov;
                g = g * (1.0 - cov) + 248.0 * cov;
                b = b * (1.0 - cov) + 255.0 * cov;
            }
            // Emerald connection dot at bottom-right of phone (22, 22)
            let cd = ((fx - 22.0).hypot(fy - 22.0)) - 3.6;
            if cd < 0.5 {
                let cov = (0.5 - cd).clamp(0.0, 1.0);
                r = r * (1.0 - cov) + 76.0 * cov;
                g = g * (1.0 - cov) + 214.0 * cov;
                b = b * (1.0 - cov) + 138.0 * cov;
            }

            let dst_y = h - 1 - y; // ICO DIB is bottom-up
            let idx = (dst_y * w + x) * 4;
            pixels[idx] = b.clamp(0.0, 255.0) as u8;
            pixels[idx + 1] = g.clamp(0.0, 255.0) as u8;
            pixels[idx + 2] = r.clamp(0.0, 255.0) as u8;
            pixels[idx + 3] = (bg_a * 255.0) as u8;
        }
    }

    let and_mask = vec![0u8; (w / 8) * h];
    let dib_size = 40 + pixels.len() + and_mask.len();
    let mut ico = Vec::with_capacity(6 + 16 + dib_size);
    // ICONDIR
    ico.extend_from_slice(&[0, 0, 1, 0, 1, 0]);
    // ICONDIRENTRY
    ico.push(w as u8);
    ico.push(h as u8);
    ico.push(0);
    ico.push(0);
    ico.extend_from_slice(&1u16.to_le_bytes());
    ico.extend_from_slice(&32u16.to_le_bytes());
    ico.extend_from_slice(&(dib_size as u32).to_le_bytes());
    ico.extend_from_slice(&(22u32).to_le_bytes());
    // BITMAPINFOHEADER
    ico.extend_from_slice(&40u32.to_le_bytes());
    ico.extend_from_slice(&(w as i32).to_le_bytes());
    ico.extend_from_slice(&((h * 2) as i32).to_le_bytes());
    ico.extend_from_slice(&1u16.to_le_bytes());
    ico.extend_from_slice(&32u16.to_le_bytes());
    ico.extend_from_slice(&0u32.to_le_bytes());
    ico.extend_from_slice(&(pixels.len() as u32).to_le_bytes());
    ico.extend_from_slice(&[0u8; 16]);
    ico.extend_from_slice(&pixels);
    ico.extend_from_slice(&and_mask);

    let _ = fs::write(path, ico);
}

fn main() {
    let out = std::env::var("OUT_DIR").unwrap();
    let ico_path = Path::new("app.ico");
    if !ico_path.exists() {
        ensure_icon(ico_path);
    }

    let target_env = std::env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_env == "gnu" {
        let obj = format!("{out}/ui-res.o");
        if let Ok(status) = std::process::Command::new("windres")
            .args(["app.rc", "-O", "coff", "-o", &obj])
            .status()
        {
            if status.success() {
                println!("cargo:rustc-link-arg-bins={obj}");
            }
        }
    } else if target_env == "msvc" {
        let res = format!("{out}/ui-res.res");
        if let Ok(status) = std::process::Command::new("rc.exe")
            .args(["/nologo", "/fo", &res, "app.rc"])
            .status()
        {
            if status.success() {
                println!("cargo:rustc-link-arg-bins={res}");
            }
        }
    }
    println!("cargo:rerun-if-changed=app.rc");
    println!("cargo:rerun-if-changed=app.manifest");
}
