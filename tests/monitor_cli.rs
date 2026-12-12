use revmux_mac::monitor::{Monitor, State};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

#[test]
#[ignore = "requires the installed RevMux CLI on macOS"]
fn discovers_concurrent_external_rounds_and_retains_results() {
    let cli = std::env::split_paths(&std::env::var_os("PATH").unwrap())
        .map(|p| p.join("revmux"))
        .find(|p| p.is_file())
        .unwrap()
        .canonicalize()
        .unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("bin");
    fs::create_dir(&bin).unwrap();
    let fake = bin.join("codex");
    fs::write(
        &fake,
        "#!/bin/sh\n/bin/sleep 2\nprintf '%s\\n' '{\"findings\":[]}'\n",
    )
    .unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let mut children = Vec::new();
    let mut expected = Vec::new();
    for id in ["кириллица", "путь\\со\nзнаками^A"] {
        let wd = tmp.path().join(id);
        let tasks = wd.join("arbitrary archive");
        let dir = tasks.join("task/01-test");
        fs::create_dir_all(dir.join("input")).unwrap();
        fs::write(dir.join("input/scope.md"), "Synthetic test").unwrap();
        let child = Command::new(&cli)
            .env_clear()
            .env("PATH", &bin)
            .env("HOME", tmp.path())
            .current_dir(&wd)
            .arg("--tasks-dir")
            .arg(tasks)
            .args([
                "--task",
                "task",
                "--run",
                "01-test",
                "--profile",
                "codex-only",
                "--no-synthesis",
                "--no-verify",
                "--no-tui",
                "--stagger-delay",
                "1ms",
            ])
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        children.push(child);
        expected.push(dir.canonicalize().unwrap());
    }
    let mut monitor = Monitor::default();
    let mut seen = Vec::<PathBuf>::new();
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(6) {
        let snap = monitor.scan(&[]);
        seen = snap
            .runs
            .iter()
            .filter(|r| {
                expected.contains(&r.dir)
                    && r.state == State::Running
                    && r.profile == "codex-only"
                    && !r.agents.is_empty()
                    && !r.metrics.finished
                    && r.metrics.started_ms.is_some()
                    && r.metrics.duration_ms.is_none()
                    && r.metrics.steps.iter().any(|s| {
                        s.stage == "find" && s.started_ms.is_some() && s.duration_ms.is_none()
                    })
            })
            .map(|r| r.dir.clone())
            .collect();
        if seen.len() == 2 {
            break;
        }
        thread::sleep(Duration::from_millis(50));
    }
    for mut child in children {
        assert!(child.wait().unwrap().success());
    }
    assert_eq!(seen.len(), 2);
    let snapshot = monitor.scan(&[]);
    for dir in expected {
        let r = snapshot.runs.iter().find(|r| r.dir == dir).unwrap();
        assert_eq!((r.state, r.findings), (State::Complete, Some(0)));
        assert!(!r.updated.is_empty());
        assert!(r.metrics.finished);
        let duration = r.metrics.duration_ms.unwrap();
        assert!(duration >= 1900);
        let find = r.metrics.stages.iter().find(|s| s.stage == "find").unwrap();
        assert!(find.duration_ms.unwrap() <= duration);
        assert_eq!(r.metrics.steps.len(), 4);
        assert!(r.metrics.steps.iter().all(|s| s.duration_ms.is_some()));
        assert!(r.metrics.bill().point_cost().is_none());
        assert!(r.metrics.bill().incomplete);
    }
}
