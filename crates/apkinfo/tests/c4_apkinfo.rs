//! C4 repro through `ApkInfo::from_xml`: on the real 1.26.20 manifest the
//! parser state machine skips the `manifest` StartElement, so ApkInfo comes
//! back with empty package/version fields.

use axml_parser::AXMLFile;

const REAL_MANIFEST: &[u8] = include_bytes!("../../axml-parser/tests/fixtures/android_manifest_1_26_20.xml");

#[test]
fn apkinfo_parses_real_manifest() {
    let file = AXMLFile::new(REAL_MANIFEST).expect("real manifest header should parse");
    let mut parser = file.parser();
    let info = apkinfo::ApkInfo::from_xml(&mut parser);

    assert!(
        !info.package.is_empty(),
        "C4 reproduced: ApkInfo.package is empty for the real 1.26.20 manifest (info={:?})",
        info
    );
    assert_ne!(
        info.version_code, 0,
        "C4 reproduced: ApkInfo.version_code is 0 for the real 1.26.20 manifest (info={:?})",
        info
    );
    assert!(
        !info.version_name.is_empty(),
        "C4 reproduced: ApkInfo.version_name is empty for the real 1.26.20 manifest (info={:?})",
        info
    );
}
