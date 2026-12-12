//! Token counters and standard API equivalents. No billing or network calls.
use crate::metrics::{Metrics, Step, Usage};

// USD per million, Standard text, short context. Input, cache read, 30 min write, output.
// 2026-12-12. Public rate tables and calculation details are linked in README.md.
fn rates(model: &str) -> Option<[f64; 4]> {
    Some(match model {
        "gpt-6.3-astra" | "gpt-6.2-astra" => [8., 0.40, 10., 40.],
        "gpt-6.2-sol" | "gpt-6.1-sol" => [2., 0.10, 2.50, 10.],
        "gpt-6.1-terra" => [1., 0.05, 1.25, 5.],
        "gpt-6-luna" => [0.10, 0.01, 0.125, 0.50],
        "gpt-5.6-sol" => [5., 0.50, 6.25, 30.],
        "gemini-4-neon" => [3., 0.15, 3., 15.],
        "glm-5.3" | "glm-5.3[1m]" => [1.40, 0.26, 1.40, 4.40],
        "claude-opus-5" => [5., 0.50, 6.25, 25.],
        "claude-fable-5" => [10., 1., 12.50, 50.],
        _ => return None,
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bill {
    pub tokens: u64,
    pub unattributed: u64,
    pub input: u64,
    pub cached: u64,
    pub written: u64,
    pub output: u64,
    pub incomplete: bool,
    pub priced: u64,
    pub low: f64,
    pub high: f64,
    // Keep the CLI subtotal separate. RevMux 0.4.1 omits Codex counters from its totals.
    reported: u64,
}

impl Bill {
    pub fn add(&mut self, other: Self) {
        self.tokens = self.tokens.saturating_add(other.tokens);
        self.unattributed = self.unattributed.saturating_add(other.unattributed);
        self.input = self.input.saturating_add(other.input);
        self.cached = self.cached.saturating_add(other.cached);
        self.written = self.written.saturating_add(other.written);
        self.output = self.output.saturating_add(other.output);
        self.reported = self.reported.saturating_add(other.reported);
        self.priced = self.priced.saturating_add(other.priced);
        self.low += other.low;
        self.high += other.high;
        self.incomplete |= other.incomplete;
    }

    pub fn missing_cost(&self) -> bool {
        self.incomplete || self.priced < self.tokens
    }

    pub fn point_cost(&self) -> Option<f64> {
        (self.priced != 0 && !self.missing_cost() && self.low == self.high).then_some(self.low)
    }

    fn total(model: &str, tokens: u64) -> Self {
        let mut b = Self {
            tokens,
            reported: tokens,
            ..Self::default()
        };
        if let Some([_, cached, _, output]) = rates(model) {
            b.priced = tokens;
            b.low = tokens as f64 * cached / 1e6;
            b.high = tokens as f64 * output / 1e6;
        }
        b
    }

    fn measured(u: &Usage) -> Option<Self> {
        if u.total_only && u.total > 0 {
            let mut b = Self::total(&u.model, u.total);
            b.reported = 0;
            return Some(b);
        }
        if u.total == 0 || u.input.checked_add(u.output)? != u.total {
            return None;
        }
        let plain = u.input.checked_sub(u.cached)?.checked_sub(u.cache_write)?;
        let mut b = Self {
            tokens: u.total,
            input: u.input,
            cached: u.cached,
            written: u.cache_write,
            output: u.output,
            ..Self::default()
        };
        if let Some([input, cached, write, output]) = rates(&u.model) {
            b.low = (plain as f64 * input
                + u.cached as f64 * cached
                + u.cache_write as f64 * write
                + u.output as f64 * output)
                / 1e6;
            b.high = b.low;
            b.priced = b.tokens;
        }
        Some(b)
    }

    // A total for a parent and the same counters on its children describe the same work.
    fn reconcile(mut self, model: &str, reported: Option<u64>) -> Self {
        if let Some(n) = reported.filter(|n| *n > self.reported) {
            let recovered = self.tokens.saturating_sub(self.reported);
            // A smaller CLI subtotal cannot already contain the full recovered counter.
            let covered = if self.reported != 0 && n < recovered {
                self.reported
            } else {
                self.tokens
            };
            if n > covered {
                self.add(Self::total(model, n - covered));
            }
            self.reported = n;
        }
        self
    }
}

impl Step {
    pub fn bill(&self) -> Bill {
        let mut b = Bill::default();
        for u in &self.usage {
            if let Some(usage) = Bill::measured(u) {
                b.add(usage);
            } else {
                b.incomplete = true;
            }
        }
        let mut b = b.reconcile(&self.model, self.tokens);
        b.incomplete |=
            b.tokens == 0 || self.retries > 0 && self.usage.len() as u64 <= self.retries;
        b
    }
}

impl Metrics {
    pub fn stage_bill(&self, name: &str) -> Bill {
        let stage = self.stages.iter().find(|s| s.stage == name);
        let mut b = Bill::default();
        let mut has_steps = false;
        let mut retried = false;
        for s in self.steps.iter().filter(|s| s.stage == name) {
            has_steps = true;
            retried |= s.retries > 0;
            b.add(s.bill());
        }
        if let Some(s) = stage {
            // The CLI may expose only one counter for all verification groups.
            if name != "find" && s.tokens.is_some_and(|n| n > 0) && b.tokens == 0 {
                b = Bill::total(&s.model, s.tokens.unwrap_or_default());
                b.incomplete = retried;
                return b;
            }
            b = b.reconcile(&s.model, s.tokens);
            if !has_steps
                && b.tokens == 0
                && (name != "verify" || s.duration_ms.is_some_and(|d| d > 0))
            {
                b.incomplete = true;
            }
        }
        b
    }

    pub fn bill(&self) -> Bill {
        let mut b = Bill::default();
        for stage in ["find", "synthesis", "verify"] {
            b.add(self.stage_bill(stage));
        }
        for s in &self.steps {
            if !matches!(s.stage.as_str(), "find" | "synthesis" | "verify") {
                b.add(s.bill());
            }
        }
        let known = b.tokens;
        if let Some(total) = self.tokens {
            // Older manifests report a run subtotal but no stage counters. It excludes
            // Codex usage recovered locally. Only the explicit CLI rows overlap.
            if self.lacks_stage_counters && total > b.reported {
                b.add(Bill::total("", total - b.reported));
            } else {
                b = b.reconcile("", Some(total));
            }
        }
        b.unattributed = b.tokens.saturating_sub(known);
        b.incomplete |= b.tokens == 0;
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn counter() -> Step {
        Step {
            stage: "find".into(),
            name: "bugs".into(),
            usage: vec![Usage {
                model: "gpt-6.3-astra".into(),
                input: 1_000_000,
                cached: 800_000,
                output: 10_000,
                total: 1_010_000,
                ..Usage::default()
            }],
            ..Step::default()
        }
    }

    #[test]
    fn cache_is_in_input_and_there_is_no_reasoning_surcharge() {
        let bill = counter().bill();
        assert_eq!(bill.tokens, 1_010_000);
        assert_eq!(bill.point_cost(), Some(2.32));
        let mut step = counter();
        step.usage[0].cache_write = 100_000;
        assert_eq!(step.bill().point_cost(), Some(2.52));
        step.usage[0].cached = 1_000_001;
        assert_eq!(step.bill().priced, 0);
        assert!(step.bill().incomplete);
    }

    #[test]
    fn mixed_run_adds_only_recovered_counters_to_manifest() {
        let step = Step {
            stage: "find".into(),
            model: "gemini-4-neon".into(),
            tokens: Some(500_000),
            ..Step::default()
        };
        let m = Metrics {
            tokens: Some(500_000),
            stages: vec![Step {
                stage: "find".into(),
                tokens: Some(500_000),
                ..Step::default()
            }],
            steps: vec![counter(), step],
            ..Metrics::default()
        };
        let b = m.bill();
        assert_eq!(b.tokens, 1_510_000);
        assert!((b.low - 2.395).abs() < 1e-7 && (b.high - 9.82).abs() < 1e-7);
        assert_eq!(b.point_cost(), None);
        assert!(!b.incomplete);
    }

    #[test]
    fn cannot_charge_twice_or_invent_usage_for_unknown_models() {
        let mut m = Metrics {
            tokens: Some(1_010_000),
            steps: vec![counter()],
            ..Metrics::default()
        };
        assert_eq!(m.bill().point_cost(), Some(2.32));
        m.steps.push(Step {
            stage: "find".into(),
            ..Step::default()
        });
        assert!(m.bill().missing_cost());
        m.steps[1].tokens = Some(17);
        assert_eq!(m.bill().tokens, 1_010_017);
        assert_eq!(m.bill().priced, 1_010_000);
        assert_eq!(m.bill().point_cost(), None);
        assert_eq!(Step::default().bill().point_cost(), None);
    }

    #[test]
    fn unknown_or_retried_stages_are_not_accurate_samples() {
        let mut m = Metrics::default();
        assert!(m.bill().incomplete);
        m.stages.push(Step {
            stage: "synthesis".into(),
            tokens: Some(200_000),
            model: "gemini-4-neon".into(),
            ..Step::default()
        });
        m.steps.push(Step {
            stage: "synthesis".into(),
            retries: 1,
            ..Step::default()
        });
        assert_eq!(m.bill().tokens, 200_000);
        assert!(m.stage_bill("synthesis").incomplete);
        m.steps[0].retries = 0;
        m.stages.push(Step {
            stage: "verify".into(),
            duration_ms: Some(30_000),
            ..Step::default()
        });
        assert!(m.stage_bill("verify").incomplete);
        m.stages[1].duration_ms = Some(0);
        assert!(!m.bill().incomplete);
    }

    #[test]
    fn mixed_cli_remainder_is_not_swallowed_by_larger_local_count() {
        let mut m = Metrics {
            tokens: Some(600_000),
            steps: vec![
                counter(),
                Step {
                    stage: "find".into(),
                    tokens: Some(400_000),
                    ..Step::default()
                },
            ],
            ..Metrics::default()
        };
        assert_eq!(m.bill().tokens, 1_610_000);
        assert_eq!(m.bill().unattributed, 200_000);
        m.tokens = Some(1_410_000);
        assert_eq!(m.bill().tokens, 1_410_000);
        assert_eq!(m.bill().unattributed, 0);
    }

    #[test]
    fn old_run_total_keeps_unassigned_tokens_in_addition_to_local_counters() {
        let mut m = Metrics {
            tokens: Some(494_121),
            lacks_stage_counters: true,
            steps: vec![
                counter(),
                Step {
                    stage: "find".into(),
                    tokens: Some(448_700),
                    ..Step::default()
                },
            ],
            ..Metrics::default()
        };
        let b = m.bill();
        assert_eq!(b.tokens, 1_504_121);
        assert_eq!(b.unattributed, 45_421);
        assert!(b.point_cost().is_none());
        m.tokens = Some(448_700);
        assert_eq!(m.bill().unattributed, 0);
    }

    #[test]
    fn verification_total_is_not_assigned_to_each_concurrent_group() {
        let mut m = Metrics {
            tokens: Some(3000),
            stages: vec![Step {
                stage: "verify".into(),
                model: "gemini-4-neon".into(),
                tokens: Some(3000),
                ..Step::default()
            }],
            steps: vec![
                Step {
                    stage: "verify".into(),
                    ..Step::default()
                };
                2
            ],
            ..Metrics::default()
        };
        assert_eq!(m.bill().tokens, 3000);
        assert!(!m.bill().incomplete);
        m.tokens = Some(0);
        m.stages[0].tokens = None;
        assert_eq!(m.bill().tokens, 0);
        assert!(m.bill().incomplete);
    }
}
