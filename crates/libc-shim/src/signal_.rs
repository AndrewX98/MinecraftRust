#![allow(non_camel_case_types, unused)]

//! Signal shims.
//!
//! The guest is an Android/Bionic binary: its `sigset_t` is 8 bytes on LP64
//! and `struct sigaction` is laid out as
//!   int sa_flags; union { sa_handler; sa_sigaction; }; sigset_t sa_mask; sa_restorer;
//! (flags first!). Host libc layouts differ (macOS is handler/mask/flags with
//! a 32-bit sigset_t; glibc has a 128-byte sigset_t and handler first), and
//! Darwin signal numbers/flag bits/procmask "how" values also differ from
//! Linux/Bionic. Passing the Bionic struct straight through made Darwin
//! interpret `sa_flags` (e.g. SA_ONSTACK|SA_SIGINFO = 0x08000004) as the
//! handler function pointer, crashing at 0x8000004 when a signal fired.

use std::ffi::c_void;

/// Bionic LP64 `struct sigaction` (all 64-bit Android ABIs).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct BionicSigaction {
    pub sa_flags: i32,
    pub _pad: i32,
    pub sa_handler: usize,
    pub sa_mask: u64,
    pub sa_restorer: usize,
}

const BSA_NOCLDSTOP: i32 = 0x0000_0001;
const BSA_NOCLDWAIT: i32 = 0x0000_0002;
const BSA_SIGINFO: i32 = 0x0000_0004;
const BSA_ONSTACK: i32 = 0x0800_0000;
const BSA_RESTART: i32 = 0x1000_0000;
const BSA_NODEFER: i32 = 0x4000_0000;
const BSA_RESETHAND: i32 = 0x8000_0000u32 as i32;

// Bionic sigprocmask "how" values (Linux).
const B_SIG_BLOCK: i32 = 0;
const B_SIG_UNBLOCK: i32 = 1;
const B_SIG_SETMASK: i32 = 2;

/// Translate a guest (Linux/Bionic) signal number to the host signal number.
#[cfg(target_os = "macos")]
fn to_host_signal(sig: i32) -> i32 {
    match sig {
        7 => 10,  // SIGBUS
        10 => 30, // SIGUSR1
        12 => 31, // SIGUSR2
        17 => 20, // SIGCHLD
        18 => 19, // SIGCONT
        19 => 17, // SIGSTOP
        20 => 18, // SIGTSTP
        23 => 16, // SIGURG
        29 => 23, // SIGIO
        30 => 15, // SIGPWR -> SIGTERM (no Darwin equivalent)
        31 => 12, // SIGSYS
        other => other,
    }
}

#[cfg(not(target_os = "macos"))]
fn to_host_signal(sig: i32) -> i32 {
    sig
}

pub(crate) fn to_host_signal_opt(sig: i32) -> i32 {
    if sig == 0 {
        0
    } else {
        to_host_signal(sig)
    }
}

fn bionic_how_to_host(how: i32) -> Option<i32> {
    #[cfg(target_os = "macos")]
    let host = match how {
        B_SIG_BLOCK => libc::SIG_BLOCK,
        B_SIG_UNBLOCK => libc::SIG_UNBLOCK,
        B_SIG_SETMASK => libc::SIG_SETMASK,
        _ => return None,
    };
    #[cfg(not(target_os = "macos"))]
    let host = match how {
        B_SIG_BLOCK | B_SIG_UNBLOCK | B_SIG_SETMASK => how,
        _ => return None,
    };
    Some(host)
}

#[cfg(target_os = "macos")]
fn bionic_flags_to_host(f: i32) -> i32 {
    let mut out = 0;
    if f & BSA_NOCLDSTOP != 0 { out |= libc::SA_NOCLDSTOP; }
    if f & BSA_NOCLDWAIT != 0 { out |= libc::SA_NOCLDWAIT; }
    if f & BSA_SIGINFO != 0 { out |= libc::SA_SIGINFO; }
    if f & BSA_ONSTACK != 0 { out |= libc::SA_ONSTACK; }
    if f & BSA_RESTART != 0 { out |= libc::SA_RESTART; }
    if f & BSA_NODEFER != 0 { out |= libc::SA_NODEFER; }
    if f & BSA_RESETHAND != 0 { out |= libc::SA_RESETHAND; }
    out
}

#[cfg(target_os = "macos")]
fn host_flags_to_bionic(f: i32) -> i32 {
    let mut out = 0;
    if f & libc::SA_NOCLDSTOP != 0 { out |= BSA_NOCLDSTOP; }
    if f & libc::SA_NOCLDWAIT != 0 { out |= BSA_NOCLDWAIT; }
    if f & libc::SA_SIGINFO != 0 { out |= BSA_SIGINFO; }
    if f & libc::SA_ONSTACK != 0 { out |= BSA_ONSTACK; }
    if f & libc::SA_RESTART != 0 { out |= BSA_RESTART; }
    if f & libc::SA_NODEFER != 0 { out |= BSA_NODEFER; }
    if f & libc::SA_RESETHAND != 0 { out |= BSA_RESETHAND; }
    out
}

/// Guest sigset bitmask (64-bit Linux signal numbering) -> host sigset.
unsafe fn bionic_mask_to_host(mask: u64) -> libc::sigset_t {
    let mut out: libc::sigset_t = std::mem::zeroed();
    libc::sigemptyset(&mut out);
    for sig in 1..=64i32 {
        if mask & (1u64 << (sig - 1)) != 0 {
            let hs = to_host_signal(sig);
            if hs > 0 {
                libc::sigaddset(&mut out, hs);
            }
        }
    }
    out
}

/// Host sigset -> guest sigset bitmask (64-bit Linux signal numbering).
unsafe fn host_mask_to_bionic(mask: &libc::sigset_t) -> u64 {
    let mut out = 0u64;
    for sig in 1..=64i32 {
        let hs = to_host_signal(sig);
        if hs > 0 && libc::sigismember(mask, hs) == 1 {
            out |= 1u64 << (sig - 1);
        }
    }
    out
}

#[cfg(target_os = "macos")]
unsafe fn install_sigaction(sig: i32, act: *const BionicSigaction, oact: *mut BionicSigaction) -> i32 {
    let hsig = to_host_signal(sig);
    if hsig <= 0 || hsig >= 32 {
        crate::errno::__set_errno(libc::EINVAL);
        return -1;
    }
    let mut new_ha: libc::sigaction = std::mem::zeroed();
    let new_ptr: *const libc::sigaction = if act.is_null() {
        std::ptr::null()
    } else {
        let b = std::ptr::read_unaligned(act);
        log::debug!("shim sigaction(sig={} host={} flags={:#x} handler={:#x})",
            sig, hsig, b.sa_flags, b.sa_handler);
        new_ha.sa_sigaction = b.sa_handler;
        new_ha.sa_mask = bionic_mask_to_host(b.sa_mask);
        new_ha.sa_flags = bionic_flags_to_host(b.sa_flags);
        &new_ha
    };
    let mut old_ha: libc::sigaction = std::mem::zeroed();
    let old_ptr: *mut libc::sigaction = if oact.is_null() {
        std::ptr::null_mut()
    } else {
        &mut old_ha
    };
    let rc = libc::sigaction(hsig, new_ptr, old_ptr);
    if rc == 0 && !oact.is_null() {
        let out = BionicSigaction {
            sa_flags: host_flags_to_bionic(old_ha.sa_flags),
            _pad: 0,
            sa_handler: old_ha.sa_sigaction,
            sa_mask: host_mask_to_bionic(&old_ha.sa_mask),
            sa_restorer: 0,
        };
        std::ptr::write_unaligned(oact, out);
    } else if rc != 0 {
        crate::errno::__set_errno(crate::errno::to_bionic_errno(
            std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EINVAL),
        ));
    }
    rc
}

#[cfg(not(target_os = "macos"))]
unsafe fn install_sigaction(sig: i32, act: *const BionicSigaction, oact: *mut BionicSigaction) -> i32 {
    // On Linux host, use the host glibc struct but translate Bionic's
    // flags-first layout and 8-byte sigset into it.
    let mut new_ha: libc::sigaction = std::mem::zeroed();
    let new_ptr: *const libc::sigaction = if act.is_null() {
        std::ptr::null()
    } else {
        let b = std::ptr::read_unaligned(act);
        new_ha.sa_sigaction = b.sa_handler;
        new_ha.sa_mask = bionic_mask_to_host(b.sa_mask);
        new_ha.sa_flags = b.sa_flags;
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        {
            new_ha.sa_restorer = None;
        }
        // Let glibc install its own restorer trampoline.
        new_ha.sa_flags &= !0x0400_0000; // clear Linux SA_RESTORER
        &new_ha
    };
    let mut old_ha: libc::sigaction = std::mem::zeroed();
    let old_ptr: *mut libc::sigaction = if oact.is_null() {
        std::ptr::null_mut()
    } else {
        &mut old_ha
    };
    let rc = libc::sigaction(sig, new_ptr, old_ptr);
    if rc == 0 && !oact.is_null() {
        let out = BionicSigaction {
            sa_flags: old_ha.sa_flags,
            _pad: 0,
            sa_handler: old_ha.sa_sigaction,
            sa_mask: host_mask_to_bionic(&old_ha.sa_mask),
            sa_restorer: 0,
        };
        std::ptr::write_unaligned(oact, out);
    }
    rc
}

pub unsafe extern "C" fn signal(sig: i32, handler: *mut c_void) -> *mut c_void {
    let mut new_act = BionicSigaction {
        sa_flags: 0,
        _pad: 0,
        sa_handler: handler as usize,
        sa_mask: 0,
        sa_restorer: 0,
    };
    let mut old_act: BionicSigaction = std::mem::zeroed();
    let rc = install_sigaction(sig, &new_act as *const BionicSigaction, &mut old_act as *mut BionicSigaction);
    if rc != 0 {
        return usize::MAX as *mut c_void; // SIG_ERR
    }
    old_act.sa_handler as *mut c_void
}

pub unsafe extern "C" fn raise(sig: i32) -> i32 {
    libc::raise(to_host_signal_opt(sig))
}

pub unsafe extern "C" fn sigaction(sig: i32, act: *const libc::sigaction, oact: *mut libc::sigaction) -> i32 {
    install_sigaction(
        sig,
        act as *const BionicSigaction,
        oact as *mut BionicSigaction,
    )
}

pub unsafe extern "C" fn sigprocmask(how: i32, set: *const libc::sigset_t, oset: *mut libc::sigset_t) -> i32 {
    let Some(host_how) = bionic_how_to_host(how) else {
        crate::errno::__set_errno(libc::EINVAL);
        return -1;
    };
    let host_set = if set.is_null() {
        None
    } else {
        Some(bionic_mask_to_host(std::ptr::read_unaligned(set as *const u64)))
    };
    let mut old_host: libc::sigset_t = std::mem::zeroed();
    let host_set_ptr = host_set.as_ref().map_or(std::ptr::null(), |s| s as *const _);
    let old_ptr = if oset.is_null() { std::ptr::null_mut() } else { &mut old_host };
    let rc = libc::sigprocmask(host_how, host_set_ptr, old_ptr);
    if rc == 0 && !oset.is_null() {
        std::ptr::write_unaligned(oset as *mut u64, host_mask_to_bionic(&old_host));
    } else if rc != 0 {
        crate::errno::__set_errno(crate::errno::to_bionic_errno(
            std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EINVAL),
        ));
    }
    rc
}

// Guest sigset_t is a single 64-bit word on LP64 Android.
pub unsafe extern "C" fn sigemptyset(set: *mut libc::sigset_t) -> i32 {
    if set.is_null() { return -1; }
    std::ptr::write_unaligned(set as *mut u64, 0);
    0
}
pub unsafe extern "C" fn sigfillset(set: *mut libc::sigset_t) -> i32 {
    if set.is_null() { return -1; }
    std::ptr::write_unaligned(set as *mut u64, u64::MAX);
    0
}
pub unsafe extern "C" fn sigaddset(set: *mut libc::sigset_t, signo: i32) -> i32 {
    if set.is_null() || !(1..=64).contains(&signo) {
        crate::errno::__set_errno(libc::EINVAL);
        return -1;
    }
    let mut v = std::ptr::read_unaligned(set as *const u64);
    v |= 1u64 << (signo - 1);
    std::ptr::write_unaligned(set as *mut u64, v);
    0
}
pub unsafe extern "C" fn sigdelset(set: *mut libc::sigset_t, signo: i32) -> i32 {
    if set.is_null() || !(1..=64).contains(&signo) {
        crate::errno::__set_errno(libc::EINVAL);
        return -1;
    }
    let mut v = std::ptr::read_unaligned(set as *const u64);
    v &= !(1u64 << (signo - 1));
    std::ptr::write_unaligned(set as *mut u64, v);
    0
}
pub unsafe extern "C" fn bsd_signal(sig: i32, func: Option<unsafe extern "C" fn(i32)>) -> Option<unsafe extern "C" fn(i32)> {
    let handler = std::mem::transmute::<Option<unsafe extern "C" fn(i32)>, usize>(func);
    let old = signal(sig, handler as *mut c_void);
    std::mem::transmute::<usize, Option<unsafe extern "C" fn(i32)>>(old as usize)
}
pub unsafe extern "C" fn pthread_sigmask(how: i32, set: *const libc::sigset_t, oldset: *mut libc::sigset_t) -> i32 {
    let Some(host_how) = bionic_how_to_host(how) else {
        crate::errno::__set_errno(libc::EINVAL);
        return libc::EINVAL;
    };
    let host_set = if set.is_null() {
        None
    } else {
        Some(bionic_mask_to_host(std::ptr::read_unaligned(set as *const u64)))
    };
    let mut old_host: libc::sigset_t = std::mem::zeroed();
    let host_set_ptr = host_set.as_ref().map_or(std::ptr::null(), |s| s as *const _);
    let old_ptr = if oldset.is_null() { std::ptr::null_mut() } else { &mut old_host };
    let rc = libc::pthread_sigmask(host_how, host_set_ptr, old_ptr);
    if rc == 0 && !oldset.is_null() {
        std::ptr::write_unaligned(oldset as *mut u64, host_mask_to_bionic(&old_host));
    } else if rc != 0 {
        crate::errno::__set_errno(crate::errno::to_bionic_errno(rc));
    }
    crate::errno::to_bionic_errno(rc)
}
pub unsafe extern "C" fn kill(pid: i32, sig: i32) -> i32 {
    let rc = libc::kill(pid, to_host_signal_opt(sig));
    if rc != 0 {
        crate::errno::__set_errno(crate::errno::to_bionic_errno(
            std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EINVAL),
        ));
    }
    rc
}
pub unsafe extern "C" fn killpg(pgrp: i32, sig: i32) -> i32 {
    let rc = libc::killpg(pgrp, to_host_signal_opt(sig));
    if rc != 0 {
        crate::errno::__set_errno(crate::errno::to_bionic_errno(
            std::io::Error::last_os_error().raw_os_error().unwrap_or(libc::EINVAL),
        ));
    }
    rc
}
