//! Shared memory ABI (`Local\PhoneBridge.Status`) read lock-free by external status monitors.
//! Exactly 64 bytes (one cache line), `#[repr(C)]`, synchronized via seqlock (`seq`).

pub const SHM_NAME: &str = "Local\\PhoneBridge.Status";
pub const SHM_MAGIC: u32 = 0x5042_5331; // "PBS1"
pub const SHM_VERSION: u32 = 1;

pub const STATE_OFF: u32 = 0;
pub const STATE_DISCONNECTED: u32 = 1;
pub const STATE_SHAKY: u32 = 2;
pub const STATE_CONNECTED: u32 = 3;

pub const TRANSPORT_NONE: u32 = 0;
pub const TRANSPORT_USB: u32 = 1;
pub const TRANSPORT_WIFI: u32 = 2;
pub const TRANSPORT_TAILSCALE: u32 = 3;
pub const TRANSPORT_BLUETOOTH: u32 = 4;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub struct SharedStatus {
    pub magic: u32,
    pub version: u32,
    pub pid: u32,
    pub state: u32,
    pub transport: u32,
    pub rtt_ms: u32,
    /// Monotonic boot tick (`GetTickCount64()`) in milliseconds — immune to NTP/wall-clock jumps.
    pub heartbeat_ms: u64,
    pub clip_tx_count: u32,
    pub clip_rx_count: u32,
    pub photo_rx_count: u32,
    pub battery_pct: u32,
    /// Seqlock sequence counter: odd = write in progress, even = consistent snapshot.
    pub seq: u32,
    pub _reserved: [u32; 3],
}

const _: () = assert!(std::mem::size_of::<SharedStatus>() == 64);
