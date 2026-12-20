use std::ffi::{c_char, c_void, CString, CStr};
use x11::xlib::*;

use crate::eglut::egl::*;
use crate::eglut::state::*;
use crate::eglut::xinput::*;

pub(crate) unsafe fn eglut_init_inner(dpy_ptr: *mut *mut Display) {
    eprintln!("eglut_init_inner: starting...");
    setlocale(0x6, c"".as_ptr());
    eprintln!("eglut_init_inner: setlocale done");
    STATE.init_time = now_ms();
    let dpy_name = std::ptr::null();
    eprintln!("eglut_init_inner: opening display...");
    let dpy = XOpenDisplay(dpy_name);
    eprintln!("eglut_init_inner: XOpenDisplay returned {:p}", dpy);
    if dpy.is_null() {
        eglutFatalError(b"eglutInit: XOpenDisplay failed\n");
        return;
    }
    *dpy_ptr = dpy;
    STATE.display = dpy;
    let screen = XDefaultScreen(dpy);
    let root = XRootWindow(dpy, screen);
    eprintln!("eglut_init_inner: eglGetDisplay...");
    let egl_dpy = eglGetDisplay(dpy as *mut Display);
    eprintln!("eglut_init_inner: eglGetDisplay returned {:p}", egl_dpy);
    if egl_dpy.is_null() {
        eglutFatalError(b"eglutInit: eglGetDisplay failed\n");
        return;
    }
    STATE.egl_dpy = egl_dpy;
    let mut ver_major: EGLint = 0;
    let mut ver_minor: EGLint = 0;
    eprintln!("eglut_init_inner: eglInitialize...");
    let ok = eglInitialize(egl_dpy, &mut ver_major, &mut ver_minor);
    eprintln!("eglut_init_inner: eglInitialize returned {}", ok);
    if ok == EGL_FALSE {
        eglutFatalError(b"eglutInit: eglInitialize failed\n");
        return;
    }
    if STATE.verbose {
        let s = eglQueryString(egl_dpy, 0x3029);
        if !s.is_null() {
            let st = CStr::from_ptr(s).to_string_lossy().into_owned();
            println!("libegl vendor: {:?}", st);
        }
        let s = eglQueryString(egl_dpy, 0x302A);
        if !s.is_null() {
            let st = CStr::from_ptr(s).to_string_lossy().into_owned();
            println!("libegl version: {:?}", st);
        }
    }
    println!("eglutInit: dpy={:?} screen={} root={:x} egl_dpy={:?} ver={}.{}",
             dpy, screen, root, egl_dpy, ver_major, ver_minor);

    eprintln!("eglut_init_inner: initializing atoms...");
    {
        let mut names: [*mut c_char; 10] = [
            "XdndDrop\0".as_ptr() as *mut c_char,
            "XdndTypeList\0".as_ptr() as *mut c_char,
            "XdndSelection\0".as_ptr() as *mut c_char,
            "XdndEnter\0".as_ptr() as *mut c_char,
            "XdndPosition\0".as_ptr() as *mut c_char,
            "XdndStatus\0".as_ptr() as *mut c_char,
            "XdndLeave\0".as_ptr() as *mut c_char,
            "XdndFinished\0".as_ptr() as *mut c_char,
            "XdndActionCopy\0".as_ptr() as *mut c_char,
            "text/uri-list\0".as_ptr() as *mut c_char,
        ];
        let mut atoms: [u64; 10] = [0; 10];
        let ok = unsafe { x11::xlib::XInternAtoms(dpy, names.as_mut_ptr(), 10, 0, atoms.as_mut_ptr() as *mut u64) };
        if ok != 0 {
            STATE.xdnd_drop = atoms[0];
            STATE.xdnd_type_list = atoms[1];
            STATE.xdnd_selection = atoms[2];
            STATE.xdnd_enter = atoms[3];
            STATE.xdnd_position = atoms[4];
            STATE.xdnd_status = atoms[5];
            STATE.xdnd_leave = atoms[6];
            STATE.xdnd_finished = atoms[7];
            STATE.xdnd_action_copy = atoms[8];
            STATE.xtext_uri_list = atoms[9];
        } else {
            // fallback per-atom
            STATE.xdnd_drop = XInternAtom(dpy, "XdndDrop\0".as_ptr() as *const c_char, 0);
            STATE.xdnd_type_list = XInternAtom(dpy, "XdndTypeList\0".as_ptr() as *const c_char, 0);
            STATE.xdnd_selection = XInternAtom(dpy, "XdndSelection\0".as_ptr() as *const c_char, 0);
            STATE.xdnd_enter = XInternAtom(dpy, "XdndEnter\0".as_ptr() as *const c_char, 0);
            STATE.xdnd_position = XInternAtom(dpy, "XdndPosition\0".as_ptr() as *const c_char, 0);
            STATE.xdnd_status = XInternAtom(dpy, "XdndStatus\0".as_ptr() as *const c_char, 0);
            STATE.xdnd_leave = XInternAtom(dpy, "XdndLeave\0".as_ptr() as *const c_char, 0);
            STATE.xdnd_finished = XInternAtom(dpy, "XdndFinished\0".as_ptr() as *const c_char, 0);
            STATE.xdnd_action_copy = XInternAtom(dpy, "XdndActionCopy\0".as_ptr() as *const c_char, 0);
            STATE.xtext_uri_list = XInternAtom(dpy, "text/uri-list\0".as_ptr() as *const c_char, 0);
        }
    }
    eprintln!("eglut_init_inner: atoms done");

    XINPUT_RT = Some(XInputRuntime { xi2_available: false });
}

pub(crate) unsafe fn eglutChooseConfig(api_mask: i32, attribs_surface_type: EGLint) -> EGLConfig {
    let dpy = STATE.egl_dpy;
    let mut renderable_type = 0;
    let mut api = EGL_OPENGL_ES_API;
    if (api_mask & EGLUT_OPENGL_BIT) != 0 {
        renderable_type = EGL_OPENGL_BIT;
        api = EGL_OPENGL_API;
    } else if (api_mask & EGLUT_OPENGL_ES2_BIT) != 0 {
        renderable_type = EGL_OPENGL_ES2_BIT;
    } else if (api_mask & EGLUT_OPENGL_ES1_BIT) != 0 {
        renderable_type = EGL_OPENGL_ES_BIT;
    }
    if (api_mask & EGLUT_OPENVG_BIT) != 0 {
        renderable_type = EGL_OPENVG_BIT;
        api = EGL_OPENVG_API;
    }
    eglBindAPI(api);
    // Match upstream eglut: min channel sizes + 8-bit stencil (RenderDragon UI/post
    // paths often need a stencil attachment; without it draws can stay black).
    let attribs: [EGLint; 17] = [
        EGL_SURFACE_TYPE, attribs_surface_type,
        EGL_RED_SIZE, 1, EGL_GREEN_SIZE, 1, EGL_BLUE_SIZE, 1, EGL_ALPHA_SIZE, 1,
        EGL_DEPTH_SIZE, 1,
        EGL_STENCIL_SIZE, 8,
        EGL_RENDERABLE_TYPE, renderable_type,
        EGL_NONE,
    ];
    let mut config: EGLConfig = std::ptr::null_mut();
    let mut num_config: EGLint = 0;
    eglChooseConfig(dpy, attribs.as_ptr(), &mut config, 1, &mut num_config);
    if num_config == 0 {
        // Fallback without stencil (some drivers)
        let attribs_fb: [EGLint; 15] = [
            EGL_SURFACE_TYPE, attribs_surface_type,
            EGL_RED_SIZE, 1, EGL_GREEN_SIZE, 1, EGL_BLUE_SIZE, 1, EGL_ALPHA_SIZE, 1,
            EGL_DEPTH_SIZE, 1,
            EGL_RENDERABLE_TYPE, renderable_type,
            EGL_NONE,
        ];
        eglChooseConfig(dpy, attribs_fb.as_ptr(), &mut config, 1, &mut num_config);
        if num_config == 0 {
            println!("eglutInit: no matching EGL config found");
            eglChooseConfig(dpy, attribs.as_ptr(), std::ptr::null_mut(), 0, &mut num_config);
            println!("  ... total matching configs: {}", num_config);
        } else {
            println!("eglutInit: using fallback EGL config without stencil");
        }
    }
    let mut vid: EGLint = 0;
    eglGetConfigAttrib(dpy, config, EGL_NATIVE_VISUAL_ID, &mut vid);
    if vid != 0 {
        XVisualInfo { visual: std::ptr::null_mut(), visualid: vid as u64, ..std::mem::zeroed() };
    } else {
        println!("eglutInit: EGLConfig has no native visual (non-native config)");
    }
    config
}

#[no_mangle]
pub unsafe extern "C" fn eglutNativeInitWindow(dpy: *mut Display, xwin: Window, width: i32, height: i32) {
    STATE.display = dpy;
    let egl_dpy = eglGetDisplay(dpy);
    if egl_dpy.is_null() { return; }
    STATE.egl_dpy = egl_dpy;
    let mut ver_major = 0; let mut ver_minor = 0;
    eglInitialize(egl_dpy, &mut ver_major, &mut ver_minor);
    STATE.api_mask = EGLUT_OPENGL_ES2_BIT;
    let config = eglutChooseConfig(STATE.api_mask, EGL_WINDOW_BIT);
    let context = eglCreateContext(egl_dpy, config, EGL_NO_CONTEXT, [EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE].as_ptr());
    let surface = eglCreateWindowSurface(egl_dpy, config, xwin as EGLNativeWindowType, [EGL_NONE].as_ptr());
    STATE.current_window = Some(Box::new(EglutWindow {
        xwin, width, height, x: 0, y: 0,
        context, surface, config,
        reshape_cb: None, display_cb: None, keyboard_cb: None, drop_cb: None,
        special_cb: None, paste_cb: None, mouse_cb: None, mouse_raw_cb: None,
        mouse_button_cb: None, touch_start_cb: None, touch_update_cb: None,
        touch_end_cb: None, focus_cb: None, close_cb: None, keyboardstate: 0,
    }));
    STATE.current_xwin = xwin;
    STATE.num_windows = 1;
    crate::rust_bridge::fake_window_set_size(width, height);
    eglMakeCurrent(egl_dpy, surface, surface, context);
    eglSwapInterval(egl_dpy, if crate::settings::mc_settings_get_vsync() { 1 } else { 0 });
}

#[no_mangle]
pub unsafe extern "C" fn eglutDestroyWindow() {
    if let Some(win) = STATE.current_window.take() {
        let dpy = STATE.egl_dpy;
        eglMakeCurrent(dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
        eglDestroySurface(dpy, win.surface);
        eglDestroyContext(dpy, win.context);
        XDestroyWindow(STATE.display, win.xwin);
    }
}

#[no_mangle]
pub unsafe extern "C" fn eglutFini() {
    eglutDestroyWindow();
    let dpy = STATE.egl_dpy;
    eglTerminate(dpy);
    if !STATE.display.is_null() {
        XCloseDisplay(STATE.display);
    }
    STATE.display = std::ptr::null_mut();
}

#[no_mangle]
pub unsafe extern "C" fn eglutShowWindow() {
    if let Some(win) = &STATE.current_window {
        XMapRaised(STATE.display, win.xwin);
    }
    // First window: register gamepad stack + report already-connected gamepads
    // (replaces EGLUTWindow::show → addWindowToGamepadManager).
    crate::gamepad::add_window();
}

/// Match upstream eglut: `eglutMakeCurrent(int win)`. win == -1 unbinds.
/// GameWindow::makeCurrent calls this with winId or -1.
#[no_mangle]
pub unsafe extern "C" fn eglutMakeCurrent(win: i32) {
    if win < 0 {
        eglMakeCurrent(STATE.egl_dpy, EGL_NO_SURFACE, EGL_NO_SURFACE, EGL_NO_CONTEXT);
        return;
    }
    if let Some(w) = &STATE.current_window {
        if !w.surface.is_null() && !w.context.is_null() {
            let ok = eglMakeCurrent(STATE.egl_dpy, w.surface, w.surface, w.context);
            if ok == EGL_FALSE {
                eprintln!(
                    "eglutMakeCurrent: eglMakeCurrent failed for win={} surf={:p} ctx={:p}",
                    win, w.surface, w.context
                );
            }
        } else {
            eprintln!(
                "eglutMakeCurrent: null surface/context surf={:p} ctx={:p}",
                w.surface, w.context
            );
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn eglutGetWindowWidth() -> i32 {
    STATE.current_window.as_ref().map(|w| w.width).unwrap_or(0)
}

#[no_mangle]
pub unsafe extern "C" fn eglutGetWindowHeight() -> i32 {
    STATE.current_window.as_ref().map(|w| w.height).unwrap_or(0)
}

#[no_mangle]
pub unsafe extern "C" fn eglutGetWindowX() -> i32 {
    STATE.current_window.as_ref().map(|w| w.x).unwrap_or(0)
}

#[no_mangle]
pub unsafe extern "C" fn eglutGetWindowY() -> i32 {
    STATE.current_window.as_ref().map(|w| w.y).unwrap_or(0)
}

#[no_mangle]
pub unsafe extern "C" fn eglutGetWindowSize(w: *mut i32, h: *mut i32) {
    if let Some(win) = &STATE.current_window {
        *w = win.width; *h = win.height;
    }
}

#[no_mangle]
pub unsafe extern "C" fn eglutGetWindowPos(x: *mut i32, y: *mut i32) {
    if let Some(win) = &STATE.current_window {
        *x = win.x; *y = win.y;
    }
}

#[no_mangle]
pub unsafe extern "C" fn eglutPostRedisplay() {
    STATE.redisplay = true;
}

#[no_mangle]
pub unsafe extern "C" fn eglutSwapBuffers() {
    let dpy = STATE.egl_dpy;
    let surface = STATE.current_window.as_ref().map(|w| w.surface).unwrap_or(std::ptr::null_mut());
    if !surface.is_null() {
        // Mesa's DRI3 swap waits in xcb_wait_for_special_event for the
        // PresentCompleteNotify event on the display's XCB connection. The
        // event loop polls the same connection through Xlib (XPending /
        // XNextEvent); if Xlib reads and consumes the Present event while
        // Mesa waits for it, the render thread blocks forever holding the
        // game's render mutex and the whole game freezes mid-startup (empty
        // server list). Serialize the swap with the Xlib event loop via the
        // display lock so Xlib cannot read the socket during a swap.
        let xdpy = STATE.display;
        if !xdpy.is_null() {
            XLockDisplay(xdpy);
        }
        eglSwapBuffers(dpy, surface);
        if !xdpy.is_null() {
            XUnlockDisplay(xdpy);
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn eglutSwapInterval(interval: i32) {
    eglSwapInterval(STATE.egl_dpy, interval);
}

#[no_mangle]
pub unsafe extern "C" fn eglutGetWindow() -> u64 {
    STATE.current_xwin
}

#[no_mangle]
pub unsafe extern "C" fn eglutSetWindowTitle(title: *const c_char) {
    if let Some(win) = &STATE.current_window {
        let s = CStr::from_ptr(title).to_string_lossy();
        XStoreName(STATE.display, win.xwin, CString::new(s.as_ref()).unwrap().as_ptr());
        let wm_hints = XAllocWMHints();
        if !wm_hints.is_null() {
            (*wm_hints).flags = 1 << 1 | 1 << 0;
            (*wm_hints).input = 1;
            (*wm_hints).initial_state = 1;
            XSetWMHints(STATE.display, win.xwin, wm_hints);
            XFree(wm_hints as *mut c_void);
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn eglutGetDisplay() -> *mut Display {
    STATE.display
}

unsafe fn eglutFatalError(msg: &[u8]) {
    eglutError(msg.as_ptr() as *const c_char);
}

#[no_mangle]
pub unsafe extern "C" fn eglutError(msg: *const c_char) {
    let s = CStr::from_ptr(msg).to_string_lossy();
    eprint!("{}", s);
}

#[no_mangle]
pub unsafe extern "C" fn eglutGetWindowContext() -> EGLContext {
    STATE.current_window.as_ref().map(|w| w.context).unwrap_or(std::ptr::null_mut())
}
