//! Photos, audio and video read without a model from their embedded metadata (EXIF and
//! GPS, ID3, MP4 `ilst`): a folder of two photos from one camera, an MP3 and an M4A
//! becomes `Photo`/`Recording` nodes linked to one `Device`, a `Place`, `Person`s, an
//! `Album` and a `Genre`, each fact citing its tag (`exif:IFD0/Model`, `id3:TPE1`) as
//! `pointer`, in all seven output formats. `--no-location` leaves no position anywhere,
//! and a picture with no metadata gives a warning and an empty result. Every file is
//! built here as bytes; offline, no API key.
#![cfg(feature = "documents")]

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

use serde_json::Value;

use ontology_engine::api::OntologyEngine;
use ontology_engine::config::EngineConfig;
use ontology_engine::provider::offline::OfflineProvider;
use ontology_engine::schema::{ExtractionOptions, OutputFormat};

const FORMATS: [&str; 7] = [
    "property_graph",
    "json_ld",
    "auto_ontology_mcp",
    "turtle",
    "graphml",
    "neo4j_csv",
    "mermaid",
];

// ---- files built as bytes -------------------------------------------------------------

/// A little-endian TIFF block: IFD0 entries, an Exif IFD and, when given, a GPS IFD.
/// Each entry is `(tag, type, count, value bytes)`.
type Entry = (u16, u16, u32, Vec<u8>);

fn tiff(ifd0: &[Entry], exif: &[Entry], gps: &[Entry]) -> Vec<u8> {
    let size = |n: usize| 2 + n * 12 + 4;
    let mut ifd0 = ifd0.to_vec();
    let exif_at = 8 + size(ifd0.len() + 1 + usize::from(!gps.is_empty()));
    let gps_at = exif_at + size(exif.len());
    ifd0.push((0x8769, 4, 1, (exif_at as u32).to_le_bytes().to_vec()));
    if !gps.is_empty() {
        ifd0.push((0x8825, 4, 1, (gps_at as u32).to_le_bytes().to_vec()));
    }
    let mut data_at = gps_at + if gps.is_empty() { 0 } else { size(gps.len()) };
    let mut out = b"II".to_vec();
    out.extend_from_slice(&42u16.to_le_bytes());
    out.extend_from_slice(&8u32.to_le_bytes());
    let mut data = Vec::new();
    for ifd in [&ifd0[..], exif, gps] {
        if ifd.is_empty() {
            continue;
        }
        out.extend_from_slice(&(ifd.len() as u16).to_le_bytes());
        for (tag, typ, count, bytes) in ifd {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&typ.to_le_bytes());
            out.extend_from_slice(&count.to_le_bytes());
            if bytes.len() <= 4 {
                let mut b = bytes.clone();
                b.resize(4, 0);
                out.extend_from_slice(&b);
            } else {
                out.extend_from_slice(&(data_at as u32).to_le_bytes());
                data.extend_from_slice(bytes);
                data_at += bytes.len();
            }
        }
        out.extend_from_slice(&0u32.to_le_bytes());
    }
    out.extend_from_slice(&data);
    out
}

fn ascii(tag: u16, s: &str) -> Entry {
    let mut b = s.as_bytes().to_vec();
    b.push(0);
    (tag, 2, b.len() as u32, b)
}

fn rationals(tag: u16, parts: &[(u32, u32)]) -> Entry {
    let mut b = Vec::new();
    for (n, d) in parts {
        b.extend_from_slice(&n.to_le_bytes());
        b.extend_from_slice(&d.to_le_bytes());
    }
    (tag, 5, parts.len() as u32, b)
}

/// A JPEG of one 1x1 frame, with an APP1 Exif segment when `exif` is given.
fn jpeg(exif: Option<Vec<u8>>) -> Vec<u8> {
    let mut out = vec![0xFF, 0xD8];
    if let Some(exif) = exif {
        let mut app1 = b"Exif\0\0".to_vec();
        app1.extend_from_slice(&exif);
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(&((app1.len() + 2) as u16).to_be_bytes());
        out.extend_from_slice(&app1);
    }
    out.extend_from_slice(&[0xFF, 0xC0, 0, 11, 8, 0, 1, 0, 1, 1, 1, 0x11, 0]);
    out.extend_from_slice(&[0xFF, 0xDA, 0, 2, 0xFF, 0xD9]);
    out
}

/// A photo by the Canon EOS R5; `gps` adds a position in Seoul (37.5665 N, 126.978 E).
fn photo(when: &str, gps: bool) -> Vec<u8> {
    let gps_ifd = if gps {
        vec![
            ascii(1, "N"),
            rationals(2, &[(37, 1), (33, 1), (5940, 100)]),
            ascii(3, "E"),
            rationals(4, &[(126, 1), (58, 1), (4080, 100)]),
            rationals(6, &[(381, 10)]),
        ]
    } else {
        Vec::new()
    };
    jpeg(Some(tiff(
        &[
            ascii(0x010F, "Canon"),
            ascii(0x0110, "Canon EOS R5"),
            ascii(0x013B, "Jane Doe"),
            ascii(0x8298, "(c) 2024 Jane Doe"),
        ],
        &[ascii(0x9003, when), ascii(0x9011, "+09:00")],
        &gps_ifd,
    )))
}

fn syncsafe(n: usize) -> [u8; 4] {
    [
        (n >> 21) as u8 & 0x7F,
        (n >> 14) as u8 & 0x7F,
        (n >> 7) as u8 & 0x7F,
        n as u8 & 0x7F,
    ]
}

/// An MP3 with an ID3v2.4 tag (UTF-8 text frames) and one MPEG frame header.
fn mp3() -> Vec<u8> {
    let mut body = Vec::new();
    for (id, text) in [
        ("TIT2", "Harbor Lights"),
        ("TPE1", "Kim Minji"),
        ("TALB", "Night City"),
        ("TCON", "Jazz"),
        ("TDRC", "2023"),
    ] {
        let mut f = vec![3u8];
        f.extend_from_slice(text.as_bytes());
        body.extend_from_slice(id.as_bytes());
        body.extend_from_slice(&syncsafe(f.len()));
        body.extend_from_slice(&[0, 0]);
        body.extend_from_slice(&f);
    }
    let mut out = vec![b'I', b'D', b'3', 4, 0, 0];
    out.extend_from_slice(&syncsafe(body.len()));
    out.extend_from_slice(&body);
    out.extend_from_slice(&[0xFF, 0xFB, 0x90, 0x00]);
    out.resize(out.len() + 413, 0);
    out
}

fn bx(kind: &[u8], body: &[u8]) -> Vec<u8> {
    let mut b = ((body.len() + 8) as u32).to_be_bytes().to_vec();
    b.extend_from_slice(kind);
    b.extend_from_slice(body);
    b
}

fn ilst_item(kind: &[u8], text: &str) -> Vec<u8> {
    let mut data = vec![0, 0, 0, 1, 0, 0, 0, 0];
    data.extend_from_slice(text.as_bytes());
    bx(kind, &bx(b"data", &data))
}

/// An M4A voice memo by the same artist as the MP3, in its album.
fn m4a() -> Vec<u8> {
    let ilst = [
        ilst_item(b"\xA9nam", "Studio Memo"),
        ilst_item(b"\xA9ART", "Kim Minji"),
        ilst_item(b"\xA9alb", "Night City"),
    ]
    .concat();
    let mut meta = vec![0, 0, 0, 0];
    meta.extend(bx(b"hdlr", &[0u8; 25]));
    meta.extend(bx(b"ilst", &ilst));
    let mut mvhd = vec![0, 0, 0, 0];
    // 2024-01-02T03:04:05Z in seconds since 1904.
    let created = (1_704_164_645u64 + 2_082_844_800) as u32;
    mvhd.extend_from_slice(&created.to_be_bytes());
    mvhd.extend_from_slice(&created.to_be_bytes());
    mvhd.extend_from_slice(&1000u32.to_be_bytes());
    mvhd.extend_from_slice(&42_000u32.to_be_bytes());
    mvhd.resize(100, 0);
    let moov = bx(
        b"moov",
        &[bx(b"mvhd", &mvhd), bx(b"udta", &bx(b"meta", &meta))].concat(),
    );
    let mut out = bx(b"ftyp", b"M4A \0\0\0\0");
    out.extend(moov);
    out
}

fn tmp(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!(
        "oa-media-{name}-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Two photos from one camera (one with GPS), an MP3 and an M4A.
fn media_folder(name: &str) -> PathBuf {
    let dir = tmp(name);
    std::fs::write(dir.join("IMG_0001.jpg"), photo("2024:05:01 14:30:00", true)).unwrap();
    std::fs::write(
        dir.join("IMG_0002.jpg"),
        photo("2024:05:02 09:10:00", false),
    )
    .unwrap();
    std::fs::write(dir.join("song.mp3"), mp3()).unwrap();
    std::fs::write(dir.join("memo.m4a"), m4a()).unwrap();
    dir
}

// ---- running the CLI --------------------------------------------------------------------

fn bin() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ontology-anything"));
    c.current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("RUST_LOG");
    c
}

fn run(input: &Path, extra: &[&str]) -> Output {
    let out = bin()
        .arg("extract")
        .arg(input)
        .arg("--offline")
        .args(extra)
        .output()
        .expect("binary runs");
    assert!(
        out.status.success(),
        "status {:?}, stderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    out
}

fn graph(input: &Path, extra: &[&str]) -> Value {
    let out = run(input, extra);
    serde_json::from_slice(&out.stdout).expect("property graph JSON")
}

fn of_type<'a>(g: &'a Value, ty: &str) -> Vec<&'a Value> {
    g["entities"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|e| e["type"] == ty)
        .collect()
}

fn pointers(item: &Value) -> Vec<String> {
    item["provenance"]
        .as_array()
        .map(|ps| {
            ps.iter()
                .filter_map(|p| p["pointer"].as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn warnings(g: &Value) -> Vec<String> {
    g["meta"]["warnings"]
        .as_array()
        .map(|w| {
            w.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

// ---- tests ------------------------------------------------------------------------------

#[test]
fn offline_folder_merges_device_and_cites_every_tag() {
    let dir = media_folder("folder");
    let g = graph(&dir, &["--merge", "-f", "property_graph"]);

    let photos = of_type(&g, "Photo");
    assert_eq!(photos.len(), 2, "{g:#}");
    assert_eq!(of_type(&g, "Recording").len(), 2, "{g:#}");
    let devices = of_type(&g, "Device");
    assert_eq!(devices.len(), 1, "one camera across both photos: {g:#}");
    assert_eq!(devices[0]["properties"]["name"], "Canon EOS R5");
    assert_eq!(devices[0]["properties"]["make"], "Canon");
    let places = of_type(&g, "Place");
    assert_eq!(places.len(), 1);
    assert_eq!(places[0]["properties"]["latitude"], 37.5665);
    assert_eq!(places[0]["properties"]["longitude"], 126.978);
    let people: Vec<String> = of_type(&g, "Person")
        .iter()
        .map(|p| p["properties"]["name"].as_str().unwrap().to_string())
        .collect();
    assert!(people.contains(&"Jane Doe".to_string()), "{people:?}");
    assert!(people.contains(&"Kim Minji".to_string()), "{people:?}");
    assert_eq!(people.len(), 2, "same person merged: {people:?}");
    let albums = of_type(&g, "Album");
    assert_eq!(albums.len(), 1, "one album across MP3 and M4A");
    assert_eq!(of_type(&g, "Genre").len(), 1);

    let photo1 = photos
        .iter()
        .find(|p| p["properties"]["name"] == "IMG_0001.jpg")
        .unwrap();
    assert_eq!(
        photo1["properties"]["captured_at"],
        "2024-05-01T14:30:00+09:00"
    );
    let memo = of_type(&g, "Recording")
        .into_iter()
        .find(|p| p["properties"]["name"] == "memo.m4a")
        .unwrap();
    assert_eq!(memo["properties"]["captured_at"], "2024-01-02T03:04:05Z");
    assert_eq!(memo["properties"]["duration_ms"], 42000);

    // Every entity and relation cites the tag it was read from, in its file.
    for e in g["entities"].as_array().unwrap() {
        let p = pointers(e);
        assert!(!p.is_empty(), "entity without a tag pointer: {e:#}");
        for prov in e["provenance"].as_array().unwrap() {
            assert!(
                prov["file"].as_str().is_some_and(|f| !f.is_empty()),
                "{e:#}"
            );
        }
    }
    let rels = g["relations"].as_array().unwrap();
    assert!(!rels.is_empty());
    for r in rels {
        assert!(
            !pointers(r).is_empty(),
            "relation without a tag pointer: {r:#}"
        );
    }
    let device_ptrs = pointers(devices[0]);
    assert!(
        device_ptrs.contains(&"exif:IFD0/Model".to_string()),
        "{device_ptrs:?}"
    );
    let types: Vec<&str> = rels.iter().map(|r| r["type"].as_str().unwrap()).collect();
    for t in [
        "CAPTURED_WITH",
        "CAPTURED_AT",
        "CREATED_BY",
        "PART_OF",
        "HAS_GENRE",
    ] {
        assert!(types.contains(&t), "{t} missing: {types:?}");
    }
    let with: Vec<&Value> = rels
        .iter()
        .filter(|r| r["type"] == "CAPTURED_WITH")
        .collect();
    assert_eq!(with.len(), 2, "both photos point at the one camera");
    assert!(pointers(with[0]).contains(&"exif:IFD0/Model".to_string()));
    let all: Vec<String> = g["entities"]
        .as_array()
        .unwrap()
        .iter()
        .chain(rels)
        .flat_map(pointers)
        .collect();
    for p in [
        "exif:GPS/GPSLatitude",
        "exif:Exif/DateTimeOriginal",
        "id3:TPE1",
        "id3:TALB",
        "mp4:moov/udta/meta/ilst/©alb",
        "mp4:moov/mvhd/creation_time",
    ] {
        assert!(all.iter().any(|x| x == p), "{p} not cited: {all:?}");
    }
    // One line says how many files carried a position, without the position.
    let w = warnings(&g);
    assert!(
        w.iter()
            .any(|w| w.starts_with("1 file carried GPS location")),
        "{w:?}"
    );
    assert!(!w.iter().any(|w| w.contains("37.5")), "{w:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn offline_folder_single_photo_needs_no_schema() {
    let dir = tmp("single");
    let path = dir.join("photo.jpg");
    std::fs::write(&path, photo("2024:05:01 14:30:00", false)).unwrap();
    let g = graph(&path, &[]);
    assert_eq!(of_type(&g, "Photo").len(), 1, "{g:#}");
    assert_eq!(of_type(&g, "Device").len(), 1, "{g:#}");
    let mp3_path = dir.join("song.mp3");
    std::fs::write(&mp3_path, mp3()).unwrap();
    let g = graph(&mp3_path, &[]);
    assert_eq!(
        of_type(&g, "Recording")[0]["properties"]["title"],
        "Harbor Lights"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

/// The output of `format` for the folder as text (neo4j_csv's files joined).
fn format_text(dir: &Path, format: &str, extra: &[&str]) -> String {
    let mut args = vec!["--merge", "-f", format];
    args.extend_from_slice(extra);
    let out = run(dir, &args);
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    if format == "neo4j_csv" {
        // Without `-o`, one JSON object holding the files.
        let v: Value = serde_json::from_str(&text).unwrap();
        let files = v["files"].as_object().expect("neo4j_csv files");
        return files
            .values()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join("\n");
    }
    text
}

#[test]
fn all_formats_carry_tag_pointers() {
    let dir = media_folder("formats");
    for format in FORMATS {
        let text = format_text(&dir, format, &[]);
        // Formats that keep one location per entity keep the first tag that names it.
        for p in [
            "exif:IFD0/Model",
            "id3:T",
            "ilst/©alb",
            "exif:GPS/GPSLatitude",
        ] {
            assert!(text.contains(p), "{format} lacks {p}:\n{text}");
        }
        assert!(
            text.contains("IMG_0001.jpg"),
            "{format} lacks the file:\n{text}"
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn no_location_leaves_no_position_in_any_format() {
    let dir = media_folder("noloc");
    for format in FORMATS {
        let text = format_text(&dir, format, &["--no-location"]);
        for banned in [
            "37.5665",
            "37.566",
            "126.978",
            "126.97",
            "38.1",
            "Place",
            "CAPTURED_AT",
            "GPS",
            "©xyz",
        ] {
            assert!(
                !text.contains(banned),
                "{format} still holds {banned}:\n{text}"
            );
        }
        // The rest of the facts stay.
        assert!(text.contains("Canon EOS R5"), "{format}:\n{text}");
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn no_location_option_over_the_engine_api() {
    let engine = Arc::new(OntologyEngine::new(EngineConfig::default()).unwrap());
    engine.register_provider(Arc::new(OfflineProvider), true);
    let rt = tokio::runtime::Runtime::new().unwrap();
    let run = |no_location: bool| -> String {
        let options = ExtractionOptions {
            output_format: OutputFormat::PropertyGraph,
            no_location,
            ..Default::default()
        };
        let bytes = rt
            .block_on(engine.extract_sync_json_bytes(
                bytes::Bytes::from(photo("2024:05:01 14:30:00", true)),
                "IMG_0001.jpg".to_string(),
                Some("image/jpeg".to_string()),
                options,
            ))
            .unwrap();
        String::from_utf8(bytes.to_vec()).unwrap()
    };
    let with = run(false);
    assert!(
        with.contains("126.978") && with.contains("CAPTURED_AT"),
        "{with}"
    );
    // Another cache key: the first result is not served again.
    let without = run(true);
    for banned in ["126.978", "37.5665", "Place", "CAPTURED_AT", "GPS"] {
        assert!(!without.contains(banned), "still holds {banned}: {without}");
    }
    assert!(without.contains("Canon EOS R5"));
    let parsed: ExtractionOptions = serde_json::from_str(r#"{"no_location": true}"#)
        .expect("HTTP and gRPC options accept no_location");
    assert!(parsed.no_location);
}

#[test]
fn no_metadata_photo_warns_and_returns_empty() {
    let dir = tmp("nometa");
    let path = dir.join("blank.jpg");
    std::fs::write(&path, jpeg(None)).unwrap();
    let out = run(&path, &[]);
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(!err.contains("prose"), "{err}");
    let g: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(g["entities"].as_array().map_or(0, Vec::len), 0, "{g:#}");
    assert_eq!(g["relations"].as_array().map_or(0, Vec::len), 0, "{g:#}");
    let w = warnings(&g);
    assert!(
        w.iter()
            .any(|w| w.contains("no embedded metadata to read offline")),
        "{w:?}"
    );

    // In a folder, only that file comes back empty; the others are read.
    std::fs::write(
        dir.join("IMG_0002.jpg"),
        photo("2024:05:02 09:10:00", false),
    )
    .unwrap();
    let g = graph(&dir, &["--merge"]);
    assert_eq!(of_type(&g, "Photo").len(), 1, "{g:#}");
    let w = warnings(&g);
    assert!(
        w.iter()
            .any(|w| w.contains("blank.jpg") && w.contains("no embedded metadata")),
        "{w:?}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn offline_folder_schema_strict_holds_types_it_lacks() {
    let dir = tmp("strict");
    let path = dir.join("IMG_0001.jpg");
    std::fs::write(&path, photo("2024:05:01 14:30:00", true)).unwrap();
    let schema = dir.join("photo.schema.yaml");
    std::fs::write(
        &schema,
        "entity_types:\n  - name: Image\n    synonyms: [Photo]\n    properties:\n      name: { type: string }\n      captured_at: { type: datetime }\n  - name: Camera\n    synonyms: [Device]\n    properties:\n      name: { type: string }\nrelation_types:\n  - { name: CAPTURED_WITH, source: Image, target: Camera }\n",
    )
    .unwrap();
    let schema_arg = schema.to_string_lossy().into_owned();
    let g = graph(&path, &["--schema", &schema_arg, "-m", "strict"]);
    let types: Vec<&str> = g["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["type"].as_str().unwrap())
        .collect();
    assert!(
        types.contains(&"Image") && types.contains(&"Camera"),
        "{types:?}"
    );
    assert!(
        !types.contains(&"Place") && !types.contains(&"Person"),
        "{types:?}"
    );
    // What the schema lacks is held with a reason, not dropped.
    let held = g["held"].as_array().expect("held facts");
    assert!(
        held.iter().any(|h| h.to_string().contains("Place")),
        "{held:?}"
    );
    assert!(held.iter().all(|h| h["reason"].is_string()), "{held:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn with_a_model_the_tags_are_a_second_part_of_the_same_file() {
    use ontology_engine::config::PreprocessingConfig;
    use ontology_engine::ir::Modality;
    use ontology_engine::preprocess::preprocess_parts_named;
    // A real 2x2 JPEG, with the APP1 Exif segment of the test photo spliced in.
    let mut plain = Vec::new();
    image::RgbImage::from_pixel(2, 2, image::Rgb([200, 30, 30]))
        .write_to(
            &mut std::io::Cursor::new(&mut plain),
            image::ImageFormat::Jpeg,
        )
        .unwrap();
    let tagged = photo("2024:05:01 14:30:00", false);
    let app1_len = u16::from_be_bytes([tagged[4], tagged[5]]) as usize;
    let mut data = plain[..2].to_vec();
    data.extend_from_slice(&tagged[2..4 + app1_len]);
    data.extend_from_slice(&plain[2..]);
    let parts = preprocess_parts_named(
        &data,
        Some("image/jpeg"),
        Some("IMG_0001.jpg"),
        &PreprocessingConfig::default(),
    )
    .unwrap();
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0].input.modality, Modality::Image);
    assert!(
        !parts[0].input.chunks.is_empty(),
        "the picture goes to the vision model"
    );
    let facts = parts[1].prebuilt.as_ref().expect("metadata facts");
    assert!(facts.entities.iter().any(|e| e.entity_type == "Device"));
}
