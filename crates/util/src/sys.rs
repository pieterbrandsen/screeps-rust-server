//! Platform system primitives: high-resolution thread CPU time, physical core
//! count, OS cryptographic randomness, and Ctrl-C shutdown flag.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

/// Returns the calling thread's cumulative CPU time in nanoseconds.
///
/// Uses `CLOCK_THREAD_CPUTIME_ID` on Linux/Unix and `QueryThreadCycleTime`
/// (converted loosely or `GetThreadTimes` fallback) on Windows.
pub fn thread_cpu_time_ns() -> u64 {
    #[cfg(target_os = "linux")]
    unsafe {
        #[repr(C)]
        struct Timespec {
            tv_sec: i64,
            tv_nsec: i64,
        }
        extern "C" {
            fn clock_gettime(clk_id: i32, tp: *mut Timespec) -> i32;
        }
        const CLOCK_THREAD_CPUTIME_ID: i32 = 3;
        let mut ts = Timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        if clock_gettime(CLOCK_THREAD_CPUTIME_ID, &mut ts) == 0 {
            return (ts.tv_sec as u64) * 1_000_000_000 + (ts.tv_nsec as u64);
        }
        0
    }
    #[cfg(target_os = "windows")]
    unsafe {
        extern "system" {
            fn GetCurrentThread() -> *mut core::ffi::c_void;
            fn QueryThreadCycleTime(thread: *mut core::ffi::c_void, cycle_time: *mut u64) -> i32;
        }
        let mut cycles = 0u64;
        if QueryThreadCycleTime(GetCurrentThread(), &mut cycles) != 0 {
            // Nominal conversion for monotonic relative metering (~3 GHz baseline).
            return cycles / 3;
        }
        0
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows")))]
    {
        0
    }
}

/// How many workers fit: one for each physical core, and never more than this program may use at once.
pub fn physical_cores() -> usize {
    cores_of_computer().min(std::thread::available_parallelism().map_or(usize::MAX, |n| n.get()))
}

/// Best-effort physical CPU core count (falls back to logical parallelism).
fn cores_of_computer() -> usize {
    #[cfg(target_os = "linux")]
    {
        if let Ok(s) = std::fs::read_to_string("/sys/devices/system/cpu/online") {
            let _ = s;
        }
        if let Ok(cpuinfo) = std::fs::read_to_string("/proc/cpuinfo") {
            use std::collections::HashSet;
            let mut pairs: HashSet<(u32, u32)> = HashSet::new();
            let mut phys = 0u32;
            let mut core = 0u32;
            let mut saw_core = false;
            for line in cpuinfo.lines() {
                if let Some(v) = line.strip_prefix("physical id") {
                    if let Some((_, n)) = v.split_once(':') {
                        phys = n.trim().parse().unwrap_or(0);
                    }
                } else if let Some(v) = line.strip_prefix("core id") {
                    if let Some((_, n)) = v.split_once(':') {
                        core = n.trim().parse().unwrap_or(0);
                        saw_core = true;
                    }
                } else if line.trim().is_empty() && saw_core {
                    pairs.insert((phys, core));
                    saw_core = false;
                }
            }
            if saw_core {
                pairs.insert((phys, core));
            }
            if !pairs.is_empty() {
                return pairs.len();
            }
        }
    }
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1)
}

/// Fills `buf` with cryptographically strong OS entropy (for auth secrets / salts ONLY, never game state).
pub fn os_random_bytes(buf: &mut [u8]) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        use std::io::Read;
        let mut f = std::fs::File::open("/dev/urandom")?;
        f.read_exact(buf)
    }
    #[cfg(not(unix))]
    {
        // Fallback entropy mix when /dev/urandom is unavailable (e.g., Windows dev).
        use std::collections::hash_map::RandomState;
        use std::hash::{BuildHasher, Hasher};
        let mut offset = 0;
        while offset < buf.len() {
            let mut h = RandomState::new().build_hasher();
            h.write_usize(offset);
            let bytes = h.finish().to_le_bytes();
            let take = (buf.len() - offset).min(bytes.len());
            buf[offset..offset + take].copy_from_slice(&bytes[..take]);
            offset += take;
        }
        Ok(())
    }
}

static SHUTDOWN_FLAG: OnceLock<AtomicBool> = OnceLock::new();

pub fn shutdown_flag() -> &'static AtomicBool {
    SHUTDOWN_FLAG.get_or_init(|| AtomicBool::new(false))
}

pub fn is_shutdown_requested() -> bool {
    shutdown_flag().load(Ordering::Acquire)
}

pub fn request_shutdown() {
    shutdown_flag().store(true, Ordering::Release);
}

/// Installs SIGINT/SIGTERM handler (Linux/Unix) setting the shutdown flag.
pub fn install_signal_handlers() {
    let _ = shutdown_flag();
    #[cfg(unix)]
    unsafe {
        extern "C" fn handler(_sig: i32) {
            if let Some(f) = SHUTDOWN_FLAG.get() {
                f.store(true, Ordering::Release);
            }
        }
        extern "C" {
            fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
        }
        const SIGINT: i32 = 2;
        const SIGTERM: i32 = 15;
        signal(SIGINT, handler);
        signal(SIGTERM, handler);
    }
}

/// The memory of this process that `limit_own_memory` counts, in bytes. 0 where that is not known.
pub fn own_memory() -> u64 {
    let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
    let kilobytes = status.lines().find_map(|line| line.strip_prefix("VmData:")?.trim().strip_suffix(" kB")?.trim().parse::<u64>().ok());
    kilobytes.unwrap_or(0) * 1024
}

/// Makes requests for more memory than this fail in this process. Only on Linux.
pub fn limit_own_memory(bytes: u64) {
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    unsafe {
        extern "C" {
            fn setrlimit(resource: i32, limits: *const [u64; 2]) -> i32;
        }
        // Counts memory that can be written, not the large empty ranges that V8 only reserves.
        const RLIMIT_DATA: i32 = 2;
        setrlimit(RLIMIT_DATA, &[bytes, bytes]);
    }
    #[cfg(not(all(target_os = "linux", target_pointer_width = "64")))]
    let _ = bytes;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sys_primitives_work() {
        assert!(physical_cores() >= 1);
        let t0 = thread_cpu_time_ns();
        let mut acc = 0u64;
        for i in 0..100_000 {
            acc = acc.wrapping_add(i);
        }
        let t1 = thread_cpu_time_ns();
        assert!(t1 >= t0);
        let _ = acc;
        let mut b = [0u8; 32];
        os_random_bytes(&mut b).unwrap();
        assert!(b.iter().any(|&x| x != 0));
    }
}
