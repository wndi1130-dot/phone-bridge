use pb_proto::shm::{SharedStatus, SHM_MAGIC, SHM_NAME, SHM_VERSION, STATE_OFF};
use std::ptr::null;
use std::sync::atomic::{fence, AtomicU32, Ordering};
use std::sync::Mutex;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Memory::{
    CreateFileMappingW, MapViewOfFile, UnmapViewOfFile, FILE_MAP_ALL_ACCESS,
    MEMORY_MAPPED_VIEW_ADDRESS, PAGE_READWRITE,
};

struct Inner {
    handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    ptr: *mut SharedStatus,
    seq: u32,
}

unsafe impl Send for Inner {}

pub struct ShmWriter {
    inner: Mutex<Inner>,
}

impl ShmWriter {
    pub fn create() -> Option<Self> {
        let name: Vec<u16> = SHM_NAME.encode_utf16().chain(Some(0)).collect();
        unsafe {
            let handle = CreateFileMappingW(
                INVALID_HANDLE_VALUE,
                null(),
                PAGE_READWRITE,
                0,
                std::mem::size_of::<SharedStatus>() as u32,
                name.as_ptr(),
            );
            if handle.is_null() {
                return None;
            }
            let view = MapViewOfFile(
                handle,
                FILE_MAP_ALL_ACCESS,
                0,
                0,
                std::mem::size_of::<SharedStatus>(),
            );
            if view.Value.is_null() {
                CloseHandle(handle);
                return None;
            }
            let ptr = view.Value as *mut SharedStatus;
            let writer = Self {
                inner: Mutex::new(Inner {
                    handle,
                    view,
                    ptr,
                    seq: 0,
                }),
            };
            writer.write(&SharedStatus {
                magic: SHM_MAGIC,
                version: SHM_VERSION,
                pid: std::process::id(),
                state: STATE_OFF,
                ..Default::default()
            });
            Some(writer)
        }
    }

    pub fn write(&self, status: &SharedStatus) {
        let mut g = self.inner.lock().unwrap();
        Self::write_locked(&mut g, status);
    }

    fn write_locked(g: &mut Inner, status: &SharedStatus) {
        if g.ptr.is_null() {
            return;
        }
        unsafe {
            let seq_ptr = std::ptr::addr_of_mut!((*g.ptr).seq) as *const AtomicU32;
            let odd = g.seq.wrapping_add(1) | 1;
            let even = odd.wrapping_add(1);
            (*seq_ptr).store(odd, Ordering::Release);
            fence(Ordering::SeqCst);

            let mut copy = *status;
            copy.seq = odd;
            // Write all fields except seq (write full struct then publish even seq)
            std::ptr::write_volatile(g.ptr, copy);

            fence(Ordering::Release);
            (*seq_ptr).store(even, Ordering::Release);
            g.seq = even;
        }
    }
}

impl Drop for ShmWriter {
    fn drop(&mut self) {
        let mut g = self.inner.lock().unwrap();
        if !g.ptr.is_null() {
            let off = SharedStatus {
                magic: SHM_MAGIC,
                version: SHM_VERSION,
                pid: 0,
                state: STATE_OFF,
                ..Default::default()
            };
            Self::write_locked(&mut g, &off);
            unsafe {
                UnmapViewOfFile(g.view);
            }
            g.ptr = std::ptr::null_mut();
        }
        if !g.handle.is_null() {
            unsafe {
                CloseHandle(g.handle);
            }
            g.handle = std::ptr::null_mut();
        }
    }
}
