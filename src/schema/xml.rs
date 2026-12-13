//! A small XML reader for schema files (RDF/XML and OWL/XML): elements with resolved
//! namespaces, attributes and text. Handles comments, CDATA, processing instructions,
//! character references, the five predefined entities and the internal `<!ENTITY>`
//! declarations ontology files use for namespaces (`&owl;Class`). No DTD validation.

use std::collections::HashMap;

pub(crate) const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";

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
}

pub(crate) fn parse(text: &str) -> Result<Document, String> {
    let mut r = Reader {
        c: text.trim_start_matches('\u{feff}').chars().collect(),
        i: 0,
        entities: HashMap::new(),
    };
    r.prolog()?;
    let scope = vec![HashMap::from([("xml".to_string(), XML_NS.to_string())])];
    let root = r.element(&scope)?;
    Ok(Document { root })
}

struct Reader {
    c: Vec<char>,
    i: usize,
    entities: HashMap<String, String>,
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
                    self.read_entities(&body);
                    return Ok(());
                }
                None => {}
            }
            self.i += 1;
        }
        self.err("unterminated DOCTYPE")
    }

    /// `<!ENTITY owl "http://www.w3.org/2002/07/owl#" >` declarations.
    fn read_entities(&mut self, body: &str) {
        let mut rest = body;
        while let Some(at) = rest.find("<!ENTITY") {
            rest = &rest[at + 8..];
            let t = rest.trim_start();
            if t.starts_with('%') {
                continue;
            }
            let name: String = t.chars().take_while(|c| !c.is_whitespace()).collect();
            let after = t[name.len()..].trim_start();
            let Some(q) = after.chars().next().filter(|c| *c == '"' || *c == '\'') else {
                continue;
            };
            if let Some(end) = after[1..].find(q) {
                let value = after[1..1 + end].to_string();
                let value = self.unescape(&value);
                self.entities.insert(name, value);
            }
        }
    }

    fn unescape(&self, s: &str) -> String {
        if !s.contains('&') {
            return s.to_string();
        }
        let mut out = String::with_capacity(s.len());
        let mut rest = s;
        while let Some(at) = rest.find('&') {
            out.push_str(&rest[..at]);
            rest = &rest[at..];
            let Some(end) = rest.find(';') else {
                out.push_str(rest);
                return out;
            };
            let name = &rest[1..end];
            let rep = match name {
                "lt" => Some("<".to_string()),
                "gt" => Some(">".to_string()),
                "amp" => Some("&".to_string()),
                "quot" => Some("\"".to_string()),
                "apos" => Some("'".to_string()),
                _ if name.starts_with("#x") || name.starts_with("#X") => {
                    u32::from_str_radix(&name[2..], 16)
                        .ok()
                        .and_then(char::from_u32)
                        .map(String::from)
                }
                _ if name.starts_with('#') => name[1..]
                    .parse::<u32>()
                    .ok()
                    .and_then(char::from_u32)
                    .map(String::from),
                _ => self.entities.get(name).cloned(),
            };
            match rep {
                Some(r) => {
                    out.push_str(&r);
                    rest = &rest[end + 1..];
                }
                None => {
                    out.push('&');
                    rest = &rest[1..];
                }
            }
        }
        out.push_str(rest);
        out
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
            let v = self.unescape(&v);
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
                let t = self.unescape(&t);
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
    }
}
