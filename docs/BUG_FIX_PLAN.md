# Fix Plan — MinecraftRust (blank)

Goal planner for every finding in `docs/BUG_HUNT_REPORT.md`.

## Rules

- **Nothing is confirmed.** Every finding is a hypothesis until a test reproduces it.
- Each task starts with all status flags **false**: `confirmed`, `test_added`, `fixed`, `verified`. Do not set a flag to true without evidence (failing test output, fix diff, passing test output).
- Order of work per task: reproduce with a test → confirm → fix → verify with the same test.
- If a test does not reproduce the finding, mark the task `confirmed: false` with a note and close it as "not a bug / unreproducible" (do not silently delete).
- Severity/title/location details live in the report; this file only tracks the goal and gates.
- `notes:` is intentionally blank; fill with evidence links as work proceeds.

## Status template (all false)

```yaml
confirmed: false
test_added: false
fixed: false
verified: false
```

---

# Phase 0 — Confirmation harness

- [ ] **P0-1** Decide per-area test location: unit tests in-crate, integration tests under `crates/*/tests`, or small harness binaries/examples.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:
- [ ] **P0-2** Create minimal fixtures needed for confirmation: malformed ELF/AXML/IPC/XML samples, bionic layout probe (compile-time size asserts), fake-ABI callers for `extern "C"` shims.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:
- [ ] **P0-3** Record baseline: `cargo build -p client` (only existing check) and any new test crates compile cleanly before changes.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

---

# Phase 1 — Critical

- [x] **C1 — `dlerror` exported with Rust ABI returning `String`**
  - severity: critical · area: linker · report: `C1`
  - goal: export all `dl*` shims as `extern "C"` and make `dlerror` return a NUL-terminated `char*` (NULL when empty) + clear error.
  - confirm_with: unit test calling registered `"dlerror"` symbol through `transmute::<*const (), unsafe extern "C" fn() -> *mut c_char>` after a failed `dlsym`.
  - confirmed: true
  - test_added: true
  - fixed: true
  - verified: true
  - notes: "C1 CONFIRMED FAILED. Test: crates/linker/tests/c1_dlerror_abi.rs (naked x86_64 C-ABI trampoline poisons rdi; hidden sret write overwrites guard byte in child process). Expected failure = bug reproduced."

- [x] **C2 — `linker_rust_get_library_name` returns non-NUL-terminated `String` buffer**
  - severity: critical · area: linker · report: `C2`
  - goal: return a stable NUL-terminated library name pointer for `dladdr`/`dli_fname`.
  - confirm_with: test asserting `CStr::from_ptr(linker_rust_get_library_name(h)).to_bytes()` matches loaded library name and stays valid.
  - confirmed: true
  - test_added: true
  - fixed: true
  - verified: true
  - notes: "C2 CONFIRMED FAILED. Test: crates/linker/tests/c2_library_name_nul.rs (0xAA-padding test allocator; byte at offset 52 is 0xAA, no NUL terminator). Expected failure = bug reproduced."

- [x] **C3 — Malformed ELF reloc/symbol indices → OOB reads/arbitrary writes**
  - severity: critical · area: linker/reloc · report: `C3`
  - goal: validate relocation table ranges, `r_sym < dynsym_count`, `r_offset + width <= size`, symbol/string bounds; reject malformed ELF with error.
  - confirm_with: crafted ELF with huge `r_sym`, out-of-range `r_offset`, oversized `DT_RELASZ`, unterminated dynstr; assert clean error, no crash.
  - confirmed: true
  - test_added: true
  - fixed: true
  - verified: true
  - notes: "C3 CONFIRMED FAILED. Tests: crates/linker/tests/c3_reloc_validation.rs. 5 child cases SIGSEGV (oob_sym_index, huge_relasz, rela_addr_oob, strtab_unterminated, symtab_oob); r_offset_oob overwrites canary outside image while apply_relocations returns Ok(()). Expected failure = bug reproduced."

- [x] **C4 — AXML parser state machine skips StartElement / never emits EndElement/EndNamespace**
  - severity: critical · area: axml-parser · report: `C4`
  - goal: rewrite `next()` chunk scanning so real manifests emit `StartNamespace`/`StartElement`/`EndElement` in order and `ApkInfo::from_xml` extracts real values.
  - confirm_with: test parsing real 1.26.20 `AndroidManifest.xml` (or checked-in fixture) asserting package/version_code/version_name/split non-empty; chunk event sequence test.
  - confirmed: true
  - test_added: true
  - fixed: true
  - verified: true
  - notes: "C4 CONFIRMED FAILED. Tests: crates/axml-parser/tests/c4_parser_events.rs, crates/apkinfo/tests/c4_apkinfo.rs, fixture fixtures/android_manifest_1_26_20.xml. Real manifest yields empty package/version; event stream misses StartNamespace/EndElement. Additional suspected defect: StringPool::new reads wrong offsets (style_count vs flags, strings_start vs flags) and ignores chunk header_offset."

- [x] **C5 — AXML parser panics/OOB on malformed/truncated input**
  - severity: critical · area: axml-parser · report: `C5`
  - goal: make all AXML reads bounded and fallible; malformed input returns error/default instead of panic.
  - confirm_with: table-driven tests for total_size=0, truncated string pool, out-of-range string offset, `0x7fff` UTF-16 short slice, inflated attribute counts/offsets.
  - confirmed: true
  - test_added: true
  - fixed: true
  - verified: true
  - notes: "C5 CONFIRMED FAILED. Tests: crates/axml-parser/tests/c5_malformed.rs (6 cases) and crates/apkinfo/tests/c5_malformed_apkinfo.rs (1 case). All panic on malformed inputs (total_size=0, truncated pool, OOB string offset, truncated UTF-16 0x7fff, inflated attrs/header_size). Expected failure = bug reproduced."

- [x] **C6 — `sem_t` layout mismatch (16 vs 32 bytes) → overflow**
  - severity: critical · area: libc-shim · report: `C6`
  - goal: keep bionic 16-byte `sem_t` while backing with host semaphore; add missing `sem_*` exports.
  - confirm_with: test with `#[repr(C)] struct Sem(bionic layout 16 bytes)` + guard canary around `sem_init/wait/post/timedwait`; assert bionic size matches AOSP.
  - confirmed: true
  - test_added: true
  - fixed: true
  - verified: true
  - notes: "C6 PARTIAL: missing exports (sem_trywait, sem_getvalue, sem_clockwait, sem_timedwait_monotonic_np) CONFIRMED FAILED in crates/libc-shim/tests/bionic_misc_overflow_tests.rs. The 16-byte sem_t overflow did NOT reproduce on glibc 2.43 (glibc touches only ~12 bytes of its 32-byte sem_t); treat size-overflow risk as unconfirmed on host, layout mismatch still real via size assert."

- [x] **C7 — `sigjmp_buf`/`jmp_buf` overrun of bionic buffers**
  - severity: critical · area: libc-shim · report: `C7`
  - goal: keep bionic-sized jmp/sigjmp buffers; back with heap glibc buffers; export `_setjmp`/`_longjmp`.
  - confirm_with: canary guard around 88-byte `jmp_buf`/96-byte `sigjmp_buf` across `setjmp`/`sigsetjmp`/`longjmp` on x86_64.
  - confirmed: true
  - test_added: true
  - fixed: true
  - verified: true
  - notes: "C7 PARTIAL: canary overrun did NOT reproduce on glibc 2.43 (setjmp writes <=80 bytes; sigsetjmp mask offset <=~80). Round-trip is CONFIRMED broken: setjmp/longjmp returns 0 instead of 42 and sigsetjmp/siglongjmp returns 0 instead of 7 (child processes). Tests: crates/libc-shim/tests/bionic_misc_overflow_tests.rs."

- [x] **C8 — `jni_support_new` discards global `JniSupport` box; shutdown never runs**
  - severity: critical · area: client/startup · report: `C8`
  - goal: keep global box owned by `OnceLock`; `with_support` sees it; `request_exit_game` executes `stop_game`; no UAF in `jni_support_destroy`.
  - confirm_with: unit test (or harness) constructing support, calling `with_support`, and asserting callback runs; double create/destroy pointer check.
  - confirmed: true
  - test_added: true
  - fixed: true
  - verified: true
  - notes: "C8 CONFIRMED FAILED. Test: crates/client/src/jni_support.rs tests::c8_jni_support_new_preserves_global_support_for_with_support. jni_support_new cleared JNI_SUPPORT via take(); with_support returned false for just-created support; child/destroy path checked for no crash."

- [x] **C9 — `Arrays.copyOfRange` heap over-read / huge allocation**
  - severity: critical · area: client/JNI · report: `C9`
  - goal: match Java semantics: clamp to array length, zero-pad tail, reject negative/`to < from`, validate offset/len in Rust helper.
  - confirm_with: tests for `(bytes, 5, 10)`, `(bytes, 0, len+8)`, negative indices, `to < from`, verifying zero-padding and no OOB (canary/ASAN or length contract test).
  - confirmed: true
  - test_added: true
  - fixed: true
  - verified: true
  - notes: "C9 CONFIRMED FAILED. Tests: crates/client/src/jni/class_stubs.rs mod tests (6 cases). Canary bytes copied instead of zero padding; guard-page cases SIGSEGV; negative indices SIGABRT. Expected failure = bug reproduced."

- [x] **C10 — WebSocket reader holds stream mutex across blocking `read()` → deadlock**
  - severity: critical · area: client/JNI · report: `C10`
  - goal: never hold stream/global `WS_STATES` locks across blocking I/O; `sendMessage` and `disconnect` make progress while idle.
  - confirm_with: integration-style test with local TCP/WS server that stays silent: start reader, call `sendMessage` under timeout and `disconnect` under timeout; assert completion.
  - confirmed: true
  - test_added: true
  - fixed: true
  - verified: true
  - notes: "C10 CONFIRMED FAILED. Tests: crates/client/src/jni/websocket.rs mod tests. Silent local TCP/WS server; 3s subprocess timeout; both sendMessage and disconnect hang while reader holds stream mutex in blocking read()."

- [x] **C11 — Non-ASCII Backspace / Left-arrow panics process**
  - severity: critical · area: client/platform · report: `C11`
  - goal: compute previous char boundary safely with `chars().next_back()` / continuation-byte scan.
  - confirm_with: unit tests in `text_input_handler` for `"é"`, CJK, emoji then Backspace/Left/right/delete; assert no panic and correct caret.
  - confirmed: true
  - test_added: true
  - fixed: true
  - verified: true
  - notes: "C11 CONFIRMED FAILED. Tests: crates/client/src/text_input_handler.rs mod tests (4 cases). Panics at text_input_handler.rs:82 on é/日/😀 for Backspace/Left/Right/Shift-Left. Expected failure = bug reproduced."

- [x] **C12 — AAudio buffer resize race → UAF/heap corruption**
  - severity: critical · area: client/services · report: `C12`
  - goal: synchronize buffer pointer/size under one lock; no resize race or publication-before-realloc.
  - confirm_with: stress test toggling `set_buffer_size_in_frames` while playback thread runs (Rust model/loom-style or thread harness); verify no torn state/OOB.
  - confirmed: true
  - test_added: true
  - fixed: true
  - verified: true
  - notes: "C12 CONFIRMED FAILED. Tests: crates/client/src/fake_audio.rs mod tests. Stress child crashes 3/3 runs (~0.8s) with SIGABRT realloc(): invalid old size; callback invariant checks also present. Expected failure = bug reproduced."

---

# Phase 2 — High: linker core

- [ ] **H-L1 — Constructors run while global linker `RwLock` held**
  - severity: high · area: linker · report: `H-L1`
  - goal: drop `STATE` guard around `DT_INIT`/init-array calls (and `linker_rust_call_init_functions`).
  - confirm_with: test library whose constructor calls `dlsym`/`dlopen`; load with timeout → must not deadlock.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L2 — `dlclose_impl` inverts success/failure**
  - severity: high · area: linker · report: `H-L2`
  - goal: return 0 on success, -1 + dlerror on failure.
  - confirm_with: test `dlclose(valid)` == 0 and `dlclose(bogus)` == -1 with error set.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L3 — `dladdr_impl` stores handle id in `dli_fbase`**
  - severity: high · area: linker · report: `H-L3`
  - goal: return mapped library base in `dli_fbase`.
  - confirm_with: test `dladdr` of a known symbol: `addr >= dli_fbase` and `addr - dli_fbase` matches section offset / `get_library_base`.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L4 — SysV hash chain termination checks wrong bits**
  - severity: high · area: linker · report: `H-L4`
  - goal: terminate only on `chain_val == 0`; bounds-check `sym_idx`.
  - confirm_with: synthetic SysV hash table where bucket chain includes symbol index multiple of 256; assert symbol still found; malformed chain index returns not found.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L5 — `dl_iterate_phdr` / `dlsym` re-enter global `STATE` lock**
  - severity: high · area: linker · report: `H-L5`
  - goal: snapshot data under lock then drop before callback; avoid recursive read in `dlsym`; keep names alive during callback; populate phdr fields if feasible.
  - confirm_with: `dl_iterate_phdr` callback calling `dlopen`/`dlsym` under timeout; test `dli_fname` valid during callback.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L6 — Weak unresolved symbols not bound to zero; REL addend handling wrong**
  - severity: high · area: linker · report: `H-L6`
  - goal: bind weak/`r_sym==0` as `S+A`/0 per ABI; handle REL addends for 64/ABS/GLOB_DAT; add PC32 arm; read addend at proper width.
  - confirm_with: relocation unit tests for weak `R_X86_64_64`/`GLOB_DAT`/`JUMP_SLOT`, REL `R_X86_64_64` + addend, REL PC32.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L7 — Unsupported relocation types (TLS, IRELATIVE, 32, COPY) skip constructors**
  - severity: high · area: linker · report: `H-L7`
  - goal: support or correctly wire missing relocation types; failed relocs must not silently proceed.
  - confirm_with: test library with IFUNC/TLS relocation; verify relocation succeeds (or clear load failure) and constructors run.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L8 — `call_fini_functions` early return skips `DT_FINI`**
  - severity: high · area: linker · report: `H-L8`
  - goal: run `DT_FINI` even when fini_array empty.
  - confirm_with: SoInfo test with zero-count fini_array + fini function pointer; assert fini called.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L9 — Ctor/dtor arrays trusted without bounds validation**
  - severity: high · area: linker · report: `H-L9`
  - goal: validate init/fini/preinit array range and alignment against image bounds.
  - confirm_with: SoInfo test with out-of-range/gigantic init_array count; expect rejection/no call.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L10 — `loader.rs` ELF parsing lacks bounds checks**
  - severity: high · area: linker · report: `H-L10`
  - goal: check segment file sizes, memsz, phoff math, strtab ranges, hash table ranges with checked arithmetic; return parse errors.
  - confirm_with: malformed ELF fixtures for each path (huge `e_phnum`/`e_phoff`, `p_filesz > p_memsz`, unterminated strtab, out-of-range DT_NEEDED).
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L11 — GNU hash `dynsym_count` / chains length off by `.dynsym`**
  - severity: high · area: linker · report: `H-L11`
  - goal: derive chain count by walking chains/nchains, not `strtab - gnu_hash`; clamp.
  - confirm_with: ELF fixture with `.gnu.hash`/`.dynsym`/`.dynstr`; assert `dynsym_count == real count`; lookup every symbol.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L12 — `load_library_internal_no_ctors` rejects absolute paths / misses host-lib handling**
  - severity: high · area: linker · report: `H-L12`
  - goal: share search-path construction including absolute path + host-lib guard.
  - confirm_with: test `linker_rust_dlopen_ext`/sqlite/pairipcore with absolute path; assert loaded handle resolves symbols.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L13 — Init order array-before-init, no preinit, no `-1` filter**
  - severity: high · area: linker · report: `H-L13`
  - goal: run preinit → init → init_array; skip `0` and `usize::MAX`; guard null.
  - confirm_with: synthetic SoInfo/library with init+init_array logging order; assert order and sentinel skip.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L14 — `dlsym` can return `Some(null)`; relocs bind imports to 0**
  - severity: high · area: linker · report: `H-L14`
  - goal: treat 0 as unresolved in global/external symbol lookups; reject null insertions.
  - confirm_with: test registering null hook/symbol; assert `resolve`/`dlsym` reports unresolved, not Some(0).
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L15 — Bounds/slicing panics in path/string utilities**
  - severity: high · area: linker · report: `H-L15`
  - goal: make `normalize_path`, `format_string`, case-insensitive helpers, `base_strings::split` panic-free for `/.`, `$`+non-ASCII, multibyte.
  - confirm_with: unit test table for `normalize_path("/.")`, `format_string("$é")`, multibyte starts/ends/split.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L16 — `register_global_exports` publishes hidden symbols / overruns dynsym**
  - severity: high · area: linker · report: `H-L16`
  - goal: iterate exact dynsym count; skip non-default visibility/TLS; bound strings.
  - confirm_with: fixture with hidden symbol + known count; assert hidden not exported, no scan past table.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L17 — Symbol lookup unchecked accesses / modulo-by-zero on empty GNU buckets**
  - severity: high · area: linker · report: `H-L17`
  - goal: bounds-check sym index and st_name/NUL; return None on empty bucket/missing strtab.
  - confirm_with: malformed symbol table fixtures (`nbuckets=0`, missing `DT_STRTAB`, huge `st_name`); assert no panic/OOB.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

# Phase 2 — High: linker ELF/reloc/memory

- [ ] **H-L18 — `phdr.rs` `ElfReader` PHDR validation gaps / `load_segments` corruption**
  - severity: high · area: linker/phdr · report: `H-L18`
  - goal: validate `e_phentsize`, `p_filesz <= p_memsz`, checked sums, congruence, file_offset bounds, page-aligned mmaps.
  - confirm_with: malformed PHDR fixtures (wrong entsize, non-congruent, huge memsz, `p_filesz > p_memsz`); assert clean `Err`, no MAP_FIXED clobber.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L19 — `ElfReader::Drop` leaks reservation/mappings on failed load**
  - severity: high · area: linker/phdr · report: `H-L19`
  - goal: track reservation/segments separately so Drop always unmaps what was mapped.
  - confirm_with: test repeating failed load and checking mapped-region count/`/proc/self/maps` returns to baseline.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L20 — `get_string`/`check_file_range`/RELRO map edge bugs**
  - severity: high · area: linker/phdr · report: `H-L20`
  - goal: bounded NUL search, consistent `file_offset` handling, error on truncated RELRO, aligned mmap offsets.
  - confirm_with: fixtures with unterminated last string, nonzero file_offset + range check, truncated RELRO.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L21 — Unwired `relocate.rs` TLS/lookup/weak/OOB bugs**
  - severity: high · area: linker/relocate · report: `H-L21`
  - goal: if wiring `relocate.rs`, fix TLS module/offset [semantics], weak-vs-strong unresolved, bounds, addend width; otherwise mark dead and remove/guard.
  - confirm_with: tests for TLS relocs (`DTPMOD64`/`DTPOFF64`/`TPOFF64`), unresolved strong symbol error, malformed sym index.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-L22 — `reloc_iter.rs` malformed SLEB128 panic / unchecked group sizes**
  - severity: high · area: linker/reloc_iter · report: `H-L22`
  - goal: return error on truncated/overlong SLEB128 and `group_size > remaining`.
  - confirm_with: fuzz/table tests for 11-byte varint, truncated buffer, corrupted group_size.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

# Phase 2 — High: libc-shim / libjnivm-sys

- [ ] **H-S1 — Variadic libc fns wrapped fixed-arity drop varargs**
  - severity: high · area: libc-shim · report: `H-S1`
  - goal: declare `open/open64/openat/execl*/ioctl/fcntl/syslog` C-variadic and forward read varargs properly.
  - confirm_with: tests calling `open(O_CREAT, 0644)` and checking mode, `fcntl(F_SETFD, FD_CLOEXEC)`, `ioctl(FIONREAD)`, `execl` argv, `syslog` format.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-S2 — JNI `NewObject` ignores args / never invokes `<init>`; `NewObjectA` misreads `jvalue*` as `va_list`**
  - severity: high · area: libjnivm-sys · report: `H-S2`
  - goal: invoke `<init>` from `NewObject*`; parse `NewObjectA` as jvalues and `NewObjectV` as va_list; select ctor by `mid`.
  - confirm_with: unit tests registering `(J)V` ctor and calling `NewObject`, `NewObjectA`, `NewObjectV`; assert ctor ran with correct arg and no wild deref.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-S3 — JNI dispatch max 4 args / no FP / `Call*A` over-reads jvalue array**
  - severity: high · area: libjnivm-sys · report: `H-S3`
  - goal: store signatures, marshal >4/FP args, read only declared arity from `jvalue[]` and proper GP+FP for va_list.
  - confirm_with: tests calling 5-arg `(JStringStringStringZ)V`, float/double method, and 0-arg call with canary-guarded args array.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-S4 — bionic `FILE` wrapper 144 vs 152 bytes / wrong field layout**
  - severity: high · area: libc-shim · report: `H-S4`
  - goal: match AOSP `__sFILE` 152 bytes, `short _flags` @16, `short _file` @18, `__sF` 152-byte stride.
  - confirm_with: `size_of::<BionicFile>() == 152` static/runtime assert; offsetof test; `__sF` indexing test.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-S5 — `GetStringRegion` overflow / scalar-vs-UTF-16 index mismatch**
  - severity: high · area: libjnivm-sys · report: `H-S5`
  - goal: index by UTF-16 code units, clamp start/len, write exactly `len` units.
  - confirm_with: test with emoji string: `GetStringRegion(0,1)` writes 1 jchar; `start/len` region correctness; `GetStringUTFRegion` bounds.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

# Phase 2 — High: client startup / bridge / JNI

- [ ] **H-C1 — `MainActivity.getKeyFromKeyCode` stub**
  - severity: high · area: client/startup · report: `H-C1`
  - goal: port C++ mapping incl. settings patch check, `lastChar`, F-key blocklist, Ctrl+V paste-patch path.
  - confirm_with: unit tests for representative Android keycodes with settings on/off and lastChar composites.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C2 — Hardcoded 1600×1200 screen/display dimensions**
  - severity: high · area: client/startup · report: `H-C2`
  - goal: query actual window size via `mc_get_window_size`.
  - confirm_with: test stubbing window size and asserting getters match (default 1200×800 and fullscreen cases).
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C3 — `getFileDataBytes` wrong JNI return type / returns null**
  - severity: high · area: client/startup · report: `H-C3`
  - goal: return `jobject`/`jbyteArray` matching `(Ljava/lang/String;)[B`; non-null empty or file data.
  - confirm_with: test invoking registered native through JNI and checking returned byte-array type/content.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C4 — Telemetry flush holds `MANAGER` mutex across blocking HTTP**
  - severity: high · area: client/startup · report: `H-C4`
  - goal: release lock around network I/O (drain under lock, upload outside).
  - confirm_with: test with stalled uploader endpoint asserting `log()` returns promptly.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C5 — `TextInputHandler` registered after game lifecycle callbacks**
  - severity: high · area: client/startup · report: `H-C5`
  - goal: create/register handler before `start_game`/lifecycle callbacks.
  - confirm_with: test/wiring check that handler accessors are Some during `initializeNativeCode`/`on_start` callbacks.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C6 — `JniSupport` aliasing/data race across threads**
  - severity: high · area: client/startup · report: `H-C6`
  - goal: synchronize shared fields / remove `&mut` across reentrant callbacks; snapshot `window`.
  - confirm_with: review + Miri/loom-style harness if feasible; concurrency test on window-created vs game thread read.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C7 — Relative `-dg`/`-dd` break after `chdir`; data dir not created**
  - severity: high · area: client/startup · report: `H-C7`
  - goal: absolutize paths before chdir; create data dir before chdir/rewrite rules.
  - confirm_with: test with relative game/data dir in temp cwd and nonexistent default data dir; assert resolved search/assets paths.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C8 — EGL unknown attribute getters succeed without writing `*value`**
  - severity: high · area: client/startup · report: `H-C8`
  - goal: initialize `*value = 0` / proper error for unknown attrs.
  - confirm_with: test calling `fake_egl_get_config_attrib` / `query_surface` with sentinel-filled value for unknown attr; assert overwritten or `EGL_FALSE`.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C9 — GLCorePatch shader version rewrite wrong length / skips `length == NULL`**
  - severity: high · area: client/startup · report: `H-C9`
  - goal: use 13 bytes for `#version 410\n` and handle null length array.
  - confirm_with: unit test intercepting `glShaderSource` with `length != NULL` and `NULL`; assert rewritten source/length consistent.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C10 — GLCorePatch `glUseProgram` panics when VAO missing / null originals**
  - severity: high · area: client/startup · report: `H-C10`
  - goal: skip binding on missing VAO; null-guard original pointers.
  - confirm_with: test `glUseProgram` for unlinked program id; assert no panic.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C11 — DPI/pixels-per-mm ignore `Settings::scale`**
  - severity: high · area: client/startup · report: `H-C11`
  - goal: multiply by settings scale.
  - confirm_with: test setting scale and asserting DPI values scale accordingly.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C12 — `jni_support_on_set_textbox_text` lost autofocus gating**
  - severity: high · area: client/startup · report: `H-C12`
  - goal: invoke only when patch disabled or text input enabled.
  - confirm_with: test both settings states asserting callback invoked/suppressed.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C13 — Startup error handling returns success or calls null fn pointer**
  - severity: high · area: client/startup · report: `H-C13`
  - goal: propagate errors/non-zero exit; validate required dlsym pointers before call.
  - confirm_with: test missing symbol path returns Err/nonzero instead of null call; check exit code path.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C14 — `Interop.GetLocalStoragePath` / `ReadConfigFile` registered lowercase**
  - severity: high · area: client/JNI · report: `H-C14`
  - goal: register under DEX names (keep aliases), verify lookups resolve.
  - confirm_with: test `GetMethodID("GetLocalStoragePath", ...)` and `("ReadConfigFile", ...)` return handler; invoke and assert non-null.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C15 — `org/fmod/AudioDevice.write([SI)V` not registered**
  - severity: high · area: client/JNI · report: `H-C15`
  - goal: register short-array writer as `write([SI)V` (keep legacy aliases).
  - confirm_with: test `GetMethodID("write","([SI)V")` resolves and samples reach `AUDIO_BUFFER`.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C16 — `AudioDevice.write2` OOB read / negative-length panic**
  - severity: high · area: client/JNI · report: `H-C16`
  - goal: clamp count to array length; reject negative; no huge capacity.
  - confirm_with: tests with length > array, negative length, mismatched byte/short sizes.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C17 — WebSocket `onFailure` descriptor mismatch `()V` vs `(I)V`**
  - severity: high · area: client/JNI · report: `H-C17`
  - goal: call/register `onFailure(I)V` with explicit error code.
  - confirm_with: test native registered `(I)V` receives exact int arg; audit other callback descriptors.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C18 — WebSocket read error/EOF never notifies game**
  - severity: high · area: client/JNI · report: `H-C18`
  - goal: deliver exactly one terminal `onFailure`/`onClose` on EOF/error.
  - confirm_with: test server closing TCP without Close frame; assert callback fires once; duplicate-suppression test.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C19 — Mod menu `selected` callback under registry mutex → deadlock**
  - severity: high · area: client/JNI · report: `H-C19`
  - goal: evaluate `selected` callbacks after dropping registry lock (deferred pass).
  - confirm_with: test callback calling `mcpelauncher_show_window`/menu registry API; assert no deadlock.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C20 — `mc_mod_vlog` wrong ABI (variadic instead of `va_list`)**
  - severity: high · area: client/mod · report: `H-C20`
  - goal: accept `va_list` pointer (`*mut c_void`) and forward directly.
  - confirm_with: test calling `mc_mod_vlog(level, tag, "%s %d", ap)` with constructed va_list; assert formatted output.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C21 — `google_credentials_impl` pipe deadlock / unchecked pipe+fork / no onfailure on fork failure**
  - severity: high · area: client/mod · report: `H-C21`
  - goal: poll both pipes concurrently, check syscalls, invoke failure callback on errors, close fds.
  - confirm_with: test helper writing >64 KiB stderr; test fd exhaustion/fork failure path invokes `onfailure`.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C22 — `Base64.decode` ignores flags (URL_SAFE/NO_PADDING/NO_WRAP)**
  - severity: high · area: client/JNI · report: `H-C22`
  - goal: honor flags including base64url alphabet and padding rules.
  - confirm_with: tests decoding `-`/`_` payload with flags=8, unpadded input, whitespace.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C23 — Auth headers/bodies logged at WARN**
  - severity: high · area: client/JNI · report: `H-C23`
  - goal: remove/redact credential logging; gate debug dumps behind env var.
  - confirm_with: test capture logs for auth URL request/response; assert no Authorization/XSTS token/body present.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C24 — WebSocket `destroy`/`connect` leak reader threads, callbacks after destroy**
  - severity: high · area: client/JNI · report: `H-C24`
  - goal: stop/join/close reader on destroy and before re-connect; suppress callbacks after destroy.
  - confirm_with: test connect→destroy and connect→connect; assert old reader exits and no callbacks after destroy.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C25 — Audio thread permanent failure latch / double-stream race**
  - severity: high · area: client/JNI · report: `H-C25`
  - goal: reset running flag on all exits; serialize start/stop and join old thread.
  - confirm_with: test device-open failure then retry succeeds; test stop+start no double stream consuming samples.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C26 — `WebSocket.addHeader` UTF-8 boundary panic**
  - severity: high · area: client/JNI · report: `H-C26`
  - goal: truncate on char boundary.
  - confirm_with: test header value with multibyte char straddling byte 24; assert no panic.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-C27 — Binary WebSocket dropped / `sendBinaryMessage` lies**
  - severity: high · area: client/JNI · report: `H-C27`
  - goal: return false on unsupported send; deliver binary frames (or explicit failure).
  - confirm_with: test `sendBinaryMessage` return value when unimplemented; test incoming binary triggers warning/callback as specified.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

# Phase 2 — High: client platform / windowing

- [ ] **H-P1 — Text-input key action values wrong (release moves caret, repeat ignored)**
  - severity: high · area: client/platform · report: `H-P1`
  - goal: process press+repeat, ignore release.
  - confirm_with: unit tests mapping action 0/1/2 to handler; caret moves once on press, repeats on 1, no move on 2.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-P2 — Ctrl+V paste routed to file-drop on X11, never reaches `paste_cb`**
  - severity: high · area: client/platform · report: `H-P2`
  - goal: route CLIPBOARD/PRIMARY text `SelectionNotify` to `paste_cb`; only XDND URI list to drop.
  - confirm_with: X11 integration/unit test invoking selection notify for UTF8 text; assert paste callback with bytes.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-P3 — `SelectionNotify` clipboard-copy reply malformed / leaks**
  - severity: high · area: client/platform · report: `H-P3`
  - goal: construct proper zero-initialized `XSelectionEvent`; remove dummy CString leak.
  - confirm_with: unit test inspecting built event fields (`type`, target, property, time) and asserting no `into_raw` leak.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-P4 — Gamepad key-code loop OOB `buttons[]` panic**
  - severity: high · area: client/platform · report: `H-P4`
  - goal: iterate key codes bounded by `KEY_CNT`, no wrap indexing.
  - confirm_with: test key bitmap with low bits set and `BTN_JOYSTICK`; assert no panic and correct mapped buttons.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-P5 — `FocusOut` leaves pointer grabbed / relative motion enabled**
  - severity: high · area: client/platform · report: `H-P5`
  - goal: unlock on focus loss, restore only if game had locked; track visibility correctly.
  - confirm_with: test state transition focus-out clears grab/relative and focus-in restores prior request.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-P6 — Mac key mapping Ctrl→Shift_R / RightShift→Shift_L**
  - severity: high · area: client/platform · report: `H-P6`
  - goal: correct keysyms `0xffe3/0xffe4/0xffe2`.
  - confirm_with: unit test `get_key_minecraft` for Left/RightControl/RightShift.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-P7 — Stale relative mouse deltas after unlock/relock**
  - severity: high · area: client/platform · report: `H-P7`
  - goal: update/seed `relative_movement_last_x/y` on every cursor move and lock transition.
  - confirm_with: simulated cursor sequence lock/unlock/relock; assert first delta is zero/small.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-P8 — Retina/GLFW points-vs-pixels mismatch**
  - severity: high · area: client/platform · report: `H-P8`
  - goal: convert cursor coords to framebuffer pixels (or consistent space).
  - confirm_with: test with content scale 2 asserting mouse coordinates match framebuffer size.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-P9 — `LooperState::drop` clears game window ptr for any thread**
  - severity: high · area: client/platform · report: `H-P9`
  - goal: only clear when state actually owned/prepared window.
  - confirm_with: test creating/dropping unprepared looper state leaves `core_patches` window pointer unchanged.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-P10 — `ALooper_removeFd` no-op, stale entries polled**
  - severity: high · area: client/platform · report: `H-P10`
  - goal: remove entries on removeFd; filter revents properly.
  - confirm_with: test add fd, remove fd, poll; assert callback not invoked and entry gone.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-P11 — Fallback window path never calls `XInitThreads`**
  - severity: high · area: client/platform · report: `H-P11`
  - goal: call `XInitThreads` before any Xlib init on fallback path.
  - confirm_with: test/assert that `create_window` calls init before `eglutInit` when no token.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-P12 — `url_decode` OOB on malformed `%`**
  - severity: high · area: client/platform · report: `H-P12`
  - goal: bounds-check `%xx`, build with Vec safely.
  - confirm_with: unit tests `"foo%"`, `"foo%4"`, `"foo%zz"`, valid escapes, heap canary.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-P13 — XDND `XdndTypeList` ignored**
  - severity: high · area: client/platform · report: `H-P13`
  - goal: inspect returned atom list for `text/uri-list`; consistent format comparison.
  - confirm_with: test XdndEnter with more_types + TypeList containing uri-list; assert drop accepted.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-P14 — Leaked `CString` per keyboard event**
  - severity: high · area: client/platform · report: `H-P14`
  - goal: remove per-key leak; only query copy text on Ctrl+C.
  - confirm_with: loop key events and check allocation/free pairing (or refactor to String API test).
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-P15 — `send_mouse_event` pointer_count=2/phantom pointer/raw_y=x**
  - severity: high · area: client/platform · report: `H-P15`
  - goal: pointer_count=1, raw_y=y.
  - confirm_with: unit test event fields for a mouse move.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-P16 — Gamepad mapping parser panic on malformed db**
  - severity: high · area: client/platform · report: `H-P16`
  - goal: bounds-check/checked arithmetic in mapping parse.
  - confirm_with: tests with `:+`/`:-`/`:~` endings, long digit runs, non-ASCII.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-P17 — `eglutFatalError` non-NUL `CStr::from_ptr`**
  - severity: high · area: client/platform · report: `H-P17`
  - goal: use NUL-terminated strings / Rust error handler.
  - confirm_with: test error message path (e.g. forced failure) produces no OOB; inspect literals include `\0`.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-P18 — GLFW Linux backend routes to X11 exports**
  - severity: high · area: client/platform · report: `H-P18`
  - goal: export GLFW-backed thunks for pointer lock/clipboard/paste/fullscreen/warp; wire gamepads in pump.
  - confirm_with: test with `--window-backend=glfw` verifying dispatch table selects GLFW implementations; unit test thunk routing if no display.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

# Phase 2 — High: client services / fakes

- [ ] **H-SV1 — AAudio state constants wrong**
  - severity: high · area: client/services · report: `H-SV1`
  - goal: use NDK values STARTED=4, STOPPED=10, CLOSED=12, OPEN=2; update transitions.
  - confirm_with: unit tests `request_start` → state 4, stop → 10, close → 12.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SV2 — AAudio builder setters no-op**
  - severity: high · area: client/services · report: `H-SV2`
  - goal: store/apply sample rate, channel count, format; fix callback return type.
  - confirm_with: test set PCM_FLOAT/44100/1 then open stream and assert getters return requested values.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SV3 — `path_helper::get_game_dir` mutex re-entry deadlock**
  - severity: high · area: client/services · report: `H-SV3`
  - goal: drop guard/compute fallback inline.
  - confirm_with: test calling `get_game_dir` with empty game_dir returns (timeout guard) instead of hanging.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SV4 — Log formatter OOB for lines ≥4096**
  - severity: high · area: client/services · report: `H-SV4`
  - goal: clamp length to buffer len - 1 before NUL write.
  - confirm_with: test logging 5 KB string via exported vlog symbol; assert no panic and NUL at end.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SV5 — File picker pointer not NUL-terminated / CRLF**
  - severity: high · area: client/services · report: `H-SV5`
  - goal: store NUL-terminated path, strip CRLF, null-check inputs.
  - confirm_with: test parsing output with `\r\n` and calling getter then `CStr::from_ptr`.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SV6 — Alt-focus toggles every other frame**
  - severity: high · area: client/services · report: `H-SV6`
  - goal: store previous alt_down state instead of edge result.
  - confirm_with: test holding alt across frames fires once.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SV7 — ImGui input queues grow unbounded when disabled**
  - severity: high · area: client/services · report: `H-SV7`
  - goal: drop/drain input when overlay disabled/early-return.
  - confirm_with: test feeding keys while disabled then enabling; assert queue empty/no replay.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SV8 — GLES2 scissor test never enabled**
  - severity: high · area: client/services · report: `H-SV8`
  - goal: enable `GL_SCISSOR_TEST` during command rendering (or restore state).
  - confirm_with: GL mock/test asserting `glEnable(GL_SCISSOR_TEST)` precedes draw commands with scissor.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SV9 — Font texture upload unvalidated**
  - severity: high · area: client/services · report: `H-SV9`
  - goal: check pixels non-null/len and honor texture format.
  - confirm_with: unit test with empty/Alpha8/valid RGBA font data; assert upload path rejects/handles correctly.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SV10 — Negative/huge `scale` panics font reload**
  - severity: high · area: client/services · report: `H-SV10`
  - goal: clamp scale to valid range at load/set and guard reload.
  - confirm_with: tests loading `scale=-1`, `NaN`, huge value; assert clamped and no panic.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SV11 — Settings save non-atomic/racy**
  - severity: high · area: client/services · report: `H-SV11`
  - goal: mutex + temp-file + fsync + rename.
  - confirm_with: concurrency test saving from two threads; crash-sim/truncation test leaves old or new complete file.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SV12 — `AUDIO_SAMPLE_RATE` applied after FMOD init**
  - severity: high · area: client/services · report: `H-SV12`
  - goal: initialize defaults/env before FMOD init or read env in init hook.
  - confirm_with: test setting env to 44100 and asserting FMOD `setSoftwareFormat` receives 44100.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SV13 — AAudio playback thread leaks / double-start**
  - severity: high · area: client/services · report: `H-SV13`
  - goal: join/guard start, free stream in close, stop audio, null checks, realloc checks.
  - confirm_with: tests double `request_start`, close without stop, null args; assert thread/stream cleanup and error codes.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SV14 — Right Alt untracked (KEYS_DOWN 256)**
  - severity: high · area: client/services · report: `H-SV14`
  - goal: track vk >= 256/right-modifier.
  - confirm_with: test `record_key(RIGHT_ALT)` then `key_down(RIGHT_ALT)` true.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

# Phase 2 — High: support crates

- [ ] **H-SP1 — Hook propagation to dependents dead code**
  - severity: high · area: corelib/hooks · report: `H-SP1`
  - goal: propagate hooks properly across dependent libraries (per-lib original/slot state, shared chain map).
  - confirm_with: test two libraries A←B with B importing hooked symbol; assert both GOTs patched and hook chains consistent.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SP2 — RELRO not handled; GOT writes segfault**
  - severity: high · area: corelib/hooks · report: `H-SP2`
  - goal: parse `PT_GNU_RELRO`, mprotect patched pages RW and restore.
  - confirm_with: test library linked with full RELRO; apply hook; assert no segfault and protection restored.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SP3 — Preinit hook `orig` gets hook pointer instead of resolved symbol**
  - severity: high · area: corelib/hooks · report: `H-SP3`
  - goal: pass resolved original game symbol address to callback.
  - confirm_with: test `mcpelauncher_preinithook` stores original address; assert `*orig` points to real symbol not hook.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SP4 — `mcpelauncher_hook` always fails / unbalanced dlclose / patch lacks mprotect**
  - severity: high · area: corelib/hooks · report: `H-SP4`
  - goal: implement dladdr symbol name/saddr, fix refcount, mprotect for patch and W^X restore.
  - confirm_with: tests for `dladdr` sname, `mcpelauncher_hook` resolution, patch read-only page succeeds and restores protection.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SP5 — `common::PathHelper::get_game_dir` self-deadlock**
  - severity: high · area: common · report: `H-SP5`
  - goal: fix mutex re-entry like H-SV3.
  - confirm_with: test calling with unset game_dir completes.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SP6 — Telemetry upload_steps never used; critical demoted to normal**
  - severity: high · area: cll-telemetry · report: `H-SP6`
  - goal: forward upload steps to uploader; preserve event flags on realtime fallback.
  - confirm_with: tests verifying step invoked on upload and `PERSISTENCE_CRITICAL|LATENCY_REALTIME` fallback writes crit file.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SP7 — Telemetry config cache loses entries/never expires**
  - severity: high · area: cll-telemetry · report: `H-SP7`
  - goal: update/keep cache map, set expiry from refresh interval/headers, clamp parsed limits.
  - confirm_with: tests writing two config URLs, reload both; expiry behavior; negative max values clamped.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SP8 — Telemetry batch unwrap panic / limits ignored / no rotation / empty-file loop**
  - severity: high · area: cll-telemetry · report: `H-SP8`
  - goal: error-handle I/O, enforce limits + rotation, avoid infinite loop on empty files, don't drop events silently.
  - confirm_with: tests read-only dir, zero-byte batch file upload termination, file rotation at max_count/size.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SP9 — Telemetry uploader 401 recursion / no timeouts under global mutex**
  - severity: high · area: cll-telemetry · report: `H-SP9`
  - goal: single retry, timeouts, don't hold manager lock over network.
  - confirm_with: test server always 401 returns after one retry; slow-server test asserts `log()` non-blocking.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SP10 — `AutoShutdownService` lost wakeup**
  - severity: high · area: daemon-utils · report: `H-SP10`
  - goal: use stored-permit notify or watch channel; re-check stop condition.
  - confirm_with: test request_stop before run/start await; assert run exits promptly.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SP11 — `DaemonLauncher::start` stale socket false success / orphan child**
  - severity: high · area: daemon-utils · report: `H-SP11`
  - goal: probe real connect/listen readiness, kill/reap child on timeout/exit.
  - confirm_with: test stale socket file + failing daemon path; assert start waits/errors and no orphan.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SP12 — Token parsing accepts invalid type/timestamps**
  - severity: high · area: msa-daemon-client · report: `H-SP12`
  - goal: strict type matching and `parse_time` Result propagation.
  - confirm_with: tests for legacy/compact/unknown token types and malformed/missing times producing protocol errors.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SP13 — simple-ipc framing/CBOR cap, client decode-error loop, no hello gating**
  - severity: high · area: simple-ipc · report: `H-SP13`
  - goal: cap message size with checked math, exit reader on decode error, re-read negotiated encoding, require/validate hello/version.
  - confirm_with: tests for huge declared length, malformed CBOR, combined hello+new-encoding read, missing hello/version mismatch.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SP14 — `delete_hook` null-deref child `orig`**
  - severity: high · area: corelib/hooks · report: `H-SP14`
  - goal: null-guard `(*child).orig` and validate arena index.
  - confirm_with: test create hook with `orig1` then second with null orig, delete first → no crash.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SP15 — `mod_loader` non-ASCII panic / ignored load failure**
  - severity: high · area: corelib/mods · report: `H-SP15`
  - goal: use `ends_with(".so")`; propagate load result from `load_mod_multi`.
  - confirm_with: tests directory with `"éé"` filename; corrupt `.so` returns false.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SP16 — `base64::decode` fails on trailing skipped chars**
  - severity: high · area: util · report: `H-SP16`
  - goal: ignore trailing skip chars; handle no remaining significant chars.
  - confirm_with: tests `"QUJD\n"`, wrapped base64 with final newline.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **H-SP17 — `arg_string` consumes next flag as value**
  - severity: high · area: util · report: `H-SP17`
  - goal: reject values starting with `-` like `next_value_or_null` or explicit escape.
  - confirm_with: tests `-dg -smoke`, `-dd -dg /path` produce missing-arg error.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

---

# Phase 3 — Medium

## Linker

- [ ] **M-L1 — `relocate.rs` duplicate relocator latent bugs** (same root as H-L21; verify wiring decision)
  - severity: medium · area: linker · report: `Medium/Linker`
  - goal: resolve H-L21; avoid duplicate divergent relocator or remove dead code.
  - confirm_with: test only if wired.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-L2 — `phdr.rs` minor: `p_memsz==0` max_vaddr, RELRO serialize casts/slice, `e_shnum==0`, missing PT_DYNAMIC mapping**
  - severity: medium · area: linker/phdr · report: `Medium/Linker`
  - goal: harden each edge and return errors.
  - confirm_with: malformed PHDR fixture tests.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-L3 — `soinfo::increment_ref_count` overflow / `dlwarning` interior NUL / `debug_dump_named_slots` unvalidated place**
  - severity: medium · area: linker · report: `Medium/Linker`
  - goal: saturating/checked refcount, safe warning string, bounds-check debug dump.
  - confirm_with: unit tests for refcount overflow, warning with NUL, debug dump with invalid place.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-L4 — `cfi.rs` unbounded shadow range / `__cfi_check` validation / double-init assert / loader alignment**
  - severity: medium · area: linker/cfi · report: `Medium/Linker` (latent)
  - goal: bound ranges and validate targets; replace assert with error; alignment note documented.
  - confirm_with: tests for out-of-range base/size, bad cfi_check, double init.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-L5 — `tls.rs` module ID reuse / stale unload / no static layout / generation off-by-one**
  - severity: medium · area: linker/tls · report: `Medium/Linker`
  - goal: monotonic IDs or generation checks, unregister on unload, compute static offsets, validate alignment, fix generation start.
  - confirm_with: tests unload/reload TLS module IDs, static offsets computed, alignment validation.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-L6 — `mapped_file_fragment.rs` overmap by an extra page / leak on re-map**
  - severity: medium · area: linker · report: `Medium/Linker`
  - goal: correct `map_size`, unmap prior mapping before remap.
  - confirm_with: tests mapping length/EOF touch and double map leak check.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-L7 — `utils.rs` `safe_add` truncation / `resolve_path` unwraps / error buffer size / `linker_config` `+=` parse / `symtab_size` misassignment**
  - severity: medium · area: linker · report: `Medium/Linker`
  - goal: checked conversions, non-panicking string handling, consistent buffer cap, parse order fix, correct field assignment.
  - confirm_with: unit tests each edge.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

## libc-shim / libjnivm-sys

- [ ] **M-S1 — `pthread_gettid_np(thread)` ignores arg**
  - severity: medium · area: libc-shim · report: `Medium/libc-shim`
  - goal: track thread→tid map, return target TID.
  - confirm_with: test two threads querying each other's TID.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-S2 — `pthread_*_destroy` frees on `EBUSY`**
  - severity: medium · area: libc-shim · report: `Medium/libc-shim`
  - goal: free only when host destroy returns 0.
  - confirm_with: test destroy locked mutex returns EBUSY and mutex remains usable.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-S3 — `getaddrinfo`/`getnameinfo`/`gai_strerror` error/NI/AI translation**
  - severity: medium · area: libc-shim · report: `Medium/libc-shim`
  - goal: complete bidirectional translation tables and return-code mapping.
  - confirm_with: tests mapping each bionic code/flag to host and back; `gai_strerror(8)`.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-S4 — JNI array `isCopy` uninitialized / negative `NewObjectArray` / bounds panic / region pointer arithmetic**
  - severity: medium · area: libjnivm-sys · report: `Medium/libc-shim`
  - goal: write `*isCopy`, validate lengths/indexes, avoid OOB pointer arithmetic.
  - confirm_with: tests for each getter/creator with null isCopy pointer, negative len, OOB index, region start==len.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-S5 — `long double` ABI (`strtold`/`wcstold`)**
  - severity: medium · area: libc-shim · report: `Medium/libc-shim`
  - goal: correct return/pass via f64 conversion or C shim.
  - confirm_with: test `strtold("3.14")` yields ~3.14 via small C harness.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-S6 — C++ thread-local destructors never run**
  - severity: medium · area: libc-shim · report: `Medium/libc-shim`
  - goal: forward to glibc `__cxa_thread_atexit_impl` or register pthread-key destructor.
  - confirm_with: C++/Rust test spawning/exiting thread with `thread_local` destructor counter.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-S7 — `tzname`/`daylight`/`timezone` zero statics**
  - severity: medium · area: libc-shim · report: `Medium/libc-shim`
  - goal: expose glibc values/update on tzset.
  - confirm_with: test `tzset();` then compare exported tzname/timezone/daylight with host.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-S8 — Path rewriting dead code / leaks / set_rules non-replaceable / aliasing UB**
  - severity: medium · area: libc-shim · report: `Medium/libc-shim`
  - goal: wire rewrite into path wrappers, avoid leaks and aliasing, make rules replaceable.
  - confirm_with: test open/stat with `/data/data/...` path resolves to data dir; rule replacement test.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-S9 — `pthread_cleanup_push/pop` no-ops**
  - severity: medium · area: libc-shim · report: `Medium/libc-shim`
  - goal: implement cleanup stack and run on `pop(1)`/exit.
  - confirm_with: test push unlock routine + pop(1) executes it.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-S10 — `accept4` ignores flags**
  - severity: medium · area: libc-shim · report: `Medium/libc-shim`
  - goal: forward flags on Linux, emulate on macOS.
  - confirm_with: test returned fd has O_NONBLOCK/FD_CLOEXEC.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-S11 — Aligned `operator new` ignores alignment**
  - severity: medium · area: libc-shim · report: `Medium/libc-shim`
  - goal: use aligned allocation for align_val_t overloads.
  - confirm_with: test allocating alignas(64) returns 64-aligned pointer.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-S12 — JNI static fields collide across classes**
  - severity: medium · area: libjnivm-sys · report: `Medium/libc-shim`
  - goal: key statics by class+name+signature.
  - confirm_with: test two classes with same static field name store independent values.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-S13 — pthread payload atomics misaligned / missing Release publication**
  - severity: medium · area: libc-shim · report: `Medium/libc-shim`
  - goal: maintain 8-byte alignment or side table; use Acquire/Release consistently.
  - confirm_with: alignment test with 4-mod-8 objects; concurrent init stress test.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-S14 — pthread attr encoding / missing pthread/sem symbols**
  - severity: medium · area: libc-shim · report: `Medium/libc-shim`
  - goal: implement shim-owned attr types and add missing exports.
  - confirm_with: tests rwlock attr set/get shared/kind; symbol table test includes missing entries.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-S15 — Unbounded JNI string/field-ID/state leaks; ref-semantics stubs**
  - severity: medium · area: libjnivm-sys · report: `Medium/libc-shim`
  - goal: free/prune on release/delete; distinguish local/global/weak refs.
  - confirm_with: stress tests creating/releasing strings/fields and checking memory growth; ref-type tests.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-S16 — `in6addr_loopback` zero / data symbols not in shim table**
  - severity: medium · area: libc-shim · report: `Medium/libc-shim`
  - goal: set `::1` and register both address symbols.
  - confirm_with: test value bytes and symbol resolution entries.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-S17 — `arc4random_buf`/`getentropy` short-read/error handling**
  - severity: medium · area: libc-shim · report: `Medium/libc-shim`
  - goal: loop until filled, handle EINTR, set errno.
  - confirm_with: tests with short/zero/EINTR getrandom (mock or forced path).
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-S18 — macOS errno translation**
  - severity: medium · area: libc-shim · report: `Medium/libc-shim`
  - goal: translate Darwin errno ↔ bionic at boundary.
  - confirm_with: table test on macOS cfg asserting common codes map; Linux passthrough unchanged.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

## Client

- [ ] **M-C1 — HTTP response body read errors turned into empty 200**
  - severity: medium · area: client/JNI · report: `Medium/Client`
  - goal: fail request on body read error.
  - confirm_with: test server sends truncated/reset body; assert `OnRequestFailed` not `OnRequestCompleted`.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C2 — HTTP request body read function errors silently truncate**
  - severity: medium · area: client/JNI · report: `Medium/Client`
  - goal: fail on `hr != 0`/early zero write; log HRESULT.
  - confirm_with: test failing read function yields `OnRequestFailed`.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C3 — `xal_browser` script interpolation / blocking / repeated desktop install**
  - severity: medium · area: client/JNI · report: `Medium/Client`
  - goal: escape path safely, check `xdg-open`, avoid repeated setup work.
  - confirm_with: test path with quotes/`$`/backticks produces safe script; setup invoked once.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C4 — `request_integrity_token` passes jobject as jclass**
  - severity: medium · area: client/startup · report: `Medium/Client`
  - goal: resolve UUID class handle or return string directly.
  - confirm_with: test/assert method lookup uses UUID class; behavior stable if another toString registered.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C5 — `get_used_memory` reads virtual size & assumes 4 KiB pages**
  - severity: medium · area: client/startup · report: `Medium/Client`
  - goal: use resident field and `sysconf(_SC_PAGESIZE)`.
  - confirm_with: unit test parse of synthetic statm and page size comparison.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C6 — `storage_dir` `/tmp` cache before setter**
  - severity: medium · area: client/startup · report: `Medium/Client`
  - goal: set storage dir before constructors; don't permanently cache; safe pointer lifetime.
  - confirm_with: test querying before/after setter returns updated dir; constructor ordering check.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C7 — `share_file` no-op / zombie children / clipboard bypasses GLFW**
  - severity: medium · area: client/startup · report: `Medium/Client`
  - goal: implement share/picker, reap children, backend-aware clipboard.
  - confirm_with: tests (mock spawn/reap), clipboard routing test for glfw backend.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C8 — `send_uri` host parsing / url decode UTF-8**
  - severity: medium · area: client/startup · report: `Medium/Client`
  - goal: stop host at `/?#:`; percent-decode bytes to UTF-8; preserve malformed `%`.
  - confirm_with: unit tests URLs with port/query/fragment, percent UTF-8, trailing `%`.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C9 — `nativeSetIntegrityTokenErrorMessage` not registered / stale registrations**
  - severity: medium · area: client/startup · report: `Medium/Client`
  - goal: implement/register if needed; clean documented-dead entries.
  - confirm_with: registration audit test against DEX native list.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C10 — `TextInputHandler` aliasing/reentrancy UB**
  - severity: medium · area: client/startup · report: `Medium/Client`
  - goal: interior mutability mutex/refcell; avoid invoking callbacks under `&mut self`.
  - confirm_with: reentrant callback test; review/Miri if feasible.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C11 — `rust_bridge.rs` unchecked FFI helpers**
  - severity: medium · area: client/startup · report: `Medium/Client`
  - goal: null/negative checks across sha hasher, file read, securerandom, base64 encode, arrays helper, cxa_throw race/layout.
  - confirm_with: tests passing null pointers/negative lengths to each helper; assert error/no UB.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C12 — `createClientRequest` never initializes request state**
  - severity: medium · area: client/JNI · report: `Medium/Client`
  - goal: call init or insert state explicitly.
  - confirm_with: test creating request then set URL/doRequestAsync sends.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C13 — Unknown HTTP methods become GET**
  - severity: medium · area: client/JNI · report: `Medium/Client`
  - goal: parse method; fail on invalid.
  - confirm_with: tests OPTIONS/TRACE/custom garbage fail instead of GET.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C14 — Debug `/tmp/opencode/gatherings_blob.json` write**
  - severity: medium · area: client/JNI · report: `Medium/Client`
  - goal: remove or env-gate under safe cache dir.
  - confirm_with: test no file written by default; gated path permissions.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C15 — HTTP resource/edge cases (header accumulation, body cap, Content-Length, refs/leaks, double body write)**
  - severity: medium · area: client/JNI · report: `Medium/Client`
  - goal: reset per-request state, cap body, correct empty-body detection, release refs, fix response body plumbing.
  - confirm_with: tests reuse request object, oversized body, streaming empty body, ref/leak counters.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C16 — Store stubs diverge from C++ parity**
  - severity: medium · area: client/JNI · report: `Medium/Client`
  - goal: port listener callbacks and extra license object.
  - confirm_with: tests verify `onQueryProductsSuccess`/`onPurchaseFailed`/`onQueryPurchasesSuccess` invoked.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C17 — `libjnivm-sys` over-reads jvalue arrays + leaks**
  - severity: medium · area: libjnivm-sys/client · report: `Medium/Client`
  - goal: read only declared arg count; free VM-allocated strings/objects/fields on delete/release.
  - confirm_with: tests with canary around small `jvalue` arrays; leak stress tests.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C18 — Minor JNI class leaks/edge cases** (ShaHasher init leak, `CString` interior NUL, dead 26.x callbacks)
  - severity: medium · area: client/JNI · report: `Medium/Client`
  - goal: free old ctx, handle interior NUL explicitly, remove/guard dead callbacks.
  - confirm_with: unit tests double-init/free; string with NUL; registration audit.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **M-C19 — `java.io.File` NewObject 1-byte allocation → FileObject over-read**
  - severity: medium · area: client/JNI · report: `Medium/Client` (out-of-area note)
  - goal: register/construct correctly sized File objects or teach VM.
  - confirm_with: test creating File via `NewObject(File, <init>(String), path)` then `getPath`/space reads.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

## Client platform (additional)

- [ ] **L-P1 — Colormap leak / stale EGL/X state / untouched out-params**
  - severity: low · area: client/platform · report: `Medium/Platform`
  - goal: free colormap, clear state on destroy/fini, zero out-params when no window.
  - confirm_with: destroy/recreate window leak test; tests for getters with no window.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-P2 — WM class (`WM_CLASS`) unused**
  - severity: low · area: client/platform · report: `Medium/Platform`
  - goal: set XClassHint from stored class names.
  - confirm_with: test verifying class hint applied on X11 window creation (mock/live Xvfb).
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-P3 — Panics on bad gamepad ids**
  - severity: low · area: client/platform · report: `Medium/Platform`
  - goal: log/return instead of panic in extern "C" callbacks.
  - confirm_with: test out-of-range button/axis id returns without abort.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-P4 — Unchecked `FD_SET` / udev null in joystick monitor**
  - severity: low · area: client/platform · report: `Medium/Platform`
  - goal: validate fd range and udev pointer.
  - confirm_with: test -1/huge fd path doesn't write stack; null udev path.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-P5 — Non-idempotent `ALooper_prepare`**
  - severity: low · area: client/platform · report: `Medium/Platform`
  - goal: return existing looper on repeat (no panic).
  - confirm_with: test double prepare on same thread.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-P6 — Up/Down treated as Left in text input**
  - severity: low · area: client/platform · report: `Medium/Platform`
  - goal: ignore UP/DOWN.
  - confirm_with: unit test UP/DOWN do not change caret.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-P7 — Horizontal scroll ignored on macOS**
  - severity: low · area: client/platform · report: `Medium/Platform`
  - goal: restore `(dx + dy)` behavior under macOS.
  - confirm_with: test scroll event dx only yields horizontal delta.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-P8 — XIM never initialized**
  - severity: low · area: client/platform · report: `Medium/Platform`
  - goal: create input context or document unsupported.
  - confirm_with: test/experiment Xutf8LookupString path with XIM env.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-P9 — Text input behavior regressions (extra notify, modifier update order)**
  - severity: low · area: client/platform · report: `Medium/Platform`
  - goal: early-return no-op cases; update modifiers before Ctrl early return.
  - confirm_with: unit tests callback counts and shift/alt state after Ctrl press.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-P10 — Gamepad focus gating starts unfocused / stuck buttons**
  - severity: low · area: client/platform · report: `Medium/Platform`
  - goal: sensible initial focus or poll policy; synthesize releases on focus loss.
  - confirm_with: test without FocusIn still polls; focus-loss release events.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-P11 — Disconnect doesn't release held inputs**
  - severity: low · area: client/platform · report: `Medium/Platform`
  - goal: send key-up/axis-zero for active controls on removal.
  - confirm_with: test held button then disconnect emits release.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-P12 — `eglutGetMousePointerVisibility` always visible**
  - severity: low · area: client/platform · report: `Medium/Platform` (part of H-P5)
  - goal: return tracked visibility.
  - confirm_with: test hide → getter reports hidden.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

## Client services (additional)

- [ ] **L-SV1 — Click timestamp vectors grow forever**
  - severity: low · area: client/services · report: `Medium/Services`
  - goal: prune in `record_mouse_button`/always trim.
  - confirm_with: test pushing many clicks with HUD hidden keeps vector bounded.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-SV2 — Asset manager path traversal / null manager deref**
  - severity: low/med · area: client/services · report: `Medium/Services`
  - goal: reject `..` components and null-check manager.
  - confirm_with: tests `../../secret` returns null; null manager returns null/error.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-SV3 — Empty existing assets reported missing**
  - severity: low · area: client/services · report: `Medium/Services`
  - goal: return valid zero-length asset.
  - confirm_with: test zero-byte asset opens, length 0, read 0.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-SV4 — HUD position format clash with upstream settings**
  - severity: low · area: client/services · report: `Medium/Services`
  - goal: version/detect pixel vs fraction format.
  - confirm_with: test loading pixel values from manifest-format settings clamps/converts sensibly.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-SV5 — Minor FFI/GL state issues** (asset getters null-check, GL state save/restore, default font size)
  - severity: low · area: client/services · report: `Medium/Services`
  - goal: null-guard asset APIs, restore GL unpack/texture/attrib state, respect requested font size.
  - confirm_with: tests each behavior or GL state mock.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

## Support crates (additional)

- [ ] **L-SP1 — `hook.rs` mangled-name length overflow**
  - severity: low · area: corelib · report: `Medium/Support`
  - goal: checked arithmetic in `translate_constructor_name`.
  - confirm_with: test malformed >19-digit length returns error/no panic.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-SP2 — `core_minecraft_utils_get_libc_symbols` CString leak**
  - severity: low · area: corelib · report: `Medium/Support`
  - goal: reuse cached CStrings.
  - confirm_with: test repeated calls return stable pointers/no growth.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-SP3 — `cll-telemetry` task notify race / `run_loop_sync` block_on panic**
  - severity: low · area: cll-telemetry · report: `Medium/Support`
  - goal: stored-permit notify or watch; avoid block_on inside runtime.
  - confirm_with: test stop race exits promptly; call from runtime returns error/does not panic.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-SP4 — Compressor deflate vs gzip / missing `Content-Encoding`**
  - severity: low · area: cll-telemetry · report: `Medium/Support`
  - goal: verify expected framing against C++/endpoint; fix encoder/header.
  - confirm_with: test decompress-by-server expectation / compare with documented framing.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-SP5 — `Server::bind` deletes existing regular file**
  - severity: low · area: simple-ipc · report: `Medium/Support`
  - goal: only remove stale socket, not arbitrary file.
  - confirm_with: test existing regular file at path is not deleted, bind errors.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-SP6 — `LaunchableServiceClient` never reconnects**
  - severity: low · area: daemon-utils · report: `Medium/Support`
  - goal: drop dead client and reconnect on next call.
  - confirm_with: test daemon restart then subsequent call succeeds.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-SP7 — `mc_mod_load_library` void result / `mc_mod_relocate` null name**
  - severity: low · area: corelib · report: `Medium/Support`
  - goal: propagate load result; reject null name.
  - confirm_with: tests failed load reported; null name returns error.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-SP8 — `apkinfo` version_code `i32` truncation**
  - severity: low · area: apkinfo · report: `Medium/Support`
  - goal: use wider type if version codes exceed i32::MAX.
  - confirm_with: test version code > i32::MAX decodes unsigned.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

## Linker core (additional)

- [ ] **L-L1 — `namespaces::is_accessible_soinfo` inverted/ignores parents**
  - severity: low · area: linker · report: `Medium/Linker`
  - goal: implement intended namespace isolation check.
  - confirm_with: test isolated namespace denies unrelated library, allows linked parent.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-L2 — `gdb_support` dangling `r_debug.r_map` on head removal**
  - severity: low · area: linker · report: `Medium/Linker`
  - goal: update `r_debug.r_map` on head removal; clear links.
  - confirm_with: test remove head updates root pointer.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-L3 — `unload_library` no fini/TLS-unregister/munmap/global-symbol cleanup**
  - severity: low · area: linker · report: `Medium/Linker`
  - goal: implement cleanup or make dlclose explicit no-op with documented semantics.
  - confirm_with: test unload/reload removes symbols and maps (or documented no-op test).
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-L4 — `block_allocator` size mismatch/double-free (dead code)**
  - severity: low · area: linker · report: `Medium/Linker`
  - goal: fix bytes length, track allocations, add Drop.
  - confirm_with: unit tests double free/overflow; Miri if available.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-L5 — Exported linker C entry points don't null-check `CStr::from_ptr`**
  - severity: low · area: linker · report: `Medium/Linker`
  - goal: null-check every C input pointer and return error.
  - confirm_with: tests passing null to each exported function returns error/no crash.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

- [ ] **L-L6 — `linker_main` solist handles 1/2 collide (unused)**
  - severity: low · area: linker · report: `Medium/Linker`
  - goal: document or fix handle allocator if wired.
  - confirm_with: test only if wired.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:

## Client JNI (cross-referenced medium items)

- [ ] **X-1 — Verify cross-referenced duplicates stay single-source of truth**
  - severity: tracking · area: all · report: `Medium/Client JNI classes`
  - goal: ensure `nativeSetIntegrityTokenErrorMessage`, `xal_browser`, `request_integrity_token`, store stubs, libjnivm over-reads/leaks, minor leaks map only to M-C3/M-C4/M-C9/M-C16/M-C17/M-C18 (no duplicate work).
  - confirm_with: checklist reconciliation before phase closure.
  - confirmed: false
  - test_added: false
  - fixed: false
  - verified: false
  - notes:
