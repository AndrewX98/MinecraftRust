//! bionic pthread compatibility layer.
//! bionic's pthread types are fixed-size int32 arrays that wrap heap-allocated
//! glibc pthread objects.  The first 4 bytes store an init-value tag; the
//! remaining bytes store a pointer to the real glibc object at offset 8 (LP64).
#![allow(non_camel_case_types, dead_code)]

use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use crate::types::*;

// ── payload pointer helpers ──
// The payload pointer is stored at the first 8-byte-aligned address
// strictly >= base + sizeof(int32_t).  This matches the C++ shim's
// get_payload_pointer() which does:
//   v = (uintptr_t)p + header_size + pointer_alignment - 1;
//   v &= -pointer_alignment;
// On LP64: header_size=4, pointer_alignment=8 → v = (base + 11) & ~7.
// This ensures the first 4 bytes (the static init value) are never
// overwritten even when the struct is at a 4-aligned address.

fn payload_addr<T>(obj: *const T) -> *mut AtomicUsize {
    let base = obj as usize;
    // C++ equivalent: (base + sizeof(int32_t) + alignof(atomic_uintptr_t) - 1) & -alignof(atomic_uintptr_t)
    let addr = (base + 11) & !7;
    addr as *mut AtomicUsize
}

fn load_payload<T>(obj: *const T) -> usize {
    let p = payload_addr(obj);
    unsafe { (*p).load(Ordering::Relaxed) }
}

fn store_payload<T>(obj: *const T, val: usize) {
    let p = payload_addr(obj);
    unsafe { (*p).store(val, Ordering::Release); }
}

fn try_init_payload<T>(obj: *const T, val: usize) -> bool {
    let p = payload_addr(obj);
    unsafe {
        (*p).compare_exchange(0, val, Ordering::Acquire, Ordering::Relaxed).is_ok()
    }
}

fn is_initialized(v: usize) -> bool { v != 0 }

const MUTEX_INIT_NORMAL: i32 = 0;
const MUTEX_INIT_RECURSIVE: i32 = 0x4000;
const MUTEX_INIT_ERRORCHECK: i32 = 0x8000;

fn to_host_mutex(m: *const bionic_pthread_mutex_t) -> *mut libc::pthread_mutex_t {
    let v = load_payload(m);
    if is_initialized(v) {
        return v as *mut libc::pthread_mutex_t;
    }
    let init_val = unsafe { (*m).data[0] };
    let host = unsafe { libc::malloc(std::mem::size_of::<libc::pthread_mutex_t>()) as *mut libc::pthread_mutex_t };
    if host.is_null() { return std::ptr::null_mut(); }
    let mut attr: libc::pthread_mutexattr_t = unsafe { std::mem::zeroed() };
    unsafe { libc::pthread_mutexattr_init(&mut attr) };
    let kind = match init_val {
        MUTEX_INIT_RECURSIVE => libc::PTHREAD_MUTEX_RECURSIVE,
        MUTEX_INIT_ERRORCHECK => libc::PTHREAD_MUTEX_ERRORCHECK,
        _ => libc::PTHREAD_MUTEX_NORMAL,
    };
    unsafe { libc::pthread_mutexattr_settype(&mut attr, kind) };
    let ret = unsafe { libc::pthread_mutex_init(host, &attr) };
    unsafe { libc::pthread_mutexattr_destroy(&mut attr) };
    if ret != 0 { unsafe { libc::free(host as *mut c_void) }; return std::ptr::null_mut(); }
    if try_init_payload(m, host as usize) {
        host
    } else {
        let existing = load_payload(m) as *mut libc::pthread_mutex_t;
        unsafe { libc::pthread_mutex_destroy(host); libc::free(host as *mut c_void); }
        existing
    }
}

// Host condition variables are always created with CLOCK_MONOTONIC on Linux
// (matching the clock the game uses for timed waits). The wrapper remembers
// which clock callers expect for pthread_cond_timedwait (bionic defaults to
// CLOCK_REALTIME; PTHREAD_COND_INITIALIZER_MONOTONIC_NP / condattr_setclock
// select monotonic), and timed waits convert the deadline to the host clock.
#[repr(C)]
struct HostCond {
    cond: libc::pthread_cond_t,
    clock: u32,
}

const COND_CLOCK_REALTIME: u32 = 0;
const COND_CLOCK_MONOTONIC: u32 = 1;
const COND_CLOCK_BOOTTIME: u32 = 7;

fn host_cond_clock() -> u32 {
    #[cfg(not(target_os = "macos"))]
    { COND_CLOCK_MONOTONIC }
    #[cfg(target_os = "macos")]
    { COND_CLOCK_REALTIME }
}

fn clock_id(v: u32) -> libc::clockid_t {
    match v {
        1 => libc::CLOCK_MONOTONIC,
        // macOS has no CLOCK_BOOTTIME; map it to CLOCK_MONOTONIC like
        // `to_host_clock_type` does.
        #[cfg(not(target_os = "macos"))]
        7 => libc::CLOCK_BOOTTIME,
        #[cfg(target_os = "macos")]
        7 => libc::CLOCK_MONOTONIC,
        _ => libc::CLOCK_REALTIME,
    }
}

unsafe fn init_host_cond_into(cond: *mut libc::pthread_cond_t) -> i32 {
    #[cfg(not(target_os = "macos"))]
    {
        let mut hattr: libc::pthread_condattr_t = std::mem::zeroed();
        libc::pthread_condattr_init(&mut hattr);
        libc::pthread_condattr_setclock(&mut hattr, libc::CLOCK_MONOTONIC);
        let ret = libc::pthread_cond_init(cond, &hattr);
        libc::pthread_condattr_destroy(&mut hattr);
        ret
    }
    #[cfg(target_os = "macos")]
    {
        libc::pthread_cond_init(cond, std::ptr::null())
    }
}

unsafe fn alloc_host_cond(clock: u32) -> *mut HostCond {
    let mut hc = Box::new(HostCond { cond: std::mem::zeroed(), clock });
    let ret = init_host_cond_into(&mut hc.cond as *mut libc::pthread_cond_t);
    if ret != 0 { return std::ptr::null_mut(); }
    Box::into_raw(hc)
}

fn to_host_cond(c: *const bionic_pthread_cond_t) -> *mut libc::pthread_cond_t {
    let v = load_payload(c);
    if is_initialized(v) { return v as *mut libc::pthread_cond_t; }
    // Bionic static initializer: PTHREAD_COND_INITIALIZER_MONOTONIC_NP has
    // bit 1 set in the first word; PTHREAD_COND_INITIALIZER is all zeros.
    let init_word = unsafe { (*c).data[0] };
    let clock = if (init_word & (1 << 1)) != 0 { COND_CLOCK_MONOTONIC } else { COND_CLOCK_REALTIME };
    let host = unsafe { alloc_host_cond(clock) };
    if host.is_null() { return std::ptr::null_mut(); }
    if try_init_payload(c, host as usize) {
        host as *mut libc::pthread_cond_t
    } else {
        let existing = load_payload(c) as *mut libc::pthread_cond_t;
        unsafe { libc::pthread_cond_destroy(&mut (*host).cond); drop(Box::from_raw(host)); }
        existing
    }
}

unsafe fn host_cond_clock_of(c: *mut libc::pthread_cond_t) -> u32 {
    (*(c as *const HostCond)).clock
}

fn to_host_rwlock(r: *const bionic_pthread_rwlock_t) -> *mut libc::pthread_rwlock_t {
    let v = load_payload(r);
    if is_initialized(v) { return v as *mut libc::pthread_rwlock_t; }
    let host = unsafe { libc::malloc(std::mem::size_of::<libc::pthread_rwlock_t>()) as *mut libc::pthread_rwlock_t };
    if host.is_null() { return std::ptr::null_mut(); }
    let ret = unsafe { libc::pthread_rwlock_init(host, std::ptr::null()) };
    if ret != 0 { unsafe { libc::free(host as *mut c_void) }; return std::ptr::null_mut(); }
    if try_init_payload(r, host as usize) {
        host
    } else {
        let existing = load_payload(r) as *mut libc::pthread_rwlock_t;
        unsafe { libc::pthread_rwlock_destroy(host); libc::free(host as *mut c_void); }
        existing
    }
}

// ── clock type conversion ──

#[repr(u32)]
pub enum clock_type {
    REALTIME = 0,
    MONOTONIC = 1,
    BOOTTIME = 7,
}

pub fn to_host_clock_type(ct: clock_type) -> libc::clockid_t {
    match ct {
        clock_type::REALTIME => libc::CLOCK_REALTIME,
        clock_type::MONOTONIC => libc::CLOCK_MONOTONIC,
        // macOS has no CLOCK_BOOTTIME; CLOCK_MONOTONIC is the closest match
        #[cfg(not(target_os = "macos"))]
        clock_type::BOOTTIME => libc::CLOCK_BOOTTIME,
        #[cfg(target_os = "macos")]
        clock_type::BOOTTIME => libc::CLOCK_MONOTONIC,
    }
}

// ── sched_policy ──

pub fn to_host_sched_policy(sp: i32) -> i32 {
    match sp {
        0 => libc::SCHED_OTHER,
        _ => libc::SCHED_OTHER,
    }
}

pub fn from_host_sched_policy(sp: i32) -> i32 {
    match sp {
        libc::SCHED_OTHER => 0,
        _ => -1,
    }
}

// ── ThreadMover (port of C++ thread_mover.cpp) ──
// The C++ launcher runs the game's first thread (spawned by
// GameActivity_onCreate) on the REAL main thread: pthread_create is hooked,
// the first thread created by the start thread is captured into a promise,
// and executeMainThread runs it. Without this the game runs on a spawned
// thread and thread-identity-sensitive game code (subsystem scheduling,
// looper affinity) behaves differently — and flakily — vs C++.
use std::sync::{mpsc, OnceLock};
use std::sync::atomic::AtomicBool;

type CapturedThread = (usize, usize); // (start_routine ptr, arg ptr)

struct MoverChannel {
    tx: mpsc::Sender<CapturedThread>,
    rx: std::sync::Mutex<Option<mpsc::Receiver<CapturedThread>>>,
}

static MOVER_ARMED: AtomicBool = AtomicBool::new(false);
static MOVER_STARTER_TID: AtomicUsize = AtomicUsize::new(0);
static MOVER_DONE: AtomicBool = AtomicBool::new(false);
static MOVER_CHAN: OnceLock<MoverChannel> = OnceLock::new();

fn mover_chan() -> &'static MoverChannel {
    MOVER_CHAN.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        MoverChannel { tx, rx: std::sync::Mutex::new(Some(rx)) }
    })
}

/// Arm the capture from the start thread (call on the helper thread right
/// before GameActivity_onCreate). Mirrors ThreadMover::storeStartThreadId.
pub fn thread_mover_arm() {
    mover_chan();
    MOVER_STARTER_TID.store(unsafe { libc::pthread_self() } as usize, Ordering::SeqCst);
    MOVER_DONE.store(false, Ordering::SeqCst);
    MOVER_ARMED.store(true, Ordering::SeqCst);
}

/// Block the true main thread until the game thread is captured, then return
/// it. Mirrors the wait half of ThreadMover::executeMainThread.
pub fn thread_mover_take_captured() -> CapturedThread {
    let chan = mover_chan();
    let rx = chan.rx.lock().unwrap().take().expect("thread_mover: captured receiver already taken");
    rx.recv().expect("thread_mover: game thread was never captured")
}

fn thread_mover_try_capture(
    start: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    arg: *mut c_void,
) -> bool {
    let f = match start {
        Some(f) => f as usize,
        None => return false,
    };
    if !MOVER_ARMED.load(Ordering::SeqCst) || MOVER_DONE.load(Ordering::SeqCst) {
        return false;
    }
    let me = unsafe { libc::pthread_self() } as usize;
    if me != MOVER_STARTER_TID.load(Ordering::SeqCst) {
        return false;
    }
    if MOVER_DONE.compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst).is_err() {
        return false;
    }
    mover_chan().tx.send((f, arg as usize)).is_ok()
}

// ── public API: thread management ──

pub unsafe extern "C" fn pthread_create(
    thread: *mut libc::pthread_t,
    attr: *const bionic_pthread_attr_t,
    start: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    arg: *mut c_void,
) -> i32 {
    // ThreadMover: first thread spawned by the start thread runs on the true
    // main thread instead (mirrors C++ hookLibC lambda, which returns 0
    // without creating a thread; the out-param is left untouched, like C++).
    if thread_mover_try_capture(start, arg) {
        log::info!("thread_mover: captured game thread, will run on main thread");
        return 0;
    }
    let mut host_attr: libc::pthread_attr_t = std::mem::zeroed();
    libc::pthread_attr_init(&mut host_attr);
    if !attr.is_null() {
        let b = &*attr;
        libc::pthread_attr_setdetachstate(&mut host_attr, if (b.flags & 1) != 0 { libc::PTHREAD_CREATE_DETACHED } else { libc::PTHREAD_CREATE_JOINABLE });
        if b.stack_size > 0 { libc::pthread_attr_setstacksize(&mut host_attr, b.stack_size); }
        if b.sched_priority != 0 {
            let mut param: libc::sched_param = std::mem::zeroed();
            param.sched_priority = b.sched_priority;
            libc::pthread_attr_setschedparam(&mut host_attr, &param);
        }
    }
    let start_fn = match start {
        Some(f) => std::mem::transmute::<unsafe extern "C" fn(*mut c_void) -> *mut c_void, extern "C" fn(*mut c_void) -> *mut c_void>(f),
        None => return libc::EINVAL,
    };
    let ret = libc::pthread_create(thread, &host_attr, start_fn, arg);
    libc::pthread_attr_destroy(&mut host_attr);
    ret as i32
}

pub unsafe extern "C" fn pthread_join(thread: libc::pthread_t, retval: *mut *mut c_void) -> i32 {
    libc::pthread_join(thread, retval)
}

pub unsafe extern "C" fn pthread_detach(thread: libc::pthread_t) -> i32 {
    libc::pthread_detach(thread)
}

pub unsafe extern "C" fn pthread_kill(thread: libc::pthread_t, sig: i32) -> i32 {
    crate::errno::to_bionic_errno(libc::pthread_kill(thread, crate::signal_::to_host_signal_opt(sig)))
}

pub unsafe extern "C" fn pthread_self() -> libc::pthread_t {
    libc::pthread_self()
}

pub unsafe extern "C" fn pthread_equal(t1: libc::pthread_t, t2: libc::pthread_t) -> i32 {
    libc::pthread_equal(t1, t2)
}

pub unsafe extern "C" fn pthread_atfork(
    prepare: Option<unsafe extern "C" fn()>,
    parent: Option<unsafe extern "C" fn()>,
    child: Option<unsafe extern "C" fn()>,
) -> i32 {
    libc::pthread_atfork(prepare, parent, child)
}

// ── schedparam ──

pub unsafe extern "C" fn pthread_setschedparam(
    thread: libc::pthread_t,
    policy: i32,
    param: *const bionic_sched_param,
) -> i32 {
    let hpolicy = to_host_sched_policy(policy);
    let mut hparam: libc::sched_param = std::mem::zeroed();
    hparam.sched_priority = (*param).sched_priority;
    libc::pthread_setschedparam(thread, hpolicy, &hparam)
}

pub unsafe extern "C" fn pthread_getschedparam(
    thread: libc::pthread_t,
    policy: *mut i32,
    param: *mut bionic_sched_param,
) -> i32 {
    let mut hpolicy: i32 = 0;
    let mut hparam: libc::sched_param = std::mem::zeroed();
    let ret = libc::pthread_getschedparam(thread, &mut hpolicy, &mut hparam);
    if ret == 0 {
        *policy = from_host_sched_policy(hpolicy);
        (*param).sched_priority = hparam.sched_priority;
    }
    ret as i32
}

#[cfg(not(target_os = "macos"))]
pub unsafe extern "C" fn pthread_getattr_np(thread: libc::pthread_t, attr: *mut bionic_pthread_attr_t) -> i32 {
    let mut host_attr: libc::pthread_attr_t = std::mem::zeroed();
    let ret = libc::pthread_getattr_np(thread, &mut host_attr);
    if ret != 0 { return ret as i32; }
    let mut detach: i32 = 0;
    extern "C" { fn pthread_attr_getdetachstate(attr: *const libc::pthread_attr_t, detachstate: *mut i32) -> i32; }
    pthread_attr_getdetachstate(&host_attr, &mut detach);
    pthread_attr_setdetachstate(attr, detach);
    let mut hparam: libc::sched_param = std::mem::zeroed();
    libc::pthread_attr_getschedparam(&host_attr, &mut hparam);
    (*attr).sched_priority = hparam.sched_priority;
    let mut stackaddr: *mut c_void = std::ptr::null_mut();
    let mut stacksize: usize = 0;
    libc::pthread_attr_getstack(&host_attr, &mut stackaddr, &mut stacksize);
    (*attr).stack_base = stackaddr;
    (*attr).stack_size = stacksize;
    libc::pthread_attr_destroy(&mut host_attr);
    0
}

// macOS has no pthread_getattr_np; query the thread directly instead
#[cfg(target_os = "macos")]
pub unsafe extern "C" fn pthread_getattr_np(thread: libc::pthread_t, attr: *mut bionic_pthread_attr_t) -> i32 {
    if thread == 0 { return libc::ESRCH; }
    std::ptr::write(attr, bionic_pthread_attr_t {
        flags: 0,
        stack_base: libc::pthread_get_stackaddr_np(thread),
        stack_size: libc::pthread_get_stacksize_np(thread),
        guard_size: 0,
        sched_policy: 0,
        sched_priority: 0,
        __padding: [0; 4],
    });
    let mut hpolicy: i32 = 0;
    let mut hparam: libc::sched_param = std::mem::zeroed();
    if libc::pthread_getschedparam(thread, &mut hpolicy, &mut hparam) == 0 {
        (*attr).sched_priority = hparam.sched_priority;
    }
    0
}

// ── attr ──

pub unsafe extern "C" fn pthread_attr_init(attr: *mut bionic_pthread_attr_t) -> i32 {
    std::ptr::write(attr, bionic_pthread_attr_t {
        flags: 0,
        stack_base: std::ptr::null_mut(), stack_size: 0, guard_size: 0,
        sched_policy: 0, sched_priority: 0, __padding: [0; 4],
    });
    0
}

pub unsafe extern "C" fn pthread_attr_destroy(_attr: *mut bionic_pthread_attr_t) -> i32 { 0 }

pub unsafe extern "C" fn pthread_attr_setdetachstate(attr: *mut bionic_pthread_attr_t, val: i32) -> i32 {
    if val != 0 && val != 1 { return libc::EINVAL; }
    if val != 0 {
        (*attr).flags |= 1;
    } else {
        (*attr).flags &= !1;
    }
    0
}

pub unsafe extern "C" fn pthread_attr_getdetachstate(attr: *const bionic_pthread_attr_t, val: *mut i32) -> i32 {
    *val = ((*attr).flags & 1) as i32;
    0
}

pub unsafe extern "C" fn pthread_attr_setschedparam(attr: *mut bionic_pthread_attr_t, param: *const bionic_sched_param) -> i32 {
    (*attr).sched_priority = (*param).sched_priority;
    0
}

pub unsafe extern "C" fn pthread_attr_getschedparam(attr: *const bionic_pthread_attr_t, param: *mut bionic_sched_param) -> i32 {
    (*param).sched_priority = (*attr).sched_priority;
    0
}

pub unsafe extern "C" fn pthread_attr_setstacksize(attr: *mut bionic_pthread_attr_t, sz: usize) -> i32 {
    (*attr).stack_size = sz;
    0
}

pub unsafe extern "C" fn pthread_attr_getstack(attr: *const bionic_pthread_attr_t, stackaddr: *mut *mut c_void, stacksize: *mut usize) -> i32 {
    *stackaddr = (*attr).stack_base;
    *stacksize = (*attr).stack_size;
    0
}

pub unsafe extern "C" fn pthread_attr_getstacksize(attr: *const bionic_pthread_attr_t, val: *mut usize) -> i32 {
    *val = (*attr).stack_size;
    0
}

pub unsafe extern "C" fn pthread_setname_np(thread: libc::pthread_t, name: *const std::ffi::c_char) -> i32 {
    #[cfg(not(target_os = "macos"))]
    { libc::pthread_setname_np(thread, name) }
    // macOS can only rename the calling thread
    #[cfg(target_os = "macos")]
    {
        if thread == libc::pthread_self() { libc::pthread_setname_np(name) } else { 0 }
    }
}

// ── mutex ──

pub unsafe extern "C" fn pthread_mutex_init(m: *mut bionic_pthread_mutex_t, attr: *const bionic_pthread_mutexattr_t) -> i32 {
    let host = libc::malloc(std::mem::size_of::<libc::pthread_mutex_t>()) as *mut libc::pthread_mutex_t;
    if host.is_null() { return libc::ENOMEM; }
    let mut host_attr: libc::pthread_mutexattr_t = std::mem::zeroed();
    libc::pthread_mutexattr_init(&mut host_attr);
    if !attr.is_null() {
        let kind = match (*attr).type_ {
            1 => libc::PTHREAD_MUTEX_RECURSIVE,
            2 => libc::PTHREAD_MUTEX_ERRORCHECK,
            _ => libc::PTHREAD_MUTEX_NORMAL,
        };
        libc::pthread_mutexattr_settype(&mut host_attr, kind);
    }
    let ret = libc::pthread_mutex_init(host, &host_attr);
    libc::pthread_mutexattr_destroy(&mut host_attr);
    if ret != 0 { libc::free(host as *mut c_void); return ret as i32; }
    store_payload(m, host as usize);
    0
}

pub unsafe extern "C" fn pthread_mutex_destroy(m: *mut bionic_pthread_mutex_t) -> i32 {
    let v = load_payload(m);
    if !is_initialized(v) { return 0; }
    let ret = libc::pthread_mutex_destroy(v as *mut libc::pthread_mutex_t);
    libc::free(v as *mut c_void);
    store_payload(m, 0);
    ret as i32
}

pub unsafe extern "C" fn pthread_mutex_lock(m: *mut bionic_pthread_mutex_t) -> i32 {
    libc::pthread_mutex_lock(to_host_mutex(m))
}

pub unsafe extern "C" fn pthread_mutex_unlock(m: *mut bionic_pthread_mutex_t) -> i32 {
    libc::pthread_mutex_unlock(to_host_mutex(m))
}

pub unsafe extern "C" fn pthread_mutex_trylock(m: *mut bionic_pthread_mutex_t) -> i32 {
    libc::pthread_mutex_trylock(to_host_mutex(m))
}

pub unsafe extern "C" fn pthread_mutexattr_init(attr: *mut bionic_pthread_mutexattr_t) -> i32 {
    std::ptr::write(attr, bionic_pthread_mutexattr_t { type_: 0 });
    0
}

pub unsafe extern "C" fn pthread_mutexattr_destroy(_attr: *mut bionic_pthread_mutexattr_t) -> i32 { 0 }

pub unsafe extern "C" fn pthread_mutexattr_settype(attr: *mut bionic_pthread_mutexattr_t, t: i32) -> i32 {
    if t < 0 || t > 2 { return libc::EINVAL; }
    (*attr).type_ = t as u32;
    0
}

pub unsafe extern "C" fn pthread_mutexattr_gettype(attr: *const bionic_pthread_mutexattr_t, t: *mut i32) -> i32 {
    *t = (*attr).type_ as i32;
    0
}

// ── cond ──

pub unsafe extern "C" fn pthread_cond_init(c: *mut bionic_pthread_cond_t, attr: *const bionic_pthread_condattr_t) -> i32 {
    // bionic default is CLOCK_REALTIME (condattr_init sets clock 0); only an
    // explicit condattr_setclock / static MONOTONIC_NP initializer requests
    // monotonic deadlines.
    let clock = if attr.is_null() {
        COND_CLOCK_REALTIME
    } else {
        match attr.read().clock {
            COND_CLOCK_MONOTONIC => COND_CLOCK_MONOTONIC,
            COND_CLOCK_BOOTTIME => COND_CLOCK_BOOTTIME,
            _ => COND_CLOCK_REALTIME,
        }
    };
    let host = alloc_host_cond(clock);
    if host.is_null() { return libc::ENOMEM; }
    store_payload(c, host as usize);
    0
}

pub unsafe extern "C" fn pthread_cond_destroy(c: *mut bionic_pthread_cond_t) -> i32 {
    let v = load_payload(c);
    if !is_initialized(v) { return 0; }
    let host = v as *mut HostCond;
    let ret = libc::pthread_cond_destroy(&mut (*host).cond);
    drop(Box::from_raw(host));
    store_payload(c, 0);
    ret as i32
}

pub unsafe extern "C" fn pthread_cond_wait(c: *mut bionic_pthread_cond_t, m: *mut bionic_pthread_mutex_t) -> i32 {
    crate::errno::to_bionic_errno(libc::pthread_cond_wait(to_host_cond(c), to_host_mutex(m)))
}

pub unsafe extern "C" fn pthread_cond_broadcast(c: *mut bionic_pthread_cond_t) -> i32 {
    crate::errno::to_bionic_errno(libc::pthread_cond_broadcast(to_host_cond(c)))
}

pub unsafe extern "C" fn pthread_cond_signal(c: *mut bionic_pthread_cond_t) -> i32 {
    crate::errno::to_bionic_errno(libc::pthread_cond_signal(to_host_cond(c)))
}

unsafe fn cond_timedwait_with_clock(
    c: *mut bionic_pthread_cond_t,
    m: *mut bionic_pthread_mutex_t,
    clock: u32,
    ts: *const libc::timespec,
) -> i32 {
    let host = to_host_cond(c);
    if host.is_null() { return libc::EINVAL; }
    let hclock = host_cond_clock();
    if ts.is_null() || clock == hclock {
        return libc::pthread_cond_timedwait(host, to_host_mutex(m), ts);
    }
    let mut now_c: libc::timespec = std::mem::zeroed();
    let mut now_h: libc::timespec = std::mem::zeroed();
    if libc::clock_gettime(clock_id(clock), &mut now_c) != 0
        || libc::clock_gettime(clock_id(hclock), &mut now_h) != 0
    {
        return libc::pthread_cond_timedwait(host, to_host_mutex(m), ts);
    }
    let to_ns = |t: &libc::timespec| -> i128 {
        t.tv_sec as i128 * 1_000_000_000 + t.tv_nsec as i128
    };
    let ts_ns = to_ns(&*ts);
    let delta = ts_ns - to_ns(&now_c);
    let target_ns = to_ns(&now_h) + delta;
    let target = libc::timespec {
        tv_sec: target_ns.div_euclid(1_000_000_000) as libc::time_t,
        tv_nsec: target_ns.rem_euclid(1_000_000_000) as _,
    };
    libc::pthread_cond_timedwait(host, to_host_mutex(m), &target)
}

pub unsafe extern "C" fn pthread_cond_timedwait(c: *mut bionic_pthread_cond_t, m: *mut bionic_pthread_mutex_t, ts: *const libc::timespec) -> i32 {
    let host = to_host_cond(c);
    if host.is_null() { return libc::EINVAL; }
    let clock = host_cond_clock_of(host);
    crate::errno::to_bionic_errno(cond_timedwait_with_clock(c, m, clock, ts))
}

// Android extension: always interprets the timeout as CLOCK_MONOTONIC,
// regardless of how the condition variable was initialized.
pub unsafe extern "C" fn pthread_cond_timedwait_monotonic_np(c: *mut bionic_pthread_cond_t, m: *mut bionic_pthread_mutex_t, ts: *const libc::timespec) -> i32 {
    crate::errno::to_bionic_errno(cond_timedwait_with_clock(c, m, COND_CLOCK_MONOTONIC, ts))
}

pub unsafe extern "C" fn pthread_cond_clockwait(
    c: *mut bionic_pthread_cond_t,
    m: *mut bionic_pthread_mutex_t,
    clock: libc::clockid_t,
    ts: *const libc::timespec,
) -> i32 {
    let host_clock = crate::time::host_clock_id(clock as u32);
    if host_clock == libc::CLOCK_MONOTONIC {
        return crate::errno::to_bionic_errno(cond_timedwait_with_clock(c, m, COND_CLOCK_MONOTONIC, ts));
    }
    #[cfg(not(target_os = "macos"))]
    if clock == libc::CLOCK_BOOTTIME {
        return crate::errno::to_bionic_errno(cond_timedwait_with_clock(c, m, COND_CLOCK_BOOTTIME, ts));
    }
    crate::errno::to_bionic_errno(cond_timedwait_with_clock(c, m, COND_CLOCK_REALTIME, ts))
}

pub unsafe extern "C" fn pthread_condattr_init(attr: *mut bionic_pthread_condattr_t) -> i32 {
    std::ptr::write(attr, bionic_pthread_condattr_t { shared: 0, clock: 0 });
    0
}

pub unsafe extern "C" fn pthread_condattr_destroy(_attr: *mut bionic_pthread_condattr_t) -> i32 { 0 }

pub unsafe extern "C" fn pthread_condattr_setclock(attr: *mut bionic_pthread_condattr_t, clock: i32) -> i32 {
    if clock != 0 && clock != 1 && clock != 7 { return libc::EINVAL; }
    (*attr).clock = clock as u32;
    0
}

pub unsafe extern "C" fn pthread_condattr_getclock(attr: *const bionic_pthread_condattr_t, clock: *mut i32) -> i32 {
    *clock = (*attr).clock as i32;
    0
}

// ── rwlock ──

pub unsafe extern "C" fn pthread_rwlock_init(r: *mut bionic_pthread_rwlock_t, attr: *const libc::pthread_rwlockattr_t) -> i32 {
    let host = libc::malloc(std::mem::size_of::<libc::pthread_rwlock_t>()) as *mut libc::pthread_rwlock_t;
    if host.is_null() { return libc::ENOMEM; }
    let ret = libc::pthread_rwlock_init(host, attr);
    if ret != 0 { libc::free(host as *mut c_void); return ret as i32; }
    store_payload(r, host as usize);
    0
}

pub unsafe extern "C" fn pthread_rwlock_destroy(r: *mut bionic_pthread_rwlock_t) -> i32 {
    let v = load_payload(r);
    if !is_initialized(v) { return 0; }
    let ret = libc::pthread_rwlock_destroy(v as *mut libc::pthread_rwlock_t);
    libc::free(v as *mut c_void);
    store_payload(r, 0);
    ret as i32
}

pub unsafe extern "C" fn pthread_rwlock_rdlock(r: *mut bionic_pthread_rwlock_t) -> i32 {
    libc::pthread_rwlock_rdlock(to_host_rwlock(r))
}

pub unsafe extern "C" fn pthread_rwlock_wrlock(r: *mut bionic_pthread_rwlock_t) -> i32 {
    libc::pthread_rwlock_wrlock(to_host_rwlock(r))
}

pub unsafe extern "C" fn pthread_rwlock_tryrdlock(r: *mut bionic_pthread_rwlock_t) -> i32 {
    libc::pthread_rwlock_tryrdlock(to_host_rwlock(r))
}

pub unsafe extern "C" fn pthread_rwlock_trywrlock(r: *mut bionic_pthread_rwlock_t) -> i32 {
    libc::pthread_rwlock_trywrlock(to_host_rwlock(r))
}

pub unsafe extern "C" fn pthread_rwlock_unlock(r: *mut bionic_pthread_rwlock_t) -> i32 {
    libc::pthread_rwlock_unlock(to_host_rwlock(r))
}

// ── keys ──

pub unsafe extern "C" fn pthread_key_create(key: *mut bionic_pthread_key_t, dtor: Option<unsafe extern "C" fn(*mut c_void)>) -> i32 {
    let mut host_key: libc::pthread_key_t = 0;
    let ret = libc::pthread_key_create(&mut host_key, dtor);
    *key = host_key as bionic_pthread_key_t;
    ret as i32
}

pub unsafe extern "C" fn pthread_key_delete(key: bionic_pthread_key_t) -> i32 {
    libc::pthread_key_delete(key as libc::pthread_key_t)
}

pub unsafe extern "C" fn pthread_setspecific(key: bionic_pthread_key_t, val: *const c_void) -> i32 {
    libc::pthread_setspecific(key as libc::pthread_key_t, val)
}

pub unsafe extern "C" fn pthread_getspecific(key: bionic_pthread_key_t) -> *mut c_void {
    libc::pthread_getspecific(key as libc::pthread_key_t)
}

// ── once ──

pub unsafe extern "C" fn pthread_once(control: *mut bionic_pthread_once_t, routine: Option<unsafe extern "C" fn()>) -> i32 {
    let ctrl = &*(control as *const std::sync::atomic::AtomicI32);
    if ctrl.compare_exchange(0, 1, Ordering::Release, Ordering::Acquire).is_ok() {
        if let Some(f) = routine { f(); }
        ctrl.store(2, Ordering::Release);
        return 0;
    }
    if ctrl.load(Ordering::Acquire) == 2 { return 0; }
    while ctrl.load(Ordering::Acquire) == 1 { std::thread::yield_now(); }
    0
}

// ── cleanup ──

pub unsafe extern "C" fn __pthread_cleanup_push(_c: *mut c_void, _cb: Option<unsafe extern "C" fn(*mut c_void)>, _arg: *mut c_void) {
}

pub unsafe extern "C" fn __pthread_cleanup_pop(_c: *mut c_void, _execute: i32) {
}

pub unsafe extern "C" fn pthread_gettid_np(_thread: libc::pthread_t) -> i32 {
    crate::misc::gettid()
}
