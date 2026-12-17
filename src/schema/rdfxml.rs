//! Reads RDF/XML (`.owl`, `.rdf`, `.xml`, such as pizza.owl or wine.owl) into RDF triples,
//! which [`super::turtle::schema_from_triples`] turns into a schema exactly as it does
//! for Turtle: `rdf:Description` and typed node elements (`owl:Class`,
//! `owl:ObjectProperty`, `owl:DatatypeProperty`...), `rdf:about` / `rdf:ID` /
//! `rdf:nodeID`, `xml:base`, `rdf:resource`, nested node elements, property attributes
//! and `rdf:parseType="Resource" | "Collection" | "Literal"`.

use super::turtle::{Term, Triple, RDF};
use super::xml::{self, Element, XML_NS};

/// Resolves `rel` against `base` (enough for ontology files: fragments, absolute IRIs
/// and paths next to the base).
pub(crate) fn resolve(base: &str, rel: &str) -> String {
    if rel.contains("://") || rel.starts_with("urn:") || rel.starts_with("mailto:") {
        return rel.to_string();
    }
    let doc = base.split('#').next().unwrap_or(base);
    if rel.is_empty() {
        return doc.to_string();
    }
    if rel.starts_with('#') {
        return format!("{doc}{rel}");
    }
    if base.is_empty() {
        return rel.to_string();
    }
    match doc.rfind('/') {
        Some(at) if !doc[..at].ends_with('/') => format!("{}{rel}", &doc[..=at]),
        _ => format!("{doc}/{rel}"),
    }
}

struct Ctx {
    triples: Vec<Triple>,
    blanks: usize,
    /// Per triple, 1 + the index in `paths` of the element it is written in.
    at: Vec<u32>,
    paths: Vec<String>,
    /// External and parameter XML entities left unread, one warning each.
    notes: Vec<String>,
}

impl Ctx {
    fn push(&mut self, t: Triple, path: &str) {
        if self.paths.last().map(String::as_str) != Some(path) {
            self.paths.push(path.to_string());
        }
        self.triples.push(t);
        self.at.push(self.paths.len() as u32);
    }

    fn blank(&mut self) -> Term {
        self.blanks += 1;
        Term::Blank(format!("x{}", self.blanks))
    }
}

fn rdf(l: &str) -> String {
    format!("{RDF}{l}")
}

fn base_of(el: &Element, base: &str) -> String {
    match el.attr(XML_NS, "base") {
        Some(b) => resolve(base, b),
        None => base.to_string(),
    }
}

fn lang_of<'a>(el: &'a Element, inherited: Option<&'a str>) -> Option<&'a str> {
    match el.attr(XML_NS, "lang") {
        Some("") => None,
        Some(l) => Some(l),
        None => inherited,
    }
}

/// Every triple of an RDF/XML document, and one warning per XML entity left unread.
pub(crate) fn parse_terms(text: &str) -> Result<(Vec<Triple>, Vec<String>), String> {
    read(text).map(|cx| (cx.triples, cx.notes))
}

/// The paths of `el`'s children: `{parent}/{local}[n]`, `n` counting the siblings of
/// that name from 1.
fn child_paths<'e>(parent: &str, el: &'e Element) -> Vec<(String, &'e Element)> {
    let mut seen: Vec<(&str, &str, usize)> = Vec::new();
    el.children
        .iter()
        .map(|c| {
            let n = match seen
                .iter_mut()
                .find(|(ns, l, _)| *ns == c.ns && *l == c.local)
            {
                Some(s) => {
                    s.2 += 1;
                    s.2
                }
                None => {
                    seen.push((&c.ns, &c.local, 1));
                    1
                }
            };
            (format!("{parent}/{}[{n}]", c.local), c)
        })
        .collect()
}

fn read(text: &str) -> Result<Ctx, String> {
    let doc = xml::parse(text)?;
    let mut cx = Ctx {
        triples: Vec::new(),
        blanks: 0,
        at: Vec::new(),
        paths: Vec::new(),
        notes: doc.unread_warnings(),
    };
    let base = base_of(&doc.root, "");
    let lang = lang_of(&doc.root, None);
    let root = format!("/{}", doc.root.local);
    if doc.root.ns == RDF && doc.root.local == "RDF" {
        for (path, n) in child_paths(&root, &doc.root) {
            node(&mut cx, n, &base, lang, &path)?;
        }
    } else {
        node(&mut cx, &doc.root, &base, lang, &root)?;
    }
    Ok(cx)
}

/// Every triple of an RDF/XML document with the path of the element it is written in
/// (`/RDF/Person[2]/knows[1]`).
pub(crate) fn parse_located(text: &str) -> Result<super::turtle::LocatedTriples, String> {
    let cx = read(text)?;
    let n = cx.triples.len();
    Ok(super::turtle::LocatedTriples {
        triples: cx.triples,
        lines: vec![0; n],
        pointers: cx.at,
        graphs: vec![0; n],
        names: cx.paths,
        errors: Vec::new(),
        notes: cx.notes,
    })
}

fn node(
    cx: &mut Ctx,
    el: &Element,
    base: &str,
    inherited_lang: Option<&str>,
    path: &str,
) -> Result<Term, String> {
    let base = base_of(el, base);
    let lang = lang_of(el, inherited_lang);
    let subject = if let Some(a) = el.attr(RDF, "about") {
        Term::Iri(resolve(&base, a))
    } else if let Some(id) = el.attr(RDF, "ID") {
        Term::Iri(resolve(&base, &format!("#{id}")))
    } else if let Some(n) = el.attr(RDF, "nodeID") {
        Term::Blank(format!("n{n}"))
    } else {
        cx.blank()
    };
    if !(el.ns == RDF && el.local == "Description") {
        cx.push((subject.clone(), rdf("type"), Term::Iri(el.name())), path);
    }
    for (ns, local, v) in &el.attrs {
        if ns == XML_NS || ns.is_empty() {
            continue;
        }
        if ns == RDF {
            if local == "type" {
                cx.push(
                    (subject.clone(), rdf("type"), Term::Iri(resolve(&base, v))),
                    path,
                );
            }
            continue;
        }
        cx.push(
            (
                subject.clone(),
                format!("{ns}{local}"),
                Term::literal(v.clone(), None, lang.map(str::to_string)),
            ),
            path,
        );
    }
    for (p_path, p) in child_paths(path, el) {
        property(cx, &subject, p, &base, lang, &p_path)?;
    }
    Ok(subject)
}

fn property(
    cx: &mut Ctx,
    subject: &Term,
    el: &Element,
    base: &str,
    inherited_lang: Option<&str>,
    path: &str,
) -> Result<(), String> {
    let base = base_of(el, base);
    let lang = lang_of(el, inherited_lang);
    let pred = el.name();
    if el.ns.is_empty() {
        return Err(format!(
            "RDF/XML: property element <{}> has no namespace",
            el.local
        ));
    }
    let object = match el.attr(RDF, "parseType") {
        Some("Resource") => {
            let b = cx.blank();
            for (c_path, c) in child_paths(path, el) {
                property(cx, &b, c, &base, lang, &c_path)?;
            }
            b
        }
        Some("Collection") => {
            let mut items = Vec::new();
            for (c_path, c) in child_paths(path, el) {
                items.push(node(cx, c, &base, lang, &c_path)?);
            }
            let mut rest = Term::Iri(rdf("nil"));
            for item in items.into_iter().rev() {
                let cell = cx.blank();
                cx.push((cell.clone(), rdf("first"), item), path);
                cx.push((cell.clone(), rdf("rest"), rest), path);
                rest = cell;
            }
            rest
        }
        Some("Literal") => Term::literal(el.text.trim().to_string(), Some(rdf("XMLLiteral")), None),
        Some(_) => Term::literal(el.text.trim().to_string(), None, lang.map(str::to_string)),
        None => {
            if let Some(r) = el.attr(RDF, "resource") {
                Term::Iri(resolve(&base, r))
            } else if let Some(n) = el.attr(RDF, "nodeID") {
                Term::Blank(format!("n{n}"))
            } else if let Some((c_path, c)) = child_paths(path, el).into_iter().next() {
                node(cx, c, &base, lang, &c_path)?
            } else {
                let extra: Vec<&(String, String, String)> = el
                    .attrs
                    .iter()
                    .filter(|(ns, ..)| !ns.is_empty() && ns != RDF && ns != XML_NS)
                    .collect();
                if extra.is_empty() {
                    if let Some(dt) = el.attr(RDF, "datatype") {
                        Term::literal(el.text.trim().to_string(), Some(resolve(&base, dt)), None)
                    } else {
                        Term::literal(el.text.trim().to_string(), None, lang.map(str::to_string))
                    }
                } else {
                    // `<p ex:a="1"/>`: a blank node carrying the attributes.
                    let b = cx.blank();
                    for (ns, local, v) in extra {
                        cx.push(
                            (
                                b.clone(),
                                format!("{ns}{local}"),
                                Term::literal(v.clone(), None, lang.map(str::to_string)),
                            ),
                            path,
                        );
                    }
                    b
                }
            }
        }
    };
    cx.push((subject.clone(), pred, object), path);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_typed_nodes_resources_and_collections() {
        let x = r##"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
  xmlns:rdfs="http://www.w3.org/2000/01/rdf-schema#" xmlns:owl="http://www.w3.org/2002/07/owl#"
  xml:base="http://ex.org/o">
  <owl:Class rdf:ID="A"><rdfs:subClassOf rdf:resource="#B"/></owl:Class>
  <owl:Class rdf:about="#C"><owl:unionOf rdf:parseType="Collection">
    <rdf:Description rdf:about="#A"/><owl:Class rdf:about="#B"/></owl:unionOf></owl:Class>
</rdf:RDF>"##;
        let (t, _) = parse_terms(x).unwrap();
        assert!(t.contains(&(
            Term::Iri("http://ex.org/o#A".into()),
            "http://www.w3.org/2000/01/rdf-schema#subClassOf".into(),
            Term::Iri("http://ex.org/o#B".into())
        )));
        assert!(t
            .iter()
            .any(|(_, p, o)| p == &rdf("first") && *o == Term::Iri("http://ex.org/o#B".into())));
    }

    #[test]
    fn preserves_xml_lang_and_rdf_datatype_and_class_one_of() {
        let x = r##"<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
  xmlns:rdfs="http://www.w3.org/2000/01/rdf-schema#"
  xmlns:owl="http://www.w3.org/2002/07/owl#"
  xmlns:xsd="http://www.w3.org/2001/XMLSchema#"
  xml:base="http://ex.org/o">
  <owl:Class rdf:about="#Sugar">
    <rdfs:comment xml:lang="FR">Sucre</rdfs:comment>
    <rdfs:comment xml:lang="en">Sugar level</rdfs:comment>
    <owl:oneOf rdf:parseType="Collection">
      <rdf:Description rdf:about="#Dry"/>
      <rdf:Description rdf:about="#Sweet"/>
    </owl:oneOf>
  </owl:Class>
  <owl:DatatypeProperty rdf:about="#score">
    <rdfs:domain rdf:resource="#Sugar"/>
    <rdfs:range>
      <rdfs:Datatype>
        <owl:oneOf rdf:parseType="Collection">
          <rdf:Description rdf:about="#unused"/>
        </owl:oneOf>
      </rdfs:Datatype>
    </rdfs:range>
  </owl:DatatypeProperty>
  <rdf:Description rdf:about="#s">
    <rdfs:label rdf:datatype="http://www.w3.org/2001/XMLSchema#integer">1</rdfs:label>
    <rdfs:label rdf:datatype="http://www.w3.org/2001/XMLSchema#string">1</rdfs:label>
  </rdf:Description>
</rdf:RDF>"##;
        let (t, _) = parse_terms(x).unwrap();
        let int_lit = Term::literal(
            "1",
            Some("http://www.w3.org/2001/XMLSchema#integer".into()),
            None,
        );
        let str_lit = Term::plain_literal("1");
        let fr_lit = Term::literal("Sucre", None, Some("fr".into()));
        assert!(t.iter().any(|(_, _, o)| *o == int_lit));
        assert!(t.iter().any(|(_, _, o)| *o == str_lit));
        assert!(t.iter().any(|(_, _, o)| *o == fr_lit));
        assert_ne!(int_lit, str_lit);

        let (schema, _) = super::super::turtle::schema_from_triples(t, "RDF/XML").unwrap();
        let sugar = schema
            .entity_types
            .iter()
            .find(|e| e.name == "Sugar")
            .unwrap();
        assert_eq!(sugar.description.as_deref(), Some("Sugar level"));
        assert_eq!(
            sugar.properties["name"].enum_values,
            Some(vec!["Dry".into(), "Sweet".into()])
        );
    }
}
