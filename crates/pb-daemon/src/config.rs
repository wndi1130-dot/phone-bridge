use pb_proto::crypto;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

pub fn unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Monotonic boot tick in milliseconds (`GetTickCount64`), immune to NTP/wall-clock jumps.
pub fn monotonic_ms() -> u64 {
    unsafe { windows_sys::Win32::System::SystemInformation::GetTickCount64() }
}

pub fn data_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("PhoneBridge");
    let _ = fs::create_dir_all(&dir);
    dir
}

pub fn default_save_dir() -> PathBuf {
    let base = std::env::var_os("USERPROFILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    let dir = base.join("Pictures").join("PhoneBridge");
    let _ = fs::create_dir_all(&dir);
    dir
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PairedDevice {
    pub device_id: String,
    pub name: String,
    pub secret_hex: String,
    pub last_seen_ms: u64,
}

impl PairedDevice {
    pub fn secret_bytes(&self) -> Option<[u8; 32]> {
        let v = crypto::hex_decode(&self.secret_hex)?;
        if v.len() != 32 {
            return None;
        }
        let mut arr = [0u8; 32];
        arr.copy_from_slice(&v);
        Some(arr)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Config {
    pub tcp_port: u16,
    pub ui_port: u16,
    pub save_dir: String,
    pub clipboard_sync_enabled: bool,
    pub clipboard_image_sync: bool,
    pub auto_copy_received_photo: bool,
    #[serde(default)]
    pub active_device_id: Option<String>,
    pub devices: Vec<PairedDevice>,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            tcp_port: pb_proto::DEFAULT_TCP_PORT,
            ui_port: pb_proto::DEFAULT_UI_PORT,
            save_dir: default_save_dir().to_string_lossy().to_string(),
            clipboard_sync_enabled: true,
            clipboard_image_sync: true,
            auto_copy_received_photo: false,
            active_device_id: None,
            devices: Vec::new(),
        }
    }
}

impl Config {
    pub fn config_path() -> PathBuf {
        data_dir().join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(text) = fs::read_to_string(&path) {
            if let Ok(mut cfg) = serde_json::from_str::<Config>(&text) {
                if cfg.save_dir.is_empty() {
                    cfg.save_dir = default_save_dir().to_string_lossy().to_string();
                }
                let _ = fs::create_dir_all(&cfg.save_dir);
                return cfg;
            }
        }
        let cfg = Config::default();
        let _ = cfg.save();
        cfg
    }

    pub fn save(&self) -> std::io::Result<()> {
        let path = Self::config_path();
        let tmp = data_dir().join("config.json.tmp");
        let text = serde_json::to_string_pretty(self).unwrap_or_default();
        fs::write(&tmp, text)?;
        fs::rename(&tmp, &path).or_else(|_| {
            let _ = fs::remove_file(&path);
            fs::rename(&tmp, &path)
        })
    }

    pub fn find_device(&self, device_id: &str) -> Option<PairedDevice> {
        self.devices
            .iter()
            .find(|d| d.device_id == device_id)
            .cloned()
    }

    pub fn upsert_device(&mut self, dev: PairedDevice) {
        self.active_device_id = Some(dev.device_id.clone());
        if let Some(existing) = self
            .devices
            .iter_mut()
            .find(|d| d.device_id == dev.device_id)
        {
            *existing = dev;
        } else {
            self.devices.push(dev);
        }
        let _ = self.save();
    }
}

pub fn load_or_create_api_token() -> String {
    let path = data_dir().join("api.token");
    if let Ok(s) = fs::read_to_string(&path) {
        let t = s.trim();
        if t.len() >= 32 {
            return t.to_string();
        }
    }
    let tok = crypto::hex_encode(&crypto::random_bytes::<32>());
    let _ = fs::write(&path, &tok);
    tok
}

#[derive(Clone, Debug)]
pub struct ActivePairing {
    pub code: String,
    pub expires_at: Instant,
    pub expires_unix_ms: u64,
    pub failed_attempts: u32,
}

impl ActivePairing {
    pub fn generate(ttl_secs: u64) -> Self {
        let r = crypto::random_bytes::<4>();
        let val = u32::from_be_bytes(r) % 1_000_000;
        let code = format!("{val:06}");
        Self {
            code,
            expires_at: Instant::now() + std::time::Duration::from_secs(ttl_secs),
            expires_unix_ms: unix_ms() + ttl_secs * 1000,
            failed_attempts: 0,
        }
    }

    pub fn is_valid(&self) -> bool {
        self.failed_attempts < 5 && Instant::now() < self.expires_at
    }
}

pub fn host_computer_name() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "Windows-PC".to_string())
}

/// Returns true if `ip` falls inside RFC 6598 CGNAT space (used by Tailscale overlay interfaces).
pub fn is_tailscale_cgnat(ip: std::net::Ipv4Addr) -> bool {
    let o = ip.octets();
    o[0] == 100 && (o[1] & 0xC0) == 64
}

/// Enumerate non-loopback IPv4 addresses (LAN Wi-Fi first, Tailscale CGNAT second).
pub fn local_ipv4_addresses() -> Vec<String> {
    use std::net::{Ipv4Addr, SocketAddrV4};
    let mut lan = Vec::new();
    let mut tailscale = Vec::new();
    // Use separate UDP sockets so Windows implicit bind on the first probe never masks Tailscale.
    if let Ok(s) = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
        let lan_probe = SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 53);
        if s.connect(lan_probe).is_ok() {
            if let Ok(std::net::SocketAddr::V4(v4)) = s.local_addr() {
                if !v4.ip().is_loopback() {
                    lan.push(v4.ip().to_string());
                }
            }
        }
    }
    if let Ok(s) = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)) {
        // Tailscale MagicDNS resolver address (RFC 6598) used purely for local route table lookup.
        let ts_probe = SocketAddrV4::new(Ipv4Addr::new(100, 100, 100, 100), 53);
        if s.connect(ts_probe).is_ok() {
            if let Ok(std::net::SocketAddr::V4(v4)) = s.local_addr() {
                let ip = v4.ip().to_string();
                if is_tailscale_cgnat(*v4.ip()) && !lan.contains(&ip) {
                    tailscale.push(ip);
                }
            }
        }
    }
    lan.extend(tailscale);
    lan
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn tailscale_cgnat_classification_matches_rfc6598() {
        assert!(is_tailscale_cgnat(Ipv4Addr::new(100, 64, 0, 1)));
        assert!(is_tailscale_cgnat(Ipv4Addr::new(100, 127, 255, 254)));
        assert!(!is_tailscale_cgnat(Ipv4Addr::new(100, 63, 255, 255)));
        assert!(!is_tailscale_cgnat(Ipv4Addr::new(100, 128, 0, 1)));
        assert!(!is_tailscale_cgnat(Ipv4Addr::new(10, 0, 0, 5)));
    }
}
