//! C4 repro: the AXML parser state machine skips StartElement/StartNamespace
//! chunks and never emits EndElement/EndNamespace events (the `event_type` set
//! by `increment_iterator` is overwritten by `next()` from the next chunk
//! header, and unknown chunks like the real manifest's 0x180 are reported as
//! StartElement).

use axml_parser::{AXMLFile, EventType};

const REAL_MANIFEST: &[u8] = include_bytes!("fixtures/android_manifest_1_26_20.xml");

fn push_chunk_header(v: &mut Vec<u8>, ty: u16, header_size: u16, size: u32) {
    v.extend_from_slice(&ty.to_le_bytes());
    v.extend_from_slice(&header_size.to_le_bytes());
    v.extend_from_slice(&size.to_le_bytes());
}

/// Minimal AXML with an empty string pool and a realistic chunk stream:
/// unknown 0x180, StartNamespace (0x100), StartElement (0x102), EndElement
/// (0x103), EndNamespace (0x101).
fn crafted_manifest_with_unknown_chunk() -> Vec<u8> {
    let mut body = Vec::new();

    // String pool chunk (type 1, header_size 28, empty pool).
    let mut pool = Vec::new();
    push_chunk_header(&mut pool, 1, 28, 28);
    pool.extend_from_slice(&0u32.to_le_bytes()); // string_count
    pool.extend_from_slice(&0u32.to_le_bytes()); // style_count
    pool.extend_from_slice(&0u32.to_le_bytes()); // flags
    pool.extend_from_slice(&28u32.to_le_bytes()); // strings_start
    pool.extend_from_slice(&0u32.to_le_bytes()); // styles_start
    body.extend_from_slice(&pool);

    // Unknown chunk type 0x180 (8-byte header + 4 bytes payload).
    push_chunk_header(&mut body, 0x180, 8, 12);
    body.extend_from_slice(&0u32.to_le_bytes());

    // StartNamespace: 16-byte header + prefix/url u32s.
    push_chunk_header(&mut body, 0x100, 16, 24);
    body.extend_from_slice(&0u32.to_le_bytes()); // line
    body.extend_from_slice(&0u32.to_le_bytes()); // comment
    body.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // prefix
    body.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // url

    // StartElement: 16-byte header + 20-byte node data (no attributes).
    push_chunk_header(&mut body, 0x102, 16, 36);
    body.extend_from_slice(&0u32.to_le_bytes()); // line
    body.extend_from_slice(&0u32.to_le_bytes()); // comment
    body.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // ns
    body.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // name
    body.extend_from_slice(&20u16.to_le_bytes()); // attr_start
    body.extend_from_slice(&20u16.to_le_bytes()); // attr_size
    body.extend_from_slice(&0u16.to_le_bytes()); // attr_count
    body.extend_from_slice(&0u16.to_le_bytes()); // id
    body.extend_from_slice(&0u16.to_le_bytes()); // class
    body.extend_from_slice(&0u16.to_le_bytes()); // style

    // EndElement: 16-byte header + 8 bytes (ns, name).
    push_chunk_header(&mut body, 0x103, 16, 24);
    body.extend_from_slice(&0u32.to_le_bytes()); // line
    body.extend_from_slice(&0u32.to_le_bytes()); // comment
    body.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // ns
    body.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // name

    // EndNamespace: 16-byte header + 8 bytes (prefix, url).
    push_chunk_header(&mut body, 0x101, 16, 24);
    body.extend_from_slice(&0u32.to_le_bytes()); // line
    body.extend_from_slice(&0u32.to_le_bytes()); // comment
    body.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // prefix
    body.extend_from_slice(&0xffff_ffffu32.to_le_bytes()); // url

    let total = 8 + body.len();
    let mut doc = Vec::with_capacity(total);
    push_chunk_header(&mut doc, 3, 8, total as u32);
    doc.extend_from_slice(&body);
    doc
}

#[test]
fn crafted_manifest_emits_all_element_and_namespace_events() {
    let data = crafted_manifest_with_unknown_chunk();
    let file = AXMLFile::new(&data).expect("crafted AXML header should parse");
    let mut parser = file.parser();
    let mut events = Vec::new();
    while parser.next() {
        events.push(parser.event_type());
    }
    assert_eq!(
        events,
        vec![
            EventType::StartNamespace,
            EventType::StartElement,
            EventType::EndElement,
            EventType::EndNamespace,
        ],
        "C4 reproduced: parser skipped/overwrote chunk events (unknown 0x180 should be skipped, \
         StartElement/EndElement/EndNamespace must be emitted)"
    );
}

#[test]
fn real_manifest_emits_balanced_start_and_end_events() {
    let file = AXMLFile::new(REAL_MANIFEST).expect("real 1.26.20 manifest header should parse");
    let mut parser = file.parser();
    let mut events = Vec::new();
    while parser.next() {
        events.push(parser.event_type());
    }
    assert!(!events.is_empty(), "parser emitted no events for the real manifest");
    assert_eq!(
        events[0],
        EventType::StartNamespace,
        "C4 reproduced: first event after skipping the unknown 0x180 chunk must be \
         StartNamespace, got {:?} (first events: {:?})",
        events[0],
        &events[..events.len().min(8)]
    );
    assert_eq!(
        events.get(1).copied(),
        Some(EventType::StartElement),
        "second event must be StartElement (manifest); first events: {:?}",
        &events[..events.len().min(8)]
    );
    let start_count = events.iter().filter(|&&e| e == EventType::StartElement).count();
    let end_count = events.iter().filter(|&&e| e == EventType::EndElement).count();
    assert!(
        events.contains(&EventType::EndElement),
        "C4 reproduced: parser never emitted any EndElement event (events: {:?})",
        &events[..events.len().min(8)]
    );
    assert!(
        start_count >= 50,
        "expected many StartElement events for the real manifest, got {}",
        start_count
    );
    assert_eq!(
        start_count, end_count,
        "StartElement/EndElement events should be balanced (start={}, end={})",
        start_count, end_count
    );
    assert_eq!(
        events.last().copied(),
        Some(EventType::EndNamespace),
        "last event should be EndNamespace"
    );
}
