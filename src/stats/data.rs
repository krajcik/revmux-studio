use crate::trend::Point;
use revmux_mac::{
    accounting::Bill,
    metrics::Lens,
    monitor::{Run, State},
};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::{Path, PathBuf},
};

pub(crate) const PHASES: [&str; 3] = ["find", "synthesis", "verify"];

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct Round {
    pub number: usize,
    pub count: usize,
}

// Only the directory of a task establishes a relationship. Identical task names in
// different archives and retries of one executor are not additional review rounds.
pub(crate) fn rounds(runs: &[Run]) -> Vec<Round> {
    let mut by_task: HashMap<&Path, Vec<usize>> = HashMap::new();
    let mut result = vec![Round::default(); runs.len()];
    for (i, r) in runs.iter().enumerate() {
        if let Some(task) = r.dir.parent()
            && r.metrics.started_ms.is_some()
        {
            by_task.entry(task).or_default().push(i);
        }
    }
    for group in by_task.values_mut() {
        group.sort_unstable_by_key(|i| (runs[*i].metrics.started_ms, &runs[*i].dir));
        for (pos, i) in group.iter().enumerate() {
            result[*i] = Round {
                number: pos + 1,
                count: group.len(),
            };
        }
    }
    result
}

pub(crate) fn day(ms: i64) -> i64 {
    let secs = ms.div_euclid(1000);
    // SAFETY: localtime_r fills our own tm. The local offset is for this instant, including DST.
    let mut local = std::mem::MaybeUninit::<libc::tm>::uninit();
    let offset = if unsafe { libc::localtime_r(&secs, local.as_mut_ptr()) }.is_null() {
        0
    } else {
        // SAFETY: localtime_r succeeded.
        unsafe { local.assume_init() }.tm_gmtoff
    };
    (secs + offset).div_euclid(86400)
}

pub(crate) fn date_label(day: i64, year: bool) -> String {
    let Some(secs) = day.checked_mul(86400) else {
        return "—".into();
    };
    let mut value = std::mem::MaybeUninit::<libc::tm>::uninit();
    // SAFETY: gmtime_r fills our own tm for a calendar day already converted to local time.
    if unsafe { libc::gmtime_r(&secs, value.as_mut_ptr()) }.is_null() {
        return "—".into();
    }
    // SAFETY: gmtime_r succeeded.
    let date = unsafe { value.assume_init() };
    let mut label = format!("{:02}.{:02}", date.tm_mday, date.tm_mon + 1);
    if year {
        label.push_str(&format!(".{}", date.tm_year + 1900));
    }
    label
}

#[derive(Default)]
pub(super) struct Stage {
    pub times: Vec<f64>,
    pub bill: Bill,
    pub retries: u64,
}

#[derive(Default)]
pub(super) struct LensRow {
    pub count: usize,
    pub data: Lens,
}

impl LensRow {
    pub fn judged(&self) -> u64 {
        let l = &self.data;
        l.confirmed
            .saturating_add(l.rejected)
            .saturating_add(l.immaterial)
            .saturating_add(l.pre_existing)
    }
    fn absorb(&mut self, l: &Lens) {
        self.count += 1;
        let a = &mut self.data;
        a.raised = a.raised.saturating_add(l.raised);
        a.confirmed = a.confirmed.saturating_add(l.confirmed);
        a.rejected = a.rejected.saturating_add(l.rejected);
        a.immaterial = a.immaterial.saturating_add(l.immaterial);
        a.pre_existing = a.pre_existing.saturating_add(l.pre_existing);
        a.unverified = a.unverified.saturating_add(l.unverified);
        a.ambiguous = a.ambiguous.saturating_add(l.ambiguous);
    }
}

#[derive(Default)]
pub(super) struct Stats {
    pub total: usize,
    pub tasks: usize,
    pub repeats: usize,
    pub retries: u64,
    pub finished: usize,
    pub degraded: usize,
    pub active: usize,
    pub retained: usize,
    pub duration: u64,
    pub timed: usize,
    pub bill: Bill,
    pub tokens_known: usize,
    pub cost_known: usize,
    pub phases: [Stage; 3],
    pub lenses: BTreeMap<String, LensRow>,
    pub series: Vec<(i64, f64)>,
    pub comparison: Vec<usize>,
}

impl Stats {
    pub fn collect(
        runs: &[Run],
        order: &[Round],
        scope: Option<&PathBuf>,
        task: Option<&PathBuf>,
        window: Option<(i64, i64)>,
        metric: usize,
    ) -> Self {
        let mut result = Self::default();
        let mut tasks = HashSet::new();
        for (i, r) in runs.iter().enumerate() {
            if scope.is_some_and(|p| r.dir.parent().and_then(Path::parent) != Some(p))
                || task.is_some_and(|p| r.dir.parent() != Some(p))
            {
                continue;
            }
            let when = r.metrics.started_ms.map(day);
            if let Some((from, to)) = window
                && !when.is_some_and(|d| (from..=to).contains(&d))
            {
                continue;
            }
            if task.is_some() {
                result.comparison.push(i);
            }
            result.total += 1;
            result.active += usize::from(r.state == State::Running);
            if !r.has_result() {
                continue;
            }
            result.finished += 1;
            result.retained += usize::from(r.archived_only);
            result.degraded += usize::from(r.state == State::Degraded);
            if let Some(task) = r.dir.parent() {
                tasks.insert(task);
            }
            result.repeats += usize::from(order.get(i).is_some_and(|o| o.number > 1));
            result.retries = result.retries.saturating_add(r.metrics.retries);
            let bill = r.metrics.bill();
            let complete = bill.tokens > 0 && !bill.incomplete;
            result.bill.add(bill);
            result.tokens_known += usize::from(complete);
            result.cost_known += usize::from(bill.point_cost().is_some());
            result.timed += usize::from(r.metrics.duration_ms.is_some());
            result.duration = result
                .duration
                .saturating_add(r.metrics.duration_ms.unwrap_or(0));
            let value = match metric {
                1 => complete.then_some(bill.tokens as f64),
                2 => bill.point_cost(),
                3 => r.findings.map(|n| n as f64),
                _ => r.metrics.duration_ms.map(|v| v as f64),
            };
            if let (Some(day), Some(v)) = (when, value) {
                result.series.push((day, v));
            }
            for (row, key) in result.phases.iter_mut().zip(PHASES) {
                if let Some(t) = r
                    .metrics
                    .stages
                    .iter()
                    .find(|s| s.stage == key)
                    .and_then(|s| s.duration_ms)
                {
                    row.times.push(t as f64);
                }
                row.bill.add(r.metrics.stage_bill(key));
                for s in r.metrics.steps.iter().filter(|s| s.stage == key) {
                    row.retries = row.retries.saturating_add(s.retries);
                }
            }
            for (name, l) in &r.metrics.lenses {
                result.lenses.entry(name.clone()).or_default().absorb(l);
            }
        }
        result
            .comparison
            .sort_by_key(|i| (runs[*i].metrics.started_ms, &runs[*i].dir));
        result.tasks = tasks.len();
        result
    }
}

pub(super) fn center(values: &[f64]) -> Option<(f64, f64)> {
    if values.is_empty() {
        return None;
    }
    let mut sorted = values.to_vec();
    sorted.sort_unstable_by(f64::total_cmp);
    let n = sorted.len();
    Some((
        sorted.iter().sum::<f64>() / n as f64,
        (sorted[n / 2] + sorted[(n - 1) / 2]) / 2.,
    ))
}

pub(super) fn trend(
    values: &[(i64, f64)],
    window: Option<(i64, i64)>,
    format: fn(f64) -> String,
) -> Vec<Point> {
    let (start, end) = if let Some(w) = window {
        w
    } else {
        let Some(first) = values.iter().map(|x| x.0).min() else {
            return vec![];
        };
        (first, values.iter().map(|x| x.0).max().unwrap_or(first))
    };
    let span = (end - start + 1).max(1) as usize;
    let width = if span <= 31 {
        1
    } else if span <= 217 {
        7
    } else {
        span.div_ceil(24)
    };
    let mut groups = vec![vec![]; span.div_ceil(width)];
    for &(date, v) in values {
        if (start..=end).contains(&date) {
            groups[(date - start) as usize / width].push(v);
        }
    }
    groups
        .into_iter()
        .enumerate()
        .map(|(i, vals)| {
            let a = start + (i * width) as i64;
            let b = (a + width as i64 - 1).min(end);
            let mut tooltip = date_label(a, true);
            if a != b {
                tooltip.push_str(&format!(" – {}", date_label(b, true)));
            }
            let count = vals.len();
            let (mean, median) = if let Some((mean, median)) = center(&vals) {
                tooltip.push_str(&format!(
                    "\nРевью с данными · {count}\nСреднее · {}\nМедиана · {}",
                    format(mean),
                    format(median)
                ));
                (mean, median)
            } else {
                tooltip.push_str("\nНет данных");
                (0., 0.)
            };
            Point {
                label: date_label(a, false),
                tooltip,
                count,
                mean,
                median,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use revmux_mac::metrics::Metrics;
    fn run(dir: &str, t: i64) -> Run {
        Run {
            dir: dir.into(),
            state: State::Complete,
            metrics: Metrics {
                started_ms: Some(t),
                duration_ms: Some(4000),
                finished: true,
                ..Metrics::default()
            },
            ..Run::default()
        }
    }
    #[test]
    fn calendar_buckets_keep_empty_days_and_real_zeroes() {
        assert_eq!(center(&[20., 1., 3., 4.]), Some((7., 3.5)));
        assert_eq!(center(&[1., 5., 3.]), Some((3., 3.)));
        let points = trend(&[(0, 0.), (2, 4.), (2, 2.)], Some((0, 2)), |v| {
            v.to_string()
        });
        assert_eq!(points[0].count, 1);
        assert_eq!(points[0].mean, 0.);
        assert_eq!(points[1].count, 0);
        assert_eq!(points[2].median, 3.);
        assert_eq!(date_label(0, true), "01.01.1970");
        assert!(trend(&[], Some((0, 3650)), |_| String::new()).len() <= 31);
    }
    #[test]
    fn missing_counters_and_canceled_or_unknown_rounds_do_not_fake_coverage() {
        let mut rows = [
            run("/a/t/1", 0),
            run("/a/t/2", 1),
            run("/a/t/3", 2),
            run("/a/t/4", 3),
        ];
        rows[0].metrics.tokens = Some(200);
        rows[2].state = State::Canceled;
        rows[3].state = State::Unknown;
        let s = Stats::collect(&rows, &rounds(&rows), None, None, None, 1);
        assert_eq!((s.finished, s.tokens_known, s.series.len()), (2, 1, 1));
        assert!(s.bill.incomplete);
        assert_eq!(s.bill.tokens, 200);
    }

    #[test]
    fn round_numbers_use_task_paths_not_names_or_worker_retries() {
        let mut rows = [
            run("/b/tasks/r/1", 20),
            run("/a/tasks/r/3", 20),
            run("/a/tasks/r/1", 10),
        ];
        rows[1].metrics.retries = 4;
        let o = rounds(&rows);
        assert_eq!(o[0].number, 1);
        assert_eq!(o[1].number, 2);
        assert_eq!(o[2].number, 1);
        let s = Stats::collect(&rows, &o, None, None, None, 0);
        assert_eq!((s.tasks, s.repeats, s.retries), (2, 1, 4));
        let one = Stats::collect(&rows, &o, None, Some(&PathBuf::from("/a/tasks/r")), None, 0);
        assert_eq!(one.comparison, [2, 1]);
        assert_eq!((one.total, one.duration, one.repeats), (2, 8000, 1));
    }
    #[test]
    fn means_exclude_incomplete_usage_live_and_outside_window() {
        let mut rows = [
            run("/a/t/1", 0),
            run("/a/t/2", 86400000),
            run("/a/t/3", 86400000),
            run("/b/t/4", 86400000),
        ];
        rows[0].metrics.tokens = Some(100);
        rows[1].metrics.tokens = Some(123);
        rows[2].metrics.finished = false;
        rows[2].state = State::Running;
        rows[3].metrics.tokens = Some(456);
        let o = rounds(&rows);
        let s = Stats::collect(
            &rows,
            &o,
            Some(&PathBuf::from("/a")),
            None,
            Some((day(86400000), day(86400000))),
            1,
        );
        assert_eq!((s.total, s.active, s.finished), (2, 1, 1));
        assert_eq!(s.series, [(day(86400000), 123.)]);
        assert_eq!(s.cost_known, 0);
        assert_eq!(s.repeats, 1);
    }
}
