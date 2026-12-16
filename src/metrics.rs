use std::sync::atomic::{AtomicU64, Ordering};

use crate::ir::HeldReason;

#[derive(Debug, Default)]
pub struct EngineMetrics {
    pub requests_total: AtomicU64,
    pub requests_failed: AtomicU64,
    pub cache_hits: AtomicU64,
    pub cache_misses: AtomicU64,
    pub ai_calls_total: AtomicU64,
    pub ai_calls_failed: AtomicU64,
    pub ai_tokens_prompt: AtomicU64,
    pub ai_tokens_completion: AtomicU64,
    pub jobs_submitted: AtomicU64,
    pub jobs_completed: AtomicU64,
    pub jobs_failed: AtomicU64,
    pub jobs_cancelled: AtomicU64,
    pub jobs_rejected: AtomicU64,
    /// Panics caught by the engine's guards and answered as `ENGINE_PANIC` errors.
    pub panics_caught: AtomicU64,
    pub total_latency_ms: AtomicU64,
    pub evidence_verified_total: AtomicU64,
    /// Indexed like `HeldReason::ALL`.
    pub facts_held: [AtomicU64; HeldReason::ALL.len()],
    /// deterministic, small, escalated.
    pub routes: [AtomicU64; 3],
    pub chunk_cache_hits: AtomicU64,
    pub chunk_cache_misses: AtomicU64,
    /// Model cost in nano-USD (1e-9), to keep sub-cent calls exact.
    pub cost_nano_usd: AtomicU64,
}

impl EngineMetrics {
    pub fn record_request(&self, elapsed_ms: u64, ok: bool) {
        self.requests_total.fetch_add(1, Ordering::Relaxed);
        self.total_latency_ms
            .fetch_add(elapsed_ms, Ordering::Relaxed);
        if !ok {
            self.requests_failed.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_cache_hit(&self) {
        self.cache_hits.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_cache_miss(&self) {
        self.cache_misses.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_ai_call(&self, prompt_tokens: u64, completion_tokens: u64, ok: bool) {
        self.ai_calls_total.fetch_add(1, Ordering::Relaxed);
        self.ai_tokens_prompt
            .fetch_add(prompt_tokens, Ordering::Relaxed);
        self.ai_tokens_completion
            .fetch_add(completion_tokens, Ordering::Relaxed);
        if !ok {
            self.ai_calls_failed.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_evidence_verified(&self) {
        self.evidence_verified_total.fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_held(&self, reason: HeldReason) {
        let i = HeldReason::ALL
            .iter()
            .position(|r| *r == reason)
            .unwrap_or(0);
        self.facts_held[i].fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_route(&self, route: &str) {
        let i = match route {
            "deterministic" => 0,
            "small" => 1,
            _ => 2,
        };
        self.routes[i].fetch_add(1, Ordering::Relaxed);
    }

    pub fn record_chunk_cache(&self, hit: bool) {
        if hit {
            self.chunk_cache_hits.fetch_add(1, Ordering::Relaxed);
        } else {
            self.chunk_cache_misses.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn record_cost(&self, usd: f64) {
        if usd.is_finite() && usd > 0.0 {
            self.cost_nano_usd
                .fetch_add((usd * 1e9).round() as u64, Ordering::Relaxed);
        }
    }

    fn render_grounded(&self) -> String {
        let mut s = String::new();
        s.push_str("# HELP ontology_evidence_verified_total Facts whose evidence passed the deterministic verifier
");
        s.push_str(
            "# TYPE ontology_evidence_verified_total counter
",
        );
        s.push_str(&format!(
            "ontology_evidence_verified_total {}
",
            self.evidence_verified_total.load(Ordering::Relaxed)
        ));
        s.push_str(
            "# HELP ontology_facts_held_total Candidate facts held back, by reason
",
        );
        s.push_str(
            "# TYPE ontology_facts_held_total counter
",
        );
        for (i, r) in HeldReason::ALL.iter().enumerate() {
            s.push_str(&format!(
                "ontology_facts_held_total{{reason=\"{}\"}} {}
",
                r.as_str(),
                self.facts_held[i].load(Ordering::Relaxed)
            ));
        }
        s.push_str(
            "# HELP ontology_route_total Routing decisions by rung
",
        );
        s.push_str(
            "# TYPE ontology_route_total counter
",
        );
        for (i, r) in ["deterministic", "small", "escalated"].iter().enumerate() {
            s.push_str(&format!(
                "ontology_route_total{{route=\"{r}\"}} {}
",
                self.routes[i].load(Ordering::Relaxed)
            ));
        }
        let hits = self.chunk_cache_hits.load(Ordering::Relaxed);
        let misses = self.chunk_cache_misses.load(Ordering::Relaxed);
        let ratio = if hits + misses == 0 {
            0.0
        } else {
            hits as f64 / (hits + misses) as f64
        };
        s.push_str("# HELP ontology_chunk_cache_hit_ratio Share of chunk lookups served from the chunk cache
");
        s.push_str(
            "# TYPE ontology_chunk_cache_hit_ratio gauge
",
        );
        s.push_str(&format!(
            "ontology_chunk_cache_hit_ratio {ratio:.6}
"
        ));
        s.push_str(
            "# HELP ontology_cost_usd_total Model cost priced by the frozen price table
",
        );
        s.push_str(
            "# TYPE ontology_cost_usd_total counter
",
        );
        s.push_str(&format!(
            "ontology_cost_usd_total {:.9}
",
            self.cost_nano_usd.load(Ordering::Relaxed) as f64 / 1e9
        ));
        s
    }

    pub fn render_prometheus(&self) -> String {
        let reqs = self.requests_total.load(Ordering::Relaxed);
        let fails = self.requests_failed.load(Ordering::Relaxed);
        let hits = self.cache_hits.load(Ordering::Relaxed);
        let misses = self.cache_misses.load(Ordering::Relaxed);
        let ai_calls = self.ai_calls_total.load(Ordering::Relaxed);
        let ai_fails = self.ai_calls_failed.load(Ordering::Relaxed);
        let tok_in = self.ai_tokens_prompt.load(Ordering::Relaxed);
        let tok_out = self.ai_tokens_completion.load(Ordering::Relaxed);
        let jobs_sub = self.jobs_submitted.load(Ordering::Relaxed);
        let jobs_done = self.jobs_completed.load(Ordering::Relaxed);
        let jobs_fail = self.jobs_failed.load(Ordering::Relaxed);
        let jobs_cancel = self.jobs_cancelled.load(Ordering::Relaxed);
        let jobs_reject = self.jobs_rejected.load(Ordering::Relaxed);
        let panics = self.panics_caught.load(Ordering::Relaxed);
        let lat_ms = self.total_latency_ms.load(Ordering::Relaxed);

        format!(
            "# HELP ontology_requests_total Total extraction requests processed\n\
             # TYPE ontology_requests_total counter\n\
             ontology_requests_total {reqs}\n\
             # HELP ontology_requests_failed_total Total failed extraction requests\n\
             # TYPE ontology_requests_failed_total counter\n\
             ontology_requests_failed_total {fails}\n\
             # HELP ontology_cache_hits_total Total content cache hits\n\
             # TYPE ontology_cache_hits_total counter\n\
             ontology_cache_hits_total {hits}\n\
             # HELP ontology_cache_misses_total Total content cache misses\n\
             # TYPE ontology_cache_misses_total counter\n\
             ontology_cache_misses_total {misses}\n\
             # HELP ontology_ai_calls_total Total AI provider calls\n\
             # TYPE ontology_ai_calls_total counter\n\
             ontology_ai_calls_total {ai_calls}\n\
             # HELP ontology_ai_calls_failed_total Total failed AI provider calls\n\
             # TYPE ontology_ai_calls_failed_total counter\n\
             ontology_ai_calls_failed_total {ai_fails}\n\
             # HELP ontology_ai_tokens_prompt_total Total prompt tokens consumed\n\
             # TYPE ontology_ai_tokens_prompt_total counter\n\
             ontology_ai_tokens_prompt_total {tok_in}\n\
             # HELP ontology_ai_tokens_completion_total Total completion tokens generated\n\
             # TYPE ontology_ai_tokens_completion_total counter\n\
             ontology_ai_tokens_completion_total {tok_out}\n\
             # HELP ontology_jobs_submitted_total Total async jobs submitted\n\
             # TYPE ontology_jobs_submitted_total counter\n\
             ontology_jobs_submitted_total {jobs_sub}\n\
             # HELP ontology_jobs_completed_total Total async jobs completed\n\
             # TYPE ontology_jobs_completed_total counter\n\
             ontology_jobs_completed_total {jobs_done}\n\
             # HELP ontology_jobs_failed_total Total async jobs failed\n\
             # TYPE ontology_jobs_failed_total counter\n\
             ontology_jobs_failed_total {jobs_fail}\n\
             # HELP ontology_jobs_cancelled_total Total async jobs cancelled\n\
             # TYPE ontology_jobs_cancelled_total counter\n\
             ontology_jobs_cancelled_total {jobs_cancel}\n\
             # HELP ontology_jobs_rejected_total Total async jobs rejected due to queue capacity\n\
             # TYPE ontology_jobs_rejected_total counter\n\
             ontology_jobs_rejected_total {jobs_reject}\n\
             # HELP ontology_panics_caught_total Panics caught and answered as ENGINE_PANIC errors\n\
             # TYPE ontology_panics_caught_total counter\n\
             ontology_panics_caught_total {panics}\n\
             # HELP ontology_request_latency_ms_sum Cumulative request latency in milliseconds\n\
             # TYPE ontology_request_latency_ms_sum counter\n\
             ontology_request_latency_ms_sum {lat_ms}\n\
             {grounded}",
            grounded = self.render_grounded()
        )
    }
}

/// Peak resident memory of this process so far, in bytes (0 where the platform does not
/// say). Logged with each extraction's stage times so memory regressions show in logs.
pub fn peak_rss_bytes() -> u64 {
    #[cfg(unix)]
    {
        // SAFETY: getrusage writes into a zeroed, correctly sized struct.
        let ru = unsafe {
            let mut ru: libc::rusage = std::mem::zeroed();
            libc::getrusage(libc::RUSAGE_SELF, &mut ru);
            ru
        };
        let v = ru.ru_maxrss.max(0) as u64;
        if cfg!(target_os = "macos") {
            v
        } else {
            v * 1024
        }
    }
    #[cfg(not(unix))]
    {
        0
    }
}
