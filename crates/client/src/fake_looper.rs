//! Rust `FakeLooper`.
//!
//! Rust owns all looper state (per-thread `LooperState`), the `libandroid.so`
//! looper hooks, and the `prepare` orchestration that was split across
//! `fake_looper_stub.cpp` + the 17 `fake_looper_*` extern "C" helpers. The
//! window token (the game's `ANativeWindow`/`GameWindow*`) is the Rust eglut
//! X11 window id, owned by `crate::game_window`.
//!
//! The `FakeInputQueue` is a Rust-owned `Box` stored in `LooperState`; the
//! game-visible `AInputQueue*` handed to `JniSupport::onWindowCreated` IS that
//! pointer, and the `libandroid.so` input hooks in `fake_inputqueue.rs`
//! resolve it by identity cast.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};

#[derive(Copy, Clone)]
#[repr(C)]
struct EventEntry {
    fd: i32,
    ident: i32,
    events: i32,
    data: *mut c_void,
    callback: *mut c_void,
}

impl EventEntry {
    const fn invalid() -> Self {
        EventEntry { fd: 0, ident: -1, events: 0, data: std::ptr::null_mut(), callback: std::ptr::null_mut() }
    }
    fn is_valid(&self) -> bool {
        self.ident != -1
    }
    unsafe fn fill(&self, out_fd: *mut i32, out_data: *mut *mut c_void) {
        if !out_fd.is_null() {
            *out_fd = self.fd;
        }
        if !out_data.is_null() {
            *out_data = self.data;
        }
    }
}

/// Per-thread looper state (replaces `thread_local std::unique_ptr<FakeLooper>`).
#[derive(Clone)]
struct LooperState {
    prepared: bool,
    window: *mut c_void,
    window_callbacks: *mut c_void,
    input_queue: *mut crate::fake_inputqueue::FakeInputQueue,
    android_events: Vec<EventEntry>,
    input_entry: EventEntry,
    text_input: bool,
}

/// Mirrors `FakeLooper::~FakeLooper`: unregister core patches, destroy the
/// WindowCallbacks box, and free the Rust input queue. The GameWindow itself
/// is owned by the process-global token in `crate::game_window`.
impl Drop for LooperState {
    fn drop(&mut self) {
        unsafe {
            crate::core_patches::core_patches_set_game_window(std::ptr::null_mut());
            if !self.window_callbacks.is_null() {
                crate::core_patches::core_patches_set_game_window_callbacks(std::ptr::null_mut());
                crate::window_callbacks::window_callbacks_destroy(self.window_callbacks);
            }
            if !self.input_queue.is_null() {
                crate::fake_inputqueue::mc_fake_input_queue_destroy(self.input_queue);
            }
        }
    }
}

thread_local! {
    static CURRENT: RefCell<Option<LooperState>> = const { RefCell::new(None) };
}

// Matches android/looper.h — NOT -1 (that is ALOOPER_POLL_WAKE).
const ALOOPER_POLL_CALLBACK: i32 = -2;
const ALOOPER_POLL_TIMEOUT: i32 = -3;

/// Stable non-null token returned to the game from `ALooper_prepare` (the
/// hooks ignore the looper argument and use thread-local state instead).
static LOOPER_SENTINEL: u8 = 0;

/// Process-global Rust JniSupport pointer (replaces `g_rust_jni_support` in
/// jni_bridge_stub.cpp). Set once during startup via `fake_looper_set_rust_jni_support`
/// (now defined in Rust); used by `prepare_impl` and the game-close hooks.
static G_RUST_JNI_SUPPORT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());

/// Set the Rust JniSupport pointer (formerly the C++ `fake_looper_set_rust_jni_support`).
#[no_mangle]
pub extern "C" fn fake_looper_set_rust_jni_support(support: *mut c_void) {
    G_RUST_JNI_SUPPORT.store(support, Ordering::SeqCst);
}

pub(crate) fn rust_jni_support() -> *mut c_void {
    G_RUST_JNI_SUPPORT.load(Ordering::SeqCst)
}

/// Game-close hook body (replaces the C++ `fake_looper_finish` /
/// `fake_looper_on_game_activity_close`, which resolved the Baron MainActivity
/// and called its `quitCallback`). Routes to the Rust game-exit path
/// (`jni_support_request_exit_game`), mirroring C++ `quitCallback = requestExitGame`.
pub(crate) unsafe fn game_finish() {
    let support = rust_jni_support();
    if !support.is_null() {
        crate::jni_support::jni_support_request_exit_game(support);
    }
}

/// Active WindowCallbacks token for the current thread, resolved from looper
/// state. Used by `window_callbacks.rs` eglut trampolines (which run on the
/// same game thread that called `prepare`/`pollAll`).
pub fn current_callbacks() -> *mut c_void {
    CURRENT.with(|c| {
        c.borrow()
            .as_ref()
            .map(|s| s.window_callbacks)
            .unwrap_or(std::ptr::null_mut())
    })
}

/// Insert all `libandroid.so` looper hooks into the symbol map. Called from
/// `startup::setup_android_hooks`.
pub unsafe fn mc_register_fake_looper_hooks(map: &mut HashMap<String, *mut c_void>) {
    map.insert("ALooper_prepare".to_string(), fake_looper_hook_prepare as *mut c_void);
    map.insert("ALooper_forThread".to_string(), fake_looper_hook_for_thread as *mut c_void);
    map.insert("ALooper_acquire".to_string(), fake_looper_hook_acquire as *mut c_void);
    map.insert("ALooper_release".to_string(), fake_looper_hook_release as *mut c_void);
    map.insert("ALooper_wake".to_string(), fake_looper_hook_wake as *mut c_void);
    map.insert("ALooper_removeFd".to_string(), fake_looper_hook_remove_fd as *mut c_void);
    map.insert("ALooper_addFd".to_string(), fake_looper_hook_add_fd as *mut c_void);
    map.insert("ALooper_pollAll".to_string(), fake_looper_hook_poll_all as *mut c_void);
    map.insert("ALooper_pollOnce".to_string(), fake_looper_hook_poll_once as *mut c_void);
    map.insert("AInputQueue_attachLooper".to_string(), fake_looper_hook_attach_input_queue as *mut c_void);
    map.insert("ANativeActivity_finish".to_string(), fake_looper_hook_finish as *mut c_void);
}

#[no_mangle]
pub unsafe extern "C" fn fake_looper_hook_prepare() -> *mut c_void {
    prepare_impl()
}

/// `ALooper_forThread` returns the thread's looper token without preparing it.
/// The game's `GameActivity_initializeNativeCode` calls this before
/// `GameActivity_onCreate` (which calls `ALooper_prepare`), so the token must
/// match the one `prepare_impl` later hands out.
unsafe extern "C" fn fake_looper_hook_for_thread() -> *mut c_void {
    ensure_looper_unprepared();
    &LOOPER_SENTINEL as *const u8 as *mut c_void
}

unsafe fn ensure_looper_unprepared() {
    CURRENT.with(|c| {
        let mut cur = c.borrow_mut();
        if cur.is_none() {
            *cur = Some(LooperState {
                prepared: false,
                window: std::ptr::null_mut(),
                window_callbacks: std::ptr::null_mut(),
                input_queue: std::ptr::null_mut(),
                android_events: Vec::new(),
                input_entry: EventEntry::invalid(),
                text_input: false,
            });
        }
    });
}

unsafe extern "C" fn fake_looper_hook_acquire(_looper: *mut c_void) {}
unsafe extern "C" fn fake_looper_hook_release(_looper: *mut c_void) {}
unsafe extern "C" fn fake_looper_hook_wake(_looper: *mut c_void) {}
unsafe extern "C" fn fake_looper_hook_remove_fd(_looper: *mut c_void, _fd: i32) -> i32 { 0 }

#[no_mangle]
pub unsafe extern "C" fn fake_looper_hook_add_fd(
    _looper: *mut c_void, fd: i32, ident: i32, events: i32,
    callback: *mut c_void, data: *mut c_void,
) -> i32 {
    add_fd_impl(fd, ident, events, callback, data)
}

#[no_mangle]
pub unsafe extern "C" fn fake_looper_hook_poll_all(
    timeout: i32, out_fd: *mut i32, out_events: *mut i32, out_data: *mut *mut c_void,
) -> i32 {
    poll_all_impl(timeout, out_fd, out_events, out_data)
}

#[no_mangle]
pub unsafe extern "C" fn fake_looper_hook_poll_once(
    timeout: i32, out_fd: *mut i32, out_events: *mut i32, out_data: *mut *mut c_void,
) -> i32 {
    poll_all_impl(timeout, out_fd, out_events, out_data)
}

#[no_mangle]
pub unsafe extern "C" fn fake_looper_hook_attach_input_queue(
    _queue: *mut c_void, _looper: *mut c_void, ident: i32,
    callback: *mut c_void, data: *mut c_void,
) {
    attach_input_queue_impl(ident, callback, data)
}

#[no_mangle]
pub unsafe extern "C" fn fake_looper_hook_finish(_native: *mut c_void) {
    game_finish()
}

/// C-linkage thunk for the `GameActivity_finish` hook (minecraft_load.rs).
/// Replaces the C++ `fake_looper_on_game_activity_close`, which resolved the
/// Baron MainActivity from `ga->vm` and called its `quitCallback`.
#[no_mangle]
pub unsafe extern "C" fn fake_looper_on_game_activity_close(_native: *mut c_void) {
    game_finish()
}

// --- Rust implementation of prepare ---

/// Replaces `FakeLooper::initializeWindow` + the `fake_looper_prepare_begin` /
/// `fake_looper_notify_window_created` / `fake_looper_create_window_callbacks` /
/// `fake_looper_register_core_patches` / `fake_looper_show_window` /
/// `fake_looper_window_make_current` C++ helpers.
unsafe fn prepare_impl() -> *mut c_void {
    let (window, queue) = CURRENT.with(|c| {
        let mut cur = c.borrow_mut();
        if cur.as_ref().is_some_and(|s| s.prepared) {
            panic!("Looper already prepared");
        }
        if cur.is_none() {
            *cur = Some(LooperState {
                prepared: false,
                window: std::ptr::null_mut(),
                window_callbacks: std::ptr::null_mut(),
                input_queue: std::ptr::null_mut(),
                android_events: Vec::new(),
                input_entry: EventEntry::invalid(),
                text_input: false,
            });
        }
        let window = initialize_window();
        let queue = crate::fake_inputqueue::mc_fake_input_queue_create();
        let state = cur.as_mut().unwrap();
        state.prepared = true;
        state.window = window;
        state.input_queue = queue;
        (window, queue)
    });

    let rust_support = rust_jni_support();
    if !rust_support.is_null() {
        crate::jni_support::jni_support_set_looper_running(rust_support, 1);
        crate::jni_support::jni_support_on_window_created(rust_support, window, queue as *mut c_void);
    }

    let callbacks = crate::window_callbacks::window_callbacks_create(
        window,
        rust_support,
        queue as *mut c_void,
    );
    CURRENT.with(|c| {
        c.borrow_mut().as_mut().unwrap().window_callbacks = callbacks;
    });
    crate::window_callbacks::window_callbacks_register(callbacks);

    crate::core_patches::core_patches_set_game_window(window);
    crate::core_patches::core_patches_set_game_window_callbacks(callbacks);

    crate::game_window::mc_window_show(window);
    crate::game_window::game_window_make_current(window, 0);

    &LOOPER_SENTINEL as *const u8 as *mut c_void
}

/// Mirrors `FakeLooper::initializeWindow`:
/// - the process-lifetime window token from `mc_create_window_and_setup_graphics`
///   (via `mc_get_window_token`), or
/// - the fallback window created by `mc_create_default_window`
///   (loads gamepad mappings first, like the C++ path did).
unsafe fn initialize_window() -> *mut c_void {
    let token = crate::game_window::mc_get_window_token();
    if !token.is_null() {
        return token;
    }
    crate::game_window::mc_create_default_window()
}

// --- Rust implementations of addFd, attachInputQueue, pollAll ---

unsafe fn add_fd_impl(fd: i32, ident: i32, events: i32, callback: *mut c_void, data: *mut c_void) -> i32 {
    ensure_looper_unprepared();
    CURRENT.with(|c| {
        let mut cur = c.borrow_mut();
        match cur.as_mut() {
            Some(s) => {
                s.android_events.push(EventEntry { fd, ident, events, data, callback });
                1
            }
            None => -1,
        }
    })
}

unsafe fn attach_input_queue_impl(ident: i32, callback: *mut c_void, data: *mut c_void) {
    if !callback.is_null() {
        panic!("callback is not supported");
    }
    CURRENT.with(|c| {
        let mut cur = c.borrow_mut();
        match cur.as_mut() {
            Some(s) => {
                if s.input_entry.is_valid() {
                    panic!("attachInputQueue already called on this looper");
                }
                s.input_entry = EventEntry { fd: -1, ident, events: 0, data, callback: std::ptr::null_mut() };
            }
            None => panic!("looper not prepared"),
        }
    });
}

/// True when the game requested text input. Reads the Rust `TextInputHandler`
/// global (replaces `FakeLooper::getJniSupport()->getTextInputHandler()`).
fn text_input_enabled() -> bool {
    let h = unsafe { crate::jnivm_globals::jnivm_get_text_input_handler() };
    if h.is_null() {
        return false;
    }
    unsafe { crate::text_input_handler::text_input_handler_is_enabled(h) }
}

/// Updates the text-input latch; returns `Some(enabled)` when the state
/// changed (and the caller should start/stop window text input), else `None`.
fn sync_text_input(state: &mut LooperState, enabled: bool) -> Option<bool> {
    if state.text_input != enabled {
        state.text_input = enabled;
        Some(enabled)
    } else {
        None
    }
}

unsafe fn poll_all_impl(_timeout: i32, out_fd: *mut i32, out_events: *mut i32, out_data: *mut *mut c_void) -> i32 {
    let (callbacks, window) = CURRENT.with(|c| {
        let cur = c.borrow();
        match cur.as_ref() {
            Some(s) => (s.window_callbacks, s.window),
            None => (std::ptr::null_mut(), std::ptr::null_mut()),
        }
    });

    if !callbacks.is_null() {
        crate::window_callbacks::window_callbacks_start_send_events(callbacks);
    }

    let text_input_enabled = text_input_enabled();
    let action = CURRENT.with(|c| {
        let mut cur = c.borrow_mut();
        match cur.as_mut() {
            Some(s) => sync_text_input(s, text_input_enabled),
            None => None,
        }
    });
    if let Some(enabled) = action {
        if !window.is_null() {
            if enabled {
                crate::game_window::fake_looper_window_start_text_input(window);
            } else {
                crate::game_window::fake_looper_window_stop_text_input(window);
            }
        }
    }

    let (events, ie, queue) = CURRENT.with(|c| {
        let cur = c.borrow();
        let s = cur.as_ref();
        (
            s.map(|s| s.android_events.clone()).unwrap_or_default(),
            s.map(|s| s.input_entry),
            s.map(|s| s.input_queue),
        )
    });

    // 1. Check android event fds (non-blocking poll with timeout=0).
    // Callback entries run their callback and keep scanning; entries without
    // a callback return directly with ident/fd/data (matching FakeLooper).
    let mut has_callback = false;
    for ae in &events {
        if !ae.is_valid() {
            continue;
        }
        let mut fds = libc::pollfd {
            fd: ae.fd,
            events: ae.events as i16,
            revents: 0,
        };
        if libc::poll(&mut fds, 1, 0) > 0 {
            if !ae.callback.is_null() {
                let cb: unsafe extern "C" fn(i32, i32, *mut c_void) =
                    std::mem::transmute(ae.callback);
                cb(ae.fd, ae.events, ae.data);
                has_callback = true;
            } else {
                ae.fill(out_fd, out_data);
                if !out_events.is_null() {
                    *out_events = fds.revents as i32;
                }
                return ae.ident;
            }
        }
    }

    // 2. Check input queue for pending events
    if let Some(ie) = ie {
        if ie.is_valid() {
            if let Some(q) = queue {
                if !q.is_null() && (&*q).has_events() {
                    ie.fill(out_fd, out_data);
                    return ie.ident;
                }
            }
        }
    }

    // 3. Drain X11 events into the input queue
    if !window.is_null() {
        crate::game_window::fake_looper_window_poll_events(window);
    }
    if !callbacks.is_null() {
        crate::window_callbacks::window_callbacks_mark_requeue_gamepad(callbacks);
    }
    if has_callback {
        ALOOPER_POLL_CALLBACK
    } else {
        ALOOPER_POLL_TIMEOUT
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_state(f: impl FnOnce(&mut LooperState)) {
        CURRENT.with(|c| {
            if c.borrow().is_none() {
                *c.borrow_mut() = Some(LooperState {
                    prepared: true,
                    window: std::ptr::null_mut(),
                    window_callbacks: std::ptr::null_mut(),
                    input_queue: std::ptr::null_mut(),
                    android_events: Vec::new(),
                    input_entry: EventEntry::invalid(),
                    text_input: false,
                });
            }
            f(c.borrow_mut().as_mut().unwrap());
        });
    }

    fn current() -> LooperState {
        CURRENT.with(|c| c.borrow().as_ref().unwrap().clone())
    }

    #[test]
    fn event_entry_fill_and_valid() {
        let e = EventEntry::invalid();
        assert!(!e.is_valid());
        let valid = EventEntry { fd: 7, ident: 5, events: 0, data: 3 as *mut c_void, callback: std::ptr::null_mut() };
        assert!(valid.is_valid());
        let mut out_fd = -1;
        let mut out_data: *mut c_void = std::ptr::null_mut();
        unsafe { valid.fill(&mut out_fd, &mut out_data) };
        assert_eq!(out_fd, 7);
        assert_eq!(out_data, 3 as *mut c_void);
    }

    #[test]
    fn add_fd_appends_events() {
        with_state(|_| {});
        unsafe {
            assert_eq!(add_fd_impl(1, 2, 3, std::ptr::null_mut(), std::ptr::null_mut()), 1);
            assert_eq!(add_fd_impl(4, 5, 6, std::ptr::null_mut(), std::ptr::null_mut()), 1);
        }
        let s = current();
        assert_eq!(s.android_events.len(), 2);
        assert!(s.android_events[0].is_valid());
        assert_eq!(s.android_events[0].fd, 1);
        assert_eq!(s.android_events[0].ident, 2);
    }

    #[test]
    fn attach_input_queue_sets_entry() {
        with_state(|s| s.input_entry = EventEntry::invalid());
        unsafe { attach_input_queue_impl(11, std::ptr::null_mut(), 5 as *mut c_void) };
        let s = current();
        let ie = s.input_entry;
        assert!(ie.is_valid());
        assert_eq!(ie.ident, 11);
        assert_eq!(ie.data, 5 as *mut c_void);
        assert_eq!(ie.fd, -1);
    }

    #[test]
    fn poll_all_empty_returns_timeout() {
        with_state(|_| {});
        unsafe {
            assert_eq!(
                poll_all_impl(0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()),
                ALOOPER_POLL_TIMEOUT
            );
        }
    }

    #[test]
    fn poll_all_returns_input_entry_when_queue_has_events() {
        let queue = unsafe { crate::fake_inputqueue::mc_fake_input_queue_create() };
        assert!(!queue.is_null());
        let key = crate::fake_inputqueue::FakeKeyEvent::new(1, 2, 0);
        unsafe { crate::fake_inputqueue::mc_fake_input_queue_add_key_event(queue, &key) };
        with_state(|s| {
            s.input_queue = queue;
            s.input_entry = EventEntry { fd: -1, ident: 42, events: 0, data: 0xdead as *mut c_void, callback: std::ptr::null_mut() };
        });
        let mut out_fd = -99;
        let mut out_data: *mut c_void = std::ptr::null_mut();
        let r = unsafe { poll_all_impl(0, &mut out_fd, std::ptr::null_mut(), &mut out_data) };
        assert_eq!(r, 42);
        assert_eq!(out_fd, -1);
        assert_eq!(out_data, 0xdead as *mut c_void);
    }

    #[test]
    fn poll_all_skips_invalid_android_fd() {
        // fd=-1 makes libc::poll return <= 0 (POLLNVAL/ignored), so the
        // android event is skipped and the input entry is returned instead.
        let queue = unsafe { crate::fake_inputqueue::mc_fake_input_queue_create() };
        let key = crate::fake_inputqueue::FakeKeyEvent::new(1, 2, 0);
        unsafe { crate::fake_inputqueue::mc_fake_input_queue_add_key_event(queue, &key) };
        with_state(|s| {
            s.android_events.push(EventEntry { fd: -1, ident: 7, events: 0, data: std::ptr::null_mut(), callback: std::ptr::null_mut() });
            s.input_queue = queue;
            s.input_entry = EventEntry { fd: -1, ident: 9, events: 0, data: std::ptr::null_mut(), callback: std::ptr::null_mut() };
        });
        let r = unsafe { poll_all_impl(0, std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) };
        assert_eq!(r, 9);
    }

    #[test]
    fn text_input_latch_transitions() {
        let mut s = LooperState {
            prepared: true,
            window: std::ptr::null_mut(),
            window_callbacks: std::ptr::null_mut(),
            input_queue: std::ptr::null_mut(),
            android_events: Vec::new(),
            input_entry: EventEntry::invalid(),
            text_input: false,
        };
        assert_eq!(sync_text_input(&mut s, true), Some(true));
        assert!(s.text_input);
        assert_eq!(sync_text_input(&mut s, true), None);
        assert_eq!(sync_text_input(&mut s, false), Some(false));
        assert!(!s.text_input);
    }
}
