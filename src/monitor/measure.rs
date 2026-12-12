//! Reconcile incremental event timing with cumulative stage and manifest snapshots.
use super::{State, field, instant_key, items, timestamp};
use crate::metrics::{Metrics, Step};
use serde_json::Value;

fn millis(stamp: &str) -> Option<i64> {
    let (seconds, digits) = instant_key(stamp)?;
    let fraction: i64 = digits
        .bytes()
        .zip([100, 10, 1])
        .map(|(b, n)| i64::from(b - b'0') * n)
        .sum();
    Some(seconds * 1000 + fraction)
}

fn elapsed(start: Option<i64>, end: Option<i64>) -> Option<u64> {
    u64::try_from(end? - start?).ok()
}

fn phase(name: &str) -> bool {
    matches!(name, "find" | "synthesis" | "verify")
}

fn step<'a>(rows: &'a mut Vec<Step>, stage: &str, name: &str) -> &'a mut Step {
    if let Some(i) = rows.iter().position(|r| r.stage == stage && r.name == name) {
        return &mut rows[i];
    }
    rows.push(Step {
        stage: stage.into(),
        name: name.into(),
        ..Step::default()
    });
    rows.last_mut().unwrap()
}

fn identifier(s: &str) -> bool {
    !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || c.is_control())
}

fn assign_runner(row: &mut Step, spec: &str) {
    if !identifier(spec) {
        return;
    }
    let model_spec = spec.split(':').next().unwrap_or_default();
    let (executor, model) = model_spec.split_once('/').unwrap_or((model_spec, ""));
    row.executor = executor.into();
    row.model = model.into();
}

fn inherit_runner(row: &mut Step, runner: &Step) {
    if row.executor.is_empty() {
        row.executor.clone_from(&runner.executor);
    }
    if row.model.is_empty() {
        row.model.clone_from(&runner.model);
    }
}

#[derive(Default)]
pub(super) struct Events {
    metrics: Metrics,
    current: String,
    runners: Vec<Step>,
    last: Option<i64>,
    canceled_at: Option<i64>,
}

impl Events {
    pub(super) fn add(&mut self, event: &Value, stamp: &str) {
        let at = millis(stamp);
        self.metrics.started_ms = self.metrics.started_ms.or(at);
        self.last = at.or(self.last);
        let kind = field(event, "kind");
        let name = field(event, "agent");
        match kind {
            "resolved" => {
                let launch = &event["launch"];
                for (group, find) in [("agents", true), ("stages", false)] {
                    for item in items(&launch[group]) {
                        let name = field(item, "name");
                        let row = step(&mut self.runners, if find { "find" } else { name }, name);
                        assign_runner(row, field(item, "runner"));
                    }
                }
            }
            "stage" => {
                let next = field(event, "stage");
                if self.current != next
                    && let Some(prev) = self.metrics.stages.last_mut()
                {
                    prev.duration_ms = prev.duration_ms.or_else(|| elapsed(prev.started_ms, at));
                }
                next.clone_into(&mut self.current);
                if phase(next) {
                    let row = step(&mut self.metrics.stages, next, next);
                    row.started_ms = row.started_ms.or(at);
                }
            }
            "run_canceled" => self.canceled_at = at,
            "agent_started" | "agent_done" | "agent_degraded" | "agent_retried" | "agent_state" => {
                if kind == "agent_retried" {
                    self.metrics.retries += 1;
                }
                if name.is_empty() || !phase(&self.current) {
                    return;
                }
                let row = step(&mut self.metrics.steps, &self.current, name);
                match kind {
                    "agent_started" => {
                        row.started_ms = row.started_ms.or(at);
                        row.duration_ms = None;
                    }
                    "agent_done" | "agent_degraded" => {
                        row.duration_ms = elapsed(row.started_ms, at).or(row.duration_ms);
                    }
                    "agent_retried" => {
                        row.retries += 1;
                        row.duration_ms = None;
                    }
                    _ => {
                        if let Some(id) = field(event, "text")
                            .strip_prefix("model: ")
                            .filter(|s| identifier(s))
                        {
                            row.model = id.into();
                        }
                    }
                }
            }
            _ => {}
        }
    }

    pub(super) fn measure(
        &self,
        reports: &[Report; 4],
        manifest: &Report,
        state: State,
    ) -> Metrics {
        let mut metrics = self.metrics.clone();
        let final_stats = &reports[3];
        let end = manifest
            .end
            .or(final_stats.end)
            .or(self.canceled_at)
            .or_else(|| {
                matches!(state, State::Interrupted | State::Degraded)
                    .then_some(self.last)
                    .flatten()
            });
        metrics.started_ms = metrics.started_ms.or(manifest.start).or(final_stats.start);
        let settled_manifest = manifest.end.map(|_| manifest);
        metrics.duration_ms = settled_manifest
            .and_then(|r| r.duration)
            .or(final_stats.end.and(final_stats.duration))
            .or_else(|| elapsed(metrics.started_ms, end));
        metrics.finished = manifest.finished();
        if let Some(last) = metrics.stages.last_mut() {
            last.duration_ms = last.duration_ms.or_else(|| elapsed(last.started_ms, end));
        }

        for report in reports.iter().chain(settled_manifest) {
            if let Some(tokens) = report.tokens {
                metrics.tokens = (tokens > 0).then_some(tokens);
                metrics.lacks_stage_counters =
                    !report.stages.is_empty() && report.stages.iter().all(|s| s.tokens.is_none());
            }
            for data in &report.stages {
                data.apply(step(&mut metrics.stages, &data.name, &data.name));
            }
            for data in &report.agents {
                data.apply(step(&mut metrics.steps, "find", &data.name));
            }
        }
        for stage in metrics.stages.iter_mut().filter(|s| s.stage != "find") {
            if let Some(runner) = self.runners.iter().find(|r| r.stage == stage.stage) {
                inherit_runner(stage, runner);
            }
        }
        // Verify groups share their stage runner, but each group has its own timing.
        for row in &mut metrics.steps {
            let runner = if row.stage == "find" {
                self.runners
                    .iter()
                    .find(|r| r.stage == "find" && r.name == row.name)
            } else {
                metrics.stages.iter().find(|s| s.stage == row.stage)
            };
            if let Some(runner) = runner {
                inherit_runner(row, runner);
            }
        }
        for row in metrics.steps.iter_mut().chain(&mut metrics.stages) {
            if let Some((executor, model)) = row.model.split_once('/')
                && executor == row.executor
            {
                row.model = model.into();
            }
            if let Some(effort) = row.model.find(':') {
                row.model.truncate(effort);
            }
        }
        metrics
    }
}

// Retain only measurement fields from reports, never findings or prompt text.
#[derive(Default)]
pub(super) struct Report {
    start: Option<i64>,
    end: Option<i64>,
    duration: Option<u64>,
    tokens: Option<u64>,
    stages: Vec<Record>,
    agents: Vec<Record>,
}

fn report_time(stats: &Value, key: &str) -> Option<i64> {
    // Go serializes an unset time.Time at the start of year one.
    let stamp = timestamp(stats, key);
    if stamp == "0001-01-01T00:00:00Z" {
        None
    } else {
        millis(stamp)
    }
}

impl Report {
    pub(super) fn finished(&self) -> bool {
        self.end.is_some()
    }

    pub(super) fn started(&self) -> bool {
        self.start.is_some()
    }

    pub(super) fn read(v: &Value, manifest: bool) -> Self {
        let (stats, agents) = if manifest {
            (v, &v["agents"])
        } else {
            (&v["stats"], &v["sources"]["agents"])
        };
        Self {
            start: report_time(stats, "started_at"),
            end: report_time(stats, "finished_at"),
            duration: stats["duration_ms"].as_u64(),
            tokens: stats["tokens"].as_u64(),
            stages: items(&stats["stages"])
                .filter(|s| phase(field(s, "name")))
                .map(Record::read)
                .collect(),
            agents: items(agents)
                .filter(|a| !field(a, "name").is_empty())
                .map(Record::read)
                .collect(),
        }
    }
}

struct Record {
    name: String,
    duration: Option<u64>,
    tokens: Option<u64>,
    raised: Option<u64>,
    executor: String,
    actual: String,
    model: String,
}

impl Record {
    fn read(v: &Value) -> Self {
        Self {
            name: field(v, "name").into(),
            duration: v["duration_ms"].as_u64(),
            tokens: v["tokens"].as_u64(),
            raised: v["raised"].as_u64(),
            executor: field(v, "executor").into(),
            actual: field(v, "actual_model").into(),
            model: v["model"]
                .as_str()
                .filter(|s| identifier(s))
                .unwrap_or_else(|| field(v, "requested_model"))
                .into(),
        }
    }
    fn apply(&self, row: &mut Step) {
        row.duration_ms = self.duration.or(row.duration_ms);
        if let Some(tokens) = self.tokens {
            row.tokens = (tokens > 0).then_some(tokens);
        }
        row.raised = self.raised.or(row.raised);
        if identifier(&self.executor) {
            row.executor.clone_from(&self.executor);
        }
        if identifier(&self.actual) {
            row.model.clone_from(&self.actual);
        } else if row.model.is_empty() && identifier(&self.model) {
            row.model.clone_from(&self.model);
        }
    }
}
