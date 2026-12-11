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
