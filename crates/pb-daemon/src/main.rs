#![windows_subsystem = "windows"]

mod adb_watch;
mod bluetooth;
mod clipboard;
mod config;
mod local_api;
mod shm_writer;
mod state;
mod transport;

use std::io::{Read, Write};
use std::mem::size_of;
use std::net::TcpStream;
use std::os::windows::process::CommandExt;
use std::ptr::null;
use std::time::Duration;
use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, ProcessPowerThrottling, SetProcessInformation,
    SetProcessWorkingSetSize, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{FindWindowW, PostMessageW, WM_CLOSE};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

fn send_local_quit() {
    let tok = config::load_or_create_api_token();
    let addr = format!("127.0.0.1:{}", pb_proto::DEFAULT_UI_PORT);
    if let Ok(mut s) =
        TcpStream::connect_timeout(&addr.parse().unwrap(), Duration::from_millis(400))
    {
        let req = format!(
            "POST /api/quit HTTP/1.1\r\nHost: 127.0.0.1\r\nX-PB-Token: {tok}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let _ = s.write_all(req.as_bytes());
        let _ = s.flush();
    }
}

fn send_local_files(paths: &[String]) -> bool {
    if paths.is_empty() {
        return false;
    }
    let tok = config::load_or_create_api_token();
    let addr = format!("127.0.0.1:{}", pb_proto::DEFAULT_UI_PORT);
    let sock_addr: std::net::SocketAddr = addr.parse().unwrap();

    // Auto-start daemon if it wasn't running yet
    let mut stream = match TcpStream::connect_timeout(&sock_addr, Duration::from_millis(400)) {
        Ok(s) => s,
        Err(_) => {
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe)
                    .creation_flags(0x0800_0000)
                    .spawn();
                let mut connected = None;
                for _ in 0..25 {
                    std::thread::sleep(Duration::from_millis(120));
                    if let Ok(s) =
                        TcpStream::connect_timeout(&sock_addr, Duration::from_millis(300))
                    {
                        connected = Some(s);
                        break;
                    }
                }
                match connected {
                    Some(s) => s,
                    None => return false,
                }
            } else {
                return false;
            }
        }
    };

    let _ = stream.set_read_timeout(Some(Duration::from_secs(300)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(10)));
    let body = serde_json::json!({
        "paths": paths,
        "notify": true,
    })
    .to_string();
    let req = format!(
        "POST /api/files/send HTTP/1.1\r\nHost: 127.0.0.1\r\nX-PB-Token: {tok}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    if stream.write_all(req.as_bytes()).is_err() {
        return false;
    }
    let _ = stream.flush();
    let mut resp = Vec::new();
    let _ = stream.read_to_end(&mut resp);
    let s = String::from_utf8_lossy(&resp);
    s.starts_with("HTTP/1.1 200")
}

fn main() {
    let mut quit = false;
    let mut send_files: Vec<String> = Vec::new();
    let mut collecting_files = false;
    for a in std::env::args_os().skip(1) {
        if a == "--quit" {
            quit = true;
            collecting_files = false;
        } else if a == "--send-file" {
            collecting_files = true;
        } else if collecting_files {
            let s = a.to_string_lossy().to_string();
            if !s.is_empty() {
                send_files.push(s);
            }
        }
    }

    if !send_files.is_empty() {
        let ok = send_local_files(&send_files);
        std::process::exit(if ok { 0 } else { 1 });
    }

    unsafe {
        if quit {
            send_local_quit();
            let cls = wide("PhoneBridgeDaemonCtl");
            let h = FindWindowW(cls.as_ptr(), null());
            if !h.is_null() {
                PostMessageW(h, WM_CLOSE, 0, 0);
            }
            return;
        }

        let mtx_name = wide("Local\\PhoneBridge.Daemon.Single");
        let _single = CreateMutexW(null(), 0, mtx_name.as_ptr());
        if GetLastError() == ERROR_ALREADY_EXISTS {
            return;
        }

        // Enable Windows EcoQoS so idle daemon schedules on efficiency cores with ultra-low power.
        let eco = PROCESS_POWER_THROTTLING_STATE {
            Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
            ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
            StateMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        };
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            &eco as *const _ as _,
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        );
    }

    let cfg = config::Config::load();
    let token = config::load_or_create_api_token();
    let state = state::DaemonState::new(cfg, token);

    adb_watch::spawn_adb_watcher(state.clone());
    transport::spawn_listeners(state.clone());
    bluetooth::spawn_bluetooth_dialer(state.clone());
    local_api::spawn_local_api(state.clone());

    // Trim initial working set once threads are up
    unsafe {
        SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
    }

    // Blocks on Win32 clipboard + control message loop until --quit
    clipboard::run_message_loop(state.clone());

    state
        .shutdown_all
        .store(true, std::sync::atomic::Ordering::SeqCst);
    state.publish_shm();
}
