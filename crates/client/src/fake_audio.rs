//! Rust port of the C++ `fake_audio.cpp`/`fake_audio.h` (AAudio stub backend).
//! FMOD's setOutput hook keeps AAudio; FMOD then dlopen's libaaudio.so and
//! calls the `AAudio*` API. The real libaaudio.so is never loaded — these
//! symbols are registered with the Rust linker via `mc_register_aaudio_stub`
//! (called from `crate::startup::setup_android_hooks`). The game treats
//! `AAudioStreamBuilder`/`AAudioStream` as opaque handles, so the struct
//! layout is launcher-internal; only pointer identity crosses the boundary.

use std::collections::HashMap;
use std::ffi::{c_char, c_void, CStr};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

const AAUDIO_OK: i32 = 0;

const AAUDIO_FORMAT_INVALID: i32 = -1;
const AAUDIO_FORMAT_PCM_I16: i32 = 1;
const AAUDIO_FORMAT_PCM_FLOAT: i32 = 2;
const AAUDIO_FORMAT_PCM_I24_PACKED: i32 = 3;
const AAUDIO_FORMAT_PCM_I32: i32 = 4;

// Values from NDK aaudio/AAudio.h (enum order matters to FMOD).
const AAUDIO_STREAM_STATE_OPEN: i32 = 2;
const AAUDIO_STREAM_STATE_STARTED: i32 = 4;
const AAUDIO_STREAM_STATE_STOPPED: i32 = 10;
const AAUDIO_STREAM_STATE_CLOSED: i32 = 12;
const AAUDIO_ERROR_TIMEOUT: i32 = -885; // AAUDIO_ERROR_TIMEOUT from AAudio.h

type AudioDataCallback = extern "C" fn(*mut c_void, *mut c_void, *mut c_void, i32);
type AudioErrorCallback = extern "C" fn(*mut c_void, *mut c_void, i32);

#[repr(C)]
struct FakeAudioStreamBuilder {
    data_callback: Option<AudioDataCallback>,
    data_callback_user: *mut c_void,
    error_callback: Option<AudioErrorCallback>,
    error_callback_user: *mut c_void,
    buffer_cap: i32,
}

#[repr(C)]
struct FakeAudioStream {
    data_callback: Option<AudioDataCallback>,
    data_callback_user: *mut c_void,
    error_callback: Option<AudioErrorCallback>,
    error_callback_user: *mut c_void,
    buffer_cap: i32,
    buffer_size: AtomicI32,
    sample_rate: i32,
    channel_count: i32,
    format: i32,
    // Guards `audio_buffer` / `audio_buffer_size` against concurrent resize
    // from `AAudioStream_setBufferSizeInFrames` and use by the playback thread.
    buffer_lock: Mutex<()>,
    audio_buffer: *mut c_void,
    audio_buffer_size: usize,
    playback_thread: Option<JoinHandle<()>>,
    // AAudioStream state machine (OPEN -> STARTED -> STOPPED -> CLOSED).
    state: AtomicI32,
    running: Arc<AtomicBool>,
}

fn get_bytes_per_sample(format: i32) -> i32 {
    match format {
        AAUDIO_FORMAT_INVALID => 0,
        AAUDIO_FORMAT_PCM_I16 => 2,
        AAUDIO_FORMAT_PCM_FLOAT | AAUDIO_FORMAT_PCM_I32 => 4,
        AAUDIO_FORMAT_PCM_I24_PACKED => 3,
        _ => 1,
    }
}

fn read_env_int(name: &str, def: i32) -> i32 {
    match std::env::var(name) {
        Ok(v) => v.parse::<i32>().unwrap_or(def),
        Err(_) => def,
    }
}

fn update_defaults() {
    let sample_rate = read_env_int("AUDIO_SAMPLE_RATE", 48000);
    let channels = read_env_int("AUDIO_CHANNEL_COUNT", 2);
    let buf = read_env_int("AUDIO_BUFFER_FRAMES", 512);
    DEFAULT_SAMPLE_RATE.store(sample_rate, Ordering::SeqCst);
    DEFAULT_NUM_CHANNELS.store(channels, Ordering::SeqCst);
    DEFAULT_BUF_SIZE.store(buf, Ordering::SeqCst);
    crate::fmod_utils::mc_fmod_set_sample_rate(sample_rate);
}

static DEFAULT_SAMPLE_RATE: AtomicI32 = AtomicI32::new(48000);
static DEFAULT_NUM_CHANNELS: AtomicI32 = AtomicI32::new(2);
static DEFAULT_BUF_SIZE: AtomicI32 = AtomicI32::new(512);

fn default_sample_rate() -> i32 {
    DEFAULT_SAMPLE_RATE.load(Ordering::SeqCst)
}
fn default_num_channels() -> i32 {
    DEFAULT_NUM_CHANNELS.load(Ordering::SeqCst)
}
fn default_buf_size() -> i32 {
    DEFAULT_BUF_SIZE.load(Ordering::SeqCst)
}

// ---- AAudio stub functions -------------------------------------------------

extern "C" fn aaudio_open_stream(
    builder: *mut FakeAudioStreamBuilder,
    stream: *mut *mut FakeAudioStream,
) -> i32 {
    eprintln!("=== FakeAudio: AAudioStreamBuilder_openStream called ===");
    if builder.is_null() || stream.is_null() {
        return AAUDIO_OK;
    }
    let builder = unsafe { &*builder };
    let s = Box::new(FakeAudioStream {
        data_callback: builder.data_callback,
        data_callback_user: builder.data_callback_user,
        error_callback: builder.error_callback,
        error_callback_user: builder.error_callback_user,
        buffer_cap: builder.buffer_cap,
        buffer_size: AtomicI32::new(default_buf_size()),
        sample_rate: default_sample_rate(),
        channel_count: default_num_channels(),
        format: AAUDIO_FORMAT_PCM_I16,
        buffer_lock: Mutex::new(()),
        audio_buffer: std::ptr::null_mut(),
        audio_buffer_size: 0,
        playback_thread: None,
        state: AtomicI32::new(AAUDIO_STREAM_STATE_OPEN),
        running: Arc::new(AtomicBool::new(false)),
    });
    let s = Box::into_raw(s);
    unsafe {
        (*s).audio_buffer_size =
            (builder.buffer_cap * get_bytes_per_sample((*s).format) * (*s).channel_count)
                .max(0) as usize;
        (*s).audio_buffer = libc::malloc((*s).audio_buffer_size.max(1));
        *stream = s;
    }
    AAUDIO_OK
}

extern "C" fn aaudio_create_stream_builder(builder: *mut *mut FakeAudioStreamBuilder) -> i32 {
    eprintln!("=== FakeAudio: AAudio_createStreamBuilder called ===");
    update_defaults();
    if !builder.is_null() {
        let b = Box::new(FakeAudioStreamBuilder {
            data_callback: None,
            data_callback_user: std::ptr::null_mut(),
            error_callback: None,
            error_callback_user: std::ptr::null_mut(),
            buffer_cap: default_buf_size(),
        });
        unsafe { *builder = Box::into_raw(b) };
    }
    AAUDIO_OK
}

extern "C" fn aaudio_stream_builder_set_buffer_capacity_in_frames(
    builder: *mut FakeAudioStreamBuilder,
    new_cap: i32,
) {
    if !builder.is_null() {
        unsafe { (*builder).buffer_cap = new_cap };
    }
}

extern "C" fn aaudio_stream_builder_set_data_callback(
    builder: *mut FakeAudioStreamBuilder,
    callback: Option<AudioDataCallback>,
    user_data: *mut c_void,
) {
    if !builder.is_null() {
        unsafe {
            (*builder).data_callback = callback;
            (*builder).data_callback_user = user_data;
        }
    }
}

extern "C" fn aaudio_stream_get_xrun_count(_stream: *mut FakeAudioStream) -> i32 {
    0
}

extern "C" fn aaudio_stream_get_device_id(_stream: *mut FakeAudioStream) -> i32 {
    0
}

extern "C" fn aaudio_stream_builder_set_device_id(
    _builder: *mut FakeAudioStreamBuilder,
    _id: i32,
) {
}

extern "C" fn aaudio_stream_builder_set_sample_rate(
    _builder: *mut FakeAudioStreamBuilder,
    _rate: i32,
) {
}

extern "C" fn aaudio_stream_builder_set_channel_count(
    _builder: *mut FakeAudioStreamBuilder,
    _count: i32,
) {
}

extern "C" fn aaudio_stream_builder_set_format(
    _builder: *mut FakeAudioStreamBuilder,
    _format: i32,
) {
}

extern "C" fn aaudio_stream_builder_set_sharing_mode(
    _builder: *mut FakeAudioStreamBuilder,
    _mode: i32,
) {
}

extern "C" fn aaudio_stream_builder_set_error_callback(
    builder: *mut FakeAudioStreamBuilder,
    callback: Option<AudioErrorCallback>,
    user_data: *mut c_void,
) {
    if !builder.is_null() {
        unsafe {
            (*builder).error_callback = callback;
            (*builder).error_callback_user = user_data;
        }
    }
}

extern "C" fn aaudio_stream_get_buffer_size_in_frames(stream: *mut FakeAudioStream) -> i32 {
    if stream.is_null() {
        0
    } else {
        unsafe { (*stream).buffer_size.load(Ordering::SeqCst) }
    }
}

extern "C" fn aaudio_stream_close(stream: *mut FakeAudioStream) -> i32 {
    if stream.is_null() {
        return AAUDIO_OK;
    }
    let stream = unsafe { &mut *stream };
    stream.running.store(false, Ordering::SeqCst);
    stream.state.store(AAUDIO_STREAM_STATE_CLOSED, Ordering::SeqCst);
    if let Some(h) = stream.playback_thread.take() {
        let _ = h.join();
    }
    {
        let _guard = match stream.buffer_lock.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(),
        };
        unsafe {
            if !stream.audio_buffer.is_null() {
                libc::free(stream.audio_buffer);
            }
        }
        stream.audio_buffer = std::ptr::null_mut();
        stream.audio_buffer_size = 0;
    }
    AAUDIO_OK
}

extern "C" fn aaudio_stream_builder_set_direction(
    _builder: *mut FakeAudioStreamBuilder,
    _direction: i32,
) {
}

extern "C" fn aaudio_stream_set_buffer_size_in_frames(
    stream: *mut FakeAudioStream,
    new_size: i32,
) -> i32 {
    if stream.is_null() || new_size <= 0 {
        return -1;
    }
    let stream = unsafe { &mut *stream };
    let _guard = match stream.buffer_lock.lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    };
    let new_audio_size = ((new_size as i64)
        * (stream.channel_count.max(0) as i64)
        * (get_bytes_per_sample(stream.format).max(0) as i64))
        .max(0) as usize;
    // Allocate the new buffer before publishing the new pointer/size, so the
    // playback thread never sees a size that does not match the allocation.
    let new_ptr = unsafe { libc::realloc(stream.audio_buffer, new_audio_size.max(1)) };
    if new_ptr.is_null() {
        return -1;
    }
    stream.audio_buffer = new_ptr;
    stream.audio_buffer_size = new_audio_size;
    stream.buffer_size.store(new_size, Ordering::SeqCst);
    new_size
}

extern "C" fn aaudio_stream_get_channel_count(stream: *mut FakeAudioStream) -> i32 {
    if stream.is_null() {
        0
    } else {
        unsafe { (*stream).channel_count }
    }
}

extern "C" fn aaudio_stream_get_frames_per_burst(stream: *mut FakeAudioStream) -> i32 {
    if stream.is_null() {
        0
    } else {
        unsafe { (*stream).buffer_size.load(Ordering::SeqCst) }
    }
}

extern "C" fn aaudio_stream_builder_delete(builder: *mut FakeAudioStreamBuilder) {
    if !builder.is_null() {
        unsafe { drop(Box::from_raw(builder)) };
    }
}

extern "C" fn aaudio_stream_request_stop(stream: *mut FakeAudioStream) -> i32 {
    if stream.is_null() {
        return AAUDIO_OK;
    }
    let stream = unsafe { &mut *stream };
    stream.running.store(false, Ordering::SeqCst);
    stream.state.store(AAUDIO_STREAM_STATE_STOPPED, Ordering::SeqCst);
    if let Some(h) = stream.playback_thread.take() {
        let _ = h.join();
    }
    crate::jni::audio::rust_audio_stop();
    AAUDIO_OK
}

extern "C" fn aaudio_stream_get_buffer_capacity_in_frames(stream: *mut FakeAudioStream) -> i32 {
    if stream.is_null() {
        0
    } else {
        unsafe { (*stream).buffer_cap }
    }
}

extern "C" fn aaudio_stream_builder_set_input_preset(
    _builder: *mut FakeAudioStreamBuilder,
    _preset: i32,
) {
}

extern "C" fn aaudio_stream_get_sample_rate(stream: *mut FakeAudioStream) -> i32 {
    if stream.is_null() {
        0
    } else {
        unsafe { (*stream).sample_rate }
    }
}

extern "C" fn aaudio_stream_read(
    _stream: *mut FakeAudioStream,
    _buffer: *mut c_void,
    _num_frames: i32,
    _timeout_nanos: i64,
) -> i32 {
    0
}

extern "C" fn aaudio_stream_builder_set_performance_mode(
    _builder: *mut FakeAudioStreamBuilder,
    _mode: i32,
) {
}

extern "C" fn aaudio_stream_get_state(stream: *mut FakeAudioStream) -> i32 {
    if stream.is_null() {
        return AAUDIO_STREAM_STATE_CLOSED;
    }
    unsafe { (*stream).state.load(Ordering::SeqCst) }
}

extern "C" fn aaudio_stream_get_format(stream: *mut FakeAudioStream) -> i32 {
    if stream.is_null() {
        AAUDIO_FORMAT_INVALID
    } else {
        unsafe { (*stream).format }
    }
}

extern "C" fn aaudio_stream_builder_set_usage(
    _builder: *mut FakeAudioStreamBuilder,
    _usage: i32,
) {
}

extern "C" fn aaudio_stream_builder_set_channel_mask(
    _builder: *mut FakeAudioStreamBuilder,
    _mask: u32,
) {
}

extern "C" fn aaudio_stream_wait_for_state_change(
    stream: *mut FakeAudioStream,
    input_state: i32,
    next_state: *mut i32,
    timeout_nanos: i64,
) -> i32 {
    if stream.is_null() {
        return AAUDIO_OK;
    }
    let timeout = if timeout_nanos > 0 {
        Duration::from_nanos(timeout_nanos as u64)
    } else {
        Duration::ZERO
    };
    let deadline = std::time::Instant::now() + timeout;
    loop {
        let state = aaudio_stream_get_state(stream);
        if state != input_state {
            if !next_state.is_null() {
                unsafe { *next_state = state };
            }
            return AAUDIO_OK;
        }
        let now = std::time::Instant::now();
        if now >= deadline {
            return AAUDIO_ERROR_TIMEOUT;
        }
        let remaining = deadline - now;
        std::thread::sleep(remaining.min(Duration::from_millis(1)));
    }
}

extern "C" fn aaudio_stream_request_start(stream: *mut FakeAudioStream) -> i32 {
    eprintln!("=== FakeAudio: AAudioStream_requestStart called ===");
    if stream.is_null() {
        return AAUDIO_OK;
    }
    let stream = unsafe { &mut *stream };
    eprintln!(
        "=== FakeAudio: requestStart stream={:p} rate={} ch={} fmt={} bufSize={} dataCb={:?} user={:p} ===",
        stream,
        stream.sample_rate,
        stream.channel_count,
        stream.format,
        stream.buffer_size.load(Ordering::SeqCst),
        stream.data_callback,
        stream.data_callback_user,
    );
    stream.state.store(AAUDIO_STREAM_STATE_STARTED, Ordering::SeqCst);
    stream.running.store(true, Ordering::SeqCst);
    crate::jni::audio::rust_audio_start(stream.channel_count, stream.sample_rate);
    let data_callback = stream.data_callback;
    if data_callback.is_none() {
        return AAUDIO_OK;
    }
    let initial_buffer_size = stream.buffer_size.load(Ordering::SeqCst);
    let chunk_frames = if initial_buffer_size > 0 { initial_buffer_size } else { 512 };
    let sample_rate = if stream.sample_rate > 0 { stream.sample_rate } else { 48000 };
    let channel_count = stream.channel_count;
    let format = stream.format;
    let data_callback_user = stream.data_callback_user as usize;
    let stream_ptr = stream as *mut FakeAudioStream as usize;
    let running = stream.running.clone();
    let handle = std::thread::spawn(move || {
        let stream_ptr = stream_ptr as *mut FakeAudioStream;
        let data_callback_user = data_callback_user as *mut c_void;
        let mut scratch: Vec<i16> = Vec::new();
        let cb = data_callback.expect("data callback checked before spawn");
        while running.load(Ordering::SeqCst) {
            // Hold the buffer lock for the whole buffer use (resize/memset until
            // after the callback and push), so a concurrent setBufferSizeInFrames
            // cannot realloc/free the buffer while it is in use.
            {
                let stream_ref = unsafe { &*stream_ptr };
                let _guard = match stream_ref.buffer_lock.lock() {
                    Ok(g) => g,
                    Err(p) => p.into_inner(),
                };
                let bytes_per_sample = get_bytes_per_sample(format);
                let amount = (chunk_frames * channel_count * bytes_per_sample).max(0) as usize;
                let mut audio_buffer = unsafe { (*stream_ptr).audio_buffer };
                let current_size = unsafe { (*stream_ptr).audio_buffer_size };
                if amount > current_size {
                    let new_ptr = unsafe { libc::realloc(audio_buffer, amount.max(1)) };
                    if new_ptr.is_null() {
                        continue;
                    }
                    audio_buffer = new_ptr;
                    unsafe {
                        (*stream_ptr).audio_buffer = new_ptr;
                        (*stream_ptr).audio_buffer_size = amount.max(1);
                    }
                }
                unsafe { libc::memset(audio_buffer, 0, amount) };
                unsafe {
                    cb(
                        stream_ptr as *mut c_void,
                        data_callback_user,
                        audio_buffer,
                        chunk_frames,
                    )
                };
                let sample_count = chunk_frames * channel_count;
                match format {
                    AAUDIO_FORMAT_PCM_I16 => {
                        unsafe {
                            crate::jni::audio::rust_audio_push_i16(
                                audio_buffer as *const i16,
                                sample_count,
                            )
                        };
                    }
                    AAUDIO_FORMAT_PCM_I32 => {
                        scratch.resize(sample_count.max(0) as usize, 0);
                        let src = audio_buffer as *const i32;
                        for i in 0..sample_count as usize {
                            scratch[i] = (unsafe { *src.add(i) } >> 16) as i16;
                        }
                        unsafe {
                            crate::jni::audio::rust_audio_push_i16(scratch.as_ptr(), sample_count)
                        };
                    }
                    AAUDIO_FORMAT_PCM_FLOAT => {
                        scratch.resize(sample_count.max(0) as usize, 0);
                        let src = audio_buffer as *const f32;
                        for i in 0..sample_count as usize {
                            let v = unsafe { *src.add(i) };
                            let v = if v > 1.0f32 { 1.0 } else if v < -1.0f32 { -1.0 } else { v };
                            scratch[i] = (v * 32767.0f32) as i16;
                        }
                        unsafe {
                            crate::jni::audio::rust_audio_push_i16(scratch.as_ptr(), sample_count)
                        };
                    }
                    _ => {}
                }
            }
            let chunk_us = chunk_frames as i64 * 1000000 / sample_rate as i64;
            std::thread::sleep(Duration::from_micros(chunk_us.max(0) as u64));
        }
    });
    stream.playback_thread = Some(handle);
    eprintln!("=== FakeAudio: requestStart DONE ===");
    AAUDIO_OK
}

// ---- Symbol table + linker registration -----------------------------------

fn insert_sym(syms: &mut HashMap<String, *mut c_void>, name: &str, f: *mut c_void) {
    syms.insert(name.to_string(), f);
}

pub fn init_hybris_hooks(syms: &mut HashMap<String, *mut c_void>) {
    insert_sym(syms, "AAudioStreamBuilder_openStream", aaudio_open_stream as *mut c_void);
    insert_sym(syms, "AAudio_createStreamBuilder", aaudio_create_stream_builder as *mut c_void);
    insert_sym(syms, "AAudioStreamBuilder_setBufferCapacityInFrames", aaudio_stream_builder_set_buffer_capacity_in_frames as *mut c_void);
    insert_sym(syms, "AAudioStreamBuilder_setDataCallback", aaudio_stream_builder_set_data_callback as *mut c_void);
    insert_sym(syms, "AAudioStream_getXRunCount", aaudio_stream_get_xrun_count as *mut c_void);
    insert_sym(syms, "AAudioStream_getDeviceId", aaudio_stream_get_device_id as *mut c_void);
    insert_sym(syms, "AAudioStreamBuilder_setDeviceId", aaudio_stream_builder_set_device_id as *mut c_void);
    insert_sym(syms, "AAudioStreamBuilder_setSampleRate", aaudio_stream_builder_set_sample_rate as *mut c_void);
    insert_sym(syms, "AAudioStreamBuilder_setChannelCount", aaudio_stream_builder_set_channel_count as *mut c_void);
    insert_sym(syms, "AAudioStreamBuilder_setFormat", aaudio_stream_builder_set_format as *mut c_void);
    insert_sym(syms, "AAudioStreamBuilder_setSharingMode", aaudio_stream_builder_set_sharing_mode as *mut c_void);
    insert_sym(syms, "AAudioStreamBuilder_setErrorCallback", aaudio_stream_builder_set_error_callback as *mut c_void);
    insert_sym(syms, "AAudioStream_getBufferSizeInFrames", aaudio_stream_get_buffer_size_in_frames as *mut c_void);
    insert_sym(syms, "AAudioStream_close", aaudio_stream_close as *mut c_void);
    insert_sym(syms, "AAudioStreamBuilder_setDirection", aaudio_stream_builder_set_direction as *mut c_void);
    insert_sym(syms, "AAudioStream_setBufferSizeInFrames", aaudio_stream_set_buffer_size_in_frames as *mut c_void);
    insert_sym(syms, "AAudioStream_getChannelCount", aaudio_stream_get_channel_count as *mut c_void);
    insert_sym(syms, "AAudioStream_getFramesPerBurst", aaudio_stream_get_frames_per_burst as *mut c_void);
    insert_sym(syms, "AAudioStreamBuilder_delete", aaudio_stream_builder_delete as *mut c_void);
    insert_sym(syms, "AAudioStream_requestStop", aaudio_stream_request_stop as *mut c_void);
    insert_sym(syms, "AAudioStream_getBufferCapacityInFrames", aaudio_stream_get_buffer_capacity_in_frames as *mut c_void);
    insert_sym(syms, "AAudioStreamBuilder_setInputPreset", aaudio_stream_builder_set_input_preset as *mut c_void);
    insert_sym(syms, "AAudioStream_getSampleRate", aaudio_stream_get_sample_rate as *mut c_void);
    insert_sym(syms, "AAudioStream_read", aaudio_stream_read as *mut c_void);
    insert_sym(syms, "AAudioStreamBuilder_setPerformanceMode", aaudio_stream_builder_set_performance_mode as *mut c_void);
    insert_sym(syms, "AAudioStream_getState", aaudio_stream_get_state as *mut c_void);
    insert_sym(syms, "AAudioStream_getFormat", aaudio_stream_get_format as *mut c_void);
    insert_sym(syms, "AAudioStreamBuilder_setUsage", aaudio_stream_builder_set_usage as *mut c_void);
    insert_sym(syms, "AAudioStreamBuilder_setChannelMask", aaudio_stream_builder_set_channel_mask as *mut c_void);
    insert_sym(syms, "AAudioStream_waitForStateChange", aaudio_stream_wait_for_state_change as *mut c_void);
    insert_sym(syms, "AAudioStream_requestStart", aaudio_stream_request_start as *mut c_void);
}

/// Rust replacement for the C++ `mc_register_aaudio_stub` (fake_audio.cpp):
/// registers the AAudio stub table with the Rust linker under the given
/// soname. Called from `crate::startup::setup_android_hooks` for both
/// `libaaudio.so` and `libaaudio.so.2`.
pub fn mc_register_aaudio_stub(name: *const c_char) {
    let name_str = unsafe { CStr::from_ptr(name) }
        .to_string_lossy()
        .into_owned();
    let mut syms: HashMap<String, *mut c_void> = HashMap::new();
    init_hybris_hooks(&mut syms);
    linker::register_stub(&name_str, &syms);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicBool, AtomicUsize};
    use std::time::Instant;

    static RACE_VIOLATION: AtomicBool = AtomicBool::new(false);
    static CALLBACK_COUNT: AtomicUsize = AtomicUsize::new(0);
    static VIOLATION_REASON: std::sync::Mutex<String> = std::sync::Mutex::new(String::new());

    fn record_violation(reason: &str) {
        RACE_VIOLATION.store(true, Ordering::SeqCst);
        if let Ok(mut r) = VIOLATION_REASON.lock() {
            if r.is_empty() {
                *r = reason.to_string();
            }
        }
    }

    /// Audio callback installed on the FakeAudioStream. It verifies the
    /// contract the playback thread promises: the buffer handed to the
    /// callback must be at least `num_frames * channels * bytes_per_sample`
    /// bytes and must still be the stream's current `audio_buffer` (not a
    /// buffer freed/moved by a concurrent `setBufferSizeInFrames` realloc).
    extern "C" fn race_audio_callback(
        stream: *mut c_void,
        _user: *mut c_void,
        buffer: *mut c_void,
        num_frames: i32,
    ) {
        CALLBACK_COUNT.fetch_add(1, Ordering::SeqCst);
        if stream.is_null() {
            record_violation("callback got null stream");
            return;
        }
        let s = stream as *mut FakeAudioStream;
        // Snapshot the fields the playback thread shares unsynchronized with
        // setBufferSizeInFrames.
        let channel_count = unsafe { (*s).channel_count };
        let format = unsafe { (*s).format };
        let audio_buffer_size = unsafe { (*s).audio_buffer_size };
        let current_buffer = unsafe { (*s).audio_buffer };

        let bps = get_bytes_per_sample(format).max(0) as usize;
        let expected = (num_frames.max(0) as usize)
            * (channel_count.max(0) as usize)
            * bps;

        if current_buffer != buffer {
            record_violation(&format!(
                "callback buffer {:p} != stream.audio_buffer {:p} (concurrent realloc)",
                buffer, current_buffer
            ));
        }
        if audio_buffer_size < expected {
            record_violation(&format!(
                "stream.audio_buffer_size {} < callback frame requirement {}",
                audio_buffer_size, expected
            ));
        }
        if !buffer.is_null() && expected > 0 {
            // The real FMOD callback fills the whole buffer; a too-small
            // allocation here is an immediate heap overflow (which is the
            // playback thread's `memset(amount)` too).
            let usable = unsafe { libc::malloc_usable_size(buffer) };
            if usable < expected {
                record_violation(&format!(
                    "callback buffer allocation usable size {} < required {} (heap overflow)",
                    usable, expected
                ));
            }
            // Write a canary pattern like a real audio callback would.
            unsafe { std::ptr::write_bytes(buffer as *mut u8, 0xA5, expected) };
        }
    }

    /// Runs the actual AAudio stub playback thread while hammering
    /// `AAudioStream_setBufferSizeInFrames` from two threads with alternating
    /// tiny/huge sizes. On buggy code the unsynchronized field publication +
    /// `realloc` races with the playback thread's read/memset/callback and
    /// trips `RACE_VIOLATION` or corrupts the heap (crash).
    #[test]
    #[ignore]
    fn c12_child_resize_race() {
        if std::env::var("C12_CHILD").as_deref() != Ok("1") {
            eprintln!("c12 child test: run via c12_buffer_resize_race");
            return;
        }
        // Fast playback loop (chunk_us = 512 * 1e6 / sample_rate ≈ 10us).
        std::env::set_var("AUDIO_SAMPLE_RATE", "48000000");
        std::env::set_var("AUDIO_CHANNEL_COUNT", "2");
        std::env::set_var("AUDIO_BUFFER_FRAMES", "512");

        RACE_VIOLATION.store(false, Ordering::SeqCst);
        CALLBACK_COUNT.store(0, Ordering::SeqCst);
        if let Ok(mut r) = VIOLATION_REASON.lock() {
            r.clear();
        }

        let mut builder: *mut FakeAudioStreamBuilder = std::ptr::null_mut();
        assert_eq!(aaudio_create_stream_builder(&mut builder), AAUDIO_OK);
        assert!(!builder.is_null());
        // Start with a tiny 1-frame buffer (4 bytes) while playback asks for
        // 512 frames (2048 bytes) per callback.
        aaudio_stream_builder_set_buffer_capacity_in_frames(builder, 1);
        aaudio_stream_builder_set_data_callback(
            builder,
            Some(race_audio_callback),
            std::ptr::null_mut(),
        );

        let mut stream: *mut FakeAudioStream = std::ptr::null_mut();
        assert_eq!(aaudio_open_stream(builder, &mut stream), AAUDIO_OK);
        assert!(!stream.is_null());
        aaudio_stream_builder_delete(builder);
        assert_eq!(aaudio_stream_request_start(stream), AAUDIO_OK);

        let stop = Arc::new(AtomicBool::new(false));
        let mut setters = Vec::new();
        for t in 0..2 {
            let stop = stop.clone();
            let stream_addr = stream as usize;
            setters.push(std::thread::spawn(move || {
                let stream = stream_addr as *mut FakeAudioStream;
                let mut i: u64 = t;
                while !stop.load(Ordering::SeqCst) {
                    // Alternate huge (32768 bytes) and tiny (4 bytes) so the
                    // realloc moves/frees the buffer and the published
                    // audio_buffer_size changes constantly.
                    let size = if i % 2 == 0 { 8192 } else { 1 };
                    unsafe {
                        aaudio_stream_set_buffer_size_in_frames(stream, size);
                    }
                    i = i.wrapping_add(1);
                }
            }));
        }

        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if RACE_VIOLATION.load(Ordering::SeqCst) {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }

        stop.store(true, Ordering::SeqCst);
        for h in setters {
            let _ = h.join();
        }
        // Stop the playback thread and free the buffer.
        aaudio_stream_close(stream);

        let callbacks = CALLBACK_COUNT.load(Ordering::SeqCst);
        assert!(callbacks > 0, "playback callback never ran");
        assert!(
            !RACE_VIOLATION.load(Ordering::SeqCst),
            "BUG CONFIRMED (C12): AAudio buffer resize race after {} callbacks: {}",
            callbacks,
            VIOLATION_REASON.lock().map(|r| r.clone()).unwrap_or_default()
        );
    }

    #[test]
    fn c12_buffer_resize_race_with_playback() {
        let exe = std::env::current_exe().expect("current_exe");
        let mut child = Command::new(exe)
            .args([
                "--exact",
                "fake_audio::tests::c12_child_resize_race",
                "--ignored",
                "--nocapture",
                "--test-threads=1",
            ])
            .env("C12_CHILD", "1")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn child test process");

        let deadline = Instant::now() + Duration::from_secs(15);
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
                        "BUG CONFIRMED (C12): playback thread + concurrent setBufferSizeInFrames \
                         failed/crashed in child ({:?})\nstdout:\n{}\nstderr:\n{}",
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
                        panic!("BUG CONFIRMED (C12): child did not finish within 15s (hang)");
                    }
                    std::thread::sleep(Duration::from_millis(20));
                }
            }
        }
    }
}
