//! Poor man's sampling profiler for Windows (no WPT needed).
//! Samples the calling thread's RIP every ~0.5ms; resolves with dbghelp.
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use winapi::shared::minwindef::{DWORD, FALSE, TRUE};
use winapi::um::handleapi::DuplicateHandle;
use winapi::um::processthreadsapi::*;
use winapi::um::winnt::{CONTEXT, CONTEXT_CONTROL, DUPLICATE_SAME_ACCESS, HANDLE};

#[repr(C)]
struct SymInfo {
    size_of_struct: u32,
    type_index: u32,
    reserved: [u64; 2],
    index: u32,
    size: u32,
    mod_base: u64,
    flags: u32,
    value: u64,
    address: u64,
    register: u32,
    scope: u32,
    tag: u32,
    name_len: u32,
    max_name_len: u32,
    name: [u8; 512],
}
#[link(name = "dbghelp")]
extern "system" {
    fn SymInitialize(p: HANDLE, path: *const i8, invade: i32) -> i32;
    fn SymFromAddr(p: HANDLE, addr: u64, disp: *mut u64, s: *mut SymInfo) -> i32;
}

/// Name of the export containing `addr`, for code outside the exe (ntdll, kernel32...)
fn external_symbol(addr: u64) -> String {
    unsafe {
        let p = GetCurrentProcess();
        let mut s: SymInfo = std::mem::zeroed();
        s.size_of_struct = 88;
        s.max_name_len = 512;
        let mut d = 0;
        if SymFromAddr(p, addr, &mut d, &mut s) != 0 {
            format!("[sys] {}", String::from_utf8_lossy(&s.name[..s.name_len as usize]))
        } else {
            "[sys] ?".into()
        }
    }
}

#[repr(C, align(16))]
struct AlignedCtx(CONTEXT);

struct SendHandle(HANDLE);
unsafe impl Send for SendHandle {}

pub struct Sampler {
    stop: Arc<AtomicBool>,
    samples: Arc<Mutex<Vec<u64>>>,
    th: Option<std::thread::JoinHandle<()>>,
}

impl Sampler {
    pub fn start() -> Self {
        unsafe {
            let mut h: HANDLE = std::ptr::null_mut();
            let p = GetCurrentProcess();
            let ok = DuplicateHandle(p, GetCurrentThread(), p, &mut h, 0, FALSE, DUPLICATE_SAME_ACCESS);
            if ok == 0 || h.is_null() {
                eprintln!("sampler: DuplicateHandle failed");
            }
            let h = SendHandle(h);
            let stop = Arc::new(AtomicBool::new(false));
            let samples = Arc::new(Mutex::new(Vec::new()));
            let (s2, v2) = (stop.clone(), samples.clone());
            let th = std::thread::spawn(move || {
                let h = h;
                let mut local = Vec::new();
                while !s2.load(Ordering::Relaxed) {
                    let sc = SuspendThread(h.0);
                    if sc == DWORD::MAX {
                        eprintln!("sampler: suspend failed {}", std::io::Error::last_os_error());
                        break;
                    } else {
                        let mut actx: AlignedCtx = std::mem::zeroed();
                        let ctx = &mut actx.0;
                        ctx.ContextFlags = 0x0010_0001; let _ = CONTEXT_CONTROL;
                        if GetThreadContext(h.0, ctx) != 0 {
                            local.push(ctx.Rip);
                        } else if local.is_empty() {
                            eprintln!("sampler: ctx failed {}", std::io::Error::last_os_error());
                        }
                        ResumeThread(h.0);
                    }
                    std::thread::sleep(std::time::Duration::from_micros(300));
                }
                *v2.lock().unwrap() = local;
            });
            Sampler { stop, samples, th: Some(th) }
        }
    }

    /// Writes one RVA per line to $PROFILE_OUT (default samples.txt); resolve with
    /// term/examples/resolve.py
    pub fn report(mut self, _top: usize) {
        self.stop.store(true, Ordering::Relaxed);
        self.th.take().unwrap().join().unwrap();
        let samples = self.samples.lock().unwrap().clone();
        let base = unsafe { winapi::um::libloaderapi::GetModuleHandleA(std::ptr::null()) } as u64;
        let out = std::env::var("PROFILE_OUT").unwrap_or("samples.txt".into());
        let size_of_image = unsafe {
            let nt = *((base + 0x3c) as *const u32) as u64;
            *((base + nt + 0x18 + 0x38) as *const u32) as u64
        };
        unsafe { SymInitialize(GetCurrentProcess(), std::ptr::null(), 1) };
        let mut text = String::new();
        for r in &samples {
            let rva = r.wrapping_sub(base);
            if rva < size_of_image {
                text += &format!("{:x}\n", rva);
            } else {
                text += &format!("{}\n", external_symbol(*r));
            }
        }
        std::fs::write(&out, text).unwrap();
        println!("{} samples -> {out}", samples.len());
    }
}
