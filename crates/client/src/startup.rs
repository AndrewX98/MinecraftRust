//! Launcher startup orchestration.
//!
//! Rust port of the old C++ `capi.cpp` bridge and `main.cpp` init sequence:
//! path/version setup, stub-library registration, Android hook installation,
//! window creation, and game loading. All `#[no_mangle]` C symbols here were
//! either deleted with the C++ bridge or reduced to `mc_relocate_glesv2_symbols`,
//! which the game's C++ code still resolves via dlsym.

use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_long, c_void, CString};

use minecraft_imported_symbols::{ANDROID_SYMBOLS, GLESV2_SYMBOLS};

extern "C" {
    fn fake_looper_set_rust_jni_support(support: *mut c_void);
}

/// Stub GLESv2 function (was the C++ lambda `+[](void)->int{return 0;}` in capi.cpp).
/// Every name in `libGLESv2.so` maps to this address until `mc_relocate_glesv2_symbols`
/// replaces them with real GL driver entry points.
unsafe extern "C" fn glesv2_stub() -> i32 {
    0
}

// APerformanceHint stubs (BIND_NOW requires non-null GOT entries) and the
// no-op stub for every remaining `ANDROID_SYMBOLS` entry — Rust twins of the
// C++ lambdas in `mc_setup_android_hooks`.
unsafe extern "C" fn android_zero_stub() -> i32 {
    0
}

unsafe extern "C" fn aperf_get_manager() -> *mut c_void {
    std::ptr::null_mut()
}

unsafe extern "C" fn aperf_create_session(_: *mut c_void, _: c_int, _: c_long) -> *mut c_void {
    std::ptr::null_mut()
}

unsafe extern "C" fn aperf_close_session(_: *mut c_void) {}

unsafe extern "C" fn aperf_report(_: *mut c_void, _: c_long) {}

pub fn setup_paths(game_dir: Option<&str>, data_dir: Option<&str>, cache_dir: Option<&str>) {
    if let Some(g) = game_dir {
        crate::path_helper::set_game_dir(g);
    }
    if let Some(d) = data_dir {
        crate::path_helper::set_data_dir(d);
    }
    if let Some(c) = cache_dir {
        crate::path_helper::set_cache_dir(c);
    }
}

pub fn init_version(package: &str, version_code: i32) {
    if let Ok(p) = CString::new(package) {
        unsafe { corelib::minecraft_version::mc_init_version(p.as_ptr(), version_code); }
    }
}

pub fn get_libc_symbols() -> HashMap<String, *mut c_void> {
    // Direct call to the corelib twin (formerly mc_get_libc_symbols).
    // Pure Rust since Phase 6 — merges only libc-shim symbols, no C++ side.
    unsafe { corelib::minecraft_utils::get_libc_symbols() }
}

/// Rust `jni_bridge_stub.cpp mc_setup_android_hooks`. Builds the
/// `libandroid.so` symbol map in-process (no C++ unordered_map / FFI bridge),
/// registers it with the Rust linker, registers the AAudio stubs (C++ FakeAudio
/// via `mc_register_aaudio_stub`) and mirrors the game-window symbols. Ordering
/// preserved 1:1 from the C++ version.
pub fn setup_android_hooks() {
    let mut android_syms: HashMap<String, *mut c_void> = HashMap::new();
    unsafe {
        crate::fake_assetmanager::mc_register_fake_asset_manager_hooks(&mut android_syms);
        crate::fake_looper::mc_register_fake_looper_hooks(&mut android_syms);
        android_syms.insert("ANativeWindow_getWidth".to_string(), crate::rust_bridge::fake_anativewindow_getwidth as *mut c_void);
        android_syms.insert("ANativeWindow_getHeight".to_string(), crate::rust_bridge::fake_anativewindow_getheight as *mut c_void);
        crate::fake_inputqueue::mc_register_fake_input_queue_hooks(&mut android_syms);

        // APerformanceHint stubs (BIND_NOW requires non-null GOT entries).
        android_syms.insert("APerformanceHint_getManager".to_string(), aperf_get_manager as *mut c_void);
        android_syms.insert("APerformanceHint_createSession".to_string(), aperf_create_session as *mut c_void);
        android_syms.insert("APerformanceHint_closeSession".to_string(), aperf_close_session as *mut c_void);
        android_syms.insert("APerformanceHint_reportActualWorkDuration".to_string(), aperf_report as *mut c_void);

        // C++ used unordered_map::insert (no overwrite), so the real hooks
        // registered above win; entry().or_insert() preserves that.
        for name in ANDROID_SYMBOLS {
            android_syms
                .entry(name.to_string())
                .or_insert(android_zero_stub as *mut c_void);
        }

        // Register the libandroid.so stub with the Rust linker.
        linker::register_stub("libandroid.so", &android_syms);

        // FMOD setOutput is stubbed to keep AAudio; FMOD then dlopen's
        // libaaudio.so and calls AAudio_* symbols. The Rust fake_audio module
        // keeps the AAudio backend; register both sonames.
        crate::fake_audio::mc_register_aaudio_stub(c"libaaudio.so".as_ptr());
        crate::fake_audio::mc_register_aaudio_stub(c"libaaudio.so.2".as_ptr());

        crate::core_patches::mc_register_game_window_symbols();
    }
}

/// Rust `capi.cpp mc_load_core_libraries` (the init sequence the C++ main.cpp
/// ran). Calls the Rust linker directly — no C++ bridge.
/// Minimal core-library boot for `-smoke`: linker init + stub registrations
/// only. Deliberately skips host OS library loading (libm/libz/hybris) — with
/// no game dir the linker's fallback scan reaches `/usr/lib/libc.so`, which is
/// a GNU ld *script* rather than an ELF, and deadlocks parsing it.
pub fn load_core_libraries_smoke() {
    unsafe {
        // 0) Initialize Rust linker
        linker::init();

        // 1) libc symbol stub (no disk scan)
        corelib::minecraft_utils::core_minecraft_utils_register_libc_stub();

        // 2) Stub libraries (subset of load_core_libraries step 4)
        linker::register_stub("libOpenSLES.so", &HashMap::new());
        linker::register_stub("libGLESv1_CM.so", &HashMap::new());
        linker::register_stub("libstdc++.so", &HashMap::new());
        let gl_syms: HashMap<String, *mut c_void> = GLESV2_SYMBOLS
            .iter()
            .map(|s| (s.to_string(), glesv2_stub as *mut c_void))
            .collect();
        linker::register_stub("libGLESv2.so", &gl_syms);
        let log_syms: HashMap<String, *mut c_void> = [
            ("__android_log_print", crate::android_log_hook::__android_log_print as *mut c_void),
            ("__android_log_vprint", crate::android_log_hook::__android_log_vprint as *mut c_void),
            ("__android_log_write", crate::android_log_hook::__android_log_write as *mut c_void),
            ("__android_log_assert", crate::android_log_hook::__android_log_assert as *mut c_void),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        linker::register_stub("liblog.so", &log_syms);
        // Launcher mod API (mc_mod_log, mcpelauncher_hook*, ...) — mods link
        // against libmcpelauncher_mod.so; imports resolve via global scope.
        linker::register_stub("libmcpelauncher_mod.so", &corelib::minecraft_utils::get_api());
        linker::register_stub("libmcpelauncher_gamewindow.so", &HashMap::new());
    }
}

/// Load upstream's Android-arm64 variadic-ABI compat libraries from
/// `runtime/lib/arm64-v8a/` and make their exports win over the Rust libc-shim
/// for the variadic symbol names (leaving non-variadic symbols on Rust shim).
///
/// Note: `syscall`, `getrandom` and `mremap` must NOT be taken from compat
/// libc.so — its versions are stubs (`syscall` only handles gettid/getrandom
/// and returns 0 for everything else, which silently breaks Abseil's raw
/// mmap/futex syscalls; `getrandom` returns 0 without filling the buffer).
/// They are fixed-arity calls in AAPCS64 so the Rust shims handle them
/// directly (see `libc_shim::linux_syscall`).
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
fn load_macos_variadic_compat() {
    const VARIADIC_LIBC_SYMS: &[&str] = &[
        "printf", "fprintf", "sprintf", "snprintf", "asprintf", "vprintf",
        "vfprintf", "vsprintf", "vsnprintf", "vasprintf", "scanf", "fscanf",
        "sscanf", "vscanf", "vfscanf", "vsscanf", "swprintf", "open",
        "__snprintf_chk", "__vsnprintf_chk", "__vsprintf_chk",
    ];
    const LOG_SYMS: &[&str] = &[
        "__android_log_print", "__android_log_vprint", "__android_log_write",
        "__android_log_assert",
    ];
    let abi = crate::path_helper::get_abi_dir();
    for (lib, names) in [("libc.so", VARIADIC_LIBC_SYMS), ("liblog.so", LOG_SYMS)] {
        let rel = format!("lib/{}/{}", abi, lib);
        match crate::path_helper::find_data_file(&rel) {
            Some(path) => match linker::dlopen(&path, 0) {
                Some(handle) => {
                    let n = linker::prefer_library_exports(handle, names);
                    log::info!(
                        "macOS arm64: loaded variadic compat {} from {} ({} symbol overrides)",
                        lib, path, n
                    );
                }
                None => log::error!(
                    "macOS arm64: failed to load variadic compat {} from {}",
                    lib, path
                ),
            },
            None => log::error!(
                "macOS arm64: variadic compat {} not found via data file lookup",
                rel
            ),
        }
    }
}

/// Mod loading passes (port of the `ModLoader` calls in main.cpp:495-547).
/// `preinit=true` runs before libminecraftpe.so is loaded; mods depending on
/// the game library are deferred to the init pass. Extra dirs come from
/// `-m/--mods` (comma-separated), matching upstream.
pub fn load_mods(preinit: bool, mod_dirs: &[String]) {
    let data_dir = primary_data_dir();
    corelib::mod_loader::load_mods_from_directory(&format!("{}/mods/", data_dir), preinit);
    for d in mod_dirs {
        corelib::mod_loader::load_mods_from_directory(d, preinit);
    }
}

#[derive(Clone, Debug)]
pub struct RuntimeSelection {
    pub root: String,
    pub source: String,
    pub abi: String,
    pub game_abi: Option<String>,
}

/// Select runtime libraries for the game version and host ABI.
///
/// Search order (per-version overlay `<root>/<version>` first, then `<root>`):
/// `--runtime-dir`, `<game>/runtime`, `<data>/runtime`, default XDG
/// `<data>/runtime`, workspace/dev `runtime/`, executable-relative
/// `runtime/`, then `./runtime` (invocation cwd). A root matches when
/// `<root>/lib/<host abi>/` exists. The chosen root is prepended to the
/// path_helper data search path so `find_data_file` (libsqliteX,
/// gamecontrollerdb, ...) resolves from it first.
pub fn setup_runtime(
    game_dir: &str,
    versions: &[&str],
    override_dir: Option<&str>,
) -> Option<RuntimeSelection> {
    let abi = crate::path_helper::get_abi_dir().to_string();
    let game_path = std::path::Path::new(game_dir);
    let game_abi = crate::versions::detect_game_abi(game_path);
    if let Some(ga) = &game_abi {
        if ga != &abi {
            log::warn!(
                "runtime: game directory provides abi '{}' but host abi is '{}'; trying host runtime libs anyway",
                ga,
                abi
            );
        }
    }

    let mut candidates: Vec<(String, std::path::PathBuf)> = Vec::new();
    if let Some(dir) = override_dir.filter(|s| !s.is_empty()) {
        candidates.push(("--runtime-dir".to_string(), std::path::PathBuf::from(dir)));
    }
    candidates.push((
        "game/runtime".to_string(),
        game_path.join("runtime"),
    ));
    let data_dir = primary_data_dir();
    let data_trim = data_dir.trim_end_matches('/');
    if !data_trim.is_empty() {
        candidates.push((
            format!("{data_trim}/runtime"),
            std::path::PathBuf::from(format!("{data_trim}/runtime")),
        ));
    }
    let default_data = crate::path_helper::default_primary_data_directory();
    let default_trim = default_data.trim_end_matches('/');
    if !default_trim.is_empty() && default_trim != data_trim {
        candidates.push((
            format!("{default_trim}/runtime"),
            std::path::PathBuf::from(format!("{default_trim}/runtime")),
        ));
    }
    for dev in crate::path_helper::dev_extra_paths() {
        if dev.ends_with("/runtime") || *dev == "runtime" {
            candidates.push(("dev/runtime".to_string(), std::path::PathBuf::from(dev)));
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(("exe/runtime".to_string(), dir.join("runtime")));
            if let Some(parent) = dir.parent() {
                candidates.push(("exe/../runtime".to_string(), parent.join("runtime")));
                if let Some(parent2) = parent.parent() {
                    candidates.push(("exe/../../runtime".to_string(), parent2.join("runtime")));
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(("cwd/runtime".to_string(), cwd.join("runtime")));
    }

    // Try each version key (instance/catalog version first, then dir name).
    let mut found: Option<(std::path::PathBuf, String, String)> = None;
    for version in versions.iter().filter(|v| !v.is_empty()) {
        if let Some((root, desc)) =
            crate::versions::select_runtime_root(&candidates, version, &abi)
        {
            found = Some((root, desc, (*version).to_string()));
            break;
        }
    }
    match found {
        Some((root, source, matched_version)) => {
            let root_str = root.to_string_lossy().into_owned();
            crate::path_helper::add_search_dir(&root_str);
            let gcdb = root.join("gamecontrollerdb");
            if gcdb.is_dir() {
                crate::path_helper::add_search_dir(&gcdb.to_string_lossy());
            }
            log::info!(
                "runtime: selected {} for version '{}' abi '{}' ({})",
                root_str,
                matched_version,
                abi,
                source
            );
            Some(RuntimeSelection {
                root: root_str,
                source,
                abi,
                game_abi,
            })
        }
        None => {
            log::warn!(
                "runtime: no lib/{}/ runtime directory found for version {:?}; using default search paths",
                abi,
                versions
            );
            None
        }
    }
}

pub fn primary_data_dir() -> String {
    unsafe {
        std::ffi::CStr::from_ptr(crate::path_helper::path_helper_get_primary_data_directory())
            .to_string_lossy()
            .into_owned()
    }
}

/// Split the `-m/--mods` comma-separated list into dirs (main.cpp:184-194).
pub fn split_mod_dirs(spec: &str) -> Vec<String> {
    spec.split(',')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

pub fn load_core_libraries(_lib_dir: &str) -> Result<(), i32> {
    unsafe {
        // 0) Initialize Rust linker (single owner of all libraries).
        linker::init();

        // 1) Register libc symbols with the Rust linker (corelib twin of the
        //    merged C++ + Rust getLibCSymbols + rust_load_stub("libc.so", ...)).
        // NOTE: ThreadMover capture lives in the libc shim (pthreads.rs): the
        // first pthread_create issued by the start thread is captured and run
        // on the true main thread, mirroring C++ ThreadMover::hookLibC +
        // executeMainThread. startGame itself runs on a helper thread spawned
        // in main(), so GameActivity_onCreate's readiness wait is satisfied
        // exactly like the C++ launcher (no deadlock).
        corelib::minecraft_utils::core_minecraft_utils_register_libc_stub();

        // 2) Load libm
        corelib::minecraft_utils::core_minecraft_utils_load_lib_m();

        // 2b) Apple silicon: Android arm64 binaries use AAPCS64 variadic
        // calling convention (varargs in registers), while Apple arm64 passes
        // all variadic args on the stack. Load upstream's Android-ABI
        // variadic compat libc.so / liblog.so real ELFs so game calls to
        // printf/snprintf/open/syscall/__android_log_print bind to functions
        // compiled for the correct ABI. Non-variadic symbols still resolve to
        // the Rust libc-shim through global_symbols.
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        load_macos_variadic_compat();

        // 3) Setup hybris (loads libz, hooks android log, sets up mod API)
        corelib::minecraft_utils::core_minecraft_utils_setup_hybris();

        // 4) Register stub libraries that libminecraftpe.so depends on
        //
        // libHttpClient.Android.so is NOT stubbed: the real ELF from the game dir
        // is loaded by the Rust linker (matching mcpelauncher-manifest). Its
        // HCHttpCall* API routes through the JNI com.xbox.httpclient classes,
        // whose natives the Rust/C++ http_client implementation provides. The
        // linker dlsym global-scope fallback makes the Java_com_xbox_httpclient_*
        // callback symbols from libHttpClient.Android.so resolvable.
        linker::register_stub("libOpenSLES.so", &HashMap::new());
        linker::register_stub("libGLESv1_CM.so", &HashMap::new());
        linker::register_stub("libstdc++.so", &HashMap::new());

        // Register libGLESv2.so with stub functions (real GL context needed for proper symbols).
        let gl_syms: HashMap<String, *mut c_void> = GLESV2_SYMBOLS
            .iter()
            .map(|s| (s.to_string(), glesv2_stub as *mut c_void))
            .collect();
        linker::register_stub("libGLESv2.so", &gl_syms);

        // EGL symbols are registered by FakeEGL::installLibrary() later, after window
        // creation. BIND_NOW requires all symbols to be present before dlopen, so
        // FakeEGL::installLibrary() must be called BEFORE mc_load_minecraft.
        // NOTE: "libEGL.so" is deliberately NOT registered here — FakeEGL handles it.
        // NOTE: android hooks (libandroid.so) and game window library are set up in
        // setup_android_hooks() — call it from Rust AFTER mc_load_core_libraries
        // but BEFORE mc_load_minecraft.
        let log_syms: HashMap<String, *mut c_void> = [
            ("__android_log_print", crate::android_log_hook::__android_log_print as *mut c_void),
            ("__android_log_vprint", crate::android_log_hook::__android_log_vprint as *mut c_void),
            ("__android_log_write", crate::android_log_hook::__android_log_write as *mut c_void),
            ("__android_log_assert", crate::android_log_hook::__android_log_assert as *mut c_void),
        ]
        .into_iter()
        .map(|(k, v)| (k.to_string(), v))
        .collect();
        linker::register_stub("liblog.so", &log_syms);

        // libmcpelauncher_gamewindow.so: Rust-only stub registration.
        // Full C++ registration (with callbacks) happens in
        // CorePatches::loadGameWindowLibrary().
        linker::register_stub("libmcpelauncher_gamewindow.so", &HashMap::new());
    }

    // 5) Set up library search path so dlopen_ext can find libminecraftpe.so etc.
    //    This must match the original main.cpp: update_LD_LIBRARY_PATH with the lib dir.
    let lib_dir = format!(
        "{}lib/{}",
        crate::path_helper::get_game_dir(),
        crate::path_helper::get_abi_dir()
    );
    linker::add_search_path(&lib_dir);

    Ok(())
}

/// Rust `jni_bridge_stub.cpp mc_create_window_and_setup_graphics`.
/// Creates the eglut window and seeds FakeEGL — the C++ `GameWindowManager` /
/// `EGLUTWindow` path is gone (see `game_window.rs`).
pub fn create_window_and_setup_graphics() {
    unsafe { crate::game_window::mc_create_window_and_setup_graphics() }
}

pub fn load_minecraft() -> Result<*mut c_void, ()> {
    // Pure-Rust orchestration of `MinecraftUtils::loadMinecraftLib`.
    let handle = unsafe { crate::minecraft_load::load_minecraft() };
    if handle.is_null() { Err(()) } else { Ok(handle) }
}

pub fn set_fake_looper_rust_jni_support(support: *mut c_void) {
    unsafe { fake_looper_set_rust_jni_support(support) }
}

pub fn create_and_set_global_asset_manager(root_dir: &str) {
    let dir = CString::new(root_dir).unwrap();
    unsafe { crate::fake_assetmanager::fake_assetmanager_create_and_set_global(dir.as_ptr()) }
}

pub fn dlsym(handle: *mut c_void, symbol: &str) -> *mut c_void {
    // If handle looks like a Rust linker handle (small integer cast to ptr),
    // use Rust linker dlsym. Rust handles are < 10000.
    let handle_val = handle as usize;
    if handle_val > 0 && handle_val < 10000 {
        if let Some(addr) = linker::dlsym(handle_val, symbol) {
            return addr;
        }
    }
    let sym = CString::new(symbol).unwrap();
    unsafe { linker::mcpelauncher_dispatch_dlsym(handle, sym.as_ptr()) }
}

/// Rust `capi.cpp mc_relocate_glesv2_symbols`. Called from
/// `crate::rust_bridge::mc_create_window_and_setup_graphics` with
/// `fake_egl::eglGetProcAddress`; ABI matches the C `void* (*)(const char*)` type.
#[no_mangle]
pub extern "C" fn mc_relocate_glesv2_symbols(
    resolver: Option<unsafe extern "C" fn(*const c_char) -> *mut c_void>,
) {
    let mut syms: HashMap<String, *mut c_void> = HashMap::with_capacity(GLESV2_SYMBOLS.len());
    if let Some(resolve) = resolver {
        // Cache CString for each name once to avoid 166 allocs; reuse resolver fn ptr
        for name in GLESV2_SYMBOLS {
            let cname = CString::new(*name).unwrap();
            let addr = unsafe { resolve(cname.as_ptr()) };
            if !addr.is_null() {
                syms.insert(name.to_string(), addr);
            }
        }
    }
    if syms.is_empty() {
        eprintln!("LAUNCHER: no GLESv2 symbols resolved (missing GL driver?)");
        return;
    }
    if let Some(handle) = linker::find_library("libGLESv2.so") {
        linker::add_symbols(handle, &syms);
    }
    eprintln!(
        "LAUNCHER: relocated {} GLESv2 symbols into Rust linker",
        syms.len()
    );
}
