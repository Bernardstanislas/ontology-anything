//! A schema written as plain English sentences, read by Rust with no model:
//!
//! ```text
//! A Customer has a name, an email (key) and a tier (one of gold, silver or bronze).
//! An Order has an order id (key), a total (number, in USD) and a placed date.
//! An Order is placed by one Customer.
//! A Wholesale Customer is a kind of Customer.
//! ```
//!
//! Types are Capitalized words (`Purchase Order` is the type `PurchaseOrder`); properties
//! are lowercase words (`order id` is `order_id`). Five sentence forms are read:
//!
//! - `A <Type> has <items>`: each item is a property, with an optional `(…)` note naming
//!   its type, `key`, `required`, `unique`, a unit (`in kg`) or `one of a, b or c`. An
//!   item naming another declared type (`many Orders`) is a `HAS_<TYPE>` relation.
//! - `A <Type> <verb> [one|many|…] <Type> [(one to many)]`: a relation named by the verb
//!   (`is placed by` is `PLACED_BY`); `one` means many-to-one, `many` many-to-many.
//! - `A <Type> is a [kind of] <Type>`: a subtype.
//! - `A <Type> is identified by <properties>`: its keys.
//! - `A <Type>'s <property> is <one of …|required|unique|a date|…>` and
//!   `A <Type> is <a description>`.
//!
//! Every sentence has to read. A sentence that does not, a note that is not one of the
//! above, two declarations that disagree, or a type named once that is one letter off a
//! declared one fail together, each with its line, so the schema is checked here
//! instead of by a person looking at a preview.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

use regex::Regex;
use serde_json::{json, Map, Value};

use super::OntologySchema;

const QUANT: &str = r"(?:exactly one|at most one|at least one|a single|one or more|zero or more|many|several|multiple|some|any|one|an|a|the)";

fn re(cell: &'static OnceLock<Regex>, pat: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pat).expect("prose schema regex"))
}

fn subject_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"^(?:(?i:a|an|the|each|every|all|any)\s+)?(\p{Lu}[\p{L}\p{N}_-]*(?:\s+\p{Lu}[\p{L}\p{N}_-]*)*)(?:'s|’s|'|’)?\s+(.+)$",
    )
}

fn possessive_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"^(?:(?i:a|an|the|each|every)\s+)?(\p{Lu}[\p{L}\p{N}_-]*(?:\s+\p{Lu}[\p{L}\p{N}_-]*)*)(?:'s|’s)\s+(.+?)\s+(?:is|are)\s+(.+)$",
    )
}

fn subtype_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        r"^(?:is|are)\s+(?:(?:a|an)\s+)?(?:(?:kind|type|subtype|sort)s?\s+of\s+(?:(?:a|an)\s+)?)?(\p{Lu}[\p{L}\p{N}_-]*(?:\s+\p{Lu}[\p{L}\p{N}_-]*)*)(?:\s*,?\s+(?:who|that|which|with)\b\s*(.*))?$",
    )
}

fn relation_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        &format!(
            r"^((?:\p{{Ll}}[\p{{L}}-]*\s+){{1,4}}?)(?:({QUANT})\s+)?(\p{{Lu}}[\p{{L}}\p{{N}}_-]*(?:\s+\p{{Lu}}[\p{{L}}\p{{N}}_-]*)*)\s*(?:\(([^)]*)\))?$"
        ),
    )
}

fn item_re() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    re(
        &R,
        &format!(
            r"^(?:(?:{QUANT}|optional|its|their)\s+)*?(?:({QUANT})\s+)?([\p{{L}}\p{{N}}][\p{{L}}\p{{N}}_ '’/-]*?)\s*(?:\((.*)\))?$"
        ),
    )
}

/// True when the text reads as plain-English schema sentences: no `key:` line, and its
/// first sentence starts with an article and a Capitalized type or a type and `has`.
pub fn looks_like_prose(text: &str) -> bool {
    static KEY: OnceLock<Regex> = OnceLock::new();
    let key = re(&KEY, r"^\s*[\w-]+\s*:(\s|$)");
    static START: OnceLock<Regex> = OnceLock::new();
    let start = re(
        &START,
        r"^(?:(?:A|An|Each|Every|The)\s+\p{Lu}|\p{Lu}[\p{L}\p{N}_-]*\s+(?:has|have)\s)",
    );
    if text.lines().any(|l| key.is_match(l)) {
        return false;
    }
    sentences(text)
        .first()
        .is_some_and(|(_, s)| start.is_match(s))
}

/// Splits text into sentences with the line each starts on. A sentence ends at `.`, `;`
/// or `!` before a space, at a blank line, or at a line break followed by a line that
/// starts a new sentence (not lowercase, not `(`). Bullets, numbering and `#` comment or
/// heading lines are skipped.
fn sentences(raw: &str) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut start = 0usize;
    fn flush(cur: &mut String, start: usize, out: &mut Vec<(usize, String)>) {
        let s = cur
            .trim()
            .trim_end_matches(['.', ';', '!'])
            .trim()
            .to_string();
        if !s.is_empty() {
            out.push((start, s));
        }
        cur.clear();
    }
    for (i, line) in raw.lines().enumerate() {
        let n = i + 1;
        let mut l = line.trim().trim_start_matches('\u{feff}');
        if l.is_empty() || l.starts_with('#') || l.starts_with("//") {
            flush(&mut cur, start, &mut out);
            continue;
        }
        let bullet = ["- ", "* ", "• "].iter().find(|b| l.starts_with(**b));
        let numbered = l
            .find(['.', ')'])
            .filter(|&p| p > 0 && l[..p].chars().all(|c| c.is_ascii_digit()));
        if let Some(b) = bullet {
            l = l[b.len()..].trim_start();
        } else if let Some(p) = numbered {
            l = l[p + 1..].trim_start();
        }
        let continues = bullet.is_none()
            && numbered.is_none()
            && l.chars()
                .next()
                .is_some_and(|c| c.is_lowercase() || c == '(');
        if !continues {
            flush(&mut cur, start, &mut out);
        }
        if cur.is_empty() {
            start = n;
        } else {
            cur.push(' ');
        }
        let chars: Vec<char> = l.chars().collect();
        let mut depth = 0i32;
        for (j, &c) in chars.iter().enumerate() {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            let ends = matches!(c, '.' | ';' | '!')
                && depth <= 0
                && chars.get(j + 1).is_none_or(|n| n.is_whitespace());
            if ends {
                flush(&mut cur, start, &mut out);
                start = n;
            } else {
                if cur.is_empty() {
                    start = n;
                }
                cur.push(c);
            }
        }
    }
    flush(&mut cur, start, &mut out);
    out
}

#[derive(Default, Clone)]
struct Prop {
    ty: String,
    explicit: bool,
    line: usize,
    required: bool,
    unique: bool,
    enum_values: Option<Vec<String>>,
    unit: Option<String>,
}

#[derive(Default)]
struct Ty {
    name: String,
    line: usize,
    description: Option<String>,
    props: Vec<(String, Prop)>,
    keys: Vec<String>,
    parent: Option<(String, usize)>,
}

struct Rel {
    name: String,
    source: String,
    target: String,
    cardinality: Option<&'static str>,
    line: usize,
}

#[derive(Default)]
struct Reader {
    /// Subject phrases written with `a`, `an`, `each` or `every`: singular as written.
    singular: BTreeSet<String>,
    /// Every type a sentence is about, after singular forms are settled.
    declared: BTreeSet<String>,
    types: Vec<Ty>,
    rels: Vec<Rel>,
    /// Types named only as a relation end or a parent, with the first line naming them.
    mentioned: BTreeMap<String, usize>,
    problems: Vec<(usize, String)>,
}

/// `Purchase Order` -> `PurchaseOrder`.
fn type_name(phrase: &str) -> String {
    phrase.split_whitespace().collect()
}

/// `order id` -> `order_id`.
fn snake(phrase: &str) -> String {
    let mut out = String::new();
    for w in phrase.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
        if w.is_empty() {
            continue;
        }
        if !out.is_empty() {
            out.push('_');
        }
        out.push_str(&w.to_lowercase());
    }
    out
}

fn looks_plural(word: &str) -> bool {
    word.ends_with('s') && !["ss", "us", "is"].iter().any(|e| word.ends_with(e))
}

fn singular(phrase: &str) -> String {
    let (head, last) = match phrase.rsplit_once(' ') {
        Some((h, l)) => (format!("{h} "), l),
        None => (String::new(), phrase),
    };
    if !looks_plural(last) {
        return phrase.to_string();
    }
    let one = if let Some(s) = last.strip_suffix("ies") {
        format!("{s}y")
    } else if ["sses", "xes", "ches", "shes"]
        .iter()
        .any(|e| last.ends_with(e))
    {
        last[..last.len() - 2].to_string()
    } else {
        last[..last.len() - 1].to_string()
    };
    format!("{head}{one}")
}

fn edit_distance(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.to_lowercase().chars().collect();
    let b: Vec<char> = b.to_lowercase().chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    for (i, ca) in a.iter().enumerate() {
        let mut cur = vec![i + 1];
        for (j, cb) in b.iter().enumerate() {
            cur.push(
                (prev[j] + usize::from(ca != cb))
                    .min(prev[j + 1] + 1)
                    .min(cur[j] + 1),
            );
        }
        prev = cur;
    }
    prev[b.len()]
}

/// The property type a note word names.
fn type_word(w: &str) -> Option<&'static str> {
    Some(match w.trim_start_matches("a ").trim_start_matches("an ") {
        "text" | "string" | "word" | "words" => "string",
        "number" | "decimal" | "float" | "amount" | "money" => "number",
        "integer" | "int" | "whole number" | "count" => "integer",
        "date" | "day" => "date",
        "datetime" | "date-time" | "timestamp" | "time" => "datetime",
        "boolean" | "bool" | "yes/no" | "yes or no" | "true/false" | "flag" => "boolean",
        _ => return None,
    })
}

/// A type guessed from the property's name when no note gives one.
fn inferred_type(name: &str) -> &'static str {
    let ends = |xs: &[&str]| {
        xs.iter()
            .any(|x| name == *x || name.ends_with(&format!("_{x}")))
    };
    if ends(&["date", "on", "birthday", "dob"]) {
        "date"
    } else if ends(&["at", "time", "timestamp"]) {
        "datetime"
    } else if name.starts_with("is_") || name.starts_with("has_") {
        "boolean"
    } else if ends(&[
        "price", "total", "amount", "cost", "balance", "weight", "height", "length", "width",
        "rate", "score", "salary", "revenue",
    ]) {
        "number"
    } else if ends(&["count", "quantity", "qty", "age", "year"]) || name.starts_with("number_of_") {
        "integer"
    } else {
        "string"
    }
}

/// Splits `a, b and c` (commas and `and` outside parentheses) into items.
fn split_list(s: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let mut depth = 0i32;
    let mut cur = String::new();
    for c in s.chars() {
        match c {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        if c == ',' && depth == 0 {
            parts.push(std::mem::take(&mut cur));
        } else {
            cur.push(c);
        }
    }
    parts.push(cur);
    let mut out = Vec::new();
    for p in parts {
        let mut rest = p.trim().to_string();
        if let Some(r) = rest.strip_prefix("and ") {
            rest = r.to_string();
        }
        // ` and ` outside parentheses.
        let mut depth = 0i32;
        let mut last = 0usize;
        let bytes: Vec<(usize, char)> = rest.char_indices().collect();
        for &(i, c) in &bytes {
            match c {
                '(' => depth += 1,
                ')' => depth -= 1,
                _ => {}
            }
            if depth == 0 && rest[i..].starts_with(" and ") {
                out.push(rest[last..i].trim().to_string());
                last = i + 5;
            }
        }
        out.push(rest[last..].trim().to_string());
    }
    out.retain(|s| !s.is_empty());
    out
}

/// `gold, silver or bronze` -> its values, as written.
fn enum_list(s: &str) -> Vec<String> {
    s.split([',', '|', '/'])
        .flat_map(|p| p.split(" or "))
        .map(|v| {
            v.trim()
                .trim_start_matches("or ")
                .trim_start_matches("and ")
                .trim_matches(['"', '\'', '`', '“', '”'])
                .trim()
                .to_string()
        })
        .filter(|v| !v.is_empty())
        .collect()
}

fn cardinality_of(
    quant: Option<&str>,
    plural: bool,
    note: Option<&str>,
) -> Result<Option<&'static str>, String> {
    if let Some(n) = note.map(str::trim).filter(|n| !n.is_empty()) {
        let k: String = n
            .to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join("_");
        return match k.as_str() {
            "one_to_one" => Ok(Some("one_to_one")),
            "one_to_many" => Ok(Some("one_to_many")),
            "many_to_one" => Ok(Some("many_to_one")),
            "many_to_many" => Ok(Some("many_to_many")),
            _ => Err(format!(
                "`({n})` is not a cardinality: write one to one, one to many, many to one or many to many"
            )),
        };
    }
    Ok(match quant {
        Some("exactly one" | "at most one" | "a single" | "one") => Some("many_to_one"),
        Some(
            "many" | "several" | "multiple" | "one or more" | "zero or more" | "at least one"
            | "some" | "any",
        ) => Some("many_to_many"),
        Some(_) => None,
        None if plural => Some("many_to_many"),
        None => None,
    })
}

impl Reader {
    /// The type a Capitalized phrase names: as written when it is a singular subject,
    /// else its singular form when the phrase looks plural.
    fn resolve(&self, phrase: &str) -> String {
        let p = phrase.split_whitespace().collect::<Vec<_>>().join(" ");
        if self.singular.contains(&p) {
            return type_name(&p);
        }
        type_name(&singular(&p))
    }

    fn ty(&mut self, name: &str, line: usize) -> &mut Ty {
        if let Some(i) = self.types.iter().position(|t| t.name == name) {
            return &mut self.types[i];
        }
        self.types.push(Ty {
            name: name.to_string(),
            line,
            ..Ty::default()
        });
        self.types.last_mut().expect("just pushed")
    }

    /// A type named as a relation end or a parent, not as a subject.
    fn mention(&mut self, name: &str, line: usize) {
        if !self.declared.contains(name) {
            self.mentioned.entry(name.to_string()).or_insert(line);
        }
        self.ty(name, line);
    }

    fn problem(&mut self, line: usize, msg: String) {
        self.problems.push((line, msg));
    }

    fn add_prop(&mut self, owner: &str, name: String, new: Prop) {
        let line = new.line;
        let mut clash = None;
        {
            let t = self.ty(owner, line);
            match t.props.iter_mut().find(|(n, _)| *n == name) {
                None => t.props.push((name.clone(), new)),
                Some((_, old)) => {
                    if new.explicit && old.explicit && new.ty != old.ty {
                        clash = Some(format!(
                            "{owner}.{name} is {} here but {} on line {}",
                            new.ty, old.ty, old.line
                        ));
                    } else if new.explicit && !old.explicit {
                        old.ty = new.ty.clone();
                        old.explicit = true;
                    }
                    match (&old.enum_values, &new.enum_values) {
                        (Some(a), Some(b)) if a != b => {
                            clash = Some(format!(
                                "{owner}.{name} is one of {} here but one of {} on line {}",
                                b.join(", "),
                                a.join(", "),
                                old.line
                            ))
                        }
                        (None, Some(b)) => old.enum_values = Some(b.clone()),
                        _ => {}
                    }
                    match (&old.unit, &new.unit) {
                        (Some(a), Some(b)) if a != b => {
                            clash = Some(format!(
                                "{owner}.{name} is in {b} here but in {a} on line {}",
                                old.line
                            ))
                        }
                        (None, Some(b)) => old.unit = Some(b.clone()),
                        _ => {}
                    }
                    old.required |= new.required;
                    old.unique |= new.unique;
                }
            }
        }
        if let Some(c) = clash {
            self.problem(line, c);
        }
    }

    fn add_key(&mut self, owner: &str, name: &str, line: usize) {
        let t = self.ty(owner, line);
        if !t.keys.iter().any(|k| k == name) {
            t.keys.push(name.to_string());
        }
    }

    fn add_rel(&mut self, rel: Rel) {
        if let Some(old) = self.rels.iter_mut().find(|r| r.name == rel.name) {
            if old.source != rel.source || old.target != rel.target {
                let msg = format!(
                    "{} joins {} to {} here but {} to {} on line {}; give one of them another verb",
                    rel.name, rel.source, rel.target, old.source, old.target, old.line
                );
                self.problem(rel.line, msg);
            } else {
                match (old.cardinality, rel.cardinality) {
                    (Some(a), Some(b)) if a != b => {
                        let msg = format!("{} is {b} here but {a} on line {}", rel.name, old.line);
                        self.problem(rel.line, msg);
                    }
                    (None, Some(b)) => old.cardinality = Some(b),
                    _ => {}
                }
            }
            return;
        }
        self.rels.push(rel);
    }

    /// Reads a `(…)` note on a property into `p` (and a key on `owner`).
    fn note(&mut self, owner: &str, name: &str, note: &str, p: &mut Prop, line: usize) {
        let note = note.replace("date and time", "datetime");
        let (head, values) = match note.find("one of") {
            // Values keep the spelling written.
            Some(i) => (&note[..i], Some(enum_list(&note[i + 6..]))),
            None => (note.as_str(), None),
        };
        if let Some(v) = values {
            if v.is_empty() {
                self.problem(line, format!("{owner}.{name}: `one of` lists no values"));
            } else {
                p.enum_values = Some(v);
            }
        }
        for raw in head.split([',', ';']).flat_map(|t| t.split(" and ")) {
            let raw = raw.trim();
            let tok = raw.to_lowercase();
            if tok.is_empty() || tok == "optional" {
                continue;
            }
            if let Some(t) = type_word(&tok) {
                p.ty = t.to_string();
                p.explicit = true;
            } else if matches!(tok.as_str(), "key" | "id" | "identifier" | "primary key") {
                self.add_key(owner, name, line);
            } else if matches!(tok.as_str(), "required" | "mandatory") {
                p.required = true;
            } else if tok == "unique" {
                p.unique = true;
            } else if let Some(u) = raw
                .strip_prefix("in ")
                .or_else(|| raw.strip_prefix("unit "))
            {
                p.unit = Some(u.trim().to_string());
            } else {
                self.problem(
                    line,
                    format!(
                        "{owner}.{name}: `{raw}` is not a type (text, number, integer, date, datetime, boolean), \
                         key, required, unique, a unit (`in kg`) or `one of …`"
                    ),
                );
            }
        }
    }

    fn has_items(&mut self, owner: &str, list: &str, line: usize) {
        for item in split_list(list) {
            let Some(c) = item_re().captures(&item) else {
                self.problem(
                    line,
                    format!("cannot read `{item}` as a property of {owner}"),
                );
                continue;
            };
            let quant = c.get(1).map(|m| m.as_str().to_lowercase());
            let words = c.get(2).map_or("", |m| m.as_str()).trim();
            let note = c.get(3).map(|m| m.as_str());
            // A declared type is a relation; anything else is a property.
            if words.chars().next().is_some_and(char::is_uppercase) {
                let target = self.resolve(words);
                if self.declared.contains(&target) {
                    match cardinality_of(quant.as_deref(), target != type_name(words), note) {
                        Ok(card) => {
                            let name = format!("HAS_{}", snake(&words_of(&target)).to_uppercase());
                            self.add_rel(Rel {
                                name,
                                source: owner.to_string(),
                                target,
                                cardinality: card,
                                line,
                            });
                        }
                        Err(e) => self.problem(line, format!("{owner} has {words}: {e}")),
                    }
                    continue;
                }
            }
            let name = snake(words);
            if name.is_empty() {
                self.problem(
                    line,
                    format!("cannot read `{item}` as a property of {owner}"),
                );
                continue;
            }
            let mut p = Prop {
                ty: inferred_type(&name).to_string(),
                line,
                ..Prop::default()
            };
            if let Some(n) = note {
                self.note(owner, &name, n, &mut p, line);
            }
            self.add_prop(owner, name, p);
        }
    }

    fn sentence(&mut self, line: usize, s: &str) {
        let s = s.trim();
        // `A Customer's tier is one of gold, silver or bronze`.
        if let Some(c) = possessive_re().captures(s) {
            let owner = self.resolve(&c[1]);
            let name = snake(&c[2]);
            let tail = c[3].trim();
            let mut p = Prop {
                ty: inferred_type(&name).to_string(),
                line,
                ..Prop::default()
            };
            let note = tail
                .strip_prefix("the ")
                .or_else(|| tail.strip_prefix("a "))
                .or_else(|| tail.strip_prefix("an "))
                .unwrap_or(tail);
            self.note(&owner, &name, note, &mut p, line);
            self.add_prop(&owner, name, p);
            return;
        }
        let Some(c) = subject_re().captures(s) else {
            self.problem(line, unread(s));
            return;
        };
        let owner = self.resolve(&c[1]);
        let rest = c[2].trim();
        self.ty(&owner, line);
        if let Some(keys) = rest
            .strip_prefix("is identified by ")
            .or_else(|| rest.strip_prefix("are identified by "))
        {
            for k in split_list(keys) {
                let k = k
                    .trim_start_matches("its ")
                    .trim_start_matches("their ")
                    .trim_start_matches("the ");
                let name = snake(k);
                let p = Prop {
                    ty: inferred_type(&name).to_string(),
                    line,
                    ..Prop::default()
                };
                self.add_prop(&owner, name.clone(), p);
                self.add_key(&owner, &name, line);
            }
            return;
        }
        if let Some(c) = subtype_re().captures(rest) {
            let parent = self.resolve(&c[1]);
            self.mention(&parent, line);
            let desc = c
                .get(2)
                .map(|m| m.as_str().trim())
                .filter(|d| !d.is_empty());
            let mut clash = None;
            {
                let t = self.ty(&owner, line);
                match &t.parent {
                    Some((p, l)) if *p != parent => {
                        clash = Some(format!(
                        "{owner} is a {parent} here but a {p} on line {l}; a type has one parent"
                    ))
                    }
                    _ => t.parent = Some((parent, line)),
                }
                if let Some(d) = desc {
                    t.description.get_or_insert_with(|| d.to_string());
                }
            }
            if let Some(m) = clash {
                self.problem(line, m);
            }
            return;
        }
        if let Some(list) = rest
            .strip_prefix("has ")
            .or_else(|| rest.strip_prefix("have "))
        {
            self.has_items(&owner, list, line);
            return;
        }
        if let Some(c) = relation_re().captures(rest) {
            // `is placed by` -> `PLACED_BY`, `is a member of` -> `MEMBER_OF`.
            let verb: Vec<&str> = c[1]
                .split_whitespace()
                .filter(|w| !matches!(*w, "is" | "are" | "be" | "a" | "an" | "the"))
                .collect();
            if !verb.is_empty() {
                // `Products belong to` names the same relation as `A Product belongs to`.
                let first = c[1].split_whitespace().next().unwrap_or("");
                let plural_subject = owner != type_name(&c_subject(s));
                let mut verb: Vec<String> = verb.iter().map(|w| w.to_string()).collect();
                if plural_subject && verb[0] == first && !first.ends_with('s') {
                    verb[0] = third_person(first);
                }
                let written = c[3].to_string();
                let target = self.resolve(&written);
                let quant = c.get(2).map(|m| m.as_str().to_lowercase());
                match cardinality_of(
                    quant.as_deref(),
                    target != type_name(&written),
                    c.get(4).map(|m| m.as_str()),
                ) {
                    Ok(card) => {
                        self.mention(&target, line);
                        self.add_rel(Rel {
                            name: snake(&verb.join(" ")).to_uppercase(),
                            source: owner,
                            target,
                            cardinality: card,
                            line,
                        });
                    }
                    Err(e) => self.problem(line, e),
                }
                return;
            }
        }
        // `A Customer is a person or company that buys from us`.
        if let Some(d) = rest
            .strip_prefix("is ")
            .or_else(|| rest.strip_prefix("are "))
        {
            if d.chars().next().is_some_and(char::is_lowercase) {
                let mut cs = d.chars();
                let d: String = cs
                    .next()
                    .map(|f| f.to_uppercase().chain(cs).collect())
                    .unwrap_or_default();
                self.ty(&owner, line).description = Some(d);
                return;
            }
        }
        self.problem(line, unread(s));
    }
}

/// The subject phrase of a sentence, as written.
fn c_subject(s: &str) -> String {
    subject_re()
        .captures(s)
        .map(|c| c[1].to_string())
        .unwrap_or_default()
}

/// `belong` -> `belongs`, `watch` -> `watches`, `carry` -> `carries`.
fn third_person(verb: &str) -> String {
    if ["s", "x", "z", "ch", "sh", "o"]
        .iter()
        .any(|e| verb.ends_with(e))
    {
        format!("{verb}es")
    } else if let Some(stem) = verb
        .strip_suffix('y')
        .filter(|s| !s.ends_with(['a', 'e', 'i', 'o', 'u']))
    {
        format!("{stem}ies")
    } else {
        format!("{verb}s")
    }
}

/// `PurchaseOrder` -> `Purchase Order` (for a `HAS_PURCHASE_ORDER` name).
fn words_of(ty: &str) -> String {
    let mut out = String::new();
    let mut prev_lower = false;
    for c in ty.chars() {
        if c.is_uppercase() && prev_lower {
            out.push(' ');
        }
        prev_lower = c.is_lowercase() || c.is_ascii_digit();
        out.push(c);
    }
    out
}

fn unread(s: &str) -> String {
    format!(
        "cannot read \"{s}\": write `A <Type> has <properties>`, `A <Type> <verb> <Type>`, \
         `A <Type> is a <Type>` or `A <Type> is identified by <property>` (types Capitalized)"
    )
}

/// Reads plain-English schema sentences. Returns the schema plus warnings, or every
/// problem found, one line each, with its line number.
pub fn schema_from_prose(raw: &str) -> Result<(OntologySchema, Vec<String>), String> {
    let sents = sentences(raw);
    let mut r = Reader::default();
    // Pass 1: the types sentences are about, so plurals and `has` items resolve.
    for (_, s) in &sents {
        if let Some(c) = possessive_re()
            .captures(s)
            .or_else(|| subject_re().captures(s))
        {
            let lead = s.split_whitespace().next().unwrap_or("").to_lowercase();
            if matches!(lead.as_str(), "a" | "an" | "each" | "every") {
                r.singular
                    .insert(c[1].split_whitespace().collect::<Vec<_>>().join(" "));
            }
        }
    }
    for (_, s) in &sents {
        if let Some(c) = possessive_re()
            .captures(s)
            .or_else(|| subject_re().captures(s))
        {
            let t = r.resolve(&c[1]);
            r.declared.insert(t);
        }
    }
    for (line, s) in &sents {
        r.sentence(*line, s);
    }
    if sents.is_empty() {
        r.problem(1, "no sentences".to_string());
    }
    // A type named once and never described, one or two letters off a described one,
    // is a typo: a person reading a preview would catch it.
    let mentioned: Vec<(String, usize)> = r
        .mentioned
        .iter()
        .filter(|(n, _)| !r.declared.contains(*n))
        .map(|(n, l)| (n.clone(), *l))
        .collect();
    for (name, line) in mentioned {
        let near = r
            .declared
            .iter()
            .filter(|d| {
                let dist = edit_distance(d, &name);
                dist > 0 && dist <= 2.min(name.chars().count() / 3)
            })
            .min_by_key(|d| edit_distance(d, &name))
            .cloned();
        if let Some(d) = near {
            r.problem(
                line,
                format!("{name} is named only here; did you mean {d}?"),
            );
        }
    }

    let mut warnings = Vec::new();
    if !r.problems.is_empty() {
        r.problems.sort_by_key(|(l, _)| *l);
        let n = r.problems.len();
        let lines: Vec<String> = r
            .problems
            .iter()
            .map(|(l, m)| format!("line {l}: {m}"))
            .collect();
        tracing::info!(problems = n, "plain-English schema rejected");
        return Err(format!(
            "plain-English schema: {n} problem{}:\n{}",
            if n == 1 { "" } else { "s" },
            lines.join("\n")
        ));
    }

    // Build this engine's schema JSON, so inline rules (`unique`) compile the usual way.
    let has_parent: BTreeSet<&str> = r
        .types
        .iter()
        .filter(|t| t.parent.is_some())
        .map(|t| t.name.as_str())
        .collect();
    let mut entity_types = Vec::new();
    for t in &r.types {
        let mut props = Map::new();
        for (n, p) in &t.props {
            let mut d = json!({"type": p.ty});
            if p.required {
                d["required"] = json!(true);
            }
            if p.unique {
                d["unique"] = json!(true);
            }
            if let Some(v) = &p.enum_values {
                d["enum_values"] = json!(v);
            }
            if let Some(u) = &p.unit {
                d["unit"] = json!(u);
            }
            props.insert(n.clone(), d);
        }
        let mut e = json!({"name": t.name, "properties": props});
        if let Some(d) = &t.description {
            e["description"] = json!(d);
        }
        if !t.keys.is_empty() {
            e["keys"] = json!(t.keys);
        }
        if let Some((p, _)) = &t.parent {
            e["subclass_of"] = json!(p);
        }
        if !t.props.is_empty() && t.keys.is_empty() && !has_parent.contains(t.name.as_str()) {
            warnings.push(format!(
                "plain-English schema: {} (line {}) has no key, so {} entities with the same name merge; \
                 mark a property `(key)` to keep them apart",
                t.name, t.line, t.name
            ));
        }
        entity_types.push(e);
    }
    let relation_types: Vec<Value> = r
        .rels
        .iter()
        .map(|rel| {
            let mut v = json!({"name": rel.name, "source": rel.source, "target": rel.target});
            if let Some(c) = rel.cardinality {
                v["cardinality"] = json!(c);
            }
            v
        })
        .collect();
    let mut v = json!({"entity_types": entity_types, "relation_types": relation_types});
    super::desugar_inline_rules(&mut v, false)?;
    let schema: OntologySchema =
        serde_json::from_value(v).map_err(|e| format!("plain-English schema: {e}"))?;
    schema
        .validate()
        .map_err(|e| format!("plain-English schema: {e}"))?;
    tracing::info!(
        sentences = sents.len(),
        entity_types = schema.entity_types.len(),
        relation_types = schema.relation_types.len(),
        warnings = warnings.len(),
        "plain-English schema read"
    );
    Ok((schema, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_sentences_with_their_lines() {
        let s = sentences("# Shop\nA Customer has a name.\nAn Order has a total (number,\n  in USD). An Order is placed by one Customer\n- A Product has a sku");
        let lines: Vec<usize> = s.iter().map(|(l, _)| *l).collect();
        assert_eq!(lines, vec![2, 3, 4, 5], "{s:?}");
        assert_eq!(s[1].1, "An Order has a total (number, in USD)");
    }

    #[test]
    fn singular_forms() {
        assert_eq!(singular("Categories"), "Category");
        assert_eq!(singular("Purchase Orders"), "Purchase Order");
        assert_eq!(singular("Boxes"), "Box");
        assert_eq!(singular("Address"), "Address");
        assert_eq!(singular("Status"), "Status");
    }
}
