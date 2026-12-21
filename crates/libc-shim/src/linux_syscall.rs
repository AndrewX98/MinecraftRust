//! Translation of arm64 Linux `syscall()` numbers used by the Android guest
//! into macOS operations.
//!
//! The guest binary is Android arm64; code that reaches raw syscalls (Abseil
//! locks/allocator, V8 OS helpers, OpenSSL entropy, Breakpad through its own
//! stubs) passes arm64 Linux syscall numbers. Forwarding those numbers to
//! Darwin's `syscall()` is wrong (different numbering, missing futex, etc.).

#![cfg(all(target_os = "macos", target_arch = "aarch64"))]

use std::ffi::{c_char, c_int, c_long, c_void};

// arm64 Linux syscall numbers (asm-generic/unistd.h)
const NR_OPENAT: c_long = 56;
const NR_CLOSE: c_long = 57;
const NR_READ: c_long = 63;
const NR_WRITE: c_long = 64;
const NR_FUTEX: c_long = 98;
const NR_RT_SIGPROCMASK: c_long = 135;
const NR_GETCPU: c_long = 168;
const NR_PRCTL: c_long = 167;
const NR_GETPID: c_long = 172;
const NR_GETPPID: c_long = 173;
const NR_GETUID: c_long = 174;
const NR_GETEUID: c_long = 175;
const NR_GETGID: c_long = 176;
const NR_GETEGID: c_long = 177;
const NR_GETTID: c_long = 178;
const NR_MUNMAP: c_long = 215;
const NR_MMAP: c_long = 222;
const NR_MPROTECT: c_long = 226;
const NR_MADVISE: c_long = 233;
const NR_GETRANDOM: c_long = 278;
const NR_MEMBARRIER: c_long = 283;
const NR_MLOCK2: c_long = 284;
const NR_RSEQ: c_long = 293;

const B_EINVAL: i32 = 22;
const B_ENOSYS: i32 = 38;

use std::sync::atomic::{AtomicBool, Ordering};

fn fail_host() -> c_long {
    let e = unsafe { *crate::errno::host_errno_location() };
    let b = crate::errno::to_bionic_errno(e);
    unsafe { crate::errno::__set_errno(b) };
    -1
}

fn fail(errno: i32) -> c_long {
    unsafe { crate::errno::__set_errno(errno) };
    -1
}

static WARNED_UNKNOWN: AtomicBool = AtomicBool::new(false);

pub unsafe fn dispatch(
    number: c_long,
    a1: c_long,
    a2: c_long,
    a3: c_long,
    a4: c_long,
    a5: c_long,
    a6: c_long,
) -> c_long {
    match number {
        NR_OPENAT => crate::variadic::shim_openat(
            a1 as c_int,
            a2 as *const c_char,
            a3 as c_int,
            a4 as c_int,
        ) as c_long,
        NR_CLOSE => {
            let r = libc::close(a1 as c_int);
            if r != 0 { fail_host() } else { 0 }
        }
        NR_READ => {
            let r = libc::read(a1 as c_int, a2 as *mut c_void, a3 as usize);
            if r < 0 { fail_host() } else { r as c_long }
        }
        NR_WRITE => {
            let r = libc::write(a1 as c_int, a2 as *const c_void, a3 as usize);
            if r < 0 { fail_host() } else { r as c_long }
        }
        NR_FUTEX => crate::futex::futex(a1 as u64, a2 as i32, a3 as u32, a4 as u64, a5 as u64, a6 as u32),
        NR_RT_SIGPROCMASK => {
            if !(0..=2).contains(&a1) {
                return fail(B_EINVAL);
            }
            let set = if a2 == 0 { std::ptr::null() } else { a2 as *const libc::sigset_t };
            let old = if a3 == 0 { std::ptr::null_mut() } else { a3 as *mut libc::sigset_t };
            let r = crate::signal_::sigprocmask(a1 as i32, set, old);
            r as c_long
        }
        NR_PRCTL => 0,
        NR_GETCPU => {
            if a1 != 0 {
                std::ptr::write_unaligned(a1 as *mut u32, 0);
            }
            if a2 != 0 {
                std::ptr::write_unaligned(a2 as *mut u32, 0);
            }
            0
        }
        NR_GETPID => libc::getpid() as c_long,
        NR_GETPPID => libc::getppid() as c_long,
        NR_GETUID => libc::getuid() as c_long,
        NR_GETEUID => libc::geteuid() as c_long,
        NR_GETGID => libc::getgid() as c_long,
        NR_GETEGID => libc::getegid() as c_long,
        NR_GETTID => crate::misc::gettid() as c_long,
        NR_MUNMAP => {
            let r = crate::mmap::munmap(a1 as *mut c_void, a2 as usize);
            if r != 0 { fail_host() } else { 0 }
        }
        NR_MMAP => {
            let r = crate::mmap::mmap(
                a1 as *mut c_void,
                a2 as usize,
                a3 as i32,
                a4 as i32,
                a5 as i32,
                a6 as i64,
            );
            if r == libc::MAP_FAILED { -1 } else { r as c_long }
        }
        NR_MPROTECT => {
            let r = crate::mmap::mprotect(a1 as *mut c_void, a2 as usize, a3 as i32);
            if r != 0 { -1 } else { 0 }
        }
        NR_MADVISE => {
            let r = crate::mmap::madvise(a1 as *mut c_void, a2 as usize, a3 as i32);
            if r != 0 { fail_host() } else { 0 }
        }
        NR_GETRANDOM => {
            let r = crate::misc::getrandom(a1 as *mut c_void, a2 as usize, a3 as u32);
            if r < 0 {
                fail_host()
            } else {
                r as c_long
            }
        }
        NR_MEMBARRIER | NR_RSEQ | NR_MLOCK2 => fail(B_ENOSYS),
        _ => {
            if !WARNED_UNKNOWN.swap(true, Ordering::Relaxed) {
                log::warn!(
                    "shim_syscall: unsupported Linux syscall {} (args {:#x},{:#x},{:#x},{:#x},{:#x},{:#x}) — returning ENOSYS",
                    number, a1, a2, a3, a4, a5, a6
                );
            }
            fail(B_ENOSYS)
        }
    }
}
