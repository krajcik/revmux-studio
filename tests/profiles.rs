use revmux_mac::profiles::{Profile, Target};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
};

fn setup() -> (tempfile::TempDir, Target) {
    let t = tempfile::tempdir().unwrap();
    let root = t.path().canonicalize().unwrap();
    let target = Target {
        cli: PathBuf::from("/opt/homebrew/bin/revmux"),
        config_dir: root.join("user"),
        project: Some(root.join("project")),
    };
    fs::create_dir(target.project.as_ref().unwrap()).unwrap();
    fs::create_dir(&target.config_dir).unwrap();
    (t, target)
}
fn focused(t: &Target) -> Profile {
    t.load()
        .unwrap()
        .profiles
        .into_iter()
        .find(|p| p.name == "focused")
        .unwrap()
}
#[test]
fn real_cli_layers_body_permissions_and_default() {
    let (_tmp, target) = setup();
    let global = Target {
        project: None,
        ..target.clone()
    };
    let c = global.load().unwrap();
    assert!(c.executors.contains(&"codex".into()));
    let mut p = focused(&global);
    assert_eq!(p.source, "builtin");
    assert!(p.agents[0].runner.is_none());
    let codex = p.agents[1].runner.clone().unwrap();
    p.synthesis = Some(codex.clone());
    p.name = "mine".into();
    c.save("focused", &p).unwrap();
    let rel = "prompts/profiles/mine.md";
    let src = global.config_dir.join(rel);
    let mut b = fs::read(&src).unwrap();
    b.extend_from_slice(b"\r\nTAIL\0\n");
    fs::write(&src, &b).unwrap();
    fs::set_permissions(&src, fs::Permissions::from_mode(0o640)).unwrap();
    let c = target.load().unwrap();
    let mut p = c
        .profiles
        .iter()
        .find(|p| p.name == "mine")
        .unwrap()
        .clone();
    assert_eq!(p.source, "user");
    assert_eq!(p.synthesis, Some(codex.clone()));
    p.agents[0].runner = Some(p.runner.clone());
    p.synthesis = None;
    c.save("mine", &p).unwrap();
    let dest = target.project.as_ref().unwrap().join(".revmux").join(rel);
    assert_eq!(
        fs::metadata(&dest).unwrap().permissions().mode() & 0o777,
        0o640
    );
    assert!(fs::read(&dest).unwrap().ends_with(b"\r\nTAIL\0\n"));
    assert_eq!(fs::read(&src).unwrap(), b);
    let c = target.load().unwrap();
    let p = c.profiles.iter().find(|p| p.name == "mine").unwrap();
    assert_eq!(p.source, "project");
    assert_eq!(p.agents[0].runner, Some(p.runner.clone()));
    assert!(p.synthesis.is_none());
    let conf = target.project.as_ref().unwrap().join(".revmux/config");
    fs::write(&conf, b"# fixture\r\nmax-parallel = 2\r\n").unwrap();
    target.load().unwrap().set_default("mine").unwrap();
    assert_eq!(
        fs::read(&conf).unwrap(),
        b"# fixture\r\nmax-parallel = 2\r\nprofile = mine\r\n"
    );
    let c = target.load().unwrap();
    assert_eq!(c.default_profile, "mine");
    assert_eq!(c.default_source, "project");
    assert!(
        fs::read_dir(conf.parent().unwrap())
            .unwrap()
            .flatten()
            .any(|f| f.path().extension().is_some_and(|s| s == "bak"))
    );
}
#[test]
fn conflicts_invalid_input_and_links_leave_files_intact() {
    let (_tmp, t) = setup();
    let c = t.load().unwrap();
    let mut p = focused(&t);
    p.name = "../escape".into();
    assert!(c.save("focused", &p).is_err());
    p.name = "expert".into();
    assert!(c.save("focused", &p).is_err());
    p.name = "new".into();
    p.runner.effort = "invalid".into();
    assert!(c.save("focused", &p).is_err());
    p.runner.effort = "high".into();
    p.agents[0].color = "invalid".into();
    assert!(c.save("focused", &p).is_err());
    assert!(c.set_default("missing").is_err());
    let mut stale = c.clone();
    stale.profiles[0].name = "renamed".into();
    assert!(stale.set_default("renamed").is_err());
    let local = t.project.as_ref().unwrap().join(".revmux");
    fs::create_dir(&local).unwrap();
    fs::write(local.join("config"), b"# external").unwrap();
    assert!(c.set_default("focused").is_err());
    assert_eq!(fs::read(local.join("config")).unwrap(), b"# external");
    let c = t.load().unwrap();
    let mut p = focused(&t);
    p.name = "new".into();
    symlink(&t.config_dir, local.join("prompts")).unwrap();
    assert!(c.save("focused", &p).is_err());
    assert!(!t.config_dir.join("profiles/new.md").exists());
}

#[test]
fn stale_prompt_body_is_a_conflict_and_backup_is_exact() {
    let (_tmp, target) = setup();
    let catalog = target.load().unwrap();
    let mut profile = focused(&target);
    profile.name = "copy".into();
    catalog.save("focused", &profile).unwrap();
    let dir = target
        .project
        .as_ref()
        .unwrap()
        .join(".revmux/prompts/profiles");
    let path = dir.join("copy.md");
    let stale = target.load().unwrap();
    let mut modified = fs::read(&path).unwrap();
    modified.extend_from_slice(b"\nexternal edit\r\n");
    fs::write(&path, &modified).unwrap();
    profile.description = "changed".into();
    assert!(stale.save("copy", &profile).is_err());
    assert_eq!(fs::read(&path).unwrap(), modified);
    let fresh = target.load().unwrap();
    fresh.save("copy", &profile).unwrap();
    let backup = fs::read_dir(&dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.extension().is_some_and(|e| e == "bak"))
        .unwrap();
    assert_eq!(fs::read(backup).unwrap(), modified);
    assert!(fs::read(path).unwrap().ends_with(b"\nexternal edit\r\n"));
}

#[test]
fn cli_reports_custom_stage_lens_and_tasks_directory() {
    let (_tmp, target) = setup();
    let project = target.project.as_ref().unwrap();
    let settings = project.join(".revmux");
    fs::create_dir_all(settings.join("prompts")).unwrap();
    fs::create_dir_all(settings.join("lenses")).unwrap();
    fs::write(settings.join("lenses/local.md"), b"----\nprivate body").unwrap();
    fs::write(
        settings.join("prompts/verify.md"),
        b"---\nmodel: codex/gpt-6.2-sol:high\n---\nfixture",
    )
    .unwrap();
    let tasks = project.join("custom-tasks");
    fs::write(
        settings.join("config"),
        format!("tasks-dir = {}\n", tasks.display()),
    )
    .unwrap();
    let c = target.load().unwrap();
    assert_eq!(c.tasks_dir, tasks);
    let mut p = c
        .profiles
        .iter()
        .find(|p| p.name == "focused")
        .unwrap()
        .clone();
    assert_eq!(p.verify.as_ref().unwrap().executor, "codex");
    p.agents[0].lenses = vec!["local".into()];
    c.save("focused", &p).unwrap();
    assert_eq!(focused(&target).agents[0].lenses, vec!["local"]);
}

#[test]
fn exact_case_and_empty_agent_model_follow_cli() {
    let (_tmp, mut target) = setup();
    target.project = None;
    let dir = target.config_dir.join("prompts/profiles");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join("Focused.md");
    let text =
        "---\nmodel: codex\nagents:\n  - {name: proof, lenses: [bugs], model: \"\"}\n---\nfixture";
    fs::write(&file, text).unwrap();
    fs::File::open(&file)
        .unwrap()
        .set_modified(std::time::SystemTime::UNIX_EPOCH)
        .unwrap();
    let catalog = target.load().unwrap();
    let builtin = catalog
        .profiles
        .iter()
        .find(|p| p.name == "focused")
        .unwrap();
    assert_eq!(builtin.source, "builtin");
    if dir.join("focused.md").exists() {
        assert!(catalog.save("focused", builtin).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
    }
    let mut custom = catalog
        .profiles
        .iter()
        .find(|p| p.name == "Focused")
        .unwrap()
        .clone();
    assert_eq!(custom.source, "user");
    assert!(custom.agents[0].runner.is_none());
    custom.runner = builtin.runner.clone();
    catalog.save("Focused", &custom).unwrap();
    let updated = target.load().unwrap();
    assert!(updated.profiles.contains(&custom));
    assert!(fs::metadata(file).unwrap().modified().unwrap() > std::time::SystemTime::UNIX_EPOCH);
}

#[test]
fn global_load_ignores_process_project() {
    const FIXTURE: &str = "REVMUX_MAC_TEST_GLOBAL_USER";
    if let Some(dir) = std::env::var_os(FIXTURE) {
        let catalog = Target {
            cli: "/opt/homebrew/bin/revmux".into(),
            config_dir: dir.into(),
            project: None,
        }
        .load()
        .unwrap();
        assert_eq!(catalog.default_profile, "focused");
        assert_eq!(catalog.default_source, "user");
        return;
    }
    let (_tmp, target) = setup();
    fs::write(target.config_dir.join("config"), "profile = focused\n").unwrap();
    let cwd = target.project.unwrap();
    fs::create_dir(cwd.join(".revmux")).unwrap();
    fs::write(cwd.join(".revmux/config"), "profile = expert\n").unwrap();
    let result = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "global_load_ignores_process_project"])
        .env(FIXTURE, target.config_dir)
        .current_dir(cwd)
        .status()
        .unwrap();
    assert!(result.success());
}

#[test]
fn partial_override_keeps_inheriting_model_and_effort() {
    let (_tmp, target) = setup();
    let catalog = target.load().unwrap();
    assert!(
        catalog
            .built_in_models
            .iter()
            .any(|r| r.executor == "claude")
    );
    let mut p = focused(&target);
    p.name = "partial".into();
    let mut explicit = p.runner.clone();
    explicit.effort.clear();
    explicit.model.clear();
    p.agents[0].runner = Some(explicit.clone());
    p.synthesis = Some(explicit.clone());
    catalog.save("focused", &p).unwrap();
    let next = target.load().unwrap();
    let mut p = next
        .profiles
        .iter()
        .find(|p| p.name == "partial")
        .unwrap()
        .clone();
    assert_eq!(p.agents[0].runner.as_ref(), Some(&explicit));
    p.runner.effort = "medium".into();
    p.runner.model = "different".into();
    next.save("partial", &p).unwrap();
    let saved = target.load().unwrap();
    assert!(saved.profiles.contains(&p));
    let out = std::process::Command::new(&target.cli)
        .current_dir(target.project.as_ref().unwrap())
        .arg("--config-dir")
        .arg(&target.config_dir)
        .arg("config")
        .output()
        .unwrap();
    let cli: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let resolved = cli["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|v| v["name"] == "partial")
        .unwrap();
    assert_eq!(resolved["roster"][0]["model"], "different");
    assert_eq!(resolved["roster"][0]["effort"], "medium");
}

#[test]
fn form_submits_the_exact_published_bytes_to_cli() {
    let (tmp, mut target) = setup();
    let root = tmp.path().canonicalize().unwrap();
    target.project = None;
    target.cli = root.join("cli");
    fs::write(
        &target.cli,
        r#"#!/bin/sh
if [ "$3" = --tasks-dir ]; then
    cp "$2/prompts/profiles/copy.md" "${0%/*}/checked" || exit 1
fi
exec /opt/homebrew/bin/revmux "$@"
"#,
    )
    .unwrap();
    fs::set_permissions(&target.cli, fs::Permissions::from_mode(0o700)).unwrap();
    let profiles = target.config_dir.join("prompts/profiles");
    fs::create_dir_all(&profiles).unwrap();
    let body = b"literal {{ SCOPE }}, token {{SCOPE}}\r\n\x00\xffend";
    let original = [
        b"---\r\n{model: codex, agents: [{name: review, lenses: [bugs]}]}\r\n---\r\n".as_slice(),
        body,
    ]
    .concat();
    fs::write(profiles.join("original.md"), &original).unwrap();
    let c = target.load().unwrap();
    let mut form = c
        .profiles
        .iter()
        .find(|p| p.name == "original")
        .unwrap()
        .clone();
    form.name = "copy".into();
    form.description = "new description".into();
    c.save("original", &form).unwrap();
    let published = fs::read(profiles.join("copy.md")).unwrap();
    assert!(published.ends_with(body));
    assert_eq!(fs::read(root.join("checked")).unwrap(), published);
    assert_eq!(fs::read(profiles.join("original.md")).unwrap(), original);
}
