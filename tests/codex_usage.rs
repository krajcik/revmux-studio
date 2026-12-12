use revmux_mac::{
    codex_usage::CodexUsage,
    metrics::{Metrics, Step, Usage},
    monitor::Run,
};
use serde_json::json;
use std::{
    fs,
    io::Write,
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::{TempDir, tempdir};

const START: i64 = 1_800_000_000_000;

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    run: Run,
}

impl Fixture {
    fn new() -> Self {
        let tmp = tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();
        let dir = root.join("round");
        for sub in ["prompts/agents", "prompts/stages"] {
            fs::create_dir_all(dir.join(sub)).unwrap();
        }
        for sub in ["sessions", "archived_sessions"] {
            fs::create_dir(root.join(sub)).unwrap();
        }
        let f = Self {
            _tmp: tmp,
            root,
            run: Run {
                dir,
                metrics: Metrics {
                    started_ms: Some(START),
                    finished: true,
                    tokens: Some(17),
                    ..Metrics::default()
                },
                ..Run::default()
            },
        };
        f.sql("CREATE TABLE threads(source TEXT, created_at_ms INTEGER, first_user_message TEXT, rollout_path TEXT, model TEXT);");
        f
    }

    fn sql(&self, sql: &str) {
        let mut child = Command::new("/usr/bin/sqlite3")
            .current_dir(&self.root)
            .arg("state_5.sqlite")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(sql.as_bytes())
            .unwrap();
        assert!(child.wait().unwrap().success());
    }

    fn row(&self, source: &str, time: i64, prompt: &str, path: &Path) {
        let quote = |s: &str| s.replace('\'', "''");
        self.sql(&format!(
            "INSERT INTO threads VALUES ('{}', {time}, '{}', '{}', 'test-model');",
            quote(source),
            quote(prompt),
            quote(path.to_str().unwrap())
        ));
    }

    fn step(&mut self, stage: &str, name: &str, prompt_file: &str, prompt: &str) {
        fs::write(self.run.dir.join("prompts").join(prompt_file), prompt).unwrap();
        self.run.metrics.steps.push(Step {
            stage: stage.into(),
            name: name.into(),
            executor: "codex".into(),
            model: "requested".into(),
            started_ms: Some(START),
            duration_ms: Some(8000),
            tokens: Some(99),
            ..Step::default()
        });
    }

    fn enrich(&mut self, reader: &mut CodexUsage) {
        reader.enrich(std::slice::from_mut(&mut self.run));
    }
}

fn count(input: u64) -> String {
    json!({"type":"event_msg","payload":{"type":"token_count","info":{
        "last_token_usage":{"input_tokens":9999},
        "total_token_usage":{"input_tokens":input,"cached_input_tokens":1,
            "output_tokens":5,"reasoning_output_tokens":2,"total_tokens":input + 5}
    }}})
    .to_string()
}

#[test]
fn exact_prompts_in_parallel_preserve_other_metrics_and_cache_finished_subsets() {
    let mut f = Fixture::new();
    let mut reader = CodexUsage::new(f.root.clone());
    let mut expected = Vec::new();
    for (i, (stage, name, file)) in [
        ("find", "bugs", "agents/bugs.md"),
        ("synthesis", "synthesis", "stages/synthesis.md"),
        ("verify", "verify profiles", "stages/verify-src-profiles.md"),
        ("verify", "verify models", "stages/verify-src-models.md"),
    ]
    .into_iter()
    .enumerate()
    {
        let prompt = format!("same prefix\nunit '{i}'");
        f.step(stage, name, file, &format!("\n{prompt}\n"));
        let path = f.root.join(format!("archived_sessions/rollout-{i}.jsonl"));
        let input = 18 + i as u64;
        fs::write(
            &path,
            format!("{}\n{}\n{}\n", count(2), count(input), count(input)),
        )
        .unwrap();
        f.row("exec", START + 30, &format!("\t{prompt}\u{a0}"), &path);
        f.row("cli", START, &prompt, &path);
        f.row("exec", START - 1, &prompt, &path);
        f.row("exec", START + 8001, &prompt, &path);
        f.row("exec", START, &format!("{prompt} foreign"), &path);
        expected.push(Usage {
            model: "test-model".into(),
            input,
            cached: 1,
            output: 5,
            total: input + 5,
            ..Usage::default()
        });
    }
    let mut want = f.run.clone();
    for (s, u) in want.metrics.steps.iter_mut().zip(expected) {
        s.usage.push(u);
    }
    f.enrich(&mut reader);
    assert_eq!(f.run, want);
    reader.enrich(&mut []);
    fs::remove_file(f.root.join("state_5.sqlite")).unwrap();
    f.enrich(&mut reader);
    assert_eq!(f.run, want);
}

#[test]
fn collisions_retries_and_ambiguous_files_stay_empty() {
    let mut f = Fixture::new();
    let path = f.root.join("sessions/rollout-common.jsonl");
    fs::write(&path, count(3)).unwrap();
    for name in ["one", "two", "ambiguous", "retry"] {
        f.step("find", name, &format!("agents/{name}.md"), name);
        f.row("exec", START, name, &path);
    }
    f.run.metrics.steps[3].retries = 1;
    f.row("exec", START + 1, "ambiguous", &path);
    f.step("verify", "verify ui", "stages/verify-src-ui.md", "ui");
    fs::write(f.run.dir.join("prompts/stages/verify-lib-ui.md"), "other").unwrap();
    let separate = f.root.join("sessions/rollout-ui.jsonl");
    fs::write(&separate, count(3)).unwrap();
    f.row("exec", START, "ui", &separate);
    let before = f.run.clone();
    f.enrich(&mut CodexUsage::new(f.root.clone()));
    assert_eq!(f.run, before);
}

#[test]
fn rejects_unsafe_paths_missing_times_and_uncertain_counters() {
    let mut f = Fixture::new();
    let outside = f.root.join("rollout-outside.jsonl");
    fs::write(&outside, count(4)).unwrap();
    symlink(&outside, f.root.join("sessions/rollout-link.jsonl")).unwrap();
    symlink(&f.root, f.root.join("sessions/alias")).unwrap();
    let inside = f.root.join("sessions/rollout-inside.jsonl");
    fs::write(
        &inside,
        format!(
            "{}\n{}",
            count(4),
            count(1).replace("\"total_tokens\":6", "\"total_tokens\":0")
        ),
    )
    .unwrap();
    for (name, path) in [
        ("outside", outside),
        ("sibling", f.root.join("sessions-fake/rollout-data.jsonl")),
        (
            "traversal",
            f.root.join("sessions/../rollout-outside.jsonl"),
        ),
        ("symlink", f.root.join("sessions/rollout-link.jsonl")),
        (
            "ancestor",
            f.root.join("sessions/alias/rollout-outside.jsonl"),
        ),
        ("relative", PathBuf::from("sessions/rollout-inside.jsonl")),
        ("invalid", inside.clone()),
    ] {
        f.step("find", name, &format!("agents/{name}.md"), name);
        f.row("exec", START, name, &path);
    }
    let valid = f.root.join("sessions/rollout-valid.jsonl");
    fs::write(&valid, count(3)).unwrap();
    f.step("find", "missing", "agents/missing.md", "missing");
    f.run.metrics.steps.last_mut().unwrap().started_ms = None;
    f.row("exec", START, "missing", &valid);
    f.step("find", "foreign", "agents/foreign.md", "foreign");
    let foreign = f.run.metrics.steps.last_mut().unwrap();
    foreign.executor = "agy".into();
    foreign.usage.push(Usage {
        total: 9,
        ..Usage::default()
    });
    f.row("exec", START, "foreign", &valid);
    f.step("find", "linked", "agents/linked.md", "synthetic");
    let linked = f.run.dir.join("prompts/agents/linked.md");
    fs::remove_file(&linked).unwrap();
    symlink(f.run.dir.join("prompts/agents/missing.md"), linked).unwrap();
    let before = f.run.clone();
    f.enrich(&mut CodexUsage::new(f.root.clone()));
    assert_eq!(f.run, before);
}

#[test]
fn active_refresh_is_throttled_and_finishing_reads_final_counter() {
    let mut f = Fixture::new();
    f.run.metrics.finished = false;
    let path = f.root.join("sessions/rollout-current.jsonl");
    f.step("find", "bugs", "agents/bugs.md", "bugs");
    f.row("exec", START, "bugs", &path);
    fs::write(&path, count(1)).unwrap();
    let mut reader = CodexUsage::new(f.root.clone());
    f.enrich(&mut reader);
    assert_eq!(f.run.metrics.steps[0].usage[0].total, 6);
    fs::write(&path, count(8)).unwrap();
    f.enrich(&mut reader);
    assert_eq!(f.run.metrics.steps[0].usage[0].total, 6);
    f.run.metrics.finished = true;
    f.enrich(&mut reader);
    assert_eq!(f.run.metrics.steps[0].usage[0].total, 13);
}

#[test]
fn caches_completed_misses_without_blocking_other_rounds() {
    let mut f = Fixture::new();
    let mut reader = CodexUsage::new(f.root.clone());
    f.step("find", "bugs", "agents/bugs.md", "bugs");
    f.enrich(&mut reader);
    let first = f.run.clone();
    let path = f.root.join("sessions/rollout-late.jsonl");
    fs::write(&path, count(1)).unwrap();
    f.row("exec", START, "bugs", &path);
    let second = f.root.join("second");
    fs::create_dir_all(second.join("prompts/agents")).unwrap();
    fs::write(second.join("prompts/agents/bugs.md"), "bugs").unwrap();
    f.run.dir = second;
    f.enrich(&mut reader);
    assert_eq!(f.run.metrics.steps[0].usage[0].total, 6);
    f.run = first.clone();
    f.enrich(&mut reader);
    assert_eq!(f.run, first);
}
