//! Same-type entity resolution for schema-driven chunks and document parts.

use super::{Entity, OntologySchema};
use crate::schema::ConstraintKind;
use serde_json::Value;
use std::collections::HashMap;

pub(crate) fn normalize(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn value(e: &Entity, field: &str) -> Option<String> {
    let v = match e.properties.get(field)? {
        Value::Null => return None,
        Value::String(s) => normalize(s),
        other => other.to_string(),
    };
    (!v.is_empty()).then_some(v)
}

/// A name on its own still allows aliases and short forms. In a composite key
/// it is an identifying field like any other.
fn key_sets<'a>(schema: &'a OntologySchema, ty: &str) -> Vec<Vec<&'a str>> {
    let mut sets = Vec::new();
    if let Some(def) = schema.entity_types.iter().find(|t| t.name == ty) {
        if def.keys.iter().any(|k| k != "name") {
            sets.push(def.keys.iter().map(String::as_str).collect());
        }
    }
    for c in &schema.constraints {
        if ConstraintKind::parse(&c.kind) == Some(ConstraintKind::Unique)
            && schema.is_a(ty, c.split_target().0)
        {
            if let Some(p) = c.property() {
                sets.push(vec![p]);
            }
        }
    }
    sets
}

/// Preserve the existing single-key id format. Escape field boundaries so
/// composite values containing separators cannot change the tuple.
pub(super) fn identity(schema: &OntologySchema, e: &Entity) -> Option<String> {
    let escape = |s: &str| {
        s.replace('%', "%25")
            .replace('|', "%7C")
            .replace('=', "%3D")
    };
    key_sets(schema, &e.entity_type)
        .into_iter()
        .find_map(|set| {
            let composite = set.len() > 1;
            set.into_iter()
                .map(|field| {
                    let v = value(e, field)?;
                    Some(if composite {
                        format!("{}={}", escape(field), escape(&v))
                    } else {
                        format!("{field}={v}")
                    })
                })
                .collect::<Option<Vec<_>>>()
                .map(|values| values.join("|"))
        })
}

fn root(parent: &mut [usize], mut i: usize) -> usize {
    while parent[i] != i {
        parent[i] = parent[parent[i]];
        i = parent[i];
    }
    i
}

pub(crate) struct Groups<'a> {
    pub roots: Vec<usize>,
    // Keep partial fields as vetoes, never as evidence of a complete key.
    fields: Vec<Vec<(&'a str, String)>>,
}

impl<'a> Groups<'a> {
    pub fn new<'e>(
        schema: &'a OntologySchema,
        entities: impl IntoIterator<Item = &'e Entity>,
    ) -> Self {
        let entities = entities.into_iter();
        let mut defs = HashMap::new();
        let mut strong = HashMap::new();
        let mut names = HashMap::new();
        let mut by_key = Vec::new();
        let mut by_name = Vec::new();
        let mut fields = Vec::with_capacity(entities.size_hint().0);
        for (i, e) in entities.enumerate() {
            let ty = e.entity_type.as_str();
            let sets = defs.entry(ty).or_insert_with(|| key_sets(schema, ty));
            let mut known = Vec::new();
            for (k, set) in sets.iter().enumerate() {
                let mut values = Vec::with_capacity(set.len());
                for &p in set {
                    if let Some(v) = value(e, p) {
                        known.push((p, v.clone()));
                        values.push(v);
                    }
                }
                if values.len() == set.len() {
                    if let Some(j) = strong.insert((ty, k, values), i) {
                        by_key.push((i, j));
                    }
                }
            }
            fields.push(known);
            for name in e.display_name().iter().chain(&e.aliases) {
                let name = normalize(name);
                if !name.is_empty() {
                    if let Some(j) = names.insert((ty, name), i) {
                        by_name.push((i, j));
                    }
                }
            }
        }
        drop(strong);
        drop(names);
        let mut groups = Groups {
            roots: (0..fields.len()).collect(),
            fields,
        };
        groups.join(by_key);
        groups.join(by_name);
        groups
    }

    /// Validate a whole connected component before accepting weaker links.
    /// Otherwise an unkeyed mention between two homonyms would attach to
    /// whichever one happened to be processed first.
    pub fn join(&mut self, links: Vec<(usize, usize)>) {
        if links.is_empty() {
            return;
        }
        let mut proposed = self.roots.clone();
        for (i, j) in links {
            let (a, b) = (root(&mut proposed, i), root(&mut proposed, j));
            proposed[a.max(b)] = a.min(b);
        }
        let mut conflicts = vec![false; proposed.len()];
        let mut known = HashMap::new();
        for (i, fields) in self.fields.iter().enumerate() {
            let r = root(&mut proposed, i);
            proposed[i] = r;
            for (p, v) in fields {
                if known.insert((r, p), v).is_some_and(|prev| prev != v) {
                    conflicts[r] = true;
                }
            }
        }
        for (old, new) in self.roots.iter_mut().zip(proposed) {
            if !conflicts[new] {
                *old = new;
            }
        }
    }
}
