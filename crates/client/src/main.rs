#![feature(c_variadic)]
#![allow(warnings)]

mod startup;
mod core_patches;
mod window_callbacks;
mod fake_audio;
#[cfg_attr(target_os = "macos", path = "platform/macos/game_window.rs")]
#[cfg_attr(not(target_os = "macos"), path = "game_window.rs")]
mod game_window;
// Linux test hatch for the macOS GLFW backend: same file macOS ships,
// compiled as a second module with its C exports gated off (see the
// cfg_attr on no_mangle there). Selected at runtime via --window-backend.
#[cfg(not(target_os = "macos"))]
#[path = "platform/macos/game_window.rs"]
mod glfw_window;
mod rust_bridge;
mod jni_support;
mod file_picker;
mod settings;
#[cfg_attr(target_os = "macos", path = "platform/macos/gamepad.rs")]
#[cfg_attr(not(target_os = "macos"), path = "gamepad/mod.rs")]
mod gamepad;
#[cfg_attr(target_os = "macos", path = "platform/macos/eglut.rs")]
#[cfg_attr(not(target_os = "macos"), path = "eglut/mod.rs")]
mod eglut;
mod fake_looper;
mod fake_inputqueue;
mod fake_assetmanager;
mod main_activity;
mod jnivm_class_wrappers;
mod jnivm_globals;
mod jni;
mod text_input_handler;
mod fmod_utils;
mod android_log_hook;
mod logger;
mod mod_api;
mod cll_telemetry;
mod minecraft_load;
mod path_helper;
mod xbox_auth;
#[cfg_attr(target_os = "macos", path = "platform/macos/imgui_ui_stub.rs")]
#[cfg_attr(not(target_os = "macos"), path = "imgui_ui/mod.rs")]
mod imgui_ui;
mod perf;
mod mod_menu;
mod cli;
mod instances;
mod versions;

use std::ffi::{c_char, c_int, c_void, CStr};

extern "C" {
    fn fake_thread_mover_store_start_thread_id();
    fn fake_thread_mover_execute_main_thread();
    fn jni_resolve_symbol(sym: *const c_char) -> *mut c_void;
}

/// Rust replacement for the `LauncherOptions options` global in the deleted
/// `main_stubs.cpp`. Layout matches the C++ struct exactly (x86_64 libstdc++):
/// two `int`s, two `bool`s, `GraphicsApi` enum, then two 32-byte SSO
/// `std::string`s. Zeroed strings read as `.empty()`, `useStdinImport` reads
/// `false` — satisfying the (dead) reads in `jni_support.cpp:443-449`.
#[repr(C, align(8))]
#[allow(dead_code)]
pub struct LauncherOptions {
    window_width: c_int,
    window_height: c_int,
    use_stdin_import: bool,
    emulate_touch: bool,
    graphics_api: c_int,
    import_file_path: [u8; 32],
    send_uri: [u8; 32],
}

#[no_mangle]
pub static options: LauncherOptions = LauncherOptions {
    window_width: 1200,
    window_height: 800,
    use_stdin_import: false,
    emulate_touch: false,
    graphics_api: 1, // GraphicsApi::OPENGL_ES2
    import_file_path: [0; 32],
    send_uri: [0; 32],
};

fn main() {
    perf::init();
    let t_main = std::time::Instant::now();
    // MinecraftUtils::workaroundLocaleBug — force a locale that MCPE's libc++
    // can construct. Without this, collate_byname throws on Android-style
    // names like "en.UTF-8" (from getLocale() "en" + ".UTF-8") on Linux hosts
    // that only ship C / C.UTF-8.
    std::env::set_var("LC_ALL", "C");

    // Optional Mesa workaround: hide instanced-array extension strings.
    // Do NOT set this by default — Minecraft 1.21+ calls glVertexAttribDivisor /
    // glDraw*Instanced without null-checking eglGetProcAddress, so FakeEGL now
    // supplies real (or no-op) entry points. Users on Mesa 23.1 can still set
    // MESA_EXTENSION_OVERRIDE manually if needed.
    // (Previously we forced -GL_EXT_instanced_arrays here.)

    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_millis()
        .init();

    let args: Vec<String> = std::env::args().collect();

    // Management subcommands (import/download/versions/instances/...).
    if let Some(cmd) = args.get(1) {
        if cli::is_subcommand(cmd) {
            std::process::exit(cli::run(&args[1..]));
        }
    }

    let mut parser = util::arg_parser::ArgParser::new();
    let game_dir = util::arg_parser::arg_string(&mut parser, "--game-dir", "-dg", "Directory with the game and assets", "");
    let data_dir = util::arg_parser::arg_string(&mut parser, "--data-dir", "-dd", "Directory to use for the data", "");
    let cache_dir = util::arg_parser::arg_string(&mut parser, "--cache-dir", "-dc", "Directory to use for cache", "");
    let instance = util::arg_parser::arg_string(&mut parser, "--instance", "-i", "Instance (profile) name to launch; creates it if -dg matches", "");
    let runtime_dir = util::arg_parser::arg_string(&mut parser, "--runtime-dir", "", "Override runtime library root (lib/<abi> layout)", "");
    let print_version = util::arg_parser::arg_flag(&mut parser, "--version", "-v", "Print version info");
    let smoke = util::arg_parser::arg_bool(&mut parser, "-smoke", "", "Smoke mode: create the window, hold it 6s, exit (no game files needed)", false);
    let window_backend = util::arg_parser::arg_string(&mut parser, "--window-backend", "-wb", "Window backend: eglut (default) or glfw (mac-backend test hatch, Linux only)", "eglut");
    let software_rendering = util::arg_parser::arg_flag(
        &mut parser,
        "--software-rendering",
        "-sw",
        "Force CPU-only software OpenGL rendering (llvmpipe on Linux, Apple Software Renderer on macOS)",
    );
    let mods = util::arg_parser::arg_string(&mut parser, "--mods", "-m", "Additional directories to load mods from split by ','", "");

    let had_help_flag = args.iter().any(|a| a == "-h" || a == "--help");

    if !parser.parse(&args) {
        if had_help_flag {
            cli::print_commands();
            std::process::exit(0);
        }
        if !had_help_flag {
            if args.len() <= 1 {
                eprintln!("Error: --game-dir (-dg) or --instance (-i) is required");
                parser.print_help();
                cli::print_commands();
            }
            std::process::exit(1);
        }
        std::process::exit(0);
    }

    if print_version.get() {
        println!("mcpelauncher-client-rust {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    let explicit_dg = game_dir.get();
    let explicit_dd = data_dir.get();
    let explicit_dc = cache_dir.get();
    let instance_name = instance.get();
    let mut runtime_override = runtime_dir.get();
    // smoke mode never touches game files
    if explicit_dg.is_empty() && instance_name.is_empty() && !smoke.get() {
        eprintln!("Error: --game-dir (-dg) or --instance (-i) is required");
        parser.print_help();
        cli::print_commands();
        std::process::exit(1);
    }

    log::info!("mcpelauncher-client: starting");

    // Resolve the instance/profile (if any) into concrete game/data/cache dirs.
    // Legacy -dg/-dd/-dc launches behave exactly as before.
    let mut active_instance: Option<instances::Instance> = None;
    let mut game_dir_resolved = explicit_dg.clone();
    // With -i, -dd is the launcher data root (instances/<name>/...), not a direct
    // game data dir override; the instance's data dir is filled in below.
    let mut data_dir_resolved = if instance_name.is_empty() {
        explicit_dd.clone()
    } else {
        String::new()
    };
    let mut cache_dir_resolved = explicit_dc.clone();
    let base_data_dir = if !explicit_dd.is_empty() {
        std::path::PathBuf::from(&explicit_dd)
    } else {
        std::path::PathBuf::from(crate::path_helper::get_primary_data_directory())
    };

    if !instance_name.is_empty() {
        instances::validate_name(&instance_name).unwrap_or_else(|e| {
            eprintln!("Error: {e}");
            std::process::exit(1);
        });
        let existing = instances::exists(&base_data_dir, &instance_name);
        let inst = if existing {
            match instances::load(&base_data_dir, &instance_name) {
                Ok(inst) => inst,
                Err(e) => {
                    eprintln!("Error: {e}");
                    std::process::exit(1);
                }
            }
        } else {
            // Auto-create the instance from -dg when given, otherwise from the
            // matching installed version name.
            let source = if !explicit_dg.is_empty() {
                Some(std::path::PathBuf::from(&explicit_dg))
            } else {
                let cand = versions::default_extracted_root().join(&instance_name);
                if cand.is_dir() {
                    Some(cand)
                } else {
                    None
                }
            };
            let Some(source) = source else {
                eprintln!(
                    "Error: instance '{instance_name}' does not exist and no matching extracted version was found.\n\
                     Create it with `client instance create {instance_name} --from <dir|version>`,\n\
                     or launch with `client -i {instance_name} -dg <extracted-dir>` to create it now."
                );
                std::process::exit(1);
            };
            match instances::create_from_game_dir(
                &base_data_dir,
                &instance_name,
                &source,
                None,
                false,
            ) {
                Ok(inst) => {
                    log::info!(
                        "instance '{}' created (version {}, game {})",
                        inst.name,
                        inst.version,
                        inst.game_dir
                    );
                    inst
                }
                Err(e) => {
                    eprintln!("Error: failed to create instance '{instance_name}': {e}");
                    std::process::exit(1);
                }
            }
        };

        // -dg overrides the stored game dir and refreshes metadata.
        let inst = if !explicit_dg.is_empty()
            && std::path::PathBuf::from(&inst.game_dir)
                != std::path::PathBuf::from(&explicit_dg)
        {
            match instances::create_from_game_dir(
                &base_data_dir,
                &instance_name,
                std::path::Path::new(&explicit_dg),
                None,
                true,
            ) {
                Ok(updated) => updated,
                Err(e) => {
                    eprintln!("Error: failed to update instance '{instance_name}': {e}");
                    std::process::exit(1);
                }
            }
        } else {
            inst
        };

        let game_path = instances::resolve_game_dir(&inst, None);
        if !game_path.is_dir() && !smoke.get() {
            eprintln!(
                "Error: instance '{}' game directory is missing: {}",
                inst.name,
                game_path.display()
            );
            std::process::exit(1);
        }
        game_dir_resolved = game_path.to_string_lossy().into_owned();
        if data_dir_resolved.is_empty() {
            data_dir_resolved = instances::data_dir_for(&base_data_dir, &inst)
                .to_string_lossy()
                .into_owned();
        }
        if cache_dir_resolved.is_empty() {
            cache_dir_resolved = instances::cache_dir_for(&base_data_dir, &inst)
                .to_string_lossy()
                .into_owned();
        }
        if runtime_override.is_empty() {
            if let Some(rt) = &inst.runtime_dir {
                runtime_override = rt.clone();
            }
        }
        log::info!(
            "instance '{}': version {}, game dir {}, data dir {}, cache dir {}",
            inst.name,
            inst.version,
            game_dir_resolved,
            data_dir_resolved,
            cache_dir_resolved
        );
        active_instance = Some(inst);
    }

    let minecraft_dir = game_dir_resolved;
    if minecraft_dir.is_empty() && !smoke.get() {
        eprintln!("Error: --game-dir (-dg) or --instance (-i) is required");
        parser.print_help();
        cli::print_commands();
        std::process::exit(1);
    }
    let data_dir_str = data_dir_resolved;
    let cache_dir_str = cache_dir_resolved;
    if !data_dir_str.is_empty() {
        let _ = std::fs::create_dir_all(&data_dir_str);
    }
    if !cache_dir_str.is_empty() {
        let _ = std::fs::create_dir_all(&cache_dir_str);
    }

    // CPU-only software rendering must be requested before EGL/NSGL/NSOpenGL
    // initialize their renderer. On Linux Mesa reads LIBGL_ALWAYS_SOFTWARE and
    // GALLIUM_DRIVER; on macOS the patched GLFW/NSGL reads the internal env
    // signal and selects kCGLRendererGenericFloatID.
    if software_rendering.get() {
        #[cfg(target_os = "linux")]
        {
            std::env::set_var("LIBGL_ALWAYS_SOFTWARE", "1");
            std::env::set_var("GALLIUM_DRIVER", "llvmpipe");
        }
        std::env::set_var("MCPELAUNCHER_SOFTWARE_GL", "1");
        log::info!("software rendering requested: forcing CPU-only OpenGL");
    }

    // Window backend selection (Linux only; macOS is always GLFW).
    // Must happen before any window is created.
    #[cfg(not(target_os = "macos"))]
    {
        let wb = window_backend.get().to_lowercase();
        if wb == "glfw" {
            crate::game_window::set_use_glfw(true);
            log::info!("window backend: glfw (mac-backend test hatch)");
        } else {
            if wb != "eglut" {
                log::warn!("unknown --window-backend '{wb}', falling back to eglut");
            }
            log::info!("window backend: eglut (default)");
        }
    }
    #[cfg(target_os = "macos")]
    let _ = window_backend.get();

    // Detect the game's manifest version (for instance metadata / version API /
    // version-specific runtime selection) before starting the game.
    let manifest_info = if smoke.get() {
        None
    } else {
        versions::detect_installed_version(std::path::Path::new(&minecraft_dir))
    };

    perf::span("paths_version", || {
        startup::setup_paths(
            Some(&minecraft_dir),
            if data_dir_str.is_empty() { None } else { Some(&data_dir_str) },
            if cache_dir_str.is_empty() { None } else { Some(&cache_dir_str) },
        );
        if let Some(info) = &manifest_info {
            log::info!(
                "game manifest: {} (version code {}, package {})",
                info.version_name,
                info.version_code,
                info.package
            );
            startup::init_version(
                if info.package.is_empty() {
                    "com.mojang.minecraftpe"
                } else {
                    &info.package
                },
                info.version_code,
            );
        } else {
            startup::init_version("com.mojang.minecraftpe", 0);
        }
    });

    // Select runtime libraries for this game version/arch (per-version overlay
    // then generic root; prepended to the path_helper search path).
    perf::span("runtime_select", || {
        let mut version_keys: Vec<String> = Vec::new();
        if let Some(inst) = &active_instance {
            if !inst.version.is_empty() {
                version_keys.push(inst.version.clone());
            }
            if !inst.manifest_version.is_empty() {
                version_keys.push(inst.manifest_version.clone());
            }
        }
        if let Some(info) = &manifest_info {
            if !info.version_name.is_empty() && !version_keys.contains(&info.version_name) {
                version_keys.push(info.version_name.clone());
            }
        }
        if let Some(name) = std::path::Path::new(&minecraft_dir).file_name() {
            let name = name.to_string_lossy().into_owned();
            if !name.is_empty() && !version_keys.contains(&name) {
                version_keys.push(name);
            }
        }
        let version_refs: Vec<&str> = version_keys.iter().map(String::as_str).collect();
        let _ = startup::setup_runtime(
            &minecraft_dir,
            &version_refs,
            if runtime_override.is_empty() {
                None
            } else {
                Some(&runtime_override)
            },
        );
    });

    // Persist last-played timestamp for the active instance.
    if let Some(inst) = active_instance.as_mut() {
        if let Err(e) = instances::touch_last_played(&base_data_dir, inst) {
            log::warn!("instances: failed to update '{}': {e}", inst.name);
        }
    }

    // Load launcher settings (<data dir>/mcpelauncher-client-settings.txt) —
    // port of C++ Settings::load() (main.cpp:290). Must happen before the
    // window is created so fullscreen/vsync/HUD anchors apply.
    perf::span("settings_load", || crate::settings::load());

    // Set up filesystem rewrite rules (matching C++ client behavior).
    // Redirects Minecraft's Android data paths to the real data dir
    // so cache files (~2GB) land in XDG dirs, not the working directory.
    let data_dir_real = unsafe {
        let ptr = path_helper::path_helper_get_primary_data_directory();
        if ptr.is_null() { String::new() } else { CStr::from_ptr(ptr).to_string_lossy().into_owned() }
    };
    if !data_dir_real.is_empty() {
        // chdir to data dir so the game's relative paths (minecraftpe/, xal/, games/)
        // resolve to the data directory instead of the working directory.
        if let Err(e) = std::env::set_current_dir(&data_dir_real) {
            log::warn!("mcpelauncher-client: failed to chdir to data dir: {}", e);
        }
        let assets_root = format!("{}/assets/", minecraft_dir.trim_end_matches('/'));
        let mut rules: Vec<(String, String)> = Vec::new();
        // macOS has no Linux /sys or /proc. XNNPACK/cpuinfo aborts if it
        // cannot parse the CPU lists (and V8/XNNPACK read cpuinfo features),
        // so expose a tiny synthetic tree rooted in the data dir.
        #[cfg(target_os = "macos")]
        {
            let root = std::path::Path::new(&data_dir_real).join(".macos-sysfs");
            let cpu_root = root.join("sys/devices/system/cpu");
            let files: &[(&str, &str)] = &[
                ("possible", "0\n"),
                ("present", "0\n"),
                ("kernel_max", "0\n"),
                ("cpu0/topology/core_id", "0\n"),
                ("cpu0/topology/physical_package_id", "0\n"),
                ("cpu0/topology/core_siblings_list", "0\n"),
                ("cpu0/topology/thread_siblings_list", "0\n"),
                ("cpu0/cpufreq/cpuinfo_max_freq", "2400000\n"),
                ("cpu0/cpufreq/cpuinfo_min_freq", "600000\n"),
                ("cpu0/tsc_freq_khz", "2400000\n"),
            ];
            for (rel, content) in files {
                let p = cpu_root.join(rel);
                if let Some(parent) = p.parent() {
                    let _ = std::fs::create_dir_all(parent);
                }
                let _ = std::fs::write(&p, content);
            }
            let cpuinfo = root.join("proc/cpuinfo");
            if let Some(parent) = cpuinfo.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::write(
                &cpuinfo,
                "processor\t: 0\nBogoMIPS\t: 48.00\nFeatures\t: fp asimd\nCPU implementer\t: 0x61\nCPU architecture: 8\nCPU variant\t: 0x0\nCPU part\t: 0x023\nCPU revision\t: 0\n",
            );
            rules.push((
                "/sys/devices/system/cpu/".to_string(),
                format!("{}/", cpu_root.display()),
            ));
            rules.push((
                "/proc/cpuinfo".to_string(),
                cpuinfo.display().to_string(),
            ));
        }
        rules.extend([
            ("/data/data/com.mojang.minecraftpe".to_string(), data_dir_real.clone()),
            ("/data/data".to_string(), data_dir_real.clone()),
            // C++ parity: vanilla_music and other relative reads resolve under
            // the game's assets directory.
            (".".to_string(), assets_root),
        ]);
        libc_shim::path_rewrite::set_rules(&rules);
        log::info!("mcpelauncher-client: chdir to data dir: {}", data_dir_real);
    }

    // Get libc symbols from the Rust libc-shim crate
    let libc_syms = perf::span("libc_shim", || startup::get_libc_symbols());
    log::info!("mcpelauncher-client: {} libc symbols registered (Rust libc-shim)", libc_syms.len());

    if !libc_syms.is_empty() {
        perf::span("linker_register_libc", || linker::load_library("libc.so", &libc_syms));
    }

    // Load core libraries (loads libm, libz, etc. via C++ linker)
    perf::span("core_libs", || {
        if smoke.get() {
            startup::load_core_libraries_smoke();
            log::info!("mcpelauncher-client: smoke core libraries loaded successfully");
        } else {
            match startup::load_core_libraries(&minecraft_dir) {
                Ok(()) => log::info!("mcpelauncher-client: core libraries loaded successfully"),
                Err(code) => log::error!("mcpelauncher-client: failed to load core libraries (code={})", code),
            }
        }
    });

    // Set up android hooks (FakeLooper, FakeAssetManager, FakeInputQueue, FakeWindow,
    // CorePatches) — MUST happen before loading the game library so its relocations
    // resolve to real implementations.
    perf::span("android_hooks", || startup::setup_android_hooks());
    log::info!("mcpelauncher-client: android hooks registered successfully");

    // Smoke needs only the window — keep it sequential and skip game load.
    let mod_dirs = startup::split_mod_dirs(&mods.get());
    if smoke.get() {
        perf::span("eglut_window", || startup::create_window_and_setup_graphics());
        log::info!("mcpelauncher-client: window created and GLES2 symbols registered");
        const SMOKE_SECS: u64 = 6;
        log::info!("SMOKE: holding window open for {}s", SMOKE_SECS);
        let start = std::time::Instant::now();
        // macOS: capture the rendered smoke frame once, after the window has
        // had a moment to map, so CI can publish a real screenshot artifact.
        #[cfg(target_os = "macos")]
        let smoke_png = std::env::var("MCPELAUNCHER_SMOKE_SCREENSHOT")
            .unwrap_or_else(|_| "smoke.png".to_string());
        #[cfg(target_os = "macos")]
        let mut shot_saved = false;
        while start.elapsed().as_secs() < SMOKE_SECS {
            unsafe { crate::game_window::fake_looper_window_poll_events(std::ptr::null_mut()) };
            #[cfg(target_os = "macos")]
            {
                crate::game_window::smoke_frame(1.0, 0.0, 0.0);
                if !shot_saved && start.elapsed().as_millis() >= 500 {
                    shot_saved = true;
                    let ok = crate::game_window::smoke_screenshot(&smoke_png, 1.0, 0.0, 0.0);
                    log::info!("SMOKE: screenshot {} -> {}", smoke_png, ok);
                }
            }
            #[cfg(not(target_os = "macos"))]
            unsafe {
                crate::game_window::smoke_frame(1.0, 0.0, 0.0);
            }
            std::thread::sleep(std::time::Duration::from_millis(16));
        }
        log::info!("SMOKE: done");
        return;
    }

    // Create the Rust eglut window and register GLES2 symbols from real GL driver
    // (replaces the deleted C++ GameWindowManager path).
    perf::span("eglut_window", || startup::create_window_and_setup_graphics());
    log::info!("mcpelauncher-client: window created and GLES2 symbols registered");

    // Preinit pass: load mods that don't depend on libminecraftpe.so before
    // the game library (main.cpp:497). Extra dirs come from -m/--mods.
    perf::span("mods_preinit", || {
        if !mod_dirs.is_empty()
            || std::path::Path::new(&format!(
                "{}/mods/",
                startup::primary_data_dir()
            ))
            .exists()
        {
            startup::load_mods(true, &mod_dirs);
        }
    });

    // Repair the XAL token store before the game's auth stack reads it
    // (corrupt ECDSA key cache / stale webview-flow markers).
    perf::span("xal_sanitize", || crate::jni::xal_browser::sanitize_xal_store());

    // Try loading libminecraftpe.so
    log::info!("mcpelauncher-client: attempting to load libminecraftpe.so...");
    let game_handle = match perf::span("linker_load_game", || startup::load_minecraft()) {
        Ok(handle) => {
            log::info!("mcpelauncher-client: libminecraftpe.so loaded at {:p}", handle);
            handle
        }
        Err(()) => {
            log::error!("mcpelauncher-client: failed to load libminecraftpe.so");
            return;
        }
    };

    // Init pass: load the remaining mods now that the game symbols exist
    // (main.cpp:547).
    perf::span("mods_init", || startup::load_mods(false, &mod_dirs));

    // Set the game handle for the native symbol resolver
    unsafe { rust_bridge::jni_set_game_handle(game_handle) };

    // Resolve the game's Mouse::feed — pointer-locked relative motion is fed
    // directly into it (manifest SymbolsHelper::initSymbols + useDirectMouseInput).
    window_callbacks::init_mouse_feed(game_handle);

    // Create Rust JniSupport with libjnivm-sys VM and register all classes
    let rust_support = perf::span("jni_vm", || {
        log::info!("mcpelauncher-client: initializing Rust JNI VM...");
        let s = unsafe { jni_support::jni_support_new() };
        log::info!("mcpelauncher-client: Rust JNI VM created and classes registered");
        s
    });

    // Tell FakeLooper about the Rust JniSupport so it can forward the window
    startup::set_fake_looper_rust_jni_support(rust_support);

    // Register native methods from the game library
    perf::span("jni_natives", || {
        log::info!("mcpelauncher-client: registering native methods...");
        unsafe { jni_support::jni_support_register_natives(rust_support, Some(jni_resolve_symbol)) };
        log::info!("mcpelauncher-client: native methods registered");
    });

    // Create FakeAssetManager for game asset loading
    let assets_dir = format!("{}/assets", minecraft_dir);
    perf::span("asset_manager", || startup::create_and_set_global_asset_manager(&assets_dir));
    log::info!("mcpelauncher-client: FakeAssetManager created with root: {}", assets_dir);

    // Resolve game startup symbols. Modern versions use the GameActivity
    // native bootstrap: initializeNativeCode allocates the full GameActivity
    // struct (0x278 bytes in 26.52, including the embedded callbacks and text
    // input state), registers the GameActivity JNI methods and calls
    // GameActivity_onCreate internally. Calling GameActivity_onCreate on a
    // hand-sized Rust struct crashes 26.52 in GameActivity_setTextInputState
    // (activity+0x1a8 mutex falls outside the struct).
    let game_init = startup::dlsym(game_handle, "Java_com_google_androidgamesdk_GameActivity_initializeNativeCode");
    let stbi_load = startup::dlsym(game_handle, "stbi_load_from_memory");
    let stbi_free = startup::dlsym(game_handle, "stbi_image_free");

    // Start the game via Rust JniSupport (libjnivm-sys VM), mirroring the C++
    // launcher: startGame runs on a helper thread (the ThreadMover start
    // thread) while the TRUE main thread runs the game's first pthread via
    // fake_thread_mover_execute_main_thread below.
    // Raw game pointers cross into the helper thread as plain addresses.
    let rust_support_u = rust_support as usize;
    let game_create_u = game_init as usize;
    let stbi_load_u = stbi_load as usize;
    let stbi_free_u = stbi_free as usize;
    let game_thread = std::thread::spawn(move || {
        perf::span("game_start", || {
            log::info!("mcpelauncher-client: starting game via Rust JniSupport...");
            unsafe {
                fake_thread_mover_store_start_thread_id();
                jni_support::jni_support_start_game(rust_support_u as *mut _, std::ptr::null_mut(), game_create_u as *mut _, stbi_load_u as *mut _, stbi_free_u as *mut _);
            }
            log::info!("mcpelauncher-client: GameActivity_onCreate returned");
        });
        perf::span_ms("total_to_game_start", t_main.elapsed().as_millis());
    });
    // Detach: the helper lives until GameActivity_onCreate returns (readiness
    // signaled by the game thread running on main), then exits like C++.
    std::mem::forget(game_thread);

    // Run the captured game thread on the main thread; blocks until captured,
    // then runs it (never returns in practice).
    unsafe { fake_thread_mover_execute_main_thread() };
}
