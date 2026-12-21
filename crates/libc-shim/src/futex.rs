//! User-space futex emulation for Android/arm64 guests on macOS.
//!
//! Abseil (and some other statically linked libraries) issue raw Linux
//! `syscall(SYS_futex, ...)` calls for spin locks, mutexes and condition
//! variables instead of calling pthreads. macOS has no futex syscall, so we
//! emulate the wait/wake operations with a global waiter list + condvar.
//!
//! Only the operations those callers use are implemented:
//!   FUTEX_WAIT (0), FUTEX_WAKE (1), FUTEX_WAIT_BITSET (9), FUTEX_WAKE_BITSET (10)
//! (private flag bit 0x80 and CLOCK_REALTIME flag bit 0x100 are folded into op).

use std::sync::{Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const B_EAGAIN: i32 = 11;
const B_ETIMEDOUT: i32 = 110;
const B_EINVAL: i32 = 22;
const B_ENOSYS: i32 = 38;

const FUTEX_WAIT: i32 = 0;
const FUTEX_WAKE: i32 = 1;
const FUTEX_WAIT_BITSET: i32 = 9;
const FUTEX_WAKE_BITSET: i32 = 10;
const FUTEX_PRIVATE_FLAG: i32 = 128;
const FUTEX_CLOCK_REALTIME: i32 = 256;

struct Waiter {
    id: u64,
    addr: u64,
    woken: bool,
}

struct FutexState {
    next_id: u64,
    waiters: Vec<Waiter>,
}

static STATE: OnceLock<(Mutex<FutexState>, Condvar)> = OnceLock::new();

fn state() -> &'static (Mutex<FutexState>, Condvar) {
    STATE.get_or_init(|| {
        (
            Mutex::new(FutexState { next_id: 1, waiters: Vec::new() }),
            Condvar::new(),
        )
    })
}

fn fail(errno: i32) -> c_long {
    unsafe { crate::errno::__set_errno(errno) };
    -1
}

type c_long = i64;

#[repr(C)]
#[derive(Clone, Copy)]
struct Timespec {
    tv_sec: i64,
    tv_nsec: i64,
}

enum Deadline {
    Never,
    Expired,
    Mono(Instant),
}

fn timespec_to_duration(ts: &Timespec) -> Option<Duration> {
    if ts.tv_sec < 0 || ts.tv_nsec < 0 || ts.tv_nsec >= 1_000_000_000 {
        return None;
    }
    Some(Duration::new(ts.tv_sec as u64, ts.tv_nsec as u32))
}

fn relative_deadline(ts: &Timespec) -> Option<Deadline> {
    let d = timespec_to_duration(ts)?;
    Some(match Instant::now().checked_add(d) {
        Some(i) => Deadline::Mono(i),
        None => Deadline::Never,
    })
}

fn realtime_deadline(ts: &Timespec) -> Option<Deadline> {
    let d = timespec_to_duration(ts)?;
    let abs = UNIX_EPOCH.checked_add(d)?;
    Some(match abs.duration_since(SystemTime::now()) {
        Ok(rem) => match Instant::now().checked_add(rem) {
            Some(i) => Deadline::Mono(i),
            None => Deadline::Never,
        },
        Err(_) => Deadline::Expired,
    })
}

fn monotonic_absolute_deadline(ts: &Timespec) -> Option<Deadline> {
    let d = timespec_to_duration(ts)?;
    // Sample CLOCK_MONOTONIC and Instant together to convert absolute
    // monotonic nanoseconds to an Instant deadline.
    let mut now: Timespec = Timespec { tv_sec: 0, tv_nsec: 0 };
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now as *mut Timespec as *mut libc::timespec) };
    if rc != 0 {
        return None;
    }
    let now_ns = now.tv_sec.saturating_mul(1_000_000_000).saturating_add(now.tv_nsec);
    let deadline_ns = d.as_nanos().min(i64::MAX as u128) as i64;
    if deadline_ns <= now_ns {
        return Some(Deadline::Expired);
    }
    let rem = Duration::from_nanos((deadline_ns - now_ns) as u64);
    Some(match Instant::now().checked_add(rem) {
        Some(i) => Deadline::Mono(i),
        None => Deadline::Never,
    })
}

unsafe fn load_u32(addr: u64) -> u32 {
    std::ptr::read_volatile(addr as *const u32)
}

/// Parse the timeout argument for a futex wait.
/// `is_bitset` selects absolute-timeout semantics for FUTEX_WAIT_BITSET.
unsafe fn parse_timeout(timeout_ptr: u64, is_bitset: bool, realtime: bool) -> Result<Deadline, ()> {
    if timeout_ptr == 0 {
        return Ok(Deadline::Never);
    }
    let ts = std::ptr::read_unaligned(timeout_ptr as *const Timespec);
    let d = if is_bitset {
        if realtime {
            realtime_deadline(&ts)
        } else {
            monotonic_absolute_deadline(&ts)
        }
    } else {
        relative_deadline(&ts)
    };
    d.ok_or(())
}

/// Emulate `syscall(SYS_futex, a1=uaddr, a2=op, a3=val, a4=timeout, a5=uaddr2, a6=val3)`.
pub unsafe fn futex(a1: u64, a2: i32, a3: u32, a4: u64, _a5: u64, _a6: u32) -> c_long {
    let op = a2 & 0xff; // strip PRIVATE/CLOCK_REALTIME flags
    let realtime = (a2 & FUTEX_CLOCK_REALTIME) != 0;
    match op {
        FUTEX_WAIT | FUTEX_WAIT_BITSET => {
            let is_bitset = op == FUTEX_WAIT_BITSET;
            let deadline = match parse_timeout(a4, is_bitset, realtime) {
                Ok(d) => d,
                Err(()) => return fail(B_EINVAL),
            };
            let (lock, cv) = state();
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            let id = st.next_id;
            st.next_id = st.next_id.wrapping_add(1);
            st.waiters.push(Waiter { id, addr: a1, woken: false });
            // Re-check after enqueueing: if the waker already changed the word
            // and called FUTEX_WAKE before we enqueued, we must return EAGAIN.
            if load_u32(a1) != a3 {
                st.waiters.retain(|w| w.id != id);
                drop(st);
                return fail(B_EAGAIN);
            }
            loop {
                if let Some(w) = st.waiters.iter().find(|w| w.id == id) {
                    if w.woken {
                        break;
                    }
                }
                match deadline {
                    Deadline::Never => {
                        st = cv.wait(st).unwrap_or_else(|e| e.into_inner());
                    }
                    Deadline::Expired => {
                        st.waiters.retain(|w| w.id != id);
                        drop(st);
                        return fail(B_ETIMEDOUT);
                    }
                    Deadline::Mono(at) => {
                        let now = Instant::now();
                        if now >= at {
                            st.waiters.retain(|w| w.id != id);
                            drop(st);
                            return fail(B_ETIMEDOUT);
                        }
                        let (g, _) = cv.wait_timeout(st, at - now).unwrap_or_else(|e| e.into_inner());
                        st = g;
                    }
                }
            }
            st.waiters.retain(|w| w.id != id);
            0
        }
        FUTEX_WAKE | FUTEX_WAKE_BITSET => {
            let n = a3;
            let (lock, cv) = state();
            let mut st = lock.lock().unwrap_or_else(|e| e.into_inner());
            let mut woken = 0u32;
            if n > 0 {
                for w in st.waiters.iter_mut() {
                    if w.addr == a1 && !w.woken {
                        w.woken = true;
                        woken += 1;
                        if woken >= n {
                            break;
                        }
                    }
                }
            }
            if woken > 0 {
                cv.notify_all();
            }
            woken as c_long
        }
        _ => fail(B_ENOSYS),
    }
}
