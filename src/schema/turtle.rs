//! Reads an OWL or RDFS ontology written in Turtle into an [`OntologySchema`].
//!
//! Understood: `owl:Class` / `rdfs:Class` (with `rdfs:subClassOf`, `rdfs:label`,
//! `rdfs:comment`), `owl:ObjectProperty` and `owl:DatatypeProperty` (or `rdf:Property`,
//! told apart by an XSD range) with `rdfs:domain` and `rdfs:range`, `owl:FunctionalProperty`
//! (each source has one target) and `rdfs:subPropertyOf`.
//!
//! Rules kept in the schema: `owl:disjointWith` and `owl:AllDisjointClasses`
//! (`disjoint_with`), `owl:equivalentClass` / `owl:sameAs` / `owl:equivalentProperty` to
//! a named term (`same_as`), `owl:hasKey` (`keys`), `owl:oneOf` on a datatype range
//! (`enum_values`), a QUDT or schema.org unit on a datatype property (`unit`),
//! `owl:InverseFunctionalProperty` (cardinality), `owl:IrreflexiveProperty` and
//! cardinality / `someValuesFrom` restrictions a class is a subclass of (`constraints`).
//! Other OWL rules (`owl:inverseOf`, classes defined by an `owl:Restriction`, other
//! property characteristics...) and SHACL shapes cannot be expressed in the schema:
//! [`schema_from_turtle_with_warnings`] names each kind, its count and its targets, and
//! the CLI puts them in `meta.warnings` and on stderr. Other triples are skipped.
//!
//! The parser covers the Turtle grammar such files use: `@prefix` / `PREFIX`, `@base`,
//! `a`, `;` and `,` lists, `[ ]` blank nodes, `( )` lists, and literals with a language
//! tag or datatype.

use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use tracing::{debug, info};

use super::{EntityTypeDef, OntologySchema, PropertyDef, RelationTypeDef, SchemaConstraint};

pub(crate) const RDF: &str = "http://www.w3.org/1999/02/22-rdf-syntax-ns#";
pub(crate) const RDFS: &str = "http://www.w3.org/2000/01/rdf-schema#";
pub(crate) const OWL: &str = "http://www.w3.org/2002/07/owl#";
pub(crate) const XSD: &str = "http://www.w3.org/2001/XMLSchema#";
const SH: &str = "http://www.w3.org/ns/shacl#";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Term {
    Iri(String),
    Blank(String),
    Literal(String),
}

#[derive(Debug, Clone, PartialEq)]
enum Tok {
    Iri(String),
    Pname(String),
    Blank(String),
    Lit(String),
    Word(String),
    Punct(char),
}

fn tokenize(src: &str) -> Result<Vec<Tok>, String> {
    let c: Vec<char> = src.chars().collect();
    let mut i = 0;
    let mut out = Vec::new();
    let mut line = 1;
    while i < c.len() {
        let ch = c[i];
        if ch == '\n' {
            line += 1;
        }
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if ch == '#' {
            while i < c.len() && c[i] != '\n' {
                i += 1;
            }
            continue;
        }
        match ch {
            '<' => {
                let s = i + 1;
                while i < c.len() && c[i] != '>' {
                    i += 1;
                }
                if i >= c.len() {
                    return Err(format!("line {line}: unclosed IRI"));
                }
                out.push(Tok::Iri(c[s..i].iter().collect()));
                i += 1;
            }
            '"' | '\'' => {
                let q = ch;
                let long = i + 2 < c.len() && c[i + 1] == q && c[i + 2] == q;
                i += if long { 3 } else { 1 };
                let mut v = String::new();
                loop {
                    if i >= c.len() {
                        return Err(format!("line {line}: unclosed string"));
                    }
                    if c[i] == '\\' && i + 1 < c.len() {
                        v.push(match c[i + 1] {
                            'n' => '\n',
                            't' => '\t',
                            o => o,
                        });
                        i += 2;
                        continue;
                    }
                    if long {
                        if c[i] == q && i + 2 < c.len() && c[i + 1] == q && c[i + 2] == q {
                            i += 3;
                            break;
                        }
                    } else if c[i] == q {
                        i += 1;
                        break;
                    }
                    if c[i] == '\n' {
                        line += 1;
                    }
                    v.push(c[i]);
                    i += 1;
                }
                // Language tag or datatype: read and drop.
                if i < c.len() && c[i] == '@' {
                    i += 1;
                    while i < c.len() && (c[i].is_alphanumeric() || c[i] == '-') {
                        i += 1;
                    }
                } else if i + 1 < c.len() && c[i] == '^' && c[i + 1] == '^' {
                    i += 2;
                    if i < c.len() && c[i] == '<' {
                        while i < c.len() && c[i] != '>' {
                            i += 1;
                        }
                        i += 1;
                    } else {
                        while i < c.len()
                            && !c[i].is_whitespace()
                            && !matches!(c[i], ';' | ',' | ']' | ')')
                        {
                            if c[i] == '.' && c.get(i + 1).is_none_or(|n| n.is_whitespace()) {
                                break;
                            }
                            i += 1;
                        }
                    }
                }
                out.push(Tok::Lit(v));
            }
            '.' | ';' | ',' | '[' | ']' | '(' | ')' => {
                out.push(Tok::Punct(ch));
                i += 1;
            }
            _ => {
                let s = i;
                while i < c.len()
                    && !c[i].is_whitespace()
                    && !matches!(c[i], ';' | ',' | '[' | ']' | '(' | ')' | '<' | '"')
                {
                    // A final `.` ends the statement, not the name.
                    if c[i] == '.' && c.get(i + 1).is_none_or(|n| n.is_whitespace() || *n == '#') {
                        break;
                    }
                    i += 1;
                }
                let w: String = c[s..i].iter().collect();
                if w.is_empty() {
                    return Err(format!("line {line}: unexpected '{ch}'"));
                }
                if let Some(b) = w.strip_prefix("_:") {
                    out.push(Tok::Blank(b.to_string()));
                } else if w.contains(':') && !w.starts_with('@') {
                    out.push(Tok::Pname(w));
                } else {
                    out.push(Tok::Word(w));
                }
            }
        }
    }
    Ok(out)
}

struct Parser {
    toks: Vec<Tok>,
    at: usize,
    prefixes: HashMap<String, String>,
    base: String,
    triples: Vec<(Term, String, Term)>,
    blanks: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Tok> {
        self.toks.get(self.at)
    }

    fn next(&mut self) -> Option<Tok> {
        let t = self.toks.get(self.at).cloned();
        self.at += 1;
        t
    }

    fn iri(&self, raw: &str) -> String {
        if raw.contains("://") || raw.starts_with("urn:") || self.base.is_empty() {
            raw.to_string()
        } else {
            format!("{}{raw}", self.base)
        }
    }

    fn expand(&self, pname: &str) -> Result<String, String> {
        let (p, local) = pname.split_once(':').unwrap_or(("", pname));
        self.prefixes
            .get(p)
            .map(|ns| format!("{ns}{local}"))
            .ok_or_else(|| format!("unknown prefix '{p}:' in '{pname}'"))
    }

    fn term(&mut self) -> Result<Term, String> {
        match self.next() {
            Some(Tok::Iri(s)) => Ok(Term::Iri(self.iri(&s))),
            Some(Tok::Pname(p)) => Ok(Term::Iri(self.expand(&p)?)),
            Some(Tok::Blank(b)) => Ok(Term::Blank(b)),
            Some(Tok::Lit(v)) => Ok(Term::Literal(v)),
            Some(Tok::Word(w)) if w == "a" => Ok(Term::Iri(format!("{RDF}type"))),
            Some(Tok::Word(w)) => Ok(Term::Literal(w)),
            Some(Tok::Punct('[')) => {
                self.blanks += 1;
                let b = Term::Blank(format!("b{}", self.blanks));
                if self.peek() != Some(&Tok::Punct(']')) {
                    self.predicate_objects(&b)?;
                }
                match self.next() {
                    Some(Tok::Punct(']')) => Ok(b),
                    other => Err(format!("expected ']' but found {other:?}")),
                }
            }
            Some(Tok::Punct('(')) => {
                // An RDF collection: `rdf:first` / `rdf:rest` cells ending in `rdf:nil`.
                let mut items = Vec::new();
                while self.peek().is_some_and(|t| *t != Tok::Punct(')')) {
                    items.push(self.term()?);
                }
                self.next();
                let mut rest = Term::Iri(format!("{RDF}nil"));
                for item in items.into_iter().rev() {
                    self.blanks += 1;
                    let cell = Term::Blank(format!("list{}", self.blanks));
                    self.triples
                        .push((cell.clone(), format!("{RDF}first"), item));
                    self.triples
                        .push((cell.clone(), format!("{RDF}rest"), rest));
                    rest = cell;
                }
                Ok(rest)
            }
            other => Err(format!("expected a term but found {other:?}")),
        }
    }

    fn predicate_objects(&mut self, subject: &Term) -> Result<(), String> {
        loop {
            let pred = match self.term()? {
                Term::Iri(p) => p,
                other => return Err(format!("a predicate must be an IRI, not {other:?}")),
            };
            loop {
                let obj = self.term()?;
                self.triples.push((subject.clone(), pred.clone(), obj));
                if self.peek() == Some(&Tok::Punct(',')) {
                    self.next();
                    continue;
                }
                break;
            }
            if self.peek() == Some(&Tok::Punct(';')) {
                while self.peek() == Some(&Tok::Punct(';')) {
                    self.next();
                }
                if matches!(
                    self.peek(),
                    Some(Tok::Punct('.')) | Some(Tok::Punct(']')) | None
                ) {
                    return Ok(());
                }
                continue;
            }
            return Ok(());
        }
    }

    fn run(&mut self) -> Result<(), String> {
        while let Some(t) = self.peek().cloned() {
            match t {
                Tok::Word(w)
                    if w.eq_ignore_ascii_case("@prefix") || w.eq_ignore_ascii_case("prefix") =>
                {
                    self.next();
                    let p = match self.next() {
                        Some(Tok::Pname(p)) => p.trim_end_matches(':').to_string(),
                        other => return Err(format!("expected a prefix name, found {other:?}")),
                    };
                    let ns = match self.next() {
                        Some(Tok::Iri(i)) => i,
                        other => return Err(format!("expected a namespace IRI, found {other:?}")),
                    };
                    self.prefixes.insert(p, ns);
                    if w.starts_with('@') {
                        self.next();
                    }
                }
                Tok::Word(w)
                    if w.eq_ignore_ascii_case("@base") || w.eq_ignore_ascii_case("base") =>
                {
                    self.next();
                    if let Some(Tok::Iri(i)) = self.next() {
                        self.base = i;
                    }
                    if w.starts_with('@') {
                        self.next();
                    }
                }
                _ => {
                    let s = self.term()?;
                    if self.peek() != Some(&Tok::Punct('.')) {
                        self.predicate_objects(&s)?;
                    }
                    match self.next() {
                        Some(Tok::Punct('.')) => {}
                        other => {
                            return Err(format!(
                                "expected '.' at the end of a statement, found {other:?}"
                            ))
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// True when `text` looks like Turtle rather than JSON or YAML.
pub fn looks_like_turtle(text: &str) -> bool {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .is_some_and(|l| {
            let low = l.to_ascii_lowercase();
            low.starts_with("@prefix")
                || low.starts_with("prefix ")
                || low.starts_with("@base")
                || low.starts_with("base <")
        })
}

pub(crate) fn local_name(iri: &str) -> String {
    iri.rsplit(['#', '/', ':'])
        .next()
        .unwrap_or(iri)
        .to_string()
}

pub(crate) fn upper_snake(s: &str) -> String {
    let mut out = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if c.is_alphanumeric() {
            if c.is_uppercase() && prev_lower {
                out.push('_');
            }
            out.extend(c.to_uppercase());
            prev_lower = c.is_lowercase() || c.is_ascii_digit();
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
            prev_lower = false;
        }
    }
    out.trim_end_matches('_').to_string()
}

fn xsd_type(iri: &str) -> Option<&'static str> {
    let l = iri.strip_prefix(XSD)?;
    Some(match l {
        "integer" | "int" | "long" | "short" | "nonNegativeInteger" | "positiveInteger" => {
            "integer"
        }
        "decimal" | "double" | "float" => "number",
        "boolean" => "boolean",
        "date" | "gYear" | "gYearMonth" => "date",
        "dateTime" => "datetime",
        _ => "string",
    })
}

/// Parses an OWL / RDFS ontology in Turtle into a schema.
/// Every triple of a Turtle document as `(subject, predicate, object)`: IRIs expanded,
/// blank nodes as `_:<label>`, literals as their text (language tag and datatype
/// dropped). Fails on what this reader cannot parse (unknown prefix, missing `.`).
pub fn parse_triples(text: &str) -> Result<Vec<(String, String, String)>, String> {
    let mut p = Parser {
        toks: tokenize(text)?,
        at: 0,
        prefixes: HashMap::new(),
        base: String::new(),
        triples: Vec::new(),
        blanks: 0,
    };
    p.run()?;
    let show = |t: Term| match t {
        Term::Iri(i) => i,
        Term::Blank(b) => format!("_:{b}"),
        Term::Literal(l) => l,
    };
    Ok(p.triples
        .into_iter()
        .map(|(s, pr, o)| (show(s), pr, show(o)))
        .collect())
}

/// Every triple of a Turtle (or N-Triples) document as reader terms.
pub(crate) fn parse_terms(text: &str) -> Result<Vec<Triple>, String> {
    let mut p = Parser {
        toks: tokenize(text)?,
        at: 0,
        prefixes: HashMap::new(),
        base: String::new(),
        triples: Vec::new(),
        blanks: 0,
    };
    p.run()?;
    Ok(p.triples)
}

pub fn schema_from_turtle(text: &str) -> Result<OntologySchema, String> {
    schema_from_turtle_with_warnings(text).map(|(s, _)| s)
}

/// OWL terms the reader turns into schema, or that say nothing about the data.
const OWL_READ: &[&str] = &[
    "Class",
    "ObjectProperty",
    "DatatypeProperty",
    "FunctionalProperty",
    "AnnotationProperty",
    "Ontology",
    "Thing",
    "NamedIndividual",
    "versionInfo",
    "versionIRI",
    "priorVersion",
    "backwardCompatibleWith",
    "incompatibleWith",
    "deprecated",
];

/// Parts of an `owl:Restriction`; reported with the restriction, not on their own.
const OWL_RESTRICTION_PARTS: &[&str] = &[
    "onProperty",
    "someValuesFrom",
    "allValuesFrom",
    "hasValue",
    "hasSelf",
    "cardinality",
    "minCardinality",
    "maxCardinality",
    "qualifiedCardinality",
    "minQualifiedCardinality",
    "maxQualifiedCardinality",
    "onClass",
    "onDataRange",
];

pub(crate) type Triple = (Term, String, Term);

/// One warning per kind of OWL rule the schema cannot hold: its kind, how many and on
/// what, such as `owl:disjointWith not read (2): Employee disjointWith Team; ...`.
fn unread_owl_rules(triples: &[(Term, String, Term)], read: &HashSet<Triple>) -> Vec<String> {
    let triples: Vec<&Triple> = triples.iter().filter(|t| !read.contains(*t)).collect();
    let triples = &triples[..];
    let rdf_type = format!("{RDF}type");
    let owl_local = |iri: &str| iri.strip_prefix(OWL).map(str::to_string);
    // Terms the file describes go by their local name, others by their full IRI.
    let described: std::collections::HashSet<&str> = triples
        .iter()
        .filter_map(|(s, ..)| match s {
            Term::Iri(i) => Some(i.as_str()),
            _ => None,
        })
        .collect();
    let name = |t: &Term| match t {
        Term::Iri(i) if described.contains(i.as_str()) || i.starts_with(OWL) => local_name(i),
        Term::Iri(i) => i.clone(),
        Term::Blank(_) => "an anonymous class".into(),
        Term::Literal(l) => format!("\"{l}\""),
    };
    let restrictions: Vec<&Term> = triples
        .iter()
        .filter(|(_, p, o)| {
            *p == rdf_type && matches!(o, Term::Iri(i) if *i == format!("{OWL}Restriction"))
        })
        .map(|(s, ..)| s)
        .collect();
    let owner = |b: &Term| -> String {
        triples
            .iter()
            .find(|(s, _, o)| o == b && matches!(s, Term::Iri(_)))
            .map(|(s, ..)| name(s))
            .unwrap_or_else(|| "an anonymous class".into())
    };
    // kind -> targets, in file order.
    let mut kinds: Vec<(String, Vec<String>)> = Vec::new();
    let mut add = |kind: String, target: String| match kinds.iter_mut().find(|(k, _)| *k == kind) {
        Some((_, t)) => t.push(target),
        None => kinds.push((kind, vec![target])),
    };
    for r in &restrictions {
        let parts: Vec<String> = triples
            .iter()
            .filter(|(s, p, _)| s == *r && *p != rdf_type)
            .filter_map(|(_, p, o)| owl_local(p).map(|l| (l, o)))
            .filter(|(l, _)| l != "onProperty")
            .map(|(l, o)| format!("{l} {}", name(o)))
            .collect();
        let on = triples
            .iter()
            .find(|(s, p, _)| s == *r && *p == format!("{OWL}onProperty"))
            .map(|(.., o)| name(o))
            .unwrap_or_default();
        add(
            "owl:Restriction (class defined by a condition)".into(),
            format!("{} ({on} {})", owner(r), parts.join(", ")).replace(" )", ")"),
        );
    }
    for (s, p, o) in triples {
        if restrictions.contains(&s) || restrictions.contains(&o) {
            continue;
        }
        if *p == rdf_type {
            if let Some(l) = match o {
                Term::Iri(i) => owl_local(i),
                _ => None,
            } {
                if !OWL_READ.contains(&l.as_str()) && l != "Restriction" {
                    add(format!("owl:{l}"), name(s));
                }
            }
            if let Some(l) = match o {
                Term::Iri(i) => i.strip_prefix(SH),
                _ => None,
            } {
                add(format!("sh:{l}"), name(s));
            }
        } else if let Some(l) = owl_local(p) {
            if !OWL_READ.contains(&l.as_str()) && !OWL_RESTRICTION_PARTS.contains(&l.as_str()) {
                add(format!("owl:{l}"), format!("{} {l} {}", name(s), name(o)));
            }
        } else if let Some(l) = p.strip_prefix(SH) {
            // SHACL shapes are rules too; the schema has no place for them.
            add(format!("sh:{l}"), format!("{} {l} {}", name(s), name(o)));
        }
    }
    kinds
        .into_iter()
        .map(|(kind, targets)| {
            format!(
                "OWL schema: {kind} not read ({}): {}",
                targets.len(),
                targets.join("; ")
            )
        })
        .collect()
}

/// [`schema_from_turtle`] plus one warning per kind of OWL rule it could not read.
pub fn schema_from_turtle_with_warnings(
    text: &str,
) -> Result<(OntologySchema, Vec<String>), String> {
    let mut p = Parser {
        toks: tokenize(text)?,
        at: 0,
        prefixes: HashMap::new(),
        base: String::new(),
        triples: Vec::new(),
        blanks: 0,
    };
    p.run()?;
    schema_from_triples(p.triples, "Turtle")
}

/// Turns RDF triples (from Turtle, N-Triples, RDF/XML, JSON-LD or an OWL syntax) into a
/// schema plus one warning per kind of OWL rule it could not read. `format` names the
/// source in errors and logs.
pub(crate) fn schema_from_triples(
    triples: Vec<Triple>,
    format: &str,
) -> Result<(OntologySchema, Vec<String>), String> {
    // Triples turned into schema; whatever OWL / SHACL is left is reported as not read.
    let mut read: HashSet<Triple> = HashSet::new();
    let rdf_type = format!("{RDF}type");
    let iri_of = |t: &Term| match t {
        Term::Iri(i) => Some(i.clone()),
        _ => None,
    };
    let types_of = |s: &str| -> Vec<String> {
        triples
            .iter()
            .filter(|(a, pr, _)| iri_of(a).as_deref() == Some(s) && *pr == rdf_type)
            .filter_map(|(_, _, o)| iri_of(o))
            .collect()
    };
    let objects = |s: &str, pred: &str| -> Vec<Term> {
        triples
            .iter()
            .filter(|(a, pr, _)| iri_of(a).as_deref() == Some(s) && pr == pred)
            .map(|(_, _, o)| o.clone())
            .collect()
    };
    let text_of = |s: &str| -> Option<String> {
        [format!("{RDFS}comment"), format!("{RDFS}label")]
            .iter()
            .find_map(|pred| {
                objects(s, pred).into_iter().find_map(|o| match o {
                    Term::Literal(v) => Some(v),
                    _ => None,
                })
            })
    };

    let mut subjects: Vec<String> = Vec::new();
    for (s, _, _) in &triples {
        if let Some(i) = iri_of(s) {
            if !subjects.contains(&i) {
                subjects.push(i);
            }
        }
    }
    let class_kinds = [format!("{OWL}Class"), format!("{RDFS}Class")];
    let mut classes: Vec<String> = subjects
        .iter()
        .filter(|s| types_of(s).iter().any(|t| class_kinds.contains(t)))
        .cloned()
        .collect();
    // Classes only named as a parent, domain or range still count.
    for (_, pr, o) in &triples {
        if [
            format!("{RDFS}subClassOf"),
            format!("{RDFS}domain"),
            format!("{RDFS}range"),
        ]
        .contains(pr)
        {
            if let Some(i) = iri_of(o) {
                if xsd_type(&i).is_none()
                    && !i.starts_with(RDFS)
                    && !i.starts_with(OWL)
                    && !classes.contains(&i)
                {
                    classes.push(i);
                }
            }
        }
    }
    let class_name = |iri: &str| local_name(iri);

    let mut entity_types: Vec<EntityTypeDef> = classes
        .iter()
        .map(|c| {
            let parent = objects(c, &format!("{RDFS}subClassOf"))
                .into_iter()
                .filter_map(|o| iri_of(&o))
                .find(|o| classes.contains(o));
            let mut properties = BTreeMap::new();
            properties.insert(
                "name".to_string(),
                PropertyDef {
                    prop_type: "string".into(),
                    required: false,
                    description: None,
                    enum_values: None,
                    unit: None,
                },
            );
            EntityTypeDef {
                name: class_name(c),
                description: text_of(c),
                properties,
                keys: vec!["name".into()],
                synonyms: Vec::new(),
                iri: Some(c.clone()),
                iri_source: None,
                same_as: Vec::new(),
                subclass_of: parent.map(|p| class_name(&p)),
                disjoint_with: Vec::new(),
            }
        })
        .collect();

    let mut relation_types: Vec<RelationTypeDef> = Vec::new();
    let prop_kinds = [
        format!("{OWL}ObjectProperty"),
        format!("{OWL}DatatypeProperty"),
        format!("{RDF}Property"),
        format!("{OWL}FunctionalProperty"),
    ];
    let mut skipped = 0usize;
    for s in &subjects {
        let kinds = types_of(s);
        if !kinds.iter().any(|t| prop_kinds.contains(t)) {
            continue;
        }
        let domain = objects(s, &format!("{RDFS}domain"))
            .into_iter()
            .find_map(|o| iri_of(&o));
        let range = objects(s, &format!("{RDFS}range"))
            .into_iter()
            .find_map(|o| iri_of(&o));
        let datatype = kinds.contains(&format!("{OWL}DatatypeProperty"))
            || range
                .as_deref()
                .is_some_and(|r| xsd_type(r).is_some() || r == format!("{RDFS}Literal"));
        let local = local_name(s);
        if datatype {
            let ty = range.as_deref().and_then(xsd_type).unwrap_or("string");
            let Some(d) = domain else {
                debug!(property = %s, "datatype property without rdfs:domain skipped");
                skipped += 1;
                continue;
            };
            if let Some(et) = entity_types
                .iter_mut()
                .find(|e| e.iri.as_deref() == Some(d.as_str()))
            {
                // `rdfs:range [ a rdfs:Datatype ; owl:oneOf ("a" "b") ]`: the allowed values.
                let one_of = format!("{OWL}oneOf");
                let enum_values = objects(s, &format!("{RDFS}range"))
                    .into_iter()
                    .filter(|r| matches!(r, Term::Blank(_)))
                    .find_map(|r| {
                        let t = triples.iter().find(|(a, pr, _)| *a == r && *pr == one_of)?;
                        read.insert(t.clone());
                        Some(
                            list_items(&triples, &t.2)
                                .into_iter()
                                .map(|i| match i {
                                    Term::Literal(v) | Term::Iri(v) => v,
                                    Term::Blank(b) => b,
                                })
                                .collect::<Vec<_>>(),
                        )
                    });
                et.properties.insert(
                    to_snake(&local),
                    PropertyDef {
                        prop_type: ty.to_string(),
                        required: false,
                        description: text_of(s),
                        enum_values,
                        unit: unit_of(&triples, s),
                    },
                );
            }
            continue;
        }
        let parent = objects(s, &format!("{RDFS}subPropertyOf"))
            .into_iter()
            .filter_map(|o| iri_of(&o))
            .next();
        relation_types.push(RelationTypeDef {
            name: upper_snake(&local),
            description: text_of(s),
            // `owl:Thing`, `rdfs:Resource` or a class outside the file: any type.
            source: domain
                .filter(|d| classes.contains(d))
                .map(|d| class_name(&d))
                .unwrap_or_else(|| "*".into()),
            target: range
                .filter(|r| classes.contains(r))
                .map(|r| class_name(&r))
                .unwrap_or_else(|| "*".into()),
            properties: BTreeMap::new(),
            cardinality: kinds
                .contains(&format!("{OWL}FunctionalProperty"))
                .then(|| "many_to_one".to_string()),
            iri: Some(s.clone()),
            iri_source: None,
            same_as: Vec::new(),
            subclass_of: parent.map(|p| upper_snake(&local_name(&p))),
        });
    }
    // Two vocabularies can name a class or property alike (`org:Organization` and
    // `foaf:Organization`): the first keeps the name, the others become its `same_as`.
    let mut seen: Vec<String> = Vec::new();
    let mut merged: Vec<(String, String)> = Vec::new();
    entity_types.retain(|e| {
        if seen.contains(&e.name) {
            merged.push((e.name.clone(), e.iri.clone().unwrap_or_default()));
            false
        } else {
            seen.push(e.name.clone());
            true
        }
    });
    for (name, iri) in merged {
        debug!(class = %name, iri = %iri, "class name taken by another vocabulary; kept as same_as");
        if let Some(e) = entity_types.iter_mut().find(|e| e.name == name) {
            if !iri.is_empty() && !e.same_as.contains(&iri) {
                e.same_as.push(iri);
            }
        }
    }
    for e in &mut entity_types {
        if e.subclass_of.as_deref() == Some(e.name.as_str()) {
            e.subclass_of = None;
        }
    }
    let mut seen: Vec<String> = Vec::new();
    relation_types.retain(|r| {
        let fresh = !seen.contains(&r.name);
        if fresh {
            seen.push(r.name.clone());
        } else {
            debug!(relation = %r.name, iri = ?r.iri, "property name taken by another vocabulary; skipped");
        }
        fresh
    });
    // A sub-property whose parent is not in the file keeps no parent.
    let names: Vec<String> = relation_types.iter().map(|r| r.name.clone()).collect();
    for r in &mut relation_types {
        if r.subclass_of.as_ref().is_some_and(|p| !names.contains(p)) {
            r.subclass_of = None;
        }
    }
    if entity_types.is_empty() {
        return Err(format!(
            "the {format} file declares no owl:Class or rdfs:Class"
        ));
    }
    let mut constraints = Vec::new();
    read_owl_rules(
        &triples,
        &mut entity_types,
        &mut relation_types,
        &mut constraints,
        &mut read,
    );
    let warnings = unread_owl_rules(&triples, &read);
    info!(
        classes = entity_types.len(),
        relations = relation_types.len(),
        datatype_properties_skipped = skipped,
        owl_rules_read = read.len(),
        constraints = constraints.len(),
        owl_rules_not_read = warnings.len(),
        triples = triples.len(),
        format,
        "schema read from RDF triples"
    );
    // The CLI prints these on stderr and the run keeps them in `meta.warnings`.
    for w in &warnings {
        debug!("{w}");
    }
    entity_types.sort_by_key(|e| {
        classes
            .iter()
            .position(|c| e.iri.as_deref() == Some(c.as_str()))
    });
    Ok((
        OntologySchema {
            entity_types,
            relation_types,
            constraints,
        },
        warnings,
    ))
}

/// Members of the RDF list that starts at `head`, in order.
fn list_items(triples: &[Triple], head: &Term) -> Vec<Term> {
    let (first, rest, nil) = (
        format!("{RDF}first"),
        format!("{RDF}rest"),
        Term::Iri(format!("{RDF}nil")),
    );
    let mut out = Vec::new();
    let mut cur = head.clone();
    // Bounded by the triple count, so a cyclic list cannot loop forever.
    for _ in 0..triples.len() {
        if cur == nil {
            break;
        }
        let Some(item) = triples.iter().find(|(s, p, _)| *s == cur && *p == first) else {
            break;
        };
        out.push(item.2.clone());
        match triples.iter().find(|(s, p, _)| *s == cur && *p == rest) {
            Some(next) => cur = next.2.clone(),
            None => break,
        }
    }
    out
}

/// Predicates (by local name) that give a datatype property's unit of measure:
/// QUDT `qudt:unit` / `qudt:hasUnit`, schema.org `unitCode` / `unitText`, or a plain `unit`.
const UNIT_PREDICATES: &[&str] = &["unit", "hasUnit", "unitOfMeasure", "unitCode", "unitText"];

/// The unit a property declares, as written: a literal's text or the unit's full IRI.
fn unit_of(triples: &[Triple], property: &str) -> Option<String> {
    triples
        .iter()
        .filter(|(s, ..)| matches!(s, Term::Iri(i) if i == property))
        .filter(|(_, p, _)| UNIT_PREDICATES.contains(&local_name(p).as_str()))
        .find_map(|(.., o)| match o {
            Term::Literal(v) | Term::Iri(v) => Some(v.clone()),
            Term::Blank(_) => None,
        })
}

/// Reads the OWL rules the schema can hold and marks their triples in `read`:
/// `owl:disjointWith` and `owl:AllDisjointClasses` -> `disjoint_with`;
/// `owl:equivalentClass` / `owl:sameAs` / `owl:equivalentProperty` to a named term ->
/// `same_as`; `owl:hasKey` -> `keys`; `owl:InverseFunctionalProperty` -> cardinality;
/// `owl:IrreflexiveProperty` -> an `irreflexive` constraint; and a class's
/// `rdfs:subClassOf [ a owl:Restriction ]` with a cardinality or `someValuesFrom` on an
/// object property -> a `relation_count` constraint, or with a minimum of one on a
/// datatype property -> `required`.
fn read_owl_rules(
    triples: &[Triple],
    entity_types: &mut [EntityTypeDef],
    relation_types: &mut [RelationTypeDef],
    constraints: &mut Vec<SchemaConstraint>,
    read: &mut HashSet<Triple>,
) {
    let owl = |l: &str| format!("{OWL}{l}");
    let rdf_type = format!("{RDF}type");
    let class_at =
        |iri: &str, ets: &[EntityTypeDef]| ets.iter().position(|e| e.iri.as_deref() == Some(iri));
    let rel_at =
        |iri: &str, rts: &[RelationTypeDef]| rts.iter().position(|r| r.iri.as_deref() == Some(iri));
    let iri = |t: &Term| match t {
        Term::Iri(i) => Some(i.clone()),
        _ => None,
    };
    // A named term: the class's own name when the file defines it, else its full IRI.
    let same_as_name = |t: &str, ets: &[EntityTypeDef]| match class_at(t, ets) {
        Some(i) => ets[i].name.clone(),
        None => t.to_string(),
    };
    let push_unique = |v: &mut Vec<String>, x: String| {
        if !v.contains(&x) {
            v.push(x);
        }
    };

    for t in triples {
        let (s, p, o) = t;
        let (Some(si), oi) = (iri(s), iri(o)) else {
            continue;
        };
        if *p == owl("disjointWith") {
            if let (Some(a), Some(b)) = (
                class_at(&si, entity_types),
                oi.as_deref().and_then(|o| class_at(o, entity_types)),
            ) {
                if a != b {
                    let name = entity_types[b].name.clone();
                    push_unique(&mut entity_types[a].disjoint_with, name);
                    read.insert(t.clone());
                }
            }
        } else if *p == owl("equivalentClass") || *p == owl("sameAs") {
            if let (Some(a), Some(o)) = (class_at(&si, entity_types), oi) {
                let name = same_as_name(&o, entity_types);
                if name != entity_types[a].name {
                    push_unique(&mut entity_types[a].same_as, name);
                }
                read.insert(t.clone());
            }
        } else if *p == owl("equivalentProperty") {
            if let (Some(a), Some(o)) = (rel_at(&si, relation_types), oi) {
                let name = rel_at(&o, relation_types)
                    .map(|b| relation_types[b].name.clone())
                    .unwrap_or(o);
                if name != relation_types[a].name {
                    push_unique(&mut relation_types[a].same_as, name);
                }
                read.insert(t.clone());
            }
        } else if *p == owl("hasKey") {
            if let Some(a) = class_at(&si, entity_types) {
                let keys: Vec<String> = list_items(triples, o)
                    .iter()
                    .filter_map(iri)
                    .map(|k| to_snake(&local_name(&k)))
                    .collect();
                if !keys.is_empty() {
                    entity_types[a].keys = keys;
                    read.insert(t.clone());
                }
            }
        } else if *p == rdf_type {
            let Some(a) = rel_at(&si, relation_types) else {
                continue;
            };
            if oi.as_deref() == Some(owl("InverseFunctionalProperty").as_str()) {
                let functional = triples.iter().any(|(s2, p2, o2)| {
                    s2 == s && *p2 == rdf_type && iri(o2) == Some(owl("FunctionalProperty"))
                });
                relation_types[a].cardinality = Some(
                    if functional {
                        "one_to_one"
                    } else {
                        "one_to_many"
                    }
                    .to_string(),
                );
                read.insert(t.clone());
            } else if oi.as_deref() == Some(owl("IrreflexiveProperty").as_str()) {
                constraints.push(SchemaConstraint {
                    kind: "irreflexive".into(),
                    target: relation_types[a].name.clone(),
                    params: Value::Null,
                });
                read.insert(t.clone());
            }
        }
    }

    // owl:AllDisjointClasses: every member is disjoint with every other.
    for t in triples
        .iter()
        .filter(|(_, p, o)| *p == rdf_type && *o == Term::Iri(owl("AllDisjointClasses")))
    {
        let Some(members) = triples
            .iter()
            .find(|(s, p, _)| *s == t.0 && *p == owl("members"))
        else {
            continue;
        };
        let idx: Vec<usize> = list_items(triples, &members.2)
            .iter()
            .filter_map(|m| iri(m).and_then(|m| class_at(&m, entity_types)))
            .collect();
        for &a in &idx {
            for &b in idx.iter().filter(|&&b| b != a) {
                let name = entity_types[b].name.clone();
                push_unique(&mut entity_types[a].disjoint_with, name);
            }
        }
        read.insert(t.clone());
        read.insert(members.clone());
    }

    // Restrictions a named class is a subclass of.
    let sub_class_of = format!("{RDFS}subClassOf");
    for link in triples.iter().filter(|(s, p, o)| {
        *p == sub_class_of && matches!(s, Term::Iri(_)) && matches!(o, Term::Blank(_))
    }) {
        let r = &link.2;
        let parts: Vec<&Triple> = triples.iter().filter(|(s, ..)| s == r).collect();
        let is_restriction = parts
            .iter()
            .any(|(_, p, o)| *p == rdf_type && *o == Term::Iri(owl("Restriction")));
        let Some(c) = iri(&link.0).and_then(|c| class_at(&c, entity_types)) else {
            continue;
        };
        let Some(on) = parts
            .iter()
            .find(|(_, p, _)| *p == owl("onProperty"))
            .and_then(|t| iri(&t.2))
        else {
            continue;
        };
        if !is_restriction {
            continue;
        }
        let count = |o: &Term| match o {
            Term::Literal(v) => v.trim().parse::<u64>().ok(),
            _ => None,
        };
        let (mut min, mut max, mut class, mut other) = (None, None, None, false);
        for (_, p, o) in &parts {
            let l = p.strip_prefix(OWL).unwrap_or(p);
            match l {
                "onProperty" => {}
                "cardinality" | "qualifiedCardinality" => {
                    min = count(o);
                    max = count(o);
                    other |= min.is_none();
                }
                "minCardinality" | "minQualifiedCardinality" => {
                    min = count(o);
                    other |= min.is_none();
                }
                "maxCardinality" | "maxQualifiedCardinality" => {
                    max = count(o);
                    other |= max.is_none();
                }
                "someValuesFrom" => {
                    min = Some(min.unwrap_or(0).max(1));
                    class = iri(o);
                    other |= class.is_none();
                }
                "onClass" => {
                    class = iri(o);
                    other |= class.is_none();
                }
                _ if *p == rdf_type => {}
                _ => other = true,
            }
        }
        if other || (min.is_none() && max.is_none()) {
            continue;
        }
        if let Some(rel) = rel_at(&on, relation_types) {
            let mut params = json!({ "relation": relation_types[rel].name });
            if let Some(n) = min {
                params["min"] = json!(n);
            }
            if let Some(n) = max {
                params["max"] = json!(n);
            }
            if let Some(cl) = class {
                params["class"] = json!(same_as_name(&cl, entity_types));
            }
            constraints.push(SchemaConstraint {
                kind: "relation_count".into(),
                target: entity_types[c].name.clone(),
                params,
            });
        } else {
            // A datatype property: only "at least one" fits the schema (`required`).
            if max.is_some() || min.unwrap_or(0) == 0 || class.is_some() {
                continue;
            }
            let prop = to_snake(&local_name(&on));
            let mut def = None;
            let mut cur = Some(c);
            for _ in 0..entity_types.len() {
                let Some(i) = cur else { break };
                if let Some(d) = entity_types[i].properties.get(&prop) {
                    def = Some(d.clone());
                    break;
                }
                cur = entity_types[i]
                    .subclass_of
                    .clone()
                    .and_then(|p| entity_types.iter().position(|e| e.name == p));
            }
            let Some(mut def) = def else { continue };
            def.required = true;
            entity_types[c].properties.insert(prop, def);
        }
        read.insert(link.clone());
        for t in parts {
            read.insert(t.clone());
        }
    }
}

pub(crate) fn to_snake(s: &str) -> String {
    upper_snake(s).to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_classes_properties_and_subclasses() {
        let ttl = r#"@prefix : <http://example.org/biz#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix xsd: <http://www.w3.org/2001/XMLSchema#> .
:Person a owl:Class ; rdfs:comment "A human being"@en .
:Company a owl:Class .
:Manager a owl:Class ; rdfs:subClassOf :Person .
:worksFor a owl:ObjectProperty , owl:FunctionalProperty ; rdfs:domain :Person ; rdfs:range :Company .
:founded a owl:DatatypeProperty ; rdfs:domain :Company ; rdfs:range xsd:date .
"#;
        let s = schema_from_turtle(ttl).unwrap();
        let names: Vec<&str> = s.entity_types.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["Person", "Company", "Manager"]);
        assert_eq!(s.entity_types[2].subclass_of.as_deref(), Some("Person"));
        assert_eq!(
            s.entity_types[0].description.as_deref(),
            Some("A human being")
        );
        let r = &s.relation_types[0];
        assert_eq!(
            (r.name.as_str(), r.source.as_str(), r.target.as_str()),
            ("WORKS_FOR", "Person", "Company")
        );
        assert_eq!(r.cardinality.as_deref(), Some("many_to_one"));
        assert_eq!(s.entity_types[1].properties["founded"].prop_type, "date");
        s.validate().unwrap();
    }
}
