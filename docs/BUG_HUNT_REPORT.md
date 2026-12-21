# Bug-Hunt Report — MinecraftRust

Full-repository bug audit performed by 8 parallel read-only explorer agents, each covering a distinct slice of the workspace. Findings were verified against callers, definitions, deleted C++ history (`6ec2cfa7^`), the 1.26.20 DEX / native libraries, and AOSP bionic / NDK headers where noted.

## Coverage map

| Agent | Area |
|-------|------|
| 1 | `crates/linker` core (`lib.rs`, `libdl.rs`, `loader.rs`, `linker_main.rs`, `namespaces.rs`, `properties.rs`, `linker_config.rs`, `utils.rs`, `symbol.rs`, `block_allocator.rs`, `linker_stubs.rs`, `base_strings.rs`, `gdb_support.rs`) |
| 2 | `crates/linker` ELF/relocation/memory (`reloc.rs`, `relocate.rs`, `reloc_iter.rs`, `phdr.rs`, `soinfo.rs`, `tls.rs`, `cfi.rs`) |
| 3 | `crates/libc-shim` and `crates/libjnivm-sys` (all src/tests/cpp) |
| 4 | `crates/client` startup/bridge (`main.rs`, `lib.rs`, `startup.rs`, `minecraft_load.rs`, `rust_bridge.rs`, `jni_support.rs`, `main_activity.rs`, `jnivm_class_wrappers.rs`, `jnivm_globals.rs`, `xbox_auth.rs`, `cll_telemetry.rs`, `core_patches.rs`) |
| 5 | `crates/client/src/jni/*`, `mod_api.rs`, `mod_menu.rs` |
| 6 | `crates/client` windowing/input/graphics (`eglut/*`, `platform/*`, `game_window.rs`, `gamepad/*`, `window_callbacks.rs`, `text_input_handler.rs`, `fake_looper.rs`, `fake_inputqueue.rs`) |
| 7 | `crates/client` services/fakes (`fake_assetmanager.rs`, `fake_audio.rs`, `imgui_ui/*`, `settings.rs`, `path_helper.rs`, `file_picker.rs`, `file_util.rs`, `fmod_utils.rs`, `android_log_hook.rs`, `perf.rs`, `logger.rs`) |
| 8 | Support crates (`corelib`, `simple-ipc`, `daemon-utils`, `msa-daemon-client`, `cll-telemetry`, `apkinfo`, `axml-parser`, `util`, `common`, `minecraft-imported-symbols`) |

Severity rankings follow each agent's assessment; duplicates independently confirmed across agents are noted where relevant.

---

# CRITICAL

## C1. `dlerror` exported with Rust ABI and returns `String`, not `char*`
- **Location:** `crates/linker/src/libdl.rs:27-29`, `libdl.rs:312-322`
- **What's wrong:** `get_dl_symbols()` registers `"dlerror" -> get_dlerror`, where `get_dlerror` is `fn get_dlerror() -> String` (Rust ABI, fat `String` return). The game/mod calls the pointer as C `char* dlerror(void)`. On x86_64 a Rust function returning an aggregate uses a hidden `sret` pointer in `rdi`, which the C caller never supplies; the callee writes the 24-byte `String` into whatever garbage `rdi` holds and returns a junk pointer in `rax`. Even ignoring ABI, it must return `NULL` when no error exists and a stable C string otherwise. Any call to `dlerror` (e.g. after the very common failed `dlsym`) is memory corruption/UB. The other impls (`dlopen_impl`, `dlsym_impl`, `dladdr_impl`, `dl_iterate_phdr_impl`, etc.) are also plain `fn` rather than `extern "C" fn` — unsound FFI even where SysV happens to match.
- **Failing scenario:** Game calls `dlerror()` after a missing symbol → writes to garbage `rdi` / returns invalid pointer.
- **Fix:** Make every exported shim `unsafe extern "C" fn`; add `unsafe extern "C" fn dlerror_impl() -> *mut c_char` returning a thread-local C string (or `null` when empty) and clearing the error; register that instead of `get_dlerror`.

## C2. `linker_rust_get_library_name` returns a non-NUL-terminated `String` buffer as a C string
- **Location:** `crates/linker/src/lib.rs:1325-1335` (used at `lib.rs:1630`, `lib.rs:1588`, `lib.rs:1525`)
- **What's wrong:** Doc comment promises a stable NUL-terminated soname, but it returns `lib.soinfo.name.as_ptr()` — a `String`'s bytes with no terminator. `mcpelauncher_dispatch_dladdr` stores that in `Dl_info.dli_fname`; `mc_mod_hook` (`crates/corelib/src/minecraft_utils.rs:457-476`) passes `dli_fname` to `mcpelauncher_dispatch_dlopen` → `linker_rust_find_library` → `CStr::from_ptr(name)`, reading past the allocation until a random zero (or fault).
- **Failing scenario:** Every mod hook that resolves a symbol through `dladdr` → `dispatch_dlopen` gets corrupted/failed library lookup; any C consumer of `dli_fname` reads OOB.
- **Fix:** Store a NUL-terminated `CString` (or `Box<[u8]>` with explicit terminator) in `SoInfo` and return that pointer, kept in sync with `soinfo.name`. Never hand out `String::as_ptr()` across FFI.

## C3. Malformed ELF relocation/symbol indices cause OOB reads and arbitrary writes
- **Location:** `crates/linker/src/reloc.rs:284-294` (`is_weak_sym`), `302-322` (`get_sym_name_view`), `103-104`/`185-186` (`from_raw_parts` on `rela`/`rel`), `138`/`220` (`place = base + r_offset`), writes at `142/148/157/167/226/231/240`
- **What's wrong:**
  - `is_weak_sym` does `*(symtab as *const Elf64_Sym).add(sym_idx as usize)` with **no bounds check**. `sym_idx = r_info >> 32` comes from the file; a corrupted/large `r_sym` reads arbitrary memory (and `add` past the allocation is UB before the deref) or segfaults.
  - `get_sym_name_view` guards with `if sym_offset + sym_size > soinfo.size`. `soinfo.size` is total image size measured from `base`, while `symtab` is `base + DT_SYMTAB` (often a large virtual offset). For high `sym_idx` the check passes even though `symtab + 24*idx` is past the mapping → OOB read. It also ignores `dynsym_count` and `symtab_size`. `CStr::from_ptr` at line 317 has no upper bound: `st_name < strtab_size` only checks the start offset; an unterminated string scans past the mapped fragment.
  - Relocation tables themselves are trusted: `slice::from_raw_parts(addr, size/24)` with `DT_RELA`/`DT_RELASZ` (or `DT_REL`/`DT_JMPREL`) directly from the ELF, with no check that `[addr, addr+size)` lies inside the image. `r_offset` is never checked against `soinfo.size` and is written through `ptr::write`; a malformed relocation can write anywhere in the process (and unaligned writes of `u64`/`u32` are Rust UB even when the CPU tolerates it).
- **Failing scenario:** A modified/truncated `.so` (e.g. mod loaded from user storage) with `DT_RELASZ` huge, `r_offset` past image, or `r_sym >= dynsym_count`: bogus slice, arbitrary store, or `symtab + 24*r_sym` OOB read. Even valid libs are only safe because linkers emit consistent tables.
- **Fix:** Validate `rela_addr/rel_addr/plt_addr` + size are within `soinfo.base .. soinfo.base + soinfo.size` and aligned; check `size % entsize == 0`; for each entry verify `r_sym < dynsym_count` (or symtab extent) and `r_offset + width <= soinfo.size` with alignment check; bound `is_weak_sym`/`get_sym_name_view` against actual symbol table extent (`dynsym_count * 24`, `strtab_size` with bounded slice search); bound `CStr` scan via `strtab[st_name..].iter().position(0)`.

## C4. AXML parser state machine skips every StartElement after the first and never emits EndElement/EndNamespace — `ApkInfo` is empty for real manifests
- **Location:** `crates/axml-parser/src/lib.rs:323-368` (plus `crates/apkinfo/src/lib.rs:21-48`)
- **What's wrong:** `increment_iterator()` only returns on `0x103` (EndElement) and `0x101` (EndNamespace); for `0x102` (StartElement) and `0x100` (StartNamespace) it advances `pos += size` and recurses, skipping them. `next()` then unconditionally overwrites `event_type` from the *new* chunk header, so the `EndElement`/`EndNamespace` set inside `increment_iterator` is discarded, and unknown chunks like the real manifest's `0x180` are reported as `StartElement`.
- **Failing scenario (verified against `/home/andrew/.local/MinecraftLauncher/extracted/1.26.20/AndroidManifest.xml`):** chunks are `0x180, 0x100 (StartNamespace), 0x102 (manifest), ...`. Parser emits garbage for `0x180`, never emits the `manifest` StartElement, and `ApkInfo::from_xml` returns `version_code: 0, version_name: "", package: "", split: ""`. Demonstrated via `cargo run -p apkinfo --example parse_apk -- .../AndroidManifest.xml`.
- **Fix:** Rewrite `next()` as a forward chunk scan: keep `pos` at the current chunk while accessors run; on each `next()` advance by the current chunk's `size`, loop over chunk headers skipping only unknown types (`0x180` etc.), and return the event for `0x100/0x101/0x102/0x103` without overwriting the event type.

## C5. AXML parser panics / OOB-reads on malformed or truncated AXML input
- **Location:** `crates/axml-parser/src/lib.rs:88-99, 108-116, 134-144, 146-192, 228-268, 302-311, 374-443`
- **What's wrong:**
  - `AXMLFile::new` only requires `data.len() >= 8`, then slices `data[..total_size]` and unconditionally calls `StringPool::new(data, 0)` which reads `read_u32(data, 12)` → index panic when `total_size < 16` (e.g. `total_size = 0`).
  - String-pool chunk only checked with `header_offset + 8 <= data.len()`, but `StringPool::new` reads `header_offset+12`, and `string_count`/`strings_start` read `+8`/`+16` up to offset 20 → panic on truncated pool header.
  - `decode_utf8`: `&self.data[offset..]` and `&data[skip1..]` slice without bounds checks; `get_string` computes `strings_start + string_offset` unchecked. A string offset pointing past the pool panics.
  - `decode_utf16`: checks `slice.len() < 4` but for the `0x7fff` long-length encoding reads `read_u32(slice, 2)` requiring 6 bytes → panic when slice len is 4–5.
  - `get_node_offset` calls `.unwrap()` on `read_chunk_header`; accessors (`get_element_name`, `get_element_attribute`, etc.) do unchecked `read_u32`/`read_u16`/`self.data[...]` with attacker-controlled `header_size`, `attr_start`, `attr_count` → panics on truncated XML chunks or manifest with inflated attribute count/offset.
- **Failing scenario:** Corrupted/malicious `AndroidManifest.xml` (total_size 0, out-of-range string offset, or StartElement attribute_count = 0xffff) crashes the process instead of erroring.
- **Fix:** Bounds-check every read (`read_u16`/`read_u32` → `Option`/`Result`), validate chunk/header sizes against `data.len()` before slicing, use checked arithmetic, validate string offsets against string-pool data range and UTF-8 lengths before slicing, make accessors return empty/default/error rather than panicking, and guard recursion / zero/tiny chunk-size loops in `increment_iterator`.

## C6. `sem_t` layout mismatch → stack/heap buffer overflow
- **Location:** `crates/libc-shim/src/misc.rs:226-249`
- **What's wrong:** Bionic's `sem_t` on LP64 is **16 bytes** (`unsigned count; int __reserved[3]`), but `sem_init/wait/post/destroy/timedwait` forward to glibc, whose `sem_t` is **32 bytes**. Additionally `sem_trywait`, `sem_getvalue`, `sem_clockwait`, `sem_timedwait_monotonic_np` are exported by bionic but missing from `SHIMMED_SYMBOLS`.
- **Failing scenario:** Game code `sem_t s; sem_init(&s, 0, 0);` (16-byte stack object) makes glibc write 32 bytes, corrupting 16 bytes of adjacent stack/struct memory.
- **Fix:** Treat `sem_t` like the pthread wrappers: store a pointer to a heap-allocated `libc::sem_t` in bionic's 16-byte payload (or implement a futex/atomic semaphore within 16 bytes), and add the missing entry points.

## C7. `sigjmp_buf` / `jmp_buf` overrun of bionic buffers
- **Location:** `crates/libc-shim/src/misc.rs:79-82`, `lib.rs:35-36`
- **What's wrong:** Bionic x86_64 `jmp_buf` = `long[11]` (88 B) and `sigjmp_buf` = `long[12]` (96 B). The shim forwards to glibc, whose `__jmp_buf_tag` is 200 B on x86_64. `sigsetjmp(env, 1)` calls glibc `__sigsetjmp` and writes the full 128-byte signal mask through offset 200. `_setjmp`/`_longjmp` declared by bionic `<setjmp.h>` are not exported.
- **Failing scenario:** `sigjmp_buf buf; if (sigsetjmp(buf, 1) == 0) { ... }` writes 104 bytes past the caller's buffer, corrupting its stack/object.
- **Fix:** Maintain a mapping from caller bionic `jmp_buf` address to a heap glibc `jmp_buf` (store handle/index inside bionic's 88/96 bytes or a side table keyed by pointer). Do not pass the caller's small buffer to glibc `__sigsetjmp`. Export `_setjmp`/`_longjmp`.

## C8. `jni_support_new` discards the global `JniSupport` box, so `with_support` / `stop_game` never run
- **Location:** `crates/client/src/jni_support.rs:236-242` (and `with_support` `197-210`, `request_exit_game` `907-922`)
- **What's wrong:** `*lock = Some(Box::from_raw(ptr)); let ptr = Box::into_raw(lock.lock().unwrap().take().unwrap());` takes the `Option` back out, leaving `JNI_SUPPORT == None`.
- **Failing scenario:** Game calls `GameActivity_finish` → `fake_looper::game_finish` → `jni_support_request_exit_game` spawns a thread calling `with_support(...)`; it only logs `"JniSupport not initialized"`. `stop_game` never executes → `nativeStopThis`/`nativeUnregisterThis`/`nativeOnDestroy` and `onPause`/`onStop`/`onDestroy` callbacks skipped. Also `jni_support_destroy` drops the raw box while `G_RUST_JNI_SUPPORT` still points at it (UAF if ever called).
- **Fix:** Keep ownership in the `OnceLock` (store `Some(Box)` and return a non-owning pointer, or store `Box` in a raw-leaked slot and have `destroy` only take/clear); never `take()` right after inserting.

## C9. `Arrays.copyOfRange` helper reads out of bounds (UB)
- **Location:** `crates/client/src/jni/class_stubs.rs:417-433` calling `crates/client/src/rust_bridge.rs:1786-1797`
- **What's wrong:** `Arrays_copyOfRange` computes `len = (to as usize).saturating_sub(start)` without clamping to `bytes.len()`; `arrays_copy_of_range_rust` blindly does `from_raw_parts(data + offset, len)`. Java `Arrays.copyOfRange` explicitly allows `to > array.length` (zero-pads) and `from > array.length`; negative `from`/`to` can yield `usize::MAX`-ish `len` → huge allocation/abort.
- **Failing scenario:** `Arrays.copyOfRange(new byte[3], 5, 10)` or `(bytes, 0, bytes.len()+8)` is legal Java (zero-padded), but performs a heap over-read/UB. Game crypto/XAL code using `copyOfRange` can hit this on edge inputs. (Only the `([BII)[B` overload is registered; `libminecraftpe.so` references it.)
- **Fix:** Clamp: `let end = min(to, bytes.len())`, copy `bytes[start..end]`, zero-pad the tail `[end-start .. to-start]`; reject `from < 0 || to < from` (empty array / throw) before pointer arithmetic. In the Rust helper validate `offset`/`len` against a supplied length.

## C10. WebSocket reader holds the stream mutex across a blocking `read()` → `sendMessage()` / `disconnect()` hang; `disconnect()` then freezes all WebSockets
- **Location:** `crates/client/src/jni/websocket.rs:291-297` (read loop), `401-408` (`sendMessage`), `445-458` (`disconnect`), `173` (reader thread)
- **What's wrong:** Reader thread does:
  ```rust
  let mut guard = match stream.lock() { ... };
  guard.read()   // blocks until a frame arrives (possibly forever)
  ```
  so the `Arc<Mutex<WebSocket<...>>>` is held while blocked in the network read. `sendMessage()` (called synchronously from the game/libHttpClient thread) then blocks on `stream.lock()` until the server happens to send something. `disconnect()` is worse: while holding the **global** `WS_STATES` map mutex and the per-state mutex, it takes `s.stream.take()` and calls `stream.lock()` → `guard.close(None)`. If the reader is waiting for a frame, `disconnect()` blocks forever **holding `WS_STATES`**, freezing every other WebSocket object's `connect/addHeader/sendMessage/destroy` and the game thread.
- **Failing scenario:** Connection established, server idle; game calls `sendMessage` (join/ping) → game thread blocks indefinitely. Or game calls `disconnect` → reader is in `read()`, `disconnect` waits on stream mutex with `WS_STATES` locked → whole process deadlocks (and socket isn't closed because `close()` never runs).
- **Fix:** Never hold a mutex across blocking I/O. Either split read/write halves (two first-level mutexes / writer channel) or make the socket non-blocking / short read timeouts and release the lock between polls. `disconnect()` should set `connected = false`, drop the `WS_STATES`/state locks, then send a close frame under a short-lived lock (or via writer channel) — never block while holding the global map.

## C11. Non-ASCII text input panics the process on Backspace / Left-arrow
- **Location:** `crates/client/src/text_input_handler.rs:80-83`, callers `:182-188`, `:225-233`, `:245-253`
- **What's wrong:** `utf8_char_len(s, byte_pos)` does `s[byte_pos..]`, which panics ("byte index is not a char boundary") if `byte_pos` is inside a multibyte char. Backspace and Left-arrow compute `utf8_char_len(&self.current_text, self.current_text_position - 1)`, but `position - 1` is *inside* the previous character whenever that character is multibyte.
- **Failing scenario:** Type `é` (or any CJK/emoji char) into a text field (macOS GLFW `Char` events, or any XIM/UTF-8 path), then press Backspace or Left-arrow. `on_text_input`/`on_key_pressed` panics; invoked from `eglut_cb_keyboard`/`eglut_cb_special` (`extern "C"`) → launcher aborts.
- **Fix:** Walk back from `position` by `utf8_char_len` starting at the previous char's *start*: find char boundary by scanning backwards from `pos-1` over continuation bytes, or use `current_text[..pos].chars().next_back().map(|c| c.len_utf8())`. Do not slice at `pos-1`.

## C12. Heap corruption / UAF when AAudio buffer size changes while streaming
- **Location:** `crates/client/src/fake_audio.rs:259-273` (`aaudio_stream_set_buffer_size_in_frames`), `:406-415` (playback thread)
- **What's wrong:** `setBufferSizeInFrames` publishes the new `stream.audio_buffer_size` *before* `realloc` and then overwrites `audio_buffer` with no synchronization; the playback thread independently reads/writes `stream_ref.audio_buffer_size`/`audio_buffer` and reallocates the same pointer. Plain non-atomic fields read/written concurrently.
- **Failing scenario:** FMOD calls `AAudioStream_setBufferSizeInFrames` while the stream is started (adaptive buffer/device change). Playback thread can observe the new size with the old pointer (memset past old allocation) or use the old pointer after `realloc` freed it → heap corruption / crash.
- **Fix:** Move buffer ownership behind a mutex, or only allow resize when stopped; never publish size before pointer; playback thread queries buffer under the same lock (or allocate fresh buffer and swap under lock).

---

# HIGH

## Linker (core)

### H-L1. Library constructors run while the global linker `RwLock` is held
- **Location:** `crates/linker/src/lib.rs:460-608` (write guard acquired at 460, ctors called at 604-608), `lib.rs:1443-1457` (`linker_rust_call_init_functions` holds read guard while calling `lib.soinfo.call_init_functions()`)
- **What's wrong:** In `load_library_internal`, `state` stays alive through `apply_relocations`, `register_global_exports`, and `call_init_array`/`call_init`. Constructors are arbitrary native code. In this project `dlopen`/`dlsym`/`dladdr` from game/mod code go through `libdl_impl`/`linker::*` which take `STATE.read()`/`STATE.write()`. A constructor that calls `dlsym` or `dlopen` (common in mods, `libfmod`/`libc++_shared` static init, hook mods) re-enters `STATE`: `dlopen` requests the write lock on the same thread → guaranteed self-deadlock; nested `read()` under a pending writer can also deadlock. Same in `linker_rust_call_init_functions` where game constructors can trigger `dlopen`/`dlsym`.
- **Failing scenario:** Loading a library whose constructor calls `dlsym`/`dlopen` hangs the process.
- **Fix:** Never call constructors while holding `STATE`. Extract addresses/clone needed data, drop the guard, run ctors, re-acquire to publish/RELRO. For `linker_rust_call_init_functions`, collect function pointers under the lock, drop it, then invoke.

### H-L2. `dlclose_impl` inverts success/failure
- **Location:** `crates/linker/src/libdl.rs:91-102`
- **What's wrong:** `crate::dlclose` → `unload_library` returns `0` on success and `-1` on unknown handle (`lib.rs:705-718`). This code does:
  ```rust
  if crate::dlclose(h) == 0 {
      set_dlerror(format!("dlclose: handle {} not found", h));
      return -1;
  }
  0
  ```
  So every successful `dlclose` reports failure with an error string, and closing a nonexistent handle returns success.
- **Fix:** `if crate::dlclose(h) != 0 { set_dlerror(...); return -1; } 0`.

### H-L3. `dladdr_impl` puts the handle id into `dli_fbase` instead of the library base
- **Location:** `crates/linker/src/libdl.rs:104-124` (line 116)
- **What's wrong:** `crate::dladdr` returns `(Handle, String)`. Code writes `(*info).dli_fbase = handle_to_ptr(handle)` — small integer handle (e.g. `0x5`), not mapped address. Consumers computing `addr - dli_fbase` (mod loaders, crash handlers, unwind/backtrace) get a nonsense huge offset. `crate::get_library_base(handle)` exists and is what should be stored.
- **Fix:** Use `crate::get_library_base(handle)`.

### H-L4. SysV hash chain termination checks the wrong bits
- **Location:** `crates/linker/src/symbol.rs:136-143`, `213-216`
- **What's wrong:** `if (chain_val & 0xff) == 0 { break; } sym_idx = chain_val as usize;` — in ELF SysV `DT_HASH`, a `chain[]` entry is the full 32-bit next-symbol index and `0` terminates the chain; there is no low-byte marker (that is GNU hash's low bit). Any chain whose next index is a multiple of 256 (256, 512, …) stops early → later symbols in that bucket reported unresolved. Also `sym_idx` is never bounds-checked against `chain.len()` before the next iteration derefs `symtab.add(sym_idx)` (OOB for malformed/truncated chain).
- **Fix:** After examining the symbol, read `chain_val`; if `chain_val == 0` stop; otherwise validate `sym_idx < soinfo.dynsym_count` (or `chain.len()`) before continuing. Apply same bound check to GNU loop and `find_symbol_index_*`.

### H-L5. `dl_iterate_phdr` and `dlsym` re-enter the global `STATE` read lock
- **Location:** `crates/linker/src/libdl.rs:151-168`, `lib.rs:747-787`
- **What's wrong:**
  - `dl_iterate_phdr_impl` holds `STATE.read()` across `cb(...)`. Callback calling `dlopen`/`android_dlopen_ext` (write lock) on same thread deadlocks unconditionally; callback calling `dlsym`/`dladdr` can deadlock if writer queued. Callback also receives pointer into loop-local `CString` (`name`), dangling after iteration; `dlpi_phdr` always null/`dlpi_phnum=0`, so unwinders/loaders expecting program headers can't work.
  - `dlsym` acquires `STATE.read()` (`lib.rs:748`) then calls `dlsym_global`, which acquires `STATE.read()` again (`lib.rs:769`). Recursive read under a waiting writer is a documented deadlock in `std::sync::RwLock`.
- **Fix:** Snapshot library list/names (or clone `CString`s into container with mapping lifetime) under the lock, drop it, then invoke callback. In `dlsym`, release outer guard before `dlsym_global` or provide a locked helper taking `&LinkerState`.

### H-L6. Unresolved weak symbols are not bound to zero; REL addend handling wrong/incomplete
- **Location:** `crates/linker/src/reloc.rs:144-153, 154-162, 221-247`
- **What's wrong:**
  - When `resolve_sym` returns `None` for a weak symbol (or `r_sym == 0`), code does nothing (`else if r_sym != 0 && !is_weak_sym(...)`). Standard is `S + A` with `S = 0`: for `R_X86_64_64`/`GLOB_DAT` write `addend`; for `JUMP_SLOT`/`GLOB_DAT` write `0`. Leaving the file-initialized GOT slot can leave a PLT/GOT slot pointing at its initial lazy-binding stub/PLT address or nonzero addend.
  - `apply_rel` (REL form) reads `addend` from `place` at line 221 but **ignores it** for `R_X86_64_64 | GLOB_DAT | AARCH64_ABS64 | GLOB_DAT` (writes `sv` only) — standard REL `R_X86_64_64` is `S + A`.
  - `apply_rel` has no `R_X86_64_PC32` arm though `apply_rela` does → PC32 in a `DT_REL` table becomes `UnsupportedType`.
  - `addend` read unconditionally as `*const i64` at line 221 *before* dispatch, even for 32-bit/unsupported types. For a relocation at the last 4 bytes of a page this reads 8 bytes (possibly into unmapped page); for PC32 reads wrong width.
- **Failing scenario:** A real `.so` using `DT_REL` for PLT relocations (`DT_PLTREL = DT_REL`) with `R_X86_64_64`/PC32 entries gets wrong GOT values or relocation error making `lib.rs` treat load as failed (`has_reloc_errs` → skips `DT_INIT`/`DT_INIT_ARRAY`). Weak undefined function/data symbol with `R_X86_64_64` addend gets 0/stale instead of expected `addend`/0.
- **Fix:** Always write target value for weak/`r_sym==0` (zero/addend per ABI); in `apply_rel` add `sv.wrapping_add(addend as u64)` for 64/ABS/GLOB_DAT, add PC32 arm using i32 read; read addend only after determining relocation width.

### H-L7. Active relocator rejects common dynamic relocation types, causing constructors to be skipped
- **Location:** `crates/linker/src/reloc.rs:139-174, 223-247`; consumer `lib.rs:518-611`
- **What's wrong:** Only `RELATIVE`, `64/ABS64`, `GLOB_DAT`, `JUMP_SLOT`, `PC32` accepted. Any `R_X86_64_TLS*` (17/18/19/36), `IRELATIVE (37)`, `R_X86_64_32 (10)`, `COPY (5)`, etc. yields `UnsupportedType`; `apply_relocations` returns `Err`, `LAST_LOAD_RELOC_ERRORS` true, `load_library_internal` skips `call_init_array`/`call_init` (`lib.rs:604-611`). `relocate.rs` has implementations for several but isn't wired in.
- **Failing scenario:** Any mod/library with IFUNC (`IRELATIVE`) or TLS code (`DTPMOD64`/`DTPOFF64`/`TPOFF64`) fails relocation (or at minimum logs errors and skips all static constructors) → uninitialized library.
- **Fix:** Either wire `relocate::relocate` (after fixing its TLS/lookup bugs below) or add missing types to `apply_rela`/`apply_rel`; implement TLS consistently with `tls.rs` and handle `IRELATIVE` (guard IFUNC resolvers).

### H-L8. `soinfo::call_fini_functions` returns early and never calls `DT_FINI` when `DT_FINI_ARRAYSZ == 0`
- **Location:** `crates/linker/src/soinfo.rs:239-264`
- **What's wrong:** `if let Some((addr, count)) = self.fini_array { if count == 0 { return; } ... }`. If library has `DT_FINI` and empty/zero-sized `DT_FINI_ARRAY`, `return` exits whole function before `self.fini` block → destructor never runs. (`count / size_of::<usize>() == 0` for count < 8 does same.)
- **Fix:** Use `if count != 0` / `if n != 0` guards around loop instead of `return`.

### H-L9. Constructor/destructor arrays trusted without bounds validation
- **Location:** `crates/linker/src/soinfo.rs:195-264`
- **What's wrong:** `call_pre_init_constructors`, `call_init_functions`, `call_fini_functions` build slices directly from `(addr, count)` in `SoInfo` with `slice::from_raw_parts(addr as *const fn(), count/8)` and call every entry. `addr` is `base + DT_INIT_ARRAY` with no check that `[addr, addr+count)` lies inside mapped image; `count` unchecked against `soinfo.size`. Malformed ELF (or bogus `DT_INIT_ARRAYSZ`) causes reads/calls outside image. `call_pre_init_constructors` early-returns only on `count == 0`, not `n == 0`.
- **Fix:** Validate array range against `[base, base+size)` and alignment before forming slice; cap `n`.

### H-L10. ELF parsing in `loader.rs` lacks bounds checks → OOB read/write/panic on crafted/truncated ELF
- **Location:** `crates/linker/src/loader.rs` (multiple)
- **What's wrong:**
  - `301-313` (`DT_NEEDED`) and `315-325` (`DT_SONAME`): `CStr::from_ptr(base + strtab_vaddr + offset)` no check that `offset < strtab_size` or NUL exists inside strtab/mapping.
  - `193-202`: anonymous fallback copies `seg_filesz` bytes from `data[file_off..]`; never checks `p_filesz <= p_memsz` → crafted ELF writes past segment mapping; `file_end = file_off + seg_filesz` can overflow.
  - `149-155`: file-mmap path zeroes `seg_file_end` to page end whenever `PF_W` without verifying page belongs solely to this segment; overlapping segments clobber adjacent data.
  - `523`: `e_phoff + e_phnum * e_phentsize > data.len()` can overflow `usize` (e_phoff is u64 unchecked) bypassing check; subsequent `data[off..off+N]` panics.
  - `370-445`: GNU/SysV hash headers/slices built from raw mapped pointers (`from_raw_parts(chains_ptr, chains_len)`, `buckets_ptr`, `chains_ptr`) with counts/sizes from ELF unchecked against mapped image; `*(gnu_hash_ptr as *const [u32;4])` assumes alignment.
  - `71-72`: `p_vaddr + p_memsz` unchecked (overflow panic debug / wrap release).
- **Fix:** Validate every `p_offset + p_filesz <= data.len()`, `p_filesz <= p_memsz`, no overflow in `p_vaddr + p_memsz`, checked PHDR arithmetic, resolve strtab strings via bounded slice (`[offset..strtab_size]`, `memchr` NUL else `LoadError`), bound hash table reads to mapped image, return `LoadError::Parse`.

### H-L11. GNU hash `dynsym_count` / chains length formula off by whole `.dynsym` section
- **Location:** `crates/linker/src/loader.rs:388-416`
- **What's wrong:** Estimates `hash_section_size = strtab_vaddr - gnu_hash_vaddr`, assuming `.dynstr` immediately follows chains. Normal layout is `.gnu.hash` → `.dynsym` → `.dynstr`; `strtab - gnu_hash` includes `.dynsym` (24 bytes per symbol). `chains_len` includes ~6 entries per symbol and `dynsym_count` becomes ~7× real count. Consequences: copied `gnu_chain` slice reads over `.dynsym` (OOB/permission risk if next region not mapped contiguously), `dynsym_count` inflated so `reloc.rs:107/189` allocates `vec![None; dynsym_count]` ~7× too large (MBs for large libs), and fallback `symoffset` path when `st <= gh` produces empty chain, disabling GNU hash lookup (`symbol.rs:22`).
- **Fix:** Derive chain count by walking from max bucket entry until chain entry with bit 0 set (bounded), or parse section headers / use `DT_HASH` nchains instead of pointer difference. At minimum clamp to mapped image end.

### H-L12. `load_library_internal_no_ctors` does not accept absolute paths (and skips host-lib handling)
- **Location:** `crates/linker/src/lib.rs:1734-1752` vs `360-388`
- **What's wrong:** `load_library_internal` explicitly handles `name.starts_with('/')` by trying literal path first. `load_library_internal_no_ctors` (behind exported `linker_rust_dlopen_ext`, `linker_rust_dlopen_sqlite`, `linker_rust_dlopen_pairipcore`) has no such branch; all candidates become `dir + "/" + "/abs/path"` or `".//abs/path"`, none exist, so absolute path silently falls through to stub registration and returns non-zero handle (looks like success). Also missing `HOST_SYSTEM_LIBS` guard from normal path.
- **Fix:** Share one search-path builder between both functions (include absolute-path branch and host-lib check), or refactor loader with `run_ctors: bool`.

### H-L13. Constructors run `DT_INIT_ARRAY` before `DT_INIT`, skip preinit, don't filter `-1` sentinels
- **Location:** `crates/linker/src/lib.rs:682-703`, `604-608`
- **What's wrong:** `call_init_array` invoked before `call_init`, but ELF/bionic order is `DT_INIT` first then `DT_INIT_ARRAY` (as `soinfo.rs:211-236` correctly implements). Libraries with both can observe uninitialized state. `call_init_array` only skips `0`, not `usize::MAX` (`-1` tombstone that bionic skips and `soinfo.rs` handles), would jump to `-1`. `call_init` doesn't guard `0`/`usize::MAX`; `preinit_array` never run for loaded shared objects.
- **Fix:** Use `lib.soinfo.call_init_functions()` (or replicate: preinit → init → init_array, skipping 0 and `usize::MAX`).

### H-L14. `dlsym` can return `Some(null)` and relocations can silently bind imports to 0
- **Location:** `crates/linker/src/lib.rs:751-753`, `468-470`, `489-490`, `751-786`
- **What's wrong:** Unlike `find_symbol` paths that check `addr != 0`, `external_symbols.get(...)`/`global_symbols.get(...)` are returned verbatim. A null hook value (e.g. `McpelauncherHook.value = null`, null preinit hook at `load_library_internal:292-294`, `add_symbols` null entry) stored as `0`. Then `resolve` returns `Some(0)`, relocations write `0` into GOT/JUMP_SLOT with no `SymbolNotFound` error (`LAST_LOAD_RELOC_ERRORS` stays false → constructors/entry points jump to NULL), and `dlsym` returns `Some(0)` which callers like `minecraft_load.rs` treat as found (`if let Some(addr) = ...`).
- **Fix:** Treat `addr == 0` as unresolved in all four lookups (or reject null values at insertion).

### H-L15. Bounds/slicing panics in path/string utilities
- **Location:** `crates/linker/src/utils.rs:76`, `14-24`; `base_strings.rs:33-49`, `6-10`
- **What's wrong:**
  - `normalize_path` line 76: `else if c1 == b'.' && bytes[i + 2] == b'.'` reached when `i + 2 < bytes.len()` false, indexing one past end for path ending in `/.` (e.g. `normalize_path("/.")`, `resolve_path("/nonexistent/.")`), reachable from ld.config search paths and `parse_zip_path`.
  - `format_string` slices `str[pos+1..pos+1+token.len()]`/`str[pos+1..pos+2]` by byte length; `$` followed by non-ASCII UTF-8 char causes non-char-boundary panic.
  - `starts_with_ignore_case`/`ends_with_ignore_case` slice `s[..prefix.len()]`/`s[s.len()-suffix.len()..]`, panicking when byte length cuts multibyte char.
  - `base_strings::split` advances `base + pos + 1` regardless of delimiter UTF-8 width; multibyte delimiter lands mid-character and panics next slice.
- **Fix:** Byte slices / `get(..)` returning `Option`, `str::get` comparisons, `char_indices`/`len_utf8` for splitting.

### H-L16. `register_global_exports` publishes hidden symbols and scans past `dynsym` into trailing image data
- **Location:** `crates/linker/src/lib.rs:196-227`
- **What's wrong:** Loop reads `Elf64_Sym` entries from `symtab` until `base + size` (with a "null-ish entry" break heuristic) instead of using `dynsym_count`/`.dynsym` bounds. If table lacks heuristic null terminator before image end, it interprets following sections/data (strtab/got/rodata) as symbols; `st_name < strtab_size` doesn't guarantee nearby NUL so `CStr::from_ptr` can walk beyond strtab. Also ignores `st_other` visibility (`STV_HIDDEN`/`STV_INTERNAL`) and symbol type (only TLS excluded), so hidden/private symbols enter `global_symbols` where they can wrongly satisfy later libraries' imports; `i * 24` can overflow debug builds for corrupt tables.
- **Fix:** Iterate `dynsym_count` (once fixed) and keep terminator check; skip symbols whose visibility isn't `STV_DEFAULT`/`STV_PROTECTED` and non-exportable types; bound `st_name` + `memchr` within `strtab_size`.

### H-L17. Symbol lookup does unchecked sym/str accesses and modulo-by-zero on empty GNU buckets
- **Location:** `crates/linker/src/symbol.rs:50-89, 159-191, 104-146, 194-218`
- **What's wrong:**
  - `find_symbol_gnu`/`find_symbol_index_gnu` compute `h % gnu_bucket.len()` (lines 50, 168). If `gnu_bucket` empty while `gnu_chain` non-empty (malformed ELF with `nbuckets == 0`), panics with division by zero.
  - `sym_name_ptr = strtab_ptr + sym.st_name` and `symtab.add(sym_idx)` have no bounds check against `strtab_size`/`dynsym_count`; combined with unbounded chain loop (`sym_idx += 1` until low-bit entry, `chain.get(...).unwrap_or(0)`), malformed table probes arbitrary addresses.
  - `find_symbol_index_*` uses `soinfo.strtab.unwrap_or(0) + st_name` — if `DT_SYMTAB`/hash exist but `DT_STRTAB` absent, derefs low addresses via `CStr::from_ptr` (crash).
- **Fix:** Validate `sym_idx < dynsym_count`, `st_name < strtab_size` and NUL within table; return `None` if `gnu_bucket.is_empty()`; require `strtab.is_some()` in `find_symbol_index_*`.

## Linker (ELF / relocation / memory; some latent/unwired)

### H-L18. `phdr.rs` `ElfReader` header validation gaps and `load_segments` address-space corruption on malformed PHDRs
- **Location:** `crates/linker/src/phdr.rs:628-730, 753-783, 1027-1144, 164-202, 204-253`
- **What's wrong:**
  - `verify_elf_header` never checks `e_phentsize == sizeof(Elf64_Phdr)` (checks `e_shentsize` only). `read_program_headers` maps `e_phnum * 56` bytes at `e_phoff` and views entries at fixed 56-byte stride; wrong `e_phentsize` accepted and parsed at wrong offsets → bogus PHDR fields feeding `load_segments`.
  - `load_segments` does not validate `p_filesz <= p_memsz`, no checked arithmetic for `p_vaddr + p_memsz` / `p_offset + p_filesz` (`phdr_table_get_load_size:189-190`, `load_segments:1036,1041` use plain/wrapping `+`), no ELF congruence check (`p_vaddr % page == p_offset % page`). `phdr_table_get_load_size` can compute undersized `load_size` (u64 overflow wrapping), then `load_segments` uses `MAP_FIXED` outside reservation — clobbering existing mappings — or maps file range beyond `p_memsz`/reservation when `p_filesz > p_memsz`. `file_end > self.file_size` at line 1050 ignores `self.file_offset` (compares `p_offset + p_filesz` to total file size rather than `file_offset + p_offset + p_filesz`), so nonzero base offset can mmap/read past actual file region; `self.file_offset + file_page_start` passed to `mmap` at 1096 must be page aligned or `mmap` fails EINVAL.
  - `reserve_aligned:229` does `align_up(size, align) + align - LIBC_ALIGNMENT` unchecked; huge `load_size` overflows to tiny mapping followed by nonsense `munmap`/mapping arithmetic. `phdr_table_get_load_size:198-199` casts u64 to i64 then page arithmetic; values ≥ 2^63 become negative.
  - Writable zero-fill `memset` at 1109-1116 writes into reserved region before any `mmap` if `file_length == 0` and congruence fails, hitting PROT_NONE reservation → SIGSEGV. `find_phdr` (1146-1171) dereferences loaded ELF header without ensuring page is mapped/readable.
- **Failing scenario:** Crafted/truncated `.so` with non-congruent/huge PHDR values, `e_phentsize != 56`, or `p_filesz > p_memsz` causes `MAP_FIXED` into unrelated memory, misparsed PHDRs, or loader crash instead of clean rejection.
- **Fix:** Reject `e_phentsize != sizeof(Elf64_Phdr)`; validate `p_filesz <= p_memsz`, checked arithmetic on PHDR sums, page congruence, `p_offset + p_filesz + file_offset <= file_size`; ensure page-aligned `mmap` offsets; checked `load_size` and reject invalid ranges before reserving.

### H-L19. `ElfReader::Drop` leaks reserved/mapped regions when `load()` fails partway
- **Location:** `crates/linker/src/phdr.rs:1198-1208`
- **What's wrong:** `Drop` returns immediately when `!self.did_load`. `load()` only sets `did_load = true` if `reserve_address_space && load_segments && find_phdr` all succeed; if `load_segments` fails after reservation (or after some `MAP_FIXED` segments mapped) or `find_phdr` fails, `did_load` stays false and nothing is `munmap`ped. Each failed load leaks reserved range and mapped segment pages.
- **Fix:** Track reservation/segments independently of `did_load` (e.g. `reserved: bool`), or set flag as soon as `reserve_address_space` succeeds so `Drop` unmaps.

### H-L20. `get_string` / `check_file_range` / `phdr_table_map_gnu_relro` edge bugs
- **Location:** `crates/linker/src/phdr.rs:568-578, 732-745, 343-355, 310-428`
- **What's wrong:**
  - `get_string` checks only `index < strtab_size` then `CStr::from_ptr(strtab + index)`; no verification NUL exists within fragment → unterminated last string scans past mmap (SIGSEGV/garbage).
  - `check_file_range` computes `range_start = file_offset + offset` but compares `range_end <= self.file_size` without adding `file_offset`; with nonzero `file_offset` (read API accepts it) range check inconsistent.
  - `phdr_table_map_gnu_relro:353-355` silently `break`s when `file_size - local_offset < size`, returning success with only partial RELRO mapped instead of error.
  - `phdr_table_serialize_gnu_relro`/`map_gnu_relro` compute page ranges with plain i64 adds and mmap offsets from `*file_offset`/`local_offset + match_offset` without ensuring page alignment; non-page-aligned file offsets get failed/incorrect mmaps.
- **Fix:** Bounded NUL search within `strtab_size - index`; include `file_offset` consistently; return error on insufficient RELRO data; enforce page alignment on mmap offsets.

### H-L21. Active `relocate.rs` (unwired duplicate relocator) — wrong TLS semantics, wrong symbol lookup, silent unresolved symbols, same OOB index bug
- **Location:** `crates/linker/src/relocate.rs:127-145, 254-275, 330-356, 375-386, 437, 487`
- **What's wrong:**
  - `sym_name_from_soinfo` indexes `symtab + sym_idx*24` with no bounds check (no `soinfo.size`/`dynsym_count` check); same unbounded `CStr::from_ptr` as `reloc.rs`.
  - Non-TLS unresolved symbols return `(0, 0)` (271-273) commented "Weak undefined — allowed, use 0" but **no weak check**; non-weak missing symbols silently bound to 0 and `relocate()` returns `Ok`.
  - `R_X86_64_DTPMOD64` with `r_sym == 0` writes module id `0`; local-dynamic TLS needs object's own `si.tls_module_id`. For nonzero symbols calls `find_tls_module_id(si, found_in_base)`, but `resolve_symbol` returns `(addr, addr)` — absolute symbol address, not library base — so base comparison almost never matches, falls back to `0`.
  - `R_X86_64_DTPOFF64`/`TPOFF64` store `sym_addr + addend` (virtual address) rather than TLS-block-relative offset (`TPOFF` needs `- TP`/static offset). `tls.rs` never assigns `static_offset` (stays `usize::MAX`).
  - REL path reads addend as `i64` from `rel_target` regardless of width; 32-bit PC32 relocation near page end can read past mapping and get wrong addend.
- **Failing scenario (if wired):** Any library with TLS or missing symbol gets wrong module/offset or silently null GOT entries; malformed symbol indices OOB-read.
- **Fix:** Bounds-check symbol indices; return `SymbolNotFound` for non-weak undefined; module id = `si.tls_module_id` for `r_sym==0` and map resolved symbol owner↔base correctly; compute TLS offsets from real static layout in `tls.rs`; read addends at relocation width.

### H-L22. `reloc_iter.rs` malformed packed-relocation SLEB128 stream panics; group sizes unchecked
- **Location:** `crates/linker/src/reloc_iter.rs:34-49, 55-115`
- **What's wrong:** `pop_front` shifts `((byte & 127) as usize) << shift` without `shift < usize::BITS`; 11-byte continuation → `shift == 70` → shift overflow panic/wrong value; running out of buffer panics at line 36 instead of error. `for_all_packed_relocs` never verifies `idx + group_size <= num_relocs`; corrupted `group_size` calls callbacks beyond `num_relocs`, and `idx += group_size` can overflow/panic or prevent termination.
- **Fix:** Check `shift >= size` before shift and return error/None on truncation; check `group_size <= num_relocs - idx` and propagate failure.

## libc-shim / libjnivm-sys

### H-S1. Variadic libc functions wrapped as fixed-arity Rust functions drop varargs
- **Location:** `crates/libc-shim/src/unistd.rs:7, 9, 68-70, 91`; `misc.rs:312, 313, 336`
- **What's wrong:** `open`, `open64`, `openat`, `execl`, `execle`, `execlp`, `ioctl`, `fcntl`, `syslog` are variadic in C but declared with only fixed parameters and forwarded to host libc without reading varargs. glibc consumes whatever is in RDX/RCX.
- **Failing scenarios:**
  - `open(path, O_CREAT|O_WRONLY, 0644)` creates file with garbage mode (0000 or setuid bits).
  - `fcntl(fd, F_SETFD, FD_CLOEXEC)` silently drops `FD_CLOEXEC`; descriptors (sockets, files, audio fds) leak across `fork`/`exec`.
  - `ioctl(fd, FIONREAD, &n)` / `TCGETS` / `EVIOCG*` gets garbage pointer argument → `EFAULT` or failures.
  - `execl`/`execle`/`execlp` cannot pass `argv`/terminating NULL → exec always fails.
  - `syslog(prio, "x=%s", s)` forwards only two args; glibc reads garbage as `%s` pointer.
- **Fix:** Declare these as `extern "C" fn(..., mut args: ...)` (crate already uses `#![feature(c_variadic)]`), read needed single `va_arg` and forward to non-variadic wrapper/directly to `syscall`/`vsyslog`. For `syslog`, format with `vsnprintf` then `syslog("%s", buf)`.

### H-S2. `NewObject` ignores constructor args and never invokes `<init>`; `NewObjectA` parses `jvalue*` as `va_list`
- **Location:** `crates/libjnivm-sys/src/impl_new.rs:14-19, 21-52`
- **What's wrong:**
  1. `jni_NewObject` receives `_a1.._a4` but ignores them and does not call `invoke_init`.
  2. `invoke_init` always calls `read_va_list_args(args)` (line 34), including from `jni_NewObjectA` (48-52), where `args` is `jvalue[]`, not `va_list`. First 16 bytes of `jvalue[]` reinterpreted as `gp_offset/fp_offset/overflow_arg_area/reg_save_area`, then `read_gp_arg` dereferences garbage pointer.
  3. Constructor selection ignores `mid`: any `<init>` with signature other than `()V` picks first `<init>` in HashMap iteration order.
- **Failing scenarios:**
  - Game C++ calls `env->NewObject(NativeStoreListener, ctorId, listenerPtr)` (`(J)V` constructor registered at `client/src/jni/store.rs:337-347`). `jni_NewObject` never calls `NativeStoreListener_init`, so `mStoreListener` stays 0; `create_store` calls game's `onStoreInitialized(JZ)` native with `native_ptr = 0`, game dereferences null.
  - `env->NewObjectA(cls, mid, args)` with arguments treats `jvalue` array as `va_list` → derefs wild `reg_save_area` → segfault.
  - Classes with overloaded constructors invoke wrong one.
- **Fix:** Pass `(a1,a2,a3,a4)` from `jni_NewObject` (or make it variadic and read a `va_list`) and invoke `<init>`; use `read_jvalue_args` for `NewObjectA` and `read_va_list_args` only for `NewObjectV`; select constructor via `mid`/signature rather than first `<init>`.

### H-S3. JNI method dispatch cannot pass >4 args or any FP args; `Call*A` reads past caller's `jvalue[]`
- **Location:** `crates/libjnivm-sys/src/call_method.rs:6-28`, `call_static.rs:6-29`, `cast.rs`, `read_args.rs:11-51`, `build_native.rs:40-59, 72-81`
- **What's wrong:**
  - Every `Call*Method`/`CallStatic*Method` trampoline has exactly 4 `i64` arg slots (`a1..a4`). Methods with 5+ params silently truncated.
  - `read_jvalue_args` always reads `args[0..3]` regardless of arity. Routine calls such as `jni_support.rs:646` (`args[3]`), `:742` (2 jvalues), `main_activity.rs:693` (1 jvalue) read 8–24 bytes past caller's array (UB; can fault at page boundary).
  - `Call*MethodV`/`NewObjectV` read all args from GP save slots only (`read_va_list_args`), ignoring `fp_offset`/XMM save area; log warning when FP args present but still return garbage.
  - Non-`V` `Call*Method` varargs with `float`/`double` passed in XMM registers (double-promoted), trampoline reads GP slots, callee's XMM never populated.
- **Failing scenario:** Registered `HttpClientRequest.OnRequestFailed` overload has 5 params `(JLjava/lang/String;Ljava/lang/String;Ljava/lang/String;Z)V` (`jni_support.rs:265`); when game calls via `CallVoidMethodA/V`, `jboolean` is garbage. Any JNI call with float/double delivers garbage. Even 0–3 arg `Call*A` calls perform OOB read on args array on every call.
- **Fix:** Store each method's JNI signature alongside `fnPtr` in `JniClass`; use signature to know arg count/types. Parse `jvalue[]` only up to declared arity; marshal FP args into right registers (per-signature thunks or small libffi-style dispatcher). For `va_list` reads implement proper GP+FP slot handling and use declared arity.

### H-S4. bionic `FILE` wrapper is 8 bytes too small and has wrong internal field layout
- **Location:** `crates/libc-shim/src/file.rs:27-36, 51-66`; `data.rs:7`
- **What's wrong:** AOSP `struct __sFILE` is **152 bytes** on LP64 (`char __private[152]`); `BionicFile` is 8+4+4+4+4+120 = **144 bytes**. `data.rs` correctly allocates `0x98 * 3` (152×3) but is dead; `__sF` registered to `file::get_sf_addr()` returning 3×144 array. Legacy bionic `__sFILE` uses `short _flags` at offset 16 and `short _file` at 18, whereas this struct uses `int` at 16 and 20 (`_file` read as bionic short at 18 always reads 0).
- **Failing scenario:** Code indexing `__sF[i]` with bionic's 152-byte stride addresses 8 bytes into wrong wrapper; `stdin->_file` reads 0 instead of fd 0; anything trusting `sizeof(FILE)==152` or walking `__sF` breaks.
- **Fix:** Make `filler` `[u8; 128]` (total 152), model `_flags`/`_file` as `i16` at offsets 16/18 (padding to 24), derive `__sF` from same 152-byte layout.

### H-S5. `GetStringRegion` can write more `jchar`s than requested; string region indices use scalar counts instead of UTF-16 code units
- **Location:** `crates/libjnivm-sys/src/impl_strings.rs:51-76`
- **What's wrong:** `GetStringRegion` iterates `.chars().skip(start).take(len)` and writes `ch.encode_utf16()` units with no bound against `len`. Supplementary char (emoji) yields 2 UTF-16 units while counting as 1 `char` in `take(len)`, so `start`/`len` (JNI defines Java UTF-16 indices) wrong and write can exceed caller's buffer. `GetStringUTFRegion` has same scalar-vs-UTF16 mismatch and writes bytes without bounding by `len` (then writes NUL at `buf+off`).
- **Failing scenario:** `jstring s = NewStringUTF(env, "😀"); jchar buf[1]; GetStringRegion(env, s, 0, 1, buf);` writes 2 `jchar`s into 1-element buffer → 2-byte stack overflow. `start=1,len=1` on string with emoji before region copies wrong character.
- **Fix:** Convert whole string to `Vec<jchar>` once, clamp `start`/`len` to `[0, len_units]` (throw `StringIndexOutOfBoundsException` or return safely), copy exactly `len` UTF-16 units. For UTF region, index by UTF-16 units and handle NUL terminator per JNI.

## Client startup / bridge / JNI

### H-C1. `MainActivity.getKeyFromKeyCode` is a stub and returns the raw Android keycode
- **Location:** `crates/client/src/main_activity.rs:442-450` (registered `1091-1095`); compare C++ `6ec2cfa7^:crates/client/src/jni/main_activity.cpp:479-536`
- **What's wrong:** Rust ignores `Settings::enable_keyboard_autofocus_patches_1_20_60`, ignores `LAUNCHER_LAST_CHAR`, never calls `mc_get_key_from_key_code`/mapping, ignores `AMETA_CTRL_ON`+V paste patch (`core_patches_set_pending_delayed_paste`), doesn't reverse F1–F12/`lastChar` behavior. `set_last_char`/`LAUNCHER_LAST_CHAR` dead.
- **Failing scenario:** With keyboard-autofocus patch disabled (default), C++ returned `0`; Rust returns e.g. `29` (AKEYCODE_A) or `131` (F1). With patch enabled, IME chars/composition and Ctrl+V autofocus paste never work. Contradicts comments in `main_activity.rs:30-31` and `jni_support.rs:992-997`.
- **Fix:** Port C++ logic (`mapAndroidToMinecraftKey`, `mapAndroidMeta`, settings checks, Ctrl+V paste-patch branch, `lastChar` fallthrough, F-key/control-key blocklist).

### H-C2. `MainActivity.getScreenWidth/Height` and `getDisplayWidth/Height` hardcoded 1600×1200
- **Location:** `crates/client/src/main_activity.rs:93-107` (registered `869-888`); old C++ called `mc_get_window_size`
- **What's wrong:** Always returns 1600×1200 regardless of actual window/fullscreen/menubar size (default window options 1200×800).
- **Failing scenario:** Any window size other than 1600×1200 (including default and fullscreen) makes game compute wrong screen/display dimensions (UI scaling, touch/mouse coordinate mapping, screenshot/screen logic).
- **Fix:** Call `crate::game_window::mc_get_window_size(&mut w, &mut h)` like C++ did.

### H-C3. `MainActivity.getFileDataBytes` has wrong JNI return type and returns null instead of empty `byte[]`
- **Location:** `crates/client/src/main_activity.rs:332-338`, registered at `1025-1029` with signature `(Ljava/lang/String;)[B`
- **What's wrong:** Rust function returns `jlong` (always `0`), Java expects a `jbyteArray` pointer. Also returns null whereas C++ returned non-null empty `JByteArray`.
- **Failing scenario:** Game calls `getFileDataBytes`; on x86_64 the 0 decodes as null, but code dereferencing/iterating array without null check NPEs/aborts; ABI mismatch is UB.
- **Fix:** Change return type to `jobject` (build empty `JByteArray` like C++, or read the file) and keep signature `(Ljava/lang/String;)[B`.

### H-C4. Telemetry flush holds the `MANAGER` mutex during blocking network I/O, stalling the game thread
- **Location:** `crates/client/src/cll_telemetry.rs:85-121` (`log` vs `spawn_flush_thread`); `crates/cll-telemetry/src/uploader.rs:41`
- **What's wrong:** `EventManager::upload_realtime/upload_storage` use `reqwest::blocking` and run while holding same `Mutex` that `log()` locks. Every 15s flush thread holds lock for HTTP duration (seconds/timeout offline/blocked); any game `Interop.logCLL` call on game thread blocks until uploads finish → periodic freezes/hangs.
- **Fix:** Swap/drain events under lock, release it, upload outside lock; or dedicated upload queue/thread with snapshot.

### H-C5. `TextInputHandler` is created/registered after game has already started and lifecycle callbacks fired
- **Location:** `crates/client/src/jni_support.rs:625-676` (handler created `654-656`, after `jni_support_start_game_with_baron` at `626`)
- **What's wrong:** `start_game_with_baron` calls `initializeNativeCode`, `on_start`, `on_native_window_created`; during those the global handler is still null. C++ had `TextInputHandler` constructed with `JniSupport` before startup.
- **Failing scenario:** Game calls `showKeyboard`, `updateTextboxText`, `setTextBoxBackend`, `setCaretPosition`, `getTextBoxBackend` during `onCreate`/`onStart`/`onNativeWindowCreated`; all silently dropped (`handler_mut()/handler_ref()` return `None`) and initial IME state lost.
- **Fix:** Allocate/register handler (and callbacks) at start of `jni_support_new` or at least before `jni_support_start_game_with_baron`.

### H-C6. `JniSupport` raw pointer aliased and shared unsynchronized across threads
- **Location:** `crates/client/src/jni_support.rs:483-506, 599-634, 696-706`
- **What's wrong:** `jni_support_start_game` holds `&mut *(s as *mut JniSupport)` across call into `jni_support_start_game_with_baron`, which creates another `&mut`/shared reference to same object and later reads `support.window` from helper thread while `jni_support_on_window_created` writes it on game/main thread without locks/atomics. `stop_game` also runs on detached thread mutating `JniSupport` concurrently.
- **Failing scenario:** Rust aliasing UB/data race; on non-x86 memory model helper thread may read stale/null `window` at `:499-506` and call `on_native_window_created(ga, null)`, or observe torn `game_activity`/`game_callbacks`.
- **Fix:** Make shared fields `Mutex`/atomic or store `JniSupport` in `Arc`/global mutex; don't hold `&mut` across re-entrant FFI callbacks; snapshot `window` under synchronization before invoking callbacks.

### H-C7. Relative `-dg`/`-dd` paths break because of `chdir`, and data dir isn't created before `chdir`
- **Location:** `crates/client/src/main.rs:134, 183-198, 315`; `startup.rs:243-248`; `path_helper.rs:142-155`
- **What's wrong:** `setup_paths` only appends trailing `/` and keeps relative paths. Then main `chdir`s to data dir. Afterwards `startup::load_core_libraries` builds linker search path from relative game dir and `main.rs:315` builds `assets_dir` from raw relative `minecraft_dir`, so both now resolve inside data directory. Nothing creates primary data dir before `set_current_dir`; on fresh install (default `~/.local/share/mcpelauncher` missing) `chdir` fails while `/data/data/...` rewrite rules still installed pointing at nonexistent directory.
- **Failing scenario:** `./client -dg extracted/1.26.20` or first run with default XDG dirs: `libminecraftpe.so` search path/assets dir wrong, relative game files resolve against wrong cwd. Relative `-dd` similarly changes meaning after `chdir`.
- **Fix:** Canonicalize/absolutize `game_dir`, `data_dir`, `cache_dir` before any `chdir`; `create_dir_all(primary_data_dir)` before `set_current_dir` and before installing rewrite rules.

### H-C8. `fake_egl_get_config_attrib` / `fake_egl_query_surface` return success without writing `*value` for unknown attributes
- **Location:** `crates/client/src/rust_bridge.rs:843-884` (default `879-882`), `1056-1087` (`1085-1086`)
- **What's wrong:** For any unmatched attribute returns `EGL_TRUE` leaving `*value` untouched (uninitialized caller stack).
- **Failing scenario:** Game queries `EGL_CONFIG_ID`, `EGL_SURFACE_TYPE`, `EGL_RENDERABLE_TYPE`, or surface/swap attributes; reads garbage and may select wrong config/misbehave.
- **Fix:** Set `*value = 0` (and/or return `EGL_FALSE` with proper error) in default branches; handle common `EGL_CONFIG_ID`/`SURFACE_TYPE` from real saved config.

### H-C9. GLCorePatch shader version rewrite uses wrong length (12 vs 13) and skips `length == NULL`
- **Location:** `crates/client/src/rust_bridge.rs:196-217` (`*length = 12; // strlen("#version 410\n")`)
- **What's wrong:** `#version 410\n` is 13 bytes; setting 12 drops trailing newline. Replacement only runs when `length != null && *length > 0`, so common `glShaderSource(shader, 1, &src, NULL)` is not patched at all on desktop-GL/macOS path.
- **Failing scenario:** Desktop GL, next source chunk starts with code → `#version 410precision...` → shader compile failure; `length == NULL` leaves `#version 300 es`, rejected by core-profile GL.
- **Fix:** Use `13` (`VERSION_410.len() - 1`) and handle `length == NULL` (compute original length / replace with static string and leave length null or supply matching length array).

### H-C10. GLCorePatch `glUseProgram` panics across FFI when a program has no VAO entry
- **Location:** `crates/client/src/rust_bridge.rs:236-253` (`.expect("no VAO for program")`), unchecked null originals `221-234`, `256-259`
- **What's wrong:** Any `glUseProgram(program)` for program not linked through intercepted `glLinkProgram` (or missing VAO map entry) panics in `extern "C"` → abort. Also `GL_GEN_VERTEX_ARRAYS`/`GL_BIND_VERTEX_ARRAY`/`GL_*_ORIG` called without null checks if resolver failed.
- **Failing scenario:** macOS/desktop-GL (where `mc_glcorepatch_must_use_desktop_gl()` auto-enables patch): game calls `glUseProgram` with program linked before overrides installed, or driver lookup returned null → abort/SIGSEGV.
- **Fix:** Use `if let Some(vao)` and skip binding on miss; guard original pointer null before transmuting/calling.

### H-C11. `getPlatformDpi` and `getPixelsPerMillimeter` ignore `Settings::scale`
- **Location:** `crates/client/src/main_activity.rs:307-316`; old C++ multiplied by `Settings::scale`
- **What's wrong:** Returns fixed `192` and `(96/25.4)*2`; settings scale (`mc_settings_get_scale()`, `settings.rs:99-103`) has no effect.
- **Failing scenario:** User changes UI scale in settings file/menu; game's DPI-derived UI sizing remains 100%.
- **Fix:** Multiply by `crate::settings::mc_settings_get_scale()`.

### H-C12. `jni_support_on_set_textbox_text` lost C++ autofocus gating
- **Location:** `crates/client/src/jni_support.rs:979-998`; old C++ `JniSupport::onSetTextboxText` only invoked `nativeSetTextboxText` when `!Settings::enable_keyboard_autofocus_patches_1_20_60 || textInput.enabled`
- **What's wrong:** Unconditionally invokes `nativeSetTextboxText` for every launcher keystroke/text change.
- **Failing scenario:** With keyboard-autofocus patches enabled and game textbox closed, launcher key input still pushed into game, potentially opening/interfering with text input or duplicating chars.
- **Fix:** Guard invocation with `!Settings::enable_keyboard_autofocus_patches_1_20_60` or `text_input_handler_is_enabled(handler)`.

### H-C13. Startup error handling: failures either return success or call null function pointer
- **Location:** `crates/client/src/main.rs:214-217` (core-lib failure only logged, startup continues), `279-282` (`load_minecraft` failure returns from `main` → exit code 0), `326-344` (`game_init`/`stbi_load`/`stbi_free` resolved via `dlsym` never checked before transmute/call)
- **Failing scenario:** Wrong/incomplete game dir: `libminecraftpe.so` lacks `Java_com_google_androidgamesdk_GameActivity_initializeNativeCode` → null passed into `init_native(...)` → SIGSEGV instead of clear error; automation sees exit code 0 on load failure.
- **Fix:** Propagate `Err`, `exit(1)`, validate `game_init` non-null before spawning/calling.

### H-C14. JNI name mismatch: `Interop.GetLocalStoragePath` / `Interop.ReadConfigFile` registered lowercase → XAL gets null path/config
- **Location:** `crates/client/src/jni/xbox_live.rs:255` (`getLocalStoragePath`), `:270` (`readConfigFile`), registration `:436-443`
- **Evidence:** 1.26.20 DEX declares `Interop.GetLocalStoragePath(Landroid/content/Context;)Ljava/lang/String;` and `Interop.ReadConfigFile(...)` (capital G/R). `strings libminecraftpe.so` contains `GetLocalStoragePath`, `ReadConfigFile`, and error text `GetLocalStoragePath returned a null path`. `libjnivm-sys` `jni_GetMethodID` matches `(name, sig)` exactly (`impl_method.rs:8-45`).
- **What's wrong:** Rust registers only lowercase entries. Game's `GetStaticMethodID("GetLocalStoragePath", …)` misses, returns a token, `CallStaticObjectMethod` resolves `find_method(token)` to nothing → `null` (logs `GetMethodID: no native registered …`). `Storage.getStoragePath` works, but `Interop.GetLocalStoragePath` used by XAL platform layer returns null, breaking XAL local-storage init; `ReadConfigFile` returns null so `xboxservices.config` never read by that path.
- **Fix:** Register under DEX names `GetLocalStoragePath`/`ReadConfigFile` (keep lowercase aliases if any C++ symbol calls directly). Audit other case/spelling gaps (see `write`).

### H-C15. `org/fmod/AudioDevice.write([SI)V` not registered: PCM from FMOD Java backend silently discarded
- **Location:** `crates/client/src/jni/audio.rs:395-399` (registers `write([BI)V` and `write2([SI)V`), fn at `:319`
- **Evidence:** 26.x DEX `org/fmod/AudioDevice` has only `init(IIII)Z`, `write([SI)V`, `close()V` — no `write([BI)V`, no `write2`. `strings libfmod.so`: method name `write` + signature `([SI)V` (+ `(IIII)Z`). `class_stubs.rs:115` makes `FMOD.supportsAAudio()` return false, steering FMOD to Java `AudioDevice` backend.
- **What's wrong:** `GetMethodID("write", "([SI)V")` finds nothing (only `("write","([BI)V")` and `("write2","([SI)V")`) → libjnivm returns token, `CallVoidMethod` no-op. `init()` still starts cpal stream (device opens) but no samples reach `AUDIO_BUFFER` → silence.
- **Fix:** Register short-array writer under name `write` with signature `([SI)V` (optionally keep legacy aliases). Matches deleted C++ `write2` semantics.

### H-C16. `AudioDevice.write2` reads past Java array; negative `length` panics/aborts across FFI
- **Location:** `crates/client/src/jni/audio.rs:319-344` (`write2`), `296-299` (`write`)
- **What's wrong:** `write2` takes `sample_count = length as usize` and derefs `ptr.add(i)` for `0..sample_count` without checking `GetArrayLength(data)` (unlike `write`, which checks `offset + 1 < len`). `length` larger than array length is OOB heap read. Negative `length` (or garbage from mismatched caller) → `length as usize` ≈ `usize::MAX` → `Vec::with_capacity(huge)` capacity-overflow panic; function is `extern "C"` → abort.
- **Failing scenario:** Any caller passing length exceeding array (or negative) crashes/corrupts reads; e.g. byte-array length applied to short array is 2× too large → reads 2× past buffer.
- **Fix:** Clamp `sample_count` to `GetArrayLength(data)` and validate `length >= 0`; iterate over min of both; never `with_capacity` from unvalidated `jint` (use `min(length, arr_len)`).

### H-C17. WebSocket `onFailure` JNI descriptor mismatch: registered/called as `()V`, game declares and reads `(I)V`
- **Location:** `crates/client/src/jni/websocket.rs:205-206, 241-242, 250-251`; registration `jni_support.rs:311` (`onFailure ()V`)
- **Evidence:** DEX `public native void onFailure(int)`. Disassembly of `Java_com_xbox_httpclient_HttpClientWebSocket_onFailure` in `libHttpClient.Android.so` (`0xbdc40`) stores `%edx` (3rd C arg = `jint`) and passes into routed failure handler.
- **What's wrong:** Rust registers game's native under `("onFailure","()V")` and invokes with empty `[jvalue; 0]` array. `libjnivm-sys::read_jvalue_args` unconditionally reads 4 qwords from array pointer, so `a1` (jint native reads from `%edx`) is whatever memory sits at/after zero-sized array — uninitialized stack/heap garbage. Failure handler gets garbage error code (and read itself UB, see #24 in JNI agent list).
- **Fix:** Call `onFailure` with signature `(I)V` and explicit failure code (e.g. `0`/`-1`/HTTP status), change registration to `(I)V`. Audit other ClassWebSocket entries against DEX: `onOpen()V`, `onMessage(String)V`, `onClose(I)V`, `onBinaryMessage(ByteBuffer)V` match; `onFailure` only mismatch.

### H-C18. WebSocket read error/EOF never notifies the game
- **Location:** `crates/client/src/jni/websocket.rs:331-335`, cleanup `338-344`
- **What's wrong:** Only `Message::Close` calls `onClose(0)`. Any other read failure (TCP reset, EOF, TLS error, protocol error) just logs, breaks loop, sets `connected=false`, exits thread — no `onClose`/`onFailure`. Game's libHttpClient websocket state machine never gets completion event, connection never reported closed/failed, reconnect logic never runs.
- **Failing scenario:** Server/proxy drops TLS connection or closes TCP without Close frame (common on blips / 400-handshake path); Rust logs `WebSocket read error: …`, game thinks socket open and keeps waiting.
- **Fix:** On any non-Close termination call `onFailure` (with error code per H-C17) or `onClose`, exactly once (track whether terminal callback already delivered; avoid duplicate after `disconnect()`).

## Client JNI classes / mods (medium noted where agent ranked them medium; high ones above)

### H-C19. Mod menu `selected` callback runs while holding global mod-menu registry mutex → self-deadlock
- **Location:** `crates/client/src/mod_menu.rs:36-42` (called from `render_mod_menus:24-34`)
- **What's wrong:** Both modules state callbacks must run after releasing registry lock ("a click handler typically calls `mcpelauncher_show_window`, which takes same lock"). `render_entries` iterates `&reg.menus` with `MutexGuard` alive and calls `sel(e.user as *mut c_void)` directly at line 40. `corelib::registry()` is non-reentrant `std::sync::Mutex`; a `selected` callback calling `mcpelauncher_show_window`/`mcpelauncher_addmenu`/`mcpelauncher_close_window` deadlocks render thread.
- **Fix:** Collect `(selected_fn, user)` during iteration and evaluate after `drop(reg)` (result needed before rendering menu item; cache value in `Vec` keyed by stable index and evaluate in second pass before `ui.menu_item_enabled_selected_no_shortcut`, or copy entry list first). At minimum evaluate all `selected` callbacks in deferred pass like clicks.

### H-C20. `mc_mod_vlog` has wrong ABI: declared variadic instead of taking `va_list`
- **Location:** `crates/client/src/mod_api.rs:47-56`
- **What's wrong:** C++/mod API is `void mcpelauncher_vlog(int level, const char* tag, const char* fmt, va_list args)` (per `docs/CORE_PORT_PLAN.md`: "`va_list` → `Log::vlog`"). Rust port declares `args: ...` and passes `&args` (its own register-save-area `va_list`) to `format_va_list`. A mod calling `mcpelauncher_vlog(level, tag, fmt, ap)` passes its `va_list` pointer as 4th integer argument (`rcx`), which the variadic prologue stores as first variadic argument. `vsnprintf` then reads the `va_list` pointer itself as first `%` argument.
- **Failing scenario:** Mod calls `mcpelauncher_vlog(0, "tag", "%s", ap)` → `%s` interprets `va_list` struct address as `char*` → garbage output, likely segfault; multi-arg formats corrupt stack read.
- **Fix:** Declare `pub unsafe extern "C" fn mc_mod_vlog(level: c_int, tag: *const c_char, fmt: *const c_char, ap: *mut c_void)` and pass `ap` straight to `format_va_list`; keep `mc_mod_log` variadic (correct, same pattern as `__android_log_print`).

### H-C21. `google_credentials_impl`: stdout/stderr pipe deadlock, unchecked `pipe()`/`fork()` failures, fork failure never invokes `onfailure`
- **Location:** `crates/client/src/mod_api.rs:118-121, 134-159, 164-199`
- **What's wrong:**
  - Parent drains `PIPE_STDOUT` to EOF before reading `PIPE_STDERR`. Helper launched with `-v`; if it writes >64 KiB to stderr while stdout open, child blocks writing stderr and parent blocks reading stdout → deadlock. Both pipes must be polled concurrently (or stderr redirected through thread/select).
  - `libc::pipe()` return values ignored. On fd exhaustion, `pipes[i]` stays `[0,0]`; child's `dup2`/`close` operate on fd 0 and `pipes[PIPE_STDIN][PIPE_WRITE]` etc. — stdin/stdout corruption in child and leaked fds in parent.
  - `pid == 0` / `pid > 0` handled, but `pid < 0` falls through silently: no `onfailure` call and all six pipe fds leak; calling mod never gets callback.
- **Fix:** Check `pipe()`/`fork()` errors, call `onfailure` (close fds); read both pipes in loop with `poll()` (or one thread per pipe) before `waitpid`; close unused ends before forking.

### H-C22. `Base64.decode` ignores flags (URL_SAFE/NO_PADDING/NO_WRAP) → URL-safe base64 decodes to empty array
- **Location:** `crates/client/src/jni/class_stubs.rs:393-399`; `rust_bridge.rs:1625-1649`; `util/src/base64.rs:42-95`
- **What's wrong:** `_flags` discarded; `util::base64::decode` only accepts standard alphabet (`+`/`/`) and skips only `\r`/`\n`. Any base64url payload containing `-` or `_` (JWT/XAL ECDSA keys; DEX calls `Base64.decode(str, 8)` with `URL_SAFE`) returns `Err` → `out_len = 0` → empty `byte[]` (no exception), silently corrupting data. Android accepts missing padding with `NO_PADDING`; this decoder's behavior on unpadded input can error.
- **Fix:** Pass flags into decode helper; when `flags & 8` (URL_SAFE), translate `-→+`, `_→/` before decoding (or add URL-safe table); optionally strip padding/whitespace based on flags.

### H-C23. Auth headers and bodies (Bearer tokens, XBL/XSTS tickets) logged at WARN
- **Location:** `crates/client/src/jni/http_client.rs:571-586, 611-620`
- **What's wrong:** For every request to `*.auth.xboxlive.com`, `xsts.auth`, and every response from `auth.xbox*`, full request headers (minus only `user-agent`) and raw request/response body written at `warn!`. Includes `Authorization: XBL3.0 …`/XSTS tokens, device/user tokens, refresh flows — credential material in launcher log users paste into bug reports.
- **Fix:** Gate behind explicit debug env var and redact `Authorization`, `Cookie`, `X-Authorization`, token fields; drop body dump for auth endpoints or truncate/keyword-filter.

### H-C24. WebSocket `destroy()` and repeated `connect()` leak reader threads; callbacks keep firing after destroy
- **Location:** `crates/client/src/jni/websocket.rs:123-131` (`destroy`), `:173` (`connect` always spawns new thread)
- **What's wrong:** `destroy` only removes map entry; does not set `connected=false`, close stream, or join/stop reader thread. Reader loops forever on socket (keeps `Arc<Mutex<WebSocket>>` alive), calling `onMessage`/`onClose` on destroyed Java object. Calling `connect()` twice spawns second reader on same `self_ptr` while old thread continues on previous leaked socket; both callbacks race on same object.
- **Fix:** In `destroy`, take state out and signal reader to stop (set `connected=false` + disconnect non-blocking path), join or ensure reader exits; in `connect`, cancel/close existing reader before starting new one.

### H-C25. Audio thread lifecycle bugs: permanent failure latch and stop/start double-stream race
- **Location:** `crates/client/src/jni/audio.rs:187-247, 215-221, 249-253`
- **What's wrong:**
  - `AUDIO_THREAD_RUNNING` set `true` before thread opens device; if thread exits early on "no usable audio output device" (217-220) or `stream.play()` error (223-226), it never resets flag. Every later `init()` sees `true` and returns — audio permanently disabled even if device appears later.
  - `stop_audio_thread()` only flips flag; thread polls every 1s. If `close()` immediately followed by `init()` (or `rust_audio_stop`/`rust_audio_start`), `start_audio_thread` sees `running == true` and returns without spawning, or sets `running = true` before old thread observes `false` → old stream never dropped and two cpal streams both call `pop_samples` on same `AUDIO_BUFFER`, double-consuming samples (speed/pitch corruption, crackle).
- **Fix:** Reset flag on every early-return/exit path; make start/stop idempotent by joining/stopping previous thread (channel/Condvar instead of 1s poll) and creating stream under serialized state machine.

### H-C26. `WebSocket.addHeader` can panic on non-ASCII UTF-8 boundary
- **Location:** `crates/client/src/jni/websocket.rs:369`
- **What's wrong:** `&value_str[..value_str.len().min(24)]` slices at fixed byte offset. If header value contains multibyte UTF-8 char straddling byte 24, panics ("byte index 24 is not a char boundary"); inside `extern "C"` aborts launcher.
- **Fix:** Truncate on char boundary (`value_str.chars().take(24).collect::<String>()`) or `floor_char_boundary`/`char_indices`.

### H-C27. Binary WebSocket messages dropped and `sendBinaryMessage` reports success without sending
- **Location:** `crates/client/src/jni/websocket.rs:313-317, 414-436`
- **What's wrong:** `Message::Binary` logged and discarded; game's `onBinaryMessage(ByteBuffer)` never invoked. `sendBinaryMessage` returns `1` (true) after logging "not fully implemented" without writing anything. Game believes binary sends succeeded, waits forever for replies.
- **Fix:** At minimum return `0`/false from `sendBinaryMessage` so caller can fall back/error, and deliver binary frames via `NewByteArray` + Java `byte[]` or implement `NewDirectByteBuffer` in VM and call `onBinaryMessage`; or map binary to `onFailure`/close explicitly.

## Client platform / windowing

### H-P1. Text-input key action values are wrong: key release moves caret, repeat ignored
- **Location:** `crates/client/src/text_input_handler.rs:210-211` (with `window_callbacks.rs:102-108, 1290-1298, 636`)
- **What's wrong:** `WindowCallbacks` uses `action::KEY_PRESS=0, KEY_REPEAT=1, KEY_RELEASE=2` (matching deleted C++ `KeyAction`). Port does `if action == 1 { return; } // RELEASE`, i.e. discards *repeat* and processes *release* as press. Original C++ did `if (action != PRESS && action != REPEAT) return;`.
- **Failing scenario:** Tap Left-arrow in text field → caret moves left on press (`0`) and again on release (`2`). Hold Left-arrow → repeats (`1`) dropped, caret doesn't auto-repeat. Same for Home/End.
- **Fix:** `if action != 0 && action != 1 { return; }` (or `if action == 2 { return; }`), ensure caller passes same enum.

### H-P2. Ctrl+V / clipboard paste routed to file-drop on X11 and never reaches `paste_cb`
- **Location:** `crates/client/src/eglut/event.rs:60-91`, `window_callbacks.rs:1313-1319, 1371`
- **What's wrong:** Only `SelectionNotify` handler is `handle_selection_notify`, parses selection as XDND `text/uri-list` (only lines starting `file://`) and calls `win.drop_cb` → `on_drop` → `jni_support_import_file`. `win.paste_cb`/`eglut_cb_paste`/`WindowCallbacks::on_paste` never called on Linux (only macOS `eglutRequestPaste` invokes `paste_cb`).
- **Failing scenario:** Copy `hello` from terminal, focus game, press Ctrl+V (registered in `eglut_cb_special` as `eglutRequestPaste`). `XConvertSelection(CLIPBOARD, UTF8_STRING, CLIPBOARD)` yields `SelectionNotify`; handler sees no `file://` lines and does nothing. Text paste into chat/signs/command input completely broken on X11. Primary-selection paste via `eglutRequestSelection` broken same way. Conversely clipboard content looking like `file://…` passed to `import_file`.
- **Fix:** Inspect `ev.selection`/`ev.target`/`ev.property`: for CLIPBOARD/PRIMARY text request read bytes as UTF-8 and invoke `win.paste_cb(bytes, len)`; only treat `XdndSelection` (or `STATE.xdnd_selection`) as URI list and call `drop_cb`.

### H-P3. `SelectionNotify` reply for clipboard copy is malformed (uninitialized/wrong fields) and leaks memory
- **Location:** `crates/client/src/eglut/event.rs:93-122`
- **What's wrong:** Reply `XEvent` built from `XSelectionClearEvent` (fields `window`, `selection`, `time`) reinterpreted as `XSelectionEvent` (fields `requestor`, `selection`, `target`, `property`, `time`). Layouts differ after `selection`: offset 48 `target` gets `ev.time`, offset 56 `property` is uninitialized union tail, offset 64 `time` uninitialized. `XSendEvent(&xev)` reads/sends uninitialized memory (Rust UB + wire garbage). `target`/`property` atoms requesting client needs never set → pasting *from* game clipboard into another app fails. `CString::new("").unwrap().into_raw()` at `:102` leaks allocation on every `SelectionRequest`.
- **Failing scenario:** Game calls `setClipboardText("abc")` (Ctrl+C); another app requests clipboard; libX11 sends `SelectionNotify` with garbage `property`; app cannot read converted selection.
- **Fix:** Construct real `XSelectionEvent` (`type = SelectionNotify`, `requestor`, `selection`, `target = ev.target`, `property = ev.property` or 0 on failure, `time = ev.time`) and initialize whole `XEvent` (`mem::zeroed()` then fill); don't `into_raw` dummy string.

### H-P4. Gamepad key-code loop indexes `buttons[]` out of bounds → panic/abort on connect
- **Location:** `crates/client/src/gamepad/joystick.rs:50-65`
- **What's wrong:** `let len = (r as usize) * 8;` is 768 bits for `EVIOCGBIT(EV_KEY)`. Loop:
  ```rust
  for i in BTN_JOYSTICK..len + BTN_JOYSTICK {   // 288 ..= 1055
      if test_bit(&key_bits, i % len) {         // bits 0..287 again after wrap
          buttons[i] = next_id;                 // buttons len == KEY_CNT (768)
  ```
  When any key code `< BTN_JOYSTICK` (bits 0..287, e.g. `BTN_MISC`/`KEY_*` on controllers with keypad/touchpad or combo devices) is set, `i = 768 + j` indexes `buttons` past end and panics inside `LinuxJoystick::new` (runs from `extern "C"` looper/poll path → abort). Bit selection also wrong: wrapped iterations read bits `0..287` without device-code offset.
- **Failing scenario:** Plug in gamepad whose evdev key bitmap has any bit below 288 set (`ID_INPUT_JOYSTICK=1`). Hotplug calls `on_device_added` → `LinuxJoystick::new` → panic.
- **Fix:** Iterate actual key codes bounded by `KEY_CNT`, e.g. `for code in BTN_JOYSTICK..KEY_CNT.min(BTN_JOYSTICK + len)` and `test_bit(&key_bits, code)`; don't use `i % len` and never index `buttons` by wrapped positions.

### H-P5. `FocusOut` leaves pointer grabbed and relative-motion enabled
- **Location:** `crates/client/src/eglut/event.rs:141-161`, `eglut/mouse.rs:7-38`
- **What's wrong:** On `FocusOut` code only calls `eglutSetMousePointerVisibility(POINTER_VISIBLE)` and `gamepad::on_window_focused(false)`. Does not clear `RELATIVE_MOVEMENT_ENABLED`/`CURSOR_GRABBED`, doesn't `XUngrabPointer`, doesn't stop `RELATIVE_MOVEMENT` warping. Motion events continue delivered to grab window (`XGrabPointer` active), `MotionNotify` keeps warping pointer back to window center.
- **Failing scenario:** Pointer-locked in-game, Alt-Tab to another app. Cursor remains invisibly grabbed/warped by game window; moving mouse in other app still generates relative input in background and snaps pointer back, making mouse unusable outside game.
- **Fix:** On `FocusOut`, remember lock state, call `eglutSetMousePointerLocked(POINTER_UNLOCKED)` (ungrab, `RELATIVE_MOVEMENT_ENABLED=false`, show cursor); on `FocusIn`, re-lock only if game requested lock. Also `eglutGetMousePointerVisibility` (`mouse.rs:75-78`) always returns `POINTER_VISIBLE`; track real visibility.

### H-P6. Mac key mapping maps Left/Right Ctrl to Shift_R and RightShift to Shift_L
- **Location:** `crates/client/src/platform/macos/game_window.rs:507-513`
- **What's wrong:** `K::LeftControl => 0xffe2` (`0xffe2` = `XK_Shift_R`; `Control_L` is `0xffe3`), `K::RightControl => 0xffe2` (should be `0xffe4`), `K::RightShift => 0xffe1` (`Shift_L`; should be `0xffe2`). `get_key_minecraft` then yields `LEFT_SHIFT`/`RIGHT_SHIFT` for Ctrl and wrong Shift key.
- **Failing scenario:** Pressing Ctrl in GLFW/macOS backend sends *Shift* key-down to game (plus `AMETA_CTRL_ON` modifier), so Ctrl-bound game actions and text selection wrong; RightShift reported as LeftShift.
- **Fix:** `LeftControl => 0xffe3`, `RightControl => 0xffe4`, `RightShift => 0xffe2`.

### H-P7. Relative mouse deltas use stale `relative_movement_last_x/y` after unlock/relock (macOS/GLFW)
- **Location:** `crates/client/src/platform/macos/game_window.rs:545-556, 296-308`
- **What's wrong:** `STATE.relative_movement_last_x/y` only updated inside `relative_movement_enabled` branch. While cursor unlocked (menus), `CursorPos` events call `mouse_cb` but never update `last_x/y`; `eglutSetMousePointerLocked` never re-seeds them (nor centers cursor) when re-locking; start at `(0,0)`.
- **Failing scenario:** Enter world (lock), open inventory (unlock), move mouse to menu item, close inventory (re-lock). First `CursorPos` after re-lock computes `dx = current_pos - ancient_last_pos` (hundreds of px) → huge camera snap / triggers `x.abs() > 10` mode switching. On first lock before any `CursorPos`, delta is `pos - 0`.
- **Fix:** Update `relative_movement_last_x/y` on every `CursorPos` (or on lock transition), initialize to current cursor position in `eglutSetMousePointerLocked`.

### H-P8. macOS/GLFW mouse coordinates in points while window size in framebuffer pixels
- **Location:** `crates/client/src/platform/macos/game_window.rs:536-556, 255-270`
- **What's wrong:** `FramebufferSize` and `mc_get_window_size`/`eglutGetWindowSize` report framebuffer size (pixels, e.g. 2× Retina), while `CursorPos`, `MouseButton`, `Scroll` callbacks pass `glfwGetCursorPos` coordinates (screen points). `WindowCallbacks::send_mouse_event`/`send_touch_event` send raw x/y to game with pixel-sized window dimensions.
- **Failing scenario:** On 2× Retina display, clicks/touches register at half intended x/y; aiming/hotbar/UI hit-testing offset.
- **Fix:** Multiply cursor coordinates by `win.get_content_scale()`/framebuffer-vs-window ratio (or report window size in same coordinate space consistently).

### H-P9. `LooperState::drop` clears global game-window pointer for *any* thread that created looper state
- **Location:** `crates/client/src/fake_looper.rs:61-74, 156-171`
- **What's wrong:** `ensure_looper_unprepared()` creates `LooperState` for any thread calling `ALooper_forThread`/`addFd`. When such a worker thread exits, `Drop` unconditionally calls `core_patches_set_game_window(std::ptr::null_mut())`, even though that state has `window_callbacks == null` and never owned game window.
- **Failing scenario:** Any game helper thread calls `ALooper_forThread` (or `addFd`) and later exits → core patches lose `GameWindow*` globally, disabling/breaking patch behavior for running game.
- **Fix:** Only call `core_patches_set_game_window(null)` if `self.window_callbacks`/`self.window` non-null (prepared game-thread looper), guard store accordingly.

### H-P10. `ALooper_removeFd` is a no-op while `addFd` entries persist forever
- **Location:** `crates/client/src/fake_looper.rs:176-184, 293-305, 387-413`
- **What's wrong:** `fake_looper_hook_remove_fd` always returns 0 without removing from `android_events`. `add_fd_impl` pushes entries with callback/data; after game calls `removeFd` and closes fd, stale entry keeps being polled. `poll()` reports `POLLNVAL`/`POLLHUP` on closed fd (or if number reused by another subsystem, input on unrelated fd); since `revents` isn't filtered, old callback invoked repeatedly with stale data.
- **Fix:** Implement `remove_fd_impl(fd/ident)` removing matching entries, skip entries whose `revents` has no requested/error bits (or invoke/return only on `events & revents`).

### H-P11. Fallback window path never calls `XInitThreads`
- **Location:** `crates/client/src/game_window.rs:96-107, 261-274`
- **What's wrong:** `mc_create_window_and_setup_graphics()` calls `XInitThreads()` before creating display, but fallback `mc_create_default_window()` → `create_window()` → `eglutInit()` opens Xlib display and later Xlib used from multiple threads (render swap locks display; poll on game thread). Xlib not thread-safe unless `XInitThreads()` called before any Xlib use.
- **Failing scenario:** FakeLooper falls back to `mc_create_default_window` (no pre-created token) → render/swap and event polling race on Xlib internal state → crashes/corruption under Mesa multi-thread.
- **Fix:** Call `x11::xlib::XInitThreads()` once (idempotent) before `eglutInit` inside `create_window` (or in `mc_create_default_window`), not only fast path.

### H-P12. `url_decode` / `url_decode_len` read out of bounds on malformed `%` escapes
- **Location:** `crates/client/src/eglut/util.rs:12-45`, caller `eglut/event.rs:74-79`
- **What's wrong:** For string ending in `%`, `url_decode_len` does `i += 3` past NUL and keeps scanning subsequent heap bytes until a zero; `url_decode` reads `*inp.offset(i+1)`/`(i+2)` past buffer. `decoded_len` can become huge → `Vec::with_capacity` huge allocation/abort; `url_decode` writes up to that capacity and reads OOB. Also `Vec::with_capacity` + writing via `as_mut_ptr()` then `CStr::from_ptr` relies on untracked initialization.
- **Failing scenario:** Drag-and-drop file named `foo%` (or copy/paste `file://...%` URI into selection after H-P2 fix). Boundary URL decoder reads past X property allocation.
- **Fix:** Bounds-check `%xx` (require two hex digits before NUL), count exact output length, build decoded string with real `Vec` (`push` bytes, then `String::from_utf8_lossy`).

### H-P13. XDND drops using `XdndTypeList` ignored
- **Location:** `crates/client/src/eglut/event.rs:14-30, 44-49`
- **What's wrong:** For `XdndEnter` with `more_types` flag, code queries `XdndTypeList` but discards atom list and sets `STATE.dnd_format = actual_format` (8 or 32 bits). `handle_xdnd_drop` then compares `STATE.dnd_format == STATE.xtext_uri_list as i32` (an atom), never matches bit count, so never issues `XConvertSelection` and reports `XdndFinished` without accepting drop. Most file managers advertise `XdndTypeList`.
- **Failing scenario:** Drag file from Nautilus/Dolphin/Nemo into window → no drop/import; only single-type `text/uri-list` sources work.
- **Fix:** Scan returned `Atom` array for `text/uri-list` and set `dnd_format = xtext_uri_list`; compare `actual_type`/`dnd_format` consistently per XDND spec.

### H-P14. Leaked `CString` on every keyboard event (and `get_text`)
- **Location:** `crates/client/src/window_callbacks.rs:628-637`; `text_input_handler.rs:380-395, 448-453`
- **What's wrong:** `text_handler_get_copy_text` returns `CString::into_raw()` (leaked). `WindowCallbacks::on_keyboard` calls it unconditionally on every key press/release/repeat and never frees returned pointer (even when not Ctrl+C). `text_input_handler_get_text` same `into_raw` leak (no Rust caller).
- **Failing scenario:** Long play session with typing/chat: each key event leaks copy of current text (hundreds of bytes), unbounded growth.
- **Fix:** Have `text_handler_get_copy_text` write into caller-owned buffer / return `Box` freed by explicit free fn, or expose Rust helper (`get_copy_text_string`) used by `window_callbacks`; only query copy text when `mods & CTRL != 0 && key == C`.

### H-P15. `send_mouse_event` sends `pointer_count = 2` with phantom pointer and `raw_y = x`
- **Location:** `crates/client/src/window_callbacks.rs:567-581`
- **What's wrong:** `event.pointer_count = 2`, only `pointers[0]` filled; `pointers[1]` all zeros (id 0 at (0,0)). `event.pointers[0].raw_y = x;` line 578 instead of `y`. (Inherited from old C++ but still wrong on wire.)
- **Failing scenario:** Game's `AMotionEvent` processing iterates `pointerCount` pointers → spurious second pointer at origin; `getRawY()` reports X coordinate, breaking relative/raw aim logic.
- **Fix:** `pointer_count = 1` (and `pointers[0].id = 0`), `raw_y = y`.

### H-P16. Mapping parser can panic on malformed `gamecontrollerdb.txt`
- **Location:** `crates/client/src/gamepad/mapping.rs:155-165, 60-63`
- **What's wrong:** After consuming optional `-`/`+` sign and optional `~`, `bytes[iof]` indexed without checking `iof < mapping.len()`. Line ending in `:+`, `:-`, `:~` panics index out of bounds. `parse_int` accumulates `val * 10 + digit` into i64; long digit run overflows and panics in debug (launcher reportedly run as `target/debug/client`). `find_e`/slicing assumes byte offsets are char boundaries.
- **Failing scenario:** Any malformed/extra line in `gamecontrollerdb.txt` under data dir (`window_callbacks_load_gamepad_mappings` loads all found files) triggers startup panic.
- **Fix:** Bounds-check every `bytes[iof]` access, checked arithmetic in `parse_int` (`saturating`/return `Err`), slice only at known char boundaries / reject non-ASCII entries.

### H-P17. `eglutFatalError` passes non-NUL-terminated byte slices to `CStr::from_ptr`
- **Location:** `crates/client/src/eglut/window.rs:17-19, 28-30, 38-40, 340-348`
- **What's wrong:** `b"eglutInit: XOpenDisplay failed\n"` is Rust byte string without trailing `\0`. `eglutError` does `CStr::from_ptr(msg)`, reading past end of static slice (OOB read/UB) whenever init fails.
- **Failing scenario:** `XOpenDisplay`/`eglGetDisplay`/`eglInitialize` fails (no `$DISPLAY`, missing driver) → error path reads OOB.
- **Fix:** Use `c"eglutInit: ... \n".as_ptr()` or `CStr::from_bytes_with_nul`/print via Rust string helper.

### H-P18. Linux `--window-backend=glfw` test hatch: pointer lock, clipboard, paste, fullscreen route to X11 implementation
- **Location:** `crates/client/src/platform/macos/game_window.rs:296-308, 320-337, 340-372, 181-292`; `eglut/mouse.rs:7-38, 81-106`; `eglut/compat.rs:269-272`
- **What's wrong:** All `no_mangle` exports in `platform/macos/game_window.rs` are gated `#[cfg_attr(target_os = "macos", no_mangle)]`. When same file compiled as `crate::glfw_window` on Linux, `extern "C"` names called by `window_callbacks.rs` (`eglutSetMousePointerLocked`, `eglutSetClipboardText`, `eglutRequestPaste`, `eglutToggleFullscreen`, `eglutWarpMousePointer`, `eglutGet`) resolve to Linux `eglut::*` X11 functions, not GLFW. Since `STATE.display` null on this path those X11 functions early-return, and `STATE.relative_movement_enabled` in `eglut/state.rs` never set by Linux `eglut/mouse.rs` (it sets separate `RELATIVE_MOVEMENT_ENABLED` static).
- **Failing scenario:** Launch `--window-backend=glfw` (Xvfb/GLFW test path): cursor never disabled/relative movement never engages, Ctrl+C/Ctrl+V don't touch GLFW clipboard, F11 doesn't change GLFW fullscreen, `eglutWarpMousePointer` no-op. Also `gamepad::add_window()/update()` never called from `pump_events`, gamepads dormant.
- **Fix:** On non-macOS route these `extern "C"` names to GLFW backend too (export thunks in `game_window.rs` dispatching on `using_glfw()`, as done for `mc_window_show`/`game_window_make_current`), and call `gamepad::add_window()/update()` from GLFW show/pump path.

## Client services / fakes

### H-SV1. AAudio stream state constants wrong
- **Location:** `crates/client/src/fake_audio.rs:24-26, 347-356`
- **Verified against NDK** (`/opt/android-ndk/toolchains/llvm/prebuilt/linux-x86_64/sysroot/usr/include/aaudio/AAudio.h:275-333`): `UNINITIALIZED=0, UNKNOWN=1, OPEN=2, STARTING=3, STARTED=4, PAUSING=5, PAUSED=6, FLUSHING=7, FLUSHED=8, STOPPING=9, STOPPED=10, CLOSING=11, CLOSED=12`.
- **What's wrong:** `AAUDIO_STREAM_STATE_STARTED = 5` is actually **PAUSING** (should be 4); `AAUDIO_STREAM_STATE_STOPPED = 3` is **STARTING** (should be 10); `AAUDIO_STREAM_STATE_CLOSED = 8` is **FLUSHED** (should be 12). Unstarted open stream reports `CLOSED` instead of `OPEN=2`.
- **Failing scenario:** FMOD polls `getState` after `requestStart`/`requestStop`; while started it sees `PAUSING`, when stopped `STARTING`, after close `FLUSHED` → may consider stream dead/retry or stall audio restart.
- **Fix:** Use correct enum values and report `OPEN` before start; update state on `requestStart`/`requestStop`/close.

### H-SV2. AAudio builder sample-rate / channel-count / format setters are no-ops
- **Location:** `crates/client/src/fake_audio.rs:189-205, 110-120, 425-457`
- **What's wrong:** `AAudioStreamBuilder_setSampleRate`, `setChannelCount`, `setFormat` discard arguments; `openStream` hardcodes `format: PCM_I16`, `sample_rate: default_sample_rate()`, `channel_count: default_num_channels()`. `getFormat`/`getSampleRate`/`getChannelCount` report hardcoded values even when caller requested otherwise. `setDataCallback` declares callback returning `()` instead of `i32` and ignores result (`:28, 397-424`).
- **Failing scenario:** FMOD requests `PCM_FLOAT`/44100 Hz/1 channel; if it assumes requested format (or device wants 44.1 kHz), fake_audio interprets float samples as i16 or plays at wrong rate → noise/pitch shift; callback return value ignored.
- **Fix:** Store `sample_rate`, `channel_count`, `format` in `FakeAudioStreamBuilder`, copy into stream in `openStream`, validate supported formats, use callback return type `extern "C" fn(...) -> i32`.

### H-SV3. `path_helper::get_game_dir` re-enters non-reentrant `Mutex` → deadlock
- **Location:** `crates/client/src/path_helper.rs:125-132` calling `:107-114`
- **What's wrong:** `get_game_dir` locks `PATH_INFO`, then when `game_dir` empty calls `get_primary_data_directory()`, which locks `PATH_INFO` again on same thread. Unconditional deadlock. **Same bug exists in `crates/common/src/lib.rs:124-136`.**
- **Failing scenario:** `-smoke` (game dir empty) or any call before `set_game_dir`/with empty game dir, e.g. `imgui_ui::find_font_file` → `get_game_dir`, or mod/external call to `path_helper_get_game_dir`; process hangs forever.
- **Fix:** Read lock once and compute fallback inline (or drop guard before calling `get_primary_data_directory`).

### H-SV4. Out-of-bounds write/panic in C++-compatible log formatter for lines ≥ 4096 bytes
- **Location:** `crates/client/src/logger.rs:15-24`
- **What's wrong:** `vsnprintf` returns number of chars that *would* have been written. If ≥ 4096, `len` is set to `buffer.len()` (4096), then `buffer[len] = 0` writes index 4096 on a 4096-byte array. Rust bounds-checks → panic; because this is `extern "C"` symbol exported as `_ZN3Log4vlog...` (used by mcpelauncher mods linking logger header), it aborts the process.
- **Failing scenario:** Mod or C++ caller logs >4 KB string (JSON/debug dump) → panic/abort.
- **Fix:** Clamp to `buffer.len() - 1` before trimming/NUL-terminating (`let mut len = (len as usize).min(buffer.len() - 1);`).

### H-SV5. File-picker result pointer not NUL-terminated
- **Location:** `crates/client/src/file_picker.rs:86-107`
- **What's wrong:** `picked_file` built from `output.stdout` with trailing newline stripped, so `Vec<u8>` has no terminating NUL; `rust_filepicker_get_picked_file` returns `picked_file.as_ptr() as *const c_char`. C caller treating as C string reads past allocation. `.strip_suffix(b"\n")` matches CRLF first and leaves `\r`. `set_title`/`set_filename`/`set_filters` call `CStr::from_ptr` without null checks (`:24-56`); `set_filters` derefs `patterns` without null check.
- **Failing scenario:** Any C caller doing `strlen`/`CStr::from_ptr` on returned path reads OOB; Windows/CRLF output yields trailing `\r`.
- **Fix:** Store NUL-terminated buffer (`Vec<u8>` with trailing 0); strip `\r\n` before `\n`; null-check all C inputs.

### H-SV6. Alt-focus edge detection toggles every other frame while Alt held
- **Location:** `crates/client/src/imgui_ui/mod.rs:488-491`
- **What's wrong:** `state.prev_want_focus = want_focus_next` stores *edge result* instead of previous `alt_down` level. While Alt held: frame 1 true, frame 2 false, frame 3 true, … so `want_focus_next` fires repeatedly.
- **Failing scenario:** Hold Alt with mouse locked; menubar flashes/re-focuses every other frame and `set_next_frame_want_capture_keyboard(true)` reissued repeatedly; menu focus/nav unstable.
- **Fix:** `let want_focus_next = ... && alt_down && !state.prev_alt_down; state.prev_alt_down = alt_down;` (or compute `prev_want_focus` only when focus consumed).

### H-SV7. ImGui input queues grow unboundedly and replay stale events when overlay disabled
- **Location:** `crates/client/src/imgui_ui/mod.rs:403-408, 135-152`
- **What's wrong:** When `enabled()` false (or `UI_STATE` is `None`, or `try_lock` fails), `draw_frame` returns early without draining `INPUT.keys`/`INPUT.text`/`INPUT.buttons`. `record_key`/`record_text` keep pushing forever.
- **Failing scenario:** Launcher runs with `enable_imgui=false` (settings file) or renderer init failed; every keystroke/clipboard paste accumulates in memory; if ImGui later enabled, entire backlog replays at once.
- **Fix:** Drain/clear pending input in early-return paths (or drop events when overlay disabled).

### H-SV8. GLES2 renderer disables scissor test and never enables it, breaking all ImGui clipping
- **Location:** `crates/client/src/imgui_ui/gles2.rs:244, 291-299`
- **What's wrong:** `render()` calls `glDisable(GL_SCISSOR_TEST)` at setup and issues per-command `glScissor(...)` without ever calling `glEnable(GL_SCISSOR_TEST)`. All `glScissor` calls are no-ops.
- **Failing scenario:** Scrollable child windows, clipped text/lists, mod custom windows, or anything whose vertices extend beyond clip rect draw outside intended region (over other windows/viewport edges).
- **Fix:** Enable scissor test when drawing commands (or before command loop, matching `imgui_impl_opengl3`).

### H-SV9. Font texture upload has no validation of pixel buffer/format
- **Location:** `crates/client/src/imgui_ui/gles2.rs:187-200`; caller `imgui_ui/mod.rs:267-272`
- **What's wrong:** `tex.pixels().unwrap_or(&[])` passes dangling empty-slice pointer when `pixels()` returns `None`, and `glTexImage2D` unconditionally reads `width * height * 4` bytes as RGBA. Ignores `TextureData::format()`/`bytes_per_pixel()` (if atlas is `Alpha8`, RGBA upload reads 4× past buffer).
- **Failing scenario:** Atlas exists but pixel data unavailable/empty or format Alpha8 → GL reads out of bounds (segfault/heap overread).
- **Fix:** Bail out/log if `pixels()` is `None`, verify `data.len() >= width*height*bytes_per_pixel`, choose `GL_RED`/`GL_RGBA` from `tex.format()`.

### H-SV10. Font reload panics on negative/huge `scale` from settings
- **Location:** `crates/client/src/imgui_ui/mod.rs:240-263`; `settings.rs:106-108, 319-323`
- **What's wrong:** `scale` loaded/set without clamping. Settings line `scale=-1` yields negative `size(px)`, and `dear-imgui-rs` (`validate_font_size_pixels` → `assert_non_negative_f32`) panics inside `add_font`; huge/NaN similar hazards (huge allocations/OOM). `reload_fonts` runs inside GL swap path (`extern "C"`), panic aborts.
- **Failing scenario:** Corrupted/hand-edited `mcpelauncher-client-settings.txt` with `scale=-1` (or mod/FFI call `mc_settings_set_scale(-1.0)`) crashes launcher on startup or font reload.
- **Fix:** Clamp scale to `4..=20` in both `settings::load` and `mc_settings_set_scale` (and guard `reload_fonts` against non-finite/non-positive sizes).

### H-SV11. Settings saving non-atomic and can race between threads
- **Location:** `crates/client/src/settings.rs:348-443` (write at `:439`)
- **What's wrong:** `std::fs::write` truncates target then writes; called from ImGui render thread (`imgui_ui/mod.rs`) and X11 event thread (`window_callbacks.rs:432` via `set_fullscreen`). Concurrent saves can interleave/truncate; crash/kill mid-write leaves truncated settings file.
- **Failing scenario:** Toggle fullscreen while menu setting saved, or kill game while saving → corrupted/empty settings; next launch silently reverts defaults (including losing unknown keys).
- **Fix:** Serialize saves with mutex and write to temp file in same directory, flush/fsync, `rename` atomically.

### H-SV12. `AUDIO_SAMPLE_RATE` env applied too late to configure FMOD
- **Location:** `crates/client/src/fmod_utils.rs:99-104`; `fake_audio.rs:75-83, 137-151`
- **What's wrong:** `SAMPLE_RATE` only updated by `fake_audio::update_defaults()`, called from `AAudio_createStreamBuilder`. FMOD's `System::init` hook calls `setSoftwareFormat(SAMPLE_RATE, …)` earlier at init time, when `SAMPLE_RATE` still hardcoded 48000 (unless env happens to be 48000). So `AUDIO_SAMPLE_RATE=44100` never reaches FMOD's mixer format.
- **Failing scenario:** User sets `AUDIO_SAMPLE_RATE` to match 44.1 kHz device; FMOD still mixes at 48 kHz, AAudio stream later reports 44.1 kHz → resampling/pitch mismatch.
- **Fix:** Read env/initialize defaults before FMOD init (or read `AUDIO_SAMPLE_RATE` directly in `fmod_utils::init_hook`), single source of truth.

### H-SV13. AAudio playback thread lifecycle leaks / double-start hazard
- **Location:** `crates/client/src/fake_audio.rs:234-251, 372-466`
- **What's wrong:** `aaudio_stream_request_start` can be called twice; second call overwrites `playback_thread` without joining first, leaving detached thread running against same `FakeAudioStream` and `running` flag. `aaudio_stream_close` joins only last handle, never frees `Box<FakeAudioStream>` (leak), and doesn't call `rust_audio_stop()` (only `request_stop` does), so closing running stream without explicit stop leaves cpal thread/device open. `open_stream` returns `AAUDIO_OK` without writing `*stream` when `builder`/`stream` null (`:106-108`); `realloc` results unchecked (`:271, :412`).
- **Failing scenario:** Window/device rotation or audio restart calls `requestStart` while already started, then `close`: old thread can still touch freed audio buffer; repeated open/close leaks stream structs.
- **Fix:** Join existing thread before spawning, guard with state flag, free stream in `close` (and stop audio), return error on null args, check realloc/malloc failures.

### H-SV14. Right Alt never registers for menubar Alt-focus
- **Location:** `crates/client/src/imgui_ui/mod.rs:78-80, 135-143, 481`
- **What's wrong:** `KEYS_DOWN` is 256 entries and `record_key`/`key_down` ignore `vk >= 256`. `keycode::RIGHT_ALT = 0x12 | 256 = 274`, so `key_down(RIGHT_ALT)` always false. Right Shift/Ctrl similarly untracked.
- **Failing scenario:** Pressing Right Alt with "Use Alt to Focus Menubar" enabled does nothing; only Left Alt works.
- **Fix:** Increase array to 512 or index by low byte plus separate right-modifier slot (or track right Alt explicitly).

## Support crates

### H-SP1. Hook propagation to dependent libraries dead code; after propagation `apply_relocs` skips it
- **Location:** `crates/corelib/src/hook_manager.rs:296-315, 443-449`
- **What's wrong:** `get_or_create_hook_symbol` propagates hook to dependent libraries by inserting `(dependent_sym, same_arena_idx)` into `dep.hooked_symbols`. But `apply_relocs` checks `if sym_info.lib_handle != lib.handle { continue; }`; shared `HookedSymbol` has original library's handle, so dependent's GOT slot is never patched. Global `hooked` map never updated for dependent entry, so calling `create_hook`/`get_or_create_hook_symbol` on dependent later creates second `HookedSymbol` and overwrites propagated mapping.
- **Failing scenario:** Hook symbol in `libA`; `libB` (DT_NEEDED on libA) also imports it. `hook_manager_apply_hooks` patches libA but not libB, leaving libB calling unhooked original; subsequent hook_chains on libB lose propagated hook.
- **Fix:** Key hooked symbols per `(lib_handle, symbol_index)` with per-library `original`/slot state (or don't skip on `lib_handle` and keep per-lib original/apply state), and insert propagated entries into `self.hooked` (or look up `lib.hooked_symbols` when creating hooks) so chains share one `HookedSymbol`.

### H-SP2. `apply_relocs` writes GOT/RELRO slots without making pages writable (PT_GNU_RELRO never handled)
- **Location:** `crates/corelib/src/hook_manager.rs:39, 115-151, 419-424, 428-471`
- **What's wrong:** `PT_GNU_RELRO` declared and doc comment claims `LibInfo::parse` parses dynamic section + `PT_GNU_RELRO`, but no program headers or RELRO ranges are read, and `patch_slot` uses raw `ptr::write_unaligned` with no `mprotect(PROT_READ|PROT_WRITE)`/restore. Target `.so` GOT section typically mapped read-only under RELRO after relocation.
- **Failing scenario:** `hook_manager_apply_hooks()` on mod/game `.so` with `DT_BIND_NOW`/full RELRO segfaults on first hooked GOT slot.
- **Fix:** Parse program headers for `PT_GNU_RELRO` (page-align range), `mprotect` affected pages RW before patching and restore original protection after (or mprotect per patched slot's page).

### H-SP3. Preinit hook `orig` callback receives hook pointer instead of resolved game symbol address
- **Location:** `crates/corelib/src/minecraft_utils.rs:631-667` (line 662, `addr` computed at 642 only logged)
- **What's wrong:** `mc_finalize_load` resolves `addr = mcpelauncher_dispatch_dlsym(handle, name)` then invokes `cb(e.user, *vals.add(i))`. `vals[i]` is replacement hook function passed to `mcpelauncher_preinithook(name, sym, orig)`; `def_callback` stores that into `*orig`. Original address never passed; `addr` unused apart from logging.
- **Failing scenario:** Mod registers `mcpelauncher_preinithook("_ZN...", my_hook, &orig)` and calls `orig(...)`; `orig` points to `my_hook` itself → infinite recursion/crash instead of original game function.
- **Fix:** Pass `addr` to callback (`cb(e.user, addr)`), or resolve original game symbol address before overrides applied; verify against `minecraft_utils.cpp:641`.

### H-SP4. `mcpelauncher_hook` always fails (dladdr has no symbol name) and its dlclose is unbalanced; `mcpelauncher_patch` misses mprotect
- **Location:** `crates/corelib/src/minecraft_utils.rs:461-496, 521-531`; `crates/linker/src/lib.rs:1618-1636`; `patch_utils.rs:142-155`
- **What's wrong:**
  - `mc_mod_hook` relies on `mcpelauncher_dispatch_dladdr` filling `dli_sname`; linker always sets `dli_sname = NULL` (and `dli_saddr = NULL`), so `sym_name` always `None` and `mc_mod_hook` always returns null.
  - Even if `dladdr` worked, `mc_mod_hook` calls `mcpelauncher_dispatch_dlopen(fname, 0)` (returns existing Rust handle without taking link reference) then unconditionally `mcpelauncher_dispatch_dlclose(handle)`, decrementing library refcount and possibly unloading game/mod library (compare `hook_manager::add_library` lines 248-252 which only closes non-Rust handles).
  - `mc_mod_patch` does raw `copy_nonoverlapping` into `address` without `mprotect`; patching executable/read-only code pages SIGSEGV.
  - `patchCallInstruction` sets RWX and never restores protection (W^X leak; failure to mprotect silent).
- **Failing scenario:** Mod calls `mcpelauncher_hook` → always null; mod calls `mcpelauncher_patch(code_addr, data, n)` on read-only text page → crash; any successful `patchCallInstruction` leaves code pages permanently RWX.
- **Fix:** Implement `dli_sname`/`dli_saddr` in `mcpelauncher_dispatch_dladdr` (or resolve symbol address→name differently); avoid unbalanced dlclose; page-align and mprotect target pages RW (restore after) in `mc_mod_patch`, and restore protection after `patchCallInstruction`.

### H-SP5. `common::PathHelper::get_game_dir` self-deadlocks by re-locking same non-reentrant mutex
- **Location:** `crates/common/src/lib.rs:124-130` (calls `get_primary_data_directory()` at 129, which locks `PATH_INFO` at 109)
- **What's wrong:** `get_game_dir` holds `PATH_INFO.lock()` and when `game_dir` empty (default before `set_game_dir`) calls `Self::get_primary_data_directory()` which locks `PATH_INFO` again → deadlock. Same pattern in `crates/client/src/path_helper.rs:121-129`.
- **Failing scenario:** Any call to `PathHelper::get_game_dir()` before `set_game_dir()` hangs forever.
- **Fix:** Compute fallback while holding lock (format from `info`) or drop guard before calling `get_primary_data_directory()`.

### H-SP6. CLL telemetry: `upload_steps` never reach uploader; realtime upload demotes critical events to normal
- **Location:** `crates/cll-telemetry/src/manager.rs:18, 60-62, 104-113`; `uploader.rs:39-56`
- **What's wrong:**
  - `EventManager::add_upload_step` pushes into `self.upload_steps`, which is never read; `EventUploader` has its own `steps` vec never populated. `CllUploadAuthStep`/auth header/step never invoked → all uploads unauthenticated (and 401 retry step never runs).
  - In `upload_realtime` failure path, `let flags = EventFlags::PERSISTENCE_NORMAL; if flags.contains(EventFlags::PERSISTENCE_CRITICAL)` is constant false; events flagged `PERSISTENCE_CRITICAL | LATENCY_REALTIME` always routed to `normal_batch`, losing critical persistence priority.
- **Failing scenario:** Game queues `PERSISTENCE_CRITICAL | LATENCY_REALTIME` events (exact flags `client/cll_telemetry.rs:99` uses); once realtime upload fails they go to `normal_*.jsonl` instead of `crit_*.jsonl`; simultaneously upload steps never called so uploads fail auth.
- **Fix:** Forward `add_upload_step` to `self.uploader.add_step(step)` (or call uploader steps directly) and preserve each event's original flags on fallback (store `(value, is_critical)` in realtime memory or decide before losing flags).

### H-SP7. CLL telemetry config cache loses entries and never expires (download marks own cache already stale)
- **Location:** `crates/cll-telemetry/src/config.rs:89-99, 124-167`
- **What's wrong:**
  - `FileConfigurationCache::write_config_to_cache(&self, ...)` clones `self.cache`, inserts one URL, writes clone to disk; never updates `self.cache` → reads in same process stale, downloading second config overwrites file with clone lacking first URL (first entry lost).
  - `Configuration::download` never sets `self.expires` from `refresh_interval`/response headers. `CachedConfiguration.expires` written as `self.expires.duration_since(UNIX_EPOCH)` = creation time, so persisted cache immediately expired (`needs_redownload` true), and 304 handling has no etag/If-None-Match and doesn't update expiry.
  - `parse_config` casts i64 to i32 unchecked; negative values feed `get_max_events_per_post() as usize`/`get_max_event_size_in_bytes() as usize` → huge limits, disabling batching limits.
- **Failing scenario:** Fresh run downloads android + telemetry settings; only last remains on disk; next startup both redownload; config with `MAXEVENTSIZEINBYTES = -1` makes uploader send event exceeding server limits and `max_events = huge` drains whole queue in one POST.
- **Fix:** Store cache behind `RefCell`/`Mutex` (or methods take `&mut self`), update map before saving; set `expires = now + refresh_interval` (honor cache headers / send `If-None-Match`); clamp parsed values to positive ranges.

### H-SP8. CLL telemetry file batching: unwrap panic, limits/finalization ignored, no rotation, empty-file infinite loop
- **Location:** `crates/cll-telemetry/src/batch.rs:118-155, 204-262`; `manager.rs:125-146`
- **What's wrong:**
  - `FileEventBatch::add_event` does `.open(&self.path).unwrap()` / `writer` — if batches dir missing/unwritable (init only logs warning when `create_dir_all` fails), game thread panics on 51st event when `BufferedEventBatch` flushes.
  - `FileEventBatch::add_event` ignores `max_count`, `max_size`, `finalized`; `MultiFileEventBatch::get_active_file` always returns alphabetically last file and never creates new file/rotates, so one file grows forever and limits are dead fields.
  - `MultiFileEventBatch::has_events()` returns `true` for any matching file even if empty; `get_events_for_upload` skips empty files and returns `None`, which `send_events_from_batch` treats as `Success`. `EventManager::upload_storage` loops `while result.is_success() && has_events()` → infinite busy loop when empty `normal*/crit*.jsonl` exists (e.g. after crash/truncation between file creation and write).
  - `BufferedEventBatch::flush` drops events silently if `wrapped.add_event` returns false.
- **Failing scenario:** Read-only data dir → panic on telemetry flush; crash leaving zero-byte batch file → first `upload_storage` hangs flush thread forever (also holding manager mutex, blocking game `log`); long session → unbounded batch file.
- **Fix:** Propagate/handle file I/O errors instead of `unwrap`; enforce limits in `FileEventBatch` and add rotation in `MultiFileEventBatch` (finalize current when full, create next indexed file); make `has_events` require non-empty uploadable data or delete empty files in `on_events_uploaded`; check `add_event` results in `flush`.

### H-SP9. CLL uploader: 401 retry unbounded recursion; blocking HTTP with no timeout while holding global manager mutex
- **Location:** `crates/cll-telemetry/src/uploader.rs:84-115`; `crates/client/src/cll_telemetry.rs:106-122`
- **What's wrong:** On HTTP 401, if a step's `on_authentication_failed()` returns true, `send_events` calls itself recursively as "Retry once" with no retry flag/limit; step that always returns true causes unbounded recursion/stack overflow or endless requests. Both `Configuration::download` and `EventUploader` use `reqwest::blocking::Client::new()` with no timeout while flush thread holds `MANAGER` mutex across `upload_realtime`/`upload_storage`; game-thread `log()` blocks on mutex for network duration (potentially indefinitely on hung network).
- **Failing scenario:** Server persistently returns 401 and auth step returns true → stack overflow/loop; network blackholes upload → game thread stalls in `cll_telemetry::log`.
- **Fix:** Add `retried: bool`/single-retry parameter, configure connect/request timeouts, avoid holding manager lock across HTTP (snapshot/drain under lock, upload outside, re-lock to commit/requeue).

### H-SP10. `AutoShutdownService` lost shutdown wakeup
- **Location:** `crates/daemon-utils/src/server.rs:39-55`
- **What's wrong:** `request_stop()` stores `shutdown_requested = true` and calls `notify.notify_waiters()`. `Notify::notify_waiters()` does not store a permit and only wakes currently registered waiters. `run()` checks `shutdown_requested` only *after* `self.notify.notified().await`. If `request_stop` fires before `run()` starts awaiting (or between loop iteration's check and `notified()` registration), wakeup is lost and `run()` waits forever despite `shutdown_requested` true.
- **Failing scenario:** Last client disconnects (`on_client_disconnected` → `request_stop`) before daemon task enters `run()` or between loop iterations; daemon never exits despite no connections.
- **Fix:** Check `is_stop_requested()` before awaiting, or use `notify.notify_one()` (stores permit)/`tokio::sync::watch`, re-check in loop.

### H-SP11. `DaemonLauncher::start` returns success on stale socket and leaves orphaned child on timeout
- **Location:** `crates/daemon-utils/src/daemon_launcher.rs:13-41`
- **What's wrong:** Spawns daemon without removing/validating existing socket path, then waits only for `Path::exists`. Stale socket file from crashed daemon makes `start()` return `Ok(pid)` immediately while newly spawned daemon still starting or failed to bind, so caller's immediate `connect` gets `ECONNREFUSED`/connects to old dead path. On timeout returns `Err` but never kills spawned child (detached `child.wait()` task continues); if child exits immediately waits full 10s instead of noticing.
- **Failing scenario:** Previous daemon crashed leaving `~/.local/share/msa/service`; next launch `start()` returns Ok immediately (or connects before new daemon listens) and auth fails; or daemon spawns then fails → 10s hang + orphan process.
- **Fix:** Probe by attempting real connect (or wait for connect success) rather than file existence; only treat socket ready after successful connect/listen; on timeout kill child and reap; detect child exit via `try_wait`/select while polling.

### H-SP12. `ServiceClient` token parsing silently accepts invalid types/timestamps (violates documented C++ `throw` behavior)
- **Location:** `crates/msa-daemon-client/src/types.rs:42-74` (contract in `docs/PORT_MSA_DAEMON_CLIENT.md:23`)
- **What's wrong:** `Token::from_json` maps every `"type"` other than `"urn:passport:legacy"` to `TokenType::Compact` instead of erroring for unknown/`"urn:passport:compact"` handling per contract; `parse_time` returns `Utc::now()` on parse failure, so invalid/missing `expires` makes token either immediately expired or (missing `created`) falsifies creation time without error. `Token::from_json` also can't signal failure to callers.
- **Failing scenario:** Daemon returns error/malformed payload or unexpected token type; client misclassifies as valid Compact token or fabricates timestamps, later using expired/wrong token instead of surfacing error.
- **Fix:** Match exact `"urn:passport:legacy"`/`"urn:passport:compact"`, error for anything else; `parse_time` returns `Result`/`Option` and propagate RPC parse errors (`ClientError::Protocol`).

### H-SP13. `simple-ipc` framing/robustness: unbounded CBOR length buffering, client decode-error loop, no hello gating/version validation
- **Location:** `crates/simple-ipc/src/encoding.rs:171-181`; `client.rs:62-100, 142-148`; `server.rs:116-153`
- **What's wrong:**
  - CBOR decode trusts varint length prefix (`len` up to 2^63-1) and returns `Ok(None)` when `buf.len() < total`; peer can claim huge message making client/server buffer unbounded memory (C++ has `MAX_BUFFER_SIZE` per `docs/PORT_SIMPLEIPC.md`; Rust has no cap). On 32-bit targets `len as usize` truncates and `varint_size + len` can overflow/wrap causing slice panics.
  - Client reader on decode error drains pending and breaks only inner loop; malformed buffer remains, outer loop reads more and decodes same prefix forever until socket closes (also `enc` cached per read chunk, so hello response + first new-encoding message arriving in same read decoded with old encoding and kills connection).
  - Server does not require `.hello` handshake before dispatching methods (defaults to JSON); neither side validates `version` against `PROTOCOL_VERSION`.
- **Failing scenario:** Local peer sends fabricated varint length → memory exhaustion; peer sends malformed CBOR → client spins decoding same buffer; server accepts un-negotiated calls.
- **Fix:** Enforce max message size before buffering/slicing (checked addition); on decode error close connection (return from outer reader loop); re-read negotiated encoding inside inner loop; track hello completion and validate version both sides.

### H-SP14. `hook_manager::delete_hook` null-derefs child `orig` when parent hook with null `orig` deleted
- **Location:** `crates/corelib/src/hook_manager.rs:374-399` (line 385)
- **What's wrong:** When deleting `hook` that has a `child`, if `parent` non-null it unconditionally executes `*(*child).orig = (*parent).replacement;` without checking `(*child).orig` non-null. `create_hook` accepts null `orig` pointer (only checked in creation path at line 346), so mod can create two hooks for same symbol with second `orig` null; deleting first crashes.
- **Failing scenario:** `createHook(..., orig1)` then `createHook(..., NULL)`; `deleteHook(first)` → segfault.
- **Fix:** Guard `if !(*child).orig.is_null()` before writing (also guard `self.arena[idx]` bounds and consider validating hook pointer ownership).

### H-SP15. `mod_loader` panics on non-ASCII filenames and ignores mod load failures
- **Location:** `crates/corelib/src/mod_loader.rs:143, 121-122`
- **What's wrong:** `name[len - 3..].ends_with(".so")` slices `str` at byte index that may not be UTF-8 char boundary; directory containing file whose name is 4+ bytes ending in multibyte char (`"éé"`) panics. `load_mod_multi` ignores `Option` returned by `load_mod` and always returns `true`, so relocation failures/unloadable mods reported as successful.
- **Failing scenario:** Mods directory has weird-named file → `load_mods_from_directory` panics; corrupt mod `.so` fails `load_mod` but caller thinks succeeded.
- **Fix:** Use `name.ends_with(".so")` (no slicing) and propagate `load_mod(...).is_some()` from `load_mod_multi`.

### H-SP16. `util::base64::decode` errors on trailing skipped characters (e.g. trailing newline)
- **Location:** `crates/util/src/base64.rs:49-82`
- **What's wrong:** After completing a block, outer `while p < bytes.len()` loop enters again even if remaining input is only `skip_chars` (called from `rust_bridge.rs` with `['\r','\n']`); `n=0` loop skips chars then hits `p >= len` and returns `Err("Unexpected end of input")` because `n < 2`. Inputs like `"QUJD\n"` or wrapped base64 ending in newline therefore fail instead of decoding.
- **Failing scenario:** Anything decoding base64 string with trailing newline via `jbase64_decode_rust` returns empty/error.
- **Fix:** Skip trailing `skip_chars` without requiring another 4-char group (or ignore skip chars before outer loop's empty check); return success if no significant chars remain.

### H-SP17. `arg_parser::arg_string` consumes a following flag as the value
- **Location:** `crates/util/src/arg_parser.rs:141-145`
- **What's wrong:** Unlike `ArgList::next_value_or_null` (rejects values starting with `-`), `arg_string` blindly takes `args[*pos]`. `./client -dg -smoke` sets `game_dir = "-smoke"` and never enables smoke mode; `-dd -dg /path` eats next flag.
- **Failing scenario:** Missing value for `-dg`/`-dd`/`-dc` yields confusing downstream path errors instead of "Missing argument value".
- **Fix:** Use same `!starts_with('-')` check (with explicit way to pass values starting with `-` if needed), or at minimum reject known option tokens.

---

# MEDIUM

## Linker
- **`relocate.rs` (unwired duplicate relocator)** — wrong TLS semantics, wrong symbol-lookup result, silent unresolved symbols, same OOB index bug; details under H-L21.
- **`phdr.rs` `ElfReader::Drop` leak** — details under H-L19.
- **`phdr.rs` minor:** `phdr_table_get_load_size` treats `PT_LOAD` with `p_memsz == 0` as extending `max_vaddr`; `phdr_table_serialize_gnu_relro:278-283` casts potentially negative/overflowed page difference to `usize` and forms `from_raw_parts` slice from it (malformed RELRO PHDR could form giant slice — UB; unwired). `phdr.rs:791-797` rejects `e_shnum == 0`; `read_dynamic_section:855-909` defaults `PT_DYNAMIC` offset/size to 0 if no PT_DYNAMIC and still maps section, so ELF without `PT_DYNAMIC` can pass on API < 26 with just a warning. `soinfo.rs:170-173` `increment_ref_count` uses plain `+= 1` (overflow panic debug / wrap release); `dlwarning.rs:46` `CString::new(...).unwrap()` panics if warning contains interior NUL; `reloc.rs:46-81` `debug_dump_named_slots` derefs `place` for every matching relocation without validating against `soinfo.size` (called on real game lib after relocation).
- **`reloc_iter.rs` malformed SLEB128** — details under H-L22.
- **`cfi.rs` shadow range not bounded to mapped shadow region** (`cfi.rs:73-76, 163-181, 195-247, 221-225`; latent/unwired): `mem_to_shadow(x)` computes `shadow_base + ((x >> 18) << 1)` with no check `x + range <= K_MAX_TARGET_ADDR` (48-bit) or range within `K_SHADOW_SIZE` (2 GiB) mapping. `add_library` passes `si.base .. si.base + si.size` unchecked. On 5-level-paging x86_64 host (user VAs > 48 bits) or corrupted/huge `si.size`, shadow writes go past mapping (arbitrary memory write in `ShadowWrite::drop`). `add` trusts `__cfi_check` lies near library and `Wrapping`/truncation of `sv_begin as u16` for far-out values. `initial_link_done` has unconditional `assert!(!self.initial_link_done)` panicking on double call. Note active `loader.rs` maps libraries at 4 KiB alignment rather than `LIBRARY_ALIGNMENT` (256 KiB), so enabling CFI as-is would let two libraries share a shadow granule.
- **`tls.rs` module IDs reused and stale modules never unregistered on unload; no static TLS layout computed** (`tls.rs:41-74, 76-89, 119-133, 135-146`): `register_tls_module` reuses first freed slot (and `test_module_reuse_after_unregister` asserts that), so cached `DTPMOD64` IDs silently point at new module's TLS block; `first_generation` recorded but never checked. `unregister_tls_module` clears by `soinfo_base` only; duplicate registrations clear only first; `unregister_soinfo_tls`/`unregister_tls_module` have no callers outside tests (`dlclose` never unregisters TLS), leaving stale entries. `static_offset` initialized `usize::MAX` and never assigned; `linker_setup_exe_static_tls` no-op and `linker_finalize_static_tls` only flips bool, so `get_all_tls_modules` exposes uncomputed offsets, no alignment/size layout (`TlsSegment.alignment` never validated/used); `register_tls_module` doesn't validate alignment (power-of-two/nonzero) or size overflow. `new_generation = fetch_add(1) + 1` with `NEXT_GENERATION` starting at `TLS_GENERATION_FIRST` makes first module generation 2 (off-by-one if `TLS_GENERATION_FIRST` intended first value).
- **`mapped_file_fragment.rs` overmaps by `page_offset(offset)` and leaks previous mapping on re-`map`** (`mapped_file_fragment.rs:33-42, 59-63`): `end_offset = offset + size` then adds `page_offset(offset)` a second time before `map_size = end_offset - page_min`; correct length is `offset + size - page_min`. Extra up-to-4 KiB mapping (and unnecessary `safe_add` overflow failure near i64 limit). If `map()` called on already-mapped fragment (e.g. retrying `ElfReader::read` after failed read reuses fragments), old `map_start` overwritten without `munmap` → leak.
- **`utils.rs` minor:** `safe_add` (`138-144`): `b as i64` truncates for `b > i64::MAX`, so `safe_add(0, usize::MAX) == Some(-1)`, violating non-negative contract. `resolve_path` (`170-230`): `CString::new(...).unwrap()` panics on interior NUL; `CStr::to_str().unwrap()` panics on non-UTF-8 `realpath`. `linker_stubs.rs:7-19`: `linker_get_error_buffer_size()` hardcodes 768 while `dl_err_internal`/`linker_set_error` append without cap; `linker_config.rs:67-79`: `line.find("+=")` tested before `line.find('=')`, so value containing `+=` (`foo = a+=b`) misparsed as append of property `foo = a`. `loader.rs:332`: `soinfo.symtab_size = strtab_size;` sets symbol-table size field to string-table size.

## libc-shim / libjnivm-sys
- **`pthread_gettid_np(thread)` ignores argument** (`pthreads.rs:736-738`): returns `crate::misc::gettid()` (calling thread's TID) for any `thread`; `pthread_gettid_np(other_thread)` returns wrong TID. Fix: wrap `start_routine` in `pthread_create` to record `gettid()` in map keyed by `pthread_t`, look up; return 0/ESRCH if unknown.
- **`pthread_*_destroy` frees host object even when glibc returns `EBUSY`** (`pthreads.rs:494-501, 554-562, 664-671`): `pthread_mutex_destroy`/`cond_destroy`/`rwlock_destroy` ignore non-zero return (e.g. `EBUSY` locked/has waiters), free heap object and zero payload; blocked/owning thread then touches freed memory → UAF. Double-destroy also UAF. Fix: only free/zero payload when `ret == 0`.
- **`getaddrinfo`/`getnameinfo`/`gai_strerror` don't translate bionic ↔ glibc error codes, `NI_*` flags, or most `AI_*` flags** (`bionic_conv.rs:11-25, 27-122`; `socket.rs:27-33, 79-82`). Verified vs AOSP: bionic `EAI_*` positive 1..14 (EAI_NONAME=8, EAI_AGAIN=2), glibc negative (EAI_NONAME=-2, EAI_AGAIN=-3); bionic `NI_NOFQDN=1, NI_NUMERICHOST=2, NI_NAMEREQD=4, NI_NUMERICSERV=8, NI_DGRAM=0x10` vs glibc `NI_NUMERICHOST=1, NI_NUMERICSERV=2, NI_NOFQDN=4, NI_NAMEREQD=8, NI_DGRAM=0x10`; `to_host_ai_flags`/`from_host_ai_flags` only map bits 1/2/4; bionic `AI_NUMERICSERV=8`, `AI_ADDRCONFIG=0x400`, `AI_V4MAPPED=0x800`, `AI_ALL=0x100` dropped/never produced. Fix: complete translation tables both directions; translate return codes and `gai_strerror` input.
- **JNI array element access leaves `isCopy` uninitialized; bounds/negative-length hazards** (`impl_arrays.rs:10-23, 34-59, 72-76`): `Get*ArrayElements`/`GetPrimitiveArrayCritical` ignore `isCopy` and never write `*isCopy` (caller reads uninitialized; JNI_ABORT discard not honored); `NewObjectArray` `vec![...; len as usize]` without `len < 0` check (negative → huge allocation/abort; other New*Array macros check `len < 0`); `GetObjectArrayElement` `v[index as usize]` no bounds check → panic in `extern "C"` abort instead of throwing `ArrayIndexOutOfBoundsException`; `Get*ArrayRegion` computes `v.as_mut_ptr().add(start)` even when `start >= v.len()` (pointer arithmetic past allocation).
- **`long double` ABI wrong (`strtold`/`strtold_l`/`wcstold` return `u128`)** (`stdlib.rs:138-141, 165-168`; `misc.rs:458-462`): x86_64 SysV `long double` (80-bit x87) returned in ST0, not RAX:RDX; Rust reads integer return regs garbage and caller reads stale ST0. Fix: implement via `strtod`/`wcstod` widening to f64 (document precision loss) or small C shim.
- **C++ thread-local destructors never run** (`misc.rs:92-140`): `__cxa_thread_atexit_impl` builds thread-local list but `__cxa_thread_finalize()` never registered as thread-exit destructor and has no callers anywhere; `thread_local` objects with non-trivial destructors never destroyed on thread exit/process exit. Fix: forward to glibc's own `__cxa_thread_atexit_impl`, or register `pthread_key` destructor calling finalize and call on shutdown.
- **`tzname`/`daylight`/`timezone` local zero statics never updated by `tzset`** (`time.rs:16-21, 37`): `tzset()` forwards to glibc but exported symbols are separate Rust statics initialized null/0. `tzset(); tzname[0]` is NULL → crash in `strcmp`/`printf("%s")`; offset/daylight wrong. Fix: register symbols as addresses of glibc's actual globals (resolve via `dlsym`) or copy glibc values in `tzset()`.
- **Path rewriting dead code, leaks per call, `set_rules` cannot replace rules** (`path_rewrite.rs:11-21, 26-48, 53-71`): `set_rules` called in `client/src/main.rs:193` to redirect `/data/data/com.mojang.minecraftpe`, but no libc-shim path wrapper calls `rewrite_path`/`rewrite_path_inplace` (no caller of `shim_internal_rewrite_path`); rules have no effect on `open`/`stat`/`access`/`fopen`. If wired, `rewrite_path` leaks fresh `Vec` per call; `set_rules`/`clear_rules` use `OnceLock::set` so second call silently does nothing (contrary to "replaces existing"); `rewrite_path_inplace` creates `&mut [u8]` over buffer while `slice` still aliases it and is read after writes (Rust aliasing UB).
- **`pthread_cleanup_push/pop` no-ops** (`pthreads.rs:730-734`): `__pthread_cleanup_pop(c, execute)` must run registered routine if `execute != 0` (and cancellation/`pthread_exit` unwind list); both do nothing. `pthread_cleanup_push(unlock, &m); ...; pthread_cleanup_pop(1);` never unlocks on normal path → deadlock; cancellation/exit leaks. Fix: implement cleanup stack (thread-local linked list) at minimum for `pop(1)`; run chain from `pthread_exit`/cancellation if implemented.
- **`accept4` ignores flags** (`socket.rs:12`): calls `libc::accept` dropping flags; `SOCK_NONBLOCK|SOCK_CLOEXEC` returns blocking non-CLOEXEC socket → game non-blocking loop blocks on `recv` and leaks fd. Fix: forward to `libc::accept4` on Linux; on macOS emulate via `fcntl`.
- **Aligned `operator new` ignores alignment** (`stdlib.rs:120-125`): `_ZnwjSt11align_val_t`/`_ZnwmSt11align_val_t` call `libc::malloc` (16-byte guaranteed), ignoring `_align`. C++17 over-aligned type (alignas 32/64 SIMD) gets misaligned pointer; aligned loads/stores fault/corrupt. Also operator new shouldn't return NULL silently (throw `bad_alloc` expected). Fix: `posix_memalign`/`aligned_alloc` with `align.max(align_of::<usize>())`.
- **JNI static fields collide by field name across classes** (`impl_fields.rs:29-45`, `state.rs:143-167`): `GetStaticFieldID` ignores `clazz`; static get/set stores all fields under synthetic address `0x1` keyed by field name only (signature ignored too). Two classes both declaring `INSTANCE`/`TAG`/`lock` alias. Fix: key by `(class_name, field_name, signature)` (or by `fieldID` token), `GetStaticFieldID` creates IDs carrying className/signature.
- **pthread wrapper payload atomics: misaligned `AtomicUsize` and missing Release publication** (`pthreads.rs:21-43`): `payload_addr` puts `AtomicUsize` at `(base + 11) & !7`; bionic `pthread_mutex_t` is 4-byte aligned (`int32_t` array), so object at 4-mod-8 alignment gets payload offset 4 → 4-byte-aligned u64 atomic (UB; can fault on non-x86). `load_payload` uses `Relaxed`, `try_init_payload` CAS uses `Acquire` without `Release`, so lazily-created host mutex/cond/rwlock stores not published to other threads before load. Fix: verify alignment/use relocation-safe side table (or align payload to 8), use `Acquire`/`Release` (or `SeqCst`) consistently.
- **`pthread_rwlock_init` forwards bionic attr (`long`) to glibc and missing pthread attr/sem functions** (`pthreads.rs:655-662, 515-525`): bionic `pthread_rwlockattr_t`/`pthread_mutexattr_t` are `long` (8 B) with bionic-specific encoding; shim treats rwlock attr as `libc::pthread_rwlockattr_t` and forwards directly (glibc reads own `{lockkind, pshared}`). `pthread_mutexattr_init` writes only 4 bytes into 8-byte bionic long (upper uninitialized, shim only reads low 4). Missing symbols: `pthread_rwlockattr_{init,destroy,getpshared,setpshared,setkind_np}`, `pthread_condattr_{getpshared,setpshared}`, `pthread_mutexattr_{getpshared,setpshared}`, `pthread_attr_{set,get}guardsize`, `pthread_mutex_timedlock`, `pthread_exit`, `sem_trywait`, `sem_getvalue`, etc.
- **Unbounded JNI state/string/field-ID leaks; ref semantics stubs** (`impl_strings.rs:5-49, 77-80`, `impl_refs.rs`, `impl_fields.rs:47-53`, `state.rs:27, 65-68`, `impl_object.rs:6-22`): `NewStringUTF`/`NewString` allocate `CString` via into_raw and never free; `GetStringChars` leaks `Vec<jchar>` on every call (`mem::forget`), `ReleaseString*` no-ops; `DeleteLocalRef` no-op and `object_classes` keeps `String` entry for every string/object forever (long sessions with text input/HTTP/events grow memory without bound). `GetFieldID` allocates new `Box<(String,String)>` on every call and never frees. `NewGlobalRef` only pushes to `globals`; `DeleteGlobalRef` removes all duplicates; `GetObjectRefType` returns `JNIGlobalRefType` for every non-null local/string; `NewWeakGlobalRef` not weak; `DeleteLocalRef` doesn't invalidate.
- **`in6addr_loopback` is all zeros and address-family data symbols missing from shim table** (`data.rs:17-21`): initialized `[0u8;16]` (should be `::1`, last byte 1). Neither `in6addr_any`/`in6addr_loopback` in `SHIMMED_SYMBOLS`, so game imports not resolved through shim (only leaked as no_mangle symbols in client binary, where zero `in6addr_loopback` can preempt host libc's). Fix: set last byte 1 and register both.
- **`arc4random_buf`/`getentropy` error/short-read handling** (`misc.rs:166-186`): `arc4random_buf` ignores return of `getrandom`; Linux `getrandom` can short-read or return -1 on `EINTR`, leaving part of buffer uninitialized (crypto token/nonce reuse of stale data). `getentropy(len > 256)` returns -1 without setting `errno = EIO`; `getentropy` loop has dead `if remaining > 256` (len already validated <= 256) and doesn't handle `getrandom` returning 0. Fix: loop until filled, retry EINTR, set errno.
- **macOS `errno` values are host Darwin numbers, not bionic** (`errno.rs:17-35`): returns Darwin `__error()` TLS value to game code compiled with bionic `errno.h`. Many differ (Darwin `EAGAIN=35` vs bionic `11`, `EDEADLK=11` vs 35, `ENOTEMPTY=66` vs 39). Fix: translate host ↔ bionic at shim boundary on macOS.

## Client (startup / JNI / services / platform)
- **HTTP response body read errors reported as empty successful response** (`jni/http_client.rs:607`): `response.bytes().unwrap_or_default().to_vec()` swallows mid-stream errors (reset after headers, truncated chunked body, decompress fail); worker still calls `write_call_response_body` + `OnRequestCompleted` with 2xx and truncated/empty body. Fix: match, on Err call `call_request_failed_direct` instead of `OnRequestCompleted`.
- **HTTP request body read function errors silently send truncated bodies** (`jni/http_client.rs:85-104`): read loop `if hr != 0 || written == 0 { break; }` then `body.truncate(offset)`; failing/partial read yields short body while `Content-Length` recomputed to truncated length. Fix: treat `hr != 0`/early `written == 0` as error via `OnRequestFailed`; log HRESULT.
- **`MainActivity.getFileDataBytes`** already critical/high.
- **`xal_browser.rs` hardening** (`118-125, 110-156, 165-221`): script body interpolates `capture.display()` into shell `printf` unescaped — path with `"`, `$`, backticks, `\` breaks/injects script; blocks game thread up to 600s spawning `xdg-open` without checking exists; installs `.desktop` handler and runs `xdg-mime`/`update-desktop-database` on every sign-in attempt (acceptable for CLI-only flow but noted).
- **`mod_api.rs` `mc_mod_vlog` wrong ABI** — details under H-C20.
- **`main_activity.rs` `request_integrity_token`** (`686-688`): passes a `jobject` as `jclass` to `GetMethodID` (`get_mid(env, uuid, "toString", ...)` with UUID instance instead of class). Works only because libjnivm's `GetMethodID` ignores unknown class names and does global `(name,sig)` search — where `Locale.to_string` and `UUID.to_string` collide lexicographically. Fix: find `java/util/UUID` via `FindClass` and pass class handle (`create_uuid` can simply return string via `uuid_toString`).
- **`getPlatformDpi`/`getPixelsPerMillimeter` ignore settings scale** — H-C11.
- **`get_used_memory` reads total virtual size, not resident, assumes 4 KiB pages** (`main_activity.rs:212-217`): `/proc/self/statm` first token is total program size; used memory is second (resident) field. Hardcoded `* 4096` wrong on 16K/64K-page hosts. Fix: field 2 × `sysconf(_SC_PAGESIZE)`.
- **`storage_dir()` caches `/tmp` permanently if queried before `jnivm_set_storage_dir`** (`main_activity.rs:60-70`; setter ordering `jni_support.rs:403-424`): `init_functions()` (DT_INIT/INIT_ARRAY constructors) run before `jnivm_set_storage_dir` at `:413`; if constructor/JNI init calls `getFilesDir`/`getExternalStoragePath`, `OnceLock` caches `"/tmp"` or `""` forever. Also `jnivm_get_storage_dir` (`jnivm_globals.rs:32-36`) returns pointer after releasing mutex, dangling if setter called again. Fix: set storage dir/stbi pointers before constructors; don't cache in `OnceLock`, read under lock/clone.
- **`share_file` no-op; `launch_uri`/`share` leak zombie children; clipboard bypasses GLFW backend** (`main_activity.rs:602-604, 575-600, 434-440`): old C++ copied file via picker; `Command::spawn` without `wait`/reap leaves zombies; `eglutSetClipboardText` instead of backend-aware `mc_set_clipboard_text` (on Linux `--window-backend=glfw`, clipboard writes go to eglut/X11 with null display). Fix: implement copy/picker, double-fork/reaper, route via `crate::game_window::mc_set_clipboard_text`.
- **`send_uri` host parsing differs from C++ for `:`, `?`, `#` and malformed `%`** (`jni_support.rs:805-815`, `url_decode` `790-803`): `rest.split('/').next()` includes `:port`, `?query`, `#fragment` in host (C++ regex excluded `[\/?#:]`; old `find("minecraft://")` not just prefix). `url_decode` consumes 1–2 chars after trailing/invalid `%` as NUL digits instead of forwarding; byte→char mapping gives Latin-1 mojibake for UTF-8 percent escapes. Fix: parse host up to `/?#:`, decode percent bytes into `Vec<u8>` then `from_utf8_lossy`, keep malformed `%` literal.
- **`MainActivity.nativeSetIntegrityTokenErrorMessage` never provided** (`main_activity.rs:862-1197`; `docs/PORT_XAL_LOGIN.md:106`): DEX lists PUBLIC NATIVE on `MainActivity`, not exported by game; docs list as launcher-provided login native; no Rust function exported/registered. Other stale registrations (`WebView.urlOperationSucceeded`, `Interop.invokeMSA`, `nativeInitializeXboxLive`/`nativeinitializeLibHttpClient`) documented non-existent in 26.x but harmless. Fix: implement/register if 26.x flows call it; clean stale entries.
- **`main_activity.rs` aliasing/reentrancy on `TextInputHandler`** (`38-54`; `text_input_handler.rs:59-71, 143-150`): `handler_mut()`/`handler_ref()` return `&'static mut`/`&'static` from raw pointer; `notify_text` invokes `jni_support_on_set_textbox_text` while `TextInputHandler::on_text_input` holds `&mut self`; any re-entrant game call into `setCaretPosition`/`updateTextboxText` creates second `&mut` (UB). Fix: store handler behind `Mutex`/`RefCell`, copy data, drop borrow, then invoke.
- **`rust_bridge.rs` unchecked FFI helpers** (`shahasher_add_bytes_rust:1547-1571` null data+len 0 `from_raw_parts` UB, null ctx; `file_util_read_file_rust:1683-1705` success path derefs `out_len` without null check; `securerandom_generate_bytes_rust:1603-1620` `bytes as usize` on negative, null `out_len`; `base64_encode_rust:1652-1663` null for empty input instead of `""`; `arrays_copy_of_range_rust` no null `out_len`/input checks; `hook_cxa_throw:39-42` reads `thrown+0x10` as `*const char` for any mangled name containing `"Exception"`/`"Error"`; `LOGGED_CXA_THROW` check/add racy).
- **`shahasher_add_bytes_rust` etc.** included above.
- **`HttpClientRequest.createClientRequest()` never initializes request state** (`http_client.rs:328-368` line 367): calls `NewObject(env, cls, init_mid)`, which is `jni_NewObject` — allocates/tags but **does not call `invoke_init`** (only `NewObjectV`/`NewObjectA` do). Returned request object has no `REQUEST_STATES` entry; subsequent `setHttpUrl`/`setHttpMethodAndBody`/`setHttpHeader`/`doRequestAsync` silently do nothing and request never sent. (Dead in 26.x: DEX no longer declares `createClientRequest`; latent for older layouts.) Fix: use `NewObjectA`/`NewObjectV` or insert state explicitly.
- **Unknown HTTP methods silently become GET** (`http_client.rs:546-555`): `_ => reqwest::Method::GET` maps `OPTIONS`/`TRACE`/typo'd/garbage method to GET. Fix: `Method::from_bytes`, on parse failure fail request via `OnRequestFailed`.
- **Debug artifact writes network content to `/tmp/opencode`** (`http_client.rs:608-610`): every `gatherings-secondary` `discovery/blob` response body written to `/tmp/opencode/gatherings_blob.json` (world-writable, follows symlinks), unconditionally in production builds. Fix: remove or gate behind env var and write under user cache dir with safe permissions.
- **HTTP resource/edge cases** (`http_client.rs:450` headers accumulate across `doRequestAsync` calls; `:607` `response.bytes()` unbounded body no size cap; `:560-562` `Content-Length: 0` forced for empty-body POST/PUT/PATCH even if streaming read function exists but `body_length == 0`; `:252-281` `call_void_method`/`create_response_object` never `DeleteLocalRef`, `GetMethodID` on missing method allocates permanent `method_tokens` entry each call; `:630` `create_response_object(..., Vec::new(), ...)` always stores empty body so `getResponseBodyBytesVoid` `:831-850` no-op, and if body stored there written **twice** at `:629` and void getter).
- **Store stubs diverge from deleted C++ parity** (`jni/store.rs:71-89` vs `git show 6ec2cfa7^:crates/client/src/store_stub.cpp`): `getExtraLicenseData` returns null (C++ non-null ExtraLicenseResponseData); `getProductSkuPrefix`/`getRealmsSkuPrefix` return null (matches C++ `{}`); `queryProducts`/`purchase`/`queryPurchases` fully empty — never invoke `NativeStoreListener.onQueryProductsSuccess`/`onPurchaseFailed`/`onQueryPurchasesSuccess`; game store UI/flow waits forever instead of C++ synthetic products/"Hi" purchase failure/empty purchases. Fix: port listener callbacks and return real extra-license object if future title breaks null handling.
- **`libjnivm-sys` over-reads `jvalue` arrays + object/string/array leaks** (`read_args.rs:39-52`; call sites `websocket.rs:205,241,250,323,414`, `http_client.rs:636,689`, `store.rs:222`, `xbox_live.rs:400-409`, `class_stubs.rs:420`...): `read_jvalue_args` always reads 4 `jvalue` entries regardless of actual arg count; every callback with 0–3 args reads stack memory past end of literal array (or dangling aligned pointer for `[jvalue; 0]`) — UB and direct source of garbage `onFailure(int)` in H-C17. `jni_NewStringUTF`/`NewByteArray`/`NewObject` allocate `CString`/`Box`es VM never frees (`DeleteLocalRef` no-op), so every WebSocket message/HTTP response/header leaks permanently in `object_classes`/`object_fields`/heap.
- **Minor leaks/edge cases in JNI classes:** `class_stubs.rs:296-304` `ShaHasher_init` overwrites existing ctx (leak) if `<init>` called twice; `ShaHasher` never `SignHash`ed leaks `Sha256Ctx`. All `new_jstring` helpers (`http_client.rs:205`, `websocket.rs:44`, `class_stubs.rs:34`, `xbox_live.rs:22`, `store.rs:24`) use `CString::new(s).unwrap_or_default()`: interior NUL silently becomes `""`. `xbox_live.rs:381-417` `ticket_callback_impl`/`auth_flow_callback_impl` call `CallStaticVoidMethodA` on `Interop.ticket_callback`/`auth_flow_callback`, not registered natives and absent in 26.x DEX → silently dropped (dead code in 26.x; old `invokeMSA`/`invokeAuthFlow`/`initCLL`/`logCLL` exports not registered either).
- **Out-of-area note:** `crates/client/src/jnivm_class_wrappers.rs:30-115` casts any `jobject` to `FileObject` (4096-byte `path`). Per `docs/STORAGE_BUG.md` game creates `java.io.File` via JNI `NewObject(File, <init>(String), path)`, but `jni_NewObject` allocates 1 byte (`Box::new(1u8)`) and no File `<init>` registered, so `File_get*Space`/`getPath` read up to 4096 bytes past a 1-byte heap allocation (garbage path). `class_stubs.rs:239-251` `make_file_from_storage` is correctly sized; constructor path is problem.

## Client platform / windowing (additional medium/low)
- **Low — colormap leak / stale state** (`eglut/window.rs`; `compat.rs:84` creates colormap only in local `_cmap`; `XDestroyWindow`/`eglutDestroyWindow` never frees; destroy leaves `STATE.current_xwin`/`egl_dpy` pointing at dead ids; `eglutFini` doesn't clear `egl_dpy`; `eglutGetWindowSize/Pos` leave out params untouched when no window exists (`window.rs:267-278`, `mouse.rs:130-134`) → FFI callers with uninitialized locals get garbage).
- **Low — WM class unused** (`eglut/compat.rs`): `eglutInitX11ClassInstanceName/ClassName` store CStrings never used to set `XClassHint`; `WM_CLASS` unset; taskbar/WM matching broken.
- **Low — panics on bad gamepad ids** (`window_callbacks.rs:770-772, 808-810`): `on_gamepad_button`/`on_gamepad_axis` `panic!("bad button/axis id")`; unreachable via Rust mapping parser today but `#[no_mangle] extern "C"` entry points; future/FFI out-of-range aborts. Return/log instead.
- **Low — unchecked `FD_SET`** (`gamepad/joystick.rs:373-389`): `libc::FD_SET(self.udev_monitor_fd, &mut fds)` without verifying `0 <= fd < FD_SETSIZE`; if `udev_monitor_new_from_netlink`/`get_fd` failed (-1) or fd ≥ 1024 writes OOB on stack. `udev_monitor_new_from_netlink` null not checked before `udev_monitor_filter_add_match_subsystem_devtype`.
- **Low — non-idempotent `ALooper_prepare`** (`fake_looper.rs:230-232`): second call on same thread panics ("Looper already prepared"); Android contract returns existing looper; old C++ also threw but panic across `extern "C"` aborts.
- **Low — Up/Down treated as Left** (`text_input_handler.rs:222-233`): match arm `37..=40` covers LEFT/UP/RIGHT/DOWN; `is_right == false` for UP/DOWN so Up/Down moves caret left (original C++ ignored UP/DOWN).
- **Low — horizontal scroll ignored on macOS** (`window_callbacks.rs:532-555`): original C++ under `__APPLE__` used `(dx + dy)`, port uses `dy` only; trackpad horizontal scroll does nothing.
- **Low — XIM never initialized** (`eglut/event.rs:185-192`): `X11_IC` never created (`state.rs:113` null, no `XCreateIC`/`XOpenIM`), `Xutf8LookupString` dead code; non-ASCII/IME input through XIM cannot work, and `XLookupString` returns Latin-1 bytes rejected as invalid UTF-8 by `text_handler_on_text_input` (CStr::to_str Err → char silently dropped).
- **Low — text_input_handler behavior regressions** (`173-199`): `on_text_input` returns from no-op Backspace/position-0 cases without early-returning, still firing `notify_text`/`notify_caret`; `on_key_pressed` early-returns on Ctrl before updating `shift_pressed`/`alt_pressed` (original updated them first).
- **Low — focus gating** (`gamepad/window.rs:178-192`): `GamepadWindowManager::update()` skips polling while `focused == false`, and `focused` starts `false` (only set by `FocusIn`); under WM that doesn't deliver `FocusIn` (or starts unfocused), gamepads never poll/hotplug. Button/axis events dropped while unfocused and no release synthesized on focus loss → held buttons stick in game.
- **Low — disconnect doesn't release inputs** (`window_callbacks.rs:712-722`): removing gamepad from map doesn't send key-up/axis-zero for buttons still `true`, leaving game seeing stuck button on unplug.
- **Low — `eglutGetMousePointerVisibility`** (`eglut/mouse.rs:71-78`): always returns `POINTER_VISIBLE` regardless of hidden state (part of H-P5).
- **Low — `eglutDestroyWindow`/`eglutFini`** details above.

## Client services / fakes (additional medium/low)
- **Click timestamp vectors grow forever when keystroke HUD not visible** (`imgui_ui/mod.rs:120-124, 802-805, 840-841`): `record_mouse_button` pushes into `LMB_CLICKS`/`RMB_CLICKS` on every press, but `recent_clicks` (prunes older than 1s) only called inside `draw_keystroke_hud` after `hud_visible` early return. Hours of clicking grows `Vec<u64>` unboundedly. Fix: prune in `record_mouse_button` (cap length/pop old entries) or always trim in `draw_frame`.
- **Asset manager accepts path traversal and dereferences null manager** (`fake_assetmanager.rs:112-116, 175-179`): only `name.starts_with('/')` rejected; names like `../../secret` resolve outside `root_dir`. `(*amgr).root_dir` deref with no null check in `AAssetManager_open` and `openDir`. Fix: reject `..` components, return null if `amgr.is_null()`.
- **Empty existing assets reported as missing** (`fake_assetmanager.rs:139-142` + cache check `118-125`): `AAssetManager_open` returns null for zero-length file (`Ok(c) if !c.is_empty()`), whereas Android returns valid `AAsset` length 0. Fix: allow empty `Vec` (`AssetData::Vec(Vec::new())`; mmap can't map 0 length).
- **HUD position sharing with upstream settings misinterpreted** (`settings.rs:296-318`): launcher stores viewport fractions ×10000, but loads existing `fps_hud_x`/`keystroke_hud_x` from shared `mcpelauncher-client-settings.txt` as fractions. Files written by mcpelauncher-manifest contain absolute pixels (e.g. `150`), becoming `fx = 150` (15000%). Fix: version setting/distinguish format or interpret values > 1 as pixels converted using viewport size at draw time.
- **Minor FFI robustness / GL state issues:** `fake_assetmanager.rs:205-254` `AAsset_read`/`seek64`/`getLength*`/`getBuffer` don't null-check asset pointer (null → UB). `imgui_ui/gles2.rs:187-199` `upload_font_texture` leaves `GL_UNPACK_ALIGNMENT=1` and active texture/binding changed (no save/restore); `render` never disables ImGui's enabled vertex attrib arrays, leaving persistent GL state for game to inherit. `imgui_ui/mod.rs:245-251` when no TTF found, `FontSource::default_font()` ignores requested pixel size, so four "scaled" fonts built at default size while `font_sizes` reports 15/18/24/36 (HUD sizing/centering wrong without Mojangles assets).
- **Logger / file picker / imgui findings** listed as H-SV4..H-SV14.

## Support crates (additional medium/low)
- **`hook.rs` mangled-name overflow** (`corelib/src/hook.rs:28-32`): `translate_constructor_name` accumulates identifier length digits into `i64` and does `s += len as usize` without overflow checks; malformed mangled name with >19-digit length panics debug / wraps release (can loop).
- **`minecraft_utils.rs` `core_minecraft_utils_get_libc_symbols`** (`337-364`): `Box::leak`s new `CString` for every symbol on every call (~600 strings/call if called repeatedly) despite comment claiming reuse.
- **`cll-telemetry/src/task.rs:39-60`:** `terminate()` uses `notify_waiters()`; races `stopping` check before `run_loop` registers `notified()`, wakeup lost → loop waits full `delay` before observing stop (same Notify pattern as H-SP10). `run_loop_sync` using `Handle::current().block_on` panics if called inside runtime thread.
- **`cll-telemetry/src/compressor.rs:8-19` vs `docs/PORT_CLL_TELEMETRY.md`:** uses raw `DeflateEncoder`/`DeflateDecoder` while port doc says gzip; verify against deleted `event_compressor.cpp` — if endpoint expects gzip/zlib framing produces invalid compressed payloads. No `Content-Encoding` header set in `uploader.rs`.
- **`simple-ipc/src/server.rs:163-166`:** `Server::bind` unconditionally `remove_file(path)` — if wrong path/config points at existing regular file it deletes it.
- **`daemon-utils/src/client.rs:21-33`:** `LaunchableServiceClient` keeps dead `Client` after connection error and never attempts reconnect on subsequent `call`; `xbox_auth` works around by constructing new client each time, but other callers fail permanently after daemon restart.
- **`corelib/src/minecraft_utils.rs:554-570`:** `mc_mod_load_library` returns void (doesn't propagate `linker_load_library_rust` result); `mc_mod_relocate` accepts null `name` and passes to `relocate` (may register null symbol key).
- **`apkinfo/src/lib.rs:32`:** `typed_value().data as i32` truncates unsigned version codes > `i32::MAX`; current Android/ChromeOS values fit, but use `i64`/`u32` if future codes cross boundary.

## Linker core (medium/low)
- **`namespaces::is_accessible_soinfo` logic inverted / ignores parents** (`namespaces.rs:94-107`; latent): `!si.parents.iter().any(|_parent_idx| true)` is just `si.parents.is_empty()`; never checks whether any parent belongs to this namespace; returns `true` for any soinfo with no parents even in isolated namespace — isolation bypassed for all loaded libraries. Fix: implement intended namespace/parent check, deny isolated namespaces unless primary/secondary membership or linked namespace grants access.
- **`remove_link_map_from_debug_map` leaves `r_debug.r_map` dangling when removing head** (`gdb_support.rs:85-98`; latent): when `map->l_prev` null, only updates `l_next->l_prev`; never sets `r_debug.r_map = map->l_next`; removing first map leaves `r_debug.r_map` pointing at removed (possibly freed) `LinkMap`; `l_prev`/`l_next` of removed node not cleared. Fix: if `(*map).l_prev.is_null()`, set `r_debug.r_map = (*map).l_next` under `with_r_debug_mut`; clear node links.
- **`unload_library` drops bookkeeping without finalizers/unmap and leaves stale global symbols** (`lib.rs:705-718`): never calls `call_fini_functions`, never unregisters TLS (`tls::unregister_soinfo_tls`), never `munmap`s segments (permanent leak), never removes library's exports from `global_symbols`. Stale entries keep resolving to old mapping and can shadow later reload of same soname. Never runs `notify_gdb_of_unload`. Fix: purge `global_symbols` entries, run fini on last ref, unmap/unregister TLS when unreferenced (or document deliberate no-unload and make `dlclose` a no-op returning success).
- **`block_allocator` struct size mismatch and unsafe double-free (dead code)** (`block_allocator.rs:7-11, 110-137, 62-88`): `Page` is `next: *mut Page` (8 B) + `bytes: [u8; ALLOCATE_SIZE - 16]` total `ALLOCATE_SIZE - 8`, but `create_new_page` counts `bytes_len = ALLOCATE_SIZE - size_of::<*mut Page>() = ALLOCATE_SIZE - 8` bytes starting at `bytes` (offset 8), 8 bytes past declared `bytes` array; last block can write past typed `Page` object inside mmap (UB by Rust provenance/Miri even though mmap is `ALLOCATE_SIZE`). `free` doesn't detect double frees: freeing same block twice links into cycle and `allocated -= 1` panics debug/wraps release, after which `purge` unmaps in-use pages. Only used in tests/not referenced outside itself (latent). Fix: `bytes` length `ALLOCATE_SIZE - size_of::<*mut Page>()` (keep Page size ≤ mmap), track allocated blocks to reject double frees, implement Drop/unmap.
- **Assorted smaller FFI/helper issues** (`lib.rs` exported C entry points `linker_load_library_rust`, `linker_rust_add_search_path`, `linker_rust_find_library`, `linker_rust_find_handle_by_name`, `linker_rust_find_symbol_index_by_name`, `linker_rust_call_init_functions`, `linker_rust_dlopen_ext` (`filename` at 962), etc. call `CStr::from_ptr` without null checks — NULL is UB instead of error; `linker_rust_dlopen` and `mcpelauncher_dispatch_*` check null; rest don't).
- **`symbols`/`properties`/`linker_main`/`linker_config` minor:** listed under Linker medium above; `linker_main` solist handles 1/2 collide with real handles but no callers outside tests.

## Client JNI classes (additional items ranked Medium/Low by agent)
- **`MainActivity.nativeSetIntegrityTokenErrorMessage`** — see Medium client.
- **`xal_browser` hardening** — see Medium client.
- **`request_integrity_token` class pointer** — see Medium client.
- **Store stubs** — see Medium client.
- **`libjnivm-sys` over-reads jvalues + leaks** — see Medium client.
- **Minor leaks/edge cases** — see Medium client.

---

# CHECKED AND FOUND SOUND

## Linker core
- `properties.rs`: locking, bool/int/uint parsing, empty-value semantics consistent.
- `linker_stubs.rs`: mutex/`DlErrorRestorer` save/restore logic and `OnceLock` args sound (apart from size mismatch).
- `linker_main.rs`: solist/preload/LD path helpers internally consistent; `solist_init` hardcodes handles 1/2 colliding with real linker handles, but no callers outside tests.
- `linker_config.rs`: tokenization/section matching/smoke behaviour matches tests except `+=`-in-value edge; path expansion safe for normal inputs.
- `symbol.rs`: GNU bloom-filter bit math (`bit`, `bit2`, bloom word index) and GNU hash/chain matching `(chain_val | 1) == (h | 1)` match ELF spec; `find_symbol`/`find_symbol_index` handle valid-ELF case correctly apart from SysV termination bug and missing bounds checks.
- `loader.rs`: for well-formed ELF64 little-endian binaries, PT_LOAD file mmap page alignment, writable-tail zeroing, bss anonymous tail mapping, RELRO/base/size/tls/soname/init-array field computation, `phdr_flags_to_prot` correct.
- `lib.rs`: `dladdr`/`linker_rust_dladdr` address-range matching, `linker_rust_get_library_dynamic`, `linker_rust_get_string` bounds check, `register_global_exports` skipping `SHN_UNDEF`/TLS weakly-bound symbols, `HOST_SYSTEM_LIBS` host fallback in `resolve_symbol`, `linker_rust_dlopen_fmod`'s snapshot/restore of `dl*` symbols correct for normal inputs.
- `libdl.rs`: `android_get_LD_LIBRARY_PATH_impl` buffer sizing/NUL termination correct for non-null buffers; `set_dladdr_name` pointer stays valid across `CString` move into TLS (heap buffer stable) until next `dladdr` call, as documented.
- `block_allocator.rs`: free-list splitting/merging algorithmically correct for non-double-free usage (despite size/UB issues above).
- `soinfo.rs` init/fini helpers, `tls.rs` module registration IDs, `reloc.rs` relocation type dispatch for supported x86_64/AArch64 types consistent with loader's fields.

## Linker ELF/reloc
- `cfi.rs`: `K_SHADOW_SIZE`/`mem_to_shadow_offset` arithmetic and max-address end offset fit exactly in 2 GiB mapping (for < 2^48 addresses); `align_up` constants; `ShadowWrite` copy-on-drop length/pointer math consistent; `add`'s `sv_begin` `(begin + K_SHADOW_ALIGN - cfi_check) >> 12` cannot underflow after `max(begin, cfi_check)` + align-down because `cfi_check - begin < K_SHADOW_ALIGN`; `K_CFI_CHECK_ALIGN` check happens in `add_library` before `add`.
- `reloc.rs`: `Rela`/`Rel` layout sizes/field offsets match ELF64; `RELATIVE` addend sign-extension via `wrapping_add(r_addend as u64)` correct; PC32 `S+A-P` math in `apply_rela` correct; symbol lookup caching distinguishes `None` (uncomputed) from `Some(None)` (unresolved); `is_weak_sym`'s `st_info >> 4 == STB_WEAK` extraction correct (given valid bounds).
- `reloc_iter.rs`: SLEB128 sign-extension formula for ≤10-byte encodings correct; cumulative offset/addend semantics and flag dispatch match Android packed-relocation format for well-formed streams; early-return callback semantics correct.
- `soinfo.rs`: flag helpers, `can_unload` logic, `remove_all_links`, `set_dt_flags_1` flag tests match bionic; `call_fini_functions` reverse-order iteration of `fini_array` and null/usize::MAX filtering correct (apart from early-return bug); `decrement_ref_count` saturation safe.
- `tls.rs`: `get_tls_module` guards `module_id == 0` before subtracting; unknown/large ids return `None`; registration/unregistration tests cover reuse and double-unregister; mutex usage sound.
- `phdr.rs`: `phdr_table_get_load_size` handles no-`PT_LOAD` (returns 0, caller rejects); `verify_elf_header` checks magic/class/endianness/type/version/machine/`e_shentsize`/`e_shstrndx`; `read_program_headers` bounds `e_phnum` and uses `check_file_range`; `find_phdr`'s `check_phdr` requires loaded PHDR range within a file-backed `PT_LOAD`; `reserve_aligned`'s `first`/`_last` arithmetic non-underflowing for valid non-overflowing `size`, leading/trailing `munmap` lengths page-aligned for page-aligned `load_size`.

## libc-shim / libjnivm-sys
- All 608 entries in `SHIMMED_SYMBOLS` have exactly one arm in `get_symbol_ptr`, no duplicates, no null pointers; integration test covers basic fill.
- `libc::strerror_r`: Rust libc maps to `__xpg_strerror_r`, so shim's POSIX `int` return forwarding correct (verified via `nm`/objdump on test binary).
- `printf`/`sprintf`/`snprintf`/`scanf`/`sscanf`/`__snprintf_chk` variadic entry points: `c_variadic` shims and `VaList` pointer convention match SysV x86_64 `va_list` (pointer to `__va_list_tag`); `vfprintf`/`vsscanf`/`vswprintf` forwarding correct.
- `sysconf` bionic constant mapping matches AOSP `bits/sysconf.h` for all mapped values (`_SC_PAGESIZE`/`_SC_PAGE_SIZE` offsets 0x27/0x28, processors 0x60/0x61, etc.); only obsolete/unimplemented values return -1.
- pthread static initializer constants: `PTHREAD_MUTEX_INITIALIZER` (0), recursive 0x4000, errorcheck 0x8000, `PTHREAD_COND_INITIALIZER_MONOTONIC_NP` bit 1, `PTHREAD_ONCE_INIT` 0, and bionic pthread object sizes (mutex 40, cond 48, rwlock 56, pthread_t/attr 56) match AOSP.
- `stat` conversion on x86_64: `bionic_stat` layout matches x86_64 asm-generic/kernel layout also used by bionic/glibc; aarch64 variant separately defined; `stat64`/`fstat64`/`lstat64` alias correctly.
- `mmap`/`munmap`/`mprotect`/`madvise`/`msync`/`mlock`/`munlock`: direct pass-throughs with correct 64-bit `off_t`; macOS `mremap` emulation reasonable.
- String/memory/ctype tables: `strlcpy`, `strsep`, `memccpy`, `bcmp`, `ffs`, `strnlen`, symbol/table offsets for `_ctype_`/`_tolower_tab_`/`_toupper_tab_` correct; `_ctype_` pointer-variable indirection matches comment.
- `errno` TLS on Linux: `__errno`/`__set_errno` point to calling thread's TLS errno and Linux x86_64 bionic errno values match glibc; copied errno assignments in `close`/`read`/`write` redundant but harmless.
- `socket` structs: `sockaddr*`/`socklen_t`, `hostent`, `if_nameindex`, `in_addr` pass-through layouts match on x86_64; `bionic_addrinfo` field order (canonname before addr) and deep copy/free correct; `getnameinfo` buffer length types correct apart from flags/error translation.
- JNI vtable layout: `JNINativeInterface` reserved slots and function order through `GetObjectRefType`, `JavaVMInterface` order match JNI spec; method/field ID tokenization and deterministic class lookup internally consistent.
- JNI string lengths/chars: `GetStringLength` correctly reports UTF-16 code-unit length; `GetStringChars` returns valid UTF-16 data (modulo leak); null checks present in most string/array getters.
- Test suite: `crates/libc-shim/tests/integration_test.rs` passes conceptually against symbol table and basic syscalls; no test covers ABI/layout mismatches above.

## Client startup/bridge
- `minecraft_load.rs` hook-name lifetime (CString heap buffers stable through Vec reallocation; consumed within `load_minecraft`; `mc_finalize_load` doesn't retain pointers), preinit callback locking outside table lock, `__cxa_throw` interposer/destination signature.
- Native symbol resolution: `build.rs` exports `Java_*` dynamic symbols, low-handle check matches `mcpelauncher_linker_resolve_rust_handle`, registration tables signatures match Rust functions (except `getFileDataBytes` above).
- `libjnivm-sys` `GetStaticMethodID` aliases `GetMethodID`, so static controller call resolves; `GameActivityCallbacks`/`GameActivity` field order matches gamesdk headers as far as present fields used.
- `ecdsa_impl`: p256 prehash signing, byte-array release paths (except early returns on failure leak), hex key load bounds (`len == 64` → chunks of 2 safe), persistent key store; `uuid`/`locale` object layouts (both single CString) safe despite global method resolution.
- `jnivm_class_wrappers.rs`: `FileObject` 4096-byte path always NUL-terminated; only leak-level issues (`Box` objects for `PackageInfo`/`PackageManager`) and `getAbsolutePath` falling back to relative path.
- `core_patches.rs`: `HANDLE_ONCE` stable handle, callback registry snapshot avoids lock-held callback deadlock, vtable replacement null-terminated scan.
- `cll_telemetry.rs`: `OnceLock` init race handling, poisoned-lock recovery in `log` (but see blocking issue).
- `xbox_auth.rs`: runtime `OnceLock` and 10 s daemon socket wait.
- `jnivm_set_storage_dir` copies its input.
- Startup ordering of libc/stub/core libs/android hooks/FakeEGL/load_minecraft/JNI VM/native registration otherwise consistent with documented flow.

## Client JNI classes
- HTTP descriptors vs 1.26.20 DEX: `HttpClientRequest` `setHttpUrl`, `setHttpMethodAndBody(String,J,String,J)V`, `setHttpHeader`, `doRequestAsync(J)V`; `HttpClientResponse` `getNumHeaders`, `getHeaderNameAtIndex`, `getHeaderValueAtIndex`, `getResponseBodyBytes()V` (void is only DEX form; extra `()[B` registration harmless), `getResponseCode` — all match.
- libHttpClient native ABIs: `HCHttpCallRequestGetRequestBodyReadFunction`/read-fn, `HCHttpCallResponseGetResponseBodyWriteFunction`/write-fn, `HCHttpCallResponseGetResponseBodyBytesSize` signatures match libHttpClient function-pointer types. `OnRequestFailed` 7-arg call in `call_request_failed_direct` matches disassembly (isNoNetwork bool read from 7th stack slot; self not dereferenced so passing NULL safe). `OnRequestCompleted(J, HttpClientResponse)V` matches direct-call ABI.
- HTTP response header index bounds: negative/out-of-range index yields `None` → `""` (no panic). `OnRequestCompleted` jvalue array fully initialized (2 × 8-byte union writes) apart from `read_jvalue_args` over-read note.
- WebSocket handshake: url + `addHeader` + `Sec-WebSocket-Protocol` snapshot before handshake, header name/value validation via tungstenite `HeaderName`/`HeaderValue` (invalid skipped, not panicking); TLS (`wss`) compiled in (`tungstenite 0.21` with `rustls-tls-webpki-roots`); `onOpen`/`onMessage`/`onClose` callbacks fire in right order. Tungstenite 0.21 auto-queues/flushes Pong replies on next `read()` (`protocol/mod.rs:188-190, 395-401`), so ignoring `Message::Ping` fine.
- Tungstenite Ping/Close: `connect()` error paths all call `onFailure` (other than missing `(I)` arg).
- Store descriptors vs DEX: all `Store`, `StoreFactory`, `NativeStoreListener.<init>(J)V`, `ExtraLicenseResponseData`, `NotificationListenerService` signatures match; `create_store`'s `AllocObject` + `onStoreInitialized(JZ)` call matches game native disassembly (ecx=bool, rdx=listener ptr; handler doesn't deref jobject self); `NativeStoreListener_init` tolerates VM's extra i64 arg slots; `get_listener_native_ptr` reads same `mStoreListener:J` field `NativeStoreListener_init` writes.
- FMOD/audio descriptors (other than `write`): `FMOD.checkInit/supportsAAudio/supportsLowLatency/getAssetManager/getDevices/getDeviceName` match DEX; `AudioDevice.init(IIII)Z` and `close()V` match DEX/libfmod; `AudioDevice.write` byte-array path bounds-checks both length and array length; `GetByteArrayElements`/`Release*ArrayElements` paired correctly; cpal fallback config logic and buffer cap (drain oldest) sound; `rust_audio_*` AAudio bridge (`fake_audio.rs`) consistent.
- ShaHasher/SecureRandom/Base64/Arrays/Signature class names & descriptors match DEX; `new_jbyte_array`/`read_jbyte_array` use `Vec<jbyte>` consistently with `libjnivm-sys` `impl_arrays.rs` representation; `take_boxed_bytes`/`shahasher_*_rust` boxed-slice ownership matches (all producers return `Vec::into_boxed_slice`); `Sha256Ctx` init/update/finalize buffer-boundary math correct.
- `xbox_live.rs` XAL helpers: `DeviceInfo.GetOsVersion/GetDeviceId`, `Storage.getStoragePath`, `XalInitTelemetry.initOneDS`, `LocalStorage.getPath` match DEX (observed startup log comes from `LocalStorage.getPath` → `Interop_getLocalStoragePath` delegation, why lowercase registration was thought to work); `getLocale` matches DEX.
- `xal_browser.rs`: `BrowserLaunchActivity.showUrl` registered in `xal_browser::register` *after* `class_stubs::register_all` (`jni_support.rs:160-166`), so correctly overrides stub; 8-arg signature matches DEX; 4-GP-register a1..a4 layout matches VM `CallStaticVoidMethod` trampoline (J, Context, startUrl, endUrl); `urlOperationSucceeded(JLjava/lang/String;ZLjava/lang/String;)V` ABI matches DEX and game native; `sanitize_xal_store` quarantining logic and don't-touch-live-store rule coherent.
- `mod_api.rs`: x86_64 `#[naked]` trampoline (`sub rsp,8; mov rdx,[rsp+8]; call; add rsp,8; ret`) correctly captures caller return address with 16-byte stack alignment; aarch64 tail-call variant correct; `GoogleCredentials`/callback pointer types and `CString` lifetimes during `onsuccess`/`onfailure` valid; `mc_mod_log` variadic pattern matches working `__android_log_print` pattern and `libc_shim::stdio::vsnprintf` expects pointer-to-`__va_list_tag`.
- `mod_menu.rs`: click/slider/text-input/close callbacks deferred until after registry guard dropped (`render_mod_windows:85-145`, `render_mod_menus:28-33`); corelib deep-copies entries/controls at registration, caps depth (8)/control count (256), tests cover upsert/close/reject paths. Only `selected` callback violates lock discipline.
- `libjnivm-sys` relied-upon behavior: `GetObjectClass`/`GetMethodID`/`Call*MethodA` dispatch, `NewObjectV/A` invoking registered `<init>` natives, `GetByteArrayElements` returning `Vec` backing pointer, `jstring` = NUL-terminated `CString` pointer (`GetStringUTFChars` returns pointer, `ReleaseStringUTFChars` no-op), `jvalue` union layout (8 bytes) match call sites in these modules.

## Client platform/windowing
- `eglut/event.rs` key auto-repeat collapsing (`163-180`): X11 Release+Press same time/keycode conversion to `REPEAT` correct; `XPeekEvent`/`XNextEvent` under same `XLockDisplay`; `XLookupString` buffer size (31 + zero-initialized 32-byte buffer) safe.
- `eglutSwapBuffers` Xlib lock serialization (`window.rs:286-307`): locking around `eglSwapBuffers` matches Mesa DRI3/xcb deadlock workaround; `eglutPollEvents` also locks; recursive same-thread Xlib lock calls from callbacks (F11/paste) fine.
- EGL config/context/surface creation ordering (`compat.rs:58-181`, `window.rs:162-186`): context/surface created on main thread and enabled on game thread via `eglutMakeCurrent`; `XGetVisualInfo` freed correctly; `eglutDestroyWindow` unbinds before destroying surface/context.
- `fake_inputqueue.rs` struct layouts match documented C++ sizes/offsets (tests assert 12/24/72); `get_event`/`finish_event` front-pointer identity logic correct for current path (no Rust code pushes events while event in flight; if `add_key_event` gains callers from another thread assumption breaks).
- `fake_looper.rs` `poll_all_impl`: borrows of `thread_local CURRENT` all dropped before invoking callbacks/X11 polling (no RefCell double-borrow on `current_callbacks()`); `prepare_impl` field ordering (input queue created before `on_window_created`, callbacks set before `mc_window_show`) consistent with `window_callbacks_on_gamepad_*` resolution via `current_callbacks()`.
- `text_input_handler` UTF-8 caret byte tracking in `set_cursor_position`, `utf8_byte_pos`, insert/forward-delete boundaries and `get_copy_text` slicing correct *provided* slices use char boundaries; only boundary bug is backward scan in C11. `prev_word_boundary` terminates and handles multibyte via `char_indices`.
- `window_callbacks.rs` input-mode switching (delay, forced mode, raw-input override) matches deleted C++ `hasInputMode`; keycode translation (`get_key_minecraft`, `translate_meta`, `map_gamepad_to_android_key`, numpad ranges) matches original `window_eglut.cpp` mapping (tested).
- Gamepad mapping parser target/source sign handling for valid lines, `+`/`-`/`~` semantics, `get_axis_transformed_value`/`is_axis_active` consistent with SDL ranges for normal (non-malformed) case; `LinuxJoystick` hat bit packing matches C++ original.
- `gamepad/joystick.rs` fd/edev ownership: `libevdev_free()` does *not* close fd (per libevdev.h:818), so `LinuxJoystick::drop` closing `fd` after `libevdev_free` correct; error path (`libevdev_free` then `close`) not double close.
- Gamepad callback/Rc borrow graph (`gamepad/manager.rs`, `window.rs`, `mod.rs`): all callbacks drop `RefCell` borrows before invoking downstream callbacks; no re-entrant `borrow_mut`/`borrow` panic in normal connect/poll/disconnect flow. (`Rc`-in-`Send+Sync` singleton could race if `get()` called from two platform threads simultaneously, but current paths single-threaded.)
- `WindowCallbacks::start_send_events`/delayed paste/menubar resize logic and `eglut_cb_keyboard`/`eglut_cb_special` action translation match old C++ flow.

## Client services/fakes
- `file_util.rs`: trivial path helpers, no issues.
- `perf.rs`: no-op/feature-gated, sound.
- `settings.rs` parsing: key/value split, CRLF stripping, bool parsing, unknown-property preservation/dedup, load/save key coverage consistent with stated format (issues are durability/validation above).
- `fake_assetmanager.rs`: `AAsset_read` offset/remaining arithmetic, `AAsset_seek64` whence handling, mmap lifetime (`munmap` in `AAsset_close`), cached-Vec pointer stability, `AAssetDir` readdir/`current_file_name` lifetime, FFI symbol signatures match Android NDK surface on x86_64.
- `fmod_utils.rs`: mangled symbol names and `extern "C"` hook signatures match FMOD Itanium C++ ABI on x86_64; forwarding hooks preserve calling convention (only sample-rate ordering issue).
- `android_log_hook.rs`: `__android_log_write`/`vprint`/`print`/`assert` varargs wiring layout-compatible with `vsnprintf` on x86_64 (`VaList` `#[repr(transparent)]` over SysV `__va_list_tag` layout); buffer clamping in `format_va_list` safe.
- `imgui_ui/mod.rs`: keycode-to-ImGui mapping bounds (digits/keypad/F-keys slices), sound frequency clamping, menu/HUD settings persistence calls, mutex lock ordering between `INPUT`/`LAST_MOUSE_POS`/click lists consistent (no lock-order inversion found).
- `imgui_ui/gles2.rs`: vertex layout offsets (pos 0, uv 8, color 16), 20-byte stride, `glDrawElements` index offset math, framebuffer-scissor coordinate conversion, shader sources, buffer grow/orphan logic correct; missing `GL_SCISSOR_TEST` enable is exception.
- `fake_audio.rs`: AAudio symbol names/signatures and callback argument order match NDK; `rust_audio_start(channels, sample_rate)` matches `jni/audio.rs` parameter order (jni/audio.rs audited separately by agent 5).

## Support crates
- `simple-ipc/src/varint.rs`: matches C++ 9-byte decode / 10-byte reject behavior (golden test covers `u64::MAX` rejection); 32-bit overflow not applicable to varint length max on 64-bit.
- `simple-ipc` JSON/CBOR golden framing, key order (`preserve_order` tests), error code constants, client-order encoding negotiation, hello response sent in current encoding before switch — `tests/wire.rs` matches documented C++ behavior; server/client E2E and connection-closed tests consistent.
- `msa-daemon-client` RPC method names/payload shapes verified against docs and daemon E2E; `ServiceLauncher` args `-d <data> -x` match doc; `SecurityScope` JSON field names match.
- `axml-parser` UTF-8/UTF-16 length-prefix parsing logic and surrogate pair formula (propagated low 10 bits) correct when inputs in-bounds; raw_value/typed_value attribute layout offsets correct for real manifest (verified attribute parse with Python against extracted manifest).
- `patch_utils::parse_pattern`/`scan_pattern` wildcard masking and downward scan (excluding offset 0) match documented C++ behavior/tests; `patch_call_instruction_bytes` displacement encoding/range checks correct.
- `minecraft_version::decode` Android/ChromeOS version-code decoding matches tests (982602004 → 1.26.20.4 verified against real manifest) and atomic address mirrors layout-stable (`AtomicI32` repr transparent).
- `mod_loader::get_mod_dependencies` goblin-based DT_NEEDED order and error cases match tests/docs.
- `util::base64::encode` padded/unpadded output length/content logic correct; `file_util::get_parent` slash handling mirrors documented edge cases; `find_in_path_with` cwd/empty-segment logic matches comment; `properties` load/save/Property closure wiring sound; `logger` locking fine.
- `hybris_utils::collect_symbol_names` ordering/null handling and `mc_hybris_stub_symbols` pointer lifetimes sound (keys Vec/CStrings outlive `linker_load_library_rust` call); `mc_hybris_load_library_os` extra-symbol merging fine except null-extra pointer contract.
- `mod_menu` deep-copying, depth/control caps, callback invocation design sound; `Registry` access uses `try_lock` as documented.
- `minecraft_imported_symbols` lists static const arrays (one duplicate `__isinff` entry, harmless; no parsing logic).
- `corelib::android_log_hook` level mapping matches Android priority constants and tests.
- `cll-telemetry` serializer envelope field names/order and `EventFlags` bit values internally consistent; `MemoryEventBatch`/`VectorBatchedEventList` count/has_more semantics consistent across three batch implementations aside from issues above.
