//! Rust replacement for the deleted `mcpelauncher-gamewindow` C++ lib.
//!
//! Rust eglut owns the single X11/EGL window (`eglutCreateWindow`). The "window
//! token" handed to the game (doubling as its `ANativeWindow`/`GameWindow*` and
//! as the FakeEGL surface handle) is the eglut X11 window id. Every token-based
//! helper (`game_window_make_current`, `game_window_swap_buffers`, …) forwards to
//! the Rust eglut singleton — the token value itself is never dereferenced.

use std::ffi::{c_char, c_void, CString};

use crate::eglut::compat::{
    eglutCreateWindow, eglutGetWindowHandle, eglutInit, eglutInitAPIMask, eglutInitWindowSize,
    eglutInitX11ClassInstanceName, eglutScreenHeight, eglutScreenWidth,
};
use crate::eglut::mouse::eglutSetClipboardText;
use crate::eglut::window::{
    eglutGetWindowSize, eglutMakeCurrent, eglutShowWindow, eglutSwapBuffers,
};
use crate::eglut::event::eglutPollEvents;
use crate::eglut::state::EGLUT_OPENGL_ES2_BIT;
use crate::rust_bridge::fake_egl::{fake_egl_get_proc_address, fake_egl_install_library};

// ── window-backend selection (Linux only) ──
//
// `--window-backend glfw` routes every exported helper below to the GLFW
// backend (`crate::glfw_window`, the same file macOS ships) so the mac
// windowing/event code can be exercised visually under Xvfb+Mesa.
// Default is `eglut` — normal Linux behavior is untouched.
#[cfg(not(target_os = "macos"))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(not(target_os = "macos"))]
static USE_GLFW: AtomicBool = AtomicBool::new(false);
/// Enable the GLFW test-hatch backend. Called once from arg parsing,
/// before any window exists.
#[cfg(not(target_os = "macos"))]
pub fn set_use_glfw(v: bool) {
    USE_GLFW.store(v, Ordering::Relaxed);
}
#[cfg(not(target_os = "macos"))]
pub fn using_glfw() -> bool {
    USE_GLFW.load(Ordering::Relaxed)
}

/// The window token, i.e. the value the game treats as its ANativeWindow /
/// GameWindow*. This is the eglut X11 window id (stable, non-null once the
/// window exists). `mc_get_window_token` returns null before window creation so
/// `FakeLooper::prepare` falls back to `mc_create_default_window`.
fn window_token() -> *mut c_void {
    let xwin = unsafe { eglutGetWindowHandle() };
    xwin as usize as *mut c_void
}

/// Creates the eglut window (used by both the primary and fallback paths),
/// mirroring the old C++ `EGLUTWindowManager` ctor + `EGLUTWindow` ctor:
/// X11 class-instance name from `/proc/self/exe`, display init, then a window
/// sized to the screen with the GLES2 API mask. Returns the window token.
/// After this, eglut's `current_window` is populated so
/// `window_callbacks_register` can attach the Rust input trampolines.
unsafe fn create_window(title: &str) -> *mut c_void {
    let exe = std::fs::read_link("/proc/self/exe").unwrap_or_default();
    let class = exe
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("mcpelauncher")
        .to_string();
    let class_c = CString::new(class).unwrap();
    eglutInitX11ClassInstanceName(class_c.as_ptr());
    eglutInit(0, std::ptr::null_mut());
    let win_w = eglutScreenWidth();
    let win_h = eglutScreenHeight();
    eglutInitWindowSize(win_w, win_h);
    eglutInitAPIMask(EGLUT_OPENGL_ES2_BIT);
    let title = CString::new(title).unwrap();
    eglutCreateWindow(title.as_ptr());
    window_token()
}

// ============================================================
// Token / window helpers (previously C++ `GameWindow` method thunks)
// ============================================================

/// Returns the process-lifetime window token, or null if no window exists yet.
#[no_mangle]
pub unsafe extern "C" fn mc_get_window_token() -> *mut c_void {
    #[cfg(not(target_os = "macos"))]
    if using_glfw() {
        return crate::glfw_window::mc_get_window_token();
    }
    window_token()
}

/// Fallback path for `FakeLooper::prepare` when `mc_create_window_and_setup_graphics`
/// was not run: loads gamepad mappings, creates the eglut window, and installs
/// the FakeEGL GL overrides (mirrors the old C++ `mc_create_default_window`).
#[no_mangle]
pub unsafe extern "C" fn mc_create_default_window() -> *mut c_void {
    #[cfg(not(target_os = "macos"))]
    if using_glfw() {
        return crate::glfw_window::mc_create_default_window();
    }
    log::info!("Launcher: Loading gamepad mappings");
    crate::window_callbacks::window_callbacks_load_gamepad_mappings();
    log::info!("Launcher: Creating window");
    let token = create_window("Minecraft");
    fake_egl_setup_gl_overrides();
    token
}

#[no_mangle]
pub unsafe extern "C" fn mc_window_show(_w: *mut c_void) {
    #[cfg(not(target_os = "macos"))]
    if using_glfw() {
        crate::glfw_window::mc_window_show(_w);
        return;
    }
    eglutShowWindow();
}

#[no_mangle]
pub unsafe extern "C" fn fake_looper_window_poll_events(_w: *mut c_void) {
    #[cfg(not(target_os = "macos"))]
    if using_glfw() {
        crate::glfw_window::fake_looper_window_poll_events(_w);
        return;
    }
    eglutPollEvents();
}

/// C++ `GameWindow::startTextInput` was a no-op (base class default).
#[no_mangle]
pub unsafe extern "C" fn fake_looper_window_start_text_input(_w: *mut c_void) {
    #[cfg(not(target_os = "macos"))]
    if using_glfw() {
        crate::glfw_window::fake_looper_window_start_text_input(_w);
        return;
    }
}

/// C++ `GameWindow::stopTextInput` was a no-op (base class default).
#[no_mangle]
pub unsafe extern "C" fn fake_looper_window_stop_text_input(_w: *mut c_void) {
    #[cfg(not(target_os = "macos"))]
    if using_glfw() {
        crate::glfw_window::fake_looper_window_stop_text_input(_w);
        return;
    }
}

/// Upstream FakeEGL path: surface handle IS the window token. Binding/unbinding
/// goes through the Rust eglut singleton (`eglutMakeCurrent`, win < 0 unbinds).
#[no_mangle]
pub unsafe extern "C" fn game_window_make_current(_w: *mut c_void, active: i32) {
    #[cfg(not(target_os = "macos"))]
    if using_glfw() {
        crate::glfw_window::game_window_make_current(_w, active);
        return;
    }
    eglutMakeCurrent(if active != 0 { 1 } else { -1 });
}

#[no_mangle]
pub unsafe extern "C" fn game_window_swap_buffers(_w: *mut c_void) {
    #[cfg(not(target_os = "macos"))]
    if using_glfw() {
        crate::glfw_window::game_window_swap_buffers(_w);
        return;
    }
    eglutSwapBuffers();
}

#[no_mangle]
pub unsafe extern "C" fn game_window_get_size(_w: *mut c_void, out_w: *mut i32, out_h: *mut i32) {
    #[cfg(not(target_os = "macos"))]
    if using_glfw() {
        crate::glfw_window::game_window_get_size(_w, out_w, out_h);
        return;
    }
    eglutGetWindowSize(out_w, out_h);
}

/// Window-size accessor for the C++ `MainActivity::getScreenWidth/Height/…`
/// (replaces `window->getWindowSize`, `window` is now an opaque token).
#[no_mangle]
pub unsafe extern "C" fn mc_get_window_size(out_w: *mut i32, out_h: *mut i32) {
    #[cfg(not(target_os = "macos"))]
    if using_glfw() {
        crate::glfw_window::mc_get_window_size(out_w, out_h);
        return;
    }
    eglutGetWindowSize(out_w, out_h);
}

/// Clipboard setter for the C++ `MainActivity::setClipboard`
/// (replaces `window->setClipboardText`).
#[no_mangle]
pub unsafe extern "C" fn mc_set_clipboard_text(text: *const c_char) {
    #[cfg(not(target_os = "macos"))]
    if using_glfw() {
        crate::glfw_window::mc_set_clipboard_text(text);
        return;
    }
    if !text.is_null() {
        eglutSetClipboardText(text);
    }
}

/// Key remap for the C++ `MainActivity::getKeyFromKeyCode`. The old
/// `GameWindow::getKeyFromKeyCode` base default always returned 0 (the eglut
/// window never overrode it), so this stays a constant 0.
#[no_mangle]
pub extern "C" fn mc_get_key_from_key_code(_code: i32, _meta_state: i32) -> u32 {
    0
}

// ============================================================
// Window creation + GL setup (previously C++ `mc_create_window_and_setup_graphics`)
// ============================================================

/// Window-only phase — X11/EGL window + display, no linker work.
/// Used for parallel overlap with `linker_load_game` (P1.1). No `linker::` calls
/// here, so it doesn't contend on `linker::STATE` RwLock with the game thread.
pub unsafe fn mc_create_window_only() {
    log::info!("LAUNCHER: Creating window via eglut (Rust)");
    let _token = create_window("Minecraft");
    log::info!("LAUNCHER: Window created successfully");
}

/// Pre-window graphics setup — registers libEGL symbols and GLES stubs.
/// No window needed, must run **before** `load_minecraft` (BIND_NOW). No RwLock
/// contention with the parallel linker thread if called before the scope.
pub unsafe fn mc_setup_graphics_pre() {
    fake_egl_set_proc_addr_function(real_egl_get_proc_address());
    fake_egl_install_library();
    fake_egl_setup_gl_overrides();
    log::info!("LAUNCHER: FakeEGL pre-installed");
    crate::startup::mc_relocate_glesv2_symbols(Some(fake_egl_get_proc_address));
    log::info!("LAUNCHER: GLES relocate done");
}
/// Post-window phase — saves EGL display/config from the newly-created window.
pub unsafe fn mc_setup_graphics_post() {
    fake_egl_save_current_window_handle();
    fake_egl_save_native_window(eglutGetWindowHandle());
    log::info!("LAUNCHER: FakeEGL window handles saved");
}
/// Graphics-only phase — seeds FakeEGL and relocates GLESv2 symbols.
/// Must run after the window exists (`STATE.egl_dpy`/`current_window` populated)
/// and after `XInitThreads`. Does `linker::` work, so run outside the parallel
/// window||linker scope to avoid RwLock contention (game thread holds STATE
/// for 90ms during `load_minecraft`).
pub unsafe fn mc_setup_graphics_only() {
    mc_setup_graphics_pre();
    mc_setup_graphics_post();
    log::info!("LAUNCHER: FakeEGL installed");
}

/// Rust `capi.cpp/jni_bridge_stub.cpp mc_create_window_and_setup_graphics`.
/// Creates the eglut window, then seeds FakeEGL (proc-addr, EGL library install,
/// GL overrides, saved window/display/context, release) and relocates the real
/// GLES2 symbols into the Rust linker.
#[no_mangle]
pub unsafe extern "C" fn mc_create_window_and_setup_graphics() {
    #[cfg(not(target_os = "macos"))]
    if using_glfw() {
        // GLFW manages its own X connection; XInitThreads is an eglut/Mesa
        // requirement and must not run on this path.
        crate::glfw_window::mc_create_window_and_setup_graphics();
        return;
    }
    // XInitThreads is required by Mesa EGL for multi-threaded X access.
    x11::xlib::XInitThreads();
    log::info!("LAUNCHER: XInitThreads() called successfully");
    mc_create_window_only();
    mc_setup_graphics_only();
}

/// Smoke helper: paint one solid frame. eglut path is a no-op (the window
/// being mapped open is the existing proof); the GLFW path clears to a
/// solid color, reads back the center pixel, and swaps. The readback is
/// logged ~1/s as definitive pixel proof — screenshots can't capture
/// headless/Xwayland roots, but glReadPixels sees the real framebuffer.
#[cfg(not(target_os = "macos"))]
pub unsafe fn smoke_frame(r: f32, g: f32, b: f32) {
    if using_glfw() {
        static COUNT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = COUNT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        match crate::glfw_window::smoke_frame_readback(r, g, b) {
            Some((rr, gg, bb)) if n % 60 == 0 => {
                log::info!("SMOKE-GLFW: center pixel = ({rr},{gg},{bb})")
            }
            None if n == 0 => log::warn!("SMOKE-GLFW: readback unavailable"),
            _ => {}
        }
    }
}

/// Resolves the real libEGL `eglGetProcAddress` (the old C++
/// `GameWindowManager::getProcAddrFunc` returned the same libEGL symbol). This
/// must NOT be the FakeEGL wrapper — the wrapper locks `HOST_PROC_OVERRIDES`,
/// which `fake_egl_setup_gl_overrides` already holds while resolving symbols
/// through this function, so passing the wrapper self-deadlocks.
unsafe fn real_egl_get_proc_address() -> *mut c_void {
    let libegl = libc::dlopen(
        c"libEGL.so".as_ptr() as *const libc::c_char,
        libc::RTLD_LAZY | libc::RTLD_LOCAL,
    );
    if libegl.is_null() {
        log::warn!("LAUNCHER: libEGL.so not loadable; eglGetProcAddress resolver = null");
        return std::ptr::null_mut();
    }
    let addr = libc::dlsym(libegl, c"eglGetProcAddress".as_ptr() as *const libc::c_char);
    log::info!("LAUNCHER: real eglGetProcAddress = {:p}", addr);
    addr
}

// ============================================================
// FakeEGL Rust externs called from this module
// ============================================================

extern "C" {
    fn fake_egl_set_proc_addr_function(fn_ptr: *mut c_void);
    fn fake_egl_setup_gl_overrides();
    fn fake_egl_save_current_window_handle();
    fn fake_egl_save_native_window(window: u64);
    fn fake_egl_release_context();
}
