#![allow(non_camel_case_types, unused)]

use std::ffi::c_void;

#[cfg(not(target_os = "macos"))]
extern "C" {
    #[link_name = "__errno_location"]
    fn glibc_errno_location() -> *mut i32;
}

#[cfg(target_os = "macos")]
extern "C" {
    #[link_name = "__error"]
    fn apple_error() -> *mut i32;
}

pub fn host_errno_location() -> *mut i32 {
    #[cfg(not(target_os = "macos"))]
    unsafe { glibc_errno_location() }
    #[cfg(target_os = "macos")]
    unsafe { apple_error() }
}

pub unsafe extern "C" fn __errno() -> *mut i32 {
    host_errno_location()
}

pub unsafe extern "C" fn __set_errno(val: i32) -> i32 {
    *host_errno_location() = val;
    val
}

pub(crate) fn sync_host_errno(r: i64) -> i64 {
    if r < 0 { unsafe { *__errno() = *host_errno_location(); } }
    r
}


/// Map a Darwin host errno code to the Bionic/Linux value the game was
/// compiled against. Values 1..34 mostly match; the network/thread/timeout
/// range diverges (e.g. Darwin ETIMEDOUT=60, Bionic=110).
#[cfg(target_os = "macos")]
pub fn to_bionic_errno(e: i32) -> i32 {
    if e <= 0 { return e; }
    match e {
        libc::EAGAIN => 11,
        libc::EDEADLK => 35,
        libc::EINPROGRESS => 115,
        libc::EALREADY => 114,
        libc::ENAMETOOLONG => 36,
        libc::ENOLCK => 37,
        libc::ENOSYS => 38,
        libc::ENOTEMPTY => 39,
        libc::ELOOP => 40,
        libc::ENOMSG => 42,
        libc::EIDRM => 43,
        libc::ENOSTR => 60,
        libc::ENODATA => 61,
        libc::ETIME => 62,
        libc::ENOSR => 63,
        libc::ENOLINK => 67,
        libc::EPROTO => 71,
        libc::EBADMSG => 74,
        libc::EOVERFLOW => 75,
        libc::EILSEQ => 84,
        libc::ENOTSOCK => 88,
        libc::EDESTADDRREQ => 89,
        libc::EMSGSIZE => 90,
        libc::EPROTOTYPE => 91,
        libc::ENOPROTOOPT => 92,
        libc::EPROTONOSUPPORT => 93,
        libc::EOPNOTSUPP => 95,
        libc::EPFNOSUPPORT => 96,
        libc::EAFNOSUPPORT => 97,
        libc::EADDRINUSE => 98,
        libc::EADDRNOTAVAIL => 99,
        libc::ENETDOWN => 100,
        libc::ENETUNREACH => 101,
        libc::ENETRESET => 102,
        libc::ECONNABORTED => 103,
        libc::ECONNRESET => 104,
        libc::ENOBUFS => 105,
        libc::EISCONN => 106,
        libc::ENOTCONN => 107,
        libc::ESHUTDOWN => 108,
        libc::ETOOMANYREFS => 109,
        libc::ETIMEDOUT => 110,
        libc::ECONNREFUSED => 111,
        libc::EHOSTDOWN => 112,
        libc::EHOSTUNREACH => 113,
        libc::ESTALE => 116,
        libc::EDQUOT => 122,
        libc::ECANCELED => 125,
        _ => e,
    }
}

#[cfg(not(target_os = "macos"))]
pub fn to_bionic_errno(e: i32) -> i32 { e }
