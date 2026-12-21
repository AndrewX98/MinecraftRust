use crate::soinfo::{Elf64_Sym, RelocType, SoInfo};

const R_X86_64_RELATIVE: u32 = 8;
const R_X86_64_64: u32 = 1;
const R_X86_64_GLOB_DAT: u32 = 6;
const R_X86_64_JUMP_SLOT: u32 = 7;
const R_X86_64_PC32: u32 = 2;

const R_AARCH64_RELATIVE: u32 = 1027;
const R_AARCH64_ABS64: u32 = 257;
const R_AARCH64_GLOB_DAT: u32 = 1025;
const R_AARCH64_JUMP_SLOT: u32 = 1026;

const SYM_ENT_SIZE: usize = std::mem::size_of::<Elf64_Sym>();

#[derive(Debug, thiserror::Error)]
pub enum RelocError {
    #[error("Unsupported relocation type: {0}")]
    UnsupportedType(u32),
    #[error("Symbol not found: {0}")]
    SymbolNotFound(String),
    #[error("Invalid relocation table: {0}")]
    InvalidTable(String),
    #[error("Invalid relocation: {0}")]
    InvalidRelocation(String),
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

/// Validate a relocation table's address/size/alignment against the loaded
/// image and return its entry count.
fn table_entry_count(
    soinfo: &SoInfo,
    addr: usize,
    size: usize,
    entsize: usize,
    align: usize,
    label: &str,
) -> Result<usize, RelocError> {
    if size == 0 {
        return Ok(0);
    }
    if size % entsize != 0 {
        return Err(RelocError::InvalidTable(format!(
            "{}: size {:#x} is not a multiple of entry size {}",
            label, size, entsize
        )));
    }
    if addr % align != 0 {
        return Err(RelocError::InvalidTable(format!(
            "{}: address {:#x} is not aligned to {}",
            label, addr, align
        )));
    }
    let end = addr.checked_add(size).ok_or_else(|| {
        RelocError::InvalidTable(format!("{}: address/size overflow", label))
    })?;
    if soinfo.base == 0 {
        return Err(RelocError::InvalidTable(format!(
            "{}: invalid image base",
            label
        )));
    }
    let img_end = soinfo.base.checked_add(soinfo.size).ok_or_else(|| {
        RelocError::InvalidTable(format!("{}: image range overflow", label))
    })?;
    if addr < soinfo.base || end > img_end {
        return Err(RelocError::InvalidTable(format!(
            "{}: table [{:#x}, {:#x}) is outside image [{:#x}, {:#x})",
            label, addr, end, soinfo.base, img_end
        )));
    }
    Ok(size / entsize)
}

/// Read a symbol table entry, validating both the dynsym index and the entry's
/// address against the loaded image.
fn symbol_at(soinfo: &SoInfo, sym_idx: u32) -> Option<Elf64_Sym> {
    let symtab = soinfo.symtab?;
    if (sym_idx as usize) >= soinfo.dynsym_count {
        return None;
    }
    let offset = (sym_idx as usize).checked_mul(SYM_ENT_SIZE)?;
    let addr = symtab.checked_add(offset)?;
    let end = addr.checked_add(SYM_ENT_SIZE)?;
    let img_end = soinfo.base.checked_add(soinfo.size)?;
    if symtab < soinfo.base || addr < soinfo.base || end > img_end {
        return None;
    }
    Some(unsafe { std::ptr::read_unaligned(addr as *const Elf64_Sym) })
}

fn validate_sym_index(soinfo: &SoInfo, r_sym: u32) -> Result<(), RelocError> {
    if r_sym == 0 {
        return Ok(());
    }
    let symtab = soinfo.symtab.ok_or_else(|| {
        RelocError::InvalidRelocation(format!(
            "symbol index {} without a symbol table",
            r_sym
        ))
    })?;
    if (r_sym as usize) >= soinfo.dynsym_count {
        return Err(RelocError::InvalidRelocation(format!(
            "symbol index {} out of bounds (dynsym_count {})",
            r_sym, soinfo.dynsym_count
        )));
    }
    let offset = (r_sym as usize).checked_mul(SYM_ENT_SIZE).ok_or_else(|| {
        RelocError::InvalidRelocation(format!("symbol index {} offset overflow", r_sym))
    })?;
    let addr = symtab.checked_add(offset).ok_or_else(|| {
        RelocError::InvalidRelocation(format!("symbol index {} address overflow", r_sym))
    })?;
    let end = addr.checked_add(SYM_ENT_SIZE).ok_or_else(|| {
        RelocError::InvalidRelocation(format!("symbol index {} entry overflow", r_sym))
    })?;
    let img_end = soinfo.base.checked_add(soinfo.size).ok_or_else(|| {
        RelocError::InvalidRelocation("image range overflow".to_string())
    })?;
    if soinfo.base == 0 || symtab < soinfo.base || addr < soinfo.base || end > img_end {
        return Err(RelocError::InvalidRelocation(format!(
            "symbol entry {} [{:#x}, {:#x}) is outside image [{:#x}, {:#x})",
            r_sym, addr, end, soinfo.base, img_end
        )));
    }
    Ok(())
}

/// Validate a relocation target offset (`r_offset` + write width) against the
/// image size and alignment, returning the absolute write address.
fn validate_place(soinfo: &SoInfo, r_offset: u64, width: usize) -> Result<usize, RelocError> {
    let off = usize::try_from(r_offset).map_err(|_| {
        RelocError::InvalidRelocation(format!("r_offset {:#x} out of range", r_offset))
    })?;
    let end = off.checked_add(width).ok_or_else(|| {
        RelocError::InvalidRelocation(format!("r_offset {:#x} + {} overflow", r_offset, width))
    })?;
    if end > soinfo.size {
        return Err(RelocError::InvalidRelocation(format!(
            "r_offset {:#x} + {} exceeds image size {:#x}",
            r_offset, width, soinfo.size
        )));
    }
    // 64-bit GOT/data slots must be naturally aligned; 32-bit PC-relative
    // relocations may target an unaligned immediate inside an instruction
    // (x86_64 permits unaligned accesses, and we use unaligned writes).
    if width >= 8 && off % width != 0 {
        return Err(RelocError::InvalidRelocation(format!(
            "r_offset {:#x} is not aligned to {}",
            r_offset, width
        )));
    }
    if soinfo.base == 0 {
        return Err(RelocError::InvalidRelocation(
            "invalid image base".to_string(),
        ));
    }
    soinfo.base.checked_add(off).ok_or_else(|| {
        RelocError::InvalidRelocation(format!("r_offset {:#x} address overflow", r_offset))
    })
}

fn apply_rela(
    soinfo: &SoInfo,
    addr: usize,
    size: usize,
    get_symbol: &dyn Fn(&str) -> Option<usize>,
    errors: &mut Vec<RelocError>,
) {
    let count = match table_entry_count(
        soinfo,
        addr,
        size,
        std::mem::size_of::<Rela>(),
        std::mem::align_of::<Rela>(),
        "DT_RELA",
    ) {
        Ok(c) => c,
        Err(e) => {
            errors.push(e);
            return;
        }
    };
    if count == 0 {
        return;
    }
    let relas = unsafe { std::slice::from_raw_parts(addr as *const Rela, count) };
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

    for rela in relas.iter() {
        let r_type = (rela.r_info & 0xffffffff) as u32;
        let r_sym = (rela.r_info >> 32) as u32;
        if let Err(e) = validate_sym_index(soinfo, r_sym) {
            errors.push(e);
            continue;
        }
        let width = match r_type {
            R_X86_64_RELATIVE | R_AARCH64_RELATIVE
            | R_X86_64_64 | R_X86_64_GLOB_DAT | R_AARCH64_ABS64 | R_AARCH64_GLOB_DAT
            | R_X86_64_JUMP_SLOT | R_AARCH64_JUMP_SLOT => 8usize,
            R_X86_64_PC32 => 4usize,
            _ => {
                errors.push(RelocError::UnsupportedType(r_type));
                continue;
            }
        };
        let place = match validate_place(soinfo, rela.r_offset, width) {
            Ok(p) => p,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        match r_type {
            R_X86_64_RELATIVE | R_AARCH64_RELATIVE => {
                let val = (soinfo.base as u64).wrapping_add(rela.r_addend as u64);
                unsafe { std::ptr::write_unaligned(place as *mut u64, val); }
            }
            R_X86_64_64 | R_X86_64_GLOB_DAT | R_AARCH64_ABS64 | R_AARCH64_GLOB_DAT => {
                let sym_val = resolve_cached(r_sym, &mut last_sym, &mut last_val);
                if let Some(sv) = sym_val {
                    let val = (sv as u64).wrapping_add(rela.r_addend as u64);
                    unsafe { std::ptr::write_unaligned(place as *mut u64, val); }
                } else if r_sym != 0 && !is_weak_sym(soinfo, r_sym) {
                    let sym_name = get_sym_name(soinfo, r_sym);
                    errors.push(RelocError::SymbolNotFound(sym_name));
                }
            }
            R_X86_64_JUMP_SLOT | R_AARCH64_JUMP_SLOT => {
                let sym_val = resolve_cached(r_sym, &mut last_sym, &mut last_val);
                if let Some(sv) = sym_val {
                    unsafe { std::ptr::write_unaligned(place as *mut u64, sv as u64); }
                } else if r_sym != 0 && !is_weak_sym(soinfo, r_sym) {
                    let sym_name = get_sym_name(soinfo, r_sym);
                    errors.push(RelocError::SymbolNotFound(sym_name));
                }
            }
            R_X86_64_PC32 => {
                let sym_val = resolve_cached(r_sym, &mut last_sym, &mut last_val);
                if let Some(sv) = sym_val {
                    let val = (sv as u64).wrapping_add(rela.r_addend as u64).wrapping_sub(place as u64);
                    unsafe { std::ptr::write_unaligned(place as *mut u32, val as u32); }
                } else if r_sym != 0 && !is_weak_sym(soinfo, r_sym) {
                    let sym_name = get_sym_name(soinfo, r_sym);
                    errors.push(RelocError::SymbolNotFound(sym_name));
                }
            }
            _ => unreachable!(),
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
    let count = match table_entry_count(
        soinfo,
        addr,
        size,
        std::mem::size_of::<Rel>(),
        std::mem::align_of::<Rel>(),
        "DT_REL",
    ) {
        Ok(c) => c,
        Err(e) => {
            errors.push(e);
            return;
        }
    };
    if count == 0 {
        return;
    }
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

    for rel in rels.iter() {
        let r_type = (rel.r_info & 0xffffffff) as u32;
        let r_sym = (rel.r_info >> 32) as u32;
        if let Err(e) = validate_sym_index(soinfo, r_sym) {
            errors.push(e);
            continue;
        }
        match r_type {
            R_X86_64_RELATIVE | R_AARCH64_RELATIVE
            | R_X86_64_64 | R_X86_64_GLOB_DAT | R_AARCH64_ABS64 | R_AARCH64_GLOB_DAT
            | R_X86_64_JUMP_SLOT | R_AARCH64_JUMP_SLOT => {}
            _ => {
                errors.push(RelocError::UnsupportedType(r_type));
                continue;
            }
        }
        let place = match validate_place(soinfo, rel.r_offset, 8) {
            Ok(p) => p,
            Err(e) => {
                errors.push(e);
                continue;
            }
        };
        let addend = unsafe { std::ptr::read_unaligned(place as *const i64) };

        match r_type {
            R_X86_64_RELATIVE | R_AARCH64_RELATIVE => {
                let val = (soinfo.base as u64).wrapping_add(addend as u64);
                unsafe { std::ptr::write_unaligned(place as *mut u64, val); }
            }
            R_X86_64_64 | R_X86_64_GLOB_DAT | R_AARCH64_ABS64 | R_AARCH64_GLOB_DAT => {
                let sym_val = resolve_cached(r_sym, &mut last_sym, &mut last_val);
                if let Some(sv) = sym_val {
                    unsafe { std::ptr::write_unaligned(place as *mut u64, sv as u64); }
                } else if r_sym != 0 && !is_weak_sym(soinfo, r_sym) {
                    let sym_name = get_sym_name(soinfo, r_sym);
                    errors.push(RelocError::SymbolNotFound(sym_name));
                }
            }
            R_X86_64_JUMP_SLOT | R_AARCH64_JUMP_SLOT => {
                let sym_val = resolve_cached(r_sym, &mut last_sym, &mut last_val);
                if let Some(sv) = sym_val {
                    unsafe { std::ptr::write_unaligned(place as *mut u64, sv as u64); }
                } else if r_sym != 0 && !is_weak_sym(soinfo, r_sym) {
                    let sym_name = get_sym_name(soinfo, r_sym);
                    errors.push(RelocError::SymbolNotFound(sym_name));
                }
            }
            _ => unreachable!(),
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
    match symbol_at(soinfo, sym_idx) {
        Some(sym) => sym.st_info >> 4 == STB_WEAK,
        None => false,
    }
}

fn get_sym_name(soinfo: &SoInfo, sym_idx: u32) -> String {
    get_sym_name_view(soinfo, sym_idx).unwrap_or("").to_string()
}

/// Borrowed view into strtab — zero allocation. `strtab`/`symtab` point into the
/// mmap'd image at `soinfo.base`, which lives for the process lifetime.
fn get_sym_name_view(soinfo: &SoInfo, sym_idx: u32) -> Option<&'static str> {
    let sym = symbol_at(soinfo, sym_idx)?;
    let strtab = soinfo.strtab?;
    let st_name = sym.st_name as usize;
    if st_name >= soinfo.strtab_size {
        return None;
    }
    let strtab_end = strtab.checked_add(soinfo.strtab_size)?;
    let img_end = soinfo.base.checked_add(soinfo.size)?;
    if strtab < soinfo.base || strtab_end > img_end {
        return None;
    }
    let start = strtab.checked_add(st_name)?;
    let remaining = soinfo.strtab_size - st_name;
    let bytes = unsafe { std::slice::from_raw_parts(start as *const u8, remaining) };
    let nul_pos = bytes.iter().position(|&b| b == 0)?;
    let s = std::str::from_utf8(&bytes[..nul_pos]).ok()?;
    // SAFETY: strtab is NUL-terminated and lives in executable mmap.
    // Extend lifetime to 'static — caller uses it only during relocation.
    Some(unsafe { std::mem::transmute::<&str, &'static str>(s) })
}
