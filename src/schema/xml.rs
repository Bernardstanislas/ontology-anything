//! A small XML reader for schema files (RDF/XML and OWL/XML): elements with resolved
//! namespaces, attributes and text. Handles comments, CDATA, processing instructions,
//! character references, the five predefined entities and the internal `<!ENTITY>`
//! declarations ontology files use for namespaces (`&owl;Class`). No DTD validation.
//!
//! Entities are read inertly and bounded, as Meta Ontology Lean reads them: expansion
//! may add at most [`MAX_ENTITY_GROWTH`] characters to a document (or the document's own
//! length, when that is more), counted at each declaration and at each reference, and
//! checked before the expansion is built, so an entity bomb (`&lol9;`) is refused in
//! milliseconds. An entity that refers to itself is refused. External (`SYSTEM`,
//! `PUBLIC`) and parameter (`%`) entities are never fetched or expanded; their names are
//! kept in [`Document::unread_entities`].

use std::collections::HashMap;

use tracing::warn;

pub(crate) const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

/// Characters entity expansion may add to one document (16 Mi, MOL's `maxEntityGrowth`).
pub(crate) const MAX_ENTITY_GROWTH: usize = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
pub(crate) struct Element {
    /// Namespace IRI (empty when none) and local name.
    pub ns: String,
    pub local: String,
    /// Attributes as (namespace, local name, value); `xmlns` declarations are left out.
    pub attrs: Vec<(String, String, String)>,
    pub children: Vec<Element>,
    /// Text directly inside the element (all text nodes joined).
    pub text: String,
}

impl Element {
    pub fn attr(&self, ns: &str, local: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, l, _)| n == ns && l == local)
            .map(|(.., v)| v.as_str())
    }

    /// An attribute by local name, in no namespace or any namespace.
    pub fn attr_any(&self, local: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(n, l, _)| n.is_empty() && l == local)
            .or_else(|| self.attrs.iter().find(|(_, l, _)| l == local))
            .map(|(.., v)| v.as_str())
    }

    pub fn name(&self) -> String {
        format!("{}{}", self.ns, self.local)
    }
}

pub(crate) struct Document {
    pub root: Element,
    /// External (`SYSTEM` / `PUBLIC`) and parameter entities, never fetched or expanded,
    /// in declaration order; a parameter entity's name keeps its `%`.
    pub unread_entities: Vec<String>,
}

impl Document {
    /// One plain-English line per entity left unread, for a reader's warnings.
    pub fn unread_warnings(&self) -> Vec<String> {
        self.unread_entities
            .iter()
            .map(|n| {
                if n.starts_with('%') {
                    format!("XML parameter entity '{n}' not expanded")
                } else {
                    format!("external XML entity '{n}' not fetched")
                }
            })
            .collect()
    }
}

pub(crate) fn parse(text: &str) -> Result<Document, String> {
    let c: Vec<char> = text.trim_start_matches('\u{feff}').chars().collect();
    // A very large file may use namespace entities on every line; it may at most double.
    let limit = MAX_ENTITY_GROWTH.max(c.len());
    let mut r = Reader {
        c,
        i: 0,
        entities: HashMap::new(),
        limit,
        budget: limit,
        unread: Vec::new(),
    };
    r.prolog()?;
    let scope = vec![HashMap::from([("xml".to_string(), XML_NS.to_string())])];
    let root = r.element(&scope)?;
    Ok(Document {
        root,
        unread_entities: r.unread,
    })
}

/// A declared internal entity: its expanded value, that value's length in characters,
/// and the entities it names that were not declared yet (so a cycle is seen).
struct Entity {
    value: String,
    chars: usize,
    pending: Vec<String>,
}

enum Rep<'a> {
    Char(char),
    Entity(&'a str, &'a Entity),
}

struct Reader {
    c: Vec<char>,
    i: usize,
    entities: HashMap<String, Entity>,
    /// Characters expansion may add to the whole document, and what is left of them.
    limit: usize,
    budget: usize,
    unread: Vec<String>,
}

impl Reader {
    fn line(&self) -> usize {
        self.c[..self.i.min(self.c.len())]
            .iter()
            .filter(|c| **c == '\n')
            .count()
            + 1
    }

    fn err<T>(&self, what: &str) -> Result<T, String> {
        Err(format!("XML line {}: {what}", self.line()))
    }

    fn starts(&self, s: &str) -> bool {
        s.chars()
            .enumerate()
            .all(|(k, ch)| self.c.get(self.i + k) == Some(&ch))
    }

    fn skip_ws(&mut self) {
        while self.c.get(self.i).is_some_and(|c| c.is_whitespace()) {
            self.i += 1;
        }
    }

    fn skip_past(&mut self, end: &str) -> Result<String, String> {
        let start = self.i;
        while self.i < self.c.len() {
            if self.starts(end) {
                let s: String = self.c[start..self.i].iter().collect();
                self.i += end.chars().count();
                return Ok(s);
            }
            self.i += 1;
        }
        self.err(&format!("missing '{end}'"))
    }

    /// XML declaration, comments, processing instructions and the DOCTYPE.
    fn prolog(&mut self) -> Result<(), String> {
        loop {
            self.skip_ws();
            if self.starts("<?") {
                self.skip_past("?>")?;
            } else if self.starts("<!--") {
                self.skip_past("-->")?;
            } else if self.starts("<!DOCTYPE") {
                self.doctype()?;
            } else if self.starts("<") {
                return Ok(());
            } else {
                return self.err("expected an element");
            }
        }
    }

    fn doctype(&mut self) -> Result<(), String> {
        let start = self.i;
        let mut depth = 0i32;
        let mut quote: Option<char> = None;
        while self.i < self.c.len() {
            let ch = self.c[self.i];
            match quote {
                Some(q) if ch == q => quote = None,
                Some(_) => {}
                None if ch == '"' || ch == '\'' => quote = Some(ch),
                None if ch == '[' => depth += 1,
                None if ch == ']' => depth -= 1,
                None if ch == '>' && depth <= 0 => {
                    let body: String = self.c[start..self.i].iter().collect();
                    self.i += 1;
                    return self.read_entities(&body);
                }
                None => {}
            }
            self.i += 1;
        }
        self.err("unterminated DOCTYPE")
    }

    /// `<!ENTITY owl "http://www.w3.org/2002/07/owl#" >` declarations. External and
    /// parameter entities are named in `unread`, never fetched.
    fn read_entities(&mut self, body: &str) -> Result<(), String> {
        let mut rest = body;
        while let Some(at) = rest.find("<!ENTITY") {
            rest = &rest[at + 8..];
            let mut t = rest.trim_start();
            let param = t.starts_with('%');
            if param {
                t = t[1..].trim_start();
            }
            let name: String = t.chars().take_while(|c| !c.is_whitespace()).collect();
            if name.is_empty() {
                continue;
            }
            let after = t[name.len()..].trim_start();
            let quote = after.chars().next().filter(|c| *c == '"' || *c == '\'');
            let Some(q) = quote.filter(|_| !param) else {
                let shown = if param { format!("%{name}") } else { name };
                warn!(
                    entity = %shown,
                    kind = if param { "parameter" } else { "external" },
                    "XML entity not expanded or fetched"
                );
                if !self.unread.contains(&shown) {
                    self.unread.push(shown);
                }
                continue;
            };
            let Some(end) = after[1..].find(q) else {
                continue;
            };
            let raw = &after[1..1 + end];
            let (value, pending) = self.expand(raw, Some(&name))?;
            if pending.contains(&name) {
                warn!(entity = %name, "recursive XML entity refused");
                return Err(format!("XML entity '{name}' refers to itself recursively"));
            }
            let chars = value.chars().count();
            self.entities.insert(
                name,
                Entity {
                    value,
                    chars,
                    pending,
                },
            );
        }
        Ok(())
    }

    /// What `&name;` stands for, or `None` to keep it as written.
    fn lookup<'a>(&'a self, name: &'a str) -> Option<Rep<'a>> {
        let ch = match name {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "quot" => Some('"'),
            "apos" => Some('\''),
            _ if name.starts_with("#x") || name.starts_with("#X") => {
                u32::from_str_radix(&name[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if name.starts_with('#') => name[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => return self.entities.get(name).map(|e| Rep::Entity(name, e)),
        };
        ch.map(Rep::Char)
    }

    /// Replaces the references in `s`. Counts first what the entities add, refusing
    /// before anything is built when that passes the document's budget. Returns the text
    /// and the undeclared entities it (or an entity it uses) names. `owner` is the entity
    /// being declared, named in the error instead of the one it uses.
    fn expand(&mut self, s: &str, owner: Option<&str>) -> Result<(String, Vec<String>), String> {
        if !s.contains('&') {
            return Ok((s.to_string(), Vec::new()));
        }
        let refs = |s: &'_ str| {
            let mut out = Vec::new();
            let mut from = 0;
            while let Some(at) = s[from..].find('&').map(|k| from + k) {
                match s[at..].find(';') {
                    // A stray `&` (`a & b &amp; c`) is text; the reference after it reads.
                    Some(end)
                        if s[at + 1..at + end]
                            .contains(|c: char| c == '&' || c.is_whitespace()) =>
                    {
                        from = at + 1;
                    }
                    Some(end) => {
                        out.push((at, at + end + 1));
                        from = at + end + 1;
                    }
                    None => break,
                }
            }
            out
        };
        let spans = refs(s);
        let mut grows = 0usize;
        let mut pending: Vec<String> = Vec::new();
        for &(a, b) in &spans {
            let name = &s[a + 1..b - 1];
            match self.lookup(name) {
                Some(Rep::Entity(n, e)) => {
                    grows = grows.saturating_add(e.chars.saturating_sub(b - a));
                    if grows > self.budget {
                        let who = owner.unwrap_or(n).to_string();
                        warn!(entity = %who, limit = self.limit, "XML entity expansion refused");
                        return Err(format!(
                            "XML entity expansion exceeds {} characters (entity '{who}')",
                            self.limit
                        ));
                    }
                    for p in e.pending.iter().filter(|_| owner.is_some()) {
                        if !pending.contains(p) {
                            pending.push(p.clone());
                        }
                    }
                }
                Some(Rep::Char(_)) => {}
                // Only a declaration needs its forward references (to see a cycle).
                None => {
                    if owner.is_some()
                        && !name.is_empty()
                        && !name.starts_with('#')
                        && !pending.iter().any(|p| p == name)
                    {
                        pending.push(name.to_string());
                    }
                }
            }
        }
        self.budget -= grows;
        let mut out = String::with_capacity(s.len() + grows);
        let mut last = 0;
        for (a, b) in spans {
            out.push_str(&s[last..a]);
            match self.lookup(&s[a + 1..b - 1]) {
                Some(Rep::Char(c)) => out.push(c),
                Some(Rep::Entity(_, e)) => out.push_str(&e.value),
                None => out.push_str(&s[a..b]),
            }
            last = b;
        }
        out.push_str(&s[last..]);
        Ok((out, pending))
    }

    fn unescape(&mut self, s: &str) -> Result<String, String> {
        self.expand(s, None).map(|(t, _)| t)
    }

    fn name(&mut self) -> String {
        let start = self.i;
        while self
            .c
            .get(self.i)
            .is_some_and(|c| !c.is_whitespace() && !matches!(c, '>' | '/' | '=' | '<'))
        {
            self.i += 1;
        }
        self.c[start..self.i].iter().collect()
    }

    fn element(&mut self, scope: &[HashMap<String, String>]) -> Result<Element, String> {
        if !self.starts("<") {
            return self.err("expected '<'");
        }
        self.i += 1;
        let qname = self.name();
        if qname.is_empty() {
            return self.err("empty element name");
        }
        let mut raw_attrs: Vec<(String, String)> = Vec::new();
        let mut decls: HashMap<String, String> = HashMap::new();
        let empty;
        loop {
            self.skip_ws();
            if self.starts("/>") {
                self.i += 2;
                empty = true;
                break;
            }
            if self.starts(">") {
                self.i += 1;
                empty = false;
                break;
            }
            let an = self.name();
            if an.is_empty() {
                return self.err(&format!("bad attribute in <{qname}>"));
            }
            self.skip_ws();
            if !self.starts("=") {
                return self.err(&format!("attribute {an} has no value"));
            }
            self.i += 1;
            self.skip_ws();
            let Some(q) = self
                .c
                .get(self.i)
                .copied()
                .filter(|c| *c == '"' || *c == '\'')
            else {
                return self.err(&format!("attribute {an} value is not quoted"));
            };
            self.i += 1;
            let v = self.skip_past(&q.to_string())?;
            let v = self.unescape(&v)?;
            if an == "xmlns" {
                decls.insert(String::new(), v);
            } else if let Some(p) = an.strip_prefix("xmlns:") {
                decls.insert(p.to_string(), v);
            } else {
                raw_attrs.push((an, v));
            }
        }
        let mut scope: Vec<HashMap<String, String>> = scope.to_vec();
        scope.push(decls);
        let resolve = |prefix: &str| -> String {
            scope
                .iter()
                .rev()
                .find_map(|m| m.get(prefix).cloned())
                .unwrap_or_default()
        };
        let (ns, local) = match qname.split_once(':') {
            Some((p, l)) => (resolve(p), l.to_string()),
            None => (resolve(""), qname.clone()),
        };
        let attrs = raw_attrs
            .into_iter()
            .map(|(n, v)| match n.split_once(':') {
                Some((p, l)) => (resolve(p), l.to_string(), v),
                None => (String::new(), n, v),
            })
            .collect();
        let mut el = Element {
            ns,
            local,
            attrs,
            children: Vec::new(),
            text: String::new(),
        };
        if empty {
            return Ok(el);
        }
        loop {
            if self.i >= self.c.len() {
                return self.err(&format!("<{qname}> is not closed"));
            }
            if self.starts("</") {
                self.i += 2;
                let close = self.name();
                self.skip_ws();
                if !self.starts(">") {
                    return self.err(&format!("bad closing tag </{close}"));
                }
                self.i += 1;
                if close != qname {
                    return self.err(&format!("</{close}> closes <{qname}>"));
                }
                return Ok(el);
            } else if self.starts("<!--") {
                self.skip_past("-->")?;
            } else if self.starts("<![CDATA[") {
                self.i += 9;
                let t = self.skip_past("]]>")?;
                el.text.push_str(&t);
            } else if self.starts("<?") {
                self.skip_past("?>")?;
            } else if self.starts("<") {
                let child = self.element(&scope)?;
                el.children.push(child);
            } else {
                let start = self.i;
                while self.i < self.c.len() && self.c[self.i] != '<' {
                    self.i += 1;
                }
                let t: String = self.c[start..self.i].iter().collect();
                let t = self.unescape(&t)?;
                el.text.push_str(&t);
            }
        }
    }
}

/// The root element's name without parsing the file: (prefix-or-empty, local).
pub(crate) fn root_name(text: &str) -> Option<String> {
    let mut rest = text.trim_start_matches('\u{feff}');
    loop {
        rest = rest.trim_start();
        if let Some(r) = rest.strip_prefix("<?") {
            rest = &r[r.find("?>")? + 2..];
        } else if let Some(r) = rest.strip_prefix("<!--") {
            rest = &r[r.find("-->")? + 3..];
        } else if rest.starts_with("<!DOCTYPE") {
            // Skip the internal subset, if any.
            let g = rest.find('>')?;
            let close = match rest.find('[') {
                Some(b) if b < g => {
                    let e = b + rest[b..].find(']')?;
                    e + rest[e..].find('>')? + 1
                }
                _ => g + 1,
            };
            rest = &rest[close..];
        } else {
            let r = rest.strip_prefix('<')?;
            let name: String = r
                .chars()
                .take_while(|c| !c.is_whitespace() && !matches!(c, '>' | '/'))
                .collect();
            return (!name.is_empty()).then_some(name);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_namespaces_entities_and_text() {
        let x = r##"<?xml version="1.0"?>
<!DOCTYPE rdf:RDF [ <!ENTITY owl "http://www.w3.org/2002/07/owl#" > ]>
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#" xmlns:owl="&owl;">
  <!-- c -->
  <owl:Class rdf:about="&owl;Thing"><x>a &amp; b<![CDATA[<c>]]></x></owl:Class>
</rdf:RDF>"##;
        assert_eq!(root_name(x).as_deref(), Some("rdf:RDF"));
        let d = parse(x).unwrap();
        let c = &d.root.children[0];
        assert_eq!(c.name(), "http://www.w3.org/2002/07/owl#Class");
        assert_eq!(
            c.attr("http://www.w3.org/1999/02/22-rdf-syntax-ns#", "about"),
            Some("http://www.w3.org/2002/07/owl#Thing")
        );
        assert_eq!(c.children[0].text, "a & b<c>");
        let d = parse("<r a=\"x & y &amp; z\">1 & 2 &lt; 3 &unknown; &#65;</r>").unwrap();
        assert_eq!(d.root.attr_any("a"), Some("x & y & z"));
        assert_eq!(d.root.text, "1 & 2 < 3 &unknown; A");
    }
    /// `<!ENTITY lol0 "lol">` and `<!ENTITY lolN "&lol(N-1);" x10>` up to `lol{n}`.
    fn laughs(n: usize, body: &str) -> String {
        let mut d =
            String::from("<?xml version=\"1.0\"?>\n<!DOCTYPE r [\n<!ENTITY lol0 \"lol\">\n");
        for k in 1..=n {
            d.push_str(&format!(
                "<!ENTITY lol{k} \"{}\">\n",
                format!("&lol{};", k - 1).repeat(10)
            ));
        }
        d.push_str("]>\n");
        d.push_str(body);
        d
    }

    #[test]
    fn entity_bomb_is_refused_fast() {
        let doc = laughs(9, "<r>&lol9;</r>");
        assert!(doc.len() < 1024, "{}", doc.len());
        let t = std::time::Instant::now();
        let e = parse(&doc).err().expect("a billion laughs must be refused");
        assert!(
            t.elapsed() < std::time::Duration::from_secs(1),
            "{:?}",
            t.elapsed()
        );
        assert!(e.contains("16777216") && e.contains("entity 'lol"), "{e}");
        // Within the budget the same shape still reads.
        let small = parse(&laughs(3, "<r a=\"&lol1;\">&lol3;</r>")).unwrap();
        assert_eq!(small.root.text.len(), 3000);
        assert_eq!(small.root.attr_any("a").map(str::len), Some(30));
    }

    #[test]
    fn entity_bomb_by_many_references_is_refused() {
        // A 1 Mi-char entity is fine once; twenty references add 20 Mi chars.
        let big = "a".repeat(1 << 20);
        let refs = "&big;".repeat(20);
        let doc = format!("<!DOCTYPE r [<!ENTITY big \"{big}\">]><r>&big;</r>");
        assert_eq!(parse(&doc).unwrap().root.text.len(), 1 << 20);
        let doc = format!("<!DOCTYPE r [<!ENTITY big \"{big}\">]><r>{refs}</r>");
        let e = parse(&doc)
            .err()
            .expect("twenty references must be refused");
        assert!(e.contains("16777216") && e.contains("entity 'big'"), "{e}");
        let doc = format!(
            "<!DOCTYPE r [<!ENTITY big \"{big}\">]><r>{}<x a=\"{refs}\"/></r>",
            "&big;".repeat(10)
        );
        assert!(parse(&doc).is_err());
    }

    #[test]
    fn entity_bomb_recursive_entity_is_refused() {
        let e = parse("<!DOCTYPE r [<!ENTITY a \"x&a;\">]><r>&a;</r>")
            .err()
            .unwrap();
        assert!(e.contains("'a'") && e.contains("itself"), "{e}");
        let e = parse("<!DOCTYPE r [<!ENTITY a \"&b;\"><!ENTITY b \"&a;\">]><r>&b;</r>")
            .err()
            .unwrap();
        assert!(e.contains("'b'") && e.contains("itself"), "{e}");
    }

    #[test]
    fn external_entity_is_named_not_fetched() {
        let x = r##"<?xml version="1.0"?>
<!DOCTYPE r [
  <!ENTITY owl "http://www.w3.org/2002/07/owl#">
  <!ENTITY sys SYSTEM "file:///etc/passwd">
  <!ENTITY pub PUBLIC "-//X//EN" "http://example.org/x.dtd">
  <!ENTITY % param SYSTEM "http://example.org/p.dtd">
  %param;
]>
<r a="&sys;">&owl;Class &pub;</r>"##;
        let d = parse(x).unwrap();
        assert_eq!(d.unread_entities, ["sys", "pub", "%param"]);
        assert_eq!(d.root.text, "http://www.w3.org/2002/07/owl#Class &pub;");
        assert_eq!(d.root.attr_any("a"), Some("&sys;"));
        assert_eq!(
            d.unread_warnings(),
            [
                "external XML entity 'sys' not fetched",
                "external XML entity 'pub' not fetched",
                "XML parameter entity '%param' not expanded",
            ]
        );
        assert!(parse("<r/>").unwrap().unread_entities.is_empty());
    }
}
