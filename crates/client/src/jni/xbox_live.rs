use std::ffi::{c_char, c_void, CStr, CString};
use std::path::Path;
use libjnivm_sys::*;

// Constants matching C++ xbox_live.h
const TICKET_OK: i32 = 0;
const TICKET_UI_INTERACTION_REQUIRED: i32 = 1;
const TICKET_UNKNOWN_ERROR: i32 = 3;

const AUTH_FLOW_OK: i32 = 0;
const AUTH_FLOW_ERROR: i32 = 2;

fn get_iface(env: *mut JNIEnv) -> *mut JNINativeInterface {
    if env.is_null() { return std::ptr::null_mut(); }
    unsafe { *(env as *mut *mut JNINativeInterface) }
}

fn new_jstring(env: *mut JNIEnv, s: &str) -> jstring {
    let iface = get_iface(env);
    if iface.is_null() { return std::ptr::null_mut(); }
    let new_string = match unsafe { (*iface).NewStringUTF } { Some(f) => f, None => return std::ptr::null_mut() };
    let c_str = CString::new(s).unwrap_or_default();
    unsafe { new_string(env, c_str.as_ptr()) as jstring }
}

fn jstring_to_string(env: *mut JNIEnv, s: jstring) -> String {
    if env.is_null() || s.is_null() { return String::new(); }
    let iface = get_iface(env);
    if iface.is_null() { return String::new(); }
    let get_chars = match unsafe { (*iface).GetStringUTFChars } { Some(f) => f, None => return String::new() };
    let release = unsafe { (*iface).ReleaseStringUTFChars };
    let c_str = unsafe { get_chars(env, s, std::ptr::null_mut()) };
    if c_str.is_null() { return String::new(); }
    let result = unsafe { CStr::from_ptr(c_str).to_string_lossy().into_owned() };
    if let Some(f) = release { unsafe { f(env, s, c_str); } }
    result
}

fn call_static_void_method(env: *mut JNIEnv, cls: jclass, name: &str, sig: &str, args: &mut [jvalue]) {
    let iface = get_iface(env);
    if iface.is_null() { return; }
    let get_mid = match unsafe { (*iface).GetStaticMethodID } { Some(f) => f, None => return };
    let call = match unsafe { (*iface).CallStaticVoidMethodA } { Some(f) => f, None => return };
    let name_c = CString::new(name).unwrap_or_default();
    let sig_c = CString::new(sig).unwrap_or_default();
    let mid = unsafe { get_mid(env, cls, name_c.as_ptr(), sig_c.as_ptr()) };
    if !mid.is_null() {
        unsafe { call(env, cls, mid, args.as_mut_ptr()) };
    } else {
        log::warn!("XboxInterop: method {} with sig {} not found", name, sig);
    }
}

fn get_interop_class(env: *mut JNIEnv) -> jclass {
    let iface = get_iface(env);
    if iface.is_null() { return std::ptr::null_mut(); }
    let find_class = match unsafe { (*iface).FindClass } { Some(f) => f, None => return std::ptr::null_mut() };
    unsafe { find_class(env, b"com/microsoft/xbox/idp/interop/Interop\0".as_ptr() as *const c_char) }
}

fn read_config_file_content() -> String {
    // Match C++ PathHelper::findGameFile("assets/xboxservices.config"):
    // the config is read from the game directory's assets, not the data dir.
    if let Some(path) = crate::path_helper::find_game_file("assets/xboxservices.config") {
        if let Ok(content) = std::fs::read_to_string(&path) {
            return content;
        }
    }
    "{}".to_string()
}

// 26.x (+Rxapiens) Interop natives. Game declares/requires these and the
// DEX has NO invokeMSA/invokeAuthFlow/initCLL/logCLL (old-API dead).

#[no_mangle]
pub unsafe extern "C" fn Java_com_microsoft_xbox_idp_interop_Interop_initializeInterop(
    env: *mut JNIEnv,
    _self: jobject,
    _context: jobject,
) -> jboolean {
    log::info!("XboxInterop: initializeInterop called");
    1u8 as jboolean
}

#[no_mangle]
pub unsafe extern "C" fn Java_com_microsoft_xbox_idp_interop_Interop_deinitializeInterop(
    env: *mut JNIEnv,
    _self: jobject,
) -> jboolean {
    log::info!("XboxInterop: deinitializeInterop called");
    1u8 as jboolean
}

#[no_mangle]
pub unsafe extern "C" fn Java_com_microsoft_xbox_idp_interop_Interop_notificiation_registration_callback(
    env: *mut JNIEnv,
    _self: jobject,
    _registration: jstring,
) {
    log::info!("XboxInterop: notificiation_registration_callback called");
}

// ================================================================
// XAL androidjava helpers (com/microsoft/xal/androidjava/*).
// The game's statically-linked XAL (in libminecraftpe.so) invokes these
// Java static methods through JNI during XalInitialize. The 26.x DEX
// declares them as Java code; the Rust VM does not interpret DEX bytecode,
// so the launcher must back them with natives.
// ================================================================

/// `DeviceInfo.GetOsVersion()Ljava/lang/String;`
#[no_mangle]
pub unsafe extern "C" fn Java_com_microsoft_xal_androidjava_DeviceInfo_GetOsVersion(
    env: *mut JNIEnv,
    _clazz: jobject,
) -> jstring {
    let v = "Android 14 (API 34)";
    log::info!("XalJava: DeviceInfo.GetOsVersion -> {}", v);
    new_jstring(env, v)
}

/// `DeviceInfo.GetDeviceId(Landroid/content/Context;)Ljava/lang/String;`
#[no_mangle]
pub unsafe extern "C" fn Java_com_microsoft_xal_androidjava_DeviceInfo_GetDeviceId(
    env: *mut JNIEnv,
    _clazz: jobject,
    _context: jobject,
) -> jstring {
    let id = "c91a2b3c-4d5e-6f70-8192-a3b4c5d6e7f8";
    log::info!("XalJava: DeviceInfo.GetDeviceId -> {}", id);
    new_jstring(env, id)
}

/// `XalInitTelemetry.initOneDS(Landroid/content/Context;)V` — OneDS
/// telemetry bootstrap; the game logs "New AuthTokensController instance"
/// right before this is invoked. Nothing to wire up for offline play.
#[no_mangle]
pub unsafe extern "C" fn Java_com_microsoft_xal_androidjava_XalInitTelemetry_initOneDS(
    env: *mut JNIEnv,
    _clazz: jobject,
    _context: jobject,
) {
    log::info!("XalJava: XalInitTelemetry.initOneDS called");
    // XAL's Java boot hook: fired on every game start. Dump the cached token
    // store so we can correlate a "name-only/semi" main-menu state with what
    // XAL could actually restore silently at that moment.
    let dir = unsafe {
        let ptr = crate::path_helper::path_helper_get_primary_data_directory();
        if !ptr.is_null() {
            Some(CStr::from_ptr(ptr).to_string_lossy().into_owned())
        } else {
            None
        }
    };
    if let Some(d) = dir {
        log_xal_store_state(&d);
    }
    // A "pending webview flow" marker surviving from a previous session can
    // put the main menu into the name-loaded-but-not-signed-in state. That
    // cleanup happens pre-launch (sanitize_xal_store) — never here: deleting
    // store files while XAL is live races its REST thread and aborts the
    // process with an uncaught Xal::ParseException.
}

/// Dump the contents of the XAL store directory that the game reads at
/// startup to decide whether a user can be restored silently. Logging this at
/// the moment XAL's Java asks for its storage path lets us correlate a
/// "name-only/semi" main-menu state with what the store actually contained
/// (device token, cached user tokens, remembered webview flow) at that point.
fn log_xal_store_state(dir: &str) {
    let store = Path::new(dir).join("xal");
    let entries = match std::fs::read_dir(&store) {
        Ok(e) => e.filter_map(|x| x.ok()).collect::<Vec<_>>(),
        Err(e) => {
            log::warn!("XalStore: cannot list {}: {}", store.display(), e);
            return;
        }
    };
    if entries.is_empty() {
        log::warn!("XalStore: {} is empty — no cached device/user tokens", store.display());
        return;
    }
    let mut summary = Vec::new();
    for e in entries {
        let name = e.file_name().to_string_lossy().into_owned();
        let (size, mtime) = match e.metadata() {
            Ok(m) => (m.len(), m.modified().map(|t| format!("{:?}", t)).unwrap_or_default()),
            Err(_) => (0, String::new()),
        };
        let kind = match std::fs::read_to_string(e.path()) {
            Ok(s) => {
                let mut flags = Vec::new();
                for probe in [
                    ("deviceId", "deviceId"),
                    ("Dtoken", "Dtoken"),
                    ("Ttoken", "Ttoken"),
                    ("Xtoken", "Xtoken"),
                    ("Utoken", "Utoken"),
                    ("refresh_token", "refresh"),
                    ("WebViewFlowId", "WebViewFlow"),
                    ("WelcomeBackSisu", "welcomeBack"),
                    ("Serialized", "keyPointer"),
                    ("user_id", "userId"),
                ] {
                    if s.contains(probe.0) {
                        flags.push(probe.1.to_string());
                    }
                }
                if flags.is_empty() {
                    "other".to_string()
                } else {
                    flags.join(",")
                }
            }
            Err(_) => "<unreadable>".to_string(),
        };
        summary.push(format!("{} ({}B, {}, {})", name, size, truncate_ts(&mtime), kind));
    }
    log::info!(
        "XalStore: {} — {} entry(s): {}",
        store.display(),
        summary.len(),
        summary.join(" | ")
    );
}

fn truncate_ts(ts: &str) -> &str {
    // ISO timestamp "2026-08-11T18:36:09.000Z..." -> drop sub-second noise
    if let Some(idx) = ts.find('.') {
        &ts[..idx]
    } else {
        ts
    }
}

/// `Storage.getStoragePath(Landroid/content/Context;)Ljava/lang/String;`
#[no_mangle]
pub unsafe extern "C" fn Java_com_microsoft_xal_androidjava_Storage_getStoragePath(
    env: *mut JNIEnv,
    _clazz: jobject,
    _context: jobject,
) -> jstring {
    let dir = unsafe {
        let ptr = crate::path_helper::path_helper_get_primary_data_directory();
        if ptr.is_null() { return new_jstring(env, ""); }
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    };
    log::info!("XalJava: Storage.getStoragePath -> {}", dir);
    log_xal_store_state(&dir);
    new_jstring(env, &dir)
}

// ======== XboxLocalStorage (com/microsoft/xboxlive/LocalStorage) ========

#[no_mangle]
pub unsafe extern "C" fn Java_com_microsoft_xbox_idp_interop_Interop_getLocalStoragePath(
    env: *mut JNIEnv,
    _self: jobject,
    _context: jobject,
) -> jstring {
    let dir = unsafe {
        let ptr = crate::path_helper::path_helper_get_primary_data_directory();
        if ptr.is_null() { return new_jstring(env, ""); }
        CStr::from_ptr(ptr).to_string_lossy().into_owned()
    };
    log::info!("XboxInterop: getLocalStoragePath -> {}", dir);
    new_jstring(env, &dir)
}

#[no_mangle]
pub unsafe extern "C" fn Java_com_microsoft_xbox_idp_interop_Interop_readConfigFile(
    env: *mut JNIEnv,
    _self: jobject,
    _context: jobject,
) -> jstring {
    let config = read_config_file_content();
    log::info!("XboxInterop: readConfigFile -> {} bytes", config.len());
    new_jstring(env, &config)
}

#[no_mangle]
pub unsafe extern "C" fn Java_com_microsoft_xbox_idp_interop_Interop_getLocale(
    env: *mut JNIEnv,
    _self: jobject,
) -> jstring {
    new_jstring(env, "en")
}

#[no_mangle]
pub unsafe extern "C" fn Java_com_microsoft_xbox_idp_interop_Interop_invokeMSA(
    env: *mut JNIEnv,
    _self_: jobject,
    _context: jobject,
    request_code: jint,
    _is_prod: jboolean,
    cid: jstring,
) {
    let cid_str = jstring_to_string(env, cid);

    log::info!("XboxInterop: invokeMSA requestCode={} cid={}", request_code, cid_str);

    if request_code == 1 {
        // Silent sign-in — request an XBL token from the MSA daemon.
        log::info!("XboxInterop: silent token request for cid={}", cid_str);
        let cls = get_interop_class(env);
        if cls.is_null() { return; }
        match crate::xbox_auth::request_xbl_token(&cid_str, true) {
            crate::xbox_auth::XblTokenResult::Token(token) => {
                let ticket = token.binary_token
                    .or(token.xml_data)
                    .unwrap_or_default();
                ticket_callback_impl(env, cls, &ticket, request_code, TICKET_OK, "");
            }
            crate::xbox_auth::XblTokenResult::MustShowUi => {
                log::info!("XboxInterop: UI interaction required for silent sign-in");
                ticket_callback_impl(env, cls, "", request_code, TICKET_UI_INTERACTION_REQUIRED,
                    "UI interaction required");
            }
            crate::xbox_auth::XblTokenResult::Error(e) => {
                log::warn!("XboxInterop: silent sign-in failed: {}", e);
                ticket_callback_impl(env, cls, "", request_code, TICKET_UNKNOWN_ERROR, &e);
            }
        }
    } else if request_code == 6 {
        // Sign out
        sign_out_callback_impl(env);
    } else {
        log::error!("XboxInterop: unsupported requestCode {}", request_code);
    }
}

#[no_mangle]
pub unsafe extern "C" fn Java_com_microsoft_xbox_idp_interop_Interop_invokeAuthFlow(
    env: *mut JNIEnv,
    _self: jobject,
    user_ptr: jlong,
    _activity: jobject,
    _is_prod: jboolean,
    _sign_in_text: jstring,
) {
    log::info!("XboxInterop: invokeAuthFlow userPtr={}", user_ptr);
    let cls = get_interop_class(env);
    if cls.is_null() { return; }
    match crate::xbox_auth::pick_account() {
        Ok(cid) => auth_flow_callback_impl(env, cls, user_ptr, AUTH_FLOW_OK, &cid),
        Err(e) => {
            log::warn!("XboxInterop: auth flow failed: {}", e);
            auth_flow_callback_impl(env, cls, user_ptr, AUTH_FLOW_ERROR, "");
        }
    }
}

#[no_mangle]
pub unsafe extern "C" fn Java_com_microsoft_xbox_idp_interop_Interop_initCLL(
    env: *mut JNIEnv,
    _self: jobject,
    _arg0: jobject,
    arg1: jstring,
) {
    let cid = jstring_to_string(env, arg1);
    log::info!("XboxInterop: initCLL cid={}", cid);
    crate::cll_telemetry::init(&cid);
}

#[no_mangle]
pub unsafe extern "C" fn Java_com_microsoft_xbox_idp_interop_Interop_logCLL(
    env: *mut JNIEnv,
    _self: jobject,
    ticket: jstring,
    name: jstring,
    data: jstring,
) {
    let ticket = jstring_to_string(env, ticket);
    let name = jstring_to_string(env, name);
    let data = jstring_to_string(env, data);
    log::info!("XboxInterop: logCLL name={}", name);
    crate::cll_telemetry::log(&ticket, &name, &data);
}

// ======== Private callback helpers (call Java static methods) ========

unsafe fn ticket_callback_impl(env: *mut JNIEnv, cls: jclass, ticket: &str,
    request_code: i32, error_code: i32, error_str: &str) {
    let j_ticket = new_jstring(env, ticket);
    let j_error = new_jstring(env, error_str);
    let mut args = [
        jvalue { l: j_ticket as jobject },
        jvalue { i: request_code },
        jvalue { i: error_code },
        jvalue { l: j_error as jobject },
    ];
    log::info!("XboxInterop: ticket_callback ticket={} req={} err={} msg={}",
        ticket, request_code, error_code, error_str);
    call_static_void_method(env, cls, "ticket_callback",
        "(Ljava/lang/String;IILjava/lang/String;)V", &mut args);
}

unsafe fn auth_flow_callback_impl(env: *mut JNIEnv, cls: jclass,
    user_ptr: jlong, status: i32, cid: &str) {
    let j_cid = new_jstring(env, cid);
    let mut args = [
        jvalue { j: user_ptr },
        jvalue { i: status },
        jvalue { l: j_cid as jobject },
    ];
    log::info!("XboxInterop: auth_flow_callback userPtr={} status={} cid={}",
        user_ptr, status, cid);
    call_static_void_method(env, cls, "auth_flow_callback",
        "(JILjava/lang/String;)V", &mut args);
}

unsafe fn sign_out_callback_impl(env: *mut JNIEnv) {
    let cls = get_interop_class(env);
    if cls.is_null() { return; }
    let mut args: [jvalue; 0] = [];
    log::info!("XboxInterop: sign_out_callback");
    call_static_void_method(env, cls, "sign_out_callback", "()V", &mut args);
}

// ======== XboxLocalStorage (com/microsoft/xboxlive/LocalStorage) ========

#[no_mangle]
pub unsafe extern "C" fn Java_com_microsoft_xboxlive_LocalStorage_getPath(
    env: *mut JNIEnv,
    _self: jobject,
    context: jobject,
) -> jstring {
    // Delegates to XboxInterop.getLocalStoragePath
    Java_com_microsoft_xbox_idp_interop_Interop_getLocalStoragePath(env, _self, context)
}

// ======== Registration ========

pub fn register(env: *mut JNIEnv) {
    let interop_methods = [
        // DEX declares these with capital letters (GetLocalStoragePath /
        // ReadConfigFile); native libminecraftpe looks them up verbatim and
        // errors with "getLocalStoragePath returned a null path" on a miss.
        JNINativeMethod {
            name: b"GetLocalStoragePath\0".as_ptr() as *const c_char,
            signature: b"(Landroid/content/Context;)Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: Java_com_microsoft_xbox_idp_interop_Interop_getLocalStoragePath as *mut c_void,
        },
        JNINativeMethod {
            name: b"getLocalStoragePath\0".as_ptr() as *const c_char,
            signature: b"(Landroid/content/Context;)Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: Java_com_microsoft_xbox_idp_interop_Interop_getLocalStoragePath as *mut c_void,
        },
        JNINativeMethod {
            name: b"ReadConfigFile\0".as_ptr() as *const c_char,
            signature: b"(Landroid/content/Context;)Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: Java_com_microsoft_xbox_idp_interop_Interop_readConfigFile as *mut c_void,
        },
        JNINativeMethod {
            name: b"readConfigFile\0".as_ptr() as *const c_char,
            signature: b"(Landroid/content/Context;)Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: Java_com_microsoft_xbox_idp_interop_Interop_readConfigFile as *mut c_void,
        },
        JNINativeMethod {
            name: b"getLocale\0".as_ptr() as *const c_char,
            signature: b"()Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: Java_com_microsoft_xbox_idp_interop_Interop_getLocale as *mut c_void,
        },
        JNINativeMethod {
            name: b"initializeInterop\0".as_ptr() as *const c_char,
            signature: b"(Landroid/content/Context;)Z\0".as_ptr() as *const c_char,
            fnPtr: Java_com_microsoft_xbox_idp_interop_Interop_initializeInterop as *mut c_void,
        },
        JNINativeMethod {
            name: b"deinitializeInterop\0".as_ptr() as *const c_char,
            signature: b"()Z\0".as_ptr() as *const c_char,
            fnPtr: Java_com_microsoft_xbox_idp_interop_Interop_deinitializeInterop as *mut c_void,
        },
        JNINativeMethod {
            name: b"notificiation_registration_callback\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)V\0".as_ptr() as *const c_char,
            fnPtr: Java_com_microsoft_xbox_idp_interop_Interop_notificiation_registration_callback as *mut c_void,
        },
    ];

    let storage_methods = [
        JNINativeMethod {
            name: b"getPath\0".as_ptr() as *const c_char,
            signature: b"(Landroid/content/Context;)Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: Java_com_microsoft_xboxlive_LocalStorage_getPath as *mut c_void,
        },
    ];

    let interop_cls = unsafe {
        jnivm_find_class(env, b"com/microsoft/xbox/idp/interop/Interop\0".as_ptr() as *const c_char)
    };
    if !interop_cls.is_null() {
        let rc = unsafe {
            jnivm_register_natives(env, interop_cls, interop_methods.as_ptr(), interop_methods.len() as i32)
        };
        if rc != 0 {
            log::error!("xbox_live: RegisterNatives failed for Interop");
        } else {
            log::info!("xbox_live: registered {} Interop natives", interop_methods.len());
        }
    } else {
        log::warn!("xbox_live: could not find Interop class");
    }

    let storage_cls = unsafe {
        jnivm_find_class(env, b"com/microsoft/xboxlive/LocalStorage\0".as_ptr() as *const c_char)
    };
    if !storage_cls.is_null() {
        let rc = unsafe {
            jnivm_register_natives(env, storage_cls, storage_methods.as_ptr(), storage_methods.len() as i32)
        };
        if rc != 0 {
            log::error!("xbox_live: RegisterNatives failed for LocalStorage");
        } else {
            log::info!("xbox_live: registered LocalStorage natives");
        }
    } else {
        log::warn!("xbox_live: could not find LocalStorage class");
    }

    // The game's static XAL calls these Java helpers through the Rust VM
    // during XalInitialize. Register them so GetStaticMethodID / CallStatic*
    // resolve instead of returning null (which made the game throw).
    let xal_deviceinfo = [
        JNINativeMethod {
            name: b"GetOsVersion\0".as_ptr() as *const c_char,
            signature: b"()Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: Java_com_microsoft_xal_androidjava_DeviceInfo_GetOsVersion as *mut c_void,
        },
        JNINativeMethod {
            name: b"GetDeviceId\0".as_ptr() as *const c_char,
            signature: b"(Landroid/content/Context;)Ljava/lang/String;\0".as_ptr() as *const c_char,
            fnPtr: Java_com_microsoft_xal_androidjava_DeviceInfo_GetDeviceId as *mut c_void,
        },
    ];
    let xal_init_telemetry = [JNINativeMethod {
        name: b"initOneDS\0".as_ptr() as *const c_char,
        signature: b"(Landroid/content/Context;)V\0".as_ptr() as *const c_char,
        fnPtr: Java_com_microsoft_xal_androidjava_XalInitTelemetry_initOneDS as *mut c_void,
    }];
    let xal_storage = [JNINativeMethod {
        name: b"getStoragePath\0".as_ptr() as *const c_char,
        signature: b"(Landroid/content/Context;)Ljava/lang/String;\0".as_ptr() as *const c_char,
        fnPtr: Java_com_microsoft_xal_androidjava_Storage_getStoragePath as *mut c_void,
    }];

    let reg = |cls_name: &[u8], methods: &[JNINativeMethod]| unsafe {
        let cls = jnivm_find_class(env, cls_name.as_ptr() as *const c_char);
        if !cls.is_null() {
            let rc = jnivm_register_natives(env, cls, methods.as_ptr(), methods.len() as i32);
            log::info!(
                "xbox_live: register {} natives on {} = {}",
                methods.len(),
                String::from_utf8_lossy(&cls_name[..cls_name.len() - 1]),
                rc
            );
        } else {
            log::warn!("xbox_live: could not find XAL class");
        }
    };
    reg(
        b"com/microsoft/xal/androidjava/DeviceInfo\0",
        &xal_deviceinfo,
    );
    reg(
        b"com/microsoft/xal/androidjava/XalInitTelemetry\0",
        &xal_init_telemetry,
    );
    reg(b"com/microsoft/xal/androidjava/Storage\0", &xal_storage);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interop_registers_capitalized_dex_names() {
        unsafe {
            let vm = jnivm_create_vm();
            let env = jnivm_get_env(vm);
            assert!(!env.is_null());
            register(env);
            let cls = jnivm_find_class(
                env,
                b"com/microsoft/xbox/idp/interop/Interop\0".as_ptr() as *const c_char,
            );
            assert!(!cls.is_null());
            let sig = b"(Landroid/content/Context;)Ljava/lang/String;\0".as_ptr() as *const c_char;

            let mid_cap = jnivm_get_method_id(
                env,
                cls,
                b"GetLocalStoragePath\0".as_ptr() as *const c_char,
                sig,
            );
            assert_eq!(
                mid_cap as *mut c_void,
                Java_com_microsoft_xbox_idp_interop_Interop_getLocalStoragePath as *mut c_void,
                "GetLocalStoragePath must resolve to the native handler"
            );

            let mid_read = jnivm_get_method_id(
                env,
                cls,
                b"ReadConfigFile\0".as_ptr() as *const c_char,
                sig,
            );
            assert_eq!(
                mid_read as *mut c_void,
                Java_com_microsoft_xbox_idp_interop_Interop_readConfigFile as *mut c_void,
                "ReadConfigFile must resolve to the native handler"
            );
        }
    }
}
