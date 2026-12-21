//! Rust port of `variadic.c` (C-variadic shim wrappers).
//!
//! The C file existed because only C could do `va_start`/`va_end` on a
//! variadic call. With the crate on nightly `c_variadic`, the shims become
//! `unsafe extern "C" fn (..., mut args: ...)` — the desugared `VaList` is
//! ABI-compatible with the platform `va_list` (on x86_64 it is
//! `#[repr(transparent)]` over the `__va_list_tag` struct, passed indirectly
//! in non-Rust ABIs), so a pointer to it is handed to the `v*` implementations
//! in `crate::stdio`. Each shim stays a private symbol (referenced by pointer
//! from `lib.rs`'s symbol table), matching the old file-local `static`
//! C functions so no global symbol collides.

use std::ffi::{c_char, c_int, c_long, c_void, VaList};

use crate::file::BionicFile;
use crate::errno::{__errno, host_errno_location};

/// glibc `va_list` arrives as a pointer to the `__va_list_tag` array — matches
/// the `type va_list = *mut c_void` convention used by `crate::stdio`.
type VaListPtr = *mut c_void;

fn va_ptr(args: &mut VaList) -> VaListPtr {
    // On Apple arm64 a Rust/c `va_list` is a pointer to the stack argument
    // slots (repr(transparent) over that pointer); host `v*printf` expects the
    // pointer itself, not the address of the VaList wrapper. On x86_64 the
    // VaList is the register-save struct and `&mut args` is the C va_list
    // pointer (array decay).
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        unsafe { *(args as *const VaList as *const *mut c_void) }
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        args as *mut VaList as *mut c_void
    }
}

// v* entry points not already exposed by crate::stdio
extern "C" {
    fn vfprintf(stream: *mut libc::FILE, fmt: *const c_char, ap: VaListPtr) -> c_int;
    fn vfscanf(stream: *mut libc::FILE, fmt: *const c_char, ap: VaListPtr) -> c_int;
    fn vswprintf(wcs: *mut i32, maxlen: usize, fmt: *const i32, ap: VaListPtr) -> c_int;
}

pub unsafe extern "C" fn shim_sscanf(s: *const c_char, fmt: *const c_char, mut args: ...) -> c_int {
    let ap = va_ptr(&mut args);
    crate::stdio::vsscanf(s, fmt, ap)
}

pub unsafe extern "C" fn shim_printf(fmt: *const c_char, mut args: ...) -> c_int {
    let ap = va_ptr(&mut args);
    crate::stdio::vprintf(fmt, ap)
}

pub unsafe extern "C" fn shim_sprintf(buf: *mut c_char, fmt: *const c_char, mut args: ...) -> c_int {
    let ap = va_ptr(&mut args);
    crate::stdio::vsprintf(buf, fmt, ap)
}

pub unsafe extern "C" fn shim_snprintf(buf: *mut c_char, size: usize, fmt: *const c_char, mut args: ...) -> c_int {
    let ap = va_ptr(&mut args);
    crate::stdio::vsnprintf(buf, size, fmt, ap)
}

pub unsafe extern "C" fn shim_asprintf(s: *mut *mut c_char, fmt: *const c_char, mut args: ...) -> c_int {
    let ap = va_ptr(&mut args);
    crate::stdio::vasprintf(s, fmt, ap)
}

pub unsafe extern "C" fn shim___snprintf_chk(
    buf: *mut c_char,
    size: usize,
    _flags: c_int,
    _dst_len: usize,
    fmt: *const c_char,
    mut args: ...,
) -> c_int {
    let ap = va_ptr(&mut args);
    crate::stdio::vsnprintf(buf, size, fmt, ap)
}

pub unsafe extern "C" fn shim_scanf(fmt: *const c_char, mut args: ...) -> c_int {
    let ap = va_ptr(&mut args);
    crate::stdio::vscanf(fmt, ap)
}

pub unsafe extern "C" fn shim_swprintf(wcs: *mut i32, maxlen: usize, fmt: *const i32, mut args: ...) -> c_int {
    let ap = va_ptr(&mut args);
    vswprintf(wcs, maxlen, fmt, ap)
}

// Android's libc `syscall` is variadic, but both guest and host ABIs pass the
// six syscall arguments in registers under a *fixed* signature; declaring it
// variadic in Rust on Apple arm64 would expect arguments on the stack instead.
pub unsafe extern "C" fn shim_syscall(
    number: c_long,
    a1: c_long,
    a2: c_long,
    a3: c_long,
    a4: c_long,
    a5: c_long,
    a6: c_long,
) -> c_long {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        crate::linux_syscall::dispatch(number, a1, a2, a3, a4, a5, a6)
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        libc::syscall(number as _, a1 as c_long, a2 as c_long, a3 as c_long, a4 as c_long, a5 as c_long, a6 as c_long) as c_long
    }
}

unsafe fn update_errno(ret: c_int) -> c_int {
    if ret < 0 {
        *__errno() = *host_errno_location();
    }
    ret
}

/// Fixed-arity signature: Android callers compiled for AAPCS64 pass the mode
/// argument in x2; Apple's variadic convention would expect it on the stack.
/// Only read when O_CREAT is set, so 2-argument callers work too.
pub unsafe extern "C" fn shim_open(path: *const c_char, flags: c_int, mode: c_int) -> c_int {
    let hflags = crate::bionic_conv::to_host_file_status_flags(flags);
    let mode: libc::c_uint = if hflags & libc::O_CREAT != 0 { mode as libc::c_uint } else { 0 };
    let ret = crate::path_rewrite::with_rewritten_path(path, |p| {
        libc::open(p, hflags, mode)
    });
    update_errno(ret)
}

pub unsafe extern "C" fn shim_open64(path: *const c_char, flags: c_int, mode: c_int) -> c_int {
    let hflags = crate::bionic_conv::to_host_file_status_flags(flags);
    let mode: libc::c_uint = if hflags & libc::O_CREAT != 0 { mode as libc::c_uint } else { 0 };
    let ret = crate::path_rewrite::with_rewritten_path(path, |p| {
        #[cfg(not(target_os = "macos"))]
        {
            libc::open64(p, hflags, mode)
        }
        #[cfg(target_os = "macos")]
        {
            libc::open(p, hflags, mode)
        }
    });
    update_errno(ret)
}

pub unsafe extern "C" fn shim_openat(dirfd: c_int, path: *const c_char, flags: c_int, mode: c_int) -> c_int {
    let hflags = crate::bionic_conv::to_host_file_status_flags(flags);
    let mode: libc::c_uint = if hflags & libc::O_CREAT != 0 { mode as libc::c_uint } else { 0 };
    let ret = crate::path_rewrite::with_rewritten_path(path, |p| {
        libc::openat(dirfd, p, hflags, mode)
    });
    update_errno(ret)
}

pub unsafe extern "C" fn shim_ioctl(fd: c_int, request: u64, arg: *mut c_void) -> c_int {
    let ret = libc::ioctl(fd, request as _, arg);
    update_errno(ret)
}

pub unsafe extern "C" fn shim_fcntl(fd: c_int, cmd: c_int, arg: c_long) -> c_int {
    let ret = match cmd {
        0 => libc::fcntl(fd, libc::F_DUPFD, arg as c_int),
        1 => libc::fcntl(fd, libc::F_GETFD),
        2 => libc::fcntl(fd, libc::F_SETFD, arg as c_int),
        3 => {
            let r = libc::fcntl(fd, libc::F_GETFL);
            if r < 0 {
                r
            } else {
                crate::bionic_conv::from_host_file_status_flags(r)
            }
        }
        4 => libc::fcntl(
            fd,
            libc::F_SETFL,
            crate::bionic_conv::to_host_file_status_flags(arg as i32),
        ),
        5 | 6 | 7 => libc::fcntl(fd, cmd, arg as *mut c_void),
        _ => {
            if cmd == 14 {
                libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, arg as c_int)
            } else {
                libc::fcntl(fd, cmd, arg)
            }
        }
    };
    update_errno(ret)
}

pub unsafe extern "C" fn shim_fprintf(fp: *mut BionicFile, fmt: *const c_char, mut args: ...) -> c_int {
    let ap = va_ptr(&mut args);
    vfprintf((*fp).wrapped, fmt, ap)
}

pub unsafe extern "C" fn shim_fscanf(fp: *mut BionicFile, fmt: *const c_char, mut args: ...) -> c_int {
    let ap = va_ptr(&mut args);
    let r = vfscanf((*fp).wrapped, fmt, ap);
    (*fp)._flags = if libc::feof((*fp).wrapped) != 0 { 0x0020 } else { 0 };
    r
}
