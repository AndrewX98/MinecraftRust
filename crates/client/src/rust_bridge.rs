use std::collections::HashMap;
use std::ffi::{c_char, c_int, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicPtr, Ordering};
use std::sync::{LazyLock, Mutex};

// === FakeWindow: ANativeWindow_getWidth/Height ===

static WINDOW_WIDTH: AtomicI32 = AtomicI32::new(1600);
static WINDOW_HEIGHT: AtomicI32 = AtomicI32::new(1200);
static MENUBAR_SIZE: AtomicI32 = AtomicI32::new(0);

#[no_mangle]
pub extern "C" fn fake_window_set_size(width: i32, height: i32) {
    WINDOW_WIDTH.store(width, Ordering::SeqCst);
    WINDOW_HEIGHT.store(height, Ordering::SeqCst);
}

#[no_mangle]
pub extern "C" fn fake_window_set_menubar_size(size: i32) {
    MENUBAR_SIZE.store(size, Ordering::SeqCst);
}

#[no_mangle]
pub unsafe extern "C" fn fake_anativewindow_getwidth(_window: *mut std::ffi::c_void) -> i32 {
    WINDOW_WIDTH.load(Ordering::SeqCst)
}

#[no_mangle]
pub unsafe extern "C" fn fake_anativewindow_getheight(_window: *mut std::ffi::c_void) -> i32 {
    (WINDOW_HEIGHT.load(Ordering::SeqCst) - MENUBAR_SIZE.load(Ordering::SeqCst)).max(1)
}

// === FakeSwappyGL: hook stubs ===

#[repr(C)]
pub struct McpelauncherHook {
    pub name: *const std::ffi::c_char,
    pub value: *mut std::ffi::c_void,
}

#[no_mangle]
pub unsafe extern "C" fn fake_swappygl_fill_hooks(
    hooks: *mut McpelauncherHook,
    count: usize,
) {
    let hooks_data = [
        (b"SwappyGL_init\0" as &[u8], stubs::swappygl_init as *mut _),
        (b"SwappyGL_destroy\0" as &[u8], stubs::swappygl_destroy as *mut _),
        (b"SwappyGL_getFenceTimeoutNS\0" as &[u8], stubs::swappygl_get_fence_timeout as *mut _),
        (b"SwappyGL_getRefreshPeriodNanos\0" as &[u8], stubs::swappygl_get_refresh_period as *mut _),
        (b"SwappyGL_getSupportedRefreshPeriodsNS\0" as &[u8], stubs::swappygl_noop_void as *mut _),
        (b"SwappyGL_getSwapIntervalNS\0" as &[u8], stubs::swappygl_noop_void as *mut _),
        (b"SwappyGL_getUseAffinity\0" as &[u8], stubs::swappygl_noop_void as *mut _),
        (b"SwappyGL_isEnabled\0" as &[u8], stubs::swappygl_is_enabled as *mut _),
        (b"SwappyGL_setBufferStuffingFixWait\0" as &[u8], stubs::swappygl_noop as *mut _),
        (b"SwappyGL_setFenceTimeoutNS\0" as &[u8], stubs::swappygl_noop as *mut _),
        (b"SwappyGL_setSwapIntervalNS\0" as &[u8], stubs::swappygl_noop as *mut _),
        (b"SwappyGL_setUseAffinity\0" as &[u8], stubs::swappygl_noop as *mut _),
        (b"SwappyGL_setWindow\0" as &[u8], stubs::swappygl_set_window as *mut _),
        (b"SwappyGL_enableFramePacing\0" as &[u8], stubs::swappygl_noop as *mut _),
        (b"SwappyGL_swap\0" as &[u8], stubs::swappygl_swap as *mut _),
    ];
    let dst = std::slice::from_raw_parts_mut(hooks, count);
    for (i, (name_bytes, value)) in hooks_data.iter().enumerate().take(count) {
        dst[i].name = name_bytes.as_ptr() as *const std::ffi::c_char;
        dst[i].value = *value;
    }
}

mod stubs {
    pub extern "C" fn swappygl_init() -> bool {
        true
    }
    pub extern "C" fn swappygl_destroy() {}
    pub extern "C" fn swappygl_get_fence_timeout() -> u64 {
        0
    }
    pub extern "C" fn swappygl_get_refresh_period() -> u64 {
        0
    }
    pub extern "C" fn swappygl_noop_void() {}
    pub extern "C" fn swappygl_noop() {}
    pub extern "C" fn swappygl_is_enabled() -> bool {
        true
    }
    pub extern "C" fn swappygl_set_window() -> bool {
        true
    }
    pub extern "C" fn swappygl_swap(
        display: *mut std::ffi::c_void,
        surface: *mut std::ffi::c_void,
    ) -> bool {
        unsafe { super::fake_egl::fake_egl_swap_buffers(display, surface) != 0 }
    }
}

// === ThreadMover ===

static START_THREAD_STORED: AtomicBool = AtomicBool::new(false);

#[no_mangle]
pub extern "C" fn fake_thread_mover_store_start_thread_id() {
    // Arm game-thread capture in the libc shim. Must run on the helper
    // thread that calls GameActivity_onCreate (mirrors C++
    // ThreadMover::storeStartThreadId, called at startThread begin).
    libc_shim::pthreads::thread_mover_arm();
}

#[no_mangle]
pub extern "C" fn fake_thread_mover_execute_main_thread() {
    // Run the captured game thread on the true main thread (mirrors C++
    // ThreadMover::executeMainThread). Blocks until the start thread spawns
    // it. Parks forever afterwards as a backstop (the game thread never
    // returns in practice).
    let (f_ptr, arg) = libc_shim::pthreads::thread_mover_take_captured();
    let f: unsafe extern "C" fn(*mut c_void) -> *mut c_void =
        unsafe { std::mem::transmute(f_ptr) };
    unsafe { f(arg as *mut c_void) };
    let (_tx, rx) = std::sync::mpsc::channel::<()>();
    Box::leak(Box::new(_tx));
    let _ = rx.recv();
}

// === GLCorePatch: desktop GL compatibility shim ===

/// Whether the game binary has been patched to force desktop GL mode.
static GL_CORE_ENABLED: AtomicBool = AtomicBool::new(false);

/// Original GL function pointers
static GL_GEN_VERTEX_ARRAYS: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static GL_BIND_VERTEX_ARRAY: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static GL_SHADER_SOURCE_ORIG: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static GL_LINK_PROGRAM_ORIG: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static GL_USE_PROGRAM_ORIG: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static GL_BIND_BUFFER_ORIG: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static REAL_GL_COMPILE_SHADER: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static REAL_GL_GET_SHADER_IV: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
static REAL_GL_GET_SHADER_INFO_LOG: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// Last source passed to glShaderSource for each shader id (for compile-failure diagnostics).
static SHADER_SOURCES: LazyLock<Mutex<HashMap<u32, String>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// Program → VAO mapping
static VAO_MAP: LazyLock<Mutex<HashMap<u32, u32>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
/// Track bound buffers: [(GL_ARRAY_BUFFER, handle), (GL_ELEMENT_ARRAY_BUFFER, handle)]
static GL_TRACKED_BUFFERS: Mutex<[(i32, u32); 2]> = Mutex::new([(0x8892, 0), (0x8893, 0)]);

/// macOS has no GLES drivers: the game must run its desktop-GL core-profile
/// path (upstream gl_core_patch.cpp `mustUseDesktopGL()` returns true there).
#[cfg(target_os = "macos")]
#[no_mangle]
pub extern "C" fn mc_glcorepatch_must_use_desktop_gl() -> bool {
    true
}

#[cfg(not(target_os = "macos"))]
#[no_mangle]
pub extern "C" fn mc_glcorepatch_must_use_desktop_gl() -> bool {
    false
}

/// Called to patch the game binary's `gl::supportsImmediateMode()`.
/// No Rust caller yet (the old C++ main.cpp that invoked it is gone).
#[no_mangle]
pub extern "C" fn mc_glcorepatch_install(_handle: *mut c_void) {
    GL_CORE_ENABLED.store(true, Ordering::SeqCst);
}

/// Install GL overrides for core-profile compatibility.
/// Only active if `mc_glcorepatch_install` was called first.
///
/// `resolver`: callback to resolve GL function names to function pointers.
/// `add_override`: callback to register `(name, fn_ptr)` into the host override map.
#[no_mangle]
pub unsafe extern "C" fn mc_glcorepatch_install_gl(
    resolver: extern "C" fn(*const c_char) -> *mut c_void,
    add_override: unsafe extern "C" fn(*const c_char, *mut c_void),
) {
    // No Rust caller invokes mc_glcorepatch_install anymore; auto-enable when
    // running on desktop GL (macOS) so shader/VAO overrides engage.
    if !GL_CORE_ENABLED.load(Ordering::SeqCst) && mc_glcorepatch_must_use_desktop_gl() {
        mc_glcorepatch_install(std::ptr::null_mut());
    }
    if !GL_CORE_ENABLED.load(Ordering::SeqCst) {
        return;
    }

    GL_GEN_VERTEX_ARRAYS.store(resolver(c"glGenVertexArrays".as_ptr()), Ordering::SeqCst);
    GL_BIND_VERTEX_ARRAY.store(resolver(c"glBindVertexArray".as_ptr()), Ordering::SeqCst);
    GL_SHADER_SOURCE_ORIG.store(resolver(c"glShaderSource".as_ptr()), Ordering::SeqCst);
    GL_LINK_PROGRAM_ORIG.store(resolver(c"glLinkProgram".as_ptr()), Ordering::SeqCst);
    GL_USE_PROGRAM_ORIG.store(resolver(c"glUseProgram".as_ptr()), Ordering::SeqCst);
    GL_BIND_BUFFER_ORIG.store(resolver(c"glBindBuffer".as_ptr()), Ordering::SeqCst);

    REAL_GL_COMPILE_SHADER.store(resolver(c"glCompileShader".as_ptr()), Ordering::SeqCst);
    REAL_GL_GET_SHADER_IV.store(resolver(c"glGetShaderiv".as_ptr()), Ordering::SeqCst);
    REAL_GL_GET_SHADER_INFO_LOG.store(resolver(c"glGetShaderInfoLog".as_ptr()), Ordering::SeqCst);

    add_override(c"glShaderSource".as_ptr(), mc_glcorepatch_gl_shader_source as *mut c_void);
    add_override(c"glLinkProgram".as_ptr(), mc_glcorepatch_gl_link_program as *mut c_void);
    add_override(c"glUseProgram".as_ptr(), mc_glcorepatch_gl_use_program as *mut c_void);
    add_override(c"glBindBuffer".as_ptr(), mc_glcorepatch_gl_bind_buffer as *mut c_void);
    if !REAL_GL_COMPILE_SHADER.load(Ordering::SeqCst).is_null() {
        add_override(c"glCompileShader".as_ptr(), debug_gl_compile_shader as *mut c_void);
    }
}

/// Static C string for the desktop GL version string.
static VERSION_410: &[u8] = b"#version 410\n\0";

#[no_mangle]
pub unsafe extern "C" fn mc_glcorepatch_gl_shader_source(
    shader: u32,
    count: u32,
    string: *mut *const c_char,
    length: *mut c_int,
) {
    let orig: extern "C" fn(u32, u32, *mut *const c_char, *mut c_int) =
        std::mem::transmute(GL_SHADER_SOURCE_ORIG.load(Ordering::SeqCst));

    if string.is_null() || count == 0 {
        orig(shader, count, string, length);
        return;
    }

    // Reassemble the source strings submitted by the game. GLES shaders are
    // compiled for desktop GL by replacing the `#version 300 es` directive.
    let mut src: Vec<u8> = Vec::new();
    for i in 0..count as usize {
        let sp = *string.add(i);
        if sp.is_null() {
            continue;
        }
        let bytes = if length.is_null() {
            CStr::from_ptr(sp).to_bytes()
        } else {
            let l = *length.add(i);
            if l < 0 {
                CStr::from_ptr(sp).to_bytes()
            } else {
                std::slice::from_raw_parts(sp as *const u8, l as usize)
            }
        };
        src.extend_from_slice(bytes);
    }

    // Replace leading GLSL ES version directive (allow whitespace / BOM).
    let text = String::from_utf8_lossy(&src);
    let trimmed_start = text.trim_start_matches([' ', '\t', '\r', '\n', '\u{feff}']);
    let rewritten: String = if let Some(rest) = trimmed_start.strip_prefix("#version 300 es") {
        format!("{}{}{}", &text[..text.len() - trimmed_start.len()], "#version 410", rest)
    } else if let Some(rest) = trimmed_start.strip_prefix("#version 310 es") {
        format!("{}{}{}", &text[..text.len() - trimmed_start.len()], "#version 410", rest)
    } else if let Some(rest) = trimmed_start.strip_prefix("#version 320 es") {
        format!("{}{}{}", &text[..text.len() - trimmed_start.len()], "#version 410", rest)
    } else {
        text.into_owned()
    };

    let mut buf = rewritten.into_bytes();
    buf.push(0);
    let src_len = (buf.len() - 1) as c_int;
    let mut ptr = buf.as_ptr() as *const c_char;
    let mut len = src_len;
    orig(shader, 1, &mut ptr, &mut len);

    // Record the exact source we submitted so compile failures can be logged.
    if let Ok(mut m) = SHADER_SOURCES.lock() {
        m.insert(shader, String::from_utf8_lossy(&buf[..src_len as usize]).into_owned());
    }
}

#[no_mangle]
pub unsafe extern "C" fn debug_gl_compile_shader(shader: u32) {
    let orig: extern "C" fn(u32) =
        std::mem::transmute(REAL_GL_COMPILE_SHADER.load(Ordering::SeqCst));
    orig(shader);

    let get_iv_ptr = REAL_GL_GET_SHADER_IV.load(Ordering::SeqCst);
    let info_ptr = REAL_GL_GET_SHADER_INFO_LOG.load(Ordering::SeqCst);
    if get_iv_ptr.is_null() || info_ptr.is_null() {
        return;
    }
    let get_iv: extern "C" fn(u32, u32, *mut i32) = std::mem::transmute(get_iv_ptr);
    let mut status: i32 = 0;
    get_iv(shader, 0x8B81, &mut status); // GL_COMPILE_STATUS
    if status == 0 {
        let mut len: i32 = 0;
        get_iv(shader, 0x8B84, &mut len); // GL_INFO_LOG_LENGTH
        let mut buf = vec![0u8; (len.max(1) as usize).min(16384)];
        let get_log: extern "C" fn(u32, i32, *mut i32, *mut u8) = std::mem::transmute(info_ptr);
        get_log(shader, buf.len() as i32, std::ptr::null_mut(), buf.as_mut_ptr());
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        let msg = String::from_utf8_lossy(&buf[..end]);
        let src = SHADER_SOURCES
            .lock()
            .ok()
            .and_then(|m| m.get(&shader).cloned())
            .unwrap_or_default();
        log::error!(
            "[GL] SHADER COMPILE FAILED id={} info={:?}\n--- source ({} bytes) ---\n{}\n--- end ---",
            shader,
            msg,
            src.len(),
            src
        );
    }
}

#[no_mangle]
pub unsafe extern "C" fn mc_glcorepatch_gl_link_program(program: u32) {
    let orig: extern "C" fn(u32) = std::mem::transmute(GL_LINK_PROGRAM_ORIG.load(Ordering::SeqCst));
    orig(program);

    let gen: extern "C" fn(c_int, *mut u32) =
        std::mem::transmute(GL_GEN_VERTEX_ARRAYS.load(Ordering::SeqCst));
    let bind: extern "C" fn(u32) =
        std::mem::transmute(GL_BIND_VERTEX_ARRAY.load(Ordering::SeqCst));

    let mut vertex_arr: u32 = 0;
    gen(1, &mut vertex_arr);
    bind(vertex_arr);
    VAO_MAP.lock().unwrap().insert(program, vertex_arr);
}

#[no_mangle]
pub unsafe extern "C" fn mc_glcorepatch_gl_use_program(program: u32) {
    let orig: extern "C" fn(u32) = std::mem::transmute(GL_USE_PROGRAM_ORIG.load(Ordering::SeqCst));
    orig(program);

    if program != 0 {
        let vao = *VAO_MAP.lock().unwrap().get(&program).expect("no VAO for program");
        let bind_vao: extern "C" fn(u32) =
            std::mem::transmute(GL_BIND_VERTEX_ARRAY.load(Ordering::SeqCst));
        bind_vao(vao);

        let bind_buf: extern "C" fn(c_int, u32) =
            std::mem::transmute(GL_BIND_BUFFER_ORIG.load(Ordering::SeqCst));
        for &(target, buffer) in GL_TRACKED_BUFFERS.lock().unwrap().iter() {
            bind_buf(target, buffer);
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn mc_glcorepatch_gl_bind_buffer(target: c_int, buffer: u32) {
    let orig: extern "C" fn(c_int, u32) =
        std::mem::transmute(GL_BIND_BUFFER_ORIG.load(Ordering::SeqCst));
    orig(target, buffer);

    if let Ok(mut bufs) = GL_TRACKED_BUFFERS.lock() {
        for entry in bufs.iter_mut() {
            if entry.0 == target {
                entry.1 = buffer;
                return;
            }
        }
    }
}

// === CorePatches: vtable patching ===
// The `game_window_*` symbols and state live in Rust now (core_patches.rs);
// only the vtable patching logic is here (C++ `patch_utils.cpp` is gone).

/// Rust `PatchUtils::VtableReplaceHelper::replace` (`patch_utils.cpp:80-93`,
/// called via the former C++ `core_vtable_replace` in core_patches_stub.cpp).
/// With `vta` as both the reference and target vtable, this resolves `name` via the
/// linker, scans the null-terminated vtable for the matching entry, and swaps it
/// to `replacement`.
#[no_mangle]
pub unsafe extern "C" fn core_vtable_replace(
    lib: *mut c_void,
    vta: *mut *mut c_void,
    name: *const c_char,
    replacement: *mut c_void,
) {
    let sym = linker::mcpelauncher_dispatch_dlsym(lib, name);
    let mut i = 0usize;
    loop {
        let cur = unsafe { *vta.add(i) };
        if cur.is_null() {
            break;
        }
        if cur == sym {
            unsafe { *vta.add(i) = replacement };
            return;
        }
        i += 1;
    }
}

/// These extern "C" thunks are defined in core_patches.rs.
/// Re-declared here for Rust to take their address when needed.
extern "C" {
    fn core_patches_show_mouse_pointer();
    fn core_patches_hide_mouse_pointer();
}

/// Installs vtable patches on the game library. Called from
/// CorePatches::install() (crate::core_patches).
#[no_mangle]
pub unsafe extern "C" fn core_patches_install_impl(handle: *mut c_void) {
    let vtable_sym = c"_ZTV21AppPlatform_android23";
    let vtable_ptr = linker::mcpelauncher_dispatch_dlsym(handle, vtable_sym.as_ptr());
    if vtable_ptr.is_null() {
        log::warn!("CorePatches: vtable _ZTV21AppPlatform_android23 not found");
    } else {
        let vta = (vtable_ptr as *mut *mut c_void).add(2);
        // vta points to first virtual function entry (skipping typeinfo + offset)

        core_vtable_replace(
            handle,
            vta,
            c"_ZN11AppPlatform16hideMousePointerEv".as_ptr(),
            core_patches_hide_mouse_pointer as *mut c_void,
        );
        core_vtable_replace(
            handle,
            vta,
            c"_ZN11AppPlatform16showMousePointerEv".as_ptr(),
            core_patches_show_mouse_pointer as *mut c_void,
        );
    }
}

// === WindowCallbacks key mapping (ported from window_callbacks.cpp) ===
// Consumed by crate::window_callbacks via extern "C".

mod android_keycodes {
    pub const AKEYCODE_UNKNOWN: i32 = 0;
    pub const AKEYCODE_BACK: i32 = 4;
    pub const AKEYCODE_0: i32 = 7;
    pub const AKEYCODE_DPAD_UP: i32 = 19;
    pub const AKEYCODE_DPAD_DOWN: i32 = 20;
    pub const AKEYCODE_DPAD_LEFT: i32 = 21;
    pub const AKEYCODE_DPAD_RIGHT: i32 = 22;
    pub const AKEYCODE_A: i32 = 29;
    pub const AKEYCODE_COMMA: i32 = 55;
    pub const AKEYCODE_PERIOD: i32 = 56;
    pub const AKEYCODE_ALT_LEFT: i32 = 57;
    pub const AKEYCODE_ALT_RIGHT: i32 = 58;
    pub const AKEYCODE_SHIFT_LEFT: i32 = 59;
    pub const AKEYCODE_SHIFT_RIGHT: i32 = 60;
    pub const AKEYCODE_TAB: i32 = 61;
    pub const AKEYCODE_SPACE: i32 = 62;
    pub const AKEYCODE_ENTER: i32 = 66;
    pub const AKEYCODE_DEL: i32 = 67;
    pub const AKEYCODE_GRAVE: i32 = 68;
    pub const AKEYCODE_MINUS: i32 = 69;
    pub const AKEYCODE_EQUALS: i32 = 70;
    pub const AKEYCODE_LEFT_BRACKET: i32 = 71;
    pub const AKEYCODE_RIGHT_BRACKET: i32 = 72;
    pub const AKEYCODE_BACKSLASH: i32 = 73;
    pub const AKEYCODE_SEMICOLON: i32 = 74;
    pub const AKEYCODE_APOSTROPHE: i32 = 75;
    pub const AKEYCODE_SLASH: i32 = 76;
    pub const AKEYCODE_MENU: i32 = 82;
    pub const AKEYCODE_PAGE_UP: i32 = 92;
    pub const AKEYCODE_PAGE_DOWN: i32 = 93;
    pub const AKEYCODE_BUTTON_A: i32 = 96;
    pub const AKEYCODE_BUTTON_B: i32 = 97;
    pub const AKEYCODE_BUTTON_X: i32 = 99;
    pub const AKEYCODE_BUTTON_Y: i32 = 100;
    pub const AKEYCODE_BUTTON_L1: i32 = 102;
    pub const AKEYCODE_BUTTON_R1: i32 = 103;
    pub const AKEYCODE_BUTTON_THUMBL: i32 = 106;
    pub const AKEYCODE_BUTTON_THUMBR: i32 = 107;
    pub const AKEYCODE_BUTTON_START: i32 = 108;
    pub const AKEYCODE_BUTTON_SELECT: i32 = 109;
    pub const AKEYCODE_BUTTON_MODE: i32 = 110;
    pub const AKEYCODE_ESCAPE: i32 = 111;
    pub const AKEYCODE_FORWARD_DEL: i32 = 112;
    pub const AKEYCODE_CTRL_LEFT: i32 = 113;
    pub const AKEYCODE_CTRL_RIGHT: i32 = 114;
    pub const AKEYCODE_CAPS_LOCK: i32 = 115;
    pub const AKEYCODE_SCROLL_LOCK: i32 = 116;
    pub const AKEYCODE_META_LEFT: i32 = 117;
    pub const AKEYCODE_META_RIGHT: i32 = 118;
    pub const AKEYCODE_BREAK: i32 = 121;
    pub const AKEYCODE_MOVE_HOME: i32 = 122;
    pub const AKEYCODE_MOVE_END: i32 = 123;
    pub const AKEYCODE_INSERT: i32 = 124;
    pub const AKEYCODE_F1: i32 = 131;
    pub const AKEYCODE_NUM_LOCK: i32 = 143;
    pub const AKEYCODE_NUMPAD_0: i32 = 144;
    pub const AKEYCODE_NUMPAD_DIVIDE: i32 = 154;
    pub const AKEYCODE_NUMPAD_MULTIPLY: i32 = 155;
    pub const AKEYCODE_NUMPAD_SUBTRACT: i32 = 156;
    pub const AKEYCODE_NUMPAD_ADD: i32 = 157;
    pub const AKEYCODE_NUMPAD_DOT: i32 = 158;
}

mod android_input {
    pub const AMOTION_EVENT_BUTTON_PRIMARY: i32 = 1 << 0;
    pub const AMOTION_EVENT_BUTTON_SECONDARY: i32 = 1 << 1;
    pub const AMOTION_EVENT_BUTTON_TERTIARY: i32 = 1 << 2;
    pub const AMOTION_EVENT_BUTTON_BACK: i32 = 1 << 3;
    pub const AMOTION_EVENT_BUTTON_FORWARD: i32 = 1 << 4;
}

/// Matches KeyCode values from key_mapping.h
mod key_code {
    pub const NUM_0: i32 = 48;
    pub const NUM_9: i32 = 57;
    pub const NUMPAD_0: i32 = 0x60;
    pub const NUMPAD_9: i32 = 0x69;
    pub const NUMPAD_MULTIPLY: i32 = 0x6a;
    pub const NUMPAD_ADD: i32 = 0x6b;
    pub const NUMPAD_SUBTRACT: i32 = 0x6d;
    pub const NUMPAD_DECIMAL: i32 = 0x6e;
    pub const NUMPAD_DIVIDE: i32 = 0x6f;
    pub const A: i32 = 65;
    pub const Z: i32 = 90;
    pub const FN1: i32 = 112;
    pub const FN12: i32 = 123;
    pub const BACK: i32 = 4;
    pub const BACKSPACE: i32 = 8;
    pub const TAB: i32 = 9;
    pub const ENTER: i32 = 13;
    pub const LEFT_SHIFT: i32 = 16;
    pub const RIGHT_SHIFT: i32 = 16 | 256;
    pub const LEFT_CTRL: i32 = 17;
    pub const RIGHT_CTRL: i32 = 17 | 256;
    pub const PAUSE: i32 = 19;
    pub const CAPS_LOCK: i32 = 20;
    pub const ESCAPE: i32 = 27;
    pub const SPACE: i32 = 32;
    pub const PAGE_UP: i32 = 33;
    pub const PAGE_DOWN: i32 = 34;
    pub const END: i32 = 35;
    pub const HOME: i32 = 36;
    pub const LEFT: i32 = 37;
    pub const UP: i32 = 38;
    pub const RIGHT: i32 = 39;
    pub const DOWN: i32 = 40;
    pub const INSERT: i32 = 45;
    pub const DELETE: i32 = 46;
    pub const NUM_LOCK: i32 = 144;
    pub const SCROLL_LOCK: i32 = 145;
    pub const SEMICOLON: i32 = 186;
    pub const EQUAL: i32 = 187;
    pub const COMMA: i32 = 188;
    pub const MINUS: i32 = 189;
    pub const PERIOD: i32 = 190;
    pub const SLASH: i32 = 191;
    pub const GRAVE: i32 = 192;
    pub const LEFT_BRACKET: i32 = 219;
    pub const BACKSLASH: i32 = 220;
    pub const RIGHT_BRACKET: i32 = 221;
    pub const APOSTROPHE: i32 = 222;
    pub const MENU: i32 = 255;
    pub const LEFT_SUPER: i32 = 1;
    pub const RIGHT_SUPER: i32 = 1 | 256;
    pub const LEFT_ALT: i32 = 0x12;
    pub const RIGHT_ALT: i32 = 0x12 | 256;
}

use android_input::*;
use android_keycodes::*;

#[no_mangle]
pub extern "C" fn window_callbacks_map_mouse_button(btn: i32) -> i32 {
    match btn {
        1 => AMOTION_EVENT_BUTTON_PRIMARY,
        2 => AMOTION_EVENT_BUTTON_SECONDARY,
        3 => AMOTION_EVENT_BUTTON_TERTIARY,
        8 => AMOTION_EVENT_BUTTON_BACK,
        9 => AMOTION_EVENT_BUTTON_FORWARD,
        _ => btn,
    }
}

#[no_mangle]
pub extern "C" fn window_callbacks_map_minecraft_key(code: i32) -> i32 {
    if code >= key_code::NUM_0 && code <= key_code::NUM_9 {
        return code - key_code::NUM_0 + AKEYCODE_0;
    }
    if code >= key_code::NUMPAD_0 && code <= key_code::NUMPAD_9 {
        return code - key_code::NUMPAD_0 + AKEYCODE_NUMPAD_0;
    }
    if code >= key_code::A && code <= key_code::Z {
        return code - key_code::A + AKEYCODE_A;
    }
    if code >= key_code::FN1 && code <= key_code::FN12 {
        return code - key_code::FN1 + AKEYCODE_F1;
    }
    match code {
        key_code::BACK => AKEYCODE_BACK,
        key_code::BACKSPACE => AKEYCODE_DEL,
        key_code::TAB => AKEYCODE_TAB,
        key_code::ENTER => AKEYCODE_ENTER,
        key_code::LEFT_SHIFT => AKEYCODE_SHIFT_LEFT,
        key_code::RIGHT_SHIFT => AKEYCODE_SHIFT_RIGHT,
        key_code::LEFT_CTRL => AKEYCODE_CTRL_LEFT,
        key_code::RIGHT_CTRL => AKEYCODE_CTRL_RIGHT,
        key_code::PAUSE => AKEYCODE_BREAK,
        key_code::CAPS_LOCK => AKEYCODE_CAPS_LOCK,
        key_code::ESCAPE => AKEYCODE_ESCAPE,
        key_code::SPACE => AKEYCODE_SPACE,
        key_code::PAGE_UP => AKEYCODE_PAGE_UP,
        key_code::PAGE_DOWN => AKEYCODE_PAGE_DOWN,
        key_code::END => AKEYCODE_MOVE_END,
        key_code::HOME => AKEYCODE_MOVE_HOME,
        key_code::LEFT => AKEYCODE_DPAD_LEFT,
        key_code::UP => AKEYCODE_DPAD_UP,
        key_code::RIGHT => AKEYCODE_DPAD_RIGHT,
        key_code::DOWN => AKEYCODE_DPAD_DOWN,
        key_code::INSERT => AKEYCODE_INSERT,
        key_code::DELETE => AKEYCODE_FORWARD_DEL,
        key_code::NUM_LOCK => AKEYCODE_NUM_LOCK,
        key_code::SCROLL_LOCK => AKEYCODE_SCROLL_LOCK,
        key_code::SEMICOLON => AKEYCODE_SEMICOLON,
        key_code::EQUAL => AKEYCODE_EQUALS,
        key_code::COMMA => AKEYCODE_COMMA,
        key_code::MINUS => AKEYCODE_MINUS,
        key_code::NUMPAD_ADD => AKEYCODE_NUMPAD_ADD,
        key_code::NUMPAD_SUBTRACT => AKEYCODE_NUMPAD_SUBTRACT,
        key_code::NUMPAD_MULTIPLY => AKEYCODE_NUMPAD_MULTIPLY,
        key_code::NUMPAD_DIVIDE => AKEYCODE_NUMPAD_DIVIDE,
        key_code::PERIOD => AKEYCODE_PERIOD,
        key_code::NUMPAD_DECIMAL => AKEYCODE_NUMPAD_DOT,
        key_code::SLASH => AKEYCODE_SLASH,
        key_code::GRAVE => AKEYCODE_GRAVE,
        key_code::LEFT_BRACKET => AKEYCODE_LEFT_BRACKET,
        key_code::BACKSLASH => AKEYCODE_BACKSLASH,
        key_code::RIGHT_BRACKET => AKEYCODE_RIGHT_BRACKET,
        key_code::APOSTROPHE => AKEYCODE_APOSTROPHE,
        key_code::MENU => AKEYCODE_MENU,
        key_code::LEFT_SUPER => AKEYCODE_META_LEFT,
        key_code::RIGHT_SUPER => AKEYCODE_META_RIGHT,
        key_code::LEFT_ALT => AKEYCODE_ALT_LEFT,
        key_code::RIGHT_ALT => AKEYCODE_ALT_RIGHT,
        _ => AKEYCODE_UNKNOWN,
    }
}

/// Matches GamepadButtonId enum values from game_window.h
#[no_mangle]
pub extern "C" fn window_callbacks_map_gamepad_key(btn: i32) -> i32 {
    match btn {
        0 => AKEYCODE_BUTTON_A,
        1 => AKEYCODE_BUTTON_B,
        2 => AKEYCODE_BUTTON_X,
        3 => AKEYCODE_BUTTON_Y,
        4 => AKEYCODE_BUTTON_L1,
        5 => AKEYCODE_BUTTON_R1,
        6 => AKEYCODE_BUTTON_SELECT,
        7 => AKEYCODE_BUTTON_START,
        8 => AKEYCODE_BUTTON_MODE,
        9 => AKEYCODE_BUTTON_THUMBL,
        10 => AKEYCODE_BUTTON_THUMBR,
        11 => AKEYCODE_DPAD_UP,
        12 => AKEYCODE_DPAD_RIGHT,
        13 => AKEYCODE_DPAD_DOWN,
        14 => AKEYCODE_DPAD_LEFT,
        _ => -1,
    }
}

// === FakeEGL: EGL stub library (ported from fake_egl.cpp) ===

const EGL_TRUE: i32 = 1;
const EGL_SUCCESS: i32 = 0x3000;
const EGL_NO_SURFACE: *mut c_void = std::ptr::null_mut();
const EGL_NO_CONTEXT: *mut c_void = std::ptr::null_mut();
const EGL_DRAW: i32 = 0x3059;
const EGL_WIDTH: i32 = 0x3057;
const EGL_HEIGHT: i32 = 0x3056;
const EGL_CONFIG_ID: i32 = 0x3028;
const EGL_NONE: i32 = 0x3038;
const EGL_VENDOR: i32 = 0x3053;
const EGL_VERSION: i32 = 0x3054;
const EGL_EXTENSIONS: i32 = 0x3055;
const EGL_CLIENT_APIS: i32 = 0x308D;
const EGL_NATIVE_VISUAL_ID: i32 = 0x302E;
// GL constants
const GL_VIEWPORT: u32 = 0x0BA2;
const GL_FRAMEBUFFER_BINDING: u32 = 0x8CA6;
const GL_RGBA: u32 = 0x1908;
const GL_UNSIGNED_BYTE: u32 = 0x1401;

pub mod fake_egl {

use super::*;

#[repr(transparent)]
struct SendPtr<T>(*mut T);
unsafe impl<T> Send for SendPtr<T> {}
unsafe impl<T> Sync for SendPtr<T> {}

// === State ===

pub static HOST_PROC_ADDR_FN: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static HOST_PROC_OVERRIDES: LazyLock<Mutex<HashMap<String, SendPtr<c_void>>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

pub static SAVED_EGL_DISPLAY: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static SAVED_EGL_SURFACE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static SAVED_EGL_CONTEXT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static SAVED_EGL_CONFIG: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static SAVED_NATIVE_WINDOW: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

// Real EGL function pointers
pub static REAL_EGL_MAKE_CURRENT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_EGL_GET_ERROR: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_EGL_GET_CURRENT_DISPLAY: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_EGL_GET_CURRENT_SURFACE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_EGL_GET_CURRENT_CONTEXT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_EGL_CREATE_CONTEXT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_EGL_CHOOSE_CONFIG: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_EGL_GET_CONFIG_ATTRIB: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_EGL_CREATE_PBUFFER_SURFACE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_EGL_CREATE_WINDOW_SURFACE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_EGL_DESTROY_CONTEXT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_EGL_DESTROY_SURFACE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_EGL_QUERY_CONTEXT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_EGL_SWAP_BUFFERS: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

// Real GL function pointers (debug wrappers)
pub static REAL_GL_GET_INTEGERV: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_GL_READ_PIXELS: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_GL_GET_ERROR: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_GL_CLEAR_COLOR: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_GL_CLEAR: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_GL_ENABLE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_GL_DRAW_ARRAYS: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_GL_DRAW_ELEMENTS: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_GL_BIND_FRAMEBUFFER: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
pub static REAL_GL_USE_PROGRAM: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

pub static GL_CLEAR_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub static GL_DRAW_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

unsafe extern "C" fn debug_gl_clear(mask: u32) {
    let count = GL_CLEAR_COUNT.fetch_add(1, Ordering::Relaxed);
    if let Some(gi) = REAL_GL_GET_INTEGERV.load(Ordering::SeqCst).as_ref() {
        let get_int: extern "C" fn(u32, *mut i32) = std::mem::transmute(gi);
        let mut fb = 0i32;
        let mut vp = [0i32; 4];
        let mut sc = [0i32; 4];
        get_int(GL_FRAMEBUFFER_BINDING, &mut fb);
        get_int(GL_VIEWPORT, vp.as_mut_ptr());
        get_int(0x0C10, sc.as_mut_ptr());
        log::info!(
            "GL clear #{} mask=0x{:x} fbo={} vp={:?} scissor={:?}",
            count + 1, mask, fb, vp, sc
        );
    }
    if let Some(f) = REAL_GL_CLEAR.load(Ordering::SeqCst).as_ref() {
        let real: extern "C" fn(u32) = std::mem::transmute(f);
        real(mask);
    }
}

unsafe extern "C" fn debug_gl_bind_framebuffer(target: u32, framebuffer: u32) {
    log::info!(
        "GL bindFramebuffer target=0x{:x} fb={} clears={}",
        target, framebuffer, GL_CLEAR_COUNT.load(Ordering::Relaxed)
    );
    if let Some(f) = REAL_GL_BIND_FRAMEBUFFER.load(Ordering::SeqCst).as_ref() {
        let real: extern "C" fn(u32, u32) = std::mem::transmute(f);
        real(target, framebuffer);
    }
}

unsafe extern "C" fn debug_gl_clear_color(r: f32, g: f32, b: f32, a: f32) {
    if let Some(f) = REAL_GL_CLEAR_COLOR.load(Ordering::SeqCst).as_ref() {
        let real: extern "C" fn(f32, f32, f32, f32) = std::mem::transmute(f);
        real(r, g, b, a);
    }
}

unsafe extern "C" fn debug_gl_draw_arrays(mode: u32, first: i32, count: i32) {
    GL_DRAW_COUNT.fetch_add(1, Ordering::Relaxed);
    if let Some(f) = REAL_GL_DRAW_ARRAYS.load(Ordering::SeqCst).as_ref() {
        let real: extern "C" fn(u32, i32, i32) = std::mem::transmute(f);
        real(mode, first, count);
    }
}

unsafe extern "C" fn debug_gl_draw_elements(mode: u32, count: i32, typ: u32, indices: *const c_void) {
    GL_DRAW_COUNT.fetch_add(1, Ordering::Relaxed);
    if let Some(f) = REAL_GL_DRAW_ELEMENTS.load(Ordering::SeqCst).as_ref() {
        let real: extern "C" fn(u32, i32, u32, *const c_void) = std::mem::transmute(f);
        real(mode, count, typ, indices);
    }
}

std::thread_local! {
    pub static TLS_REAL_SURFACE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
}

// Swap buffers callbacks
#[repr(C)]
pub struct SwapBuffersCallback {
    user: SendPtr<c_void>,
    callback: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void)>,
}

pub static SWAP_BUFFERS_CALLBACKS: LazyLock<Mutex<Vec<SwapBuffersCallback>>> =
    LazyLock::new(|| Mutex::new(Vec::new()));
pub static CURRENT_DRAW_SURFACE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

fn init_gl_debug_functions() {
    if !REAL_GL_GET_INTEGERV.load(Ordering::SeqCst).is_null() {
        return;
    }
    unsafe {
        // Must call the REAL resolver directly, NOT resolve_gl() which checks
        // the overrides map. The debug wrappers are registered as overrides, so
        // resolve_gl("glClearColor") would return the debug wrapper itself,
        // causing infinite recursion → stack overflow → SIGSEGV.
        let resolver_ptr = HOST_PROC_ADDR_FN.load(Ordering::SeqCst);
        if resolver_ptr.is_null() {
            return;
        }
        let resolver: extern "C" fn(*const c_char) -> *mut c_void =
            std::mem::transmute(resolver_ptr);
        REAL_GL_GET_INTEGERV.store(resolver(c"glGetIntegerv".as_ptr()), Ordering::SeqCst);
        REAL_GL_READ_PIXELS.store(resolver(c"glReadPixels".as_ptr()), Ordering::SeqCst);
        REAL_GL_GET_ERROR.store(resolver(c"glGetError".as_ptr()), Ordering::SeqCst);
        REAL_GL_CLEAR_COLOR.store(resolver(c"glClearColor".as_ptr()), Ordering::SeqCst);
        REAL_GL_CLEAR.store(resolver(c"glClear".as_ptr()), Ordering::SeqCst);
        REAL_GL_DRAW_ARRAYS.store(resolver(c"glDrawArrays".as_ptr()), Ordering::SeqCst);
        REAL_GL_DRAW_ELEMENTS.store(resolver(c"glDrawElements".as_ptr()), Ordering::SeqCst);
        REAL_GL_BIND_FRAMEBUFFER.store(resolver(c"glBindFramebuffer".as_ptr()), Ordering::SeqCst);
        REAL_GL_USE_PROGRAM.store(resolver(c"glUseProgram".as_ptr()), Ordering::SeqCst);
    }
}

// === GL stubs / diagnostics ===

/// True no-op for glInvalidateFramebuffer (void return).
#[no_mangle]
pub unsafe extern "C" fn fake_egl_gl_invalidate_framebuffer_stub(
    _target: u32, _num: i32, _attachments: *const u32,
) {
}

fn log_gl_info_once() {
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    if DONE.load(Ordering::SeqCst) {
        return;
    }
    init_gl_debug_functions();
    unsafe {
        let resolver_ptr = HOST_PROC_ADDR_FN.load(Ordering::SeqCst);
        if resolver_ptr.is_null() {
            log::warn!("[FakeEGL] log_gl_info_once: HOST_PROC_ADDR_FN not set yet");
            return;
        }
        let resolver: extern "C" fn(*const c_char) -> *mut c_void =
            std::mem::transmute(resolver_ptr);
        let get_string: Option<extern "C" fn(u32) -> *const c_char> =
            resolver(c"glGetString".as_ptr()).as_ref().map(|p| std::mem::transmute(p));
        if let Some(gs) = get_string {
            const GL_VENDOR: u32 = 0x1F00;
            const GL_RENDERER: u32 = 0x1F01;
            const GL_VERSION: u32 = 0x1F02;
            let mut any = false;
            for (label, name) in [
                ("Vendor", GL_VENDOR),
                ("Renderer", GL_RENDERER),
                ("Version", GL_VERSION),
            ] {
                let s = gs(name);
                if !s.is_null() {
                    any = true;
                    log::warn!(
                        "[FakeEGL] GL {}: {}",
                        label,
                        CStr::from_ptr(s).to_string_lossy()
                    );
                }
            }
            if any {
                DONE.store(true, Ordering::SeqCst);
            } else {
                log::warn!("[FakeEGL] log_gl_info_once: glGetString returned null (no current context?)");
            }
        }
    }
}

// === EGL function implementations ===

#[no_mangle]
pub extern "C" fn fake_egl_initialize(_display: *mut c_void, major: *mut i32, minor: *mut i32) -> i32 {
    unsafe {
        if !major.is_null() { *major = 1; }
        if !minor.is_null() { *minor = 5; }
    }
    EGL_TRUE
}

#[no_mangle]
pub extern "C" fn fake_egl_terminate(_display: *mut c_void) -> i32 {
    EGL_TRUE
}

#[no_mangle]
pub extern "C" fn fake_egl_get_error() -> i32 {
    EGL_SUCCESS
}

#[no_mangle]
pub extern "C" fn fake_egl_query_string(_display: *mut c_void, name: i32) -> *const c_char {
    match name {
        EGL_VENDOR => c"mcpelauncher".as_ptr(),
        EGL_VERSION => c"1.5 mcpelauncher".as_ptr(),
        // Empty is fine; returning NULL for CLIENT_APIS breaks some render init paths.
        EGL_EXTENSIONS => c"".as_ptr(),
        // 0x308D — game queries this early (seen in logs as eglQueryString 308d).
        EGL_CLIENT_APIS => c"OpenGL_ES".as_ptr(),
        _ => {
            log::warn!("[FakeEGL] eglQueryString {:x}", name);
            std::ptr::null()
        }
    }
}

#[no_mangle]
pub extern "C" fn fake_egl_get_display(_native: *mut c_void) -> *mut c_void {
    1 as *mut c_void
}

#[no_mangle]
pub extern "C" fn fake_egl_get_current_display() -> *mut c_void {
    1 as *mut c_void
}

#[no_mangle]
pub extern "C" fn fake_egl_get_current_context() -> *mut c_void {
    let surface = CURRENT_DRAW_SURFACE.load(Ordering::SeqCst);
    if surface.is_null() { std::ptr::null_mut() } else { 1 as *mut c_void }
}

#[no_mangle]
pub extern "C" fn fake_egl_choose_config(
    _display: *mut c_void, _attrib_list: *const i32, configs: *mut c_void,
    config_size: i32, num_config: *mut i32,
) -> i32 {
    unsafe {
        // Prefer the real eglut/primary config so later queries match the surface we use.
        let real_cfg = SAVED_EGL_CONFIG.load(Ordering::SeqCst);
        let cfg = if !real_cfg.is_null() { real_cfg } else { 1 as *mut c_void };
        if !configs.is_null() && config_size > 0 {
            *(configs as *mut *mut c_void) = cfg;
        }
        if !num_config.is_null() {
            *num_config = 1;
        }
    }
    EGL_TRUE
}

#[no_mangle]
pub extern "C" fn fake_egl_get_config_attrib(
    _display: *mut c_void, _config: *mut c_void, attribute: i32, value: *mut i32,
) -> i32 {
    match attribute {
        EGL_NATIVE_VISUAL_ID => {
            // SAFETY: REAL_EGL_GET_CONFIG_ATTRIB is populated from dlsym in
            // fake_egl_install_library; the function pointer is valid and matches
            // the EGL signature. SAVED_EGL_DISPLAY is a valid EGL display from
            // the real libEGL. _config is the real EGL config (returned by
            // fake_egl_choose_config which forwards SAVED_EGL_CONFIG).
            let ret = unsafe {
                let f = REAL_EGL_GET_CONFIG_ATTRIB.load(Ordering::SeqCst);
                if f.is_null() {
                    None
                } else {
                    let func: extern "C" fn(*mut c_void, *mut c_void, i32, *mut i32) -> i32 =
                        std::mem::transmute(f);
                    let dpy = SAVED_EGL_DISPLAY.load(Ordering::SeqCst);
                    if dpy.is_null() {
                        None
                    } else {
                        Some(func(dpy, _config, attribute, value))
                    }
                }
            };
            if let Some(result) = ret {
                return result;
            }
            unsafe { *value = 0; }
            EGL_TRUE
        },
        n if n == 0x3024 || n == 0x3023 || n == 0x3022 || n == 0x3021 || n == 0x3025 || n == 0x3026 => {
            // EGL_RED_SIZE, GREEN_SIZE, BLUE_SIZE, ALPHA_SIZE, DEPTH_SIZE, STENCIL_SIZE
            unsafe { *value = 8; }
            EGL_TRUE
        }
        _ => {
            log::warn!("[FakeEGL] eglGetConfigAttrib {:x}", attribute);
            EGL_TRUE
        }
    }
}

#[no_mangle]
pub extern "C" fn fake_egl_create_window_surface(
    _display: *mut c_void, _config: *mut c_void, native_window: *mut c_void, _attrib_list: *const i32,
) -> *mut c_void {
    native_window
}

#[no_mangle]
pub extern "C" fn fake_egl_destroy_surface(_display: *mut c_void, _surface: *mut c_void) -> i32 {
    EGL_TRUE
}

#[no_mangle]
pub extern "C" fn fake_egl_create_context(
    _display: *mut c_void, _config: *mut c_void, _share_context: *mut c_void, _attrib_list: *const i32,
) -> *mut c_void {
    1 as *mut c_void
}

#[no_mangle]
pub extern "C" fn fake_egl_destroy_context(_display: *mut c_void, _context: *mut c_void) -> i32 {
    EGL_TRUE
}

#[no_mangle]
pub unsafe extern "C" fn fake_egl_make_current(
    display: *mut c_void, draw: *mut c_void, _read: *mut c_void, _context: *mut c_void,
) -> i32 {
    // Match upstream FakeEGL: surface handle is window token; bind via Rust eglut.
    static MAKE_CURRENT_LOG: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = MAKE_CURRENT_LOG.fetch_add(1, Ordering::Relaxed);
    if n < 8 {
        log::warn!(
            "[FakeEGL] eglMakeCurrent display={:p} draw={:p} tid={:?} n={}",
            display,
            draw,
            std::thread::current().id(),
            n
        );
    }

    if !draw.is_null() {
        crate::game_window::game_window_make_current(draw, 1);
        CURRENT_DRAW_SURFACE.store(draw, Ordering::SeqCst);
        // Upstream FakeEGL: ImGuiUIInit((GameWindow*)draw) here.
        crate::imgui_ui::init_once();
        // Track eglut's real surface for diagnostics / host path.
        let win_ref = &*std::ptr::addr_of!(crate::eglut::state::STATE.current_window);
        if let Some(eglut_win) = win_ref.as_ref() {
            if !eglut_win.surface.is_null() {
                TLS_REAL_SURFACE.with(|s| s.store(eglut_win.surface as *mut c_void, Ordering::SeqCst));
            }
            if !eglut_win.context.is_null() {
                SAVED_EGL_CONTEXT.store(eglut_win.context as *mut c_void, Ordering::SeqCst);
            }
            if !eglut_win.surface.is_null() {
                SAVED_EGL_SURFACE.store(eglut_win.surface as *mut c_void, Ordering::SeqCst);
            }
        }
        log_gl_info_once();
        EGL_TRUE
    } else {
        let prev = CURRENT_DRAW_SURFACE.load(Ordering::SeqCst);
        if !prev.is_null() {
            crate::game_window::game_window_make_current(prev, 0);
        } else {
            // Unbind via real EGL if we have no cached GameWindow.
            if let Some(f) = REAL_EGL_MAKE_CURRENT.load(Ordering::SeqCst).as_ref() {
                let saved_disp = SAVED_EGL_DISPLAY.load(Ordering::SeqCst);
                if !saved_disp.is_null() {
                    let make_cur: extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> i32 =
                        std::mem::transmute(f);
                    make_cur(saved_disp, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
                }
            }
        }
        CURRENT_DRAW_SURFACE.store(std::ptr::null_mut(), Ordering::SeqCst);
        TLS_REAL_SURFACE.with(|s| s.store(std::ptr::null_mut(), Ordering::SeqCst));
        EGL_TRUE
    }
}

// Process-wide swap counters — moved out of function-local statics so tests can read them.
static SWAP_COUNT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static FIRST_FRAME: std::sync::OnceLock<std::time::Instant> = std::sync::OnceLock::new();

#[no_mangle]
pub unsafe extern "C" fn fake_egl_swap_buffers(display: *mut c_void, surface: *mut c_void) -> i32 {
    {
        let cbs = SWAP_BUFFERS_CALLBACKS.lock().unwrap();
        for cb in cbs.iter() {
            if let Some(func) = cb.callback {
                func(cb.user.0, display, surface);
            }
        }
    }

    let n = SWAP_COUNT.fetch_add(1, Ordering::Relaxed);
    if n == 0 {
        let _ = FIRST_FRAME.set(std::time::Instant::now());
    }

    let win = if !surface.is_null() {
        surface
    } else {
        CURRENT_DRAW_SURFACE.load(Ordering::SeqCst)
    };

    if n == 30 || n == 120 || n == 600 {
        init_gl_debug_functions();
        if let (Some(gi), Some(rp), Some(ge)) = (
            REAL_GL_GET_INTEGERV.load(Ordering::SeqCst).as_ref(),
            REAL_GL_READ_PIXELS.load(Ordering::SeqCst).as_ref(),
            REAL_GL_GET_ERROR.load(Ordering::SeqCst).as_ref(),
        ) {
            let get_int: extern "C" fn(u32, *mut i32) = std::mem::transmute(gi);
            let read_px: extern "C" fn(i32, i32, i32, i32, u32, u32, *mut c_void) =
                std::mem::transmute(rp);
            let get_err: extern "C" fn() -> u32 = std::mem::transmute(ge);
            let mut vp = [0i32; 4];
            let mut fbo = 0i32;
            get_int(GL_VIEWPORT, vp.as_mut_ptr());
            get_int(GL_FRAMEBUFFER_BINDING, &mut fbo);
            let rx = if vp[2] > 0 { vp[0] + vp[2] / 2 } else { 0 };
            let ry = if vp[3] > 0 { vp[1] + vp[3] / 2 } else { 0 };
            let mut px = [0u8; 4];
            while get_err() != 0 {}
            read_px(rx, ry, 1, 1, GL_RGBA, GL_UNSIGNED_BYTE, px.as_mut_ptr() as *mut c_void);
            let err = get_err();
            log::warn!(
                "[FakeEGL] pre-swap sample n={} vp={:?} fbo={} px=[{},{},{},{}] glerr=0x{:x} clears={} draws={}",
                n, vp, fbo, px[0], px[1], px[2], px[3], err,
                GL_CLEAR_COUNT.load(Ordering::Relaxed),
                GL_DRAW_COUNT.load(Ordering::Relaxed),
            );
        }
    }

    if !win.is_null() {
        // Upstream FakeEGL: ImGuiUIDrawFrame((GameWindow*)surface) before swap.
        crate::imgui_ui::draw_frame();
        crate::game_window::game_window_swap_buffers(win);
        if n < 5 || n % 300 == 0 {
            // Use eprintln! so the marker is visible even with RUST_LOG=error/off
            // (harness watches stderr for n=0). Keeps log overhead low for --release.
            eprintln!(
                "[FakeEGL] eglSwapBuffers ok n={} win={:p} tid={:?}",
                n,
                win,
                std::thread::current().id()
            );
        }
        return EGL_TRUE;
    }

    eprintln!(
        "[FakeEGL] eglSwapBuffers with null GameWindow display={:p} surface={:p} tid={:?}",
        display,
        surface,
        std::thread::current().id()
    );
    EGL_TRUE
}

#[no_mangle]
pub extern "C" fn fake_egl_swap_interval(_display: *mut c_void, _interval: i32) -> i32 {
    EGL_TRUE
}

#[no_mangle]
pub extern "C" fn fake_egl_query_surface(
    _display: *mut c_void, surface: *mut c_void, attribute: i32, value: *mut i32,
) -> i32 {
    if attribute == EGL_WIDTH || attribute == EGL_HEIGHT {
        // Upstream: ((GameWindow*)surface)->getWindowSize -> Rust eglut.
        let win = if !surface.is_null() {
            surface
        } else {
            CURRENT_DRAW_SURFACE.load(Ordering::SeqCst)
        };
        if !win.is_null() {
            let mut w = 0i32;
            let mut h = 0i32;
            unsafe { crate::game_window::game_window_get_size(win, &mut w, &mut h) };
            unsafe {
                *value = if attribute == EGL_WIDTH { w } else { h };
            }
            return EGL_TRUE;
        }
        // Fallback: eglut window size (also keeps mc_get_window_size alive for
        // the C++ MainActivity::getScreenWidth/Height accessors).
        unsafe {
            let mut w = 0i32;
            let mut h = 0i32;
            crate::game_window::mc_get_window_size(&mut w, &mut h);
            *value = if attribute == EGL_WIDTH { w } else { h };
            return EGL_TRUE;
        }
    }
    log::warn!("[FakeEGL] eglQuerySurface {:x}", attribute);
    EGL_TRUE
}

#[no_mangle]
pub unsafe extern "C" fn fake_egl_get_proc_address(name: *const c_char) -> *mut c_void {
    if name.is_null() { return std::ptr::null_mut(); }
    let name_str = CStr::from_ptr(name).to_str().unwrap_or("");
    let overrides = HOST_PROC_OVERRIDES.lock().unwrap();
    if let Some(ptr) = overrides.get(name_str) {
        return ptr.0;
    }
    let resolver = HOST_PROC_ADDR_FN.load(Ordering::SeqCst);
    if resolver.is_null() {
        return std::ptr::null_mut();
    }
    let func: extern "C" fn(*const c_char) -> *mut c_void = std::mem::transmute(resolver);
    func(name)
}

// === EGL wait client stub used by installLibrary ===

#[no_mangle]
pub extern "C" fn fake_egl_wait_client() -> i32 { EGL_TRUE }

// === FakeEGL class methods ===

#[no_mangle]
pub extern "C" fn fake_egl_set_proc_addr_function(fn_ptr: *mut c_void) {
    HOST_PROC_ADDR_FN.store(fn_ptr, Ordering::SeqCst);
}

#[no_mangle]
pub unsafe extern "C" fn fake_egl_install_library() {
    // Build name/function pointer arrays for linker::load_library
    let egl_names: &[*const c_char] = &[
        c"eglInitialize".as_ptr(),
        c"eglTerminate".as_ptr(),
        c"eglGetError".as_ptr(),
        c"eglQueryString".as_ptr(),
        c"eglGetDisplay".as_ptr(),
        c"eglGetCurrentDisplay".as_ptr(),
        c"eglGetCurrentContext".as_ptr(),
        c"eglChooseConfig".as_ptr(),
        c"eglGetConfigAttrib".as_ptr(),
        c"eglCreateWindowSurface".as_ptr(),
        c"eglDestroySurface".as_ptr(),
        c"eglCreateContext".as_ptr(),
        c"eglDestroyContext".as_ptr(),
        c"eglMakeCurrent".as_ptr(),
        c"eglSwapBuffers".as_ptr(),
        c"eglSwapInterval".as_ptr(),
        c"eglQuerySurface".as_ptr(),
        c"eglGetProcAddress".as_ptr(),
        c"eglWaitClient".as_ptr(),
    ];
    let egl_funcs: &[*mut c_void] = &[
        fake_egl_initialize as *mut c_void,
        fake_egl_terminate as *mut c_void,
        fake_egl_get_error as *mut c_void,
        fake_egl_query_string as *mut c_void,
        fake_egl_get_display as *mut c_void,
        fake_egl_get_current_display as *mut c_void,
        fake_egl_get_current_context as *mut c_void,
        fake_egl_choose_config as *mut c_void,
        fake_egl_get_config_attrib as *mut c_void,
        fake_egl_create_window_surface as *mut c_void,
        fake_egl_destroy_surface as *mut c_void,
        fake_egl_create_context as *mut c_void,
        fake_egl_destroy_context as *mut c_void,
        fake_egl_make_current as *mut c_void,
        fake_egl_swap_buffers as *mut c_void,
        fake_egl_swap_interval as *mut c_void,
        fake_egl_query_surface as *mut c_void,
        fake_egl_get_proc_address as *mut c_void,
        fake_egl_wait_client as *mut c_void,
    ];
    extern "C" {
        fn linker_load_library_rust(
            name: *const c_char,
            keys: *const *const c_char,
            vals: *const *mut c_void,
            len: usize,
        ) -> usize;
    }
    linker_load_library_rust(c"libEGL.so".as_ptr(), egl_names.as_ptr(), egl_funcs.as_ptr(), egl_names.len());

    // Load real EGL functions via dlopen/dlsym — reuse already-loaded handle if available
    // (game_window::real_egl_get_proc_address already dlopened it). RTLD_NOLOAD avoids
    // filesystem probe on the second open.
    let libegl = {
        let h = libc::dlopen(c"libEGL.so".as_ptr() as *const libc::c_char, libc::RTLD_LAZY | libc::RTLD_LOCAL | libc::RTLD_NOLOAD);
        if !h.is_null() { h } else { libc::dlopen(c"libEGL.so".as_ptr() as *const libc::c_char, libc::RTLD_LAZY | libc::RTLD_LOCAL) }
    };
    if !libegl.is_null() {
        macro_rules! dlsym_egl {
            ($var:expr, $name:literal) => {
                $var.store(libc::dlsym(libegl, concat!($name, "\0").as_ptr() as *const libc::c_char), Ordering::SeqCst);
            };
        }
        dlsym_egl!(REAL_EGL_MAKE_CURRENT, "eglMakeCurrent");
        dlsym_egl!(REAL_EGL_GET_ERROR, "eglGetError");
        dlsym_egl!(REAL_EGL_GET_CURRENT_DISPLAY, "eglGetCurrentDisplay");
        dlsym_egl!(REAL_EGL_GET_CURRENT_SURFACE, "eglGetCurrentSurface");
        dlsym_egl!(REAL_EGL_GET_CURRENT_CONTEXT, "eglGetCurrentContext");
        dlsym_egl!(REAL_EGL_CREATE_CONTEXT, "eglCreateContext");
        dlsym_egl!(REAL_EGL_CHOOSE_CONFIG, "eglChooseConfig");
        dlsym_egl!(REAL_EGL_GET_CONFIG_ATTRIB, "eglGetConfigAttrib");
        dlsym_egl!(REAL_EGL_CREATE_PBUFFER_SURFACE, "eglCreatePbufferSurface");
        dlsym_egl!(REAL_EGL_CREATE_WINDOW_SURFACE, "eglCreateWindowSurface");
        dlsym_egl!(REAL_EGL_DESTROY_CONTEXT, "eglDestroyContext");
        dlsym_egl!(REAL_EGL_DESTROY_SURFACE, "eglDestroySurface");
        dlsym_egl!(REAL_EGL_QUERY_CONTEXT, "eglQueryContext");
        dlsym_egl!(REAL_EGL_SWAP_BUFFERS, "eglSwapBuffers");
        log::info!("[FakeEGL] real EGL functions loaded: makeCurrent={:p} createContext={:p} swapBuffers={:p}",
                   REAL_EGL_MAKE_CURRENT.load(Ordering::SeqCst),
                   REAL_EGL_CREATE_CONTEXT.load(Ordering::SeqCst),
                   REAL_EGL_SWAP_BUFFERS.load(Ordering::SeqCst));
    }
}

/// No-op for glVertexAttribDivisor* — safe if called with unused instance rates.
#[no_mangle]
pub unsafe extern "C" fn fake_egl_gl_vertex_attrib_divisor_stub(_index: u32, _divisor: u32) {}

/// No-op for glDraw*Instanced* — used only if the host has no real entry point.
#[no_mangle]
pub unsafe extern "C" fn fake_egl_gl_draw_arrays_instanced_stub(
    _mode: u32, _first: i32, _count: i32, _primcount: i32,
) {
}

/// Apple OpenGL caps at 4.1, which lacks glBindImageTexture (GL 4.2 /
/// GLES 3.1). The game's texture-format probe calls the pointer
/// unconditionally and treats `glGetError() == 0` as "image load/store
/// supported", so emulate the expected failure by raising GL_INVALID_ENUM
/// (without touching GL state).
#[no_mangle]
pub unsafe extern "C" fn fake_egl_gl_bind_image_texture_stub(
    _unit: u32,
    _texture: u32,
    _level: i32,
    _layered: u8,
    _layer: i32,
    _access: u32,
    _format: u32,
) {
    use std::sync::atomic::AtomicBool;
    static LOGGED: AtomicBool = AtomicBool::new(false);
    if !LOGGED.swap(true, Ordering::Relaxed) {
        log::warn!("[FakeEGL] glBindImageTexture unsupported on this GL -> reporting GL error");
    }
    let p = REAL_GL_ENABLE.load(Ordering::SeqCst);
    if !p.is_null() {
        let enable: extern "C" fn(u32) = std::mem::transmute(p);
        enable(0xffff_ffff); // invalid cap => GL_INVALID_ENUM
    }
}

#[no_mangle]
pub unsafe extern "C" fn fake_egl_gl_draw_elements_instanced_stub(
    _mode: u32, _count: i32, _typ: u32, _indices: *const c_void, _primcount: i32,
) {
}

#[no_mangle]
pub unsafe extern "C" fn fake_egl_setup_gl_overrides() {
    let mut overrides = HOST_PROC_OVERRIDES.lock().unwrap();

    // Minecraft 1.21+ / 1.26 calls glVertexAttribDivisor / glDraw*Instanced
    // without null-checking eglGetProcAddress. Returning NULL (the old Mesa
    // 23.1 blackscreen workaround) SIGSEGVs on the Rendering Pool thread.
    // Prefer the real host entry points; only fall back to no-ops if missing.
    // MESA_EXTENSION_OVERRIDE in main.rs still hides the extension string for
    // drivers that need the non-instanced path.
    let resolver_ptr = HOST_PROC_ADDR_FN.load(Ordering::SeqCst);
    let resolve = |name: &CStr| -> *mut c_void {
        if resolver_ptr.is_null() {
            return std::ptr::null_mut();
        }
        let resolver: extern "C" fn(*const c_char) -> *mut c_void =
            std::mem::transmute(resolver_ptr);
        resolver(name.as_ptr())
    };

    let divisor = {
        let p = resolve(c"glVertexAttribDivisor");
        if p.is_null() { resolve(c"glVertexAttribDivisorOES") } else { p }
    };
    let divisor_fn = if divisor.is_null() {
        fake_egl_gl_vertex_attrib_divisor_stub as *mut c_void
    } else {
        divisor
    };
    for name in [
        "glVertexAttribDivisor",
        "glVertexAttribDivisorOES",
        "glVertexAttribDivisorEXT",
        "glVertexAttribDivisorANGLE",
        "glVertexAttribDivisorNV",
    ] {
        overrides.insert(name.into(), SendPtr(divisor_fn));
    }

    let draw_arrays_i = {
        let p = resolve(c"glDrawArraysInstanced");
        if p.is_null() { resolve(c"glDrawArraysInstancedOES") } else { p }
    };
    let draw_arrays_i_fn = if draw_arrays_i.is_null() {
        fake_egl_gl_draw_arrays_instanced_stub as *mut c_void
    } else {
        draw_arrays_i
    };
    for name in [
        "glDrawArraysInstanced",
        "glDrawArraysInstancedOES",
        "glDrawArraysInstancedEXT",
        "glDrawArraysInstancedANGLE",
        "glDrawArraysInstancedNV",
    ] {
        overrides.insert(name.into(), SendPtr(draw_arrays_i_fn));
    }

    let draw_elements_i = {
        let p = resolve(c"glDrawElementsInstanced");
        if p.is_null() { resolve(c"glDrawElementsInstancedOES") } else { p }
    };
    let draw_elements_i_fn = if draw_elements_i.is_null() {
        fake_egl_gl_draw_elements_instanced_stub as *mut c_void
    } else {
        draw_elements_i
    };
    for name in [
        "glDrawElementsInstanced",
        "glDrawElementsInstancedOES",
        "glDrawElementsInstancedEXT",
        "glDrawElementsInstancedANGLE",
        "glDrawElementsInstancedNV",
    ] {
        overrides.insert(name.into(), SendPtr(draw_elements_i_fn));
    }

    log::info!(
        "[FakeEGL] instanced GL: divisor={:p} drawArraysI={:p} drawElementsI={:p} (null→stub)",
        divisor_fn, draw_arrays_i_fn, draw_elements_i_fn
    );

    // NVIDIA stub (void glInvalidateFramebuffer(...); stub must not return a value
    // via an unrelated EGL function — use a true no-op).
    overrides.insert(
        "glInvalidateFramebuffer".into(),
        SendPtr(fake_egl_gl_invalidate_framebuffer_stub as *mut c_void),
    );

    // macOS OpenGL 4.1 lacks the GLES 3.1 / GL 4.2+ entry points below.
    // - glBindImageTexture is called unconditionally by the texture-format
    //   probe; return a stub that raises a GL error so the probe records the
    //   feature as unsupported instead of jumping to NULL.
    // - ANGLE's blit/MSAA renderbuffer entry points are called directly by
    //   the renderer; desktop GL has identical core entry points.
    REAL_GL_ENABLE.store(resolve(c"glEnable"), Ordering::SeqCst);
    if resolve(c"glBindImageTexture").is_null() {
        overrides.insert(
            "glBindImageTexture".into(),
            SendPtr(fake_egl_gl_bind_image_texture_stub as *mut c_void),
        );
    }
    let blit_core = resolve(c"glBlitFramebuffer");
    if !blit_core.is_null() {
        overrides.insert("glBlitFramebufferANGLE".into(), SendPtr(blit_core));
    }
    let rb_ms_core = resolve(c"glRenderbufferStorageMultisample");
    if !rb_ms_core.is_null() {
        overrides.insert(
            "glRenderbufferStorageMultisampleANGLE".into(),
            SendPtr(rb_ms_core),
        );
    }

    // Count-only wrappers: call through to real GL (never drop draws). Used to
    // diagnose whether the game issues clears/draws to the default framebuffer.
    init_gl_debug_functions();
    if !REAL_GL_BIND_FRAMEBUFFER.load(Ordering::SeqCst).is_null() {
        overrides.insert(
            "glBindFramebuffer".into(),
            SendPtr(debug_gl_bind_framebuffer as *mut c_void),
        );
    }
    if !REAL_GL_CLEAR.load(Ordering::SeqCst).is_null() {
        overrides.insert(
            "glClear".into(),
            SendPtr(debug_gl_clear as *mut c_void),
        );
    }
    if !REAL_GL_CLEAR_COLOR.load(Ordering::SeqCst).is_null() {
        overrides.insert(
            "glClearColor".into(),
            SendPtr(debug_gl_clear_color as *mut c_void),
        );
    }
    if !REAL_GL_DRAW_ARRAYS.load(Ordering::SeqCst).is_null() {
        overrides.insert(
            "glDrawArrays".into(),
            SendPtr(debug_gl_draw_arrays as *mut c_void),
        );
    }
    if !REAL_GL_DRAW_ELEMENTS.load(Ordering::SeqCst).is_null() {
        overrides.insert(
            "glDrawElements".into(),
            SendPtr(debug_gl_draw_elements as *mut c_void),
        );
    }

    drop(overrides);

    // GLCorePatch overrides (Rust)
    extern "C" {
        fn mc_glcorepatch_install_gl(
            resolver: unsafe extern "C" fn(*const c_char) -> *mut c_void,
            add_override: unsafe extern "C" fn(*const c_char, *mut c_void),
        );
    }
    mc_glcorepatch_install_gl(fake_egl_get_proc_address, fake_egl_add_override);
}

// Helper for GLCorePatch to register overrides
#[no_mangle]
pub unsafe extern "C" fn fake_egl_add_override(name: *const c_char, func: *mut c_void) {
    if name.is_null() { return; }
    let s = CStr::from_ptr(name).to_str().unwrap_or("");
    let mut overrides = HOST_PROC_OVERRIDES.lock().unwrap();
    overrides.insert(s.into(), SendPtr(func));
}

#[no_mangle]
pub unsafe extern "C" fn fake_egl_save_current_window_handle() {
    if let Some(f) = REAL_EGL_GET_CURRENT_DISPLAY.load(Ordering::SeqCst).as_ref() {
        let func: extern "C" fn() -> *mut c_void = std::mem::transmute(f);
        let d = func();
        if !d.is_null() {
            SAVED_EGL_DISPLAY.store(d, Ordering::SeqCst);
        }
    }
    if let Some(f) = REAL_EGL_GET_CURRENT_SURFACE.load(Ordering::SeqCst).as_ref() {
        let func: extern "C" fn(i32) -> *mut c_void = std::mem::transmute(f);
        let s = func(EGL_DRAW);
        if !s.is_null() {
            SAVED_EGL_SURFACE.store(s, Ordering::SeqCst);
        }
    }
    if let Some(f) = REAL_EGL_GET_CURRENT_CONTEXT.load(Ordering::SeqCst).as_ref() {
        let func: extern "C" fn() -> *mut c_void = std::mem::transmute(f);
        let c = func();
        if !c.is_null() {
            SAVED_EGL_CONTEXT.store(c, Ordering::SeqCst);
        }
    }

    // Prefer eglut STATE directly — avoids 2 driver roundtrips (eglQueryContext +
    // eglChooseConfig) when we already have the config from eglutChooseConfig.
    if SAVED_EGL_DISPLAY.load(Ordering::SeqCst).is_null()
        || SAVED_EGL_CONFIG.load(Ordering::SeqCst).is_null()
        || SAVED_EGL_CONTEXT.load(Ordering::SeqCst).is_null()
        || SAVED_EGL_SURFACE.load(Ordering::SeqCst).is_null()
    {
        let egl_dpy = crate::eglut::state::STATE.egl_dpy;
        let win_ref = &*std::ptr::addr_of!(crate::eglut::state::STATE.current_window);
        if !egl_dpy.is_null() {
            if SAVED_EGL_DISPLAY.load(Ordering::SeqCst).is_null() {
                SAVED_EGL_DISPLAY.store(egl_dpy as *mut c_void, Ordering::SeqCst);
            }
        }
        if let Some(eglut_win) = win_ref.as_ref() {
            if SAVED_EGL_CONFIG.load(Ordering::SeqCst).is_null() && !eglut_win.config.is_null() {
                SAVED_EGL_CONFIG.store(eglut_win.config as *mut c_void, Ordering::SeqCst);
            }
            if SAVED_EGL_CONTEXT.load(Ordering::SeqCst).is_null() && !eglut_win.context.is_null() {
                SAVED_EGL_CONTEXT.store(eglut_win.context as *mut c_void, Ordering::SeqCst);
            }
            if SAVED_EGL_SURFACE.load(Ordering::SeqCst).is_null() && !eglut_win.surface.is_null() {
                SAVED_EGL_SURFACE.store(eglut_win.surface as *mut c_void, Ordering::SeqCst);
            }
        }
    }

    // Fallback: reconstruct config via EGL query only if STATE seeding failed
    // (e.g. headless test where eglut window not yet created). Saves driver calls on hot path.
    if SAVED_EGL_CONFIG.load(Ordering::SeqCst).is_null() {
        let query_ctx = REAL_EGL_QUERY_CONTEXT.load(Ordering::SeqCst);
        let choose_cfg = REAL_EGL_CHOOSE_CONFIG.load(Ordering::SeqCst);
        if !query_ctx.is_null() && !choose_cfg.is_null() {
            let saved_disp = SAVED_EGL_DISPLAY.load(Ordering::SeqCst);
            let saved_ctx = SAVED_EGL_CONTEXT.load(Ordering::SeqCst);
            if !saved_disp.is_null() && !saved_ctx.is_null() {
                let qc: extern "C" fn(*mut c_void, *mut c_void, i32, *mut i32) = std::mem::transmute(query_ctx);
                let cc: extern "C" fn(*mut c_void, *const i32, *mut c_void, i32, *mut i32) -> i32 = std::mem::transmute(choose_cfg);
                let mut config_id: i32 = 0;
                qc(saved_disp, saved_ctx, EGL_CONFIG_ID, &mut config_id);
                let attribs = [EGL_CONFIG_ID, config_id, EGL_NONE, 0];
                let mut cfg: *mut c_void = std::ptr::null_mut();
                let mut num: i32 = 0;
                cc(saved_disp, attribs.as_ptr(), &mut cfg as *mut *mut c_void as *mut c_void, 1, &mut num);
                if !cfg.is_null() {
                    SAVED_EGL_CONFIG.store(cfg, Ordering::SeqCst);
                    log::info!("[FakeEGL] saved EGL config: config_id={} config={:p}", config_id, cfg);
                }
            }
        }
    }

    log::info!("[FakeEGL] saved EGL handles: display={:p} surface={:p} context={:p} config={:p}",
               SAVED_EGL_DISPLAY.load(Ordering::SeqCst),
               SAVED_EGL_SURFACE.load(Ordering::SeqCst),
               SAVED_EGL_CONTEXT.load(Ordering::SeqCst),
               SAVED_EGL_CONFIG.load(Ordering::SeqCst));
}

#[no_mangle]
pub extern "C" fn fake_egl_save_native_window(window: u64) {
    SAVED_NATIVE_WINDOW.store(window as *mut c_void, Ordering::SeqCst);
    log::info!("[FakeEGL] saved native window: {:x}", window);
}

#[no_mangle]
pub unsafe extern "C" fn fake_egl_release_context() {
    let saved_disp = SAVED_EGL_DISPLAY.load(Ordering::SeqCst);
    if let Some(f) = REAL_EGL_MAKE_CURRENT.load(Ordering::SeqCst).as_ref() {
        if !saved_disp.is_null() {
            let func: extern "C" fn(*mut c_void, *mut c_void, *mut c_void, *mut c_void) -> i32 = std::mem::transmute(f);
            func(saved_disp, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
            log::info!("[FakeEGL] released GL context from Rust main thread");
        }
    }
}

#[no_mangle]
pub extern "C" fn fake_egl_add_swap_buffers_callback(
    user: *mut c_void,
    callback: Option<unsafe extern "C" fn(*mut c_void, *mut c_void, *mut c_void)>,
) {
    let mut cbs = SWAP_BUFFERS_CALLBACKS.lock().unwrap();
    cbs.push(SwapBuffersCallback { user: SendPtr(user), callback });
}

#[allow(dead_code)]
pub fn fake_egl_swap_count() -> u64 {
    SWAP_COUNT.load(Ordering::Relaxed)
}

#[allow(dead_code)]
pub fn fake_egl_first_frame_instant() -> Option<std::time::Instant> {
    FIRST_FRAME.get().copied()
}

} // mod fake_egl

// === JNI bridge orchestration (ported from jni_bridge.cpp) ===


// Pure Rust SHA256 implementation (no OpenSSL dependency needed)
struct Sha256Ctx {
    state: [u32; 8],
    count: u64,
    buf: [u8; 64],
}

const K256: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

fn sha256_compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for i in 0..16 {
        w[i] = u32::from_be_bytes([block[i*4], block[i*4+1], block[i*4+2], block[i*4+3]]);
    }
    for i in 16..64 {
        let s0 = w[i-15].rotate_right(7) ^ w[i-15].rotate_right(18) ^ (w[i-15] >> 3);
        let s1 = w[i-2].rotate_right(17) ^ w[i-2].rotate_right(19) ^ (w[i-2] >> 10);
        w[i] = w[i-16].wrapping_add(s0).wrapping_add(w[i-7]).wrapping_add(s1);
    }
    let (mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h) =
        (state[0], state[1], state[2], state[3], state[4], state[5], state[6], state[7]);
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ (!e & g);
        let temp1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K256[i]).wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(maj);
        h = g; g = f; f = e; e = d.wrapping_add(temp1);
        d = c; c = b; b = a; a = temp1.wrapping_add(temp2);
    }
    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

#[no_mangle]
pub unsafe extern "C" fn shahasher_init_rust() -> *mut c_void {
    let ctx = Box::new(Sha256Ctx {
        state: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19],
        count: 0,
        buf: [0u8; 64],
    });
    Box::into_raw(ctx) as *mut c_void
}

#[no_mangle]
pub unsafe extern "C" fn shahasher_add_bytes_rust(ctx: *mut c_void, data: *const u8, len: i32) {
    let ctx = &mut *(ctx as *mut Sha256Ctx);
    let data = std::slice::from_raw_parts(data, len as usize);
    let mut offset = 0;
    let buf_used = (ctx.count as usize) & 63;
    if buf_used > 0 {
        let space = 64 - buf_used;
        let take = data.len().min(space);
        ctx.buf[buf_used..buf_used + take].copy_from_slice(&data[..take]);
        offset += take;
        if buf_used + take == 64 {
            sha256_compress(&mut ctx.state, &ctx.buf);
        }
    }
    while offset + 64 <= data.len() {
        let block: &[u8; 64] = data[offset..offset + 64].try_into().unwrap();
        sha256_compress(&mut ctx.state, block);
        offset += 64;
    }
    if offset < data.len() {
        let remaining = data.len() - offset;
        ctx.buf[..remaining].copy_from_slice(&data[offset..]);
    }
    ctx.count = ctx.count.wrapping_add(len as u64);
}

#[no_mangle]
pub unsafe extern "C" fn shahasher_sign_hash_rust(ctx: *mut c_void, out_len: *mut i32) -> *mut u8 {
    let ctx = &mut *(ctx as *mut Sha256Ctx);
    let bit_count = ctx.count.wrapping_mul(8);
    let buf_used = (ctx.count as usize) & 63;
    ctx.buf[buf_used] = 0x80;
    if buf_used >= 56 {
        for i in buf_used + 1..64 { ctx.buf[i] = 0; }
        sha256_compress(&mut ctx.state, &ctx.buf);
        ctx.buf = [0u8; 64];
    } else {
        for i in buf_used + 1..56 { ctx.buf[i] = 0; }
    }
    ctx.buf[56..64].copy_from_slice(&bit_count.to_be_bytes());
    sha256_compress(&mut ctx.state, &ctx.buf);
    let mut hash = [0u8; 32];
    for i in 0..8 {
        hash[i*4..i*4+4].copy_from_slice(&ctx.state[i].to_be_bytes());
    }
    *out_len = 32;
    let result = hash.to_vec().into_boxed_slice();
    Box::into_raw(result) as *mut u8
}

#[no_mangle]
pub unsafe extern "C" fn shahasher_free_rust(ctx: *mut c_void) {
    drop(Box::from_raw(ctx as *mut Sha256Ctx));
}

#[no_mangle]
pub unsafe extern "C" fn securerandom_generate_bytes_rust(bytes: i32, out_len: *mut i32) -> *mut u8 {
    use std::io::Read;
    let mut file = match std::fs::File::open("/dev/urandom") {
        Ok(f) => f,
        Err(_) => {
            *out_len = 0;
            return std::ptr::null_mut();
        }
    };
    let mut buf = vec![0u8; bytes as usize];
    if file.read_exact(&mut buf).is_err() {
        *out_len = 0;
        return std::ptr::null_mut();
    }
    let result = buf.into_boxed_slice();
    *out_len = result.len() as i32;
    Box::into_raw(result) as *mut u8
}

// === JNI class implementations (ported from src/jni/*.cpp) ===

#[no_mangle]
pub unsafe extern "C" fn jbase64_decode_rust(data: *const c_char, len: i32, out_len: *mut i32) -> *mut u8 {
    if data.is_null() || len <= 0 {
        *out_len = 0;
        return std::ptr::null_mut();
    }
    let slice = std::slice::from_raw_parts(data as *const u8, len as usize);
    let s = match std::str::from_utf8(slice) {
        Ok(s) => s,
        Err(_) => {
            *out_len = 0;
            return std::ptr::null_mut();
        }
    };
    match util::base64::decode(s, &['\r', '\n']) {
        Ok(bytes) => {
            let result = bytes.into_boxed_slice();
            *out_len = result.len() as i32;
            Box::into_raw(result) as *mut u8
        }
        Err(_) => {
            *out_len = 0;
            std::ptr::null_mut()
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn base64_encode_rust(
    data: *const u8,
    len: i32,
    padded: i32,
) -> *mut c_char {
    if data.is_null() || len <= 0 {
        return std::ptr::null_mut();
    }
    let slice = std::slice::from_raw_parts(data, len as usize);
    let encoded = util::base64::encode(slice, padded != 0);
    CString::new(encoded).unwrap_or_default().into_raw()
}

#[no_mangle]
pub unsafe extern "C" fn mcpelauncher_log_vlog(level: i32, tag: *const c_char, text: *const c_char) {
    if tag.is_null() || text.is_null() {
        return;
    }
    let tag = CStr::from_ptr(tag).to_string_lossy().into_owned();
    let text = CStr::from_ptr(text).to_string_lossy().into_owned();
    let level = match level {
        0 => util::logger::LogLevel::Trace,
        1 => util::logger::LogLevel::Debug,
        2 => util::logger::LogLevel::Info,
        3 => util::logger::LogLevel::Warn,
        _ => util::logger::LogLevel::Error,
    };
    util::logger::Log::vlog(level, &tag, &text);
}

#[no_mangle]
pub unsafe extern "C" fn file_util_read_file_rust(
    path: *const c_char,
    out_len: *mut i32,
) -> *mut u8 {
    if path.is_null() {
        if !out_len.is_null() { *out_len = 0; }
        return std::ptr::null_mut();
    }
    let p = CStr::from_ptr(path).to_string_lossy().into_owned();
    match std::fs::read(&p) {
        Ok(bytes) => {
            let len = bytes.len() as i32;
            let boxed = bytes.into_boxed_slice();
            *out_len = len;
            Box::into_raw(boxed) as *mut u8
        }
        Err(e) => {
            log::debug!("file_util_read_file_rust: failed to read '{}': {}", p, e);
            *out_len = 0;
            std::ptr::null_mut()
        }
    }
}

// === file-util / EnvPathUtil FFI (ported from manifest_libs/file-util) ===

/// Return a pointer valid until the next call on the same thread. Callers copy
/// the string immediately (mirrors the C++ `static std::string` pattern).
fn cstr_static(s: String) -> *const c_char {
    thread_local! {
        static CACHE: std::cell::RefCell<Vec<CString>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }
    CACHE.with(|cache| {
        let mut v = cache.borrow_mut();
        v.push(CString::new(s).unwrap_or_else(|_| CString::new("").unwrap()));
        v.last().unwrap().as_ptr()
    })
}

unsafe fn cstr_to_string(p: *const c_char) -> Option<String> {
    if p.is_null() {
        None
    } else {
        Some(CStr::from_ptr(p).to_string_lossy().into_owned())
    }
}

#[no_mangle]
pub unsafe extern "C" fn file_util_get_parent(path: *const c_char) -> *const c_char {
    match cstr_to_string(path) {
        Some(p) => cstr_static(util::file_util::FileUtil::get_parent(&p)),
        None => std::ptr::null(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn file_util_mkdir_recursive(path: *const c_char) -> c_int {
    match cstr_to_string(path) {
        Some(p) => match util::file_util::FileUtil::mkdir_recursive(&p) {
            Ok(()) => 0,
            Err(e) => {
                log::debug!("file_util_mkdir_recursive: failed '{}': {}", p, e);
                -1
            }
        },
        None => -1,
    }
}

#[no_mangle]
pub extern "C" fn env_path_util_get_app_dir() -> *const c_char {
    cstr_static(util::file_util::EnvPathUtil::get_app_dir())
}

#[no_mangle]
pub extern "C" fn env_path_util_get_data_home() -> *const c_char {
    cstr_static(util::file_util::EnvPathUtil::get_data_home())
}

#[no_mangle]
pub unsafe extern "C" fn env_path_util_find_in_path(
    what: *const c_char,
    path: *const c_char,
    cwd: *const c_char,
) -> *const c_char {
    let what = match cstr_to_string(what) {
        Some(s) => s,
        None => return std::ptr::null(),
    };
    let path = cstr_to_string(path);
    let cwd = cstr_to_string(cwd);
    let result = match &path {
        Some(p) => util::file_util::EnvPathUtil::find_in_path_with(&what, p, cwd.as_deref()),
        None => util::file_util::EnvPathUtil::find_in_path(&what),
    };
    match result {
        Some(s) => cstr_static(s),
        None => std::ptr::null(),
    }
}

#[no_mangle]
pub unsafe extern "C" fn arrays_copy_of_range_rust(
    data: *const c_void,
    source_len: i32,
    offset: i32,
    len: i32,
    out_len: *mut i32,
) -> *mut u8 {
    if !out_len.is_null() {
        *out_len = 0;
    }
    if source_len < 0 || offset < 0 || len < 0 {
        return std::ptr::null_mut();
    }
    let source_len = source_len as usize;
    let offset = offset as usize;
    let len = len as usize;
    if offset.checked_add(len).is_none() {
        return std::ptr::null_mut();
    }
    // Never form a pointer past the allocation, even when `offset >= source_len`
    // (guard-page tests pass pointers whose next page is PROT_NONE).
    let copy_len = if offset < source_len {
        len.min(source_len - offset)
    } else {
        0
    };
    if copy_len > 0 && data.is_null() {
        return std::ptr::null_mut();
    }
    let mut result = vec![0u8; len];
    if copy_len > 0 {
        let ptr = (data as *const u8).add(offset);
        std::ptr::copy_nonoverlapping(ptr, result.as_mut_ptr(), copy_len);
    }
    let result = result.into_boxed_slice();
    if !out_len.is_null() {
        *out_len = result.len() as i32;
    }
    Box::into_raw(result) as *mut u8
}

// ============================================================
// JNI native symbol resolver for Rust JniSupport
// ============================================================

static JNI_GAME_HANDLE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

#[no_mangle]
pub extern "C" fn jni_set_game_handle(handle: *mut c_void) {
    JNI_GAME_HANDLE.store(handle, Ordering::SeqCst);
}

#[no_mangle]
pub unsafe extern "C" fn jni_resolve_symbol(sym: *const c_char) -> *mut c_void {
    // First try the host process (our own binary) — this finds native methods
    // exported from Rust modules (main_activity.rs, jni/xbox_live.rs, …).
    let host = libc::dlsym(std::ptr::null_mut(), sym);
    if !host.is_null() {
        return host;
    }
    // Then try the game library (libminecraftpe.so)
    let handle = JNI_GAME_HANDLE.load(Ordering::SeqCst);
    if handle.is_null() { return std::ptr::null_mut(); }
    linker::mcpelauncher_dispatch_dlsym(handle, sym)
}
