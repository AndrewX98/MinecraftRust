//! C3 repro: `reloc::apply_relocations` trusts attacker-controlled ELF
//! relocation tables and symbol indices.
//!
//!  - `is_weak_sym` dereferences `symtab + 24 * r_sym` with no bounds check.
//!  - `get_sym_name_view` validates `sym_offset + 24` against `soinfo.size`
//!    (the total image size) rather than the actual symbol table extent, and
//!    then calls `CStr::from_ptr` on a string with no bounded scan.
//!  - `DT_RELA`/`DT_RELASZ` are passed straight to
//!    `slice::from_raw_parts(addr, size / 24)` without checking that
//!    `[addr, addr + size)` lies inside the loaded image.
//!  - `r_offset` is never validated against `soinfo.size` before `ptr::write`,
//!    allowing arbitrary writes outside the image.
//!
//! Each malformed case runs in a child process (re-invoking this test binary)
//! so that the expected SIGSEGV/OOB reads in the buggy code are reported as a
//! clean parent test failure instead of killing the test harness. A fixed
//! implementation should return `Err(...)` for every case and never crash or
//! write outside the image.

use std::process::Command;

use linker::reloc::apply_relocations;
use linker::soinfo::{Elf64_Sym, SoInfo};

const PAGE: usize = 4096;
const WORKER_ENV: &str = "LINKER_C3_CASE";
const WORKER_TEST: &str = "c3_worker_entry";

/// An mmap'd region of `data_pages` readable/writable pages followed by one
/// `PROT_NONE` guard page. Any out-of-bounds read/write into the guard page
/// faults deterministically.
struct GuardedMap {
    base: *mut u8,
    len: usize,
    data_pages: usize,
}

impl GuardedMap {
    fn new(data_pages: usize) -> Self {
        let len = (data_pages + 1) * PAGE;
        let base = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        assert_ne!(base, libc::MAP_FAILED, "mmap failed");
        let guard = unsafe { (base as *mut u8).add(data_pages * PAGE) };
        let rc = unsafe { libc::mprotect(guard as *mut libc::c_void, PAGE, libc::PROT_NONE) };
        assert_eq!(rc, 0, "mprotect guard page failed");
        Self {
            base: base as *mut u8,
            len,
            data_pages,
        }
    }

    fn ptr(&self) -> *mut u8 {
        self.base
    }

    fn addr(&self) -> usize {
        self.base as usize
    }

    fn guard(&self) -> *mut u8 {
        unsafe { self.base.add(self.data_pages * PAGE) }
    }
}

impl Drop for GuardedMap {
    fn drop(&mut self) {
        unsafe { libc::munmap(self.base as *mut libc::c_void, self.len) };
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct RawRela {
    r_offset: u64,
    r_info: u64,
    r_addend: i64,
}

fn write_rela(map: &GuardedMap, at: usize, r_offset: u64, r_type: u32, r_sym: u32, r_addend: i64) {
    let rela = RawRela {
        r_offset,
        r_info: ((r_sym as u64) << 32) | (r_type as u64),
        r_addend,
    };
    unsafe { (map.ptr().add(at) as *mut RawRela).write(rela) };
}

fn zero_sym() -> Elf64_Sym {
    Elf64_Sym {
        st_name: 0,
        st_info: 0,
        st_other: 0,
        st_shndx: 0,
        st_value: 0,
        st_size: 0,
    }
}

fn worker_oob_sym_index() {
    let map = GuardedMap::new(1);
    let base = map.addr();
    let mut si = SoInfo::default();
    si.base = base;
    si.size = 64; // get_sym_name_view rejects r_sym=171 (offset 4104 > 64)...
    si.symtab = Some(base);
    si.strtab = Some(base);
    si.strtab_size = 64;
    si.dynsym_count = 1;
    // ...but is_weak_sym still dereferences symtab + 171*24 = base + 4104,
    // which is 8 bytes into the PROT_NONE guard page.
    write_rela(&map, 0x100, 0, 7 /* R_X86_64_JUMP_SLOT */, 171, 0);
    si.rela = Some((base + 0x100, std::mem::size_of::<RawRela>()));

    match apply_relocations(&si, &|_| None) {
        Err(_) => {}
        Ok(()) => panic!(
            "C3 reproduced: apply_relocations returned Ok(()) for an out-of-bounds symbol index \
             (r_sym=171) instead of returning Err"
        ),
    }
}

fn worker_r_offset_oob() {
    let map = GuardedMap::new(2);
    let base = map.addr();
    // The image is only the first page; the second page is outside the image
    // and holds a canary that a valid relocation must never modify.
    let canary_off = PAGE + 16;
    let canary_addr = unsafe { map.ptr().add(canary_off) };
    let canary_val: u64 = 0x1122_3344_5566_7788;
    unsafe { (canary_addr as *mut u64).write(canary_val) };

    // R_X86_64_RELATIVE relocation whose r_offset points into the second page.
    write_rela(&map, 0x100, canary_off as u64, 8 /* R_X86_64_RELATIVE */, 0, 0x1234);
    let mut si = SoInfo::default();
    si.base = base;
    si.size = PAGE;
    si.dynsym_count = 0;
    si.rela = Some((base + 0x100, std::mem::size_of::<RawRela>()));

    let res = apply_relocations(&si, &|_| None);
    let after = unsafe { (canary_addr as *const u64).read() };
    assert_eq!(
        after, canary_val,
        "C3 reproduced: relocation with r_offset=0x{:x} outside image size 0x{:x} wrote \
         {:#x} over memory outside the image",
        canary_off, PAGE, after
    );
    assert!(
        res.is_err(),
        "C3 reproduced: out-of-image r_offset relocation was accepted (returned {:?})",
        res
    );
}

fn worker_huge_relasz() {
    let map = GuardedMap::new(1);
    let base = map.addr();
    let rela_off = PAGE - std::mem::size_of::<RawRela>();
    write_rela(&map, rela_off, 0, 8 /* R_X86_64_RELATIVE */, 0, 0);
    let mut si = SoInfo::default();
    si.base = base;
    si.size = PAGE;
    si.dynsym_count = 0;
    // Claims a gigantic relocation table starting at the last entry of the page;
    // the second entry lies in the guard page.
    si.rela = Some((base + rela_off, std::mem::size_of::<RawRela>() * 1_000_000));

    match apply_relocations(&si, &|_| None) {
        Err(_) => {}
        Ok(()) => panic!(
            "C3 reproduced: apply_relocations accepted DT_RELASZ extending far past the mapped \
             image instead of returning Err"
        ),
    }
}

fn worker_rela_addr_oob() {
    let map = GuardedMap::new(1);
    let base = map.addr();
    let mut si = SoInfo::default();
    si.base = base;
    si.size = PAGE;
    si.dynsym_count = 0;
    // DT_RELA points directly at the guard page.
    si.rela = Some((map.guard() as usize, std::mem::size_of::<RawRela>()));

    match apply_relocations(&si, &|_| None) {
        Err(_) => {}
        Ok(()) => panic!(
            "C3 reproduced: apply_relocations accepted a DT_RELA address outside the mapped image \
             instead of returning Err"
        ),
    }
}

fn worker_strtab_unterminated() {
    let map = GuardedMap::new(1);
    let base = map.addr();
    let symtab_off = 0x100;
    let symtab = unsafe { map.ptr().add(symtab_off) };
    // Symbol index 1 with st_name = 0.
    unsafe { (symtab.add(24) as *mut Elf64_Sym).write(zero_sym()) };

    // strtab occupies the final 8 bytes of the data page and contains no NUL;
    // the guard page follows immediately. `CStr::from_ptr` scans past strtab_size.
    let strtab_off = PAGE - 8;
    let strtab = unsafe { map.ptr().add(strtab_off) };
    unsafe { std::ptr::write_bytes(strtab, b'A', 8) };

    write_rela(&map, 0x200, 0, 7 /* R_X86_64_JUMP_SLOT */, 1, 0);
    let mut si = SoInfo::default();
    si.base = base;
    si.size = PAGE;
    si.symtab = Some(base + symtab_off);
    si.strtab = Some(base + strtab_off);
    si.strtab_size = 8;
    si.dynsym_count = 2;
    si.rela = Some((base + 0x200, std::mem::size_of::<RawRela>()));

    match apply_relocations(&si, &|_| None) {
        Err(_) => {}
        Ok(()) => panic!(
            "C3 reproduced: apply_relocations accepted an unterminated string table entry and \
             scanned past strtab_size instead of returning Err"
        ),
    }
}

fn worker_symtab_oob() {
    let map = GuardedMap::new(1);
    let base = map.addr();
    // Only one symbol entry fits at the end of the data page; symbol index 1
    // reads into the guard page.
    let symtab_off = PAGE - 24;
    let symtab = unsafe { map.ptr().add(symtab_off) };
    unsafe { (symtab as *mut Elf64_Sym).write(zero_sym()) };

    write_rela(&map, 0x100, 0, 7 /* R_X86_64_JUMP_SLOT */, 1, 0);
    let mut si = SoInfo::default();
    si.base = base;
    // Large total image size makes the buggy `sym_offset + 24 > soinfo.size`
    // check pass even though symtab has no room for index 1.
    si.size = 1 << 30;
    si.symtab = Some(base + symtab_off);
    si.strtab = Some(base);
    si.strtab_size = 16;
    si.dynsym_count = 1;
    si.rela = Some((base + 0x100, std::mem::size_of::<RawRela>()));

    match apply_relocations(&si, &|_| None) {
        Err(_) => {}
        Ok(()) => panic!(
            "C3 reproduced: apply_relocations accepted an out-of-bounds symbol table index \
             (checked against soinfo.size instead of symbol table extent) instead of returning Err"
        ),
    }
}

fn run_worker(case: &str) {
    match case {
        "oob_sym_index" => worker_oob_sym_index(),
        "r_offset_oob" => worker_r_offset_oob(),
        "huge_relasz" => worker_huge_relasz(),
        "rela_addr_oob" => worker_rela_addr_oob(),
        "strtab_unterminated" => worker_strtab_unterminated(),
        "symtab_oob" => worker_symtab_oob(),
        other => panic!("unknown C3 worker case: {}", other),
    }
}

#[test]
fn c3_worker_entry() {
    let case = match std::env::var(WORKER_ENV) {
        Ok(c) => c,
        Err(_) => return,
    };
    run_worker(&case);
}

fn run_case(case: &str) {
    let exe = std::env::current_exe().expect("current_exe");
    let output = Command::new(exe)
        .args(["--exact", WORKER_TEST, "--nocapture"])
        .env(WORKER_ENV, case)
        .output()
        .expect("failed to spawn worker test binary");
    if !output.status.success() {
        panic!(
            "C3 case `{}` reproduced a malformed-ELF relocation bug (child failed: {:?})\n\
             --- child stdout ---\n{}\n--- child stderr ---\n{}",
            case,
            output.status,
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr),
        );
    }
}

#[test]
fn c3_oob_symbol_index_does_not_read_out_of_bounds() {
    run_case("oob_sym_index");
}

#[test]
fn c3_out_of_image_r_offset_does_not_write_outside_image() {
    run_case("r_offset_oob");
}

#[test]
fn c3_huge_relasz_does_not_read_out_of_bounds() {
    run_case("huge_relasz");
}

#[test]
fn c3_rela_address_outside_image_is_rejected() {
    run_case("rela_addr_oob");
}

#[test]
fn c3_unterminated_strtab_entry_is_bounded() {
    run_case("strtab_unterminated");
}

#[test]
fn c3_symtab_index_bounds_use_symbol_table_extent() {
    run_case("symtab_oob");
}
