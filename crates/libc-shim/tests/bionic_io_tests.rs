//! Tests for the bionic open/fcntl/ioctl/path-rewrite fixes.
//!
//! The old shims accepted a fixed two-argument open/fcntl/ioctl signature,
//! dropping the variadic third argument (file mode, fcntl arg, ioctl arg),
//! and the filesystem rewrite rules were never consulted by the wrappers.
//!
//! `get_shimmed_symbols_fill` resolves every symbol including the
//! `assert::abort` path which references C++ demangler symbols.
#[link(name = "stdc++")]
extern "C" {}

use std::ffi::{c_char, c_int, c_void, CString};
use std::os::unix::fs::PermissionsExt;

#[test]
fn shim_open_honours_mode_and_variadic_arg() {
    let dir = std::env::temp_dir().join(format!("mcpelauncher-bionic-io-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join("created.bin");
    let _ = std::fs::remove_file(&file);
    let path = CString::new(file.to_str().unwrap()).unwrap();
    let flags = libc::O_CREAT | libc::O_WRONLY | libc::O_TRUNC;
    let mode: c_int = 0o600;
    let fd = unsafe { libc_shim::variadic::shim_open(path.as_ptr(), flags, mode) };
    assert!(fd >= 0, "shim_open failed: {}", std::io::Error::last_os_error());
    unsafe { libc::close(fd) };
    let perms = std::fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(perms, 0o600, "open mode argument was dropped or ignored");
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_dir(&dir);
}

#[test]
fn shim_fcntl_passes_arg_and_translates_flags() {
    let dir = std::env::temp_dir().join(format!("mcpelauncher-bionic-fcntl-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join("fcntl.bin");
    let path = CString::new(file.to_str().unwrap()).unwrap();
    let fd = unsafe { libc::open(path.as_ptr(), libc::O_CREAT | libc::O_RDWR, 0o600) };
    assert!(fd >= 0);

    // Bionic F_SETFL = 4, O_NONBLOCK = 04000.
    let r = unsafe { libc_shim::variadic::shim_fcntl(fd, 4, 0o4000 as c_int) };
    assert_eq!(r, 0, "SETFL failed: {}", std::io::Error::last_os_error());
    // Bionic F_GETFL = 3 should report O_NONBLOCK back.
    let flags = unsafe { libc_shim::variadic::shim_fcntl(fd, 3) };
    assert!(flags >= 0);
    assert_ne!(flags & 0o4000, 0, "GETFL did not report O_NONBLOCK (got {:#o})", flags);
    // F_SETFD = 2 must forward the argument, not leave it garbage.
    let r = unsafe { libc_shim::variadic::shim_fcntl(fd, 2, 1 as c_int) };
    assert_eq!(r, 0);
    let fdflags = unsafe { libc_shim::variadic::shim_fcntl(fd, 1) };
    assert_eq!(fdflags & libc::FD_CLOEXEC, libc::FD_CLOEXEC);

    unsafe { libc::close(fd) };
    let _ = std::fs::remove_file(&file);
    let _ = std::fs::remove_dir(&dir);
}

#[test]
fn shim_ioctl_passes_fionbio_arg() {
    let mut fds = [0i32; 2];
    let r = unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) };
    assert_eq!(r, 0);
    let one: c_int = 1;
    let r = unsafe {
        libc_shim::variadic::shim_ioctl(
            fds[0],
            0x5421, // FIONBIO
            &one as *const c_int as *mut c_void,
        )
    };
    assert_eq!(r, 0, "FIONBIO ioctl failed: {}", std::io::Error::last_os_error());
    let flags = unsafe { libc::fcntl(fds[0], libc::F_GETFL) };
    assert_ne!(flags & libc::O_NONBLOCK, 0, "FIONBIO did not set O_NONBLOCK");
    unsafe {
        libc::close(fds[0]);
        libc::close(fds[1]);
    }
}

#[test]
fn filesystem_rewrite_rules_are_wired_into_wrappers() {
    unsafe { libc_shim::file::init_standard_files() };
    let base = std::env::temp_dir().join(format!("mcpelauncher-bionic-rewrite-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&base).unwrap();
    let real_file = base.join("probe.txt");
    std::fs::write(&real_file, b"probe").unwrap();

    // Map /bionic-virtual -> <base>, then access the file through the virtual
    // path via open / stat / fopen wrappers.
    libc_shim::path_rewrite::set_rules(&[(
        "/bionic-virtual".to_string(),
        base.to_string_lossy().into_owned(),
    )]);
    let virtual_file = CString::new("/bionic-virtual/probe.txt").unwrap();

    let fd = unsafe {
        libc_shim::variadic::shim_open(
            virtual_file.as_ptr(),
            libc::O_RDONLY,
        )
    };
    assert!(fd >= 0, "shim_open did not rewrite path: {}", std::io::Error::last_os_error());
    unsafe { libc::close(fd) };

    // stat wrapper
    let mut st: libc_shim::types::HostStat = unsafe { std::mem::zeroed() };
    let r = unsafe { libc_shim::stat::stat(virtual_file.as_ptr(), &mut st) };
    assert_eq!(r, 0, "shim stat did not rewrite path: {}", std::io::Error::last_os_error());
    assert_eq!(st.st_size, 5);

    // fopen wrapper
    let mode = CString::new("rb").unwrap();
    let f = unsafe { libc_shim::file::fopen(virtual_file.as_ptr(), mode.as_ptr()) };
    assert!(!f.is_null(), "file::fopen did not rewrite path");
    unsafe { libc_shim::file::fclose(f) };

    // __open_2 wrapper
    let fd = unsafe { libc_shim::unistd::__open_2(virtual_file.as_ptr(), libc::O_RDONLY) };
    assert!(fd >= 0, "__open_2 did not rewrite path: {}", std::io::Error::last_os_error());
    unsafe { libc::close(fd) };

    let _ = std::fs::remove_dir_all(&base);
}

#[allow(dead_code)]
fn _assert_c_char(_: *const c_char) {}
