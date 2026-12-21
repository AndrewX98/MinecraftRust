#![allow(non_camel_case_types, unused)]

use std::ffi::c_char;

extern "C" {
    #[link_name = "clock"]
    fn libc_clock() -> libc::clock_t;
    #[link_name = "asctime"]
    fn libc_asctime(tm: *const libc::tm) -> *mut c_char;
    #[link_name = "ctime"]
    fn libc_ctime(t: *const libc::time_t) -> *mut c_char;
    #[link_name = "tzset"]
    fn libc_tzset();
}

#[no_mangle]
pub static mut tzname: [*mut c_char; 2] = [std::ptr::null_mut(); 2];
#[no_mangle]
pub static mut daylight: i32 = 0;
#[no_mangle]
pub static mut timezone: i64 = 0;

pub unsafe extern "C" fn time(t: *mut libc::time_t) -> libc::time_t { libc::time(t) }
pub unsafe extern "C" fn clock() -> libc::clock_t { libc_clock() }
pub unsafe extern "C" fn difftime(time1: libc::time_t, time0: libc::time_t) -> f64 { libc::difftime(time1, time0) }
pub unsafe extern "C" fn mktime(tm: *mut libc::tm) -> libc::time_t { libc::mktime(tm) }
pub unsafe extern "C" fn gmtime(t: *const libc::time_t) -> *mut libc::tm { libc::gmtime(t) }
pub unsafe extern "C" fn gmtime_r(t: *const libc::time_t, result: *mut libc::tm) -> *mut libc::tm { libc::gmtime_r(t, result) }
pub unsafe extern "C" fn localtime(t: *const libc::time_t) -> *mut libc::tm { libc::localtime(t) }
pub unsafe extern "C" fn localtime_r(t: *const libc::time_t, result: *mut libc::tm) -> *mut libc::tm { libc::localtime_r(t, result) }
pub unsafe extern "C" fn strftime(s: *mut c_char, max: usize, fmt: *const c_char, tm: *const libc::tm) -> usize { libc::strftime(s, max, fmt, tm) }
pub unsafe extern "C" fn strptime(s: *const c_char, fmt: *const c_char, tm: *mut libc::tm) -> *mut c_char { libc::strptime(s, fmt, tm) }
pub unsafe extern "C" fn asctime(tm: *const libc::tm) -> *mut c_char { libc_asctime(tm) }
pub unsafe extern "C" fn ctime(t: *const libc::time_t) -> *mut c_char { libc_ctime(t) }
pub unsafe extern "C" fn asctime_r(tm: *const libc::tm, buf: *mut c_char) -> *mut c_char { libc::asctime_r(tm, buf) }
pub unsafe extern "C" fn ctime_r(t: *const libc::time_t, buf: *mut c_char) -> *mut c_char { libc::ctime_r(t, buf) }
pub unsafe extern "C" fn tzset() { libc_tzset(); }
pub unsafe extern "C" fn nanosleep(req: *const libc::timespec, rem: *mut libc::timespec) -> i32 { libc::nanosleep(req, rem) }
pub unsafe extern "C" fn gettimeofday(tv: *mut libc::timeval, tz: *mut std::ffi::c_void) -> i32 {
    #[cfg(not(target_os = "macos"))]
    { libc::gettimeofday(tv, tz as *mut libc::timezone) }
    // macOS takes a `void *` here (struct __timezone44 is not exported)
    #[cfg(target_os = "macos")]
    { libc::gettimeofday(tv, tz) }
}
/// Translate a Bionic `clockid_t` (values fixed by the Android asm-generic
/// ABI: REALTIME=0, MONOTONIC=1, PROCESS_CPUTIME=2, THREAD_CPUTIME=3,
/// MONOTONIC_RAW=4, REALTIME_COARSE=5, MONOTONIC_COARSE=6, BOOTTIME=7) into
/// the host's clock id. On Linux the values already match; on macOS
/// CLOCK_MONOTONIC is 6 (not 1) so passing bionic ids straight through makes
/// `clock_gettime(CLOCK_MONOTONIC)` fail with EINVAL (libc++ steady_clock::now
/// then throws system_error).
#[cfg(target_os = "macos")]
pub(crate) fn host_clock_id(clock_id: u32) -> libc::clockid_t {
    match clock_id {
        0 => libc::CLOCK_REALTIME,
        1 => libc::CLOCK_MONOTONIC,
        2 => libc::CLOCK_PROCESS_CPUTIME_ID,
        3 => libc::CLOCK_THREAD_CPUTIME_ID,
        4 => libc::CLOCK_MONOTONIC_RAW,
        5 => libc::CLOCK_REALTIME,
        6 => libc::CLOCK_MONOTONIC,
        7 => libc::CLOCK_MONOTONIC, // BOOTTIME: closest match on macOS
        8 => libc::CLOCK_REALTIME,
        9 => libc::CLOCK_MONOTONIC,
        _ => libc::CLOCK_REALTIME,
    }
}

#[cfg(not(target_os = "macos"))]
pub(crate) fn host_clock_id(clock_id: u32) -> libc::clockid_t {
    clock_id as libc::clockid_t
}

pub unsafe extern "C" fn clock_gettime(clock_id: u32, tp: *mut libc::timespec) -> i32 {
    libc::clock_gettime(host_clock_id(clock_id), tp)
}
pub unsafe extern "C" fn clock_getres(clock_id: u32, tp: *mut libc::timespec) -> i32 {
    libc::clock_getres(host_clock_id(clock_id), tp)
}

pub unsafe extern "C" fn strftime_l(s: *mut c_char, max: usize, fmt: *const c_char, tm: *const libc::tm, _locale: *mut std::ffi::c_void) -> usize { libc::strftime(s, max, fmt, tm) }
pub unsafe extern "C" fn strptime_l(s: *const c_char, fmt: *const c_char, tm: *mut libc::tm, _locale: *mut std::ffi::c_void) -> *mut c_char { libc::strptime(s, fmt, tm) }
