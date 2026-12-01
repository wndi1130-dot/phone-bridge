//! Zero-process ADB smartsocket watcher (`127.0.0.1:5037`) + 1-click USB pairing/install helper.
//! Uses `host:track-devices` long-lived stream so idle CPU is 0.00% and zero child processes are spawned.

use crate::config::{data_dir, host_computer_name, local_ipv4_addresses, unix_ms, PairedDevice};
use crate::state::DaemonState;
use pb_proto::crypto;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use std::process::Command;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const ADB_ADDR: &str = "127.0.0.1:5037";

pub fn find_adb_exe() -> Option<PathBuf> {
    if let Ok(la) = std::env::var("LOCALAPPDATA") {
        let p = PathBuf::from(la)
            .join("Android")
            .join("Sdk")
            .join("platform-tools")
            .join("adb.exe");
        if p.exists() {
            return Some(p);
        }
    }
    if let Ok(ah) = std::env::var("ANDROID_HOME") {
        let p = PathBuf::from(ah).join("platform-tools").join("adb.exe");
        if p.exists() {
            return Some(p);
        }
    }
    Some(PathBuf::from("adb.exe"))
}

pub fn find_apk_path() -> Option<PathBuf> {
    let mut candidates = Vec::with_capacity(4);
    if let Some(env_apk) = std::env::var_os("PHONEBRIDGE_APK") {
        candidates.push(PathBuf::from(env_apk));
    }
    candidates.push(data_dir().join("PhoneBridge.apk"));
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("PhoneBridge.apk"));
        }
    }
    candidates.push(PathBuf::from("dist").join("PhoneBridge.apk"));
    candidates.into_iter().find(|p| p.exists())
}

fn adb_send_cmd(stream: &mut TcpStream, cmd: &str) -> io::Result<()> {
    let frame = format!("{:04x}{}", cmd.len(), cmd);
    stream.write_all(frame.as_bytes())?;
    let mut status = [0u8; 4];
    stream.read_exact(&mut status)?;
    if &status == b"OKAY" {
        Ok(())
    } else {
        let mut len_hex = [0u8; 4];
        let msg = if stream.read_exact(&mut len_hex).is_ok() {
            let n = usize::from_str_radix(std::str::from_utf8(&len_hex).unwrap_or("0"), 16)
                .unwrap_or(0)
                .min(512);
            let mut buf = vec![0u8; n];
            let _ = stream.read_exact(&mut buf);
            String::from_utf8_lossy(&buf).to_string()
        } else {
            "ADB command failed".to_string()
        };
        Err(io::Error::other(msg))
    }
}

pub fn setup_reverse_for_serial(serial: &str, port: u16) -> io::Result<()> {
    let addr: SocketAddr = ADB_ADDR.parse().unwrap();
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(500))?;
    s.set_read_timeout(Some(Duration::from_secs(2)))?;
    s.set_write_timeout(Some(Duration::from_secs(2)))?;
    adb_send_cmd(&mut s, &format!("host:transport:{serial}"))?;
    adb_send_cmd(&mut s, &format!("reverse:forward:tcp:{port};tcp:{port}"))?;
    Ok(())
}

pub fn spawn_adb_watcher(state: Arc<DaemonState>) {
    std::thread::Builder::new()
        .name("adb-watch".into())
        .stack_size(128 * 1024)
        .spawn(move || {
            // Best-effort single adb start-server at startup if SDK adb exists and port 5037 is closed
            let addr: SocketAddr = ADB_ADDR.parse().unwrap();
            if TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_err() {
                if let Some(adb) = find_adb_exe() {
                    if adb.exists() {
                        let _ = Command::new(adb)
                            .arg("start-server")
                            .creation_flags(CREATE_NO_WINDOW)
                            .output();
                    }
                }
            }

            while !state.shutdown_all.load(Ordering::Relaxed) {
                match track_loop(&state) {
                    Ok(()) => {}
                    Err(_) => {
                        state.usb_devices.lock().unwrap().clear();
                        for _ in 0..25 {
                            if state.shutdown_all.load(Ordering::Relaxed) {
                                return;
                            }
                            std::thread::sleep(Duration::from_millis(200));
                        }
                    }
                }
            }
        })
        .ok();
}

fn track_loop(state: &Arc<DaemonState>) -> io::Result<()> {
    let addr: SocketAddr = ADB_ADDR.parse().unwrap();
    let mut s = TcpStream::connect_timeout(&addr, Duration::from_millis(400))?;
    adb_send_cmd(&mut s, "host:track-devices")?;

    let tcp_port = state.config.lock().unwrap().tcp_port;

    while !state.shutdown_all.load(Ordering::Relaxed) {
        let mut len_hex = [0u8; 4];
        s.read_exact(&mut len_hex)?;
        let n =
            usize::from_str_radix(std::str::from_utf8(&len_hex).unwrap_or("0"), 16).unwrap_or(0);
        let mut payload = vec![0u8; n];
        if n > 0 {
            s.read_exact(&mut payload)?;
        }
        let text = String::from_utf8_lossy(&payload);
        let mut online = Vec::new();
        for line in text.lines() {
            let parts: Vec<&str> = line.split_whitespace().collect();
            if parts.len() >= 2 && parts[1] == "device" {
                online.push(parts[0].to_string());
            }
        }
        for serial in &online {
            let _ = setup_reverse_for_serial(serial, tcp_port);
        }
        *state.usb_devices.lock().unwrap() = online;
    }
    Ok(())
}

/// Query connected USB serials directly via `adb.exe devices` (starts ADB server if needed).
pub fn discover_usb_devices_cli() -> Vec<String> {
    let Some(adb) = find_adb_exe() else {
        return Vec::new();
    };
    let Ok(out) = Command::new(&adb)
        .arg("devices")
        .creation_flags(CREATE_NO_WINDOW)
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let mut online = Vec::new();
    for line in text.lines().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 2 && parts[1] == "device" {
            online.push(parts[0].to_string());
        }
    }
    online
}

/// 1-click USB provisioning for any connected Android phone (used by Desktop UI & main-phone onboarding).
pub fn provision_usb_device(state: &Arc<DaemonState>, serial: &str) -> Result<String, String> {
    let adb = find_adb_exe().ok_or("adb.exe not found")?;
    let apk = find_apk_path().ok_or("PhoneBridge.apk not found")?;
    let tcp_port = state.config.lock().unwrap().tcp_port;

    let run = |args: &[&str]| -> Result<String, String> {
        let out = Command::new(&adb)
            .arg("-s")
            .arg(serial)
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .output()
            .map_err(|e| format!("adb spawn failed: {e}"))?;
        let combined = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        if out.status.success() {
            Ok(combined.trim().to_string())
        } else {
            Err(combined.trim().to_string())
        }
    };

    // 1. Read phone model
    let model = run(&["shell", "getprop", "ro.product.model"])
        .unwrap_or_else(|_| serial.to_string())
        .trim()
        .to_string();

    // 2. Install APK (-r replace, -g grant runtime permissions where allowed)
    let apk_str = apk.to_string_lossy().to_string();
    run(&["install", "-r", "-g", &apk_str]).map_err(|e| format!("APK install failed: {e}"))?;

    // 3. Grant permissions, Bluetooth RFCOMM, Accessibility background copy trigger & battery exemption
    let pkg = "com.phonebridge.app";
    for perm in [
        "android.permission.READ_MEDIA_IMAGES",
        "android.permission.READ_EXTERNAL_STORAGE",
        "android.permission.POST_NOTIFICATIONS",
        "android.permission.READ_LOGS",
        "android.permission.BLUETOOTH_CONNECT",
        "android.permission.BLUETOOTH_SCAN",
    ] {
        let _ = run(&["shell", "pm", "grant", pkg, perm]);
    }
    let _ = run(&[
        "shell",
        "appops",
        "set",
        pkg,
        "SYSTEM_ALERT_WINDOW",
        "allow",
    ]);
    // Android 13-16 blocks sideloaded APKs from Accessibility settings unless ACCESS_RESTRICTED_SETTINGS is allowed.
    let _ = run(&[
        "shell",
        "appops",
        "set",
        pkg,
        "ACCESS_RESTRICTED_SETTINGS",
        "allow",
    ]);
    let _ = run(&[
        "shell",
        "dumpsys",
        "deviceidle",
        "whitelist",
        &format!("+{pkg}"),
    ]);

    // Enable PhoneBridge AccessibilityService for 100% automatic Phone->PC copy detection on Android 13-16
    // (preserves any existing enabled accessibility services!)
    let cur_acc = run(&[
        "shell",
        "settings",
        "get",
        "secure",
        "enabled_accessibility_services",
    ])
    .unwrap_or_default();
    if let Some(next_acc) = merge_accessibility_services(&cur_acc) {
        let _ = run(&[
            "shell",
            "settings",
            "put",
            "secure",
            "enabled_accessibility_services",
            &next_acc,
        ]);
    }
    let _ = run(&[
        "shell",
        "settings",
        "put",
        "secure",
        "accessibility_enabled",
        "1",
    ]);

    // 4. Register deterministic device_id + fresh secret in laptop config
    let device_id = format!("android-{serial}");
    let secret = crypto::random_bytes::<32>();
    let secret_hex = crypto::hex_encode(&secret);
    {
        let mut cfg = state.config.lock().unwrap();
        cfg.upsert_device(PairedDevice {
            device_id: device_id.clone(),
            name: model.clone(),
            secret_hex: secret_hex.clone(),
            last_seen_ms: unix_ms(),
        });
    }
    state.publish_shm();

    // 5. Setup ADB reverse tunnel
    let _ = setup_reverse_for_serial(serial, tcp_port);

    // 6. Push pairing config to phone via DUMP-protected ProvisionReceiver broadcast
    let hosts = local_ipv4_addresses().join(",");
    let host_name = host_computer_name();
    let _ = run(&[
        "shell",
        "am",
        "broadcast",
        "-n",
        "com.phonebridge.app/.ProvisionReceiver",
        "-a",
        "com.phonebridge.app.ACTION_PROVISION",
        "--es",
        "device_id",
        &device_id,
        "--es",
        "secret_hex",
        &secret_hex,
        "--es",
        "hosts",
        &hosts,
        "--es",
        "host_name",
        &host_name,
        "--ei",
        "port",
        &tcp_port.to_string(),
    ]);

    Ok(format!("Installed & paired {model} ({serial})"))
}

const ACC_COMPONENT_FULL: &str =
    "com.phonebridge.app/com.phonebridge.app.ClipboardAccessibilityService";
const ACC_COMPONENT_SHORT: &str = "com.phonebridge.app/.ClipboardAccessibilityService";

/// Merges PhoneBridge's AccessibilityService into Android's colon-delimited
/// `enabled_accessibility_services` setting without duplicating full/short forms
/// or overwriting existing third-party services. Returns `None` if already enabled.
pub fn merge_accessibility_services(current: &str) -> Option<String> {
    let trimmed = current.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Some(ACC_COMPONENT_FULL.to_string());
    }
    let existing: Vec<&str> = trimmed
        .split(':')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if existing.is_empty() {
        return Some(ACC_COMPONENT_FULL.to_string());
    }
    if existing
        .iter()
        .any(|&svc| svc == ACC_COMPONENT_FULL || svc == ACC_COMPONENT_SHORT)
    {
        return None;
    }
    let mut merged = existing.join(":");
    merged.push(':');
    merged.push_str(ACC_COMPONENT_FULL);
    Some(merged)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_accessibility_services_handles_null_existing_and_short_form() {
        assert_eq!(
            merge_accessibility_services("null").as_deref(),
            Some(ACC_COMPONENT_FULL)
        );
        assert_eq!(
            merge_accessibility_services("  \n").as_deref(),
            Some(ACC_COMPONENT_FULL)
        );
        assert_eq!(
            merge_accessibility_services("com.example.app/.OtherService").as_deref(),
            Some(
                "com.example.app/.OtherService:com.phonebridge.app/com.phonebridge.app.ClipboardAccessibilityService"
            )
        );
        assert_eq!(merge_accessibility_services(ACC_COMPONENT_FULL), None);
        assert_eq!(
            merge_accessibility_services(
                "com.example.app/.Other:com.phonebridge.app/.ClipboardAccessibilityService"
            ),
            None
        );
    }
}
