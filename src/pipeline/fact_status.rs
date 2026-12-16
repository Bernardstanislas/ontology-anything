//! Fact status: whether an extracted fact still holds.
//!
//! A fact is `superseded` when the source corrects, amends or replaces it (the older
//! value), and `retracted` when the source withdraws, cancels or voids it (with the
//! reason quoted). A fact with no status is current. Statuses come from two places:
//!
//! 1. The extraction model marks them (`"status"`, `"retracted_reason"`) when the source
//!    has correction or withdrawal words ([`asks_for_status`] adds [`PROMPT_RULE`] to the
//!    prompt only then). A mark is kept only when the fact's quote or sentence states a
//!    correction or withdrawal ([`accept`]); otherwise it is dropped and logged.
//! 2. Deterministically ([`settle`], run on every strategy's result): of two relations in
//!    one cardinality slot, or two versions of one entity, the one whose `valid_until`
//!    ends at or before the other's `valid_from` is superseded.
//!
//! auto-ontology-mcp keeps both kinds as history (`_status`, `status`), and
//! `run_sql(current=true)` or `_status NOT IN ('superseded','retracted')` reads only the
//! current facts.

use serde_json::{Map, Value};
use std::collections::{BTreeMap, HashMap};
use tracing::{debug, info};

use crate::ir::{Entity, FactStatus, OntologyIR, Relation};
use crate::schema::{OntologySchema, PropertyDef};
use crate::serializer::auto_ontology_mcp::normalize_temporal;

/// Words that say a value was corrected, amended or replaced (lowercase, whole words).
const CORRECTION_WORDS: &[&str] = &[
    "corrected",
    "correction",
    "corrections",
    "corrects",
    "correcting",
    "amend",
    "amended",
    "amends",
    "amendment",
    "revised",
    "revises",
    "revision",
    "replace",
    "replaced",
    "replaces",
    "supersede",
    "superseded",
    "supersedes",
    "restated",
    "erratum",
    "errata",
    "updated",
    "previously",
];
const CORRECTION_PHRASES: &[&str] = &[
    "instead of",
    "changed to",
    "should read",
    "should have been",
    "was wrong",
    "in error",
];
/// Korean correction stems (substring match): 정정, 수정, 변경, 대체, 갱신, 오기, 바로잡-.
const CORRECTION_KO: &[&str] = &["정정", "수정", "변경", "대체", "갱신", "오기", "바로잡"];

/// Words that say a fact was withdrawn, cancelled or voided.
const WITHDRAWAL_WORDS: &[&str] = &[
    "withdraw",
    "withdrawn",
    "withdraws",
    "withdrew",
    "withdrawal",
    "retract",
    "retracted",
    "retracts",
    "retraction",
    "cancel",
    "canceled",
    "cancelled",
    "cancels",
    "cancellation",
    "void",
    "voided",
    "voids",
    "revoke",
    "revoked",
    "revokes",
    "revocation",
    "rescind",
    "rescinded",
    "rescinds",
    "annul",
    "annulled",
    "annuls",
    "annulment",
    "invalidated",
    "nullified",
    "disregard",
];
const WITHDRAWAL_PHRASES: &[&str] = &["no longer valid", "struck out", "struck from"];
/// Korean withdrawal stems: 취소, 철회, 무효, 번복, 파기.
const WITHDRAWAL_KO: &[&str] = &["취소", "철회", "무효", "번복", "파기"];

/// The words that put [`PROMPT_RULE`] into the prompt: the strong forms of the two lists
/// above, so a document that only says "updated" or "previously" keeps the plain prompt.
const PROMPT_WORDS: &[&str] = &[
    "corrected",
    "correction",
    "corrections",
    "corrects",
    "amended",
    "amends",
    "amendment",
    "erratum",
    "errata",
    "supersede",
    "superseded",
    "supersedes",
    "withdraw",
    "withdrawn",
    "withdraws",
    "withdrew",
    "retract",
    "retracted",
    "retracts",
    "retraction",
    "canceled",
    "cancelled",
    "cancels",
    "cancellation",
    "voided",
    "revoked",
    "rescinded",
    "annulled",
];
const PROMPT_KO: &[&str] = &["정정", "취소", "철회", "무효", "번복"];

/// The prompt rule that asks the model to mark corrected and withdrawn facts.
pub const PROMPT_RULE: &str =
    "- When the source corrects, amends or replaces a value, output the old \
    value too, as its own entity or relation with its own evidence, and add \
    \"status\":\"superseded\" to that object (not to its properties). When the source \
    withdraws, cancels or voids a fact, add \"status\":\"retracted\" and \
    \"retracted_reason\": the source's words for why, quoted. The value that holds now has \
    no status. Never mark a fact the source does not correct or withdraw.\n";

fn words(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn has_cue(text: &str, words_list: &[&str], phrases: &[&str], ko: &[&str]) -> bool {
    if ko.iter().any(|k| text.contains(k)) {
        return true;
    }
    let ws = words(text);
    if ws.iter().any(|w| words_list.contains(&w.as_str())) {
        return true;
    }
    let joined = format!(" {} ", ws.join(" "));
    phrases.iter().any(|p| joined.contains(&format!(" {p} ")))
}

/// True when `text` says a value was corrected, amended or replaced.
pub fn has_correction_cue(text: &str) -> bool {
    has_cue(text, CORRECTION_WORDS, CORRECTION_PHRASES, CORRECTION_KO)
}

/// True when `text` says a fact was withdrawn, cancelled or voided.
pub fn has_withdrawal_cue(text: &str) -> bool {
    has_cue(text, WITHDRAWAL_WORDS, WITHDRAWAL_PHRASES, WITHDRAWAL_KO)
}

/// True when the source has a strong correction or withdrawal word, so the extraction
/// prompt asks for statuses ([`PROMPT_RULE`]).
pub fn asks_for_status(source: &str) -> bool {
    has_cue(source, PROMPT_WORDS, &[], PROMPT_KO)
}

/// A status as the model or a file spells it (`superseded`, `Withdrawn`, `정정 전`,
/// `취소됨`); `None` for a current fact (`current`, `corrected`, `new`) or an unknown word.
pub fn parse(raw: &str) -> Option<FactStatus> {
    let t = raw.trim().to_lowercase();
    let folded: String = t.chars().filter(|c| c.is_alphanumeric()).collect();
    match folded.as_str() {
        "superseded" | "supersede" | "replaced" | "outdated" | "obsolete" | "old" | "previous"
        | "former" | "prior" | "overridden" | "overwritten" => return Some(FactStatus::Superseded),
        "retracted" | "retract" | "withdrawn" | "withdraw" | "cancelled" | "canceled"
        | "cancel" | "voided" | "void" | "revoked" | "rescinded" | "annulled" | "invalidated"
        | "invalid" => return Some(FactStatus::Retracted),
        _ => {}
    }
    if ["취소", "철회", "무효", "번복", "파기"]
        .iter()
        .any(|k| t.contains(k))
    {
        return Some(FactStatus::Retracted);
    }
    if ["정정", "변경 전", "변경전", "이전", "대체됨", "구 "]
        .iter()
        .any(|k| t.contains(k))
    {
        return Some(FactStatus::Superseded);
    }
    None
}

/// Keys a model may use for the status and the reason.
const STATUS_KEYS: [&str; 3] = ["status", "fact_status", "_status"];
const REASON_KEYS: [&str; 3] = ["retracted_reason", "retraction_reason", "_retracted_reason"];

/// The status and reason a model reply claims for one fact: from the object itself, or
/// from its `properties` when the schema declares no property of that name (a declared
/// `status`, such as an order's `cancelled`, is data and stays). Taken claims leave
/// `props`.
pub fn take_claim(
    obj: &Value,
    props: &mut Map<String, Value>,
    declared: Option<&BTreeMap<String, PropertyDef>>,
) -> (Option<FactStatus>, Option<String>) {
    let declares = |k: &str| declared.is_some_and(|d| d.contains_key(k));
    let text = |v: &Value| {
        v.as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
    };
    let mut status = STATUS_KEYS
        .iter()
        .find_map(|k| obj.get(*k).and_then(text))
        .and_then(|s| parse(&s));
    if status.is_none() {
        for k in STATUS_KEYS {
            if declares(k) {
                continue;
            }
            if let Some(s) = props.get(k).and_then(text).and_then(|s| parse(&s)) {
                status = Some(s);
                props.remove(k);
                break;
            }
        }
    }
    let mut reason = REASON_KEYS.iter().find_map(|k| obj.get(*k).and_then(text));
    for k in REASON_KEYS {
        if declares(k) {
            continue;
        }
        if let Some(r) = props.remove(k) {
            reason = reason.or_else(|| text(&r));
        }
    }
    (status, reason)
}

/// What a claimed status becomes once checked against its evidence: `contexts` are the
/// fact's quote and the sentences around it, `reason_quote` the claimed reason as it
/// stands in the source (when it does). A `retracted` claim needs a withdrawal word (with
/// only a correction word it is `superseded`); a `superseded` claim needs either. The
/// reason is the source's own words: the located reason, else the first context with a
/// withdrawal word.
pub fn accept(
    claim: Option<FactStatus>,
    contexts: &[&str],
    reason_quote: Option<&str>,
) -> (Option<FactStatus>, Option<String>) {
    let Some(claim) = claim else {
        return (None, None);
    };
    let mut all: Vec<&str> = contexts.to_vec();
    all.extend(reason_quote);
    let withdrawn = all.iter().any(|c| has_withdrawal_cue(c));
    let corrected = all.iter().any(|c| has_correction_cue(c));
    let status = match claim {
        FactStatus::Retracted if withdrawn => Some(FactStatus::Retracted),
        FactStatus::Retracted | FactStatus::Superseded if corrected || withdrawn => {
            Some(FactStatus::Superseded)
        }
        _ => None,
    };
    if status.is_none() {
        debug!(
            claim = claim.as_str(),
            "fact status claimed without a correction or withdrawal in its evidence; dropped"
        );
    }
    let reason = (status == Some(FactStatus::Retracted))
        .then(|| {
            reason_quote.map(str::to_string).or_else(|| {
                contexts
                    .iter()
                    .find(|c| has_withdrawal_cue(c))
                    .map(|c| c.trim().to_string())
            })
        })
        .flatten();
    (status, reason)
}

/// The sentence of `text` around chars `start..end` (`.`, `!`, `?`, `。` or a line break
/// end one), and the one after it, where a correction is often stated.
pub fn sentence_around(text: &str, start: usize, end: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    let stop = |c: char| matches!(c, '.' | '!' | '?' | '。' | '\n');
    let end = end.min(chars.len());
    let mut s = start.min(end);
    while s > 0 && !stop(chars[s - 1]) {
        s -= 1;
    }
    let mut e = end;
    let mut sentences = 0;
    while e < chars.len() {
        if stop(chars[e]) {
            sentences += 1;
            if sentences == 2 {
                e += 1;
                break;
            }
        }
        e += 1;
    }
    chars[s..e].iter().collect::<String>().trim().to_string()
}

/// True when `a` ended at or before `b` started: `a.valid_until <= b.valid_from`, compared
/// at the coarser of the two precisions (`2019` ends before `2020`, `2020` before `2020`).
fn ended_before(a: &BTreeMap<String, Value>, b: &BTreeMap<String, Value>) -> bool {
    let (Some(until), Some(from)) = (
        a.get("valid_until").and_then(normalize_temporal),
        b.get("valid_from").and_then(normalize_temporal),
    ) else {
        return false;
    };
    let n = until.len().min(from.len()).min(10);
    until[..n] <= from[..n]
}

/// Marks superseded every relation that ended where another relation of its cardinality
/// slot starts: the same type from the same source (a `many_to_one` or unstated
/// cardinality), to the same target (`one_to_many`), or between the same two entities
/// (`many_to_many`). Returns how many it marked.
pub fn supersede_ended_relations(schema: &OntologySchema, rels: &mut [Relation]) -> usize {
    let mut slots: HashMap<(String, u8, String), Vec<usize>> = HashMap::new();
    for (i, r) in rels.iter().enumerate() {
        if !r.properties.contains_key("valid_until") && !r.properties.contains_key("valid_from") {
            continue;
        }
        let card = schema.cardinality_of(&r.relation_type);
        let by_source = card.is_none_or(|c| c.single_target());
        let by_target = card.is_some_and(|c| c.single_source());
        let mut push = |side: u8, end: String| {
            slots
                .entry((r.relation_type.clone(), side, end))
                .or_default()
                .push(i)
        };
        if by_source {
            push(0, r.source_id.clone());
        }
        if by_target {
            push(1, r.target_id.clone());
        }
        if !by_source && !by_target {
            push(2, format!("{}\u{1f}{}", r.source_id, r.target_id));
        }
    }
    let mut ended: Vec<usize> = Vec::new();
    for members in slots.values().filter(|m| m.len() > 1) {
        for &a in members {
            if rels[a].status.is_some() {
                continue;
            }
            if members
                .iter()
                .any(|&b| b != a && ended_before(&rels[a].properties, &rels[b].properties))
            {
                ended.push(a);
            }
        }
    }
    ended.sort_unstable();
    ended.dedup();
    for &i in &ended {
        rels[i].status = Some(FactStatus::Superseded);
        debug!(relation = %rels[i].id, "relation ended where another of its slot starts; superseded");
    }
    ended.len()
}

/// Marks superseded every entity version that ended where another version of the same
/// `key` starts. Returns how many it marked.
pub fn supersede_ended_versions(entities: &mut [Entity], key: impl Fn(&Entity) -> String) -> usize {
    let mut groups: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, e) in entities.iter().enumerate() {
        if e.properties.contains_key("valid_until") || e.properties.contains_key("valid_from") {
            groups.entry(key(e)).or_default().push(i);
        }
    }
    let mut ended: Vec<usize> = Vec::new();
    for members in groups.values().filter(|m| m.len() > 1) {
        for &a in members {
            if entities[a].status.is_none()
                && members.iter().any(|&b| {
                    b != a && ended_before(&entities[a].properties, &entities[b].properties)
                })
            {
                ended.push(a);
            }
        }
    }
    for &i in &ended {
        entities[i].status = Some(FactStatus::Superseded);
        debug!(entity = %entities[i].id, "entity version ended where a newer one starts; superseded");
    }
    ended.len()
}

fn same_value(a: &Value, b: &Value) -> bool {
    match (a.as_f64(), b.as_f64()) {
        (Some(x), Some(y)) => (x - y).abs() < 1e-9,
        _ => {
            let t = |v: &Value| {
                v.as_str()
                    .map(str::to_string)
                    .unwrap_or_else(|| v.to_string())
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .to_lowercase()
            };
            t(a) == t(b)
        }
    }
}

/// A mention with no status that repeats a superseded or retracted version (same `key`,
/// and every value both state agrees) is that version: it takes its status. A mention
/// that only names a retracted fact (no values) takes it too when no other mention of
/// that key holds a value. Returns how many mentions it marked.
pub fn adopt_retired_duplicates(entities: &mut [Entity], key: impl Fn(&Entity) -> String) -> usize {
    let keys: Vec<String> = entities.iter().map(&key).collect();
    let valued = |e: &Entity| e.properties.keys().any(|k| k != "name");
    let mut adopt: Vec<(usize, FactStatus, Option<String>)> = Vec::new();
    for (i, e) in entities.iter().enumerate() {
        if e.status.is_some() {
            continue;
        }
        for (j, r) in entities.iter().enumerate() {
            let Some(st) = r.status else { continue };
            if keys[i] != keys[j] {
                continue;
            }
            let shared: Vec<&String> = e
                .properties
                .keys()
                .filter(|k| *k != "name" && r.properties.contains_key(*k))
                .collect();
            let agrees = !shared.is_empty()
                && shared
                    .iter()
                    .all(|k| same_value(&e.properties[*k], &r.properties[*k]));
            let names_retracted = st == FactStatus::Retracted
                && !valued(e)
                && !entities
                    .iter()
                    .enumerate()
                    .any(|(x, o)| x != i && keys[x] == keys[i] && o.status.is_none() && valued(o));
            if agrees || names_retracted {
                adopt.push((i, st, r.retracted_reason.clone()));
                break;
            }
        }
    }
    for (i, st, reason) in &adopt {
        entities[*i].status = Some(*st);
        entities[*i].retracted_reason = reason.clone();
    }
    adopt.len()
}

/// What [`settle`] did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Settled {
    pub relations_superseded: usize,
    pub entities_superseded: usize,
}

/// Runs on every strategy's result: drops a `retracted_reason` without `retracted`, and
/// marks superseded the relations and entity versions that ended where a newer one of the
/// same key starts.
pub fn settle(ir: &mut OntologyIR) -> Settled {
    for e in &mut ir.entities {
        if e.status != Some(FactStatus::Retracted) {
            e.retracted_reason = None;
        }
    }
    for r in &mut ir.relations {
        if r.status != Some(FactStatus::Retracted) {
            r.retracted_reason = None;
        }
    }
    let relations_superseded = supersede_ended_relations(&ir.schema, &mut ir.relations);
    let schema = &ir.schema;
    let entities_superseded = supersede_ended_versions(&mut ir.entities, |e| {
        format!(
            "{}\u{1f}{}",
            e.entity_type,
            crate::ir::entity_identity(schema, e)
        )
    });
    let settled = Settled {
        relations_superseded,
        entities_superseded,
    };
    if relations_superseded + entities_superseded > 0 {
        info!(
            relations = relations_superseded,
            entities = entities_superseded,
            "facts that ended where a newer one starts marked superseded"
        );
    }
    settled
}

/// Adds `status` and `retracted_reason` to the entity and relation objects of an
/// extraction JSON schema ([`OntologySchema::compile_json_schema`]).
pub fn json_schema_with_status(mut schema: Value) -> Value {
    for list in ["entities", "relations"] {
        if let Some(props) = schema
            .pointer_mut(&format!("/properties/{list}/items/properties"))
            .and_then(Value::as_object_mut)
        {
            props.insert(
                "status".into(),
                serde_json::json!({"type": "string", "enum": ["superseded", "retracted"]}),
            );
            props.insert(
                "retracted_reason".into(),
                serde_json::json!({"type": "string"}),
            );
        }
    }
    schema
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn spellings_parse_and_current_words_do_not() {
        for s in ["superseded", "Replaced", "old", "정정 전", "정정"] {
            assert_eq!(parse(s), Some(FactStatus::Superseded), "{s}");
        }
        for s in ["withdrawn", "Cancelled", "VOID", "취소", "철회됨", "무효"] {
            assert_eq!(parse(s), Some(FactStatus::Retracted), "{s}");
        }
        for s in ["current", "corrected", "new", "active", ""] {
            assert_eq!(parse(s), None, "{s}");
        }
    }

    #[test]
    fn cues_are_whole_words() {
        assert!(has_correction_cue("Rent was corrected to 1,200."));
        assert!(has_withdrawal_cue("The taxi claim is withdrawn."));
        assert!(has_withdrawal_cue("택시비 청구는 취소되었다"));
        assert!(!has_withdrawal_cue("Avoid heavy lifting."));
        assert!(!asks_for_status("The Tidepool Mug is no longer sold."));
        assert!(asks_for_status("임대료 정정: 1,200"));
    }

    #[test]
    fn a_claim_without_evidence_is_dropped() {
        assert_eq!(
            accept(Some(FactStatus::Retracted), &["Taxi fare 50"], None),
            (None, None)
        );
        assert_eq!(
            accept(
                Some(FactStatus::Retracted),
                &["rent corrected to 1,200"],
                None
            ),
            (Some(FactStatus::Superseded), None)
        );
        let (s, r) = accept(
            Some(FactStatus::Retracted),
            &[
                "Taxi fare 50",
                "The taxi fare is withdrawn: it was a personal trip.",
            ],
            Some("it was a personal trip"),
        );
        assert_eq!(s, Some(FactStatus::Retracted));
        assert_eq!(r.as_deref(), Some("it was a personal trip"));
    }

    #[test]
    fn a_declared_status_property_is_data() {
        let decl: BTreeMap<String, PropertyDef> = serde_json::from_value(
            json!({"status": {"type": "string", "enum_values": ["open", "cancelled"]}}),
        )
        .unwrap();
        let mut props = json!({"status": "cancelled"}).as_object().unwrap().clone();
        assert_eq!(
            take_claim(&json!({}), &mut props, Some(&decl)),
            (None, None)
        );
        assert_eq!(props["status"], "cancelled");
        let mut props = json!({"status": "superseded", "retracted_reason": "x"})
            .as_object()
            .unwrap()
            .clone();
        let (s, r) = take_claim(&json!({}), &mut props, None);
        assert_eq!(s, Some(FactStatus::Superseded));
        assert_eq!(r.as_deref(), Some("x"));
        assert!(props.is_empty());
    }

    #[test]
    fn sentence_around_takes_the_next_sentence_too() {
        let t = "Rent 1,000. It was corrected to 1,200. Utilities 300.";
        assert_eq!(
            sentence_around(t, 0, 4),
            "Rent 1,000. It was corrected to 1,200."
        );
    }
}
