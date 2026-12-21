use libjnivm_sys::*;
use std::ffi::{c_char, c_void, CStr, CString};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Mutex, OnceLock};

const JNI_TRUE: jboolean = 1;

fn get_iface(env: *mut JNIEnv) -> *mut JNINativeInterface {
    if env.is_null() {
        return std::ptr::null_mut();
    }
    unsafe { *(env as *mut *mut JNINativeInterface) }
}

extern "C" {
    fn jnivm_get_storage_dir() -> *const c_char;
    fn jnivm_get_stbi_load_from_memory() -> *mut c_void;
    fn jnivm_get_stbi_image_free() -> *mut c_void;
    fn core_patches_hide_mouse_pointer();
    fn core_patches_show_mouse_pointer();
    fn eglutSetClipboardText(text: *const c_char);
    fn jnivm_get_text_input_handler() -> *mut c_void;
}

/// Mirrors C++ `MainActivity::ignoreNextHideKeyboard`: `updateTextboxText`
/// suppresses the next `hideKeyboard` (the game tears the IME down right after
/// updating the text), and `getCaretPosition`/`showKeyboard` clear it.
static IGNORE_NEXT_HIDE_KEYBOARD: AtomicBool = AtomicBool::new(false);

/// Mirrors C++ `MainActivity::lastChar` (set via `setLastChar`, read by
/// `getKeyFromKeyCode` on the launcher→game IME path).
static LAUNCHER_LAST_CHAR: AtomicI32 = AtomicI32::new(0);

pub fn set_launcher_last_char(sym: i32) {
    LAUNCHER_LAST_CHAR.store(sym, Ordering::Relaxed);
}

fn handler_mut() -> Option<&'static mut crate::text_input_handler::TextInputHandler> {
    let h = unsafe { jnivm_get_text_input_handler() };
    if h.is_null() {
        None
    } else {
        Some(unsafe { &mut *(h as *mut crate::text_input_handler::TextInputHandler) })
    }
}

fn handler_ref() -> Option<&'static crate::text_input_handler::TextInputHandler> {
    let h = unsafe { jnivm_get_text_input_handler() };
    if h.is_null() {
        None
    } else {
        Some(unsafe { &*(h as *const crate::text_input_handler::TextInputHandler) })
    }
}

fn handler_current_text() -> String {
    handler_ref().map(|h| h.get_text().to_string()).unwrap_or_default()
}

fn storage_dir() -> &'static str {
    static DIR: OnceLock<String> = OnceLock::new();
    DIR.get_or_init(|| {
        let dir = unsafe { jnivm_get_storage_dir() };
        if dir.is_null() {
            "/tmp".to_string()
        } else {
            unsafe { std::ffi::CStr::from_ptr(dir) }.to_string_lossy().into_owned()
        }
    })
}

#[repr(C)]
struct FileObject {
    path: [i8; 4096],
}

fn create_file_object(_env: *mut JNIEnv, path: &str) -> jobject {
    let len = path.len().min(4095);
    let mut fobj = Box::new(FileObject { path: [0i8; 4096] });
    let src = path.as_bytes();
    for (i, &b) in src[..len].iter().enumerate() {
        fobj.path[i] = b as i8;
    }
    Box::into_raw(fobj) as jobject
}

// ========== Trivial stubs ==========

unsafe extern "C" fn get_android_version(_env: *mut JNIEnv, _self: jobject) -> jint {
    32
}

unsafe extern "C" fn get_screen_width(_env: *mut JNIEnv, _self: jobject) -> jint {
    1600
}

unsafe extern "C" fn get_screen_height(_env: *mut JNIEnv, _self: jobject) -> jint {
    1200
}

unsafe extern "C" fn get_display_width(env: *mut JNIEnv, self_: jobject) -> jint {
    get_screen_width(env, self_)
}

unsafe extern "C" fn get_display_height(env: *mut JNIEnv, self_: jobject) -> jint {
    get_screen_height(env, self_)
}

unsafe extern "C" fn tick(_env: *mut JNIEnv, _self: jobject) {}

unsafe extern "C" fn is_network_enabled(
    _env: *mut JNIEnv,
    _self: jobject,
    _wifi: jboolean,
) -> jboolean {
    JNI_TRUE
}

unsafe extern "C" fn is_chromebook(_env: *mut JNIEnv, _self: jobject) -> jboolean {
    JNI_TRUE
}

unsafe extern "C" fn get_device_model(env: *mut JNIEnv, _self: jobject) -> jstring {
    let iface = get_iface(env);
    if iface.is_null() {
        return std::ptr::null_mut();
    }
    let new_string = match (*iface).NewStringUTF {
        Some(f) => f,
        None => return std::ptr::null_mut(),
    };
    new_string(env, b"Linux\0".as_ptr() as *const c_char) as jstring
}

unsafe extern "C" fn has_hardware_keyboard(_env: *mut JNIEnv, _self: jobject) -> jboolean {
    JNI_TRUE
}

unsafe extern "C" fn get_cursor_position(_env: *mut JNIEnv, _self: jobject) -> jint {
    IGNORE_NEXT_HIDE_KEYBOARD.store(false, Ordering::Relaxed);
    match handler_ref() {
        Some(h) => h.get_cursor_position(),
        None => -1,
    }
}

unsafe extern "C" fn get_text_box_backend(env: *mut JNIEnv, _self: jobject) -> jstring {
    let iface = get_iface(env);
    if iface.is_null() {
        return std::ptr::null_mut();
    }
    let new_string = match (*iface).NewStringUTF {
        Some(f) => f,
        None => return std::ptr::null_mut(),
    };
    let text = CString::new(handler_current_text()).unwrap_or_default();
    new_string(env, text.as_ptr()) as jstring
}

unsafe extern "C" fn set_caret_position(_env: *mut JNIEnv, _self: jobject, pos: jint) {
    if let Some(h) = handler_mut() {
        h.set_cursor_position(pos);
    }
}

unsafe extern "C" fn set_last_char(_env: *mut JNIEnv, _self: jobject, sym: jint) {
    set_launcher_last_char(sym);
}

unsafe extern "C" fn start_play_integrity_check(_env: *mut JNIEnv, _self: jobject) {}

unsafe extern "C" fn get_broadcast_addresses(env: *mut JNIEnv, _self: jobject) -> jobject {
    let iface = get_iface(env);
    if iface.is_null() {
        return std::ptr::null_mut();
    }
    let find_class = match (*iface).FindClass {
        Some(f) => f,
        None => return std::ptr::null_mut(),
    };
    let new_array = match (*iface).NewObjectArray {
        Some(f) => f,
        None => return std::ptr::null_mut(),
    };
    let string_cls = find_class(env, b"java/lang/String\0".as_ptr() as *const c_char);
    if string_cls.is_null() {
        return std::ptr::null_mut();
    }
    new_array(env, 0, string_cls, std::ptr::null_mut()) as jobject
}

fn update_handler_text(env: *mut JNIEnv, text: jstring) {
    let Some(s) = get_jstring_content(env, text) else {
        return;
    };
    if let Some(h) = handler_mut() {
        h.update(s);
    }
}

unsafe extern "C" fn update_textbox_text(env: *mut JNIEnv, _self: jobject, text: jstring) {
    IGNORE_NEXT_HIDE_KEYBOARD.store(true, Ordering::Relaxed);
    update_handler_text(env, text);
}

unsafe extern "C" fn set_text_box_backend(env: *mut JNIEnv, _self: jobject, text: jstring) {
    update_handler_text(env, text);
}

// ========== OS syscalls + file stubs ==========

unsafe extern "C" fn get_used_memory(_env: *mut JNIEnv, _self: jobject) -> jlong {
    let content = std::fs::read_to_string("/proc/self/statm").unwrap_or_default();
    let first = content.split_whitespace().next().unwrap_or("0");
    let pages: i64 = first.parse().unwrap_or(0);
    pages * 4096
}

unsafe extern "C" fn get_free_memory(_env: *mut JNIEnv, _self: jobject) -> jlong {
    let content = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    for line in content.lines() {
        if line.starts_with("MemAvailable:") {
            if let Some(val) = line.split_whitespace().nth(1) {
                if let Ok(kb) = val.parse::<i64>() {
                    return kb * 1024;
                }
            }
        }
    }
    0
}

unsafe extern "C" fn get_total_memory(_env: *mut JNIEnv, _self: jobject) -> jlong {
    let content = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    for line in content.lines() {
        if line.starts_with("MemTotal:") {
            if let Some(val) = line.split_whitespace().nth(1) {
                if let Ok(kb) = val.parse::<i64>() {
                    return kb * 1024;
                }
            }
        }
    }
    0
}

unsafe extern "C" fn get_memory_limit(env: *mut JNIEnv, self_: jobject) -> jlong {
    get_total_memory(env, self_)
}

unsafe extern "C" fn get_available_memory(env: *mut JNIEnv, self_: jobject) -> jlong {
    get_free_memory(env, self_)
}

unsafe extern "C" fn get_allocatable_bytes(
    _env: *mut JNIEnv,
    _self: jobject,
    _path: jstring,
) -> jlong {
    log::info!("MainActivity: getAllocatableBytes called -> 1TB");
    1024i64 * 1024 * 1024 * 1024
}

unsafe extern "C" fn supports_size_query(
    _env: *mut JNIEnv,
    _self: jobject,
    _path: jstring,
) -> jboolean {
    log::info!("MainActivity: supportsSizeQuery called -> true");
    JNI_TRUE
}

unsafe extern "C" fn calculate_available_disk_free_space(
    _env: *mut JNIEnv,
    _self: jobject,
    _path: jstring,
) -> jlong {
    log::info!("MainActivity: calculateAvailableDiskFreeSpace called -> 1TB");
    1024i64 * 1024 * 1024 * 1024
}

fn statvfs_space(path: &str, field_fn: fn(&libc::statvfs) -> u64) -> jlong {
    let c_path = std::ffi::CString::new(path).unwrap_or_default();
    let mut stat: libc::statvfs = unsafe { std::mem::zeroed() };
    if unsafe { libc::statvfs(c_path.as_ptr(), &mut stat) } == 0 {
        (field_fn(&stat) * stat.f_bsize as u64) as jlong
    } else {
        log::warn!("MainActivity: statvfs({}) failed, returning 1TB fallback", path);
        1024i64 * 1024 * 1024 * 1024
    }
}

unsafe extern "C" fn get_total_space(env: *mut JNIEnv, _self: jobject, path: jstring) -> jlong {
    let path_str = get_jstring_content(env, path).unwrap_or_default();
    let val = statvfs_space(&path_str, |s| s.f_blocks as u64);
    log::info!("MainActivity: getTotalSpace({}) -> {}", path_str, val);
    val
}

unsafe extern "C" fn get_usable_space(env: *mut JNIEnv, _self: jobject, path: jstring) -> jlong {
    let path_str = get_jstring_content(env, path).unwrap_or_default();
    let val = statvfs_space(&path_str, |s| s.f_bavail as u64);
    log::info!("MainActivity: getUsableSpace({}) -> {}", path_str, val);
    val
}

unsafe extern "C" fn get_platform_dpi(_env: *mut JNIEnv, _self: jobject) -> jint {
    192
}

unsafe extern "C" fn get_pixels_per_millimeter(
    _env: *mut JNIEnv,
    _self: jobject,
) -> jfloat {
    (96.0f32 / 25.4) * 2.0
}

unsafe extern "C" fn has_write_external_storage_permission(
    _env: *mut JNIEnv,
    _self: jobject,
) -> jboolean {
    JNI_TRUE
}

unsafe extern "C" fn has_read_media_images_permission(
    _env: *mut JNIEnv,
    _self: jobject,
) -> jboolean {
    JNI_TRUE
}

unsafe extern "C" fn get_file_data_bytes(
    env: *mut JNIEnv,
    _self: jobject,
    _path: jstring,
) -> jbyteArray {
    let iface = get_iface(env);
    if iface.is_null() {
        return std::ptr::null_mut();
    }
    match unsafe { (*iface).NewByteArray } {
        Some(f) => unsafe { f(env, 0) },
        None => std::ptr::null_mut(),
    }
}

// ========== Global-state methods ==========

unsafe extern "C" fn get_files_dir(env: *mut JNIEnv, _self: jobject) -> jobject {
    create_file_object(env, storage_dir())
}

unsafe extern "C" fn get_cache_dir(env: *mut JNIEnv, self_: jobject) -> jobject {
    get_files_dir(env, self_)
}

unsafe extern "C" fn get_external_storage_path(env: *mut JNIEnv, _self: jobject) -> jstring {
    let iface = get_iface(env);
    if iface.is_null() { return std::ptr::null_mut(); }
    let new_string = match (*iface).NewStringUTF {
        Some(f) => f,
        None => return std::ptr::null_mut(),
    };
    let dir = CString::new(storage_dir()).unwrap_or_default();
    new_string(env, dir.as_ptr()) as jstring
}

unsafe extern "C" fn get_internal_storage_path(env: *mut JNIEnv, self_: jobject) -> jstring {
    get_external_storage_path(env, self_)
}

unsafe extern "C" fn get_legacy_external_storage_path(env: *mut JNIEnv, _self: jobject, _game_folder: jstring) -> jstring {
    // Match C++ MainActivity::getLegacyExternalStoragePath(): empty string.
    // Returning a real path changes the game's legacy external storage root.
    new_jstring(env, "")
}

unsafe extern "C" fn get_legacy_device_id(env: *mut JNIEnv, _self: jobject) -> jstring {
    new_jstring(env, "c91a2b3c-4d5e-6f70-8192-a3b4c5d6e7f8")
}

unsafe extern "C" fn get_platform_string_var(env: *mut JNIEnv, _self: jobject, _var: jint) -> jstring {
    new_jstring(env, "")
}

unsafe extern "C" fn get_secure_storage_key(env: *mut JNIEnv, _self: jobject, _key: jstring) -> jstring {
    new_jstring(env, "")
}

unsafe extern "C" fn set_secure_storage_key(_env: *mut JNIEnv, _self: jobject, _key: jstring, _value: jstring) {}

unsafe extern "C" fn get_locale(env: *mut JNIEnv, _self: jobject) -> jstring {
    let iface = get_iface(env);
    if iface.is_null() { return std::ptr::null_mut(); }
    let new_string = match (*iface).NewStringUTF {
        Some(f) => f,
        None => return std::ptr::null_mut(),
    };
    new_string(env, b"en\0".as_ptr() as *const c_char) as jstring
}

unsafe extern "C" fn get_hardware_info(_env: *mut JNIEnv, _self: jobject) -> jobject {
    Box::into_raw(Box::new(0u8)) as jobject
}

unsafe extern "C" fn show_keyboard(
    env: *mut JNIEnv,
    _self: jobject,
    text: jstring,
    _max_len: jint,
    _ignored1: jboolean,
    _ignored2: jboolean,
    multiline: jboolean,
) {
    IGNORE_NEXT_HIDE_KEYBOARD.store(false, Ordering::Relaxed);
    let Some(s) = get_jstring_content(env, text) else {
        return;
    };
    if let Some(h) = handler_mut() {
        h.enable(s, multiline != 0);
    }
}

unsafe extern "C" fn hide_keyboard(_env: *mut JNIEnv, _self: jobject) {
    if IGNORE_NEXT_HIDE_KEYBOARD.swap(false, Ordering::Relaxed) {
        return;
    }
    if let Some(h) = handler_mut() {
        h.disable();
    }
}

unsafe extern "C" fn get_ip_addresses(env: *mut JNIEnv, _self: jobject) -> jobject {
    let iface = get_iface(env);
    if iface.is_null() { return std::ptr::null_mut(); }
    let find_class = match (*iface).FindClass {
        Some(f) => f,
        None => return std::ptr::null_mut(),
    };
    let new_array = match (*iface).NewObjectArray {
        Some(f) => f,
        None => return std::ptr::null_mut(),
    };
    let string_cls = find_class(env, b"java/lang/String\0".as_ptr() as *const c_char);
    if string_cls.is_null() { return std::ptr::null_mut(); }
    new_array(env, 0, string_cls, std::ptr::null_mut()) as jobject
}

unsafe extern "C" fn get_caret_position(_env: *mut JNIEnv, _self: jobject) -> jint {
    IGNORE_NEXT_HIDE_KEYBOARD.store(false, Ordering::Relaxed);
    match handler_ref() {
        Some(h) => h.get_cursor_position(),
        None => -1,
    }
}

unsafe extern "C" fn set_clipboard(env: *mut JNIEnv, _self: jobject, text: jstring) {
    if let Some(s) = get_jstring_content(env, text) {
        if let Ok(c_str) = CString::new(s) {
            eglutSetClipboardText(c_str.as_ptr());
        }
    }
}

unsafe extern "C" fn get_key_from_key_code(
    _env: *mut JNIEnv,
    _self: jobject,
    key_code: jint,
    _meta_state: jint,
    _device_id: jint,
) -> jint {
    key_code
}

// ========== Heavy methods ==========

unsafe extern "C" fn create_uuid(env: *mut JNIEnv, _self: jobject) -> jstring {
    // DEX declares MainActivity.createUUID()Ljava/lang/String; (C++ returns
    // UUID::randomUUID()->toString()).
    new_jstring(env, &crate::jni_support::uuid_random_string())
}

unsafe extern "C" fn lock_cursor(_env: *mut JNIEnv, _self: jobject) {
    core_patches_hide_mouse_pointer();
}

unsafe extern "C" fn unlock_cursor(_env: *mut JNIEnv, _self: jobject) {
    core_patches_show_mouse_pointer();
}

fn call_jni_void_method(env: *mut JNIEnv, self_ref: jobject, name: &[u8], sig: &[u8], args: &mut [jvalue]) {
    let iface = get_iface(env);
    if iface.is_null() { return; }
    let get_class = match unsafe { (*iface).GetObjectClass } { Some(f) => f, None => return };
    let get_mid = match unsafe { (*iface).GetMethodID } { Some(f) => f, None => return };
    let call = match unsafe { (*iface).CallVoidMethodA } { Some(f) => f, None => return };

    let cls = unsafe { get_class(env, self_ref) };
    if cls.is_null() { return; }
    let mid = unsafe { get_mid(env, cls, name.as_ptr() as *const c_char, sig.as_ptr() as *const c_char) };
    if mid.is_null() { return; }
    unsafe { call(env, self_ref, mid, args.as_mut_ptr()) };
}

fn get_jstring_content(env: *mut JNIEnv, s: jstring) -> Option<String> {
    let iface = get_iface(env);
    if iface.is_null() { return None; }
    let get_chars = match unsafe { (*iface).GetStringUTFChars } { Some(f) => f, None => return None };
    let release = unsafe { (*iface).ReleaseStringUTFChars };
    let c_str = unsafe { get_chars(env, s, std::ptr::null_mut()) };
    if c_str.is_null() { return None; }
    let result = Some(unsafe { std::ffi::CStr::from_ptr(c_str) }.to_string_lossy().into_owned());
    if let Some(f) = release { unsafe { f(env, s, c_str) }; }
    result
}

fn new_jstring(env: *mut JNIEnv, s: &str) -> jstring {
    let iface = get_iface(env);
    if iface.is_null() { return std::ptr::null_mut(); }
    let new_string = match unsafe { (*iface).NewStringUTF } { Some(f) => f, None => return std::ptr::null_mut() };
    let c_str = CString::new(s).unwrap_or_default();
    unsafe { new_string(env, c_str.as_ptr()) as jstring }
}

fn show_file_picker_dialog(title: &str, save: bool, filter: Option<&str>) -> Option<String> {
    let mut cmd = std::process::Command::new("zenity");
    cmd.arg("--file-selection");
    cmd.arg("--title");
    cmd.arg(title);
    if save { cmd.arg("--save"); }
    if let Some(f) = filter {
        cmd.arg("--file-filter");
        cmd.arg(f);
    }
    let output = cmd.output().ok()?;
    if !output.status.success() { return None; }
    let path = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if path.is_empty() { return None; }
    Some(path)
}

unsafe extern "C" fn pick_image(env: *mut JNIEnv, self_: jobject, callback: jlong) {
    let picked = show_file_picker_dialog("Select image", false, Some("*.png"));
    match picked {
        Some(path) => {
            let jpath = new_jstring(env, &path);
            let mut args = [jvalue { j: callback }, jvalue { l: jpath }];
            call_jni_void_method(env, self_, b"nativeOnPickImageSuccess\0", b"(JLjava/lang/String;)V\0", &mut args);
        }
        None => {
            let mut args = [jvalue { j: callback }];
            call_jni_void_method(env, self_, b"nativeOnPickImageCanceled\0", b"(J)V\0", &mut args);
        }
    }
}

unsafe extern "C" fn open_file(env: *mut JNIEnv, self_: jobject) {
    let picked = show_file_picker_dialog("Select file", false, None);
    match picked {
        Some(path) => {
            let jpath = new_jstring(env, &path);
            let mut args = [jvalue { l: jpath }];
            call_jni_void_method(env, self_, b"nativeOnPickFileSuccess\0", b"(Ljava/lang/String;)V\0", &mut args);
        }
        None => {
            call_jni_void_method(env, self_, b"nativeOnPickFileCanceled\0", b"()V\0", &mut []);
        }
    }
}

unsafe extern "C" fn save_file(env: *mut JNIEnv, self_: jobject, file_name: jstring) {
    let name = get_jstring_content(env, file_name).unwrap_or_default();
    let picked = show_file_picker_dialog("Save file", true, None);
    match picked {
        Some(path) => {
            // Copy the original file to the picked path (matching C++ behavior)
            if !name.is_empty() {
                let _ = std::fs::copy(&name, &path);
            }
            let jpath = new_jstring(env, &path);
            let mut args = [jvalue { l: jpath }];
            call_jni_void_method(env, self_, b"nativeOnPickFileSuccess\0", b"(Ljava/lang/String;)V\0", &mut args);
        }
        None => {
            call_jni_void_method(env, self_, b"nativeOnPickFileCanceled\0", b"()V\0", &mut []);
        }
    }
}

unsafe extern "C" fn launch_uri(_env: *mut JNIEnv, _self: jobject, uri: jstring) {
    if let Some(uri_str) = get_jstring_content(_env, uri) {
        let _ = std::process::Command::new("xdg-open")
            .arg(&uri_str)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}

unsafe extern "C" fn share(_env: *mut JNIEnv, _self: jobject, title: jstring, string: jstring, url: jstring) {
    let title_str = get_jstring_content(_env, title).unwrap_or_default();
    let string_str = get_jstring_content(_env, string).unwrap_or_default();
    let url_str = get_jstring_content(_env, url).unwrap_or_default();
    let text = if url_str.is_empty() { string_str } else { format!("{}\n{}", string_str, url_str) };
    if title_str.contains('"') || text.contains('"') { return; }
    let _ = std::process::Command::new("zenity")
        .arg("--info")
        .arg("--title")
        .arg(&title_str)
        .arg("--text")
        .arg(&text)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

unsafe extern "C" fn share_file(_env: *mut JNIEnv, _self: jobject, _title: jstring, _string: jstring, _path: jstring) {
    // TODO: implement file copy with picker
}

unsafe extern "C" fn get_image_data(env: *mut JNIEnv, _self: jobject, filename: jstring) -> jobject {
    let stbi_load_ptr = jnivm_get_stbi_load_from_memory();
    let stbi_free_ptr = jnivm_get_stbi_image_free();
    if stbi_load_ptr.is_null() || stbi_free_ptr.is_null() {
        return std::ptr::null_mut();
    }
    let stbi_load: unsafe extern "C" fn(*const u8, i32, *mut i32, *mut i32, *mut i32, i32) -> *mut u8 =
        std::mem::transmute(stbi_load_ptr);
    let stbi_free: unsafe extern "C" fn(*mut u8) = std::mem::transmute(stbi_free_ptr);

    let path = match get_jstring_content(env, filename) {
        Some(p) => p,
        None => return std::ptr::null_mut(),
    };
    let buf = match std::fs::read(&path) {
        Ok(b) => b,
        Err(_) => return std::ptr::null_mut(),
    };
    let mut width: i32 = 0;
    let mut height: i32 = 0;
    let mut channels: i32 = 0;
    let image = stbi_load(buf.as_ptr(), buf.len() as i32, &mut width, &mut height, &mut channels, 4);
    if image.is_null() {
        return std::ptr::null_mut();
    }
    let pixel_count = (width * height) as usize;
    let len = (2 + pixel_count) as jsize;
    let iface = get_iface(env);
    if iface.is_null() { stbi_free(image); return std::ptr::null_mut(); }
    let new_array = match (*iface).NewIntArray { Some(f) => f, None => { stbi_free(image); return std::ptr::null_mut(); } };
    let set_region = match (*iface).SetIntArrayRegion { Some(f) => f, None => { stbi_free(image); return std::ptr::null_mut(); } };
    let arr = new_array(env, len);
    if arr.is_null() { stbi_free(image); return std::ptr::null_mut(); }
    let mut pixels: Vec<jint> = Vec::with_capacity(2 + pixel_count);
    pixels.push(width);
    pixels.push(height);
    for x in 0..pixel_count {
        let r = *image.add(x * 4 + 0) as i32;
        let g = *image.add(x * 4 + 1) as i32;
        let b = *image.add(x * 4 + 2) as i32;
        let a = *image.add(x * 4 + 3) as i32;
        pixels.push(b | (g << 8) | (r << 16) | (a << 24));
    }
    set_region(env, arr, 0, len, pixels.as_ptr());
    stbi_free(image);
    arr as jobject
}

unsafe extern "C" fn run_native_callback_on_ui_thread(env: *mut JNIEnv, self_: jobject, handle: jlong) {
    // Mirror C++ MainActivity_runNativeCallbackOnUiThread: forward to the
    // game's own nativeRunNativeCallbackOnUiThread(J)V so the callback runs.
    let iface = get_iface(env);
    if iface.is_null() { return; }
    let get_class = match (*iface).GetObjectClass { Some(f) => f, None => return };
    let get_mid = match (*iface).GetMethodID { Some(f) => f, None => return };
    let cls = get_class(env, self_);
    if cls.is_null() { return; }
    let mid = get_mid(env, cls,
        b"nativeRunNativeCallbackOnUiThread\0".as_ptr() as *const c_char,
        b"(J)V\0".as_ptr() as *const c_char);
    if mid.is_null() { return; }
    let call_a = match (*iface).CallVoidMethodA { Some(f) => f, None => return };
    let mut args = [jvalue { j: handle }];
    call_a(env, self_, mid, args.as_mut_ptr());
}

unsafe extern "C" fn request_integrity_token(env: *mut JNIEnv, self_: jobject, _str: jstring) {
    // Call nativeSetIntegrityToken with a fake UUID token (matching C++ behavior)
    let uuid_str = create_uuid(env, self_);
    if uuid_str.is_null() { return; }
    let iface = get_iface(env);
    if iface.is_null() { return; }
    let get_class = match (*iface).GetObjectClass { Some(f) => f, None => return };
    let get_mid = match (*iface).GetMethodID { Some(f) => f, None => return };
    let cls = get_class(env, self_);
    if cls.is_null() { return; }
    let mid = get_mid(env, cls,
        b"nativeSetIntegrityToken\0".as_ptr() as *const c_char,
        b"(Ljava/lang/String;)V\0".as_ptr() as *const c_char);
    if mid.is_null() { return; }
    let call_a = match (*iface).CallVoidMethodA { Some(f) => f, None => return };
    let mut args = [jvalue { l: uuid_str }, jvalue { j: 0 }, jvalue { j: 0 }, jvalue { j: 0 }];
    call_a(env, self_, mid, args.as_mut_ptr());
}

// ================================================================
// Phase 2: 26.x token store (MainActivity natives)
//
// The 26.x game reads login state from these MainActivity natives — the
// launcher acts as the identity store. Backed by a JSON file in the data
// dir so tokens survive restarts. XAL's silent restore calls getAccessToken
// on boot; after an interactive sign-in the game pushes its tokens in
// through setLoginInformation / setRefreshToken / setSession.
// ================================================================

#[derive(Default, Clone)]
struct IdentityStore {
    access_token: String,
    client_id: String,
    profile_id: String,
    profile_name: String,
    refresh_token: String,
    session: String,
}

static IDENTITY: OnceLock<Mutex<IdentityStore>> = OnceLock::new();

fn identity_store() -> &'static Mutex<IdentityStore> {
    IDENTITY.get_or_init(|| {
        let mut s = IdentityStore::default();
        load_identity_store(&mut s);
        Mutex::new(s)
    })
}

fn identity_path() -> Option<std::path::PathBuf> {
    let dir = unsafe {
        let ptr = crate::path_helper::path_helper_get_primary_data_directory();
        if ptr.is_null() {
            return None;
        }
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    };
    Some(std::path::Path::new(&dir).join("identity.json"))
}

fn load_identity_store(s: &mut IdentityStore) {
    let path = match identity_path() {
        Some(p) => p,
        None => return,
    };
    let data = match std::fs::read_to_string(&path) {
        Ok(d) => d,
        Err(_) => return,
    };
    if let Ok(json) = serde_json::from_str::<serde_json::Value>(&data) {
        s.access_token = json.get("access_token").and_then(|v| v.as_str()).unwrap_or("").to_string();
        s.client_id = json.get("client_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        s.profile_id = json.get("profile_id").and_then(|v| v.as_str()).unwrap_or("").to_string();
        s.profile_name = json.get("profile_name").and_then(|v| v.as_str()).unwrap_or("").to_string();
        s.refresh_token = json.get("refresh_token").and_then(|v| v.as_str()).unwrap_or("").to_string();
        s.session = json.get("session").and_then(|v| v.as_str()).unwrap_or("").to_string();
        log::info!(
            "LoginStore: loaded identity (token {}B, client {}B, name {}B, session {}B)",
            s.access_token.len(), s.client_id.len(), s.profile_name.len(), s.session.len()
        );
    }
}

fn save_identity_store(s: &IdentityStore) {
    let path = match identity_path() {
        Some(p) => p,
        None => return,
    };
    let json = serde_json::json!({
        "access_token": s.access_token,
        "client_id": s.client_id,
        "profile_id": s.profile_id,
        "profile_name": s.profile_name,
        "refresh_token": s.refresh_token,
        "session": s.session,
    });
    if let Ok(text) = serde_json::to_string_pretty(&json) {
        if let Err(e) = std::fs::write(&path, text) {
            log::warn!("Identity: failed to persist {}: {}", path.display(), e);
        } else {
            log::info!("Identity: persisted to {}", path.display());
        }
    }
}

fn get_jstr_content(env: *mut JNIEnv, s: jstring) -> Option<String> {
    get_jstring_content(env, s)
}

unsafe extern "C" fn get_access_token(env: *mut JNIEnv, _self: jobject) -> jstring {
    let token = identity_store().lock().unwrap().access_token.clone();
    log::info!("Identity: getAccessToken -> {} bytes ({} present)",
        token.len(), if token.is_empty() { "no" } else { "yes" });
    new_jstring(env, &token)
}

unsafe extern "C" fn get_client_id(env: *mut JNIEnv, _self: jobject) -> jstring {
    let cid = identity_store().lock().unwrap().client_id.clone();
    log::info!("Identity: getClientId -> {} bytes", cid.len());
    new_jstring(env, &cid)
}

unsafe extern "C" fn get_profile_name(env: *mut JNIEnv, _self: jobject) -> jstring {
    let name = identity_store().lock().unwrap().profile_name.clone();
    log::info!("Identity: getProfileName -> {} bytes", name.len());
    new_jstring(env, &name)
}

unsafe extern "C" fn get_profile_id(env: *mut JNIEnv, _self: jobject) -> jstring {
    let pid = identity_store().lock().unwrap().profile_id.clone();
    log::info!("Identity: getProfileId -> {} bytes", pid.len());
    new_jstring(env, &pid)
}

unsafe extern "C" fn set_login_information(
    env: *mut JNIEnv,
    _self: jobject,
    a: jstring,
    b: jstring,
    c: jstring,
    d: jstring,
) {
    let args: Vec<String> = [a, b, c, d]
        .into_iter()
        .map(|s| get_jstr_content(env, s).unwrap_or_default())
        .collect();
    log::info!(
        "Identity: setLoginInformation = ({}B) ({}B) ({}B) ({}B)",
        args[0].len(), args[1].len(), args[2].len(), args[3].len()
    );
    {
        let mut s = identity_store().lock().unwrap();
        s.access_token = args[0].clone();
        s.client_id = args[1].clone();
        s.profile_id = args[2].clone();
        s.profile_name = args[3].clone();
    }
    save_identity_store(&identity_store().lock().unwrap().clone());
}

unsafe extern "C" fn set_refresh_token(env: *mut JNIEnv, _self: jobject, token: jstring) {
    let t = get_jstr_content(env, token).unwrap_or_default();
    log::info!("Identity: setRefreshToken -> {} bytes", t.len());
    identity_store().lock().unwrap().refresh_token = t;
    save_identity_store(&identity_store().lock().unwrap().clone());
}

unsafe extern "C" fn set_session(env: *mut JNIEnv, _self: jobject, s: jstring) {
    let s = get_jstr_content(env, s).unwrap_or_default();
    log::info!("Identity: setSession -> {} bytes", s.len());
    identity_store().lock().unwrap().session = s;
    save_identity_store(&identity_store().lock().unwrap().clone());
}

unsafe extern "C" fn clear_login_information(_env: *mut JNIEnv, _self: jobject) {
    log::info!("Identity: clearLoginInformation");
    identity_store().lock().unwrap().access_token.clear();
    identity_store().lock().unwrap().client_id.clear();
    identity_store().lock().unwrap().profile_id.clear();
    identity_store().lock().unwrap().profile_name.clear();
    save_identity_store(&identity_store().lock().unwrap().clone());
}

pub fn register(env: *mut JNIEnv) {
    let methods = [
        JNINativeMethod {
            name: b"getAndroidVersion\0".as_ptr() as *const c_char,
            signature: b"()I\0".as_ptr() as *const c_char,
            fnPtr: get_android_version as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getScreenWidth\0".as_ptr() as *const c_char,
            signature: b"()I\0".as_ptr() as *const c_char,
            fnPtr: get_screen_width as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getScreenHeight\0".as_ptr() as *const c_char,
            signature: b"()I\0".as_ptr() as *const c_char,
            fnPtr: get_screen_height as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getDisplayWidth\0".as_ptr() as *const c_char,
            signature: b"()I\0".as_ptr() as *const c_char,
            fnPtr: get_display_width as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getDisplayHeight\0".as_ptr() as *const c_char,
            signature: b"()I\0".as_ptr() as *const c_char,
            fnPtr: get_display_height as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"tick\0".as_ptr() as *const c_char,
            signature: b"()V\0".as_ptr() as *const c_char,
            fnPtr: tick as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"isNetworkEnabled\0".as_ptr() as *const c_char,
            signature: b"(Z)Z\0".as_ptr() as *const c_char,
            fnPtr: is_network_enabled as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"isChromebook\0".as_ptr() as *const c_char,
            signature: b"()Z\0".as_ptr() as *const c_char,
            fnPtr: is_chromebook as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getDeviceModel\0".as_ptr() as *const c_char,
            signature: b"()Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: get_device_model as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"hasHardwareKeyboard\0".as_ptr() as *const c_char,
            signature: b"()Z\0".as_ptr() as *const c_char,
            fnPtr: has_hardware_keyboard as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getCursorPosition\0".as_ptr() as *const c_char,
            signature: b"()I\0".as_ptr() as *const c_char,
            fnPtr: get_cursor_position as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getTextBoxBackend\0".as_ptr() as *const c_char,
            signature: b"()Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: get_text_box_backend as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"setCaretPosition\0".as_ptr() as *const c_char,
            signature: b"(I)V\0".as_ptr() as *const c_char,
            fnPtr: set_caret_position as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"setLastChar\0".as_ptr() as *const c_char,
            signature: b"(I)V\0".as_ptr() as *const c_char,
            fnPtr: set_last_char as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"startPlayIntegrityCheck\0".as_ptr() as *const c_char,
            signature: b"()V\0".as_ptr() as *const c_char,
            fnPtr: start_play_integrity_check as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getBroadcastAddresses\0".as_ptr() as *const c_char,
            signature: b"()[Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: get_broadcast_addresses as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"updateTextboxText\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)V\0".as_ptr() as *const c_char,
            fnPtr: update_textbox_text as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"setTextBoxBackend\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)V\0".as_ptr() as *const c_char,
            fnPtr: set_text_box_backend as *mut std::ffi::c_void,
        },
        // OS syscalls + file stubs
        JNINativeMethod {
            name: b"getUsedMemory\0".as_ptr() as *const c_char,
            signature: b"()J\0".as_ptr() as *const c_char,
            fnPtr: get_used_memory as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getFreeMemory\0".as_ptr() as *const c_char,
            signature: b"()J\0".as_ptr() as *const c_char,
            fnPtr: get_free_memory as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getTotalMemory\0".as_ptr() as *const c_char,
            signature: b"()J\0".as_ptr() as *const c_char,
            fnPtr: get_total_memory as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getMemoryLimit\0".as_ptr() as *const c_char,
            signature: b"()J\0".as_ptr() as *const c_char,
            fnPtr: get_memory_limit as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getAvailableMemory\0".as_ptr() as *const c_char,
            signature: b"()J\0".as_ptr() as *const c_char,
            fnPtr: get_available_memory as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getAllocatableBytes\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)J\0".as_ptr() as *const c_char,
            fnPtr: get_allocatable_bytes as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"supportsSizeQuery\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)Z\0".as_ptr() as *const c_char,
            fnPtr: supports_size_query as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"calculateAvailableDiskFreeSpace\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)J\0".as_ptr() as *const c_char,
            fnPtr: calculate_available_disk_free_space as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getTotalSpace\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)J\0".as_ptr() as *const c_char,
            fnPtr: get_total_space as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getUsableSpace\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)J\0".as_ptr() as *const c_char,
            fnPtr: get_usable_space as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getPlatformDpi\0".as_ptr() as *const c_char,
            signature: b"()I\0".as_ptr() as *const c_char,
            fnPtr: get_platform_dpi as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getPixelsPerMillimeter\0".as_ptr() as *const c_char,
            signature: b"()F\0".as_ptr() as *const c_char,
            fnPtr: get_pixels_per_millimeter as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"hasWriteExternalStoragePermission\0".as_ptr() as *const c_char,
            signature: b"()Z\0".as_ptr() as *const c_char,
            fnPtr: has_write_external_storage_permission as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"hasReadMediaImagesPermission\0".as_ptr() as *const c_char,
            signature: b"()Z\0".as_ptr() as *const c_char,
            fnPtr: has_read_media_images_permission as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getFileDataBytes\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)[B\0".as_ptr() as *const c_char,
            fnPtr: get_file_data_bytes as *mut std::ffi::c_void,
        },
        // Global-state methods
        JNINativeMethod {
            name: b"getFilesDir\0".as_ptr() as *const c_char,
            signature: b"()Ljava/io/File;\0".as_ptr() as *const c_char,
            fnPtr: get_files_dir as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getCacheDir\0".as_ptr() as *const c_char,
            signature: b"()Ljava/io/File;\0".as_ptr() as *const c_char,
            fnPtr: get_cache_dir as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getExternalStoragePath\0".as_ptr() as *const c_char,
            signature: b"()Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: get_external_storage_path as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getInternalStoragePath\0".as_ptr() as *const c_char,
            signature: b"()Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: get_internal_storage_path as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getLegacyExternalStoragePath\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: get_legacy_external_storage_path as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getLocale\0".as_ptr() as *const c_char,
            signature: b"()Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: get_locale as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getLegacyDeviceID\0".as_ptr() as *const c_char,
            signature: b"()Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: get_legacy_device_id as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getPlatformStringVar\0".as_ptr() as *const c_char,
            signature: b"(I)Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: get_platform_string_var as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getSecureStorageKey\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: get_secure_storage_key as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"setSecureStorageKey\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;Ljava/lang/String;)V\0".as_ptr() as *const c_char,
            fnPtr: set_secure_storage_key as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getHardwareInfo\0".as_ptr() as *const c_char,
            signature: b"()Lcom/mojang/minecraftpe/HardwareInformation;\0".as_ptr() as *const c_char,
            fnPtr: get_hardware_info as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"showKeyboard\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;IZZZ)V\0".as_ptr() as *const c_char,
            fnPtr: show_keyboard as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"hideKeyboard\0".as_ptr() as *const c_char,
            signature: b"()V\0".as_ptr() as *const c_char,
            fnPtr: hide_keyboard as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getIPAddresses\0".as_ptr() as *const c_char,
            signature: b"()[Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: get_ip_addresses as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getCaretPosition\0".as_ptr() as *const c_char,
            signature: b"()I\0".as_ptr() as *const c_char,
            fnPtr: get_caret_position as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"setClipboard\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)V\0".as_ptr() as *const c_char,
            fnPtr: set_clipboard as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getKeyFromKeyCode\0".as_ptr() as *const c_char,
            signature: b"(III)I\0".as_ptr() as *const c_char,
            fnPtr: get_key_from_key_code as *mut std::ffi::c_void,
        },
        // Heavy methods
        JNINativeMethod {
            name: b"createUUID\0".as_ptr() as *const c_char,
            signature: b"()Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: create_uuid as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"lockCursor\0".as_ptr() as *const c_char,
            signature: b"()V\0".as_ptr() as *const c_char,
            fnPtr: lock_cursor as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"unlockCursor\0".as_ptr() as *const c_char,
            signature: b"()V\0".as_ptr() as *const c_char,
            fnPtr: unlock_cursor as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"pickImage\0".as_ptr() as *const c_char,
            signature: b"(J)V\0".as_ptr() as *const c_char,
            fnPtr: pick_image as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"openFile\0".as_ptr() as *const c_char,
            signature: b"()V\0".as_ptr() as *const c_char,
            fnPtr: open_file as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"saveFile\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)V\0".as_ptr() as *const c_char,
            fnPtr: save_file as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"launchUri\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)V\0".as_ptr() as *const c_char,
            fnPtr: launch_uri as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"share\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V\0".as_ptr() as *const c_char,
            fnPtr: share as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"shareFile\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V\0".as_ptr() as *const c_char,
            fnPtr: share_file as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getImageData\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)[I\0".as_ptr() as *const c_char,
            fnPtr: get_image_data as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"runNativeCallbackOnUiThread\0".as_ptr() as *const c_char,
            signature: b"(J)V\0".as_ptr() as *const c_char,
            fnPtr: run_native_callback_on_ui_thread as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"requestIntegrityToken\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)V\0".as_ptr() as *const c_char,
            fnPtr: request_integrity_token as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getAccessToken\0".as_ptr() as *const c_char,
            signature: b"()Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: get_access_token as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getClientId\0".as_ptr() as *const c_char,
            signature: b"()Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: get_client_id as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getProfileName\0".as_ptr() as *const c_char,
            signature: b"()Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: get_profile_name as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"getProfileId\0".as_ptr() as *const c_char,
            signature: b"()Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: get_profile_id as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"setLoginInformation\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V\0".as_ptr() as *const c_char,
            fnPtr: set_login_information as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"setRefreshToken\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)V\0".as_ptr() as *const c_char,
            fnPtr: set_refresh_token as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"setSession\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)V\0".as_ptr() as *const c_char,
            fnPtr: set_session as *mut std::ffi::c_void,
        },
        JNINativeMethod {
            name: b"clearLoginInformation\0".as_ptr() as *const c_char,
            signature: b"()V\0".as_ptr() as *const c_char,
            fnPtr: clear_login_information as *mut std::ffi::c_void,
        },
    ];

    let cls = unsafe {
        jnivm_find_class(
            env,
            b"com/mojang/minecraftpe/MainActivity\0".as_ptr() as *const c_char,
        )
    };
    if cls.is_null() {
        log::error!(
            "main_activity: FindClass failed for com/mojang/minecraftpe/MainActivity"
        );
        return;
    }
    let rc = unsafe { jnivm_register_natives(env, cls, methods.as_ptr(), methods.len() as jint) };
    if rc != 0 {
        log::error!("main_activity: RegisterNatives failed (rc={})", rc);
    } else {
        log::info!(
            "main_activity: registered {} methods for com/mojang/minecraftpe/MainActivity",
            methods.len()
        );
    }
}
