use std::collections::HashMap;
use std::ffi::{c_char, c_void};
use std::net::TcpStream;
use std::os::fd::{AsRawFd, RawFd};
use std::sync::{Arc, Mutex};
use std::sync::OnceLock;
use std::time::Duration;

use libjnivm_sys::*;
use tungstenite::stream::MaybeTlsStream;

// WebSocket state stored per-instance
struct WebSocketState {
    url: String,
    ws_protocol: String,
    headers: Vec<(String, String)>,
    connected: bool,
    stream: Option<Arc<Mutex<tungstenite::WebSocket<MaybeTlsStream<TcpStream>>>>>,
}

// Map from jobject to WebSocket state
static WS_STATES: OnceLock<Mutex<HashMap<usize, Arc<Mutex<WebSocketState>>>>> = OnceLock::new();

fn ws_states() -> &'static Mutex<HashMap<usize, Arc<Mutex<WebSocketState>>>> {
    WS_STATES.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Wait until `fd` is readable (or `timeout` elapses, or poll errors).
/// Called without holding the stream mutex.
fn wait_socket_readable(fd: RawFd, timeout: Duration) -> bool {
    let mut pfd = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };
    let timeout_ms = timeout.as_millis().min(i32::MAX as u128) as i32;
    loop {
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc > 0 {
            return true;
        }
        if rc == 0 {
            return false;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            // Let the subsequent read surface the actual socket error.
            return true;
        }
    }
}

/// Temporarily switch the underlying socket between blocking and non-blocking
/// mode. Always called while holding the stream mutex so writes from
/// `sendMessage`/`disconnect` still observe the normal blocking semantics.
fn set_stream_nonblocking(
    ws: &mut tungstenite::WebSocket<MaybeTlsStream<TcpStream>>,
    nonblocking: bool,
) {
    match ws.get_mut() {
        MaybeTlsStream::Plain(tcp) => {
            let _ = tcp.set_nonblocking(nonblocking);
        }
        MaybeTlsStream::Rustls(tls) => {
            let _ = tls.sock.set_nonblocking(nonblocking);
        }
        _ => {}
    }
}

// Helper to get JNI vtable
fn get_iface(env: *mut JNIEnv) -> *mut JNINativeInterface {
    if env.is_null() {
        return std::ptr::null_mut();
    }
    unsafe { *(env as *mut *mut JNINativeInterface) }
}

// Helper to create a Java string
fn new_jstring(env: *mut JNIEnv, s: &str) -> jstring {
    let iface = get_iface(env);
    if iface.is_null() {
        return std::ptr::null_mut();
    }
    let new_string = match unsafe { (*iface).NewStringUTF } {
        Some(f) => f,
        None => return std::ptr::null_mut(),
    };
    let c_str = std::ffi::CString::new(s).unwrap_or_default();
    unsafe { new_string(env, c_str.as_ptr()) as jstring }
}

// Helper to read Java string
fn get_jstring_content(env: *mut JNIEnv, s: jstring) -> Option<String> {
    let iface = get_iface(env);
    if iface.is_null() {
        return None;
    }
    let get_chars = unsafe { (*iface).GetStringUTFChars }?;
    let release = unsafe { (*iface).ReleaseStringUTFChars };
    let c_str = unsafe { get_chars(env, s, std::ptr::null_mut()) };
    if c_str.is_null() {
        return None;
    }
    let result = Some(unsafe {
        std::ffi::CStr::from_ptr(c_str)
            .to_string_lossy()
            .into_owned()
    });
    if let Some(f) = release {
        unsafe { f(env, s, c_str) };
    }
    result
}

// Helper to call void method on object
fn call_void_method(env: *mut JNIEnv, obj: jobject, name: &str, sig: &str, args: &mut [jvalue]) {
    let iface = get_iface(env);
    if iface.is_null() {
        return;
    }
    let get_class = match unsafe { (*iface).GetObjectClass } {
        Some(f) => f,
        None => return,
    };
    let get_mid = match unsafe { (*iface).GetMethodID } {
        Some(f) => f,
        None => return,
    };
    let call = match unsafe { (*iface).CallVoidMethodA } {
        Some(f) => f,
        None => return,
    };

    let cls = unsafe { get_class(env, obj) };
    let name_c = std::ffi::CString::new(name).unwrap_or_default();
    let sig_c = std::ffi::CString::new(sig).unwrap_or_default();
    let mid = unsafe { get_mid(env, cls, name_c.as_ptr(), sig_c.as_ptr()) };
    if !mid.is_null() {
        // libjnivm-sys reads up to four jvalues from the array unconditionally;
        // pad short argument lists so callers never pass an OOB pointer.
        let mut padded = [jvalue { j: 0 }; 4];
        for (i, v) in args.iter().take(4).enumerate() {
            padded[i] = *v;
        }
        unsafe { call(env, obj, mid, padded.as_mut_ptr()) };
    }
}

fn notify_failure(self_ptr: usize, code: i32) {
    let (vm, env) = unsafe {
        let vm = jnivm_create_vm();
        (vm, jnivm_get_env(vm))
    };
    if env.is_null() {
        return;
    }
    let mut args = [jvalue { i: code }];
    call_void_method(env, self_ptr as jobject, "onFailure", "(I)V", &mut args);
}

fn notify_close(self_ptr: usize, code: i32) {
    let (vm, env) = unsafe {
        let vm = jnivm_create_vm();
        (vm, jnivm_get_env(vm))
    };
    if env.is_null() {
        return;
    }
    let mut args = [jvalue { i: code }];
    call_void_method(env, self_ptr as jobject, "onClose", "(I)V", &mut args);
}

// com/xbox/httpclient/HttpClientWebSocket constructor
#[no_mangle]
pub unsafe extern "C" fn Java_com_xbox_httpclient_HttpClientWebSocket_init(
    env: *mut JNIEnv,
    self_: jobject,
    owner: jlong,
) {
    let state = Arc::new(Mutex::new(WebSocketState {
        url: String::new(),
        ws_protocol: String::new(),
        headers: Vec::new(),
        connected: false,
        stream: None,
    }));

    log::info!("WebSocket init owner={:#x}", owner);
    let key = self_ as usize;
    if let Ok(mut states) = ws_states().lock() {
        states.insert(key, state);
    }

    // libHttpClient's native onOpen/onClose/onFailure/onMessage/
    // onBinaryMessage callbacks read the Java `owner:J` field first and return
    // immediately when it is 0. Store the handle on the VM object (the Rust
    // VM's SetLongField/getField side table), mirroring C++'s registered
    // HttpClientWebSocket::owner field.
    let iface = get_iface(env);
    if !iface.is_null() {
        let get_class = match (*iface).GetObjectClass { Some(f) => f, None => return };
        let get_fid = match (*iface).GetFieldID { Some(f) => f, None => return };
        let set_long = match (*iface).SetLongField { Some(f) => f, None => return };
        let cls = get_class(env, self_);
        if cls.is_null() {
            return;
        }
        let fid = get_fid(
            env,
            cls,
            b"owner\0".as_ptr() as *const c_char,
            b"J\0".as_ptr() as *const c_char,
        );
        if !fid.is_null() {
            set_long(env, self_, fid, owner);
        }
    }
}

// com/xbox/httpclient/HttpClientWebSocket destructor
#[no_mangle]
pub unsafe extern "C" fn Java_com_xbox_httpclient_HttpClientWebSocket_destroy(
    _env: *mut JNIEnv,
    self_: jobject,
) {
    let key = self_ as usize;
    if let Ok(mut states) = ws_states().lock() {
        states.remove(&key);
    }
}

// com/xbox/httpclient/HttpClientWebSocket.connect(Ljava/lang/String;Ljava/lang/String;)V
#[no_mangle]
pub unsafe extern "C" fn Java_com_xbox_httpclient_HttpClientWebSocket_connect(
    env: *mut JNIEnv,
    self_: jobject,
    url: jstring,
    wst: jstring,
) {
    let url_str = match get_jstring_content(env, url) {
        Some(s) => s,
        None => return,
    };
    let wst_str = match get_jstring_content(env, wst) {
        Some(s) => s,
        None => return,
    };

    let key = self_ as usize;
    let state = if let Ok(states) = ws_states().lock() {
        states.get(&key).cloned()
    } else {
        None
    };

    let state = match state {
        Some(s) => s,
        None => return,
    };

    log::info!("WebSocket connect url={} wst={}", url_str, wst_str);
    {
        if let Ok(mut s) = state.lock() {
            s.url = url_str.clone();
            s.ws_protocol = wst_str;
        }
    }

    let self_ptr = self_ as usize;
    let thread_state = state.clone();

    std::thread::spawn(move || {
        // Snapshot url + headers + subprotocol up front: the game calls
        // addHeader() before connect(), and the handshake must carry them
        // (the signaling service rejects unauthenticated upgrades with 400).
        let (url_str, headers, protocol) = {
            match thread_state.lock() {
                Ok(s) => (s.url.clone(), s.headers.clone(), s.ws_protocol.clone()),
                Err(_) => return,
            }
        };
        if !headers.is_empty() {
            log::info!(
                "WebSocket connecting to {} with {} header(s) [{}]",
                url_str,
                headers.len(),
                headers
                    .iter()
                    .map(|(k, _)| k.as_str())
                    .collect::<Vec<_>>()
                    .join(",")
            );
        }

        let request = {
            use tungstenite::client::IntoClientRequest;
            let mut req = match url_str.as_str().into_client_request() {
                Ok(r) => r,
                Err(e) => {
                    log::error!("WebSocket request build error: {:?}", e);
                    notify_failure(self_ptr, 1);
                    return;
                }
            };
            for (k, v) in &headers {
                let name =
                    match tungstenite::http::HeaderName::from_bytes(k.as_bytes()) {
                        Ok(n) => n,
                        Err(_) => continue,
                    };
                if let Ok(hv) = v.parse() {
                    req.headers_mut().insert(name, hv);
                }
            }
            if !protocol.is_empty() {
                if let Ok(v) = protocol.parse() {
                    req.headers_mut()
                        .insert("Sec-WebSocket-Protocol", v);
                }
            }
            req
        };

        let (mut ws_stream, _response) = match tungstenite::connect(request) {
            Ok(r) => r,
            Err(tungstenite::Error::Http(resp)) => {
                let status = resp.status().as_u16() as i32;
                log::error!(
                    "WebSocket handshake rejected: {} body={:?} resp_headers={:?}",
                    resp.status(),
                    resp.body(),
                    resp.headers()
                );
                notify_failure(self_ptr, status);
                return;
            }
            Err(e) => {
                log::error!("WebSocket connection error: {}", e);
                notify_failure(self_ptr, 1);
                return;
            }
        };

        log::info!("WebSocket connected");

        // Reads are performed in non-blocking mode while holding the stream
        // mutex, and the reader waits for socket readability with `poll`
        // *outside* the mutex. This keeps `sendMessage` / `disconnect` able to
        // acquire the mutex immediately on an idle connection.
        const READ_POLL_TIMEOUT: Duration = Duration::from_millis(50);
        let mut socket_fd: Option<RawFd> = None;
        match ws_stream.get_mut() {
            MaybeTlsStream::Plain(tcp) => {
                let _ = tcp.set_read_timeout(Some(READ_POLL_TIMEOUT));
                socket_fd = Some(tcp.as_raw_fd());
            }
            MaybeTlsStream::Rustls(tls) => {
                let _ = tls.sock.set_read_timeout(Some(READ_POLL_TIMEOUT));
                socket_fd = Some(tls.sock.as_raw_fd());
            }
            _ => {}
        }

        let stream = Arc::new(Mutex::new(ws_stream));

        {
            if let Ok(mut s) = thread_state.lock() {
                s.stream = Some(stream.clone());
                s.connected = true;
            }
        }

        // Call onOpen callback
        {
            let vm = jnivm_create_vm();
            let env = jnivm_get_env(vm);
            if !env.is_null() {
                let mut args: [jvalue; 0] = [];
                call_void_method(env, self_ptr as jobject, "onOpen", "()V", &mut args);
            }
        }

        // Read messages in a loop
        use tungstenite::Message;

        // True initially and after each delivered message so any frames already
        // buffered inside tungstenite are drained before we fall back to poll().
        let mut try_read_now = true;
        loop {
            let connected = {
                match thread_state.lock() {
                    Ok(s) => s.connected,
                    Err(_) => false,
                }
            };
            if !connected {
                break;
            }

            if !try_read_now {
                match socket_fd {
                    Some(fd) => {
                        // Wait for the socket without holding `stream`.
                        if !wait_socket_readable(fd, READ_POLL_TIMEOUT) {
                            continue;
                        }
                        let connected = {
                            match thread_state.lock() {
                                Ok(s) => s.connected,
                                Err(_) => false,
                            }
                        };
                        if !connected {
                            break;
                        }
                    }
                    None => {
                        // No pollable fd: fall back to the read timeout below.
                    }
                }
            }

            let msg = {
                let mut guard = match stream.lock() {
                    Ok(g) => g,
                    Err(_) => break,
                };
                // Non-blocking read: the stream mutex is never held while
                // waiting for network data.
                set_stream_nonblocking(&mut guard, true);
                let result = guard.read();
                set_stream_nonblocking(&mut guard, false);
                result
            };

            match msg {
                Ok(Message::Text(text)) => {
                    try_read_now = true;
                    log::debug!("WebSocket got text: {}", text);
                    let vm = jnivm_create_vm();
                    let env = jnivm_get_env(vm);
                    if !env.is_null() {
                        let jstr = new_jstring(env, &text);
                        if !jstr.is_null() {
                            let mut args = [jvalue { l: jstr as jobject }];
                            call_void_method(env, self_ptr as jobject, "onMessage",
                                "(Ljava/lang/String;)V", &mut args);
                        }
                    }
                }
                Ok(Message::Binary(data)) => {
                    try_read_now = true;
                    log::debug!("WebSocket got binary: {} bytes", data.len());
                    // libjnivm-sys does not support NewDirectByteBuffer or ByteBuffer.wrap
                    // Skip onBinaryMessage callback for now
                }
                Ok(Message::Close(_)) => {
                    log::info!("WebSocket closed by server");
                    break;
                }
                Ok(Message::Ping(_)) => {
                    try_read_now = true;
                }
                Ok(_) => {
                    try_read_now = true;
                }
                Err(tungstenite::Error::Io(ref e))
                    if matches!(
                        e.kind(),
                        std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::Interrupted
                    ) =>
                {
                    // No complete message available; wait for readability
                    // outside the stream mutex.
                    try_read_now = false;
                }
                Err(e) => {
                    log::error!("WebSocket read error: {}", e);
                    break;
                }
            }
        }

        {
            if let Ok(mut s) = thread_state.lock() {
                s.connected = false;
            }
        }

        // C++ parity: notify onClose on every exit path after a successful
        // connect (server close, EOF, read error, or disconnect()), so
        // libHttpClient removes its routed handler and completes the socket.
        notify_close(self_ptr, 0);
        log::info!("WebSocket disconnected");
    });
}

// com/xbox/httpclient/HttpClientWebSocket.addHeader(Ljava/lang/String;Ljava/lang/String;)V
#[no_mangle]
pub unsafe extern "C" fn Java_com_xbox_httpclient_HttpClientWebSocket_addHeader(
    env: *mut JNIEnv,
    self_: jobject,
    name: jstring,
    value: jstring,
) {
    let name_str = match get_jstring_content(env, name) {
        Some(s) => s,
        None => return,
    };
    let value_str = match get_jstring_content(env, value) {
        Some(s) => s,
        None => return,
    };

    let key = self_ as usize;
    if let Ok(states) = ws_states().lock() {
        if let Some(state) = states.get(&key) {
            if let Ok(mut s) = state.lock() {
                let preview: String = value_str.chars().take(24).collect();
                log::info!("WebSocket addHeader {}={}", name_str, preview);
                s.headers.push((name_str, value_str));
            }
        }
    }
}

// com/xbox/httpclient/HttpClientWebSocket.sendMessage(Ljava/lang/String;)Z
#[no_mangle]
pub unsafe extern "C" fn Java_com_xbox_httpclient_HttpClientWebSocket_sendMessage(
    env: *mut JNIEnv,
    self_: jobject,
    msg: jstring,
) -> jboolean {
    let key = self_ as usize;
    let (connected, stream) = if let Ok(states) = ws_states().lock() {
        if let Some(state) = states.get(&key) {
            if let Ok(s) = state.lock() {
                (s.connected, s.stream.clone())
            } else { return 0 }
        } else { return 0 }
    } else { return 0 };

    if !connected {
        return 0;
    }

    let text = match get_jstring_content(env, msg) {
        Some(s) => s,
        None => return 0,
    };

    if let Some(stream) = stream {
        if let Ok(mut guard) = stream.lock() {
            if let Err(e) = guard.send(tungstenite::Message::Text(text)) {
                log::error!("WebSocket send error: {}", e);
                return 0;
            }
        }
    }
    1
}

// com/xbox/httpclient/HttpClientWebSocket.sendBinaryMessage(Ljava/nio/ByteBuffer;)Z
#[no_mangle]
pub unsafe extern "C" fn Java_com_xbox_httpclient_HttpClientWebSocket_sendBinaryMessage(
    _env: *mut JNIEnv,
    self_: jobject,
    _msg: jobject,
) -> jboolean {
    let key = self_ as usize;
    let (connected, _stream) = if let Ok(states) = ws_states().lock() {
        if let Some(state) = states.get(&key) {
            if let Ok(s) = state.lock() {
                (s.connected, s.stream.clone())
            } else { return 0 }
        } else { return 0 }
    } else { return 0 };

    if !connected {
        return 0;
    }

    // For binary messages, we'd need to read the ByteBuffer data
    // libjnivm-sys NewDirectByteBuffer is a stub, so skip for now
    log::warn!("WebSocket binary message send not fully implemented");
    1
}

// com/xbox/httpclient/HttpClientWebSocket.disconnect(I)V
#[no_mangle]
pub unsafe extern "C" fn Java_com_xbox_httpclient_HttpClientWebSocket_disconnect(
    _env: *mut JNIEnv,
    self_: jobject,
    _id: jint,
) {
    let key = self_ as usize;

    // Clone the state Arc while holding WS_STATES, then release the global map
    // lock before waiting on any per-connection lock.
    let state = if let Ok(states) = ws_states().lock() {
        states.get(&key).cloned()
    } else {
        None
    };

    let state = match state {
        Some(s) => s,
        None => return,
    };

    // Mark disconnected and take the stream under a short-lived state lock.
    let stream = {
        match state.lock() {
            Ok(mut s) => {
                s.connected = false;
                s.stream.take()
            }
            Err(_) => return,
        }
    };

    // Close the stream without holding WS_STATES or the state lock. The reader
    // releases the stream mutex within its short read-poll timeout.
    if let Some(stream) = stream {
        if let Ok(mut guard) = stream.lock() {
            let _ = guard.close(None);
        }
    }
}

// com/xbox/httpclient/HttpClientWebSocket.setPingInterval(J)V
#[no_mangle]
pub unsafe extern "C" fn Java_com_xbox_httpclient_HttpClientWebSocket_setPingInterval(
    _env: *mut JNIEnv,
    _self_: jobject,
    interval: jlong,
) {
    // The DEX declares this method; both C++ FakeJni and our VM treat it as a
    // no-op (tungstenite handles protocol ping/pong on read).
    log::debug!("WebSocket setPingInterval {}", interval);
}

// Register native methods with libjnivm-sys
pub fn register(env: *mut JNIEnv) {
    let methods = [
        JNINativeMethod {
            name: b"<init>\0".as_ptr() as *const c_char,
            signature: b"(J)V\0".as_ptr() as *const c_char,
            fnPtr: Java_com_xbox_httpclient_HttpClientWebSocket_init as *mut c_void,
        },
        JNINativeMethod {
            name: b"destroy\0".as_ptr() as *const c_char,
            signature: b"()V\0".as_ptr() as *const c_char,
            fnPtr: Java_com_xbox_httpclient_HttpClientWebSocket_destroy as *mut c_void,
        },
        JNINativeMethod {
            name: b"connect\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;Ljava/lang/String;)V\0".as_ptr() as *const c_char,
            fnPtr: Java_com_xbox_httpclient_HttpClientWebSocket_connect as *mut c_void,
        },
        JNINativeMethod {
            name: b"addHeader\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;Ljava/lang/String;)V\0".as_ptr() as *const c_char,
            fnPtr: Java_com_xbox_httpclient_HttpClientWebSocket_addHeader as *mut c_void,
        },
        JNINativeMethod {
            name: b"sendMessage\0".as_ptr() as *const c_char,
            signature: b"(Ljava/lang/String;)Z\0".as_ptr() as *const c_char,
            fnPtr: Java_com_xbox_httpclient_HttpClientWebSocket_sendMessage as *mut c_void,
        },
        JNINativeMethod {
            name: b"sendBinaryMessage\0".as_ptr() as *const c_char,
            signature: b"(Ljava/nio/ByteBuffer;)Z\0".as_ptr() as *const c_char,
            fnPtr: Java_com_xbox_httpclient_HttpClientWebSocket_sendBinaryMessage as *mut c_void,
        },
        JNINativeMethod {
            name: b"disconnect\0".as_ptr() as *const c_char,
            signature: b"(I)V\0".as_ptr() as *const c_char,
            fnPtr: Java_com_xbox_httpclient_HttpClientWebSocket_disconnect as *mut c_void,
        },
        JNINativeMethod {
            name: b"setPingInterval\0".as_ptr() as *const c_char,
            signature: b"(J)V\0".as_ptr() as *const c_char,
            fnPtr: Java_com_xbox_httpclient_HttpClientWebSocket_setPingInterval as *mut c_void,
        },
    ];

    let cls = unsafe {
        jnivm_find_class(
            env,
            b"com/xbox/httpclient/HttpClientWebSocket\0".as_ptr() as *const c_char,
        )
    };
    if cls.is_null() {
        log::warn!("Could not find HttpClientWebSocket class");
        return;
    }
    unsafe {
        jnivm_register_natives(env, cls, methods.as_ptr(), methods.len() as i32);
    }
    log::info!("Registered HttpClientWebSocket native methods");
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::net::TcpListener;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    // A fake JNIEnv backed by the real libjnivm-sys VM: its GetStringUTFChars
    // treats a jstring as a NUL-terminated C string pointer (see
    // libjnivm-sys/src/impl_strings.rs), and GetObjectClass/GetMethodID are
    // safe no-ops for unknown handles. That lets us drive the real
    // HttpClientWebSocket native entry points without the game.
    fn test_env() -> *mut JNIEnv {
        unsafe {
            let vm = jnivm_create_vm();
            jnivm_get_env(vm)
        }
    }

    fn as_jstring(s: &str) -> (std::ffi::CString, jstring) {
        let c = std::ffi::CString::new(s).unwrap();
        let p = c.as_ptr() as jstring;
        (c, p)
    }

    /// Local WebSocket server that completes the handshake and then stays
    /// completely silent (never reads or writes) until the process exits.
    /// A real reader blocks in `read()` waiting for server frames.
    fn start_silent_ws_server() -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            if let Ok((stream, _)) = listener.accept() {
                if let Ok(ws) = tungstenite::accept(stream) {
                    // Hold the connection open and silent.
                    std::thread::sleep(Duration::from_secs(60));
                    drop(ws);
                }
            }
        });
        format!("ws://{}/", addr)
    }

    /// Drives the real init + connect path against a silent server and waits
    /// until the reader thread is blocked inside `stream.lock() -> read()`.
    fn connect_to_silent_server(key: usize) -> Arc<Mutex<WebSocketState>> {
        let env = test_env();
        assert!(!env.is_null(), "libjnivm-sys env unavailable");
        unsafe {
            Java_com_xbox_httpclient_HttpClientWebSocket_init(env, key as jobject, 0);
        }
        let url = start_silent_ws_server();
        let (_u, url_j) = as_jstring(&url);
        let (_w, proto_j) = as_jstring("");
        unsafe {
            Java_com_xbox_httpclient_HttpClientWebSocket_connect(
                env,
                key as jobject,
                url_j,
                proto_j,
            );
        }

        let state = {
            let states = ws_states().lock().unwrap();
            states
                .get(&key)
                .cloned()
                .expect("WebSocket state registered by init")
        };

        // Wait for the background connect thread to complete the handshake.
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let connected = { state.lock().unwrap().connected };
            if connected {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "websocket failed to connect to local silent server"
            );
            std::thread::sleep(Duration::from_millis(5));
        }

        // Wait until the reader is actually holding the stream mutex (blocked
        // in read()) so the send/disconnect path deterministically contends
        // for it. On a fixed implementation this may never happen; cap the
        // wait and proceed either way.
        let deadline = Instant::now() + Duration::from_millis(500);
        loop {
            let stream = { state.lock().unwrap().stream.clone() };
            if let Some(st) = stream {
                if st.try_lock().is_err() {
                    break;
                }
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        state
    }

    fn run_child_with_timeout(test_name: &str, timeout: Duration) {
        let exe = std::env::current_exe().expect("current_exe");
        let mut child = Command::new(exe)
            .args([
                "--exact",
                test_name,
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("WS_C10_CHILD", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn child test process");

        let deadline = Instant::now() + timeout;
        loop {
            match child.try_wait().expect("try_wait") {
                Some(status) => {
                    let mut out = String::new();
                    let mut err = String::new();
                    if let Some(mut s) = child.stdout.take() {
                        let _ = s.read_to_string(&mut out);
                    }
                    if let Some(mut s) = child.stderr.take() {
                        let _ = s.read_to_string(&mut err);
                    }
                    assert!(
                        status.success(),
                        "child `{}` failed ({:?})\nstdout:\n{}\nstderr:\n{}",
                        test_name,
                        status,
                        out,
                        err
                    );
                    return;
                }
                None => {
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!(
                            "BUG CONFIRMED (C10): `{}` did not finish within {:?} — \
                             blocked/deadlocked while reader holds the stream mutex across blocking read()",
                            test_name, timeout
                        );
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        }
    }

    #[test]
    fn websocket_owner_field_is_stored_on_object() {
        let env = test_env();
        assert!(!env.is_null());
        let key = 0x3000usize;
        let owner = 0x7fa4d4153f88i64;
        unsafe {
            Java_com_xbox_httpclient_HttpClientWebSocket_init(env, key as jobject, owner);
        }
        let owner_read = unsafe {
            let iface = *(env as *mut *mut JNINativeInterface);
            let get_fid = (*iface).GetFieldID.expect("GetFieldID");
            let get_long = (*iface).GetLongField.expect("GetLongField");
            let fid = get_fid(
                env,
                std::ptr::null_mut(),
                b"owner\0".as_ptr() as *const c_char,
                b"J\0".as_ptr() as *const c_char,
            );
            assert!(!fid.is_null());
            get_long(env, key as jobject, fid)
        };
        assert_eq!(owner_read, owner, "owner field must be readable by libHttpClient callbacks");
        // Keep the test state local to this key.
        let _ = ws_states().lock().unwrap().remove(&key);
    }

    #[test]
    fn c10_send_message_does_not_hang_while_reader_is_blocked() {
        run_child_with_timeout(
            "jni::websocket::tests::c10_child_send_message_should_not_block",
            Duration::from_secs(3),
        );
    }

    #[test]
    fn c10_disconnect_does_not_hang_while_reader_is_blocked() {
        run_child_with_timeout(
            "jni::websocket::tests::c10_child_disconnect_should_not_block",
            Duration::from_secs(3),
        );
    }

    // ---- Child tests run in an isolated subprocess by the tests above. ----
    // They are #[ignore]d and no-op unless spawned by the parent (which sets
    // WS_C10_CHILD=1), so `cargo test -- --ignored` cannot hang the suite.

    #[test]
    #[ignore]
    fn c10_child_send_message_should_not_block() {
        if std::env::var("WS_C10_CHILD").as_deref() != Ok("1") {
            eprintln!("c10 child test: run via c10_send_message_does_not_hang");
            return;
        }
        let key = 0x1000usize;
        let _state = connect_to_silent_server(key);
        let env = test_env();
        let (_msg, msg_j) = as_jstring("hello");

        let start = Instant::now();
        let ok = unsafe {
            Java_com_xbox_httpclient_HttpClientWebSocket_sendMessage(
                env,
                key as jobject,
                msg_j,
            )
        };
        let elapsed = start.elapsed();
        assert_eq!(ok, 1, "sendMessage should succeed on an open connection");
        assert!(
            elapsed < Duration::from_secs(2),
            "sendMessage blocked for {:?} waiting on the reader's stream mutex",
            elapsed
        );
    }

    #[test]
    #[ignore]
    fn c10_child_disconnect_should_not_block() {
        if std::env::var("WS_C10_CHILD").as_deref() != Ok("1") {
            eprintln!("c10 child test: run via c10_disconnect_does_not_hang");
            return;
        }
        let key = 0x2000usize;
        let _state = connect_to_silent_server(key);
        let env = test_env();

        let start = Instant::now();
        unsafe {
            Java_com_xbox_httpclient_HttpClientWebSocket_disconnect(env, key as jobject, 0);
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed < Duration::from_secs(2),
            "disconnect blocked for {:?} waiting on the reader's stream mutex",
            elapsed
        );
    }
}
