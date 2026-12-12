use revmux_mac::monitor::Monitor;
use std::{fs, os::unix::fs::symlink};

#[test]
fn all_archived_rounds_are_unique_and_skip_linked_snapshots() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("tasks");
    let task = root.join("task");
    let external = tmp.path().join("external");
    fs::create_dir(&external).unwrap();
    fs::write(external.join("1-found.json"), r#"{"stats":{"tokens":500}}"#).unwrap();
    for i in 0..63 {
        let dir = task.join(i.to_string());
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join("manifest.json"),
            r#"{"duration_ms":17,"finished_at":"1970-01-01T01:00:00+01:00"}"#,
        )
        .unwrap();
        symlink(&external, dir.join("stages")).unwrap();
    }
    let alias = tmp.path().join("alias");
    symlink(&root, &alias).unwrap();
    let mut monitor = Monitor::default();
    let roots = [root, alias];
    let task = task.canonicalize().unwrap();
    for _ in 0..2 {
        let snapshot = monitor.scan(&roots);
        let local: Vec<_> = snapshot
            .runs
            .iter()
            .filter(|r| r.dir.starts_with(&task))
            .collect();
        assert_eq!(local.len(), 63);
        for r in local {
            assert_eq!(
                (r.metrics.duration_ms, r.metrics.tokens, r.metrics.finished),
                (Some(17), None, true)
            );
        }
    }
}
