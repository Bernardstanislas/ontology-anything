//! Regression coverage for false negation findings in L2 verification.
use ontology_engine::ir::{Modality, OntologyIR, Provenance};
use ontology_engine::pipeline::evidence_levels::{apply_verification, ConflictKind};
use ontology_engine::pipeline::schema_driven::recover::{has_negation, recover_relations};
use ontology_engine::preprocess::MultimodalChunk;
use ontology_engine::schema::{VerificationLevel, VerificationPolicy};
use serde_json::json;

#[test]
fn adv_negation_false_positive_on_positive_sentences() {
    for text in [
        "Anne works for Acme Corp.",
        "One person submitted the form.",
        "June joined the team.",
        "The work was done yesterday.",
        "The phone belongs to Anne.",
        "Jeanne travaille chez Acme.",
        "D'Anne vient de Paris.",
        "Katherine_Ne works here.",
        "Keinert arbeitet bei Acme.",
        "Die Vernichtung wurde bestätigt.",
        "Le club JamaisVu ouvre demain.",
    ] {
        assert!(
            !has_negation(text),
            "positive sentence flagged as negated: {text:?}"
        );
    }

    // Both quotes contain the same employment cue. Only the affirmative
    // one should restore the missing WORKS_FOR edge.
    for (text, expected) in [
        ("Anne works for Acme Corp.", 1),
        ("Anne never worked for Acme Corp.", 0),
    ] {
        let mut ir = graph(text);
        ir.relations.clear();
        let chunk = MultimodalChunk {
            chunk_id: 0,
            modality: Modality::Text,
            text: Some(text.into()),
            images: Vec::new(),
            audio: None,
            provenance: Provenance::empty(Modality::Text),
        };
        let mut next_id = 1;
        recover_relations(
            &ir.schema,
            text,
            &[chunk],
            &[],
            &ir.entities,
            &mut ir.relations,
            &mut ir.held,
            &mut next_id,
        );
        assert_eq!(ir.relations.len(), expected, "{text}");
    }
}

fn graph(quote: &str) -> OntologyIR {
    serde_json::from_value(json!({
        "meta": {
            "input_modality":"text", "schema_mode":"strict", "extraction_strategy":"test",
            "cache_hit":false, "provider":"offline", "model_used":"none", "elapsed_ms":0
        },
        "schema":{
            "entity_types":[{"name":"Person"},{"name":"Company"}],
            "relation_types":[{"name":"WORKS_FOR","source":"Person","target":"Company"}]
        },
        "entities":[
            {"id":"a","type":"Person","properties":{"name":"Anne"}},
            {"id":"b","type":"Company","properties":{"name":"Acme Corp"}}
        ],
        "relations":[{
            "id":"r","type":"WORKS_FOR","source_id":"a","target_id":"b",
            "provenance":[{"modality":"text","verified":true,"evidence":quote}]
        }]
    }))
    .unwrap()
}

#[test]
fn adv_hold_keeps_positive_relation_for_anne() {
    for policy in [VerificationPolicy::Hold, VerificationPolicy::Reject] {
        let text = "Anne works for Acme Corp.";
        let mut ir = graph(text);
        let report = apply_verification(&mut ir, None, text, VerificationLevel::L2, policy);
        assert_eq!(
            ir.relations.len(),
            1,
            "valid relation dropped: {:?}",
            report.findings
        );
        assert!(ir.held.is_empty() && report.findings.is_empty());

        let text = "Anne doesn’t work for Acme Corp.";
        let mut ir = graph(text);
        let report = apply_verification(&mut ir, None, text, VerificationLevel::L2, policy);
        assert!(ir.relations.is_empty());
        assert_eq!(report.findings.len(), 1);
        assert_eq!(report.findings[0].conflict_kind, ConflictKind::Negation);
        assert_eq!(
            ir.held.len(),
            usize::from(policy == VerificationPolicy::Hold)
        );
        assert_eq!(
            report.rejected,
            usize::from(policy == VerificationPolicy::Reject)
        );
    }
}

#[test]
fn multilingual_negation_respects_word_boundaries_and_contractions() {
    for (positive, negative) in [
        ("June works here.", "June does NOT, in fact, work here."),
        ("One works here.", "One no\tlonger works here."),
        ("Anne works here.", "Anne doesn't work here."),
        ("Jeanne travaille ici.", "Jeanne ne travaille plus ici."),
        ("Anne arrive.", "Anne n'arrive plus."),
        ("Anne est employée.", "Anne n’est plus employée."),
        ("Il travaille.", "Il ne travaille pas."),
        ("Il travaille.", "Jamais!"),
        ("Er arbeitet hier.", "Er arbeitet hier nicht."),
        ("Er ist Mitarbeiter.", "Er ist kein Mitarbeiter."),
        ("Sie hat Arbeit.", "Sie hat keine Arbeit."),
        ("Juan trabaja aquí.", "Juan nunca trabaja aquí."),
        ("Ana es gerente.", "Ana no es gerente."),
        ("앤은 여기서 일한다.", "앤은 여기서 일하지 않는다."),
        ("安妮在这里工作。", "安妮从未在这里工作。"),
        ("แอนทำงานที่นี่", "แอนไม่ได้ทำงานที่นี่"),
    ] {
        assert!(!has_negation(positive), "{positive}");
        assert!(has_negation(negative), "{negative}");
    }
}
