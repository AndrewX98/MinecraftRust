//! C5 repro: malformed/truncated AXML input panics or slices out of bounds
//! instead of returning errors/defaults.
//!
//! Covered paths from `crates/axml-parser/src/lib.rs`:
//!  - `AXMLFile::new` with `total_size = 0` reads `read_u32(data, 12)` on an
//!    empty slice.
//!  - A truncated StringPool chunk header is read past the end of the file.
//!  - `get_string` with an out-of-range string offset slices `&data[offset..]`.
//!  - `decode_utf16` with a 4-byte `0x7fff` long-length prefix reads 6 bytes.
//!  - StartElement accessors trust attacker-controlled `attr_start`/
//!    `attribute_count`/`header_size` and panic on out-of-range reads.

use std::panic::{catch_unwind, AssertUnwindSafe};

use axml_parser::{AXMLFile, EventType};

fn no_panic<T>(f: impl FnOnce() -> T) -> Result<T, String> {
    match catch_unwind(AssertUnwindSafe(f)) {
        Ok(v) => Ok(v),
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "<non-string panic payload>".to_string()
            };
            Err(msg)
        }
    }
}

fn expect_no_panic<T>(label: &str, f: impl FnOnce() -> T) -> T {
    match no_panic(f) {
        Ok(v) => v,
        Err(msg) => panic!("C5 reproduced: {} panicked: {}", label, msg),
    }
}

fn push_chunk_header(v: &mut Vec<u8>, ty: u16, header_size: u16, size: u32) {
    v.extend_from_slice(&ty.to_le_bytes());
    v.extend_from_slice(&header_size.to_le_bytes());
    v.extend_from_slice(&size.to_le_bytes());
}

fn xml_with(body: &[u8]) -> Vec<u8> {
    let total = 8 + body.len();
    let mut v = Vec::with_capacity(total);
    push_chunk_header(&mut v, 3, 8, total as u32);
    v.extend_from_slice(body);
    v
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

/// Build a single-string UTF-16 string pool chunk whose fields are laid out so
/// both the current implementation's field offsets and the standard AXML
/// offsets resolve the string data at the same file offset (D = 40 for a
/// 1-string pool starting at file offset 8).
fn utf16_pool_with_string_data(string_data: &[u8], offset_entry: u32) -> Vec<u8> {
    let strings_rel = 32u32; // 28-byte header + one 4-byte offset entry
    let d = 8u32 + strings_rel; // absolute file offset of string data
    let pool_size = 28 + 4 + string_data.len();
    let mut p = Vec::new();
    push_chunk_header(&mut p, 1, 28, pool_size as u32);
    p.extend_from_slice(&1u32.to_le_bytes()); // string_count
    p.extend_from_slice(&0u32.to_le_bytes()); // style_count (buggy code reads this as flags -> UTF-16)
    p.extend_from_slice(&d.to_le_bytes()); // flags field (buggy code reads this as strings_start -> D)
    p.extend_from_slice(&strings_rel.to_le_bytes()); // standard strings_start
    p.extend_from_slice(&0u32.to_le_bytes()); // styles_start
    p.extend_from_slice(&offset_entry.to_le_bytes());
    p.extend_from_slice(string_data);
    p
}

fn start_element_chunk(header_size: u16, name_index: u32, attr_start: u16, attr_count: u16) -> Vec<u8> {
    let mut elem = Vec::new();
    push_chunk_header(&mut elem, 0x102, header_size, 36);
    elem.extend_from_slice(&0u32.to_le_bytes()); // line
    elem.extend_from_slice(&0u32.to_le_bytes()); // comment
    elem.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // ns
    elem.extend_from_slice(&name_index.to_le_bytes()); // name
    elem.extend_from_slice(&attr_start.to_le_bytes()); // attr_start
    elem.extend_from_slice(&20u16.to_le_bytes()); // attr_size
    elem.extend_from_slice(&attr_count.to_le_bytes()); // attr_count
    elem.extend_from_slice(&0u16.to_le_bytes()); // id
    elem.extend_from_slice(&0u16.to_le_bytes()); // class
    elem.extend_from_slice(&0u16.to_le_bytes()); // style
    elem
}

#[test]
fn axml_new_total_size_zero_does_not_panic() {
    let data = [0x03u8, 0x00, 0x08, 0x00, 0x00, 0x00, 0x00, 0x00];
    let res = expect_no_panic("AXMLFile::new(total_size=0)", || AXMLFile::new(&data));
    assert!(
        res.is_err(),
        "C5 reproduced: AXMLFile::new accepted total_size=0 instead of returning Err"
    );
}

#[test]
fn truncated_string_pool_header_does_not_panic() {
    let mut data = Vec::new();
    push_chunk_header(&mut data, 3, 8, 20);
    // Child at offset 8 claims to be a string pool but is truncated before its
    // flags field (StringPool::new reads header_offset + 12 = 20).
    push_chunk_header(&mut data, 1, 8, 12);
    data.resize(20, 0);

    let res = expect_no_panic("AXMLFile::new(truncated string pool header)", || {
        AXMLFile::new(&data)
    });
    assert!(
        res.is_err(),
        "C5 reproduced: AXMLFile::new accepted a truncated string pool header instead of Err"
    );
}

#[test]
fn string_pool_out_of_range_offset_does_not_panic() {
    let pool = utf16_pool_with_string_data(&utf16_string("manifest"), 0xFFFF);
    let xml = xml_with(&pool);
    let file = match expect_no_panic("AXMLFile::new(out-of-range string offset)", || {
        AXMLFile::new(&xml)
    }) {
        Ok(f) => f,
        Err(_) => return, // rejecting the malformed fixture with Err is acceptable
    };

    let s = expect_no_panic("StringPool::get_string(out-of-range offset)", || {
        file.string_pool().get_string(0)
    });
    assert!(
        s.is_empty(),
        "C5 reproduced: out-of-range string offset returned {:?} instead of empty",
        s
    );
}

#[test]
fn decode_utf16_truncated_long_length_does_not_panic() {
    // Exactly 4 bytes: long-length marker 0x7fff, but the 4-byte length needs
    // bytes 2..6 (the slice is only 4 bytes long).
    let data = [0xffu8, 0x7f, 0x00, 0x00];
    let pool = utf16_pool_with_string_data(&data, 0);
    let xml = xml_with(&pool);
    let file = match expect_no_panic("AXMLFile::new(utf16 long-length fixture)", || {
        AXMLFile::new(&xml)
    }) {
        Ok(f) => f,
        Err(_) => return, // rejecting the malformed fixture with Err is acceptable
    };

    let s = expect_no_panic("StringPool::get_string(truncated 0x7fff length)", || {
        file.string_pool().get_string(0)
    });
    assert!(
        s.is_empty(),
        "C5 reproduced: truncated UTF-16 long-length string returned {:?} instead of empty",
        s
    );
}

#[test]
fn start_element_out_of_range_attribute_does_not_panic() {
    let mut body = utf16_pool_with_string_data(&utf16_string("manifest"), 0);
    body.extend_from_slice(&start_element_chunk(16, 0, 20, 0xFFFF));
    let xml = xml_with(&body);

    let file = match expect_no_panic("AXMLFile::new(inflated attr count)", || AXMLFile::new(&xml))
    {
        Ok(f) => f,
        Err(_) => return, // rejecting the malformed fixture with Err is acceptable
    };
    let mut parser = file.parser();
    if !parser.next() {
        return; // rejecting/skipping the malformed chunk is acceptable
    }
    assert_eq!(parser.event_type(), EventType::StartElement);

    let name = expect_no_panic("get_element_attribute_name(0) out-of-range", || {
        parser.get_element_attribute_name(0)
    });
    assert!(
        name.is_empty(),
        "C5 reproduced: out-of-range attribute read returned {:?} instead of empty",
        name
    );
}

#[test]
fn start_element_inflated_header_size_does_not_panic() {
    let mut body = utf16_pool_with_string_data(&utf16_string("manifest"), 0);
    body.extend_from_slice(&start_element_chunk(0xFFFF, 0, 20, 0));
    let xml = xml_with(&body);

    let file = match expect_no_panic("AXMLFile::new(inflated header_size)", || AXMLFile::new(&xml))
    {
        Ok(f) => f,
        Err(_) => return, // rejecting the malformed fixture with Err is acceptable
    };
    let mut parser = file.parser();
    if !parser.next() {
        return; // rejecting/skipping the malformed chunk is acceptable
    }

    let name = expect_no_panic("get_element_name(inflated header_size)", || {
        parser.get_element_name()
    });
    assert!(
        name.is_empty(),
        "C5 reproduced: accessor with inflated header_size returned {:?} instead of empty",
        name
    );
}
