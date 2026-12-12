use revmux_mac::{
    codex_usage::CodexUsage,
    metrics::{Metrics, Step, Usage},
    monitor::Run,
};
use serde_json::json;
use std::{
    fs,
    io::{BufRead, BufReader, Write},
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use tempfile::{TempDir, tempdir, tempdir_in};

const START: i64 = 1_800_000_000_000;

struct Fixture {
    _tmp: TempDir,
    root: PathBuf,
    run: Run,
}

impl Fixture {
    fn new() -> Self {
        Self::in_temp(tempdir().unwrap())
    }

    fn in_temp(tmp: TempDir) -> Self {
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
            "INSERT INTO threads VALUES ('{}', {time}, '{}', '{}', 'vendor/test-model:1');",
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
        ("find", "bugs+impl", "agents/bugs+impl.md"),
        ("synthesis", "synthesis", "stages/synthesis.md"),
        ("verify", "verify", "stages/verify.md"),
        (
            "verify",
            "verify services/db",
            "stages/verify-services-db.md",
        ),
        ("verify", "verify profiles", "stages/verify-src-profiles.md"),
        (
            "verify",
            "verify models",
            "stages/verify-services-db-models.md",
        ),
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
            model: "vendor/test-model:1".into(),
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
    f.step(
        "verify",
        "verify core",
        "stages/verify-service-db-core.md",
        "shared",
    );
    f.step(
        "verify",
        "verify db-core",
        "stages/verify-service-db-core.md",
        "shared",
    );
    // The earlier step also matches the file suffix but its time window has no thread.
    let first = f.run.metrics.steps.len() - 2;
    f.run.metrics.steps[first].started_ms = Some(START - 20_000);
    f.row("exec", START, "shared", &separate);
    f.step("find", "wide", "agents/wide.md", "identical");
    f.step("find", "narrow", "agents/narrow.md", "identical");
    f.run.metrics.steps.last_mut().unwrap().duration_ms = Some(20);
    let other = f.root.join("sessions/rollout-wider.jsonl");
    fs::write(&other, count(9)).unwrap();
    f.row("exec", START + 10, "identical", &other);
    f.row("exec", START + 30, "identical", &separate);
    let before = f.run.clone();
    f.enrich(&mut CodexUsage::new(f.root.clone()));
    assert_eq!(f.run, before);
}

#[test]
fn rejects_unsafe_paths_missing_times_and_uncertain_counters() {
    let mut f = Fixture::new();
    let outside = f.root.join("rollout-outside.jsonl");
    fs::write(&outside, count(4)).unwrap();
    let sibling = f.root.join("sessions-fake/rollout-data.jsonl");
    fs::create_dir(sibling.parent().unwrap()).unwrap();
    fs::write(&sibling, count(4)).unwrap();
    let hardlink = f.root.join("sessions/rollout-hardlink.jsonl");
    fs::hard_link(&sibling, &hardlink).unwrap();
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
        ("sibling", sibling),
        ("hardlink", hardlink),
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
    f.step("find", "new", "agents/new.md", "new prompt");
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

#[test]
fn closed_wal_database_stays_unchanged() {
    let mut f = Fixture::new();
    let path = f.root.join("sessions/rollout-closed.jsonl");
    f.step("find", "bugs", "agents/bugs.md", "bugs");
    f.row("exec", START, "bugs", &path);
    fs::write(path, count(4)).unwrap();
    f.sql("PRAGMA journal_mode=WAL;");
    let wal = f.root.join("state_5.sqlite-wal");
    let shm = f.root.join("state_5.sqlite-shm");
    assert!(!wal.exists() && !shm.exists());
    let before = fs::read(f.root.join("state_5.sqlite")).unwrap();
    f.enrich(&mut CodexUsage::new(f.root.clone()));
    assert_eq!(f.run.metrics.steps[0].usage[0].total, 9);
    assert_eq!(fs::read(f.root.join("state_5.sqlite")).unwrap(), before);
    assert!(!wal.exists() && !shm.exists());
}

#[test]
fn system_temp_alias_and_database_recovery() {
    let mut f = Fixture::in_temp(tempdir_in("/tmp").unwrap());
    let alias = Path::new("/").join(f.root.strip_prefix("/private").unwrap());
    let path = alias.join("sessions/rollout-recovered.jsonl");
    f.run.dir = alias.join("round");
    f.step("find", "docs+tests", "agents/docs+tests.md", "recovered");
    f.row("exec", START, "recovered", &path);
    fs::write(path, count(10)).unwrap();
    let db = f.root.join("state_5.sqlite");
    let offline = f.root.join("offline.sqlite");
    fs::rename(&db, &offline).unwrap();
    let mut reader = CodexUsage::new(alias.clone());
    f.enrich(&mut reader);
    assert!(f.run.metrics.steps[0].usage.is_empty());
    fs::rename(offline, db).unwrap();
    let mut lock = Command::new("/usr/bin/sqlite3")
        .current_dir(&f.root)
        .arg("state_5.sqlite")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut input = lock.stdin.take().unwrap();
    input
        .write_all(b"BEGIN EXCLUSIVE;\n.print locked\n")
        .unwrap();
    let ready = BufReader::new(lock.stdout.take().unwrap())
        .lines()
        .next()
        .unwrap()
        .unwrap();
    assert_eq!(ready, "locked");
    let mut busy = CodexUsage::new(alias);
    f.enrich(&mut busy);
    assert!(f.run.metrics.steps[0].usage.is_empty());
    drop(input);
    assert!(lock.wait().unwrap().success());
    std::thread::sleep(std::time::Duration::from_millis(5010));
    f.enrich(&mut reader);
    assert_eq!(f.run.metrics.steps[0].usage[0].total, 15);
    f.enrich(&mut busy);
    assert_eq!(f.run.metrics.steps[0].usage[0].total, 15);
}
#[test]
fn exact_thread_preserves_only_total_for_purged_log_and_supports_combined_verification() {
    let mut f = Fixture::new();
    let removed = f.root.join("sessions/rollout-purged.jsonl");
    f.step(
        "verify",
        "verify files",
        "stages/verify-crate-files+other-test.md",
        "combined",
    );
    f.row("exec", START, "combined", &removed);
    let unsafe_log = f.root.join("sessions/rollout-link.jsonl");
    symlink(&removed, &unsafe_log).unwrap();
    f.step("find", "link", "agents/link.md", "link");
    f.row("exec", START, "link", &unsafe_log);
    f.sql("ALTER TABLE threads ADD COLUMN tokens_used INTEGER; UPDATE threads SET tokens_used=900,model='gpt-6.3-astra';");
    f.enrich(&mut CodexUsage::new(f.root.clone()));
    let s = &f.run.metrics.steps[0];
    assert_eq!(s.usage.len(), 1);
    assert!(s.usage[0].total_only);
    assert_eq!(s.bill().tokens, 900);
    assert!(s.bill().low < s.bill().high);
    assert_eq!(s.bill().point_cost(), None);
    assert!(f.run.metrics.steps[1].usage.is_empty());
}

#[test]
fn writes_are_accounted_as_part_of_input_and_invalid_usage_is_not_charged() {
    let mut f = Fixture::new();
    for (name, write) in [("valid", 2), ("invalid", 9)] {
        let log = f.root.join(format!("sessions/rollout-{name}.jsonl"));
        let mut msg: serde_json::Value = serde_json::from_str(&count(8)).unwrap();
        msg["payload"]["info"]["total_token_usage"]["cache_write_input_tokens"] = write.into();
        fs::write(&log, msg.to_string()).unwrap();
        f.step("find", name, &format!("agents/{name}.md"), name);
        f.row("exec", START, name, &log);
    }
    f.enrich(&mut CodexUsage::new(f.root.clone()));
    assert_eq!(f.run.metrics.steps[0].usage[0].cache_write, 2);
    assert!(f.run.metrics.steps[1].usage.is_empty());
}
