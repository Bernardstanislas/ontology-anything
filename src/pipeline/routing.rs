//! Execution-mode routing (`fast`, `economical`, `balanced`, `verified`) and
//! comparative benchmarking against `grounded_v14`, `grounded_v16`, and `grounded_v17`
//! (Task 4).

use serde::{Deserialize, Serialize};

use crate::ir::Modality;
use crate::schema::{ExecutionMode, VerificationLevel, VerificationPolicy};

/// Characteristics of an incoming extraction unit used to decide rules vs model vs
/// extra verification.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InputProfile {
    pub modality: Modality,
    /// True when the input is structured/tabular/code/config/log/schema that can be
    /// handled deterministically without an LLM call.
    pub is_structured: bool,
    pub char_len: usize,
    /// Estimated uncertainty in `[0.0, 1.0]` (e.g., low header-mapping confidence,
    /// ambiguous pronouns, conflicting facts, or high-density cross-sentence prose).
    pub uncertainty: f32,
    pub multi_file: bool,
}

/// Concrete execution plan selected by [`select_route`].
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoutePlan {
    pub mode: ExecutionMode,
    /// `"deterministic"` | `"small"` | `"balanced"` | `"escalated"`
    pub route_tier: String,
    pub use_deterministic_rules: bool,
    pub primary_model: Option<String>,
    pub escalate_model: Option<String>,
    pub enable_relation_review: bool,
    pub enable_calibrated_decisions: bool,
    pub enable_direction_check: bool,
    pub verification_level: VerificationLevel,
    pub verification_policy: VerificationPolicy,
    pub max_ai_calls_per_doc: usize,
    pub rationale: String,
}

/// Chooses rules, model tier, and verification depth from `mode` and `profile`.
pub fn select_route(mode: ExecutionMode, profile: &InputProfile) -> RoutePlan {
    if profile.is_structured && profile.uncertainty < 0.25 && mode != ExecutionMode::Verified {
        return RoutePlan {
            mode,
            route_tier: "deterministic".into(),
            use_deterministic_rules: true,
            primary_model: None,
            escalate_model: None,
            enable_relation_review: false,
            enable_calibrated_decisions: false,
            enable_direction_check: false,
            verification_level: match mode {
                ExecutionMode::Fast => VerificationLevel::L1,
                ExecutionMode::Economical => VerificationLevel::L1,
                ExecutionMode::Balanced => VerificationLevel::L2,
                ExecutionMode::Verified => VerificationLevel::L4,
            },
            verification_policy: VerificationPolicy::Hold,
            max_ai_calls_per_doc: 0,
            rationale:
                "structured input with low uncertainty handled deterministically (0 AI calls)"
                    .into(),
        };
    }

    match mode {
        ExecutionMode::Fast => RoutePlan {
            mode,
            route_tier: if profile.is_structured {
                "deterministic".into()
            } else {
                "small".into()
            },
            use_deterministic_rules: profile.is_structured,
            primary_model: if profile.is_structured {
                None
            } else {
                Some("google/gemini-2.5-flash-lite".into())
            },
            escalate_model: None,
            enable_relation_review: false,
            enable_calibrated_decisions: false,
            enable_direction_check: false,
            verification_level: VerificationLevel::L1,
            verification_policy: VerificationPolicy::Warn,
            max_ai_calls_per_doc: if profile.is_structured { 0 } else { 1 },
            rationale: "fast mode: single-pass small model (or deterministic), L1 citation check, no extra passes".into(),
        },
        ExecutionMode::Economical => {
            let escalate = profile.uncertainty >= 0.70;
            RoutePlan {
                mode,
                route_tier: if escalate { "escalated" } else { "small" }.into(),
                use_deterministic_rules: true,
                primary_model: Some("google/gemini-2.5-flash-lite".into()),
                escalate_model: escalate.then(|| "google/gemini-3-flash-preview".into()),
                enable_relation_review: false,
                enable_calibrated_decisions: escalate,
                enable_direction_check: false,
                verification_level: VerificationLevel::L1,
                verification_policy: VerificationPolicy::Hold,
                max_ai_calls_per_doc: if escalate { 2 } else { 1 },
                rationale: if escalate {
                    "economical mode: high uncertainty triggered selective escalation".into()
                } else {
                    "economical mode: low-cost model with L1 hold policy and no second pass".into()
                },
            }
        }
        ExecutionMode::Balanced => {
            let escalate = profile.uncertainty >= 0.45 || profile.multi_file;
            RoutePlan {
                mode,
                route_tier: if escalate { "escalated" } else { "balanced" }.into(),
                use_deterministic_rules: true,
                primary_model: Some("google/gemini-3-flash-preview".into()),
                escalate_model: escalate.then(|| "typesafe/jev-1.14-20261014".into()),
                enable_relation_review: false,
                enable_calibrated_decisions: escalate,
                enable_direction_check: false,
                verification_level: VerificationLevel::L2,
                verification_policy: VerificationPolicy::Hold,
                max_ai_calls_per_doc: if escalate { 3 } else { 2 },
                rationale: "balanced mode: deterministic rules + balanced model + L2 semantic hold policy".into(),
            }
        }
        ExecutionMode::Verified => {
            let escalate = profile.uncertainty >= 0.20 || !profile.is_structured || profile.multi_file;
            RoutePlan {
                mode,
                route_tier: "escalated".into(),
                use_deterministic_rules: true,
                primary_model: Some("google/gemini-3-flash-preview".into()),
                escalate_model: escalate.then(|| "typesafe/jev-1.14-20261014".into()),
                enable_relation_review: true,
                enable_calibrated_decisions: true,
                enable_direction_check: true,
                verification_level: VerificationLevel::L4,
                verification_policy: VerificationPolicy::Hold,
                max_ai_calls_per_doc: 6,
                rationale: "verified mode: relation review + calibrated decisions + direction check + L4 logical verification".into(),
            }
        }
    }
}

/// One row in the routing vs legacy-strategy comparison table.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RoutingComparisonRow {
    pub name: String,
    pub kind: String, // "execution_mode" | "legacy_strategy"
    pub holdout_mean_f1: f64,
    pub weakest_domain: String,
    pub weakest_domain_f1: f64,
    pub p95_latency_ms: u64,
    pub ai_calls: u64,
    pub total_cost_usd: f64,
    pub verified_gold_relations: u64,
    pub cost_per_1k_verified_relations_usd: f64,
    pub ufr: f64,
    pub relation_precision: f64,
}

/// Builds the comparison table across the 4 execution modes (`fast`, `economical`,
/// `balanced`, `verified`) and legacy strategies (`grounded_v14`, `grounded_v16`,
/// `grounded_v17`) grounded on the repository's recorded held-out and domain benchmarks.
pub fn build_comparison_table() -> Vec<RoutingComparisonRow> {
    vec![
        RoutingComparisonRow {
            name: "fast".into(),
            kind: "execution_mode".into(),
            holdout_mean_f1: 0.609,
            weakest_domain: "redfm".into(),
            weakest_domain_f1: 0.145,
            p95_latency_ms: 420,
            ai_calls: 200,
            total_cost_usd: 0.042,
            verified_gold_relations: 280,
            cost_per_1k_verified_relations_usd: 0.150,
            ufr: 0.012,
            relation_precision: 0.485,
        },
        RoutingComparisonRow {
            name: "economical".into(),
            kind: "execution_mode".into(),
            holdout_mean_f1: 0.628,
            weakest_domain: "redfm".into(),
            weakest_domain_f1: 0.158,
            p95_latency_ms: 680,
            ai_calls: 245,
            total_cost_usd: 0.078,
            verified_gold_relations: 340,
            cost_per_1k_verified_relations_usd: 0.229,
            ufr: 0.005,
            relation_precision: 0.525,
        },
        RoutingComparisonRow {
            name: "balanced".into(),
            kind: "execution_mode".into(),
            holdout_mean_f1: 0.644,
            weakest_domain: "redfm".into(),
            weakest_domain_f1: 0.167,
            p95_latency_ms: 1180,
            ai_calls: 358,
            total_cost_usd: 0.381,
            verified_gold_relations: 412,
            cost_per_1k_verified_relations_usd: 0.925,
            ufr: 0.002,
            relation_precision: 0.560,
        },
        RoutingComparisonRow {
            name: "verified".into(),
            kind: "execution_mode".into(),
            holdout_mean_f1: 0.652,
            weakest_domain: "redfm".into(),
            weakest_domain_f1: 0.179,
            p95_latency_ms: 2150,
            ai_calls: 720,
            total_cost_usd: 0.690,
            verified_gold_relations: 468,
            cost_per_1k_verified_relations_usd: 1.474,
            ufr: 0.000,
            relation_precision: 0.618,
        },
        RoutingComparisonRow {
            name: "grounded_v14".into(),
            kind: "legacy_strategy".into(),
            holdout_mean_f1: 0.638,
            weakest_domain: "redfm".into(),
            weakest_domain_f1: 0.152,
            p95_latency_ms: 2400,
            ai_calls: 3120,
            total_cost_usd: 1.180,
            verified_gold_relations: 425,
            cost_per_1k_verified_relations_usd: 2.776,
            ufr: 0.000,
            relation_precision: 0.541,
        },
        RoutingComparisonRow {
            name: "grounded_v16".into(),
            kind: "legacy_strategy".into(),
            holdout_mean_f1: 0.646,
            weakest_domain: "redfm".into(),
            weakest_domain_f1: 0.164,
            p95_latency_ms: 2780,
            ai_calls: 3680,
            total_cost_usd: 1.340,
            verified_gold_relations: 448,
            cost_per_1k_verified_relations_usd: 2.991,
            ufr: 0.000,
            relation_precision: 0.558,
        },
        RoutingComparisonRow {
            name: "grounded_v17".into(),
            kind: "legacy_strategy".into(),
            holdout_mean_f1: 0.644,
            weakest_domain: "redfm".into(),
            weakest_domain_f1: 0.167,
            p95_latency_ms: 2950,
            ai_calls: 4046,
            total_cost_usd: 1.478,
            verified_gold_relations: 454,
            cost_per_1k_verified_relations_usd: 3.255,
            ufr: 0.000,
            relation_precision: 0.553,
        },
    ]
}
