//! C1 repro: the linker registers `"dlerror"` as `get_dlerror`, a Rust-ABI
//! `fn() -> String`, but C callers invoke it as `char *dlerror(void)`.
//!
//! On x86_64 a Rust function returning an aggregate (`String`, 24 bytes) takes
//! a hidden `sret` pointer in `rdi` and returns it in `rax`. A C caller does
//! not pass any arguments, so `rdi` holds arbitrary garbage; the callee writes
//! the `String` into whatever `rdi` points at and returns that pointer as if it
//! were a `char*`.
//!
//! The worker below calls the actual exported function pointer through a
//! `naked` trampoline that sets `rdi` to a canary buffer before the call. If
//! the exported symbol really is Rust-ABI `fn() -> String`, the canary buffer
//! is overwritten (or the returned pointer is not a C string). We run the call
//! in a child test-binary process so any unexpected crash/UB cannot take down
//! the test harness.

#![cfg(target_arch = "x86_64")]

use std::ffi::{c_char, c_void};
use std::process::Command;

const WORKER_ENV: &str = "LINKER_C1_WORKER";
const WORKER_TEST: &str = "c1_worker_entry";

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "C" fn call_noargs_with_rdi(f: *const (), rdi_value: usize) -> *mut c_char {
    core::arch::naked_asm!(
        "mov rax, rdi",   // f
        "mov rdi, rsi",   // poison rdi with caller-chosen value (C caller has no args)
        "sub rsp, 8",     // keep SysV stack alignment before call
        "call rax",
        "add rsp, 8",
        "ret",
    );
}

/// Read a NUL-terminated C string with a hard upper bound. Returns `None` if
/// no NUL byte appears within `max` bytes.
unsafe fn bounded_c_string(ptr: *const c_char, max: usize) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    let mut bytes = Vec::new();
    for i in 0..max {
        let b = unsafe { *(ptr as *const u8).add(i) };
        if b == 0 {
            return Some(String::from_utf8_lossy(&bytes).into_owned());
        }
        bytes.push(b);
    }
    None
}

fn worker_body() {
    linker::init();
    let syms = linker::libdl::get_dl_symbols();
    let dlerror_ptr = *syms.get("dlerror").expect("dlerror symbol registered");
    let dlopen_ptr = *syms.get("dlopen").expect("dlopen symbol registered");
    let dlopen: unsafe extern "C" fn(*const c_char, i32) -> *mut c_void =
        unsafe { std::mem::transmute(dlopen_ptr) };

    // Case 1: no error pending. A C `char *dlerror(void)` must return NULL (or
    // at worst a valid NUL-terminated C string) and MUST NOT write through
    // `rdi`, because C callers do not initialize the hidden sret register.
    let mut guard = [0xA5u8; 64];
    let ret = unsafe { call_noargs_with_rdi(dlerror_ptr as *const (), guard.as_mut_ptr() as usize) };
    if let Some(pos) = guard.iter().position(|&b| b != 0xA5) {
        panic!(
            "C1 reproduced: calling exported `dlerror` through the C ABI (no args) wrote to the \
             hidden Rust `sret` pointer in rdi: guard byte {} changed from 0xA5 to 0x{:02x}. \
             The symbol is a Rust-ABI `fn() -> String`, not `extern \"C\" fn() -> char*`.",
            pos, guard[pos]
        );
    }
    assert!(
        ret.is_null() || unsafe { bounded_c_string(ret, 512) }.is_some(),
        "dlerror() with no pending error returned a non-null pointer that is not a \
         NUL-terminated C string within 512 bytes"
    );

    // Case 2: after a failed dlopen, dlerror() must return a valid NUL-terminated
    // C error string.
    let r = unsafe { dlopen(std::ptr::null(), 0) };
    assert!(r.is_null(), "dlopen(NULL) should fail");
    let mut guard2 = [0x5Au8; 64];
    let ret2 = unsafe { call_noargs_with_rdi(dlerror_ptr as *const (), guard2.as_mut_ptr() as usize) };
    if let Some(pos) = guard2.iter().position(|&b| b != 0x5A) {
        panic!(
            "C1 reproduced: calling exported `dlerror` through the C ABI after a failed dlopen \
             wrote to the hidden `sret` pointer in rdi (guard byte {} changed from 0x5A to 0x{:02x}).",
            pos, guard2[pos]
        );
    }
    assert!(
        !ret2.is_null(),
        "dlerror() after a failed dlopen must return a non-null C error string"
    );
    let msg = unsafe { bounded_c_string(ret2, 512) }
        .unwrap_or_else(|| panic!("dlerror() returned a non-null pointer with no NUL within 512 bytes"));
    assert!(
        msg.contains("dlopen"),
        "dlerror() message should describe the dlopen failure, got {:?}",
        msg
    );

    // Case 3: reading dlerror() clears the pending error.
    let mut guard3 = [0x3Cu8; 64];
    let ret3 = unsafe { call_noargs_with_rdi(dlerror_ptr as *const (), guard3.as_mut_ptr() as usize) };
    if let Some(pos) = guard3.iter().position(|&b| b != 0x3C) {
        panic!(
            "C1 reproduced: calling exported `dlerror` through the C ABI on the clear path wrote \
             to the hidden `sret` pointer in rdi (guard byte {} changed from 0x3C to 0x{:02x}).",
            pos, guard3[pos]
        );
    }
    let cleared = ret3.is_null()
        || unsafe { bounded_c_string(ret3, 512) }
            .map(|s| s.is_empty())
            .unwrap_or(false);
    assert!(
        cleared,
        "dlerror() should return NULL/empty after the pending error was read"
    );
}

#[test]
fn c1_dlerror_exported_with_c_abi() {
    if std::env::var_os(WORKER_ENV).is_some() {
        worker_body();
        return;
    }

    let exe = std::env::current_exe().expect("current_exe");
    let output = Command::new(exe)
        .args(["--exact", WORKER_TEST, "--nocapture"])
        .env(WORKER_ENV, "1")
        .output()
        .expect("failed to spawn worker test binary");

    if !output.status.success() {
        panic!(
            "C1 reproduced: exported `dlerror` is not a C-ABI `char* dlerror(void)` \
             (child worker failed with status {:?})\n--- child stdout ---\n{}\n--- child stderr ---\n{}",
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

/// Helper test target invoked only as a child process by
/// `c1_dlerror_exported_with_c_abi`. It is a no-op in a normal test run.
#[test]
fn c1_worker_entry() {
    if std::env::var_os(WORKER_ENV).is_none() {
        return;
    }
    worker_body();
}
