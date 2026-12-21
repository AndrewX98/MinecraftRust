#![allow(warnings)]
pub mod base_strings;
pub mod block_allocator;
pub mod cfi;
pub mod debug;
pub mod dlwarning;
pub mod gdb_support;
pub mod linker_config;
pub mod linker_main;
pub mod linker_stubs;
pub mod loader;
pub mod phdr;
pub mod mapped_file_fragment;
pub mod reloc;
pub mod relocate;
pub mod reloc_iter;
pub mod sdk_versions;
pub mod tls;
pub mod soinfo;
pub mod symbol;
pub mod libdl;
pub mod namespaces;
pub mod properties;
pub mod utils;

use soinfo::SoInfo;
use std::collections::{HashMap, HashSet};
use std::os::unix::io::AsRawFd;
use std::sync::{LazyLock, RwLock};

pub type Handle = usize;

#[derive(Clone)]
pub struct LoadedLibrary {
    pub soinfo: SoInfo,
    pub ref_count: u32,
    pub is_stub: bool,
    pub is_linked: bool,
}

struct LinkerState {
    libraries_by_handle: HashMap<Handle, LoadedLibrary>,
    libraries_by_name: HashMap<String, Handle>,
    global_symbols: HashMap<String, usize>,
    next_handle: Handle,
    search_paths: Vec<String>,
}

impl LinkerState {
    fn new() -> Self {
        Self {
            libraries_by_handle: HashMap::new(),
            libraries_by_name: HashMap::new(),
            global_symbols: HashMap::new(),
            next_handle: 1,
            search_paths: Vec::new(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum LinkerError {
    #[error("Library not found: {0}")]
    LibraryNotFound(String),
    #[error("Symbol not found: {0}")]
    SymbolNotFound(String),
    #[error("Load error: {0}")]
    Load(String),
}

static STATE: LazyLock<RwLock<LinkerState>> = LazyLock::new(|| RwLock::new(LinkerState::new()));
static HOST_DLSYM_CACHE: LazyLock<std::sync::Mutex<HashMap<String, Option<usize>>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// Stable NUL-terminated copies of library names handed to C consumers via
/// `linker_rust_get_library_name` / `dladdr`'s `dli_fname`. Keyed by name so a
/// CString buffer never moves once published.
static LIB_NAME_CSTR_CACHE: LazyLock<std::sync::Mutex<HashMap<String, std::ffi::CString>>> =
    LazyLock::new(|| std::sync::Mutex::new(HashMap::new()));

/// Set by load_library_internal / the game-lib path: true if the most recent
/// ELF load had unresolved relocations. ModLoader refuses to run entry points
/// of a library whose GOT was not fully bound (calling into a lazy-PLT
/// placeholder would jump to an unmapped address).
static LAST_LOAD_RELOC_ERRORS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn last_load_had_reloc_errors() -> bool {
    LAST_LOAD_RELOC_ERRORS.load(std::sync::atomic::Ordering::SeqCst)
}

#[no_mangle]
pub extern "C" fn linker_last_load_had_reloc_errors() -> bool {
    last_load_had_reloc_errors()
}

pub fn resolve_symbol(name: &str) -> Option<usize> {
    let state = STATE.read().unwrap();
    if let Some(&addr) = state.global_symbols.get(name) {
        return Some(addr);
    }
    for (_, lib) in &state.libraries_by_handle {
        if lib.is_stub {
            continue;
        }
        if let Some((addr, _)) = symbol::find_symbol(&lib.soinfo, name) {
            if addr != 0 {
                return Some(addr);
            }
        }
        if let Some(&addr) = lib.soinfo.external_symbols.get(name) {
            return Some(addr);
        }
    }
    drop(state);
    // Host fallback: mods compiled against the host toolchain import plain
    // glibc symbols (printf, ...). Resolve them from the default namespace
    // instead of ELF-loading the host libraries ourselves.
    let cname = std::ffi::CString::new(name).ok()?;
    let addr = unsafe { libc::dlsym(libc::RTLD_DEFAULT, cname.as_ptr()) };
    if addr.is_null() {
        None
    } else {
        Some(addr as usize)
    }
}

fn host_page_size() -> usize {
    let ps = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if ps > 0 { ps as usize } else { 0x1000 }
}

pub fn init() {
    static ONCE: std::sync::OnceLock<()> = std::sync::OnceLock::new();
    ONCE.get_or_init(|| {
        log::info!("linker: initializing");
        *STATE.write().unwrap() = LinkerState::new();
        let dl_syms = libdl::get_dl_symbols();
        load_library_internal("libdl.so", &dl_syms, true);
        log::info!("linker: initialized");
    });
}

/// Libraries the C++ bionic linker already loads before Rust loads
/// `libminecraftpe.so` (see `MinecraftUtils::loadMinecraftLib`).
///
/// Re-mapping a second copy in the Rust linker is catastrophic: the second
/// image cannot resolve its libc imports cleanly (thousands of unresolved
/// JUMP_SLOTs), so its constructors and C++ runtime are half-broken. Game
/// DT_INIT_ARRAY then jumps into that broken image (e.g. `shared_timed_mutex`
/// ctor → SIGSEGV at a raw ELF offset like `0x12a3e6`).
///
/// Skip re-load; symbol lookup falls through to the Rust linker's existing
/// state, which contains the healthy first image.
fn load_dependencies(
    soinfo: &mut SoInfo,
    _data: &[u8],
    name: &str,
    external_symbols: &HashMap<String, *mut std::ffi::c_void>,
) {
    let deps = soinfo.dependencies.clone();
    log::info!("linker: {} has {} deps: {:?}", name, deps.len(), deps);
    for dep_name in &deps {
        if dep_name == "libc.so" {
            continue;
        }
        if dep_name == "libm.so" || dep_name == "libdl.so" || dep_name == "libz.so" {
            continue;
        }
        if dep_name == "libGLESv2.so" || dep_name == "libOpenSLES.so" || dep_name == "libstdc++.so" {
            continue;
        }
        // fmod is Rust-owned (linker_rust_dlopen_fmod loads it before the game
        // lib's deps are processed), so is_loaded() catches it here — no longer
        // needs the old is_cpp_preloaded_dependency escape hatch.
        if is_loaded(dep_name) {
            continue;
        }
        log::debug!("linker: loading dependency {} for {}", dep_name, name);
        load_library_internal(dep_name, external_symbols, false);
    }
}

fn is_loaded(name: &str) -> bool {
    let state = STATE.read().unwrap();
    state.libraries_by_name.contains_key(name)
}

/// Register defined GLOBAL/WEAK non-TLS symbols into `global_symbols`.
///
/// Must NOT register `SHN_UNDEF` imports: those have `st_value == 0`, so
/// `base + 0 == base` would poison the table. That caused JUMP_SLOT entries
/// (e.g. `__cxa_guard_acquire`) to point at the ELF header and SIGSEGV when
/// DT_INIT_ARRAY constructors ran.
fn register_global_exports(state: &mut LinkerState, soinfo: &SoInfo) {
    const SHN_UNDEF: u16 = 0;
    const STB_GLOBAL: u8 = 1;
    const STB_WEAK: u8 = 2;
    const STT_TLS: u8 = 6;

    let (Some(symtab), Some(strtab)) = (soinfo.symtab, soinfo.strtab) else {
        return;
    };
    let base = soinfo.base;
    let end = base + soinfo.size;
    let mut i = 0usize;
    loop {
        let entry_addr = symtab.wrapping_add(i * 24);
        if entry_addr >= end || entry_addr < symtab {
            break;
        }
        unsafe {
            let sym = *(entry_addr as *const crate::soinfo::Elf64_Sym);
            // Heuristic end of symbol table (null-ish entry).
            if sym.st_name == 0 && sym.st_shndx == 0 && sym.st_value == 0 && i > 0 {
                break;
            }
            if sym.st_name == 0 || (sym.st_name as usize) >= soinfo.strtab_size {
                i += 1;
                continue;
            }
            // Skip undefined imports — never publish base+0 as a symbol address.
            if sym.st_shndx == SHN_UNDEF {
                i += 1;
                continue;
            }
            let bind = sym.st_info >> 4;
            let typ = sym.st_info & 0xf;
            if typ == STT_TLS || (bind != STB_GLOBAL && bind != STB_WEAK) {
                i += 1;
                continue;
            }
            let name_ptr = (strtab as *const u8).add(sym.st_name as usize);
            let cstr = std::ffi::CStr::from_ptr(name_ptr as *const i8);
            if let Ok(s) = cstr.to_str() {
                if !s.is_empty() {
                    let addr = base.wrapping_add(sym.st_value as usize);
                    state.global_symbols.entry(s.to_string()).or_insert(addr);
                }
            }
        }
        i += 1;
    }
}

/// Normalize a library name to its soname form. Full names pass through
/// (`libc.so`, and versioned sonames like `libaaudio.so.2`); bare base names
/// get the `lib{}.so` wrapper (`EGL` → `libEGL.so`).
fn normalize_soname(name_: &str) -> String {
    if name_.ends_with(".so") || name_.contains(".so.") {
        name_.to_string()
    } else {
        format!("lib{}.so", name_)
    }
}

pub fn load_library(name: &str, symbols: &HashMap<String, *mut std::ffi::c_void>) -> Handle {
    load_library_internal(name, symbols, false)
}

/// Register a stub library (never loads a real ELF), matching what the C++
/// `linker_load_library_rust` twin / `rust_load_stub` used to do. Replacement for
/// the `capi.cpp` bridge's stub registrations.
pub fn register_stub(name: &str, symbols: &HashMap<String, *mut std::ffi::c_void>) -> Handle {
    load_library_internal(name, symbols, true)
}

/// Look up a previously loaded/stubbed library handle by name.
pub fn find_library(name: &str) -> Option<Handle> {
    let state = STATE.read().unwrap();
    state.libraries_by_name.get(name).copied()
}

/// Add a directory to the library search path (Rust twin of
/// `linker_rust_add_search_path`).
pub fn add_search_path(path: &str) {
    log::info!("linker: adding search path: '{}'", path);
    let mut state = STATE.write().unwrap();
    if !state.search_paths.contains(&path.to_string()) {
        state.search_paths.push(path.to_string());
        log::info!("linker: search paths now: {:?}", state.search_paths);
    }
}

fn load_library_internal(
    name_: &str,
    external_symbols: &HashMap<String, *mut std::ffi::c_void>,
    is_stub: bool,
) -> Handle {
    let name = normalize_soname(name_);
    log::info!("linker: load_library_internal '{}' (is_stub={})", name, is_stub);
    let mut state = STATE.write().unwrap();

    if let Some(&handle) = state.libraries_by_name.get(name.as_str()) {
        if let Some(lib) = state.libraries_by_handle.get_mut(&handle) {
            lib.ref_count += 1;
            return handle;
        }
    }

    let handle = state.next_handle;
    state.next_handle += 1;

    for (k, v) in external_symbols {
        state.global_symbols.insert(k.clone(), *v as usize);
    }

    // For stub libraries, just register them
    if is_stub || name.starts_with("libdl") || name.starts_with("libstdc++") || name.starts_with("libOpenSLES") {
        let syms: HashMap<String, usize> = external_symbols
            .iter()
            .map(|(k, v)| (k.clone(), *v as usize))
            .collect();
        let soinfo = SoInfo {
            name: name.to_string(),
            soname: name.to_string(),
            is_stub: true,
            base: 0,
            size: 0,
            external_symbols: syms,
            ..Default::default()
        };
        let lib = LoadedLibrary {
            soinfo,
            ref_count: 1,
            is_stub: true,
            is_linked: true,
        };
        state.libraries_by_handle.insert(handle, lib);
        state.libraries_by_name.insert(name.to_string(), handle);
        return handle;
    }

    // Build search paths: registered paths first (treat as directories), then defaults
    //
    // Host system libraries are never ELF-loaded by us — our loader cannot
    // relocate glibc/ld-linux properly and mods must bind them via the host
    // dlsym fallback in resolve_symbol() instead.
    const HOST_SYSTEM_LIBS: &[&str] = &[
        "libc.so.6", "libm.so.6", "libdl.so.2", "libpthread.so.0", "librt.so.1",
        "libresolv.so.2", "ld-linux-x86-64.so.2", "ld-linux-aarch64.so.1",
        "libc.musl-x86_64.so.1",
    ];
    if HOST_SYSTEM_LIBS.contains(&name.as_str()) {
        log::info!(
            "linker: '{}' is a host system library — binding via host dlsym, not loading",
            name
        );
        let syms: HashMap<String, usize> = external_symbols
            .iter()
            .map(|(k, v)| (k.clone(), *v as usize))
            .collect();
        let soinfo = SoInfo {
            name: name.to_string(),
            soname: name.to_string(),
            is_stub: true,
            base: 0,
            size: 0,
            external_symbols: syms,
            ..Default::default()
        };
        let lib = LoadedLibrary {
            soinfo,
            ref_count: 1,
            is_stub: true,
            is_linked: true,
        };
        state.libraries_by_handle.insert(handle, lib);
        state.libraries_by_name.insert(name.to_string(), handle);
        return handle;
    }
    let mut search_paths: Vec<String> = Vec::new();
    // Absolute path passed directly — e.g. ModLoader loads mods by full path.
    if name.starts_with('/') {
        search_paths.push(name.to_string());
        if let Some((_, base)) = name.rsplit_once('/') {
            for dir in state.search_paths.iter() {
                let sep = if dir.ends_with('/') { "" } else { "/" };
                search_paths.push(format!("{}{}{}", dir, sep, base));
            }
        }
    }
    {
        let mut p: Vec<String> = state
            .search_paths
            .iter()
            .map(|dir| {
                let sep = if dir.ends_with('/') { "" } else { "/" };
                format!("{}{}{}", dir, sep, name)
            })
            .collect();
        p.push(format!("./{}", name));
        p.push(format!("./lib{}", name));
        p.push(format!("/usr/lib/{}", name));
        p.push(format!("/usr/lib/x86_64-linux-gnu/{}", name));
        p.push(format!("/lib/x86_64-linux-gnu/{}", name));
        p.push(format!("/usr/lib/lib{}", name));
        p.push(format!("/lib/lib{}", name));
        search_paths.extend(p);
    }

    for path in &search_paths {
        log::debug!("linker: trying path: '{}'", path);
        // Large-file fast path: whole-file mmap for parsing + demand-paged segment mmap via fd (avoids 371 MB Vec + copy).
        // Small files (<=1 MB) use std::fs::read + anonymous mapping (keeps host-lib path simple).
        let file_opt = std::fs::File::open(path).ok();
        let (data_owned, mmap_ptr, mmap_len, file_keep): (Vec<u8>, *mut libc::c_void, usize, Option<std::fs::File>) =
            if let Some(f) = file_opt {
                if let Ok(meta) = f.metadata() {
                    if meta.len() > 1024 * 1024 && meta.len() <= isize::MAX as u64 && meta.len() > 0 {
                        let len = meta.len() as usize;
                        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, f.as_raw_fd(), 0) };
                        if ptr != libc::MAP_FAILED {
                            // Whole-file slice for Elf::parse; segments are demand-paged from fd.
                            (Vec::new(), ptr, len, Some(f))
                        } else {
                            // mmap failed — fallback to read
                            match std::fs::read(path) {
                                Ok(d) => (d, std::ptr::null_mut(), 0, None),
                                Err(_) => continue,
                            }
                        }
                    } else {
                        match std::fs::read(path) {
                            Ok(d) => (d, std::ptr::null_mut(), 0, None),
                            Err(_) => continue,
                        }
                    }
                } else {
                    match std::fs::read(path) {
                        Ok(d) => (d, std::ptr::null_mut(), 0, None),
                        Err(_) => continue,
                    }
                }
            } else {
                continue;
            };
        // Build a temporary slice for the loader: either the mmap or the owned Vec.
        let data_slice: &[u8] = if !mmap_ptr.is_null() {
            unsafe { std::slice::from_raw_parts(mmap_ptr as *const u8, mmap_len) }
        } else {
            &data_owned
        };
        let fd_opt = file_keep.as_ref().map(|f| f.as_raw_fd());
        let load_result = if let Some(fd) = fd_opt {
            loader::load_elf_with_fd(fd, data_slice, &name)
        } else {
            loader::load_elf(data_slice, &name)
        };
        match load_result {
                Ok(mut loaded) => {
                    // Unmap file after segments are mapped; keep File open for demand paging (MAP_PRIVATE survives close).
                    if !mmap_ptr.is_null() {
                        unsafe { libc::munmap(mmap_ptr, mmap_len); }
                    }
                    log::info!("linker: found ELF at '{}'", path);
                    // Add external symbols
                    for (k, v) in external_symbols {
                        loaded
                            .soinfo
                            .external_symbols
                            .insert(k.clone(), *v as usize);
                    }

                    // Drop lock before loading deps (load_library_internal needs it)
                    drop(state);

                    // Recursively load DT_NEEDED dependencies
                    load_dependencies(&mut loaded.soinfo, data_slice, &name, external_symbols);

                    // Re-acquire lock for remainder
                    let mut state = STATE.write().unwrap();

                    // Apply relocations.
                    // mcpelauncher hooks (external_symbols) must beat self-exports so
                    // JUMP_SLOTs for defined symbols like SwappyGL_* bind to stubs —
                    // matching C++ bionic's si_->symbols override. reloc::resolve_sym
                    // also checks external first; keep get_symbol consistent.
                    let resolve = |sym_name: &str| -> Option<usize> {
                        if let Some(&addr) = loaded.soinfo.external_symbols.get(sym_name) {
                            return Some(addr);
                        }
                        if let Some((addr, _)) = symbol::find_symbol(&loaded.soinfo, sym_name) {
                            if addr != 0 {
                                return Some(addr);
                            }
                        }
                        if let Some(&addr) = state.global_symbols.get(sym_name) {
                            return Some(addr);
                        }
                        // Fallback scan over other libs: global_symbols should already
                        // contain all exports, but some libs (e.g. libmaesdk) publish
                        // symbols that are not yet in global_symbols due to timing or
                        // duplicate handling, so keep the linear scan as a slow-path.
                        for (_, lib) in &state.libraries_by_handle {
                            if let Some((addr, _)) = symbol::find_symbol(&lib.soinfo, sym_name) {
                                if addr != 0 {
                                    return Some(addr);
                                }
                            }
                            if let Some(&addr) = lib.soinfo.external_symbols.get(sym_name) {
                                return Some(addr);
                            }
                        }
                        // Host fallback with memoization (mods import plain glibc symbols).
                        // Skip C++ mangled / Java symbols — host has only plain C.
                        if sym_name.starts_with("_Z") || sym_name.starts_with("Java_") || sym_name.contains("::") {
                            return None;
                        }
                        {
                            let mut cache = HOST_DLSYM_CACHE.lock().unwrap();
                            if let Some(cached) = cache.get(sym_name) {
                                return *cached;
                            }
                            let resolved = match std::ffi::CString::new(sym_name) {
                                Ok(cname) => {
                                    let addr = unsafe { libc::dlsym(libc::RTLD_DEFAULT, cname.as_ptr()) };
                                    if addr.is_null() { None } else { Some(addr as usize) }
                                }
                                Err(_) => None,
                            };
                            cache.insert(sym_name.to_string(), resolved);
                            return resolved;
                        }
                    };

                    LAST_LOAD_RELOC_ERRORS.store(false, std::sync::atomic::Ordering::SeqCst);
                    #[cfg(feature = "perf")]
                    let t_reloc = std::time::Instant::now();
                    let has_reloc_errs = if let Err(errs) = reloc::apply_relocations(&loaded.soinfo, &resolve) {
                        #[cfg(feature = "perf")]
                        {
                            let dt = t_reloc.elapsed();
                            if dt.as_millis() > 10 || name.contains("minecraftpe") {
                                eprintln!("[PERF] span label=reloc:{} ms={} us={}", name, dt.as_millis(), dt.as_micros());
                            }
                        }
                        LAST_LOAD_RELOC_ERRORS.store(true, std::sync::atomic::Ordering::SeqCst);
                        let sym_count = errs.iter().filter(|e| matches!(e, reloc::RelocError::SymbolNotFound(_))).count();
                        let other_count = errs.len() - sym_count;
                        if sym_count > 0 {
                            log::warn!("linker: {} unresolved symbols in {} ({} other errors)", sym_count, name, other_count);
                            if sym_count <= 200 {
                                for e in &errs {
                                    if let reloc::RelocError::SymbolNotFound(sym) = e {
                                        log::warn!("linker: unresolved symbol in {}: {}", name, sym);
                                    }
                                }
                            }
                        }
                        if other_count > 0 {
                            for e in &errs {
                                if !matches!(e, reloc::RelocError::SymbolNotFound(_)) {
                                    log::warn!("linker: relocation error for {}: {:?}", name, e);
                                }
                            }
                        }
                        !errs.is_empty()
                    } else {
                        #[cfg(feature = "perf")]
                        {
                            let dt = t_reloc.elapsed();
                            if dt.as_millis() > 10 || name.contains("minecraftpe") {
                                eprintln!("[PERF] span label=reloc:{} ms={} us={}", name, dt.as_millis(), dt.as_micros());
                            }
                        }
                        false
                    };

                    // Restore segment protections per original LOAD flags.
                    // Use host-page-aligned addresses/sizes to match kernel mprotect
                    // requirements (16 KiB pages on Apple silicon).
                    let page_mask = host_page_size() - 1;
                    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                    for &(seg_addr, seg_size, seg_prot) in &loaded.soinfo.load_segments {
                        let aligned_start = seg_addr & !page_mask;
                        let end = seg_addr + seg_size;
                        let aligned_end = (end + page_mask) & !page_mask;
                        let aligned_len = aligned_end - aligned_start;
                        unsafe {
                            libc::mprotect(
                                aligned_start as *mut libc::c_void,
                                aligned_len,
                                seg_prot,
                            );
                        }
                    }
                    // Apple silicon: segment host-page ranges can overlap after
                    // the 4 KiB load-bias shift (e.g. an R-only LOAD whose
                    // shifted 16 KiB page also holds tail of a preceding RW
                    // LOAD). Re-applying per-segment protections would make
                    // live RW data read-only (SIGBUS on first write). Writable
                    // segments are already separate RW anonymous mappings from
                    // the loader; exec/read-only segments stay in the MAP_JIT
                    // region, so leave protections as mapped.
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    let _ = page_mask;

                    // Save RELRO range -- applied AFTER constructors run (below)
                    let relro = loaded.soinfo.pt_gnu_relro;

                    // Register TLS module if present
                    if let Some(ref tls_seg) = loaded.soinfo.tls_segment {
                        let tls_id = tls::register_tls_module(loaded.soinfo.base, tls_seg);
                        loaded.soinfo.tls_module_id = tls_id;
                        log::debug!(
                            "linker: registered TLS module id={} size={} align={} for '{}'",
                            tls_id,
                            tls_seg.size,
                            tls_seg.alignment,
                            name,
                        );
                    }

                    // Add defined exports only (never SHN_UNDEF — see register_global_exports).
                    register_global_exports(&mut state, &loaded.soinfo);

                    loaded.soinfo.is_stub = false;

                    log::info!(
                        "linker: loaded ELF '{}' at {:x} size {}",
                        loaded.soinfo.soname,
                        loaded.soinfo.base,
                        loaded.soinfo.size,
                    );

                    // Call init functions only if no unresolved symbols
                    if !has_reloc_errs {
                        unsafe {
                            call_init_array(&loaded.soinfo);
                            call_init(&loaded.soinfo);
                        }
                    } else {
                        log::warn!("linker: skipping init for {} due to unresolved symbols", name);
                    }

                    // Apply RELRO after constructors have finished (they may write GOT entries).
                    // Apple silicon uses 16 KiB host pages + a 4 KiB load-bias shift, so
                    // RELRO's last host page can also contain the next writable LOAD
                    // segment (e.g. libmaesdk's g_logLevel). Making that page read-only
                    // causes SIGSEGV on first write; keep RELRO writable on macOS arm64.
                    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
                    if let Some((relro_addr, relro_size)) = relro {
                        let aligned_start = relro_addr & !page_mask;
                        let end = relro_addr + relro_size;
                        let aligned_end = (end + page_mask) & !page_mask;
                        let aligned_len = aligned_end - aligned_start;
                        unsafe {
                            libc::mprotect(
                                aligned_start as *mut libc::c_void,
                                aligned_len,
                                libc::PROT_READ,
                            );
                        }
                    }
                    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
                    let _ = relro;

                    let soname = loaded.soinfo.soname.clone();
                    let lib_base = loaded.soinfo.base;
                    let lib_soname = loaded.soinfo.soname.clone();
                    let lib_dynamic = loaded.soinfo.dynamic;
                    let lib = LoadedLibrary {
                        soinfo: loaded.soinfo,
                        ref_count: 1,
                        is_stub: false,
                        is_linked: true,
                    };

                    state.libraries_by_handle.insert(handle, lib);
                    state.libraries_by_name.insert(soname.clone(), handle);
                    if soname != name {
                        state.libraries_by_name.insert(name.to_string(), handle);
                    }
                    gdb_support::notify_gdb_of_soinfo_load(lib_base, &lib_soname, lib_dynamic);
                    return handle;
                }
                Err(e) => {
                    if !mmap_ptr.is_null() {
                        unsafe { libc::munmap(mmap_ptr, mmap_len); }
                    }
                    log::debug!("linker: failed to load {} from {}: {:?}", name, path, e);
                }
            }
            // file_keep (and mapping) dropped here; MAP_PRIVATE mappings survive close.
    }

    // Not found — register as stub
    log::warn!("linker: library '{}' not found on disk, registering as stub", name);
    let syms: HashMap<String, usize> = external_symbols
        .iter()
        .map(|(k, v)| (k.clone(), *v as usize))
        .collect();
    let soinfo = SoInfo {
        name: name.to_string(),
        soname: name.to_string(),
        is_stub: true,
        external_symbols: syms,
        ..Default::default()
    };
    let lib = LoadedLibrary {
        soinfo,
        ref_count: 1,
        is_stub: true,
        is_linked: true,
    };
    state.libraries_by_handle.insert(handle, lib);
    state.libraries_by_name.insert(name.to_string(), handle);
    log::debug!("linker: registered stub library '{}'", name);
    handle
}

unsafe fn call_init_array(soinfo: &SoInfo) {
    if let Some((addr, count)) = soinfo.init_array {
        let n = count / std::mem::size_of::<usize>();
        if n == 0 {
            return;
        }
        let arr = std::slice::from_raw_parts(addr as *const usize, n);
        for &f_addr in arr {
            if f_addr != 0 {
                let f: unsafe extern "C" fn() = std::mem::transmute(f_addr);
                f();
            }
        }
    }
}

unsafe fn call_init(soinfo: &SoInfo) {
    if let Some(addr) = soinfo.init {
        let f: unsafe extern "C" fn() = std::mem::transmute(addr);
        f();
    }
}

pub fn unload_library(handle: Handle) -> i32 {
    let mut state = STATE.write().unwrap();
    if let Some(lib) = state.libraries_by_handle.get_mut(&handle) {
        if lib.ref_count > 1 {
            lib.ref_count -= 1;
            return 0;
        }
        state.libraries_by_handle.remove(&handle);
        state.libraries_by_name.retain(|_, v| *v != handle);
        0
    } else {
        -1
    }
}

pub fn dlopen(path: &str, _flags: i32) -> Option<Handle> {
    let symbols = HashMap::new();
    Some(load_library_internal(path, &symbols, false))
}

/// Hook entry for dlopen_ext
#[repr(C)]
pub struct McpelauncherHook {
    pub name: *const std::ffi::c_char,
    pub value: *mut std::ffi::c_void,
}

pub fn dlopen_ext(
    path: &str,
    _flags: i32,
    hooks: &[McpelauncherHook],
) -> Option<Handle> {
    let mut symbols: HashMap<String, *mut std::ffi::c_void> = HashMap::new();
    for hook in hooks {
        if !hook.name.is_null() {
            let name = unsafe { std::ffi::CStr::from_ptr(hook.name).to_str().unwrap_or("") };
            symbols.insert(name.to_string(), hook.value);
        }
    }
    Some(load_library_internal(path, &symbols, false))
}

pub fn dlsym(handle: Handle, symbol: &str) -> Option<*mut std::ffi::c_void> {
    let state = STATE.read().unwrap();
    let lib = state.libraries_by_handle.get(&handle)?;

    if let Some(&addr) = lib.soinfo.external_symbols.get(symbol) {
        return Some(addr as *mut std::ffi::c_void);
    }
    if !lib.is_stub {
        if let Some((addr, _)) = symbol::find_symbol(&lib.soinfo, symbol) {
            if addr != 0 {
                return Some(addr as *mut std::ffi::c_void);
            }
        }
    }
    // Fall back to the global scope (all loaded libraries, e.g. the JNI
    // callback natives Java_com_xbox_httpclient_* exported by
    // libHttpClient.Android.so but requested through libminecraftpe.so's
    // handle). Matches real dlsym dependency-chain behavior.
    dlsym_global(symbol)
}

pub fn dlsym_global(symbol: &str) -> Option<*mut std::ffi::c_void> {
    let state = STATE.read().unwrap();
    if let Some(&addr) = state.global_symbols.get(symbol) {
        return Some(addr as *mut std::ffi::c_void);
    }
    for (_, lib) in &state.libraries_by_handle {
        if lib.is_stub {
            continue;
        }
        if let Some((addr, _)) = symbol::find_symbol(&lib.soinfo, symbol) {
            if addr != 0 {
                return Some(addr as *mut std::ffi::c_void);
            }
        }
        if let Some(&addr) = lib.soinfo.external_symbols.get(symbol) {
            return Some(addr as *mut std::ffi::c_void);
        }
    }
    None
}

pub fn dlclose(handle: Handle) -> i32 {
    unload_library(handle)
}

pub fn dlerror() -> String {
    String::new()
}

pub fn get_library_base(handle: Handle) -> usize {
    let state = STATE.read().unwrap();
    state
        .libraries_by_handle
        .get(&handle)
        .map(|l| l.soinfo.base)
        .unwrap_or(0)
}

pub fn get_library_code_region(handle: Handle) -> (usize, usize) {
    let state = STATE.read().unwrap();
    if let Some(lib) = state.libraries_by_handle.get(&handle) {
        (lib.soinfo.base, lib.soinfo.size)
    } else {
        (0, 0)
    }
}

#[no_mangle]
pub unsafe extern "C" fn linker_rust_get_library_code_region(
    handle: usize,
    base: *mut usize,
    size: *mut usize,
) {
    let (b, s) = get_library_code_region(handle);
    unsafe {
        if !base.is_null() { *base = b; }
        if !size.is_null() { *size = s; }
    }
}

pub fn add_symbols(handle: Handle, symbols: &HashMap<String, *mut std::ffi::c_void>) {
    let mut state = STATE.write().unwrap();
    if let Some(lib) = state.libraries_by_handle.get_mut(&handle) {
        for (k, v) in symbols {
            lib.soinfo
                .external_symbols
                .insert(k.clone(), *v as usize);
        }
    }
    for (k, v) in symbols {
        state.global_symbols.insert(k.clone(), *v as usize);
    }
}

/// Overwrite matching `global_symbols` entries with this real library's
/// exported definitions. Used on Apple silicon after loading the Android-ABI
/// variadic compat libc.so/liblog.so so the game binds printf/open/... to the
/// Android-callable variants instead of the Apple-ABI Rust libc-shim entries.
pub fn prefer_library_exports(handle: Handle, names: &[&str]) -> usize {
    let state = STATE.read().unwrap();
    let Some(lib) = state.libraries_by_handle.get(&handle) else {
        return 0;
    };
    if lib.is_stub {
        return 0;
    }
    let mut found: Vec<(String, usize)> = Vec::new();
    for &name in names {
        if let Some((addr, _)) = symbol::find_symbol(&lib.soinfo, name) {
            if addr != 0 {
                found.push((name.to_string(), addr));
            }
        }
    }
    drop(state);
    let mut state = STATE.write().unwrap();
    for (name, addr) in &found {
        state.global_symbols.insert(name.clone(), *addr);
    }
    found.len()
}

pub fn dladdr(addr: *const std::ffi::c_void) -> Option<(Handle, String)> {
    let state = STATE.read().unwrap();
    let addr_val = addr as usize;
    for (&handle, lib) in &state.libraries_by_handle {
        let base = lib.soinfo.base;
        let size = lib.soinfo.size;
        if size > 0 && addr_val >= base && addr_val < base + size {
            return Some((handle, lib.soinfo.soname.clone()));
        }
    }
    None
}

pub fn show_state() {
    let state = STATE.read().unwrap();
    log::info!("linker: {} libraries loaded:", state.libraries_by_handle.len());
    for (handle, lib) in &state.libraries_by_handle {
        log::info!(
            "  handle={} name={} base=0x{:x} stub={} linked={} ref={}",
            handle, lib.soinfo.name, lib.soinfo.base, lib.is_stub, lib.is_linked, lib.ref_count
        );
    }
    log::info!("linker: {} global symbols", state.global_symbols.len());
}

// --- extern "C" exports for C-ABI compatibility ---
// Called from the client crate's dispatch shims (was capi.cpp).

/// Helper to convert parallel C arrays (keys, vals of length len) into a HashMap
unsafe fn c_arrays_to_hashmap(
    keys: *const *const libc::c_char,
    vals: *const *mut libc::c_void,
    len: usize,
) -> HashMap<String, *mut std::ffi::c_void> {
    let mut map = HashMap::new();
    if keys.is_null() || vals.is_null() {
        return map;
    }
    for i in 0..len {
        let k = unsafe { *keys.add(i) };
        let v = unsafe { *vals.add(i) };
        if !k.is_null() {
            if let Ok(s) = unsafe { std::ffi::CStr::from_ptr(k) }.to_str() {
                map.insert(s.to_string(), v as *mut std::ffi::c_void);
            }
        }
    }
    map
}

#[no_mangle]
pub unsafe extern "C" fn linker_init_rust() {
    // Initialize Rust linker state only
    init();
}

#[no_mangle]
pub unsafe extern "C" fn linker_load_library_rust(
    name: *const libc::c_char,
    keys: *const *const libc::c_char,
    vals: *const *mut libc::c_void,
    len: usize,
) -> usize {
    let name_str = unsafe { std::ffi::CStr::from_ptr(name) }.to_str().unwrap_or("");
    let map = unsafe { c_arrays_to_hashmap(keys, vals, len) };
    // Always register as stub — C++ linker::load_library() only creates stub
    // libraries, never real ELF loads (those go through linker::dlopen()).
    load_library_internal(name_str, &map, true)
}

#[no_mangle]
pub unsafe extern "C" fn linker_add_symbols_to_library_rust(
    name: *const libc::c_char,
    keys: *const *const libc::c_char,
    vals: *const *mut libc::c_void,
    len: usize,
) {
    let name_str = unsafe { std::ffi::CStr::from_ptr(name) }
        .to_str()
        .unwrap_or("");
    let map = unsafe { c_arrays_to_hashmap(keys, vals, len) };
    let handle = {
        let state = STATE.read().unwrap();
        state.libraries_by_name.get(name_str).copied()
    };
    if let Some(h) = handle {
        add_symbols(h, &map);
    }
}

#[no_mangle]
pub unsafe extern "C" fn linker_show_state_rust() {
    show_state();
}

#[no_mangle]
pub unsafe extern "C" fn linker_rust_add_search_path(path: *const libc::c_char) {
    let s = unsafe { std::ffi::CStr::from_ptr(path) }
        .to_str()
        .unwrap_or("")
        .to_string();
    log::info!("linker: adding search path: '{}'", s);
    let mut state = STATE.write().unwrap();
    if !state.search_paths.contains(&s) {
        state.search_paths.push(s);
        log::info!("linker: search paths now: {:?}", state.search_paths);
    }
}

/// Try to load a library via the Rust linker (real ELF loading, not stub).
/// Returns a non-zero handle on success, 0 on failure (caller falls back to C++).
/// Hook names/vals are C arrays terminated by a null name entry.
#[no_mangle]
pub unsafe extern "C" fn linker_rust_dlopen_ext(
    filename: *const libc::c_char,
    _flags: i32,
    hook_names: *const *const libc::c_char,
    hook_vals: *const *mut libc::c_void,
    hook_count: usize,
) -> usize {
    let path = unsafe { std::ffi::CStr::from_ptr(filename) }
        .to_str()
        .unwrap_or("");
    if path.is_empty() {
        return 0;
    }

    let mut symbols: HashMap<String, *mut std::ffi::c_void> = HashMap::new();
    for i in 0..hook_count {
        if hook_names.is_null() || hook_vals.is_null() {
            break;
        }
        let name_ptr = unsafe { *hook_names.add(i) };
        let val_ptr = unsafe { *hook_vals.add(i) };
        if name_ptr.is_null() {
            break; // null name terminates
        }
        if let Ok(s) = unsafe { std::ffi::CStr::from_ptr(name_ptr) }.to_str() {
            symbols.insert(s.to_string(), val_ptr);
        }
    }

    log::info!("linker: Rust dlopen_ext attempting '{}' with {} hooks", path, symbols.len());

    // Load the library (no constructors run yet)
    let rust_handle = load_library_internal_no_ctors(path, &symbols, false);
    if rust_handle == 0 {
        log::warn!("linker: Rust load_library_internal_no_ctors failed for '{}'", path);
        return 0;
    }
    log::info!("linker: Rust load_library_internal_no_ctors succeeded for '{}' (handle={})", path, rust_handle);

    // NOTE: We skip calling init functions (DT_INIT and DT_INIT_ARRAY) for
    // libminecraftpe.so because its constructors require a JNI environment
    // that isn't available at this point in the startup sequence. The game
    // will lazily initialize its global state when needed.

    log::info!("linker: Rust dlopen_ext succeeded for '{}' (handle={})", path, rust_handle);
    rust_handle
}

/// Load libsqliteX.so via Rust linker but only register sqlite3_* symbols
/// into global_symbols (avoids polluting with C++ ABI symbols).
#[no_mangle]
pub unsafe extern "C" fn linker_rust_dlopen_sqlite(
    filename: *const libc::c_char,
) -> usize {
    let path = unsafe { std::ffi::CStr::from_ptr(filename) }
        .to_str()
        .unwrap_or("");
    if path.is_empty() {
        return 0;
    }

    log::info!("linker: Rust dlopen_sqlite attempting '{}'", path);

    // Snapshot pre-existing global_symbols keys so we can detect newly-added ones
    let existing: HashSet<String> = {
        let state = STATE.read().unwrap();
        state.global_symbols.keys().cloned().collect()
    };

    let empty_map = HashMap::new();
    let handle = load_library_internal_no_ctors(path, &empty_map, false);
    if handle == 0 {
        log::warn!("linker: Rust load_library_internal_no_ctors failed for '{}'", path);
        return 0;
    }

    // Remove non-sqlite3 symbols that were added by this load
    {
        let mut state = STATE.write().unwrap();
        state.global_symbols.retain(|name, _| {
            if existing.contains(name) {
                return true;
            }
            name.starts_with("sqlite3") || name.starts_with("sqlite_")
        });
    }

    log::info!("linker: Rust dlopen_sqlite succeeded for '{}' (handle={})", path, handle);
    handle
}

/// Load libpairipcore.so via Rust linker.
/// Publishes all 3 clean C exports (ExecuteProgram, JNI_OnLoad, JNI_OnUnload) —
/// no C++ ABI symbols to filter.
#[no_mangle]
pub unsafe extern "C" fn linker_rust_dlopen_pairipcore(
    filename: *const libc::c_char,
) -> usize {
    let path = unsafe { std::ffi::CStr::from_ptr(filename) }
        .to_str()
        .unwrap_or("");
    if path.is_empty() {
        return 0;
    }

    log::info!("linker: Rust dlopen_pairipcore attempting '{}'", path);

    let empty_map = HashMap::new();
    let handle = load_library_internal_no_ctors(path, &empty_map, false);
    if handle == 0 {
        log::warn!("linker: Rust load_library_internal_no_ctors failed for '{}'", path);
        return 0;
    }

    log::info!("linker: Rust dlopen_pairipcore succeeded for '{}' (handle={})", path, handle);
    handle
}

/// Load libc++_shared.so via Rust linker.
/// Has INIT_ARRAY (1 entry, no IFUNC, no TLS) — uses load_library_internal
/// to run constructors, matching C++ linker::dlopen behavior.
#[no_mangle]
pub unsafe extern "C" fn linker_rust_dlopen_libcxx(
    filename: *const libc::c_char,
) -> usize {
    let path = unsafe { std::ffi::CStr::from_ptr(filename) }
        .to_str()
        .unwrap_or("");
    if path.is_empty() {
        return 0;
    }

    log::info!("linker: Rust dlopen_libcxx attempting '{}'", path);

    let empty_map = HashMap::new();
    let handle = load_library_internal(path, &empty_map, false);
    if handle == 0 {
        log::warn!("linker: Rust load_library_internal failed for '{}'", path);
        return 0;
    }

    log::info!("linker: Rust dlopen_libcxx succeeded for '{}' (handle={})", path, handle);
    handle
}

/// Load libfmod.so via Rust linker — single owner, NO C++ soinfo mirror.
///
/// fmod has 12 INIT_ARRAY ctors, BIND_NOW, and only the 4 basic reloc types
/// (RELATIVE / GLOB_DAT / R_X86_64_64 / JUMP_SLOT) that reloc.rs handles — no
/// IFUNC, no TLS relocs. `load_library_internal` runs its ctors at load time,
/// matching C++ `linker::dlopen` behavior.
///
/// Per the fmod procedure:
/// - single owner (Rust) — do NOT call mcpelauncher_linker_register_loaded_library;
///   a C++ soinfo mirror + C++ load caused a double-owner crash.
/// - keep libfmod.so in the C++ dlsym fallback cache so libm + __cxa_* imports
///   (not present in Rust global_symbols) still resolve via C++.
#[no_mangle]
pub unsafe extern "C" fn linker_rust_dlopen_fmod(
    filename: *const libc::c_char,
) -> usize {
    let path = unsafe { std::ffi::CStr::from_ptr(filename) }
        .to_str()
        .unwrap_or("");
    if path.is_empty() {
        return 0;
    }

    log::info!("linker: Rust dlopen_fmod attempting '{}'", path);

    // fmod's internal dlopen/dlsym/dlclose must bind to the C++ dispatch
    // functions, NOT the real-glibc libc-shim entries in global_symbols.
    // fmod calls dlopen("libaaudio.so") + dlsym to populate its AAudio bridge
    // slots. With real glibc dlopen, libaaudio.so is only a launcher stub
    // (not on the host system path) so dlopen returns NULL, dlsym returns
    // NULL, and the AAudio slots stay 0x0 -> SIGSEGV on the first AAudio call.
    // The dispatch functions check the Rust linker first (finding the stub
    // registered by rust_load_stub("libaaudio.so")), then fall back to C++.
    extern "C" {
        fn mcpelauncher_dispatch_dlopen(
            name: *const libc::c_char,
            flags: libc::c_int,
        ) -> *mut libc::c_void;
        fn mcpelauncher_dispatch_dlsym(
            handle: *mut libc::c_void,
            name: *const libc::c_char,
        ) -> *mut libc::c_void;
        fn mcpelauncher_dispatch_dlclose(handle: *mut libc::c_void) -> libc::c_int;
    }

    let mut dl_symbols: HashMap<String, *mut std::ffi::c_void> = HashMap::new();
    dl_symbols.insert("dlopen".to_string(), mcpelauncher_dispatch_dlopen as *mut std::ffi::c_void);
    dl_symbols.insert("dlsym".to_string(), mcpelauncher_dispatch_dlsym as *mut std::ffi::c_void);
    dl_symbols.insert("dlclose".to_string(), mcpelauncher_dispatch_dlclose as *mut std::ffi::c_void);

    // Snapshot dl* entries so load_library_internal's global_symbols
    // registration doesn't permanently repoint them (keeps the override
    // scoped to fmod's own relocations).
    let prev_dl: HashMap<String, usize> = {
        let state = STATE.read().unwrap();
        ["dlopen", "dlsym", "dlclose"]
            .iter()
            .filter_map(|k| state.global_symbols.get(*k).map(|v| (k.to_string(), *v)))
            .collect()
    };

    let handle = load_library_internal(path, &dl_symbols, false);
    if handle == 0 {
        log::warn!("linker: Rust load_library_internal failed for '{}'", path);
        return 0;
    }

    // Restore global dl* symbols so subsequent Rust loads still resolve to
    // the real-glibc entries (only fmod's already-bound JUMP_SLOTs are patched
    // in-memory by the relocations; they are unaffected by this restore).
    {
        let mut state = STATE.write().unwrap();
        for (k, v) in prev_dl {
            state.global_symbols.insert(k, v);
        }
    }

    // NOTE: intentionally NO mcpelauncher_linker_register_loaded_library here.
    // Single owner rule: Rust owns fmod's image and symbols; C++ bionic must
    // not create a second soinfo over the same base.

    log::info!("linker: Rust dlopen_fmod succeeded for '{}' (handle={})", path, handle);
    handle
}

/// Symbol-lookup data exported from Rust SoInfo to C++ for direct soinfo
/// field population (bypasses prelink_image for Rust-loaded ELFs).
#[repr(C)]
pub struct SoInfoSymbolData {
    strtab: *const u8,
    strtab_size: usize,
    symtab: *const u8,
    // GNU hash fields
    gnu_nbucket: usize,
    gnu_bucket: *const u32,
    gnu_chain: *const u32,
    gnu_maskwords: u32,
    gnu_shift2: u32,
    gnu_bloom_filter: *const usize,
    // SysV hash fields
    nbucket: usize,
    nchain: usize,
    bucket: *const u32,
    chain: *const u32,
    has_gnu_hash: bool,
}

/// Populates a C struct with symbol-lookup data from the Rust SoInfo for
/// the library identified by `handle`. Returns false if handle is invalid.
#[no_mangle]
pub unsafe extern "C" fn linker_rust_get_soinfo_symbol_data(
    handle: usize,
    data: *mut SoInfoSymbolData,
) -> bool {
    if data.is_null() {
        return false;
    }
    let state = match STATE.read() {
        Ok(s) => s,
        Err(_) => return false,
    };
    let si = match state.libraries_by_handle.get(&handle) {
        Some(l) => &l.soinfo,
        None => return false,
    };
    let symdata = SoInfoSymbolData {
        strtab: si.strtab.map_or(std::ptr::null(), |a| a as *const u8),
        strtab_size: si.strtab_size,
        symtab: si.symtab.map_or(std::ptr::null(), |a| a as *const u8),
        has_gnu_hash: si.gnu_hash.is_some(),
        gnu_nbucket: si.gnu_bucket.len(),
        gnu_bucket: si.gnu_bucket.as_ptr(),
        gnu_chain: si.gnu_chain.as_ptr(),
        gnu_maskwords: si.gnu_bloom_n as u32,
        gnu_shift2: si.gnu_bloom_shift as u32,
        gnu_bloom_filter: si.gnu_bloom_filter.as_ptr(),
        nbucket: si.bucket.len(),
        nchain: si.chain.len(),
        bucket: si.bucket.as_ptr(),
        chain: si.chain.as_ptr(),
    };
    *data = symdata;
    true
}

/// Find a Rust-loaded library by exact soname.
/// Returns the handle, or 0 if not found.
#[no_mangle]
pub unsafe extern "C" fn linker_rust_find_handle_by_name(name: *const libc::c_char) -> Handle {
    let Ok(name_str) = unsafe { std::ffi::CStr::from_ptr(name) }.to_str() else {
        return 0;
    };
    let state = match STATE.read() {
        Ok(s) => s,
        Err(_) => return 0,
    };
    state.libraries_by_name.get(name_str).copied().unwrap_or(0)
}

/// Find a Rust-loaded library by its base address (exact match).
/// Returns the handle, or 0 if not found.
#[no_mangle]
pub unsafe extern "C" fn linker_rust_find_handle_by_base(base: usize) -> Handle {
    let state = match STATE.read() {
        Ok(s) => s,
        Err(_) => return 0,
    };
    for (&handle, lib) in &state.libraries_by_handle {
        if lib.soinfo.base == base {
            return handle;
        }
    }
    0
}

/// Find the Rust-loaded library containing `addr`.
/// Returns the handle (nonzero), or 0 if no Rust library contains `addr`.
/// If found and `out_name` is non-null, the library's soname is copied into
/// `out_name` (up to `out_name_cap` bytes, NUL-terminated if it fits).
#[no_mangle]
pub unsafe extern "C" fn linker_rust_dladdr(
    addr: usize,
    out_name: *mut libc::c_char,
    out_name_cap: usize,
) -> Handle {
    let state = match STATE.read() {
        Ok(s) => s,
        Err(_) => return 0,
    };
    for (&handle, lib) in &state.libraries_by_handle {
        let base = lib.soinfo.base;
        let size = lib.soinfo.size;
        if base == 0 || size == 0 {
            continue;
        }
        if addr >= base && addr < base + size {
            if !out_name.is_null() && out_name_cap > 0 {
                let name = lib.soinfo.name.as_bytes();
                let n = name.len().min(out_name_cap - 1);
                std::ptr::copy_nonoverlapping(name.as_ptr(), out_name as *mut u8, n);
                *out_name.add(n) = 0;
            }
            return handle;
        }
    }
    0
}

/// Returns the dynamic section virtual address for a Rust-loaded library.
/// Returns 0 if the handle is invalid or no dynamic section.
#[no_mangle]
pub unsafe extern "C" fn linker_rust_get_library_dynamic(handle: Handle) -> usize {
    let state = match STATE.read() {
        Ok(s) => s,
        Err(_) => return 0,
    };
    state.libraries_by_handle.get(&handle)
        .and_then(|lib| lib.soinfo.dynamic)
        .unwrap_or(0)
}

/// Returns a pointer to a stable NUL-terminated soname string for a
/// Rust-loaded library (points into the linker's own storage). Returns null
/// if the handle is invalid. The pointer stays valid while the lib is loaded.
#[no_mangle]
pub unsafe extern "C" fn linker_rust_get_library_name(handle: Handle) -> *const libc::c_char {
    let name = {
        let state = match STATE.read() {
            Ok(s) => s,
            Err(_) => return std::ptr::null(),
        };
        match state.libraries_by_handle.get(&handle) {
            Some(lib) => lib.soinfo.name.clone(),
            None => return std::ptr::null(),
        }
    };
    let mut cache = match LIB_NAME_CSTR_CACHE.lock() {
        Ok(c) => c,
        Err(p) => p.into_inner(),
    };
    if !cache.contains_key(&name) {
        let c = std::ffi::CString::new(name.clone())
            .unwrap_or_else(|_| std::ffi::CString::new("").unwrap());
        cache.insert(name.clone(), c);
    }
    cache
        .get(&name)
        .map(|c| c.as_ptr() as *const libc::c_char)
        .unwrap_or(std::ptr::null())
}

/// Add (or overwrite) external symbols for a Rust-loaded library by handle,
/// mirroring C++ `linker::relocate`. Symbols are also inserted into
/// `global_symbols` so later relocations can resolve them.
#[no_mangle]
pub unsafe extern "C" fn linker_rust_add_symbols_handle(
    handle: Handle,
    keys: *const *const libc::c_char,
    vals: *const *mut libc::c_void,
    len: usize,
) {
    let map = unsafe { c_arrays_to_hashmap(keys, vals, len) };
    add_symbols(handle, &map);
}

/// Resolve a string from a Rust-loaded library's string table by offset.
/// Returns a pointer to the null-terminated string, or null if out of bounds.
#[no_mangle]
pub unsafe extern "C" fn linker_rust_get_string(
    handle: Handle,
    offset: u32,
) -> *const libc::c_char {
    let state = match STATE.read() {
        Ok(s) => s,
        Err(_) => return std::ptr::null(),
    };
    let Some(lib) = state.libraries_by_handle.get(&handle) else {
        return std::ptr::null();
    };
    let Some(strtab) = lib.soinfo.strtab else {
        return std::ptr::null();
    };
    if (offset as usize) >= lib.soinfo.strtab_size {
        return std::ptr::null();
    }
    (strtab + offset as usize) as *const libc::c_char
}

/// Find a symbol's index in a Rust-loaded library by name.
/// Returns the symbol table index, or u32::MAX (-1 cast to u32) if not found.
#[no_mangle]
pub unsafe extern "C" fn linker_rust_find_symbol_index_by_name(
    handle: Handle,
    name: *const libc::c_char,
) -> u32 {
    let Ok(name_str) = unsafe { std::ffi::CStr::from_ptr(name) }.to_str() else {
        return u32::MAX;
    };
    let state = match STATE.read() {
        Ok(s) => s,
        Err(_) => return u32::MAX,
    };
    let Some(lib) = state.libraries_by_handle.get(&handle) else {
        return u32::MAX;
    };
    match symbol::find_symbol_index(&lib.soinfo, name_str) {
        Some(idx) => idx,
        None => u32::MAX,
    }
}

/// Calls DT_INIT and DT_INIT_ARRAY constructors for a Rust-loaded library
/// identified by name. Temporarily makes RELRO writable so constructors
/// can update GOT entries, then re-applies RELRO read-only.
#[no_mangle]
pub unsafe extern "C" fn linker_rust_call_init_functions(name: *const libc::c_char) -> bool {
    let Ok(name_str) = unsafe { std::ffi::CStr::from_ptr(name) }.to_str() else {
        return false;
    };
    let name = normalize_soname(name_str);
    let (has_init, has_init_array, relro_info, lib_base) = {
        let state = match STATE.read() {
            Ok(s) => s,
            Err(_) => return false,
        };
        let Some(handle) = state.libraries_by_name.get(name.as_str()) else {
            log::warn!("linker: library '{}' not found for init functions", name);
            return false;
        };
        let Some(lib) = state.libraries_by_handle.get(handle) else {
            return false;
        };
        let has_init = lib.soinfo.init.is_some();
        let has_init_array = lib.soinfo.init_array.is_some();
        let relro_info = lib.soinfo.pt_gnu_relro;
        (has_init, has_init_array, relro_info, lib.soinfo.base)
    };
    if name.contains("minecraftpe") {
        let slot = unsafe { *((lib_base + 0x1407f588) as *const u64) };
        eprintln!("LINKDBG table before init: {:#x}", slot);
    }
    if !has_init && !has_init_array {
        log::info!("linker: no init functions for '{}'", name);
        return true;
    }
    // Temporarily make RELRO writable — the no-ctors loader applied RELRO
    // before constructors ran, but constructors may write GOT entries.
    if let Some((relro_addr, relro_size)) = relro_info {
        let page_size = host_page_size();
        let aligned_start = relro_addr & !(page_size - 1);
        let offset = relro_addr - aligned_start;
        let aligned_size = ((relro_size + offset + page_size - 1) & !(page_size - 1)).max(page_size);
        unsafe {
            libc::mprotect(aligned_start as *mut libc::c_void, aligned_size,
                           libc::PROT_READ | libc::PROT_WRITE);
        }
        log::info!("linker: made RELRO writable for '{}' (addr={:#x} size={})",
                   name, relro_addr, relro_size);
    }
    // Call constructors with RELRO writable
    log::info!("linker: calling init functions for '{}'", name);
    let (init_addr, init_array_len) = {
        let state = STATE.read().unwrap();
        if let Some(handle) = state.libraries_by_name.get(name.as_str()) {
            if let Some(lib) = state.libraries_by_handle.get(handle) {
                let init_addr = lib.soinfo.init;
                let init_array_len = lib.soinfo.init_array.map(|(_, sz)| sz);
                unsafe { lib.soinfo.call_init_functions(); }
                (init_addr, init_array_len)
            } else {
                (None, None)
            }
        } else {
            (None, None)
        }
    };
    log::info!("linker: init functions done for '{}' (init={:#x?}, init_array_size={:?})",
               name, init_addr, init_array_len);
    if name.contains("minecraftpe") {
        let slot = unsafe { *((lib_base + 0x1407f588) as *const u64) };
        eprintln!("LINKDBG table after init: {:#x}", slot);
    }
    // Re-apply RELRO read-only (skipped on macOS arm64: host 16 KiB pages
    // can mix RELRO tail with the next writable segment; see loader note).
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    if let Some((relro_addr, relro_size)) = relro_info {
        let page_size = host_page_size();
        let aligned_start = relro_addr & !(page_size - 1);
        let offset = relro_addr - aligned_start;
        let aligned_size = ((relro_size + offset + page_size - 1) & !(page_size - 1)).max(page_size);
        let rc = unsafe {
            libc::mprotect(aligned_start as *mut libc::c_void, aligned_size, libc::PROT_READ)
        };
        let err = std::io::Error::last_os_error();
        log::info!("linker: re-applied RELRO read-only for '{}' (rc={} err={:?})", name, rc, err);
        if name.contains("minecraftpe") {
            let slot = unsafe { *((lib_base + 0x1407f588) as *const u64) };
            eprintln!("LINKDBG table after relro: {:#x}", slot);
        }
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    let _ = relro_info;
    true
}

/// C-exported dlsym for Rust-loaded libraries.
/// Returns the symbol address, or null if not found.
#[no_mangle]
pub unsafe extern "C" fn linker_rust_dlsym(
    handle: usize,
    symbol: *const libc::c_char,
) -> *mut libc::c_void {
    if handle == 0 || symbol.is_null() {
        return std::ptr::null_mut();
    }
    let sym_str = match unsafe { std::ffi::CStr::from_ptr(symbol) }.to_str() {
        Ok(s) => s,
        Err(_) => return std::ptr::null_mut(),
    };
    match dlsym(handle, sym_str) {
        Some(addr) => addr,
        None => std::ptr::null_mut(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn linker_rust_dlopen(
    name: *const libc::c_char,
    _flags: i32,
) -> usize {
    if name.is_null() {
        return 0;
    }
    let s = match std::ffi::CStr::from_ptr(name).to_str() {
        Ok(s) => s,
        Err(_) => return 0,
    };
    dlopen(s, _flags).unwrap_or(0)
}

#[no_mangle]
pub unsafe extern "C" fn linker_rust_dlclose(handle: usize) -> i32 {
    dlclose(handle)
}

#[no_mangle]
pub unsafe extern "C" fn linker_rust_get_library_base(handle: usize) -> usize {
    get_library_base(handle)
}

#[no_mangle]
pub unsafe extern "C" fn linker_rust_dlerror() -> *const libc::c_char {
    std::ptr::null()
}

#[no_mangle]
pub unsafe extern "C" fn linker_rust_find_library(name: *const libc::c_char) -> usize {
    let name_str = unsafe { std::ffi::CStr::from_ptr(name) }
        .to_str()
        .unwrap_or("");
    if name_str.is_empty() {
        return 0;
    }
    let state = STATE.read().unwrap();
    state
        .libraries_by_name
        .get(name_str)
        .copied()
        .unwrap_or(0)
}

/// Mirror of glibc/bionic `Dl_info` used by `mcpelauncher_dispatch_dladdr`.
#[repr(C)]
struct DlInfo {
    dli_fname: *const libc::c_char,
    dli_fbase: *mut libc::c_void,
    dli_sname: *const libc::c_char,
    dli_saddr: *mut libc::c_void,
}

/// Handle-type-agnostic dispatch wrappers (pure Rust, no C++ bionic fallback).
///
/// All libraries are Rust-owned, so a handle is either a Rust handle (small int,
/// passed as an opaque pointer) or invalid. On miss, dlopen/dlsym return null
/// and dlclose returns -1, matching bionic's dlerror semantics without any
/// C++ linker dependency.
///
/// Consumers: hook.cpp, minecraft_utils.cpp, fmod_utils.cpp, patch_utils.cpp,
/// crash_handler.cpp, jni_support.cpp, jni_bridge_stub.cpp (CorePatches now in
/// Rust — core_patches.rs),
/// and the Rust libdl registration in `get_libdl_symbols` (fmod relocation override).

/// Return the Rust handle encoded in an opaque pointer, or 0 if it is not a
/// Rust handle (mirrors the old C++ `mcpelauncher_linker_resolve_rust_handle`).
#[no_mangle]
pub extern "C" fn mcpelauncher_linker_resolve_rust_handle(handle: *mut libc::c_void) -> usize {
    let v = handle as usize;
    if v > 0 && v < 10000 {
        v
    } else {
        0
    }
}

/// Compatibility shim — the C++ soinfo mirror map is gone, so there is never
/// a C++-owned handle anymore. Always returns 0.
#[no_mangle]
pub extern "C" fn mcpelauncher_linker_get_rust_handle(_cpp_handle: *mut libc::c_void) -> usize {
    0
}

#[no_mangle]
pub extern "C" fn mcpelauncher_dispatch_dlopen(
    name: *const libc::c_char,
    _flags: i32,
) -> *mut libc::c_void {
    if name.is_null() {
        return std::ptr::null_mut();
    }
    let rh = unsafe { linker_rust_find_library(name) };
    if rh != 0 {
        rh as *mut libc::c_void
    } else {
        std::ptr::null_mut()
    }
}

#[no_mangle]
pub extern "C" fn mcpelauncher_dispatch_dlsym(
    handle: *mut libc::c_void,
    symbol: *const libc::c_char,
) -> *mut libc::c_void {
    let rh = mcpelauncher_linker_resolve_rust_handle(handle);
    if rh == 0 || symbol.is_null() {
        return std::ptr::null_mut();
    }
    unsafe { linker_rust_dlsym(rh, symbol) }
}

#[no_mangle]
pub extern "C" fn mcpelauncher_dispatch_dlclose(handle: *mut libc::c_void) -> libc::c_int {
    let rh = mcpelauncher_linker_resolve_rust_handle(handle);
    if rh == 0 {
        return -1;
    }
    unsafe { linker_rust_dlclose(rh) }
}

#[no_mangle]
pub extern "C" fn mcpelauncher_dispatch_dladdr(
    addr: *const libc::c_void,
    info: *mut DlInfo,
) -> libc::c_int {
    if addr.is_null() || info.is_null() {
        return 0;
    }
    let rh = unsafe { linker_rust_dladdr(addr as usize, std::ptr::null_mut(), 0) };
    if rh == 0 {
        return 0;
    }
    unsafe {
        (*info).dli_fname = linker_rust_get_library_name(rh);
        (*info).dli_fbase = linker_rust_get_library_base(rh) as *mut libc::c_void;
        (*info).dli_sname = std::ptr::null();
        (*info).dli_saddr = std::ptr::null_mut();
    }
    1
}

#[no_mangle]
pub extern "C" fn mcpelauncher_dispatch_relocate(
    handle: *mut libc::c_void,
    keys: *const *const libc::c_char,
    vals: *const *mut libc::c_void,
    len: usize,
) {
    let rh = mcpelauncher_linker_resolve_rust_handle(handle);
    if rh == 0 {
        return;
    }
    unsafe { linker_rust_add_symbols_handle(rh, keys, vals, len) }
}

#[no_mangle]
pub extern "C" fn mcpelauncher_dispatch_unload_library(handle: *mut libc::c_void) -> libc::c_int {
    let rh = mcpelauncher_linker_resolve_rust_handle(handle);
    if rh == 0 {
        return -1;
    }
    unsafe { linker_rust_dlclose(rh) }
}

#[no_mangle]
pub extern "C" fn mcpelauncher_dispatch_get_library_base(handle: *mut libc::c_void) -> usize {
    let rh = mcpelauncher_linker_resolve_rust_handle(handle);
    if rh == 0 {
        return 0;
    }
    unsafe { linker_rust_get_library_base(rh) }
}

#[no_mangle]
pub extern "C" fn mcpelauncher_dispatch_get_library_code_region(
    handle: *mut libc::c_void,
    base: *mut usize,
    size: *mut usize,
) {
    let rh = mcpelauncher_linker_resolve_rust_handle(handle);
    if rh == 0 {
        return;
    }
    unsafe { linker_rust_get_library_code_region(rh, base, size) }
}

/// Same as load_library_internal but skips calling init/init_array constructors.
/// Used by the diagnostic dlopen_ext to avoid double-initializing the game library.
fn load_library_internal_no_ctors(
    name_: &str,
    external_symbols: &HashMap<String, *mut std::ffi::c_void>,
    is_stub: bool,
) -> usize {
    let name = normalize_soname(name_);
    log::info!("linker: load_library_internal_no_ctors '{}' (is_stub={})", name, is_stub);
    let mut state = STATE.write().unwrap();

    if let Some(&handle) = state.libraries_by_name.get(name.as_str()) {
        if let Some(lib) = state.libraries_by_handle.get_mut(&handle) {
            lib.ref_count += 1;
            return handle;
        }
    }

    let handle = state.next_handle;
    state.next_handle += 1;

    for (k, v) in external_symbols {
        state.global_symbols.insert(k.clone(), *v as usize);
    }

    // For stub libraries, just register them
    if is_stub || name.starts_with("libdl") || name.starts_with("libstdc++") || name.starts_with("libOpenSLES") {
        let syms: HashMap<String, usize> = external_symbols
            .iter()
            .map(|(k, v)| (k.clone(), *v as usize))
            .collect();
        let soinfo = SoInfo {
            name: name.to_string(),
            soname: name.to_string(),
            is_stub: true,
            base: 0,
            size: 0,
            external_symbols: syms,
            ..Default::default()
        };
        let lib = LoadedLibrary {
            soinfo,
            ref_count: 1,
            is_stub: true,
            is_linked: true,
        };
        state.libraries_by_handle.insert(handle, lib);
        state.libraries_by_name.insert(name.to_string(), handle);
        return handle;
    }

    // Build search paths: registered paths first (treat as directories), then defaults
    let search_paths: Vec<String> = {
        let mut p: Vec<String> = state
            .search_paths
            .iter()
            .map(|dir| {
                let sep = if dir.ends_with('/') { "" } else { "/" };
                format!("{}{}{}", dir, sep, name)
            })
            .collect();
        p.push(format!("./{}", name));
        p.push(format!("./lib{}", name));
        p.push(format!("/usr/lib/{}", name));
        p.push(format!("/usr/lib/x86_64-linux-gnu/{}", name));
        p.push(format!("/lib/x86_64-linux-gnu/{}", name));
        p.push(format!("/usr/lib/lib{}", name));
        p.push(format!("/lib/lib{}", name));
        p
    };

    'search: for path in &search_paths {
        log::debug!("linker: trying path: '{}'", path);
        let file_opt = std::fs::File::open(path).ok();
        let (data_owned, mmap_ptr, mmap_len, file_keep): (Vec<u8>, *mut libc::c_void, usize, Option<std::fs::File>) =
            if let Some(f) = file_opt {
                if let Ok(meta) = f.metadata() {
                    if meta.len() > 1024 * 1024 && meta.len() <= isize::MAX as u64 && meta.len() > 0 {
                        let len = meta.len() as usize;
                        let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, f.as_raw_fd(), 0) };
                        if ptr != libc::MAP_FAILED {
                            (Vec::new(), ptr, len, Some(f))
                        } else {
                            match std::fs::read(path) {
                                Ok(d) => { log::info!("linker: read {} bytes from '{}'", d.len(), path); (d, std::ptr::null_mut(), 0, None) }
                                Err(e) => { log::info!("linker: failed to read {}: {:?}", path, e); continue; }
                            }
                        }
                    } else {
                        match std::fs::read(path) {
                            Ok(d) => { log::info!("linker: read {} bytes from '{}'", d.len(), path); (d, std::ptr::null_mut(), 0, None) }
                            Err(e) => { log::info!("linker: failed to read {}: {:?}", path, e); continue; }
                        }
                    }
                } else {
                    match std::fs::read(path) {
                        Ok(d) => { log::info!("linker: read {} bytes from '{}'", d.len(), path); (d, std::ptr::null_mut(), 0, None) }
                        Err(e) => { log::info!("linker: failed to read {}: {:?}", path, e); continue; }
                    }
                }
            } else {
                log::info!("linker: failed to read {}: not found", path);
                continue;
            };
        let data_slice: &[u8] = if !mmap_ptr.is_null() {
            unsafe { std::slice::from_raw_parts(mmap_ptr as *const u8, mmap_len) }
        } else {
            &data_owned
        };
        let fd_opt = file_keep.as_ref().map(|f| f.as_raw_fd());
        let load_result = if let Some(fd) = fd_opt { loader::load_elf_with_fd(fd, data_slice, &name) } else { loader::load_elf(data_slice, &name) };
        let mut loaded = match load_result {
            Ok(l) => {
                if !mmap_ptr.is_null() { unsafe { libc::munmap(mmap_ptr, mmap_len); } }
                log::info!("linker: found ELF at '{}' -> base=0x{:x} size={}", path, l.soinfo.base, l.soinfo.size);
                l
            }
            Err(e) => {
                if !mmap_ptr.is_null() { unsafe { libc::munmap(mmap_ptr, mmap_len); } }
                log::debug!("linker: failed to load {} from {}: {:?}", name, path, e);
                continue;
            }
        };

        for (k, v) in external_symbols {
            loaded.soinfo.external_symbols.insert(k.clone(), *v as usize);
        }

        // Exports are published once after reloc (second register_global_exports below);
        // deps are stubs/libc and don't need game's exports at load time. Saves 18k
        // sym walk + alloc (P1-6).
        drop(state);

        load_dependencies(&mut loaded.soinfo, data_slice, &name, external_symbols);

        // Re-acquire lock for relocation + registration
        let mut state = STATE.write().unwrap();

        // Make all segments writable for relocation. On Apple silicon the
        // loader already mapped writable segments RW (and code segments in a
        // MAP_JIT region that must not be mprotected away from exec/RWX).
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        unsafe {
            libc::mprotect(
                loaded.soinfo.base as *mut libc::c_void,
                loaded.soinfo.size,
                libc::PROT_READ | libc::PROT_WRITE,
            );
        }
        // Resolver: hooks → self → global → other libs → C++ dlsym
        // Hooks override defined exports (SwappyGL_*, AppPlatform mouse, …).
        let resolve = |sym_name: &str| -> Option<usize> {
            if let Some(&addr) = loaded.soinfo.external_symbols.get(sym_name) {
                return Some(addr);
            }
            if let Some((addr, _)) = symbol::find_symbol(&loaded.soinfo, sym_name) {
                if addr != 0 {
                    return Some(addr);
                }
            }
            if let Some(&addr) = state.global_symbols.get(sym_name) {
                return Some(addr);
            }
            for (_, lib) in &state.libraries_by_handle {
                if let Some((addr, _)) = symbol::find_symbol(&lib.soinfo, sym_name) {
                    if addr != 0 {
                        return Some(addr);
                    }
                }
                if let Some(&addr) = lib.soinfo.external_symbols.get(sym_name) {
                    return Some(addr);
                }
            }
            if sym_name.starts_with("_Z") || sym_name.starts_with("Java_") || sym_name.contains("::") {
                return None;
            }
            {
                let mut cache = HOST_DLSYM_CACHE.lock().unwrap();
                if let Some(cached) = cache.get(sym_name) {
                    return *cached;
                }
                let resolved = match std::ffi::CString::new(sym_name) {
                    Ok(cname) => {
                        let addr = unsafe { libc::dlsym(libc::RTLD_DEFAULT, cname.as_ptr()) };
                        if addr.is_null() { None } else { Some(addr as usize) }
                    }
                    Err(_) => None,
                };
                cache.insert(sym_name.to_string(), resolved);
                return resolved;
            }
        };

        LAST_LOAD_RELOC_ERRORS.store(false, std::sync::atomic::Ordering::SeqCst);
        #[cfg(feature = "perf")]
        let t_reloc2 = std::time::Instant::now();
        let reloc_res = reloc::apply_relocations(&loaded.soinfo, &resolve);
        #[cfg(feature = "perf")]
        {
            let dt2 = t_reloc2.elapsed();
            if dt2.as_millis() > 10 || name.contains("minecraftpe") {
                eprintln!("[PERF] span label=reloc:{} ms={} us={}", name, dt2.as_millis(), dt2.as_micros());
            }
        }
        if let Err(errs) = reloc_res {
            LAST_LOAD_RELOC_ERRORS.store(true, std::sync::atomic::Ordering::SeqCst);
            let sym_count = errs.iter().filter(|e| matches!(e, reloc::RelocError::SymbolNotFound(_))).count();
            let other_count = errs.len() - sym_count;
            if sym_count > 0 {
                log::warn!("linker: {} unresolved symbols in {} ({} other errors)", sym_count, name, other_count);
                // Log individual names for small failure sets (game lib is ~18 when healthy).
                if sym_count <= 200 {
                    for e in &errs {
                        if let reloc::RelocError::SymbolNotFound(sym) = e {
                            log::warn!("linker: unresolved symbol in {}: {}", name, sym);
                        }
                    }
                }
            }
            if other_count > 0 {
                for e in &errs {
                    if !matches!(e, reloc::RelocError::SymbolNotFound(_)) {
                        log::warn!("linker: relocation error for {}: {:?}", name, e);
                    }
                }
            }
        }
        // TEMP DEBUG: verify GOT slots for suspect symbols right after relocate.
        if name.contains("minecraftpe") {
            reloc::debug_dump_named_slots(&loaded.soinfo,
                &["strerror", "pthread_mutex_lock", "pthread_mutex_unlock", "write", "__errno"]);
            for n in ["strerror", "pthread_mutex_lock"] {
                eprintln!("LINKDBG resolve({}) = {:x?}", n, resolve(n));
            }
            let b = loaded.soinfo.base;
            let slots = unsafe { std::slice::from_raw_parts((b + 0x1407f580) as *const u64, 2) };
            eprintln!("LINKDBG table after reloc: [{:#x}, {:#x}] expect [{:#x}, {:#x}]",
                slots[0], slots[1], b + 0x137d82bc, b + 0x137d82c4);
        }
        // Restore per-segment protections (text -> r-x, data -> rw-, etc.).
        // On macOS arm64 the 16 KiB host page granularity + 4 KiB load-bias shift
        // means read-only / RELRO and writable LOAD segments can share one host page;
        // applying per-segment mprotect or RELRO would make live RW data read-only.
        // The loader already mapped writable segments as RW anonymous pages and
        // left exec/RO segments in the MAP_JIT reservation, so skip on macOS arm64.
        let page_size = host_page_size();
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        {
            for &(seg_addr, seg_size, seg_prot) in &loaded.soinfo.load_segments {
                let aligned_start = seg_addr & !(page_size - 1);
                let offset = seg_addr - aligned_start;
                let aligned_size = ((seg_size + offset + page_size - 1) & !(page_size - 1)).max(page_size);
                unsafe {
                    libc::mprotect(aligned_start as *mut libc::c_void, aligned_size, seg_prot);
                }
            }
            if let Some((relro_addr, relro_size)) = loaded.soinfo.pt_gnu_relro {
                let relro_aligned_start = relro_addr & !(page_size - 1);
                let relro_offset = relro_addr - relro_aligned_start;
                let relro_aligned_size = ((relro_size + relro_offset + page_size - 1) & !(page_size - 1)).max(page_size);
                unsafe {
                    libc::mprotect(relro_aligned_start as *mut libc::c_void, relro_aligned_size, libc::PROT_READ);
                }
            }
        }

        // Register TLS module if present
        if let Some(ref tls_seg) = loaded.soinfo.tls_segment {
            let tls_id = tls::register_tls_module(loaded.soinfo.base, tls_seg);
            loaded.soinfo.tls_module_id = tls_id;
            log::debug!(
                "linker: registered TLS module id={} size={} align={} for '{}'",
                tls_id, tls_seg.size, tls_seg.alignment, name,
            );
        }

        // Re-publish defined exports after relocations (deps may have filled more).
        register_global_exports(&mut state, &loaded.soinfo);

        loaded.soinfo.is_stub = false;

        log::info!(
            "linker: (no-ctors) loaded ELF '{}' at {:x} size {}",
            loaded.soinfo.soname,
            loaded.soinfo.base,
            loaded.soinfo.size,
        );

        let soname = loaded.soinfo.soname.clone();
        let lib_base = loaded.soinfo.base;
        let lib_soname = loaded.soinfo.soname.clone();
        let lib_dynamic = loaded.soinfo.dynamic;
        let lib = LoadedLibrary {
            soinfo: loaded.soinfo,
            ref_count: 1,
            is_stub: false,
            is_linked: true,
        };

        state.libraries_by_handle.insert(handle, lib);
        state.libraries_by_name.insert(soname.clone(), handle);
        if soname != name {
            state.libraries_by_name.insert(name.to_string(), handle);
        }
        gdb_support::notify_gdb_of_soinfo_load(lib_base, &lib_soname, lib_dynamic);
        return handle;
    }

    log::warn!("linker: library '{}' not found on disk, registering as stub", name);
    let syms: HashMap<String, usize> = external_symbols
        .iter()
        .map(|(k, v)| (k.clone(), *v as usize))
        .collect();
    let soinfo = SoInfo {
        name: name.to_string(),
        soname: name.to_string(),
        is_stub: true,
        external_symbols: syms,
        ..Default::default()
    };
    let lib = LoadedLibrary {
        soinfo,
        ref_count: 1,
        is_stub: true,
        is_linked: true,
    };
    state.libraries_by_handle.insert(handle, lib);
    state.libraries_by_name.insert(name.to_string(), handle);
    log::debug!("linker: registered stub library '{}'", name);
    handle
}
