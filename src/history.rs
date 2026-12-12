//! Archive discovery and local summaries. Store no messages, prompts, diffs or transcripts.
use crate::{
    codex_usage::CodexUsage,
    monitor::{Monitor, Run, Snapshot, State},
};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    fs::{self, OpenOptions},
    io::{self, BufReader},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::mpsc::{self, Receiver, SyncSender},
    thread,
    time::{Duration, Instant},
};

fn discover(root: &Path, depth: usize, paths: &mut BTreeSet<PathBuf>) {
    if !root.symlink_metadata().is_ok_and(|m| m.is_dir()) {
        return;
    }
    let tasks = root.join(".revmux/tasks");
    if tasks.is_dir() && tasks.canonicalize().as_ref().ok() == Some(&tasks) {
        paths.insert(tasks);
    }
    // Workspace containers can themselves be Git repositories with nested projects.
    if depth == 0 {
        return;
    }
    if let Ok(entries) = root.read_dir() {
        for item in entries.flatten() {
            if item.file_type().is_ok_and(|t| t.is_dir())
                && !item.file_name().as_encoded_bytes().starts_with(b".")
                && !matches!(
                    item.file_name().to_str(),
                    Some("target" | "node_modules" | "vendor" | "build" | "dist")
                )
            {
                discover(&item.path(), depth - 1, paths);
            }
        }
    }
}

fn summaries(file: &Path) -> io::Result<Vec<Run>> {
    let f = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK)
        .open(file)
    {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        other => other?,
    };
    let metadata = f.metadata()?;
    if !metadata.is_file() || metadata.len() > 128 * 1024 * 1024 {
        return Err(io::Error::other("Неверный размер истории"));
    }
    Ok(serde_json::from_reader(BufReader::new(f))?)
}

fn store(file: &Path, data: &HashMap<PathBuf, Run>) -> io::Result<()> {
    let folder = file.parent().ok_or(io::ErrorKind::InvalidInput)?;
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    if folder.canonicalize()? != folder {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(folder)?;
    let mut rows: Vec<_> = data.values().collect();
    rows.sort_unstable_by_key(|r| &r.dir);
    serde_json::to_writer(tmp.as_file_mut(), &rows)?;
    tmp.as_file().sync_all()?;
    tmp.persist(file)?;
    Ok(())
}

fn merge_usage(run: &mut Run, source: &Run) {
    if run.dir != source.dir
        || run.metrics.started_ms.is_none()
        || run.metrics.started_ms != source.metrics.started_ms
        || run.metrics.finished != source.metrics.finished
    {
        return;
    }
    for step in &mut run.metrics.steps {
        if let Some(old) = source.metrics.steps.iter().find(|s| {
            s.name == step.name
                && s.stage == step.stage
                && s.started_ms == step.started_ms
                && s.executor == step.executor
                && s.retries == step.retries
                && !s.usage.is_empty()
        }) {
            step.usage.clone_from(&old.usage);
        }
    }
}

#[derive(Default)]
struct History {
    file: Option<PathBuf>,
    saved: HashMap<PathBuf, Run>,
    paths: BTreeSet<PathBuf>,
    error: Option<String>,
}

impl History {
    fn open(home: Option<&Path>, roots: &[PathBuf]) -> Self {
        let mut h = Self::default();
        h.paths.extend(
            roots
                .iter()
                .map(|p| p.canonicalize().unwrap_or_else(|_| p.clone())),
        );
        let Some(home) = home else { return h };
        let file = home.join("Library/Application Support/RevMux Studio/analytics-v1.json");
        match summaries(&file) {
            Ok(stored) => {
                for r in stored {
                    if !r.has_result() || !r.dir.is_absolute() {
                        continue;
                    }
                    h.remember_root(&r.dir);
                    h.saved.insert(r.dir.clone(), r);
                }
                h.file = Some(file);
            }
            Err(_) => {
                h.error =
                    Some("Не удалось прочитать историю Studio. Файл сохранён без изменений.".into())
            }
        }
        for (base, depth) in [
            ("Projects", 2),
            ("GolandProjects", 3),
            ("orca/workspaces", 2),
        ] {
            discover(&home.join(base), depth, &mut h.paths);
        }
        h
    }

    fn remember_root(&mut self, dir: &Path) {
        if let Some(p) = dir.parent().and_then(Path::parent)
            && p.parent().is_some()
            && !self.paths.contains(p)
            && p.is_dir()
            && p.canonicalize().is_ok_and(|v| v == p)
        {
            self.paths.insert(p.to_owned());
        }
    }

    fn combine(&mut self, snap: &mut Snapshot, counts: &HashMap<PathBuf, Run>) {
        let mut changed = false;
        let mut seen = HashSet::new();
        // A previously live directory can remain in the process monitor after cleanup.
        snap.runs.retain(|r| {
            r.state == State::Running
                || !self.saved.contains_key(&r.dir)
                || !r
                    .dir
                    .symlink_metadata()
                    .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        });
        for r in &mut snap.runs {
            seen.insert(r.dir.clone());
            if r.state == State::Running && self.file.is_some() {
                self.remember_root(&r.dir);
            }
            if let Some(old) = self.saved.get(&r.dir) {
                merge_usage(r, old);
            }
            if let Some(update) = counts.get(&r.dir) {
                merge_usage(r, update);
            }
            if self.file.is_none() || !r.has_result() {
                continue;
            }
            if self.saved.get(&r.dir).is_some_and(|s| {
                s.metrics == r.metrics
                    && s.profile == r.profile
                    && s.findings == r.findings
                    && s.updated == r.updated
                    && s.state == r.state
            }) {
                continue;
            }
            let mut summary = r.clone();
            summary.agents.clear();
            summary.events.clear();
            self.saved.insert(r.dir.clone(), summary);
            changed = true;
        }
        // A removed worktree still contributes to historical statistics, but has no journal.
        for (dir, past) in &self.saved {
            if !seen.contains(dir) {
                snap.runs.push(Run {
                    archived_only: true,
                    ..past.clone()
                });
            }
        }
        if snap.runs.len() > seen.len() {
            let n = snap.runs.partition_point(|r| r.state == State::Running);
            let end = |r: &Run| {
                r.metrics.started_ms.map(|t| {
                    t.saturating_add(
                        i64::try_from(r.metrics.duration_ms.unwrap_or(0)).unwrap_or(i64::MAX),
                    )
                })
            };
            snap.runs[n..].sort_by(|a, b| end(b).cmp(&end(a)).then_with(|| a.dir.cmp(&b.dir)));
        }
        if let Some(file) = &self.file
            && changed
        {
            self.error = store(file, &self.saved)
                .err()
                .map(|_| "Не удалось сохранить статистику в папке RevMux Studio.".into());
        }
        if let Some(e) = &self.error {
            snap.warnings.push(e.clone());
        }
    }
}

// Keep SQLite lookups and transcript I/O off both the main thread and the live monitor.
pub fn observe(
    home: PathBuf,
    roots: Vec<PathBuf>,
    persist: bool,
    additions: Receiver<Option<PathBuf>>,
    tx: SyncSender<Snapshot>,
) {
    let codex = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".codex"));
    let (send, work) = mpsc::sync_channel::<Vec<Run>>(1);
    let (done, receive) = mpsc::channel();
    thread::spawn(move || {
        let mut lookup = CodexUsage::new(codex);
        while let Ok(mut batch) = work.recv() {
            lookup.enrich(&mut batch);
            let retry: Vec<_> = batch
                .iter()
                .filter(|r| lookup.retryable(&r.dir))
                .map(|r| r.dir.clone())
                .collect();
            if done.send((batch, retry)).is_err() {
                break;
            }
        }
    });
    let mut history = History::open(persist.then_some(home.as_path()), &roots);
    let mut monitor = Monitor::default();
    let mut resolved = HashMap::new();
    let mut checked = HashMap::new();
    let mut transient = HashSet::new();
    let signature = |r: &Run| {
        (
            r.metrics.started_ms,
            r.metrics.finished,
            r.metrics.steps.len(),
            r.state,
        )
    };
    let mut restricted = !persist && !roots.is_empty();
    let mut previous = None;
    loop {
        let paths: Vec<_> = history
            .paths
            .iter()
            .filter(|p| p.is_dir())
            .cloned()
            .collect();
        let mut snap = monitor.scan(&paths);
        if restricted {
            snap.runs.retain(|r| {
                r.dir
                    .parent()
                    .and_then(Path::parent)
                    .is_some_and(|p| history.paths.contains(p))
            });
        }
        for (batch, retry) in receive.try_iter() {
            for r in batch {
                transient.remove(&r.dir);
                resolved.insert(r.dir.clone(), r);
            }
            transient.extend(retry);
        }
        history.combine(&mut snap, &resolved);
        let now = Instant::now();
        let mut requested = vec![];
        let pending: Vec<_> = snap
            .runs
            .iter()
            .filter(|r| {
                !r.archived_only
                    && r.metrics.started_ms.is_some()
                    && r.metrics.steps.iter().any(|s| s.executor == "codex")
                    && checked
                        .get(&r.dir)
                        .is_none_or(|(key, when): &(_, Instant)| {
                            *key != signature(r)
                                || r.state == State::Running
                                    && when.elapsed() >= Duration::from_secs(3)
                                || transient.contains(&r.dir)
                                    && when.elapsed() >= Duration::from_secs(15)
                        })
            })
            .take(6)
            .map(|r| {
                requested.push((r.dir.clone(), (signature(r), now)));
                Run {
                    dir: r.dir.clone(),
                    started: r.started.clone(),
                    updated: r.updated.clone(),
                    state: r.state,
                    metrics: r.metrics.clone(),
                    ..Run::default()
                }
            })
            .collect();
        if !pending.is_empty() && send.try_send(pending).is_ok() {
            checked.extend(requested);
        }
        if previous.as_ref() != Some(&snap) {
            if tx.send(snap.clone()).is_err() {
                break;
            }
            previous = Some(snap);
        }
        match additions.recv_timeout(Duration::from_millis(750)) {
            Ok(Some(p)) => {
                history.paths.insert(p.canonicalize().unwrap_or(p));
            }
            Ok(None) => restricted = false,
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        metrics::{Metrics, Step, Usage},
        monitor::Agent,
    };
    use std::os::unix::fs::{PermissionsExt, symlink};
    #[test]
    fn history_survives_removed_worktree_without_saving_messages() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let dir = home.join("orca/workspaces/demo/run/.revmux/tasks/name/01");
        fs::create_dir_all(&dir).unwrap();
        let mut h = History::open(Some(&home), &[]);
        assert!(h.paths.contains(dir.parent().unwrap().parent().unwrap()));
        let run = Run {
            dir: dir.clone(),
            state: State::Complete,
            agents: vec![Agent {
                detail: "PRIVATE".into(),
                ..Agent::default()
            }],
            events: vec!["PRIVATE".into()],
            metrics: Metrics {
                started_ms: Some(1),
                duration_ms: Some(332),
                finished: true,
                ..Metrics::default()
            },
            ..Run::default()
        };
        let mut snapshot = Snapshot {
            runs: vec![run],
            warnings: vec![],
        };
        h.combine(&mut snapshot, &HashMap::new());
        let file = h.file.unwrap();
        assert!(!fs::read_to_string(&file).unwrap().contains("PRIVATE"));
        assert_eq!(
            fs::metadata(file).unwrap().permissions().mode() & 0o777,
            0o600
        );
        fs::remove_dir_all(home.join("orca")).unwrap();
        let mut reopened = History::open(Some(&home), &[]);
        let mut past = Snapshot::default();
        reopened.combine(&mut past, &HashMap::new());
        assert_eq!(past.runs.len(), 1);
        assert!(past.runs[0].archived_only);
        assert_eq!(past.runs[0].metrics.duration_ms, Some(332));
        let mut from_monitor = snapshot.clone();
        reopened.combine(&mut from_monitor, &HashMap::new());
        assert_eq!(from_monitor.runs.len(), 1);
        assert!(from_monitor.runs[0].archived_only);
        fs::create_dir_all(&dir).unwrap();
        reopened.combine(&mut snapshot, &HashMap::new());
        assert_eq!(snapshot.runs.len(), 1);
        assert!(!snapshot.runs[0].archived_only);
    }
    #[test]
    fn isolated_archive_does_not_load_other_roots_or_follow_links() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        fs::create_dir_all(home.join("Projects/one/.revmux/tasks")).unwrap();
        symlink(home.join("Projects/one"), home.join("Projects/two")).unwrap();
        let h = History::open(Some(&home), &[]);
        assert_eq!(h.paths.len(), 1);
        let h = History::open(None, std::slice::from_ref(&home));
        assert_eq!(h.paths.len(), 1);
        assert!(h.paths.contains(&home));
        assert!(h.file.is_none());
    }
    #[test]
    fn nested_projects_are_found_even_inside_a_git_workspace() {
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().canonicalize().unwrap();
        let hub = home.join("GolandProjects/team");
        fs::create_dir_all(hub.join(".git")).unwrap();
        let root = hub.join("services/api/.revmux/tasks");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(hub.join("vendor/api/.revmux/tasks")).unwrap();
        let history = History::open(Some(&home), &[]);
        assert_eq!(history.paths, BTreeSet::from([root]));
    }

    #[test]
    fn stale_results_do_not_cross_round_start_times() {
        let mut r = Run::default();
        r.metrics.started_ms = Some(2);
        r.metrics.steps.push(Step {
            name: "a".into(),
            stage: "find".into(),
            ..Step::default()
        });
        let mut other = r.clone();
        other.metrics.steps[0].usage.push(Usage {
            total: 1,
            ..Usage::default()
        });
        other.metrics.started_ms = Some(1);
        merge_usage(&mut r, &other);
        assert!(r.metrics.steps[0].usage.is_empty());
        other.metrics.started_ms = r.metrics.started_ms;
        r.metrics.finished = true;
        merge_usage(&mut r, &other);
        assert!(
            r.metrics.steps[0].usage.is_empty(),
            "must not store an active sample as the final counter"
        );
        other.metrics.finished = true;
        merge_usage(&mut r, &other);
        assert_eq!(r.metrics.steps[0].usage.len(), 1);
    }
}
