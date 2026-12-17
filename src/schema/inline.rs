//! Rules written next to a property, as JSON Schema and Pydantic users write them
//! (`price: {type: number, minimum: 0}`), compiled into the schema's `constraints` before
//! the schema is read, so every check and output format sees one form of each rule.
//!
//! - Property keys: `enum` (alias of `enum_values`), `pattern` (+ `flags`), `min` / `max`,
//!   `minimum` / `maximum`, `exclusive_minimum` / `exclusive_maximum` (also camelCase or a
//!   JSON Schema draft-4 boolean), `min_length` / `max_length` (also camelCase),
//!   `unique: true`, `less_than` / `less_than_or_equals` (another property's name) and
//!   `format` (`date`, `date-time`, `email`, `uri`).
//! - Entity keys: `key` (alias of `keys`), `required: [..]` and `unique: [..]` (a nested
//!   list is one rule over the properties together).
//! - `properties` may be a list of `{name, type, ...}` items, and a property may be a bare
//!   type (`price: number`).
//! - `labels` (or one text) on a property joins its `aliases`: the other names a table
//!   header or a JSON key may give it (`aliases: [Full Name, 성명]`).
//!
//! A rule already in `constraints` is not added twice; `enum` that differs from
//! `enum_values`, or a minimum above the maximum, fails with the property's path.

use serde_json::{json, Map, Value};

/// Property keys [`desugar_inline_rules`] compiles away.
pub(crate) const PROPERTY_RULE_KEYS: &[&str] = &[
    "enum",
    "pattern",
    "flags",
    "format",
    "min",
    "max",
    "minimum",
    "maximum",
    "exclusive_minimum",
    "exclusive_maximum",
    "exclusiveMinimum",
    "exclusiveMaximum",
    "min_length",
    "max_length",
    "minLength",
    "maxLength",
    "unique",
    "less_than",
    "less_than_or_equals",
    "labels",
];

/// Entity type keys [`desugar_inline_rules`] compiles away.
pub(crate) const ENTITY_RULE_KEYS: &[&str] = &["key", "required", "unique"];

/// Relation type keys [`desugar_inline_rules`] compiles away.
pub(crate) const RELATION_RULE_KEYS: &[&str] = &["required", "unique"];

/// `format` values and the pattern a text one compiles to (`None`: a property type).
const FORMATS: &[(&str, Option<&str>)] = &[
    ("date", None),
    ("date-time", None),
    ("datetime", None),
    ("email", Some(r"^[^@\s]+@[^@\s]+\.[^@\s]+$")),
    ("uri", Some(r"^[A-Za-z][A-Za-z0-9+.\-]*:\S+$")),
    ("url", Some(r"^[A-Za-z][A-Za-z0-9+.\-]*:\S+$")),
];

/// Compiles the rules written next to properties and on entity types of a raw schema
/// (JSON or YAML as a [`Value`]) into its `constraints`, in place, and returns how many it
/// read. With `lenient` (a schema a model wrote), a property whose rules contradict each
/// other keeps none of them and the rest still compile; otherwise every problem is an
/// error naming the property's path. A value that is not a schema mapping is left alone.
pub fn desugar_inline_rules(v: &mut Value, lenient: bool) -> Result<usize, String> {
    let Some(root) = v.as_object_mut() else {
        return Ok(0);
    };
    let mut errs: Vec<String> = Vec::new();
    let mut added: Vec<Value> = Vec::new();
    let mut read = 0usize;
    for (list, entity) in [("entity_types", true), ("relation_types", false)] {
        let Some(Value::Array(items)) = root.get_mut(list) else {
            continue;
        };
        for (i, item) in items.iter_mut().enumerate() {
            let Some(obj) = item.as_object_mut() else {
                continue;
            };
            let name = obj
                .get("name")
                .and_then(Value::as_str)
                .unwrap_or("?")
                .to_string();
            let at = format!("{list}[{i}] ({name})");
            let mut fail = |e: String| errs.push(e);
            if let Some(props) = obj.get_mut("properties") {
                match normalize_properties(std::mem::take(props), &at) {
                    Ok(p) => *props = p,
                    Err((p, e)) => {
                        *props = p;
                        fail(e);
                    }
                }
            }
            if let Some(Value::Object(props)) = obj.get_mut("properties") {
                for (pn, pd) in props.iter_mut() {
                    let Some(def) = pd.as_object_mut() else {
                        continue;
                    };
                    let path = format!("{at}.properties.{pn}");
                    match property_aliases(def, &path) {
                        Ok(()) => {}
                        Err(e) if lenient => {
                            tracing::warn!(target_path = %path, error = %e, "schema: dropped property aliases a model wrote");
                            def.remove("aliases");
                            def.remove("labels");
                        }
                        Err(e) => fail(e),
                    }
                    let mut work = def.clone();
                    match property_rules(&name, pn, &mut work, &path) {
                        Ok((n, rules)) => {
                            *def = work;
                            read += n;
                            added.extend(rules);
                        }
                        Err(e) if lenient => {
                            tracing::warn!(target_path = %path, error = %e, "schema: dropped contradicting inline rules a model wrote");
                            def.retain(|k, _| !PROPERTY_RULE_KEYS.contains(&k.as_str()));
                        }
                        Err(e) => fail(e),
                    }
                }
            }
            match type_rules(&name, obj, entity, &at) {
                Ok((n, rules)) => {
                    read += n;
                    added.extend(rules);
                }
                Err(e) if lenient => {
                    tracing::warn!(target_path = %at, error = %e, "schema: dropped inline type rules a model wrote");
                    let keys = if entity {
                        ENTITY_RULE_KEYS
                    } else {
                        RELATION_RULE_KEYS
                    };
                    obj.retain(|k, _| !keys.contains(&k.as_str()));
                }
                Err(e) => fail(e),
            }
        }
    }
    if !errs.is_empty() && !lenient {
        return Err(errs.join("; "));
    }
    for e in errs {
        tracing::warn!(error = %e, "schema: skipped an inline rule a model wrote");
    }
    if read == 0 {
        return Ok(0);
    }
    let constraints = root
        .entry("constraints")
        .or_insert_with(|| Value::Array(Vec::new()));
    if constraints.is_null() {
        *constraints = Value::Array(Vec::new());
    }
    let Some(list) = constraints.as_array_mut() else {
        // `constraints` that is not a list fails on read with serde's message.
        return Ok(read);
    };
    let mut merged = 0usize;
    for c in added {
        if list.iter().any(|x| same_rule(x, &c)) {
            merged += 1;
        } else {
            list.push(c);
        }
    }
    tracing::debug!(
        rules = read,
        merged,
        "schema: compiled {read} inline rule(s) into constraints"
    );
    Ok(read)
}

/// `properties` as the canonical map, from a list of `{name, ...}` items or bare types
/// (`price: number`). Other keys are kept for the key check. On a bad item the list is
/// returned as read so far, with the error.
fn normalize_properties(props: Value, at: &str) -> Result<Value, (Value, String)> {
    let def = |d: Value| match d {
        Value::String(t) => json!({ "type": t }),
        other => other,
    };
    match props {
        Value::Array(items) => {
            let mut out = Map::new();
            for (i, it) in items.into_iter().enumerate() {
                match it {
                    Value::String(n) if !n.trim().is_empty() => {
                        out.insert(n, json!({"type": "string"}));
                    }
                    Value::Object(mut m) => {
                        let Some(n) = m
                            .remove("name")
                            .and_then(|n| n.as_str().map(str::to_string))
                            .filter(|n| !n.trim().is_empty())
                        else {
                            return Err((
                                Value::Object(out),
                                format!("{at}.properties[{i}]: needs a `name`"),
                            ));
                        };
                        out.insert(n, Value::Object(m));
                    }
                    _ => {
                        return Err((
                            Value::Object(out),
                            format!("{at}.properties[{i}]: must be a name or a mapping"),
                        ))
                    }
                }
            }
            Ok(Value::Object(out))
        }
        Value::Object(m) => Ok(Value::Object(
            m.into_iter().map(|(k, d)| (k, def(d))).collect(),
        )),
        other => Ok(other),
    }
}

/// `aliases` and `labels` of one property as one list of texts under `aliases`, in the
/// order written, without blanks or repeats (one text is a list of one).
fn property_aliases(def: &mut Map<String, Value>, path: &str) -> Result<(), String> {
    let mut out: Vec<Value> = Vec::new();
    for key in ["aliases", "labels"] {
        let Some(v) = def.remove(key) else {
            continue;
        };
        let items = match v {
            Value::Null => Vec::new(),
            Value::String(s) => vec![Value::String(s)],
            Value::Array(items) => items,
            other => {
                return Err(format!(
                    "{path}: '{key}' must be a list of names, not {other}"
                ))
            }
        };
        for it in items {
            let Value::String(s) = it else {
                return Err(format!("{path}: '{key}' must be a list of names, not {it}"));
            };
            let s = s.trim();
            if !s.is_empty() && !out.iter().any(|x| x.as_str() == Some(s)) {
                out.push(Value::String(s.to_string()));
            }
        }
    }
    if !out.is_empty() {
        def.insert("aliases".into(), Value::Array(out));
    }
    Ok(())
}

fn constraint(kind: &str, target: String, params: Value) -> Value {
    json!({ "kind": kind, "target": target, "params": params })
}

/// Two constraints say the same thing: kind (any spelling), target and params (`{}` is
/// no params).
fn same_rule(a: &Value, b: &Value) -> bool {
    let kind = |c: &Value| {
        c.get("kind")
            .and_then(Value::as_str)
            .map(|k| k.trim().to_lowercase().replace('-', "_"))
    };
    let target = |c: &Value| {
        c.get("target")
            .and_then(Value::as_str)
            .map(|t| t.replace(' ', ""))
    };
    let params = |c: &Value| match c.get("params") {
        None | Some(Value::Null) => Value::Null,
        Some(Value::Object(m)) if m.is_empty() => Value::Null,
        Some(p) => p.clone(),
    };
    kind(a) == kind(b) && target(a) == target(b) && params(a) == params(b)
}

fn take<'a>(def: &mut Map<String, Value>, keys: &[&'a str]) -> Vec<(&'a str, Value)> {
    keys.iter()
        .filter_map(|k| def.remove(*k).map(|v| (*k, v)))
        .collect()
}

/// One bound out of its spellings: they must agree.
fn one_of(found: Vec<(&str, Value)>, path: &str) -> Result<Option<(String, Value)>, String> {
    let mut it = found.into_iter();
    let Some((k0, v0)) = it.next() else {
        return Ok(None);
    };
    for (k, v) in it {
        if v != v0 {
            return Err(format!("{path}: '{k0}' ({v0}) and '{k}' ({v}) differ"));
        }
    }
    Ok(Some((k0.to_string(), v0)))
}

fn bound_value(k: &str, v: &Value, path: &str) -> Result<(), String> {
    if v.is_number() || v.is_string() {
        Ok(())
    } else {
        Err(format!(
            "{path}: '{k}' must be a number or an ISO date, not {v}"
        ))
    }
}

/// `a` > `b` (`or_equal`: `a` >= `b`) for two numbers or two ISO dates.
fn above(a: &Value, b: &Value, or_equal: bool) -> Option<bool> {
    let ord = match (a, b) {
        (Value::Number(x), Value::Number(y)) => x.as_f64()?.partial_cmp(&y.as_f64()?)?,
        (Value::String(x), Value::String(y)) => x.cmp(y),
        _ => return None,
    };
    Some(ord.is_gt() || (or_equal && ord.is_eq()))
}

/// The rules on one property: the number read and the constraints they compile to. `def`
/// loses its rule keys and may gain `enum_values` or a `type`.
fn property_rules(
    owner: &str,
    prop: &str,
    def: &mut Map<String, Value>,
    path: &str,
) -> Result<(usize, Vec<Value>), String> {
    let target = format!("{owner}.{prop}");
    let mut read = 0usize;
    let mut out: Vec<Value> = Vec::new();

    // enum: the same as enum_values.
    if let Some(e) = def.remove("enum") {
        read += 1;
        let Value::Array(items) = e else {
            return Err(format!("{path}: 'enum' must be a list of values"));
        };
        let values: Vec<Value> = items
            .into_iter()
            .map(|v| match v {
                Value::String(s) => Value::String(s),
                other => Value::String(other.to_string()),
            })
            .collect();
        match def.get("enum_values") {
            Some(Value::Array(ev)) if *ev != values => {
                return Err(format!(
                    "{path}: 'enum' {} and 'enum_values' {} differ",
                    Value::Array(values),
                    Value::Array(ev.clone())
                ));
            }
            Some(Value::Array(_)) => {}
            _ => {
                def.insert("enum_values".into(), Value::Array(values));
            }
        }
    }

    // format: a type (`date`, `date-time`) or a pattern (`email`, `uri`).
    if let Some(f) = def.remove("format") {
        read += 1;
        let name = f.as_str().unwrap_or("").trim().to_lowercase();
        let Some((_, pat)) = FORMATS.iter().find(|(n, _)| *n == name) else {
            return Err(format!(
                "{path}: unsupported format {f} (use date, date-time, email or uri)"
            ));
        };
        let ty = def
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_lowercase);
        match pat {
            None => {
                let want = if name == "date" { "date" } else { "datetime" };
                match ty.as_deref() {
                    None | Some("string") | Some("text") => {
                        def.insert("type".into(), json!(want));
                    }
                    Some(t) if t == want => {}
                    Some(t) => {
                        return Err(format!("{path}: format '{name}' does not fit type '{t}'"))
                    }
                }
            }
            Some(p) => {
                if ty.is_none() {
                    def.insert("type".into(), json!("string"));
                }
                out.push(constraint(
                    "pattern",
                    target.clone(),
                    json!({ "pattern": p }),
                ));
            }
        }
    }

    // pattern (+ flags).
    let flags = def.remove("flags");
    match def.remove("pattern") {
        Some(Value::String(p)) => {
            read += 1;
            let mut params = json!({ "pattern": p });
            match flags {
                None => {}
                Some(Value::String(f)) => params["flags"] = json!(f),
                Some(f) => return Err(format!("{path}: 'flags' must be text, not {f}")),
            }
            if let Some(Err(e)) = super::constraint_pattern(&params) {
                return Err(format!("{path}: invalid pattern: {e}"));
            }
            out.push(constraint("pattern", target.clone(), params));
        }
        Some(p) => return Err(format!("{path}: 'pattern' must be text, not {p}")),
        None if flags.is_some() => return Err(format!("{path}: 'flags' needs a 'pattern'")),
        None => {}
    }

    // Range bounds and lengths.
    let mut params = Map::new();
    for (lo, inclusive, exclusive) in [
        (
            true,
            &["min", "minimum"][..],
            &["exclusive_minimum", "exclusiveMinimum"][..],
        ),
        (
            false,
            &["max", "maximum"][..],
            &["exclusive_maximum", "exclusiveMaximum"][..],
        ),
    ] {
        let (bound, flag) = if lo {
            ("min", "min_exclusive")
        } else {
            ("max", "max_exclusive")
        };
        let inc = one_of(take(def, inclusive), path)?;
        let exc = take(def, exclusive);
        read += usize::from(inc.is_some()) + exc.len();
        if let Some((k, v)) = &inc {
            bound_value(k, v, path)?;
            params.insert(bound.into(), v.clone());
        }
        let (flags, values): (Vec<_>, Vec<_>) = exc.into_iter().partition(|(_, v)| v.is_boolean());
        if let Some((k, v)) = one_of(values, path)? {
            bound_value(&k, &v, path)?;
            if let Some((ik, _)) = &inc {
                return Err(format!("{path}: give either '{ik}' or '{k}', not both"));
            }
            params.insert(bound.into(), v);
            params.insert(flag.into(), json!(true));
        } else if let Some((k, v)) = one_of(flags, path)? {
            // JSON Schema draft 4: `exclusiveMinimum: true` leaves `minimum` out.
            if v == json!(true) {
                if inc.is_none() {
                    return Err(format!("{path}: '{k}: true' needs a '{bound}imum'"));
                }
                params.insert(flag.into(), json!(true));
            }
        }
    }
    for (key, spellings) in [
        ("min_length", &["min_length", "minLength"][..]),
        ("max_length", &["max_length", "maxLength"][..]),
    ] {
        if let Some((k, v)) = one_of(take(def, spellings), path)? {
            read += 1;
            if v.as_u64().is_none() {
                return Err(format!("{path}: '{k}' must be a whole number, not {v}"));
            }
            params.insert(key.into(), v);
        }
    }
    if let (Some(lo), Some(hi)) = (params.get("min"), params.get("max")) {
        let open = params.contains_key("min_exclusive") || params.contains_key("max_exclusive");
        match above(lo, hi, open) {
            Some(true) => {
                return Err(format!(
                    "{path}: the minimum ({lo}) is above the maximum ({hi})"
                ))
            }
            Some(false) => {}
            None => {
                return Err(format!(
                    "{path}: the minimum ({lo}) and maximum ({hi}) must both be numbers or both be ISO dates"
                ))
            }
        }
    }
    if let (Some(lo), Some(hi)) = (params.get("min_length"), params.get("max_length")) {
        if lo.as_u64() > hi.as_u64() {
            return Err(format!(
                "{path}: min_length ({lo}) is above max_length ({hi})"
            ));
        }
    }
    if !params.is_empty() {
        out.push(constraint("range", target.clone(), Value::Object(params)));
    }

    // unique: true.
    match def.remove("unique") {
        None | Some(Value::Bool(false)) => {}
        Some(Value::Bool(true)) => {
            read += 1;
            out.push(constraint("unique", target.clone(), Value::Null));
        }
        Some(u) => return Err(format!("{path}: 'unique' must be true or false, not {u}")),
    }

    // less_than / less_than_or_equals: another property's name.
    for (key, or_equals) in [("less_than", false), ("less_than_or_equals", true)] {
        match def.remove(key) {
            None => {}
            Some(Value::String(other)) if !other.trim().is_empty() => {
                read += 1;
                if other.trim() == prop {
                    return Err(format!("{path}: '{key}' names the property itself"));
                }
                let params = if or_equals {
                    json!({ "other": other.trim(), "or_equals": true })
                } else {
                    json!({ "other": other.trim() })
                };
                out.push(constraint("less_than", target.clone(), params));
            }
            Some(o) => {
                return Err(format!(
                    "{path}: '{key}' must name another property, not {o}"
                ))
            }
        }
    }
    Ok((read, out))
}

/// Names in a `key`, `required` or `unique` list: one name or a list of names.
fn names(v: &Value) -> Option<Vec<String>> {
    match v {
        Value::String(s) if !s.trim().is_empty() => Some(vec![s.trim().to_string()]),
        Value::Array(a) => a
            .iter()
            .map(|x| {
                x.as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string)
            })
            .collect(),
        _ => None,
    }
}

/// `key`, `required: [..]` and `unique: [..]` on an entity or relation type.
fn type_rules(
    owner: &str,
    obj: &mut Map<String, Value>,
    entity: bool,
    at: &str,
) -> Result<(usize, Vec<Value>), String> {
    let mut read = 0usize;
    let mut out = Vec::new();
    if entity {
        if let Some(k) = obj.remove("key") {
            read += 1;
            let Some(key) = names(&k) else {
                return Err(format!(
                    "{at}: 'key' must be a property name or a list of them"
                ));
            };
            match obj.get("keys") {
                Some(existing) if names(existing).as_ref() != Some(&key) => {
                    return Err(format!("{at}: 'key' {k} and 'keys' {existing} differ"));
                }
                Some(_) => {}
                None => {
                    obj.insert("keys".into(), json!(key));
                }
            }
        }
    }
    if let Some(r) = obj.remove("required") {
        let Some(list) = (match &r {
            Value::Array(_) => names(&r),
            _ => None,
        }) else {
            return Err(format!("{at}: 'required' must list property names"));
        };
        let props = obj
            .entry("properties")
            .or_insert_with(|| Value::Object(Map::new()));
        if props.is_null() {
            *props = Value::Object(Map::new());
        }
        let Some(props) = props.as_object_mut() else {
            return Err(format!("{at}: 'properties' must be a mapping"));
        };
        for p in list {
            read += 1;
            match props.get_mut(&p) {
                Some(Value::Object(d)) => {
                    d.insert("required".into(), json!(true));
                }
                Some(_) => {}
                None => {
                    tracing::debug!(owner, property = %p, "schema: required lists an undeclared property; typed as string");
                    props.insert(p, json!({ "type": "string", "required": true }));
                }
            }
        }
    }
    if let Some(u) = obj.remove("unique") {
        let Value::Array(items) = &u else {
            return Err(format!("{at}: 'unique' must list property names"));
        };
        for item in items {
            read += 1;
            match names(item).as_deref() {
                Some([one]) => {
                    out.push(constraint("unique", format!("{owner}.{one}"), Value::Null))
                }
                Some(many) if !many.is_empty() => out.push(constraint(
                    "unique",
                    owner.to_string(),
                    json!({ "properties": many }),
                )),
                _ => {
                    return Err(format!(
                        "{at}: 'unique' items must be a property name or a list of them, not {item}"
                    ))
                }
            }
        }
    }
    Ok((read, out))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::OntologySchema;

    #[test]
    fn rules_next_to_properties_compile_into_constraints() {
        let mut v = json!({"entity_types": [{"name": "P", "key": "sku", "properties": {
            "sku": {"type": "string", "pattern": "^A", "flags": "i", "unique": true},
            "price": {"type": "number", "exclusiveMinimum": 0, "maximum": 9},
            "name": {"type": "string", "minLength": 1, "maxLength": 80}
        }}]});
        assert_eq!(desugar_inline_rules(&mut v, false).unwrap(), 7);
        let s: OntologySchema = serde_json::from_value(v).unwrap();
        s.validate().unwrap();
        assert_eq!(s.entity_types[0].keys, ["sku"]);
        let params = |t: &str, k: &str| {
            s.constraints
                .iter()
                .find(|c| c.target == t && c.kind == k)
                .map(|c| c.params.clone())
                .unwrap()
        };
        assert_eq!(
            params("P.sku", "pattern"),
            json!({"pattern": "^A", "flags": "i"})
        );
        assert_eq!(
            params("P.price", "range"),
            json!({"min": 0, "min_exclusive": true, "max": 9})
        );
        assert_eq!(
            params("P.name", "range"),
            json!({"min_length": 1, "max_length": 80})
        );
        assert_eq!(params("P.sku", "unique"), Value::Null);
    }

    #[test]
    fn a_model_schema_keeps_its_pattern_as_a_constraint() {
        let s = OntologySchema::from_model_text(
            r#"{"entities": [{"name": "Part", "properties": {"code": {"type": "string", "pattern": "^P-[0-9]+$", "min": "x"}}}]}"#,
        )
        .unwrap();
        // `min: "x"` without a maximum is a bound; the pattern stays either way.
        assert!(s.constraints.iter().any(|c| c.kind == "pattern"
            && c.target == "Part.code"
            && c.params["pattern"] == "^P-[0-9]+$"));
    }

    #[test]
    fn a_schema_without_inline_rules_is_left_as_written() {
        let v0 = json!({"entity_types": [{"name": "A", "properties": {"x": {"type": "string"}}}]});
        let mut v = v0.clone();
        assert_eq!(desugar_inline_rules(&mut v, false).unwrap(), 0);
        assert_eq!(v, v0);
    }
}
