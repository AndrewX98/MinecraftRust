use crate::soinfo::{RelocType, SoInfo};

const R_X86_64_RELATIVE: u32 = 8;
const R_X86_64_64: u32 = 1;
const R_X86_64_GLOB_DAT: u32 = 6;
const R_X86_64_JUMP_SLOT: u32 = 7;
const R_X86_64_PC32: u32 = 2;

const R_AARCH64_RELATIVE: u32 = 1027;
const R_AARCH64_ABS64: u32 = 257;
const R_AARCH64_GLOB_DAT: u32 = 1025;
const R_AARCH64_JUMP_SLOT: u32 = 1026;

#[derive(Debug, thiserror::Error)]
pub enum RelocError {
    #[error("Unsupported relocation type: {0}")]
    UnsupportedType(u32),
    #[error("Symbol not found: {0}")]
    SymbolNotFound(String),
}

pub fn apply_relocations(
    soinfo: &SoInfo,
    get_symbol: &dyn Fn(&str) -> Option<usize>,
) -> Result<(), Vec<RelocError>> {
    let mut errors = Vec::new();

    if let Some((rela_addr, rela_size)) = soinfo.rela {
        apply_rela(soinfo, rela_addr, rela_size, get_symbol, &mut errors);
    }
    if let Some((rel_addr, rel_size)) = soinfo.rel {
        apply_rel(soinfo, rel_addr, rel_size, get_symbol, &mut errors);
    }
    if let Some((plt_addr, plt_size)) = soinfo.pltrel {
        match soinfo.pltrel_type {
            RelocType::Rela => apply_rela(soinfo, plt_addr, plt_size, get_symbol, &mut errors),
            RelocType::Rel => apply_rel(soinfo, plt_addr, plt_size, get_symbol, &mut errors),
        }
    }

    if errors.is_empty() { Ok(()) } else { Err(errors) }
}

/// TEMP DEBUG: dump GOT slot addresses+values for named symbols (JUMP_SLOT/
/// GLOB_DAT/etc.) so a misbound PLT slot can be observed directly.
pub fn debug_dump_named_slots(soinfo: &SoInfo, names: &[&str]) {
    let mut walk = |addr: usize, size: usize, entry: usize, is_rela: bool| {
        let count = size / entry;
        for i in 0..count {
            let eaddr = addr + i * entry;
            let (r_offset, r_info) = unsafe {
                if is_rela {
                    let r = eaddr as *const Rela;
                    ((*r).r_offset, (*r).r_info)
                } else {
                    let r = eaddr as *const Rel;
                    ((*r).r_offset, (*r).r_info)
                }
            };
            let r_sym = (r_info >> 32) as u32;
            let r_type = (r_info & 0xffffffff) as u32;
            let nm = get_sym_name_view(soinfo, r_sym).unwrap_or("");
            if names.contains(&nm) {
                let place = (soinfo.base as u64).wrapping_add(r_offset) as usize;
                let val = unsafe { *(place as *const u64) };
                eprintln!("LINKDBG slot sym={} type={} r_sym={} place={:#x} val={:#x}",
                    nm, r_type, r_sym, place, val);
            }
        }
    };
    if let Some((a, s)) = soinfo.rela {
        walk(a, s, std::mem::size_of::<Rela>(), true);
    }
    if let Some((a, s)) = soinfo.rel {
        walk(a, s, std::mem::size_of::<Rel>(), false);
    }
    if let Some((a, s)) = soinfo.pltrel {
        let is_rela = soinfo.pltrel_type == RelocType::Rela;
        walk(a, s, if is_rela { std::mem::size_of::<Rela>() } else { std::mem::size_of::<Rel>() }, is_rela);
    }
}

#[repr(C)]
struct Rela {
    r_offset: u64,
    r_info: u64,
    r_addend: i64,
}

#[repr(C)]
struct Rel {
    r_offset: u64,
    r_info: u64,
}

fn apply_rela(
    soinfo: &SoInfo,
    addr: usize,
    size: usize,
    get_symbol: &dyn Fn(&str) -> Option<usize>,
    errors: &mut Vec<RelocError>,
) {
    let _count = size / std::mem::size_of::<Rela>();
    let relas = unsafe { std::slice::from_raw_parts(addr as *const Rela, _count) };
    let dynsym_count = soinfo.dynsym_count;
    let use_vec = dynsym_count > 0 && dynsym_count < 2_000_000;
    let mut vec_cache: Vec<Option<Option<usize>>> = if use_vec { vec![None; dynsym_count] } else { Vec::new() };
    let mut map_cache: std::collections::HashMap<u32, Option<usize>> =
        if use_vec { std::collections::HashMap::new() } else { std::collections::HashMap::with_capacity(4096) };
    let mut last_sym: u32 = u32::MAX;
    let mut last_val: Option<usize> = None;
    let mut resolve_cached = |r_sym: u32, last_sym: &mut u32, last_val: &mut Option<usize>| -> Option<usize> {
        if r_sym == *last_sym {
            return *last_val;
        }
        let v = if use_vec && (r_sym as usize) < vec_cache.len() {
            match vec_cache[r_sym as usize] {
                Some(cached) => cached,
                None => {
                    let r = resolve_sym(soinfo, r_sym, get_symbol);
                    vec_cache[r_sym as usize] = Some(r);
                    r
                }
            }
        } else if use_vec {
            resolve_sym(soinfo, r_sym, get_symbol)
        } else {
            *map_cache.entry(r_sym).or_insert_with(|| resolve_sym(soinfo, r_sym, get_symbol))
        };
        *last_sym = r_sym;
        *last_val = v;
        v
    };

    for (_, rela) in relas.iter().enumerate() {
        let r_type = (rela.r_info & 0xffffffff) as u32;
        let r_sym = (rela.r_info >> 32) as u32;
        let place = (soinfo.base as u64).wrapping_add(rela.r_offset) as usize;
        match r_type {
            R_X86_64_RELATIVE | R_AARCH64_RELATIVE => {
                let val = (soinfo.base as u64).wrapping_add(rela.r_addend as u64);
                unsafe { std::ptr::write(place as *mut u64, val); }
            }
            R_X86_64_64 | R_X86_64_GLOB_DAT | R_AARCH64_ABS64 | R_AARCH64_GLOB_DAT => {
                let sym_val = resolve_cached(r_sym, &mut last_sym, &mut last_val);
                if let Some(sv) = sym_val {
                    let val = (sv as u64).wrapping_add(rela.r_addend as u64);
                    unsafe { std::ptr::write(place as *mut u64, val); }
                } else if r_sym != 0 && !is_weak_sym(soinfo, r_sym) {
                    let sym_name = get_sym_name(soinfo, r_sym);
                    errors.push(RelocError::SymbolNotFound(sym_name));
                }
            }
            R_X86_64_JUMP_SLOT | R_AARCH64_JUMP_SLOT => {
                let sym_val = resolve_cached(r_sym, &mut last_sym, &mut last_val);
                if let Some(sv) = sym_val {
                    unsafe { std::ptr::write(place as *mut u64, sv as u64); }
                } else if r_sym != 0 && !is_weak_sym(soinfo, r_sym) {
                    let sym_name = get_sym_name(soinfo, r_sym);
                    errors.push(RelocError::SymbolNotFound(sym_name));
                }
            }
            R_X86_64_PC32 => {
                let sym_val = resolve_cached(r_sym, &mut last_sym, &mut last_val);
                if let Some(sv) = sym_val {
                    let val = (sv as u64).wrapping_add(rela.r_addend as u64).wrapping_sub(place as u64);
                    unsafe { std::ptr::write(place as *mut u32, val as u32); }
                } else if r_sym != 0 && !is_weak_sym(soinfo, r_sym) {
                    let sym_name = get_sym_name(soinfo, r_sym);
                    errors.push(RelocError::SymbolNotFound(sym_name));
                }
            }
            _ => errors.push(RelocError::UnsupportedType(r_type)),
        }
    }
}

fn apply_rel(
    soinfo: &SoInfo,
    addr: usize,
    size: usize,
    get_symbol: &dyn Fn(&str) -> Option<usize>,
    errors: &mut Vec<RelocError>,
) {
    let count = size / std::mem::size_of::<Rel>();
    let rels = unsafe { std::slice::from_raw_parts(addr as *const Rel, count) };
    let dynsym_count = soinfo.dynsym_count;
    let use_vec = dynsym_count > 0 && dynsym_count < 2_000_000;
    let mut vec_cache: Vec<Option<Option<usize>>> = if use_vec { vec![None; dynsym_count] } else { Vec::new() };
    let mut map_cache: std::collections::HashMap<u32, Option<usize>> =
        if use_vec { std::collections::HashMap::new() } else { std::collections::HashMap::with_capacity(1024) };
    let mut last_sym: u32 = u32::MAX;
    let mut last_val: Option<usize> = None;
    let mut resolve_cached = |r_sym: u32, last_sym: &mut u32, last_val: &mut Option<usize>| -> Option<usize> {
        if r_sym == *last_sym {
            return *last_val;
        }
        let v = if use_vec && (r_sym as usize) < vec_cache.len() {
            match vec_cache[r_sym as usize] {
                Some(cached) => cached,
                None => {
                    let r = resolve_sym(soinfo, r_sym, get_symbol);
                    vec_cache[r_sym as usize] = Some(r);
                    r
                }
            }
        } else if use_vec {
            resolve_sym(soinfo, r_sym, get_symbol)
        } else {
            *map_cache.entry(r_sym).or_insert_with(|| resolve_sym(soinfo, r_sym, get_symbol))
        };
        *last_sym = r_sym;
        *last_val = v;
        v
    };

    for (_, rel) in rels.iter().enumerate() {
        let r_type = (rel.r_info & 0xffffffff) as u32;
        let r_sym = (rel.r_info >> 32) as u32;
        let place = (soinfo.base as u64).wrapping_add(rel.r_offset) as usize;
        let addend = unsafe { std::ptr::read(place as *const i64) };

        match r_type {
            R_X86_64_RELATIVE | R_AARCH64_RELATIVE => {
                let val = (soinfo.base as u64).wrapping_add(addend as u64);
                unsafe { std::ptr::write(place as *mut u64, val); }
            }
            R_X86_64_64 | R_X86_64_GLOB_DAT | R_AARCH64_ABS64 | R_AARCH64_GLOB_DAT => {
                let sym_val = resolve_cached(r_sym, &mut last_sym, &mut last_val);
                if let Some(sv) = sym_val {
                    unsafe { std::ptr::write(place as *mut u64, sv as u64); }
                } else if r_sym != 0 && !is_weak_sym(soinfo, r_sym) {
                    let sym_name = get_sym_name(soinfo, r_sym);
                    errors.push(RelocError::SymbolNotFound(sym_name));
                }
            }
            R_X86_64_JUMP_SLOT | R_AARCH64_JUMP_SLOT => {
                let sym_val = resolve_cached(r_sym, &mut last_sym, &mut last_val);
                if let Some(sv) = sym_val {
                    unsafe { std::ptr::write(place as *mut u64, sv as u64); }
                } else if r_sym != 0 && !is_weak_sym(soinfo, r_sym) {
                    let sym_name = get_sym_name(soinfo, r_sym);
                    errors.push(RelocError::SymbolNotFound(sym_name));
                }
            }
            _ => errors.push(RelocError::UnsupportedType(r_type)),
        }
    }
}

fn resolve_sym(
    soinfo: &SoInfo,
    sym_idx: u32,
    get_symbol: &dyn Fn(&str) -> Option<usize>,
) -> Option<usize> {
    if sym_idx == 0 {
        return None;
    }
    // Fast path: borrow strtab string without allocation (avoids 214k String allocs
    // for libminecraftpe.so). strtab lives in the mmap'd image at soinfo.base.
    if let Some(name) = get_sym_name_view(soinfo, sym_idx) {
        if let Some(&addr) = soinfo.external_symbols.get(name) {
            return Some(addr);
        }
        if let Some(addr) = get_symbol(name) {
            return Some(addr);
        }
        return None;
    }
    // Fallback: bounds failure -> try allocating path (rare)
    let sym_name = get_sym_name(soinfo, sym_idx);
    if sym_name.is_empty() {
        return None;
    }
    if let Some(&addr) = soinfo.external_symbols.get(&sym_name) {
        return Some(addr);
    }
    get_symbol(&sym_name)
}

/// True if the symbol has STB_WEAK binding — unresolved weak symbols bind to
/// null instead of being an error (gcc emits weak ITM/gmon refs in every
/// shared object).
fn is_weak_sym(soinfo: &SoInfo, sym_idx: u32) -> bool {
    const STB_WEAK: u8 = 2;
    let symtab = match soinfo.symtab {
        Some(s) => s,
        None => return false,
    };
    unsafe {
        let sym = *(symtab as *const crate::soinfo::Elf64_Sym).add(sym_idx as usize);
        sym.st_info >> 4 == STB_WEAK
    }
}

fn get_sym_name(soinfo: &SoInfo, sym_idx: u32) -> String {
    get_sym_name_view(soinfo, sym_idx).unwrap_or("").to_string()
}

/// Borrowed view into strtab — zero allocation. `strtab`/`symtab` point into the
/// mmap'd image at `soinfo.base`, which lives for the process lifetime.
fn get_sym_name_view(soinfo: &SoInfo, sym_idx: u32) -> Option<&'static str> {
    let symtab = soinfo.symtab?;
    let strtab = soinfo.strtab?;
    let sym_size = 24usize;
    let sym_offset = sym_idx as usize * sym_size;
    if sym_offset + sym_size > soinfo.size {
        return None;
    }
    unsafe {
        let sym_ptr = (symtab as *const u8).add(sym_offset) as *const u32;
        let st_name = sym_ptr.read() as usize;
        if st_name >= soinfo.strtab_size {
            return None;
        }
        let name_ptr = (strtab as *const u8).add(st_name) as *const i8;
        let cstr = std::ffi::CStr::from_ptr(name_ptr);
        // SAFETY: strtab is NUL-terminated and lives in executable mmap.
        // Extend lifetime to 'static — caller uses it only during relocation.
        let s = cstr.to_str().ok()?;
        Some(std::mem::transmute::<&str, &'static str>(s))
    }
}
