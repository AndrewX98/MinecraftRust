#![allow(non_camel_case_types, unused)]

use std::ffi::c_void;

/// Translate Linux/Bionic `mmap(2)` flags into the host's flag bits.
///
/// Linux MAP_ANONYMOUS is 0x20, while Darwin's MAP_ANON is 0x1000 (and 0x20
/// is MAP_RENAME on Darwin), so passing Android flags straight through makes
/// anonymous reservations fail with EINVAL. Several Linux-only flags overlap
/// with Darwin's unrelated ones and must be dropped too.
#[cfg(target_os = "macos")]
fn to_host_mmap_flags(flags: i32) -> i32 {
    const B_MAP_TYPE: i32 = 0x0f;
    const B_MAP_SHARED: i32 = 0x01;
    const B_MAP_PRIVATE: i32 = 0x02;
    const B_MAP_FIXED: i32 = 0x10;
    const B_MAP_ANONYMOUS: i32 = 0x20;
    const B_MAP_NORESERVE: i32 = 0x4000;

    let mut out = 0;
    match flags & B_MAP_TYPE {
        B_MAP_SHARED => out |= libc::MAP_SHARED,
        // MAP_PRIVATE, and MAP_SHARED_VALIDATE (3) which has no Darwin flag.
        B_MAP_PRIVATE | 3 => out |= libc::MAP_PRIVATE,
        _ => {}
    }
    if flags & B_MAP_FIXED != 0 { out |= libc::MAP_FIXED; }
    if flags & B_MAP_ANONYMOUS != 0 { out |= libc::MAP_ANON; }
    if flags & B_MAP_NORESERVE != 0 { out |= libc::MAP_NORESERVE; }
    // Deliberately drop: MAP_GROWSDOWN, MAP_DENYWRITE, MAP_EXECUTABLE,
    // MAP_LOCKED, MAP_POPULATE, MAP_NONBLOCK, MAP_STACK, MAP_HUGETLB,
    // MAP_SYNC, MAP_FIXED_NOREPLACE — each collides with an unrelated Darwin
    // bit (e.g. 0x800 is MAP_JIT, 0x8000 is MAP_32BIT) or is unsupported.
    out
}

#[cfg(not(target_os = "macos"))]
fn to_host_mmap_flags(flags: i32) -> i32 {
    flags
}

/// macOS arm64 rejects mprotect/mmap with PROT_WRITE|PROT_EXEC (EACCES, errno
/// 13) unless the mapping was created with MAP_JIT. JIT engines such as V8
/// (embedded in libminecraftpe, built for Android) use mprotect(RWX) as a
/// transient "code is writable" scope and restore RX afterwards. Strip PROT_EXEC
/// for such requests so the page is writable-but-not-executable while the
/// scope is active (same W^X property Darwin wants).
#[cfg(target_os = "macos")]
fn sanitize_host_prot(prot: i32) -> i32 {
    if (prot & libc::PROT_WRITE) != 0 && (prot & libc::PROT_EXEC) != 0 {
        prot & !libc::PROT_EXEC
    } else {
        prot
    }
}

pub unsafe extern "C" fn mmap(addr: *mut c_void, length: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut c_void {
    let host_flags = to_host_mmap_flags(flags);
    #[cfg(target_os = "macos")]
    let prot = sanitize_host_prot(prot);
    let r = libc::mmap(addr, length, prot, host_flags, fd, offset);
    if r == libc::MAP_FAILED {
        let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EINVAL);
        log::warn!("shim mmap failed: addr={:?} len={:#x} prot={:#x} flags={:#x} host_flags={:#x} fd={} off={:#x} errno={}",
            addr, length, prot, flags, host_flags, fd, offset, e);
        crate::errno::__set_errno(crate::errno::to_bionic_errno(e));
    }
    r
}
pub unsafe extern "C" fn munmap(addr: *mut c_void, length: usize) -> i32 { libc::munmap(addr, length) }
pub unsafe extern "C" fn mprotect(addr: *mut c_void, length: usize, prot: i32) -> i32 {
    #[cfg(target_os = "macos")]
    let prot = sanitize_host_prot(prot);
    #[cfg(target_os = "macos")]
    {
        // Darwin requires host-page (16 KiB on Apple silicon) alignment while
        // Android code may only align to 4 KiB.
        let ps = libc::sysconf(libc::_SC_PAGESIZE) as usize;
        if ps > 0x1000 && !addr.is_null() && length > 0 {
            let a = addr as usize;
            if (a & (ps - 1)) != 0 || (length & (ps - 1)) != 0 {
                let start = a & !(ps - 1);
                let end = a.checked_add(length).and_then(|e| e.checked_add(ps - 1)).map(|e| e & !(ps - 1));
                if let Some(end) = end {
                    let r = libc::mprotect(start as *mut c_void, end - start, prot);
                    if r != 0 {
                        let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EINVAL);
                        log::warn!("shim mprotect failed: addr={:#x} len={:#x} prot={:#x} aligned_start={:#x} aligned_len={:#x} errno={}", a, length, prot, start, end - start, e);
                        crate::errno::__set_errno(crate::errno::to_bionic_errno(e));
                    }
                    return r;
                }
            }
        }
    }
    let r = libc::mprotect(addr, length, prot);
    if r != 0 {
        let e = std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EINVAL);
        log::warn!("shim mprotect failed: addr={:#x} len={:#x} prot={:#x} errno={}", addr as usize, length, prot, e);
        crate::errno::__set_errno(crate::errno::to_bionic_errno(e));
    }
    r
}
pub unsafe extern "C" fn madvise(addr: *mut c_void, length: usize, advice: i32) -> i32 { libc::madvise(addr, length, advice) }
pub unsafe extern "C" fn msync(addr: *mut c_void, length: usize, flags: i32) -> i32 { libc::msync(addr, length, flags) }
pub unsafe extern "C" fn mlock(addr: *const c_void, len: usize) -> i32 { libc::mlock(addr, len) }
pub unsafe extern "C" fn munlock(addr: *const c_void, len: usize) -> i32 { libc::munlock(addr, len) }
#[cfg(not(target_os = "macos"))]
pub unsafe extern "C" fn mremap(old_addr: *mut c_void, old_size: usize, new_size: usize, flags: i32) -> *mut c_void {
    extern "C" { fn mremap(old_addr: *mut c_void, old_size: usize, new_size: usize, flags: i32) -> *mut c_void; }
    mremap(old_addr, old_size, new_size, flags)
}
// Linux-only syscall; emulate as move+copy (MREMAP_MAYMOVE semantics)
#[cfg(target_os = "macos")]
pub unsafe extern "C" fn mremap(old_addr: *mut c_void, old_size: usize, new_size: usize, _flags: i32) -> *mut c_void {
    if old_addr.is_null() || new_size == 0 { crate::errno::__set_errno(libc::EINVAL); return libc::MAP_FAILED; }
    let prot = libc::PROT_READ | libc::PROT_WRITE;
    let new_addr = libc::mmap(std::ptr::null_mut(), new_size, prot, libc::MAP_PRIVATE | libc::MAP_ANON, -1, 0);
    if new_addr == libc::MAP_FAILED { return libc::MAP_FAILED; }
    libc::memcpy(new_addr, old_addr, old_size.min(new_size));
    libc::munmap(old_addr, old_size);
    new_addr
}
