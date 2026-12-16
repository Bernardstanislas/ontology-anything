//! HWP 5.0 and HWPX documents built in memory and read into located segments.

mod fixtures;

use fixtures::HwpOpts;
use oa_convert::{convert, sniff, Error, Format, Locator, Role};

const PARAS: &[(&str, &str)] = &[
    ("Outline1", "사업 개요"),
    ("", "Alice Park leads Project Atlas."),
    ("Outline2", "Budget"),
    ("", "Bob Lee\treviews the 예산."),
];
const TABLE: &[&[&str]] = &[&["이름", "역할"], &["Bob Lee", "Reviewer"]];

fn check_blocks(doc: &oa_convert::Document) {
    let got: Vec<(Role, Option<u8>, String, String)> = doc
        .segments
        .iter()
        .map(|s| {
            (
                s.role,
                s.level,
                s.locator.describe(),
                s.as_text().unwrap().to_string(),
            )
        })
        .collect();
    let want = [
        (
            Role::Heading,
            Some(1),
            "paragraph 1".to_string(),
            "사업 개요".to_string(),
        ),
        (
            Role::Body,
            None,
            "paragraph 2, 사업 개요".into(),
            "Alice Park leads Project Atlas.".into(),
        ),
        (
            Role::Heading,
            Some(2),
            "paragraph 3".into(),
            "Budget".into(),
        ),
        (
            Role::Body,
            None,
            "paragraph 4, Budget".into(),
            "Bob Lee\treviews the 예산.".into(),
        ),
        (
            Role::Table,
            None,
            "paragraph 5, Budget".into(),
            "이름 | 역할".into(),
        ),
        (
            Role::Table,
            None,
            "paragraph 6, Budget".into(),
            "Bob Lee | Reviewer".into(),
        ),
    ];
    assert_eq!(got[..want.len().min(got.len())], want[..], "{got:#?}");
    assert!(
        !got.iter().any(|g| g.3.contains("Page header")),
        "page headers are skipped"
    );
}

#[test]
fn hwpx_keeps_paragraphs_outline_headings_and_table_rows() {
    let data = fixtures::hwpx("Atlas 보고서", PARAS, TABLE);
    assert_eq!(sniff(&data), Some(Format::Hwpx));
    let doc = convert(&data, None).unwrap();
    assert_eq!(doc.format, Format::Hwpx);
    assert_eq!(doc.title.as_deref(), Some("Atlas 보고서"));
    check_blocks(&doc);
    assert_eq!(doc.segments.len(), 6);
    assert!(doc.warnings.is_empty(), "{:?}", doc.warnings);
}

#[test]
fn hwpx_line_breaks_and_damaged_sections() {
    let data = fixtures::hwpx("t", &[("", "first line\nsecond line")], &[]);
    let doc = convert(&data, None).unwrap();
    assert_eq!(doc.segments[0].as_text(), Some("first line\nsecond line"));
    assert_eq!(
        doc.segments[0].locator,
        Locator {
            paragraph: Some(1),
            ..Locator::default()
        }
    );

    // A ZIP that is not HWPX (or anything else) stays unsupported.
    let plain = fixtures::zip_of(&[("a.txt", "x".into())]);
    assert!(matches!(convert(&plain, None), Err(Error::Unsupported)));
}

#[test]
fn hwp5_uncompressed_in_the_mini_stream() {
    let data = fixtures::hwp5(PARAS, TABLE, HwpOpts::default());
    assert_eq!(sniff(&data), Some(Format::Hwp));
    let doc = convert(&data, None).unwrap();
    assert_eq!(doc.format, Format::Hwp);
    check_blocks(&doc);
    assert_eq!(doc.segments.len(), 6);
    assert!(doc.warnings.is_empty(), "{:?}", doc.warnings);
}

#[test]
fn hwp5_compressed_and_large_sections() {
    for opts in [
        HwpOpts {
            compressed: true,
            ..HwpOpts::default()
        },
        HwpOpts {
            large: true,
            ..HwpOpts::default()
        },
        HwpOpts {
            compressed: true,
            large: true,
            ..HwpOpts::default()
        },
    ] {
        let data = fixtures::hwp5(PARAS, TABLE, opts);
        let doc = convert(&data, None).unwrap();
        check_blocks(&doc);
        let last = doc.segments.last().unwrap();
        if opts.large {
            assert_eq!(doc.segments.len(), 86);
            assert_eq!(
                last.as_text(),
                Some("Filler paragraph number 79 keeps the section large.")
            );
            assert_eq!(last.locator.paragraph, Some(86));
        } else {
            assert_eq!(doc.segments.len(), 6);
        }
    }
}

#[test]
fn hwp5_password_and_damage_give_clear_errors() {
    let data = fixtures::hwp5(
        PARAS,
        &[],
        HwpOpts {
            password: true,
            ..HwpOpts::default()
        },
    );
    let err = convert(&data, None).unwrap_err();
    assert!(
        matches!(err, Error::Protected { format: "hwp", .. }),
        "{err}"
    );
    assert!(err.to_string().contains("password"), "{err}");

    let mut data = fixtures::hwp5(PARAS, TABLE, HwpOpts::default());
    data.truncate(700);
    assert!(convert(&data, Some("hwp")).is_err());
    // A sector chain that points at itself fails instead of looping.
    let mut data = fixtures::hwp5(
        PARAS,
        TABLE,
        HwpOpts {
            large: true,
            ..HwpOpts::default()
        },
    );
    let fat_sector = u32::from_le_bytes(data[0x4C..0x50].try_into().unwrap()) as usize;
    let at = (fat_sector + 1) * 512;
    data[at..at + 4].copy_from_slice(&0u32.to_le_bytes());
    assert!(convert(&data, None).is_err());
}

#[test]
fn sniff_hwp_needs_the_file_header_and_hints_resolve() {
    // A compound file without the HWP FileHeader is not HWP: one with a WordDocument
    // stream is a Word 97-2003 .doc.
    let other = fixtures::cfb(&[("WordDocument", vec![1, 2, 3])]);
    assert_eq!(sniff(&other), Some(Format::Doc));
    let unknown = fixtures::cfb(&[("Contents", vec![1, 2, 3])]);
    assert_eq!(sniff(&unknown), None);
    assert_eq!(Format::from_extension("HWP"), Some(Format::Hwp));
    assert_eq!(Format::from_extension(".hwpx"), Some(Format::Hwpx));
    assert_eq!(Format::from_mime("application/x-hwp"), Some(Format::Hwp));
    assert_eq!(
        Format::from_mime("application/haansofthwp"),
        Some(Format::Hwp)
    );
    assert_eq!(Format::from_mime("application/hwp+zip"), Some(Format::Hwpx));
    assert_eq!(
        Format::from_mime("application/vnd.hancom.hwpx"),
        Some(Format::Hwpx)
    );
}
