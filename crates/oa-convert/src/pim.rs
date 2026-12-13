//! iCalendar (`.ics`) events and vCard (`.vcf`) contacts. Both are folded
//! `NAME;PARAM=V:value` lines; every fact cites the line its property starts on.

use tracing::{debug, info};

use crate::graph::Graph;
use crate::structured::Extracted;
use crate::Locator;

/// One unfolded content line.
#[derive(Debug, Clone)]
struct Prop {
    name: String,
    params: Vec<(String, String)>,
    value: String,
    line: u32,
    raw: String,
}

impl Prop {
    fn param(&self, key: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v.trim_matches('"'))
    }
    fn at(&self) -> Locator {
        Locator {
            line: Some(self.line),
            ..Locator::default()
        }
    }
}

fn unescape(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(o) => out.push(o),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Decodes vCard/iCal quoted-printable value (`=EA=B9=80...`) using the property's charset.
fn decode_qp_value(raw: &str, charset: Option<&str>) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' {
            if let (Some(&h), Some(&l)) = (bytes.get(i + 1), bytes.get(i + 2)) {
                if let Ok(v) = u8::from_str_radix(&format!("{}{}", h as char, l as char), 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    crate::eml::decode_charset(&out, charset)
}

/// Unfolds continuation lines (leading space/tab, plus vCard 2.1 quoted-printable trailing `=`)
/// and splits each property.
fn props(text: &str) -> Vec<Prop> {
    let mut lines: Vec<(u32, String)> = Vec::new();
    let mut qp_cont = false;
    for (i, l) in text.lines().enumerate() {
        let l = l.trim_end_matches('\r');
        if qp_cont && !lines.is_empty() {
            let last = &mut lines.last_mut().unwrap().1;
            if let Some(stripped) = l.strip_suffix('=') {
                last.push_str(stripped);
                qp_cont = true;
            } else {
                last.push_str(l);
                qp_cont = false;
            }
            continue;
        }
        if (l.starts_with(' ') || l.starts_with('\t')) && !lines.is_empty() {
            lines.last_mut().unwrap().1.push_str(&l[1..]);
        } else if !l.trim().is_empty() {
            let is_qp_line = l
                .split_once(':')
                .is_some_and(|(h, _)| h.to_ascii_uppercase().contains("QUOTED-PRINTABLE"));
            if is_qp_line && l.ends_with('=') {
                lines.push((i as u32 + 1, l[..l.len() - 1].to_string()));
                qp_cont = true;
            } else {
                lines.push((i as u32 + 1, l.to_string()));
            }
        }
    }
    let mut out = Vec::with_capacity(lines.len());
    for (line, raw) in lines {
        // The value starts at the first `:` outside a quoted parameter.
        let mut quoted = false;
        let Some(colon) = raw.char_indices().find_map(|(i, c)| {
            if c == '"' {
                quoted = !quoted;
            }
            (c == ':' && !quoted).then_some(i)
        }) else {
            continue;
        };
        let (head, value) = (&raw[..colon], &raw[colon + 1..]);
        let mut parts = head.split(';');
        let name = parts.next().unwrap_or("");
        // vCard groups: `item1.EMAIL`.
        let name = name.rsplit('.').next().unwrap_or(name).to_ascii_uppercase();
        let params: Vec<(String, String)> = parts
            .map(|p| match p.split_once('=') {
                Some((k, v)) => (k.to_ascii_uppercase(), v.to_string()),
                None => ("TYPE".to_string(), p.to_string()),
            })
            .collect();
        let is_qp = params.iter().any(|(k, v)| {
            (k == "ENCODING" || k == "TYPE") && v.eq_ignore_ascii_case("QUOTED-PRINTABLE")
        });
        let charset = params
            .iter()
            .find(|(k, _)| k == "CHARSET")
            .map(|(_, v)| v.trim_matches('"'));
        let decoded_value = if is_qp {
            decode_qp_value(value, charset)
        } else {
            value.to_string()
        };
        out.push(Prop {
            name,
            params,
            value: decoded_value,
            line,
            raw: raw.clone(),
        });
    }
    out
}

/// `20240105T091500Z` -> `2024-01-05T09:15:00Z`; `20240105` -> `2024-01-05`.
fn ical_time(v: &str) -> String {
    let v = v.trim();
    let b = v.as_bytes();
    if b.len() >= 8 && b[..8].iter().all(u8::is_ascii_digit) {
        let date = format!("{}-{}-{}", &v[..4], &v[4..6], &v[6..8]);
        if b.len() >= 15 && b[8] == b'T' && b[9..15].iter().all(u8::is_ascii_digit) {
            let z = if v.ends_with('Z') { "Z" } else { "" };
            return format!("{date}T{}:{}:{}{z}", &v[9..11], &v[11..13], &v[13..15]);
        }
        return date;
    }
    v.to_string()
}

/// A person from `ORGANIZER` / `ATTENDEE`: the `CN` name, else the mail address.
fn party(g: &mut Graph, p: &Prop) -> Option<String> {
    let email = p
        .value
        .trim()
        .strip_prefix("mailto:")
        .or_else(|| p.value.trim().strip_prefix("MAILTO:"))
        .unwrap_or(p.value.trim())
        .to_string();
    let name = p
        .param("CN")
        .map(str::to_string)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| email.clone());
    if name.is_empty() {
        return None;
    }
    let k = g.node(
        format!("person:{}", name.to_lowercase()),
        "Person",
        &name,
        &p.at(),
        &p.raw,
    );
    if email.contains('@') {
        g.prop(&k, "email", email);
    }
    Some(k)
}

pub(crate) fn ics(text: &str) -> crate::Result<Extracted> {
    let mut g = Graph::default();
    let all = props(text);
    let calendar = all
        .iter()
        .find(|p| p.name == "X-WR-CALNAME")
        .map(|p| (unescape(&p.value), p.clone()));
    let cal_key = calendar.as_ref().map(|(name, p)| {
        g.node(
            format!("calendar:{name}"),
            "Calendar",
            name,
            &p.at(),
            &p.raw,
        )
    });
    let mut events = 0usize;
    let mut todos = 0usize;
    let mut i = 0;
    while i < all.len() {
        let p = &all[i];
        let is_event = p.name == "BEGIN" && p.value.trim().eq_ignore_ascii_case("VEVENT");
        let is_todo = p.name == "BEGIN" && p.value.trim().eq_ignore_ascii_case("VTODO");
        if !is_event && !is_todo {
            i += 1;
            continue;
        }
        let begin = p.clone();
        let mut body: Vec<Prop> = Vec::new();
        let mut depth = 0;
        i += 1;
        while i < all.len() {
            let q = &all[i];
            if q.name == "BEGIN" {
                depth += 1; // VALARM inside an event/todo
            } else if q.name == "END" {
                if depth == 0 {
                    break;
                }
                depth -= 1;
            } else if depth == 0 {
                body.push(q.clone());
            }
            i += 1;
        }
        i += 1;
        let get = |n: &str| body.iter().find(|q| q.name == n);
        if is_todo {
            todos += 1;
            let summary = get("SUMMARY")
                .map(|q| unescape(&q.value))
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| format!("Task {todos}"));
            let due = get("DUE").map(|q| ical_time(&q.value));
            let uid = get("UID").map(|q| q.value.trim().to_string());
            let anchor = get("SUMMARY").unwrap_or(&begin);
            let key = format!(
                "task:{}",
                uid.clone()
                    .unwrap_or_else(|| format!("{summary}@{}", due.clone().unwrap_or_default()))
            );
            let tk = g.node(key, "Task", &summary, &anchor.at(), &anchor.raw);
            if let Some(d) = due {
                g.prop(&tk, "due", d);
            }
            for (prop, name) in [
                ("DESCRIPTION", "description"),
                ("STATUS", "status"),
                ("PRIORITY", "priority"),
                ("PERCENT-COMPLETE", "percent_complete"),
            ] {
                if let Some(q) = get(prop) {
                    let v = unescape(&q.value);
                    g.prop(&tk, name, crate::graph::clip_chars(&v, 500));
                }
            }
            if let Some(u) = uid {
                g.prop(&tk, "uid", u);
            }
            for q in body.iter().filter(|q| q.name == "ORGANIZER") {
                if let Some(pk) = party(&mut g, q) {
                    g.edge("ORGANIZES", &pk, &tk, &q.at(), &q.raw);
                }
            }
            for q in body.iter().filter(|q| q.name == "ATTENDEE") {
                if let Some(pk) = party(&mut g, q) {
                    g.edge("ASSIGNED_TO", &tk, &pk, &q.at(), &q.raw);
                }
            }
            if let (Some(ck), Some((_, cp))) = (&cal_key, &calendar) {
                g.edge(
                    "PART_OF",
                    &tk,
                    ck,
                    &anchor.at(),
                    &format!("{} / {}", cp.raw, anchor.raw),
                );
            }
            continue;
        }
        events += 1;
        let summary = get("SUMMARY")
            .map(|q| unescape(&q.value))
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("Event {events}"));
        let start = get("DTSTART").map(|q| ical_time(&q.value));
        let uid = get("UID").map(|q| q.value.trim().to_string());
        let anchor = get("SUMMARY").unwrap_or(&begin);
        let key = format!(
            "event:{}",
            uid.clone()
                .unwrap_or_else(|| format!("{summary}@{}", start.clone().unwrap_or_default()))
        );
        let ek = g.node(key, "Event", &summary, &anchor.at(), &anchor.raw);
        if let Some(s) = start {
            g.prop(&ek, "start", s);
        }
        if let Some(q) = get("DTEND") {
            g.prop(&ek, "end", ical_time(&q.value));
        }
        if let Some(tz) = get("DTSTART").and_then(|q| q.param("TZID")) {
            g.prop(&ek, "timezone", tz);
        }
        for (prop, name) in [
            ("DESCRIPTION", "description"),
            ("STATUS", "status"),
            ("URL", "url"),
            ("RRULE", "recurrence"),
        ] {
            if let Some(q) = get(prop) {
                let v = unescape(&q.value);
                g.prop(&ek, name, crate::graph::clip_chars(&v, 500));
            }
        }
        if let Some(u) = uid {
            g.prop(&ek, "uid", u);
        }
        if let Some(q) = get("LOCATION") {
            let place = unescape(&q.value);
            if !place.trim().is_empty() {
                let pk = g.node(
                    format!("place:{}", place.trim().to_lowercase()),
                    "Place",
                    place.trim(),
                    &q.at(),
                    &q.raw,
                );
                g.edge("HELD_AT", &ek, &pk, &q.at(), &q.raw);
            }
        }
        for q in body.iter().filter(|q| q.name == "ORGANIZER") {
            if let Some(pk) = party(&mut g, q) {
                g.edge("ORGANIZES", &pk, &ek, &q.at(), &q.raw);
            }
        }
        for q in body.iter().filter(|q| q.name == "ATTENDEE") {
            if let Some(pk) = party(&mut g, q) {
                if let Some(e) = g.edge("ATTENDS", &pk, &ek, &q.at(), &q.raw) {
                    if let Some(r) = q.param("ROLE") {
                        g.edge_prop(e, "role", r.to_ascii_lowercase());
                    }
                    if let Some(s) = q.param("PARTSTAT") {
                        g.edge_prop(e, "status", s.to_ascii_lowercase());
                    }
                }
            }
        }
        if let (Some(ck), Some((_, cp))) = (&cal_key, &calendar) {
            g.edge(
                "PART_OF",
                &ek,
                ck,
                &anchor.at(),
                &format!("{} / {}", cp.raw, anchor.raw),
            );
        }
    }
    if events == 0 && todos == 0 {
        debug!("calendar has no VEVENT or VTODO");
        return Err(crate::Error::Empty("ics"));
    }
    info!(
        events,
        todos,
        nodes = g.nodes.len(),
        edges = g.edges.len(),
        "calendar read"
    );
    Ok(Extracted {
        graph: g,
        prose: Vec::new(),
        title: calendar.map(|(n, _)| n),
    })
}

pub(crate) fn vcard(text: &str) -> crate::Result<Extracted> {
    let mut g = Graph::default();
    let all = props(text);
    let mut cards = 0usize;
    let mut i = 0;
    while i < all.len() {
        if !(all[i].name == "BEGIN" && all[i].value.trim().eq_ignore_ascii_case("VCARD")) {
            i += 1;
            continue;
        }
        let mut body: Vec<&Prop> = Vec::new();
        i += 1;
        while i < all.len() && all[i].name != "END" {
            body.push(&all[i]);
            i += 1;
        }
        i += 1;
        cards += 1;
        let get = |n: &str| body.iter().copied().find(|q| q.name == n);
        let name_prop = get("FN")
            .filter(|q| !q.value.trim().is_empty())
            .or_else(|| get("N"));
        let Some(np) = name_prop else {
            debug!(card = cards, "vcard without a name skipped");
            continue;
        };
        let name = if np.name == "N" {
            // `Family;Given;Middle;Prefix;Suffix`
            let f: Vec<String> = np.value.split(';').map(unescape).collect();
            [f.get(1), f.get(2), f.first()]
                .into_iter()
                .flatten()
                .map(|s| s.trim())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join(" ")
        } else {
            unescape(np.value.trim())
        };
        if name.is_empty() {
            continue;
        }
        let pk = g.node(
            format!("person:{}", name.to_lowercase()),
            "Person",
            &name,
            &np.at(),
            &np.raw,
        );
        for (prop, key) in [
            ("TITLE", "title"),
            ("ROLE", "role"),
            ("BDAY", "birthday"),
            ("URL", "url"),
            ("NICKNAME", "nickname"),
        ] {
            if let Some(q) = get(prop) {
                g.prop(&pk, key, unescape(q.value.trim()));
            }
        }
        let multi = |n: &str| -> Vec<String> {
            body.iter()
                .filter(|q| q.name == n)
                .map(|q| {
                    unescape(q.value.trim())
                        .trim_start_matches("tel:")
                        .to_string()
                })
                .filter(|v| !v.is_empty())
                .collect()
        };
        for (prop, key) in [("EMAIL", "email"), ("TEL", "phone")] {
            let vals = multi(prop);
            match vals.len() {
                0 => {}
                1 => g.prop(&pk, key, vals[0].clone()),
                _ => g.prop(&pk, key, vals),
            }
        }
        if let Some(q) = get("ADR") {
            let addr: Vec<String> = q
                .value
                .split(';')
                .map(unescape)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
            if !addr.is_empty() {
                g.prop(&pk, "address", addr.join(", "));
            }
        }
        if let Some(q) = get("ORG") {
            let mut units = q.value.split(';').map(unescape);
            let org = units.next().unwrap_or_default();
            let org = org.trim();
            if !org.is_empty() {
                let ok = g.node(
                    format!("org:{}", org.to_lowercase()),
                    "Organization",
                    org,
                    &q.at(),
                    &q.raw,
                );
                if let Some(e) = g.edge("WORKS_AT", &pk, &ok, &q.at(), &q.raw) {
                    if let Some(t) = get("TITLE") {
                        g.edge_prop(e, "title", unescape(t.value.trim()));
                    }
                }
                let dept: Vec<String> = units
                    .map(|u| u.trim().to_string())
                    .filter(|u| !u.is_empty())
                    .collect();
                if !dept.is_empty() {
                    g.prop(&pk, "department", dept.join(" / "));
                }
            }
        }
    }
    if g.is_empty() {
        return Err(crate::Error::Empty("vcard"));
    }
    info!(
        cards,
        people = g.nodes.iter().filter(|n| n.kind == "Person").count(),
        "contacts read"
    );
    Ok(Extracted {
        graph: g,
        prose: Vec::new(),
        title: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfolds_and_times() {
        let p =
            props("SUMMARY:Long\r\n  title\r\nATTENDEE;CN=\"Kim, Ann\";ROLE=CHAIR:mailto:a@x.io\n");
        assert_eq!(p[0].value, "Long title");
        assert_eq!(p[1].param("CN"), Some("Kim, Ann"));
        assert_eq!(p[1].line, 3);
        assert_eq!(ical_time("20240105T091500Z"), "2024-01-05T09:15:00Z");
        assert_eq!(ical_time("20240105"), "2024-01-05");
    }
}
