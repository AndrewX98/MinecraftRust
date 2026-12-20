use std::io::Write;
use std::ffi::{c_char, c_int, c_long, c_void, CStr, CString};
use x11::xlib::*;

use crate::eglut::egl::*;
use crate::eglut::state::*;
use crate::eglut::window::{eglutChooseConfig, eglut_init_inner};

static mut INIT_WIN_W: i32 = 300;
static mut INIT_WIN_H: i32 = 300;
static mut INIT_CLASS_INSTANCE: Option<CString> = None;
static mut INIT_CLASS_NAME: Option<CString> = None;

#[no_mangle]
pub unsafe extern "C" fn eglutInitWindowSize(width: i32, height: i32) {
    INIT_WIN_W = width;
    INIT_WIN_H = height;
}

#[no_mangle]
pub unsafe extern "C" fn eglutInitAPIMask(mask: i32) {
    STATE.api_mask = mask;
}

#[no_mangle]
pub unsafe extern "C" fn eglutInitX11ClassInstanceName(value: *const c_char) {
    if value.is_null() {
        INIT_CLASS_INSTANCE = None;
    } else {
        INIT_CLASS_INSTANCE = Some(CStr::from_ptr(value).to_owned());
    }
}

#[no_mangle]
pub unsafe extern "C" fn eglutInitX11ClassName(value: *const c_char) {
    if value.is_null() {
        INIT_CLASS_NAME = None;
    } else {
        INIT_CLASS_NAME = Some(CStr::from_ptr(value).to_owned());
    }
}

#[no_mangle]
pub unsafe extern "C" fn eglutInit(argc: i32, _argv: *mut *mut c_char) {
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(&mut stderr, "eglutInit(Rust): ENTER argc={}", argc);
    if STATE.display.is_null() {
        let _ = writeln!(&mut stderr, "eglutInit(Rust): calling eglut_init_inner...");
        let mut dpy: *mut Display = std::ptr::null_mut();
        eglut_init_inner(&mut dpy);
        let _ = writeln!(&mut stderr, "eglutInit(Rust): init_inner done display={:p}", dpy);

    } else {
        let _ = writeln!(&mut stderr, "eglutInit(Rust): display already initialized");
    }
}

#[no_mangle]
pub unsafe extern "C" fn eglutCreateWindow(title: *const c_char) -> i32 {
    if STATE.display.is_null() {
        let mut dpy: *mut Display = std::ptr::null_mut();
        eglut_init_inner(&mut dpy);
    }
    let dpy = STATE.display;
    let screen = XDefaultScreen(dpy);
    let root = XRootWindow(dpy, screen);
    let width = INIT_WIN_W;
    let height = INIT_WIN_H;
    let egl_dpy = STATE.egl_dpy;
    let config = eglutChooseConfig(STATE.api_mask, EGL_WINDOW_BIT);

    // Create X11 window with visual matching the EGL config
    let mut vid: EGLint = 0;
    eglGetConfigAttrib(egl_dpy, config, EGL_NATIVE_VISUAL_ID, &mut vid);
    let (xwin, _cmap) = if vid != 0 {
        let mut vis_template: XVisualInfo = std::mem::zeroed();
        vis_template.visualid = vid as u64;
        let mut num_visuals: i32 = 0;
        let vis_info = XGetVisualInfo(dpy, VisualIDMask, &mut vis_template, &mut num_visuals);
        if !vis_info.is_null() {
            let mut attr: XSetWindowAttributes = std::mem::zeroed();
            attr.background_pixel = 0;
            attr.border_pixel = 0;
            attr.colormap = XCreateColormap(dpy, root, (*vis_info).visual, 0);
            attr.event_mask = ExposureMask | KeyPressMask | KeyReleaseMask
                | ButtonPressMask | ButtonReleaseMask | PointerMotionMask
                | FocusChangeMask | StructureNotifyMask;
            let mask = CWBackPixel | CWBorderPixel | CWColormap | CWEventMask;
            let w = XCreateWindow(dpy, root, 0, 0, width as u32, height as u32,
                                  0, (*vis_info).depth, InputOutput as u32, (*vis_info).visual,
                                  mask, &mut attr);
            XFree(vis_info as *mut c_void);
            (w, attr.colormap)
        } else {
            let w = XCreateSimpleWindow(dpy, root, 0, 0, width as u32, height as u32, 0, 0, 0);
            let event_masks = ExposureMask | KeyPressMask | KeyReleaseMask
                | ButtonPressMask | ButtonReleaseMask | PointerMotionMask
                | FocusChangeMask | StructureNotifyMask;
            XSelectInput(dpy, w, event_masks);
            (w, 0)
        }
    } else {
        let w = XCreateSimpleWindow(dpy, root, 0, 0, width as u32, height as u32, 0, 0, 0);
        let event_masks = ExposureMask | KeyPressMask | KeyReleaseMask
            | ButtonPressMask | ButtonReleaseMask | PointerMotionMask
            | FocusChangeMask | StructureNotifyMask;
        XSelectInput(dpy, w, event_masks);
        (w, 0)
    };

    let title_cstr = CString::new(CStr::from_ptr(title).to_string_lossy().as_ref()).unwrap();
    XStoreName(dpy, xwin, title_cstr.as_ptr());
    let mut wm_delete = XInternAtom(dpy, "WM_DELETE_WINDOW\0".as_ptr() as *const c_char, 0);
    XSetWMProtocols(dpy, xwin, &mut wm_delete, 1);
    XMapWindow(dpy, xwin);
    XFlush(dpy);
    // No MapNotify wait — fire-and-forget. eglCreateWindowSurface does not require
    // a mapped window per EGL spec; Mesa presents correctly after map. Drain any
    // immediately-queued ConfigureNotify without blocking (WM often sends size
    // synchronously). The WM's eventual ConfigureNotify is also handled in
    // eglut/event.rs:129. Register the actual size eagerly so the game never sees 0×0.
    let (mut width, mut height) = (width, height);
    while XPending(dpy) != 0 {
        let mut ev: XEvent = std::mem::zeroed();
        XNextEvent(dpy, &mut ev);
        if ev.get_type() == ConfigureNotify {
            let ce: &XConfigureEvent = ev.as_ref();
            width = ce.width;
            height = ce.height;
        }
    }
    crate::rust_bridge::fake_window_set_size(width, height);

    // Create EGL context + window surface on this (main) thread, matching upstream
    // eglut. FakeEGL will make this context current on the game thread via
    // GameWindow::makeCurrent → eglutMakeCurrent (same path as mcpelauncher-client).
    eglBindAPI(EGL_OPENGL_ES_API);
    let context = eglCreateContext(
        egl_dpy,
        config,
        EGL_NO_CONTEXT,
        [EGL_CONTEXT_CLIENT_VERSION, 2, EGL_NONE].as_ptr(),
    );
    let surface = eglCreateWindowSurface(
        egl_dpy,
        config,
        xwin as EGLNativeWindowType,
        [EGL_NONE].as_ptr(),
    );
    if context.is_null() || surface.is_null() {
        eprintln!(
            "eglutCreateWindow: EGL create failed ctx={:p} surf={:p}",
            context, surface
        );
    }
    // No eglMakeCurrent/SwapInterval here — game thread binds via
    // GameWindow::makeCurrent → eglutMakeCurrent (TLS per-thread). Avoids
    // Mesa EGL_BAD_ACCESS on multi-thread X11 and saves 2 driver roundtrips.

    let win_idx = STATE.num_windows;
    STATE.num_windows += 1;
    STATE.current_window = Some(Box::new(EglutWindow {
        xwin, width, height, x: 0, y: 0,
        context,
        surface,
        config,
        reshape_cb: None, display_cb: None, keyboard_cb: None, drop_cb: None,
        special_cb: None, paste_cb: None, mouse_cb: None, mouse_raw_cb: None,
        mouse_button_cb: None, touch_start_cb: None, touch_update_cb: None,
        touch_end_cb: None, focus_cb: None, close_cb: None, keyboardstate: 0,
    }));

    STATE.current_xwin = xwin;
    if !title.is_null() {
        let s = CStr::from_ptr(title).to_string_lossy();
        eprintln!("eglutCreateWindow: '{}' -> xwin={:x} idx={} egl_dpy={:p}",
                  s, xwin, win_idx, egl_dpy);
    }
    STATE.current_xwin = xwin;
    win_idx as i32
}

#[no_mangle]
pub unsafe extern "C" fn eglutScreenWidth() -> i32 {
    let dpy = STATE.display;
    if dpy.is_null() { return 1920; }
    let screen = XDefaultScreen(dpy);
    XDisplayWidth(dpy, screen)
}

#[no_mangle]
pub unsafe extern "C" fn eglutScreenHeight() -> i32 {
    let dpy = STATE.display;
    if dpy.is_null() { return 1080; }
    let screen = XDefaultScreen(dpy);
    XDisplayHeight(dpy, screen)
}

#[no_mangle]
pub unsafe extern "C" fn eglutSetWindowIcon(path: *const c_char) {
    if !path.is_null() {
        let s = CStr::from_ptr(path).to_string_lossy();
        println!("eglutSetWindowIcon: {}", s);
    }
}

#[no_mangle]
pub unsafe extern "C" fn eglutGet(param: i32) -> i32 {
    match param {
        0 => { // EGLUT_ELAPSED_TIME
            let now = now_ms();
            (now - STATE.init_time) as i32
        }
        1 => { // EGLUT_FULLSCREEN_MODE
            STATE.window_fullscreen
        }
        _ => 0,
    }
}

unsafe fn eglut_apply_fullscreen(fullscreen: bool) {
    let dpy = STATE.display;
    if dpy.is_null() {
        return;
    }
    let win = match &STATE.current_window {
        Some(w) => w.xwin,
        None => return,
    };
    let screen = XDefaultScreen(dpy);
    let root = XRootWindow(dpy, screen);
    let net_wm_state = XInternAtom(dpy, b"_NET_WM_STATE\0".as_ptr() as *const c_char, 0);
    let net_wm_state_fullscreen =
        XInternAtom(dpy, b"_NET_WM_STATE_FULLSCREEN\0".as_ptr() as *const c_char, 0);
    let action = if fullscreen { 1 } else { 0 }; // _NET_WM_STATE_ADD / _NET_WM_STATE_REMOVE

    // EWMH fullscreen request to the window manager. Without this the window
    // only flips our internal state and stays tiled/occluded; a hidden
    // XWayland window stops receiving frame callbacks, blocking Mesa DRI3
    // eglSwapBuffers in xcb_wait_for_special_event and freezing the game.
    let mut xev: XEvent = std::mem::zeroed();
    xev.client_message = XClientMessageEvent {
        type_: ClientMessage as c_int,
        serial: 0,
        send_event: 0,
        display: dpy,
        window: win,
        message_type: net_wm_state,
        format: 32,
        data: ClientMessageData::from([
            action as c_long,
            net_wm_state_fullscreen as c_long,
            0,
            1, // source indication: application
            0,
        ]),
    };
    XSendEvent(
        dpy,
        root,
        0,
        (SubstructureRedirectMask | SubstructureNotifyMask) as c_long,
        &mut xev,
    );
    XFlush(dpy);
}

#[no_mangle]
pub unsafe extern "C" fn eglutToggleFullscreen() {
    STATE.window_fullscreen = if STATE.window_fullscreen == FULLSCREEN { WINDOWED } else { FULLSCREEN };
    eglut_apply_fullscreen(STATE.window_fullscreen == FULLSCREEN);
}

#[no_mangle]
pub unsafe extern "C" fn eglutGetWindowHandle() -> u64 {
    STATE.current_xwin
}
