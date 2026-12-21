//! C5 repro through `ApkInfo::from_xml`: a malformed manifest whose
//! StartElement advertises `attribute_count = 0xffff` without attribute bytes
//! makes `get_element_attribute` panic with an out-of-bounds read instead of
//! yielding defaults/errors.

use std::panic::{catch_unwind, AssertUnwindSafe};

use axml_parser::AXMLFile;

fn push_chunk_header(v: &mut Vec<u8>, ty: u16, header_size: u16, size: u32) {
    v.extend_from_slice(&ty.to_le_bytes());
    v.extend_from_slice(&header_size.to_le_bytes());
    v.extend_from_slice(&size.to_le_bytes());
}

fn utf16_string(s: &str) -> Vec<u8> {
    let units: Vec<u16> = s.encode_utf16().collect();
    let mut v = Vec::new();
    v.extend_from_slice(&((units.len() as u16) + 1).to_le_bytes());
    for u in units {
        v.extend_from_slice(&u.to_le_bytes());
    }
    v.extend_from_slice(&0u16.to_le_bytes());
    v
}

/// One-string UTF-16 string pool with "manifest"; layout resolves the string
/// data at file offset 40 for both current and standard field offsets.
fn utf16_manifest_pool() -> Vec<u8> {
    let string_data = utf16_string("manifest");
    let strings_rel = 32u32;
    let d = 8u32 + strings_rel; // 40
    let pool_size = 28 + 4 + string_data.len();
    let mut p = Vec::new();
    push_chunk_header(&mut p, 1, 28, pool_size as u32);
    p.extend_from_slice(&1u32.to_le_bytes()); // string_count
    p.extend_from_slice(&0u32.to_le_bytes()); // style_count (buggy code reads as flags -> UTF-16)
    p.extend_from_slice(&d.to_le_bytes()); // flags field (buggy code reads as strings_start -> D)
    p.extend_from_slice(&strings_rel.to_le_bytes()); // standard strings_start
    p.extend_from_slice(&0u32.to_le_bytes()); // styles_start
    p.extend_from_slice(&0u32.to_le_bytes()); // offset[0] = 0
    p.extend_from_slice(&string_data);
    p
}

/// AXML with a `manifest` StartElement claiming 0xffff attributes but with no
/// attribute bytes following the 20-byte node header.
fn malformed_manifest() -> Vec<u8> {
    let mut body = utf16_manifest_pool();
    let mut elem = Vec::new();
    push_chunk_header(&mut elem, 0x102, 16, 36);
    elem.extend_from_slice(&0u32.to_le_bytes()); // line
    elem.extend_from_slice(&0u32.to_le_bytes()); // comment
    elem.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // ns
    elem.extend_from_slice(&0u32.to_le_bytes()); // name -> "manifest"
    elem.extend_from_slice(&20u16.to_le_bytes()); // attr_start
    elem.extend_from_slice(&20u16.to_le_bytes()); // attr_size
    elem.extend_from_slice(&0xffffu16.to_le_bytes()); // attr_count
    elem.extend_from_slice(&0u16.to_le_bytes()); // id
    elem.extend_from_slice(&0u16.to_le_bytes()); // class
    elem.extend_from_slice(&0u16.to_le_bytes()); // style
    body.extend_from_slice(&elem);

    let total = 8 + body.len();
    let mut doc = Vec::with_capacity(total);
    push_chunk_header(&mut doc, 3, 8, total as u32);
    doc.extend_from_slice(&body);
    doc
}

#[test]
fn apkinfo_malformed_attribute_count_does_not_panic() {
    let data = malformed_manifest();
    let file = match AXMLFile::new(&data) {
        Ok(f) => f,
        Err(_) => return, // rejecting the malformed fixture with Err is acceptable
    };
    let mut parser = file.parser();
    let result = catch_unwind(AssertUnwindSafe(|| apkinfo::ApkInfo::from_xml(&mut parser)));
    match result {
        Ok(info) => {
            // Defaults/partial info are acceptable; the key contract is no panic.
            let _ = info;
        }
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "<non-string panic payload>".to_string()
            };
            panic!(
                "C5 reproduced: ApkInfo::from_xml panicked on a manifest with inflated \
                 attribute_count: {}",
                msg
            );
        }
    }
}
