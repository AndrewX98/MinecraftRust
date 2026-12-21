//! C2 repro: `linker_rust_get_library_name` is documented as returning a
//! stable NUL-terminated soname, but it returns `soinfo.name.as_ptr()` — the
//! bytes of a Rust `String` with no NUL terminator. C consumers (notably
//! `mcpelauncher_dispatch_dladdr` -> `mcpelauncher_dispatch_dlopen` ->
//! `linker_rust_find_library` -> `CStr::from_ptr`) then read past the
//! allocation looking for a NUL byte.
//!
//! To make the missing terminator observable deterministically (without
//! relying on whatever uninitialized heap bytes happen to follow the String),
//! this test binary installs a `#[global_allocator]` that backs every
//! allocation with an `mmap` region whose trailing bytes are filled with
//! `0xAA` and that maps a generous amount of extra padding after the requested
//! size. A correct C string has `0x00` at `ptr[name.len()]`; the buggy
//! `String::as_ptr()` buffer has allocator padding (`0xAA`) there.

use std::alloc::{GlobalAlloc, Layout};
use std::collections::HashMap;
use std::ffi::CStr;
use std::os::raw::c_char;
use std::ptr;

struct FillAlloc;

const FILL: u8 = 0xAA;

unsafe impl GlobalAlloc for FillAlloc {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        if layout.size() == 0 {
            return layout.align() as *mut u8;
        }
        let align = layout.align().max(16);
        let extra = 4096usize;
        let total = match 16usize
            .checked_add(align)
            .and_then(|v| v.checked_add(layout.size()))
            .and_then(|v| v.checked_add(extra))
        {
            Some(v) => (v + 4095) & !4095,
            None => return ptr::null_mut(),
        };
        let base = unsafe {
            libc::mmap(
                ptr::null_mut(),
                total,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if base == libc::MAP_FAILED {
            return ptr::null_mut();
        }
        // Fill the entire mapping with a nonzero pattern so any read past the
        // requested length observes 0xAA instead of accidental zeroes.
        unsafe { ptr::write_bytes(base as *mut u8, FILL, total) };
        let raw = base as usize + 16;
        let aligned = (raw + align - 1) & !(align - 1);
        // Store mapping base + length immediately before the returned pointer.
        let hdr = (aligned - 16) as *mut usize;
        unsafe {
            hdr.write(base as usize);
            hdr.add(1).write(total);
        }
        aligned as *mut u8
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        if layout.size() == 0 {
            return layout.align() as *mut u8;
        }
        let p = unsafe { self.alloc(layout) };
        if !p.is_null() {
            unsafe { ptr::write_bytes(p, 0, layout.size()) };
        }
        p
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        if layout.size() == 0 || ptr.is_null() {
            return;
        }
        let hdr = (ptr as usize - 16) as *const usize;
        let base = unsafe { *hdr };
        let total = unsafe { *hdr.add(1) };
        unsafe { libc::munmap(base as *mut libc::c_void, total) };
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        if new_size == 0 {
            unsafe { self.dealloc(ptr, layout) };
            return layout.align() as *mut u8;
        }
        let new_layout = unsafe { Layout::from_size_align_unchecked(new_size, layout.align()) };
        let new_ptr = unsafe { self.alloc(new_layout) };
        if !new_ptr.is_null() {
            if !ptr.is_null() && layout.size() > 0 {
                let copy = layout.size().min(new_size);
                unsafe { ptr::copy_nonoverlapping(ptr, new_ptr, copy) };
                unsafe { self.dealloc(ptr, layout) };
            }
        }
        new_ptr
    }
}

#[global_allocator]
static GLOBAL: FillAlloc = FillAlloc;

#[test]
fn c2_library_name_is_nul_terminated() {
    linker::init();

    // Choose a distinctive library name. register_stub normalizes the name and
    // stores it in SoInfo.name as a Rust String (no NUL terminator).
    let name = format!("libc2nul_{}.so", "x".repeat(40));
    let handle = linker::register_stub(&name, &HashMap::new());
    assert_ne!(handle, 0, "register_stub returned handle 0");

    let ptr = unsafe { linker::linker_rust_get_library_name(handle) };
    assert!(
        !ptr.is_null(),
        "linker_rust_get_library_name returned null for a registered library"
    );

    // Safe to read name.len()+1 bytes: our allocator maps 4096+ bytes of 0xAA
    // padding after every allocation, so even the unterminated String buffer
    // stays within a readable mapping.
    let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, name.len() + 1) };
    assert_eq!(
        &bytes[..name.len()],
        name.as_bytes(),
        "returned library name bytes do not match the registered name"
    );
    assert_eq!(
        bytes[name.len()],
        0,
        "C2 reproduced: linker_rust_get_library_name returned a buffer without a NUL terminator \
         (byte at offset {} is 0x{:02x}, expected 0). String::as_ptr() is not a C string.",
        name.len(),
        bytes[name.len()]
    );

    // Also exercise the documented C-string contract directly: a consumer
    // calling CStr::from_ptr must get exactly the library name.
    let cstr = unsafe { CStr::from_ptr(ptr as *const c_char) };
    assert_eq!(
        cstr.to_str().unwrap(),
        name,
        "CStr view of linker_rust_get_library_name does not match the library name"
    );
}
