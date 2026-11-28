//! Pure Win32 Bluetooth RFCOMM transport (`AF_BTH` / `BTHPROTO_RFCOMM`) for PhoneBridge.
//! Activates automatically when USB & Wi-Fi are unavailable (e.g., phone on 5G cellular data + VPN, laptop on Wi-Fi).
//! Zero extra crates: binds directly to system `ws2_32.dll` and `bthprops.cpl`.

use crate::state::DaemonState;
use crate::transport::{handle_client_io, TransportIo};
use pb_proto::shm::TRANSPORT_BLUETOOTH;
use std::io::{self, Read, Write};
use std::mem::{size_of, zeroed};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

const AF_BTH: i32 = 32;
const SOCK_STREAM: i32 = 1;
const BTHPROTO_RFCOMM: i32 = 3;
const INVALID_SOCKET: usize = !0usize;
const SOCKET_ERROR: i32 = -1;
const SOL_SOCKET: i32 = 0xFFFF;
const SO_RCVTIMEO: i32 = 0x1006;
const SO_SNDTIMEO: i32 = 0x1005;
const SD_BOTH: i32 = 2;

/// Service UUID: 7b5c9f10-4b2a-4e8c-9a1d-3f0e8c2d4782 (must match PhoneBridgeService.java)
#[repr(C)]
#[derive(Clone, Copy)]
struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

const PB_BT_UUID: Guid = Guid {
    data1: 0x7b5c_9f10,
    data2: 0x4b2a,
    data3: 0x4e8c,
    data4: [0x9a, 0x1d, 0x3f, 0x0e, 0x8c, 0x2d, 0x47, 0x82],
};

#[repr(C, packed)]
#[derive(Clone, Copy)]
struct SockAddrBth {
    address_family: u16,
    bt_addr: u64,
    service_class_id: Guid,
    port: u32,
}

#[repr(C)]
struct WsaData {
    version: u16,
    high_version: u16,
    max_sockets: u16,
    max_udp_dg: u16,
    vendor_info: *mut u8,
    description: [u8; 257],
    system_status: [u8; 129],
}

#[repr(C)]
struct SystemTime {
    year: u16,
    month: u16,
    day_of_week: u16,
    day: u16,
    hour: u16,
    minute: u16,
    second: u16,
    milliseconds: u16,
}

#[repr(C)]
struct BluetoothDeviceSearchParams {
    dw_size: u32,
    f_return_authenticated: i32,
    f_return_remembered: i32,
    f_return_unknown: i32,
    f_return_connected: i32,
    f_issue_inquiry: i32,
    c_timeout_multiplier: u8,
    h_radio: *mut core::ffi::c_void,
}

#[repr(C)]
struct BluetoothDeviceInfo {
    dw_size: u32,
    address: u64,
    ul_class_of_device: u32,
    f_connected: i32,
    f_remembered: i32,
    f_authenticated: i32,
    st_last_seen: SystemTime,
    st_last_used: SystemTime,
    sz_name: [u16; 248],
}

#[link(name = "ws2_32")]
extern "system" {
    fn WSAStartup(wVersionRequested: u16, lpWSAData: *mut WsaData) -> i32;
    fn socket(af: i32, typ: i32, protocol: i32) -> usize;
    fn connect(s: usize, name: *const SockAddrBth, namelen: i32) -> i32;
    fn recv(s: usize, buf: *mut u8, len: i32, flags: i32) -> i32;
    fn send(s: usize, buf: *const u8, len: i32, flags: i32) -> i32;
    fn setsockopt(s: usize, level: i32, optname: i32, optval: *const u8, optlen: i32) -> i32;
    fn shutdown(s: usize, how: i32) -> i32;
    fn closesocket(s: usize) -> i32;
    fn WSAGetLastError() -> i32;
}

type FnBtFindFirst = unsafe extern "system" fn(
    *const BluetoothDeviceSearchParams,
    *mut BluetoothDeviceInfo,
) -> *mut core::ffi::c_void;
type FnBtFindNext =
    unsafe extern "system" fn(*mut core::ffi::c_void, *mut BluetoothDeviceInfo) -> i32;
type FnBtFindClose = unsafe extern "system" fn(*mut core::ffi::c_void) -> i32;

struct BtApi {
    find_first: FnBtFindFirst,
    find_next: FnBtFindNext,
    find_close: FnBtFindClose,
}

fn load_bt_api() -> Option<BtApi> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    let name: Vec<u16> = "bthprops.cpl\0".encode_utf16().collect();
    unsafe {
        let h = LoadLibraryW(name.as_ptr());
        if h.is_null() {
            return None;
        }
        let p1 = GetProcAddress(h, c"BluetoothFindFirstDevice".as_ptr().cast())?;
        let p2 = GetProcAddress(h, c"BluetoothFindNextDevice".as_ptr().cast())?;
        let p3 = GetProcAddress(h, c"BluetoothFindDeviceClose".as_ptr().cast())?;
        Some(BtApi {
            find_first: std::mem::transmute::<unsafe extern "system" fn() -> isize, FnBtFindFirst>(
                p1,
            ),
            find_next: std::mem::transmute::<unsafe extern "system" fn() -> isize, FnBtFindNext>(
                p2,
            ),
            find_close: std::mem::transmute::<unsafe extern "system" fn() -> isize, FnBtFindClose>(
                p3,
            ),
        })
    }
}

fn list_paired_bt_phones(api: &BtApi) -> Vec<(u64, String)> {
    let mut out = Vec::new();
    unsafe {
        let params = BluetoothDeviceSearchParams {
            dw_size: size_of::<BluetoothDeviceSearchParams>() as u32,
            f_return_authenticated: 1,
            f_return_remembered: 1,
            f_return_unknown: 0,
            f_return_connected: 1,
            f_issue_inquiry: 0, // Zero radio scan overhead — paired devices only!
            c_timeout_multiplier: 1,
            h_radio: null_mut(),
        };
        let mut info: BluetoothDeviceInfo = zeroed();
        info.dw_size = size_of::<BluetoothDeviceInfo>() as u32;
        let handle = (api.find_first)(&params, &mut info);
        if handle.is_null() {
            return out;
        }
        loop {
            if info.f_authenticated != 0 && info.address != 0 {
                // Major device class bits [12:8]: 0x02 = Phone (0x0200), 0x01 = Computer, 0x00 = Misc
                let major = (info.ul_class_of_device >> 8) & 0x1F;
                let len = info
                    .sz_name
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(info.sz_name.len());
                let name = String::from_utf16_lossy(&info.sz_name[..len]);
                // Prioritize phones (major == 2) or unclassified devices; skip pure audio headsets (major == 4)
                if major != 4 {
                    out.push((info.address, name));
                }
            }
            info = zeroed();
            info.dw_size = size_of::<BluetoothDeviceInfo>() as u32;
            if (api.find_next)(handle, &mut info) == 0 {
                break;
            }
        }
        (api.find_close)(handle);
    }
    out
}

struct BtSocketInner {
    sock: usize,
    closed: AtomicBool,
}

impl BtSocketInner {
    fn shutdown_both(&self) {
        if !self.closed.swap(true, Ordering::SeqCst) {
            unsafe {
                shutdown(self.sock, SD_BOTH);
            }
        }
    }
}

impl Drop for BtSocketInner {
    fn drop(&mut self) {
        unsafe {
            shutdown(self.sock, SD_BOTH);
            closesocket(self.sock);
        }
    }
}

#[derive(Clone)]
pub struct BtStream {
    inner: Arc<BtSocketInner>,
}

impl BtStream {
    fn connect_addr(bt_addr: u64) -> io::Result<Self> {
        unsafe {
            let s = socket(AF_BTH, SOCK_STREAM, BTHPROTO_RFCOMM);
            if s == INVALID_SOCKET {
                return Err(io::Error::from_raw_os_error(WSAGetLastError()));
            }
            let sa = SockAddrBth {
                address_family: AF_BTH as u16,
                bt_addr,
                service_class_id: PB_BT_UUID,
                port: 0, // SDP lookup by UUID
            };
            if connect(s, &sa as *const _, size_of::<SockAddrBth>() as i32) == SOCKET_ERROR {
                let err = WSAGetLastError();
                closesocket(s);
                return Err(io::Error::from_raw_os_error(err));
            }
            Ok(Self {
                inner: Arc::new(BtSocketInner {
                    sock: s,
                    closed: AtomicBool::new(false),
                }),
            })
        }
    }
}

impl Read for BtStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let chunk_len = buf.len().min(i32::MAX as usize) as i32;
        let n = unsafe { recv(self.inner.sock, buf.as_mut_ptr(), chunk_len, 0) };
        if n > 0 {
            Ok(n as usize)
        } else if n == 0 {
            Ok(0)
        } else {
            let err = unsafe { WSAGetLastError() };
            if err == 10060 {
                Err(io::Error::new(io::ErrorKind::TimedOut, "bt recv timeout"))
            } else {
                Err(io::Error::from_raw_os_error(err))
            }
        }
    }
}

impl Write for BtStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let chunk_len = buf.len().min(32768) as i32;
        let n = unsafe { send(self.inner.sock, buf.as_ptr(), chunk_len, 0) };
        if n >= 0 {
            Ok(n as usize)
        } else {
            Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }))
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl TransportIo for BtStream {
    fn set_read_timeout_dur(&mut self, dur: Option<Duration>) {
        let ms: u32 = dur
            .map(|d| d.as_millis().min(u32::MAX as u128) as u32)
            .unwrap_or(0);
        unsafe {
            setsockopt(
                self.inner.sock,
                SOL_SOCKET,
                SO_RCVTIMEO,
                &ms as *const u32 as *const u8,
                size_of::<u32>() as i32,
            );
        }
    }

    fn set_write_timeout_dur(&mut self, dur: Option<Duration>) {
        let ms: u32 = dur
            .map(|d| d.as_millis().min(u32::MAX as u128) as u32)
            .unwrap_or(0);
        unsafe {
            setsockopt(
                self.inner.sock,
                SOL_SOCKET,
                SO_SNDTIMEO,
                &ms as *const u32 as *const u8,
                size_of::<u32>() as i32,
            );
        }
    }

    fn clone_writer(&self) -> io::Result<Self> {
        Ok(self.clone())
    }

    fn shutdown_io(&self) {
        self.inner.shutdown_both();
    }
}

static LAST_GOOD_BT_ADDR: AtomicU64 = AtomicU64::new(0);

pub fn spawn_bluetooth_dialer(state: Arc<DaemonState>) {
    std::thread::Builder::new()
        .name("bt-dialer".into())
        .stack_size(256 * 1024)
        .spawn(move || {
            unsafe {
                let mut wsa: WsaData = zeroed();
                if WSAStartup(0x0202, &mut wsa) != 0 {
                    return;
                }
            }
            let Some(api) = load_bt_api() else {
                return;
            };

            let mut disconnected_ticks: u32 = 0;
            while !state.shutdown_all.load(Ordering::Relaxed) {
                if state.current_session().is_some() {
                    disconnected_ticks = 0;
                    std::thread::sleep(Duration::from_secs(3));
                    continue;
                }
                let has_paired = !state.config.lock().unwrap().devices.is_empty();
                if !has_paired {
                    std::thread::sleep(Duration::from_secs(4));
                    continue;
                }

                // Wait ~3s disconnected first so USB & Wi-Fi get first chance
                disconnected_ticks = disconnected_ticks.saturating_add(1);
                if disconnected_ticks < 2 {
                    std::thread::sleep(Duration::from_secs(2));
                    continue;
                }

                let mut candidates: Vec<u64> = Vec::new();
                let cached = LAST_GOOD_BT_ADDR.load(Ordering::Relaxed);
                if cached != 0 {
                    candidates.push(cached);
                }
                for (addr, _name) in list_paired_bt_phones(&api) {
                    if !candidates.contains(&addr) {
                        candidates.push(addr);
                    }
                }

                let mut connected = false;
                for addr in candidates {
                    if state.shutdown_all.load(Ordering::Relaxed)
                        || state.current_session().is_some()
                    {
                        break;
                    }
                    if let Ok(stream) = BtStream::connect_addr(addr) {
                        if state.shutdown_all.load(Ordering::Relaxed)
                            || state.current_session().is_some()
                        {
                            stream.shutdown_io();
                            break;
                        }
                        LAST_GOOD_BT_ADDR.store(addr, Ordering::Relaxed);
                        let st = state.clone();
                        std::thread::Builder::new()
                            .name("phone-bt".into())
                            .stack_size(512 * 1024)
                            .spawn(move || handle_client_io(st, stream, TRANSPORT_BLUETOOTH))
                            .ok();
                        connected = true;
                        break;
                    }
                }
                std::thread::sleep(Duration::from_secs(if connected { 3 } else { 5 }));
            }
        })
        .ok();
}
