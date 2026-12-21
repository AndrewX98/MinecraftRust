use crate::types::*;

#[repr(C)]
struct VaList {
    gp_offset: u32,
    fp_offset: u32,
    overflow_arg_area: *mut u8,
    reg_save_area: *mut u8,
}

pub unsafe fn read_va_list_args(args: *mut jvalue) -> (i64, i64, i64, i64) {
    if args.is_null() {
        return (0, 0, 0, 0);
    }
    let vl = &*(args as *const VaList);
    let reg_save = vl.reg_save_area;
    let mut gp = vl.gp_offset as usize;
    let mut overflow = vl.overflow_arg_area;
    if vl.fp_offset != 48 {
        log::warn!("read_va_list_args: FP-ARG CALL gp_offset={} fp_offset={} overflow={:p} reg_save={:p}", vl.gp_offset, vl.fp_offset, vl.overflow_arg_area, vl.reg_save_area);
    }

    let a1 = read_gp_arg(reg_save, &mut gp, &mut overflow);
    let a2 = read_gp_arg(reg_save, &mut gp, &mut overflow);
    let a3 = read_gp_arg(reg_save, &mut gp, &mut overflow);
    let a4 = read_gp_arg(reg_save, &mut gp, &mut overflow);
    (a1, a2, a3, a4)
}

unsafe fn read_gp_arg(reg_save: *mut u8, gp: &mut usize, overflow: &mut *mut u8) -> i64 {
    if *gp < 48 {
        let p = reg_save.add(*gp) as *const i64;
        *gp += 8;
        *p
    } else {
        let p = *overflow as *const i64;
        *overflow = (*overflow).add(8);
        *p
    }
}

pub unsafe fn read_jvalue_args(args: *mut jvalue) -> (i64, i64, i64, i64) {
    if args.is_null() {
        return (0, 0, 0, 0);
    }
    let a = &*args;
    let v1 = std::mem::transmute::<jvalue, i64>(*a);
    let v2 = std::mem::transmute::<jvalue, i64>(*args.offset(1));
    let v3 = std::mem::transmute::<jvalue, i64>(*args.offset(2));
    let v4 = std::mem::transmute::<jvalue, i64>(*args.offset(3));
    (v1, v2, v3, v4)
}

/// Standard AAPCS64 va_list (used by Android arm64 binaries). Game code
/// compiled for Android arm64 passes a pointer to this 32-byte struct to the
/// JNI `Call*MethodV` entries; it is *not* the x86_64 SysV layout nor the
/// Apple arm64 stack-pointer va_list.
#[cfg(target_arch = "aarch64")]
#[repr(C)]
#[derive(Clone, Copy)]
struct Aapcs64VaList {
    stack: *mut u8,
    gr_top: *mut u8,
    vr_top: *mut u8,
    gr_offs: i32,
    vr_offs: i32,
}

#[cfg(target_arch = "aarch64")]
unsafe fn read_aapcs64_gp(vl: &mut Aapcs64VaList) -> i64 {
    if vl.gr_offs < 0 {
        let addr = vl.gr_top.offset(vl.gr_offs as isize);
        vl.gr_offs += 8;
        std::ptr::read_unaligned(addr as *const i64)
    } else {
        let addr = vl.stack;
        vl.stack = vl.stack.add(8);
        std::ptr::read_unaligned(addr as *const i64)
    }
}

#[cfg(target_arch = "aarch64")]
unsafe fn read_aapcs64_fp(vl: &mut Aapcs64VaList) -> i64 {
    if vl.vr_offs < 0 {
        let addr = vl.vr_top.offset(vl.vr_offs as isize);
        vl.vr_offs += 16;
        std::ptr::read_unaligned(addr as *const i64)
    } else {
        let addr = vl.stack;
        vl.stack = vl.stack.add(8);
        std::ptr::read_unaligned(addr as *const i64)
    }
}

/// Read up to four JNI arguments from the caller's va_list, using the method
/// signature to pick GP vs FP register save areas. On non-aarch64 targets the
/// signature is unnecessary (existing SysV GP-slot reader).
#[cfg(target_arch = "aarch64")]
pub unsafe fn read_va_list_args_sig(
    args: *mut jvalue,
    sig: Option<&str>,
) -> (i64, i64, i64, i64) {
    if args.is_null() {
        return (0, 0, 0, 0);
    }
    let mut vl = std::ptr::read_unaligned(args as *const Aapcs64VaList);
    let mut out = [0i64; 4];
    let mut idx = 0usize;
    if let Some(sig) = sig {
        let bytes = sig.as_bytes();
        let start = bytes.iter().position(|&b| b == b'(').map(|i| i + 1).unwrap_or(0);
        let end = bytes.iter().rposition(|&b| b == b')').unwrap_or(bytes.len());
        let mut i = start;
        while i < end && idx < 4 {
            match bytes[i] {
                b'Z' | b'B' | b'C' | b'S' | b'I' | b'J' => {
                    out[idx] = read_aapcs64_gp(&mut vl);
                    i += 1;
                }
                b'F' | b'D' => {
                    out[idx] = read_aapcs64_fp(&mut vl);
                    i += 1;
                }
                b'L' => {
                    while i < end && bytes[i] != b';' {
                        i += 1;
                    }
                    i += 1;
                    out[idx] = read_aapcs64_gp(&mut vl);
                }
                b'[' => {
                    i += 1;
                    while i < end && bytes[i] == b'[' {
                        i += 1;
                    }
                    if i < end && bytes[i] == b'L' {
                        while i < end && bytes[i] != b';' {
                            i += 1;
                        }
                    }
                    i += 1;
                    out[idx] = read_aapcs64_gp(&mut vl);
                }
                _ => {
                    i += 1;
                    continue;
                }
            }
            idx += 1;
        }
    } else {
        while idx < 4 {
            out[idx] = read_aapcs64_gp(&mut vl);
            idx += 1;
        }
    }
    (out[0], out[1], out[2], out[3])
}

#[cfg(not(target_arch = "aarch64"))]
pub unsafe fn read_va_list_args_sig(
    args: *mut jvalue,
    _sig: Option<&str>,
) -> (i64, i64, i64, i64) {
    read_va_list_args(args)
}
