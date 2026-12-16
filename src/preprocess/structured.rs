//! ZIP archives and structured inputs (source code, notebooks, chat exports, calendars,
//! contacts, GeoJSON, GPX). An archive's files are read one by one through the normal
//! input path; structured inputs become parts that already carry their facts, so no
//! strategy and no model runs for them.

use std::collections::HashSet;

use tracing::{info, warn};

use crate::config::PreprocessingConfig;
use crate::error::{EngineError, Result};
use crate::ir::{stable_entity_id, stable_relation_id, Entity, Modality, Provenance, Relation};
use crate::preprocess::document::{to_doc, TextPart};
use crate::preprocess::{LocatedInput, Prebuilt, PreprocessedInput};

pub const ZIP_MIME: &str = "application/zip";
pub const TAR_MIME: &str = "application/x-tar";
pub const TAR_GZ_MIME: &str = "application/gzip";
pub const SQLITE_MIME: &str = oa_convert::sqlite::SQLITE_MIME;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    Zip,
    Tar,
    TarGz,
}

impl ArchiveKind {
    fn label(self) -> &'static str {
        match self {
            ArchiveKind::Zip => "zip",
            ArchiveKind::Tar => "tar",
            ArchiveKind::TarGz => "tar.gz",
        }
    }
}

pub fn is_archive_mime(mime: &str) -> bool {
    matches!(mime, ZIP_MIME | TAR_MIME | TAR_GZ_MIME)
}

/// Where the reader is in a tree of nested archives, and what is left of its limits.
pub struct Walk {
    pub limits: oa_convert::archive::ZipLimits,
    pub budget: oa_convert::archive::Budget,
    pub depth: usize,
}

impl Walk {
    pub fn new() -> Self {
        Self::with_limits(oa_convert::archive::ZipLimits::default())
    }

    pub fn with_limits(limits: oa_convert::archive::ZipLimits) -> Self {
        Walk {
            budget: oa_convert::archive::Budget::new(&limits),
            limits,
            depth: 0,
        }
    }
}

impl Default for Walk {
    fn default() -> Self {
        Self::new()
    }
}

/// Reads a ZIP archive under the default limits; see [`preprocess_archive`].
pub fn preprocess_zip_with(
    data: &[u8],
    limits: oa_convert::archive::ZipLimits,
    cfg: &PreprocessingConfig,
) -> Result<Vec<LocatedInput>> {
    let mut walk = Walk::with_limits(limits);
    preprocess_archive(data, ArchiveKind::Zip, None, cfg, &mut walk)
}

/// Reads a SQLite 3 database directly into prebuilt entities and foreign-key relations.
pub fn preprocess_sqlite(data: &[u8], file: Option<&str>) -> Result<Vec<LocatedInput>> {
    let file = file.filter(|f| !f.is_empty());
    let g = oa_convert::sqlite::extract(data, file)
        .map_err(|e| EngineError::InvalidMedia(format!("cannot read sqlite: {e}")))?;
    let prebuilt = prebuilt_from(&g);
    info!(
        file = file.unwrap_or(""),
        entities = prebuilt.entities.len(),
        relations = prebuilt.relations.len(),
        "sqlite database read without a model"
    );
    let mut part = LocatedInput::new(
        PreprocessedInput {
            modality: Modality::Text,
            detected_mime: SQLITE_MIME.to_string(),
            duration_ms: None,
            chunks: Vec::new(),
        },
        None,
    );
    part.prebuilt = Some(prebuilt);
    part.warnings = g.warnings;
    Ok(vec![part])
}

/// Each file of a ZIP, TAR or TAR.GZ archive, read as if uploaded alone; its parts name
/// the file. Files that cannot be read are skipped with a warning on the first part.
pub fn preprocess_archive(
    data: &[u8],
    kind: ArchiveKind,
    file: Option<&str>,
    cfg: &PreprocessingConfig,
    walk: &mut Walk,
) -> Result<Vec<LocatedInput>> {
    let label = kind.label();
    if walk.depth >= walk.limits.max_depth {
        warn!(
            archive = label,
            depth = walk.depth,
            file = file.unwrap_or(""),
            "archive refused: nested too deep"
        );
        return Err(EngineError::InvalidMedia(format!(
            "archive nested deeper than {} levels",
            walk.limits.max_depth
        )));
    }
    let unpacked = match kind {
        ArchiveKind::Zip => oa_convert::archive::unpack(data, &walk.limits, &mut walk.budget),
        ArchiveKind::Tar => oa_convert::archive::unpack_tar(data, &walk.limits, &mut walk.budget),
        ArchiveKind::TarGz => {
            oa_convert::archive::unpack_tar_gz(data, &walk.limits, &mut walk.budget)
        }
    }
    .map_err(|e| EngineError::InvalidMedia(format!("cannot read {label}: {e}")))?;
    let mut warnings = unpacked.skipped;
    let mut parts: Vec<LocatedInput> = Vec::new();
    walk.depth += 1;
    for entry in unpacked.entries {
        // Inside a nested archive, paths start with the archive's own path.
        let path = match file.filter(|_| walk.depth > 1) {
            Some(outer) => format!("{outer}/{}", entry.path),
            None => entry.path.clone(),
        };
        let ct = crate::cli::content_type_for(std::path::Path::new(&entry.path));
        match super::parts_at(&entry.data, ct, Some(&path), cfg, walk) {
            Ok(inner) => {
                for mut p in inner {
                    if p.file.is_none() {
                        p.file = Some(path.clone());
                    }
                    warnings.append(&mut p.warnings);
                    parts.push(p);
                }
            }
            Err(e) => {
                warn!(archive = label, entry = %path, error = %e, "archive entry skipped");
                warnings.push(format!("{label} entry {path} skipped: {e}"));
            }
        }
    }
    walk.depth -= 1;
    info!(
        archive = label,
        file = file.unwrap_or(""),
        parts = parts.len(),
        warnings = warnings.len(),
        depth = walk.depth,
        "archive preprocessed"
    );
    if parts.is_empty() {
        let why = warnings.first().cloned().unwrap_or_default();
        return Err(EngineError::InvalidMedia(format!(
            "{label} has no readable files{}",
            if why.is_empty() {
                String::new()
            } else {
                format!(" ({why})")
            }
        )));
    }
    // Archive-wide warnings travel on the first part only.
    parts[0].warnings = warnings;
    // Titles name files; the archive as a whole has none.
    for p in &mut parts {
        p.title = None;
    }
    Ok(parts)
}

pub fn preprocess_zip(
    data: &[u8],
    file: Option<&str>,
    cfg: &PreprocessingConfig,
    walk: &mut Walk,
) -> Result<Vec<LocatedInput>> {
    preprocess_archive(data, ArchiveKind::Zip, file, cfg, walk)
}

/// A structured input: one part holding its facts, plus a text part for its prose
/// (notebook Markdown cells), which a strategy reads as usual.
pub fn preprocess_structured(
    text: &str,
    kind: oa_convert::Kind,
    file: Option<&str>,
    cfg: &PreprocessingConfig,
) -> Result<Vec<LocatedInput>> {
    let file = file.filter(|f| !f.is_empty());
    let out = oa_convert::structured::extract(text, kind, file)
        .map_err(|e| EngineError::InvalidMedia(format!("cannot read {}: {e}", kind.name())))?;
    let mut parts = Vec::new();
    if !out.graph.is_empty() {
        let prebuilt = prebuilt_from(&out.graph);
        info!(
            kind = kind.name(),
            file = file.unwrap_or(""),
            entities = prebuilt.entities.len(),
            relations = prebuilt.relations.len(),
            "structured facts read without a model"
        );
        let mut part = LocatedInput::new(
            PreprocessedInput {
                modality: Modality::Text,
                detected_mime: kind.mime().to_string(),
                duration_ms: None,
                chunks: Vec::new(),
            },
            None,
        );
        part.prebuilt = Some(prebuilt);
        part.warnings = out.graph.warnings.clone();
        parts.push(part);
    }
    if !out.prose.is_empty() {
        let mut tp = TextPart::new("text/markdown", "\n\n");
        for seg in &out.prose {
            if let Some(t) = seg.as_text() {
                tp.push(t, to_doc(&seg.locator));
            }
        }
        if !tp.is_empty() {
            let mut prose = tp.finish(cfg)?;
            prose.restates_prebuilt = kind == oa_convert::Kind::Subtitle && !parts.is_empty();
            parts.push(prose);
        }
    }
    if let Some(first) = parts.first_mut() {
        first.title = out.title;
    }
    Ok(parts)
}

/// Graph nodes and edges as entities and relations with stable ids.
pub fn prebuilt_from(g: &oa_convert::Graph) -> Prebuilt {
    let prov = |cites: &[oa_convert::Cite]| -> Vec<Provenance> {
        cites
            .iter()
            .map(|c| {
                let mut p = Provenance::empty(Modality::Text);
                p.evidence = (!c.quote.is_empty()).then(|| c.quote.clone());
                p.verified = Some(true);
                p.set_doc(to_doc(&c.at));
                p
            })
            .collect()
    };
    let mut ids: std::collections::HashMap<&str, String> = std::collections::HashMap::new();
    let mut used: HashSet<String> = HashSet::new();
    let mut entities = Vec::with_capacity(g.nodes.len());
    for n in &g.nodes {
        let mut id = stable_entity_id(&n.kind, &n.name);
        if !used.insert(id.clone()) {
            // Two different things with one name (two features called `Park`).
            id = stable_entity_id(&n.kind, &format!("{}\u{0}{}", n.name, n.key));
            used.insert(id.clone());
        }
        ids.insert(n.key.as_str(), id.clone());
        let mut properties = std::collections::BTreeMap::new();
        properties.insert("name".to_string(), serde_json::Value::from(n.name.clone()));
        for (k, v) in &n.props {
            properties.entry(k.clone()).or_insert_with(|| v.clone());
        }
        entities.push(Entity {
            lineage: Default::default(),
            status: None,
            retracted_reason: None,
            id,
            entity_type: n.kind.clone(),
            properties,
            aliases: Vec::new(),
            provenance: prov(&n.cites),
            confidence: Some(1.0),
        });
    }
    let relations = g
        .edges
        .iter()
        .filter_map(|e| {
            let (s, t) = (ids.get(e.from.as_str())?, ids.get(e.to.as_str())?);
            Some(Relation {
                lineage: Default::default(),
                status: None,
                retracted_reason: None,
                id: stable_relation_id(&e.kind, s, t),
                relation_type: e.kind.clone(),
                source_id: s.clone(),
                target_id: t.clone(),
                properties: e.props.clone(),
                provenance: prov(&e.cites),
                confidence: Some(1.0),
            })
        })
        .collect();
    Prebuilt {
        entities,
        relations,
        ..Prebuilt::default()
    }
}
