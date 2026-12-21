//! Reproducing tests for BUG_HUNT_REPORT.md C6 and C7.
//!
//! C6: Bionic LP64 `sem_t` is 16 bytes, glibc `sem_t` is 32 bytes. The shim
//! forwards `sem_init/post/wait/timedwait/destroy` straight to glibc. Also the
//! bionic entry points `sem_trywait`, `sem_getvalue`, `sem_clockwait` and
//! `sem_timedwait_monotonic_np` are missing from `SHIMMED_SYMBOLS`.
//!
//! C7: Bionic x86_64 `jmp_buf` is 88 bytes and `sigjmp_buf` is 96 bytes; glibc
//! `__jmp_buf_tag` is 200 bytes. `sigsetjmp(env, 1)` writes the full 128-byte
//! signal mask through offset 200. The shim also forwards setjmp/longjmp
//! through wrapper functions, which breaks longjmp's contract (it jumps back
//! into the already-returned shim frame).
//!
//! Canary tests contain the glibc write inside a padded test struct; the
//! round-trip tests that longjmp through the shim wrappers run in isolated
//! child test processes so UB/crashes don't kill the test runner.

// `get_shimmed_symbols_fill` resolves every shim symbol, including the
// `assert::abort` path which calls C++ demangler helpers.
#[link(name = "stdc++")]
extern "C" {}

use std::ffi::{c_char, c_void, CStr};
use std::io::Read;
use std::mem::size_of;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

const CANARY_BYTE: u8 = 0xA5;

// ============================================================
// C6 — bionic sem_t (16 B) vs glibc sem_t (32 B)
// ============================================================

/// Mirrors bionic LP64 `sem_t`: `unsigned int count; int __reserved[3];`
/// = 16 bytes, alignment 4/8.
#[repr(C, align(8))]
struct BionicSemWithCanary {
    /// First 16 bytes: the bionic `sem_t` object the game would allocate.
    sem: [u8; 16],
    /// Adjacent bytes in the caller's stack/struct. If glibc accesses its full
    /// 32-byte `sem_t`, this region is overwritten.
    canary: [u8; 64],
}

const SEM_CANARY: [u8; 64] = [CANARY_BYTE; 64];

#[repr(C)]
#[derive(Clone, Copy)]
struct ShimmedSymbol {
    name: *const c_char,
    value: *mut c_void,
}

extern "C" {
    fn get_shimmed_symbols_len() -> usize;
    fn get_shimmed_symbols_fill(buf: *mut ShimmedSymbol);
}

#[test]
fn c6_bionic_sem_t_size_and_glibc_overflow_assumption() {
    assert_eq!(
        size_of::<[u8; 16]>(),
        16,
        "bionic sem_t on LP64 is 16 bytes (count + 3 reserved ints)"
    );
    assert_eq!(
        size_of::<BionicSemWithCanary>(),
        16 + 64,
        "canary must immediately follow the 16-byte bionic sem_t"
    );
    assert_eq!(
        size_of::<libc::sem_t>(),
        32,
        "host glibc sem_t is expected to be 32 bytes on x86_64 LP64"
    );
}

#[test]
fn c6_sem_ops_do_not_overflow_bionic_16_byte_sem_t() {
    let mut storage = BionicSemWithCanary {
        sem: [0u8; 16],
        canary: SEM_CANARY,
    };
    let sem_ptr = storage.sem.as_mut_ptr() as *mut libc::sem_t;

    let mut first_corrupt: Option<&'static str> = None;

    fn note(stage: &'static str, storage: &BionicSemWithCanary, first: &mut Option<&'static str>) {
        if first.is_none() && storage.canary != SEM_CANARY {
            *first = Some(stage);
        }
    }

    // Exercise every sem entry point the shim exports for C6.
    let init_rc = unsafe { libc_shim::misc::sem_init(sem_ptr, 0, 0) };
    note("sem_init", &storage, &mut first_corrupt);

    let post1_rc = unsafe { libc_shim::misc::sem_post(sem_ptr) };
    note("sem_post", &storage, &mut first_corrupt);

    let wait_rc = unsafe { libc_shim::misc::sem_wait(sem_ptr) };
    note("sem_wait", &storage, &mut first_corrupt);

    let post2_rc = unsafe { libc_shim::misc::sem_post(sem_ptr) };
    note("sem_post(2)", &storage, &mut first_corrupt);

    let mut deadline: libc::timespec = unsafe { std::mem::zeroed() };
    unsafe {
        assert_eq!(
            libc::clock_gettime(libc::CLOCK_REALTIME, &mut deadline),
            0,
            "clock_gettime failed"
        );
    }
    deadline.tv_sec += 5;
    let timedwait_rc = unsafe { libc_shim::misc::sem_timedwait(sem_ptr, &deadline) };
    note("sem_timedwait", &storage, &mut first_corrupt);

    let destroy_rc = unsafe { libc_shim::misc::sem_destroy(sem_ptr) };
    note("sem_destroy", &storage, &mut first_corrupt);

    let canary_hex: Vec<String> = storage
        .canary
        .iter()
        .take(16)
        .map(|b| format!("{:02x}", b))
        .collect();

    assert!(
        first_corrupt.is_none(),
        "BUG CONFIRMED (C6): glibc sem_t (32 bytes) overwrote the 16-byte bionic \
         sem_t buffer / adjacent canary during `{}`; canary[0..16]={:?} (expected {:02x})",
        first_corrupt.unwrap(),
        canary_hex,
        CANARY_BYTE
    );

    assert_eq!(init_rc, 0, "sem_init failed");
    assert_eq!(post1_rc, 0, "sem_post(1) failed");
    assert_eq!(wait_rc, 0, "sem_wait failed");
    assert_eq!(post2_rc, 0, "sem_post(2) failed");
    assert_eq!(timedwait_rc, 0, "sem_timedwait on posted semaphore failed");
    assert_eq!(destroy_rc, 0, "sem_destroy failed");
}

/// The game linker resolves its imports against `SHIMMED_SYMBOLS`. Bionic
/// exports these semaphore entry points, but the shim omits them.
#[test]
fn c6_bionic_sem_entry_points_are_exported() {
    let len = unsafe { get_shimmed_symbols_len() };
    let mut buf = vec![
        ShimmedSymbol {
            name: std::ptr::null(),
            value: std::ptr::null_mut(),
        };
        len
    ];
    unsafe { get_shimmed_symbols_fill(buf.as_mut_ptr()) };
    let names: Vec<&str> = buf
        .iter()
        .map(|s| unsafe { CStr::from_ptr(s.name) }.to_str().unwrap_or(""))
        .collect();

    let required = [
        "sem_init",
        "sem_destroy",
        "sem_wait",
        "sem_post",
        "sem_timedwait",
        "sem_trywait",
        "sem_getvalue",
        "sem_clockwait",
        "sem_timedwait_monotonic_np",
    ];
    let missing: Vec<&str> = required
        .iter()
        .copied()
        .filter(|name| !names.contains(name))
        .collect();

    assert!(
        missing.is_empty(),
        "BUG CONFIRMED (C6): bionic semaphore symbols missing from SHIMMED_SYMBOLS: {:?}",
        missing
    );
}

// ============================================================
// C7 — bionic jmp_buf (88 B) / sigjmp_buf (96 B) vs glibc 200 B
// ============================================================

/// Bionic x86_64 `jmp_buf` is `long[11]` = 88 bytes; glibc's
/// `struct __jmp_buf_tag` is 200 bytes.
#[repr(C, align(8))]
struct BionicJmpBuf88WithCanary {
    buf: [u8; 88],
    canary: [u8; 128],
}

/// Bionic x86_64 `sigjmp_buf` is `long[12]` = 96 bytes.
#[repr(C, align(8))]
struct BionicSigJmpBuf96WithCanary {
    buf: [u8; 96],
    canary: [u8; 128],
}

const JMP_CANARY: [u8; 128] = [CANARY_BYTE; 128];

fn canary_hex(canary: &[u8]) -> Vec<String> {
    canary.iter().take(24).map(|b| format!("{:02x}", b)).collect()
}

#[test]
fn c7_bionic_jmp_buf_88_setjmp_does_not_overflow() {
    let mut storage = BionicJmpBuf88WithCanary {
        buf: [0u8; 88],
        canary: JMP_CANARY,
    };
    let env = storage.buf.as_mut_ptr() as *mut libc_shim::jmp_buf;

    let rc = unsafe { libc_shim::misc::setjmp(env) };
    assert_eq!(rc, 0, "initial setjmp must return 0");

    assert_eq!(
        storage.canary,
        JMP_CANARY,
        "BUG CONFIRMED (C7): glibc jmp_buf write exceeded the 88-byte bionic \
         jmp_buf and clobbered the canary; canary[0..24]={:?}",
        canary_hex(&storage.canary)
    );
}

#[test]
fn c7_bionic_sigjmp_buf_96_sigsetjmp_does_not_overflow() {
    let mut storage = BionicSigJmpBuf96WithCanary {
        buf: [0u8; 96],
        canary: JMP_CANARY,
    };
    let env = storage.buf.as_mut_ptr() as *mut libc_shim::sigjmp_buf;

    // savesigs = 1 makes glibc write the full 128-byte signal mask (through
    // byte 200 of __jmp_buf_tag) past bionic's 96-byte sigjmp_buf.
    let rc = unsafe { libc_shim::misc::sigsetjmp(env, 1) };
    assert_eq!(rc, 0, "initial sigsetjmp must return 0");

    assert_eq!(
        storage.canary,
        JMP_CANARY,
        "BUG CONFIRMED (C7): glibc sigsetjmp(env, 1) wrote the 128-byte signal mask \
         past the 96-byte bionic sigjmp_buf into the canary; canary[0..24]={:?}",
        canary_hex(&storage.canary)
    );
}

// ---- Round-trip tests run in isolated child processes (longjmp through the
// ---- shim wrapper jumps into an already-returned frame on current code).

const C7_CHILD_ENV: &str = "C7_CHILD";

fn run_child_expect_success(test_name: &str, timeout: Duration) {
    let exe = std::env::current_exe().expect("current_exe");
    let mut child = Command::new(exe)
        .args([
            "--exact",
            test_name,
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(C7_CHILD_ENV, "1")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn c7 child test process");

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait().expect("try_wait") {
            Some(status) => {
                let mut out = String::new();
                let mut err = String::new();
                if let Some(mut s) = child.stdout.take() {
                    let _ = s.read_to_string(&mut out);
                }
                if let Some(mut s) = child.stderr.take() {
                    let _ = s.read_to_string(&mut err);
                }
                assert!(
                    status.success(),
                    "BUG CONFIRMED (C7): child `{}` failed ({:?}) — \
                     setjmp/longjmp round-trip via shim exports broken\n\
                     stdout:\n{}\nstderr:\n{}",
                    test_name,
                    status,
                    out,
                    err
                );
                return;
            }
            None => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!(
                        "BUG CONFIRMED (C7): child `{}` timed out after {:?}",
                        test_name, timeout
                    );
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }
    }
}

#[test]
fn c7_setjmp_longjmp_round_trip() {
    run_child_expect_success(
        "c7_child_setjmp_longjmp_round_trip",
        Duration::from_secs(15),
    );
}

#[test]
fn c7_sigsetjmp_siglongjmp_round_trip() {
    run_child_expect_success(
        "c7_child_sigsetjmp_siglongjmp_round_trip",
        Duration::from_secs(15),
    );
}

#[test]
#[ignore]
fn c7_child_setjmp_longjmp_round_trip() {
    if std::env::var(C7_CHILD_ENV).as_deref() != Ok("1") {
        return;
    }
    let mut storage = BionicJmpBuf88WithCanary {
        buf: [0u8; 88],
        canary: JMP_CANARY,
    };
    let env = storage.buf.as_mut_ptr() as *mut libc_shim::jmp_buf;

    let rc = unsafe { libc_shim::misc::setjmp(env) };
    if rc == 0 {
        unsafe { libc_shim::misc::longjmp(env, 42) };
    }
    assert_eq!(
        rc, 42,
        "BUG CONFIRMED (C7): setjmp/longjmp via shim exports did not round-trip \
         (setjmp returned {} instead of 42); longjmp jumped into the dead shim \
         wrapper frame",
        rc
    );
    assert_eq!(
        storage.canary,
        JMP_CANARY,
        "BUG CONFIRMED (C7): jmp_buf canary overwritten; canary[0..24]={:?}",
        canary_hex(&storage.canary)
    );
}

#[test]
#[ignore]
fn c7_child_sigsetjmp_siglongjmp_round_trip() {
    if std::env::var(C7_CHILD_ENV).as_deref() != Ok("1") {
        return;
    }
    let mut storage = BionicSigJmpBuf96WithCanary {
        buf: [0u8; 96],
        canary: JMP_CANARY,
    };
    let env = storage.buf.as_mut_ptr() as *mut libc_shim::sigjmp_buf;

    let rc = unsafe { libc_shim::misc::sigsetjmp(env, 1) };
    if rc == 0 {
        unsafe { libc_shim::misc::siglongjmp(env, 7) };
    }
    assert_eq!(
        rc, 7,
        "BUG CONFIRMED (C7): sigsetjmp/siglongjmp via shim exports did not \
         round-trip (returned {} instead of 7)",
        rc
    );
    assert_eq!(
        storage.canary,
        JMP_CANARY,
        "BUG CONFIRMED (C7): sigjmp_buf canary overwritten; canary[0..24]={:?}",
        canary_hex(&storage.canary)
    );
}
