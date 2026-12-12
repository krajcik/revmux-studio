use revmux_mac::profiles::{Catalog, Profile, Runner, Target};
use std::{fs, os::unix::fs::PermissionsExt, path::PathBuf, process::Command};

fn setup() -> (tempfile::TempDir, Target, Target) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let user = Target {
        config_dir: root.join("user"),
        cli: "/opt/homebrew/bin/revmux".into(),
        project: None,
    };
    let project = Target {
        project: Some(root.join("project")),
        ..user.clone()
    };
    fs::create_dir(project.project.as_ref().unwrap()).unwrap();
    let profiles = user.config_dir.join("prompts/profiles");
    fs::create_dir_all(&profiles).unwrap();
    fs::write(profiles.join("one.md"), b"---\nmodel: codex/fixture:medium\nagents:\n  - {name: inherited, lenses: [bugs]}\n  - {name: explicit, model: codex/fixture:medium, lenses: [bugs]}\nstages: {verify: 'codex/fixture:medium'}\n---\nPRIVATE BODY\r\n\xff").unwrap();
    fs::set_permissions(profiles.join("one.md"), fs::Permissions::from_mode(0o640)).unwrap();
    (tmp, user, project)
}
fn path(t: &Target, name: &str) -> PathBuf {
    t.project
        .as_ref()
        .map(|p| p.join(".revmux"))
        .unwrap_or_else(|| t.config_dir.clone())
        .join("prompts/profiles")
        .join(format!("{name}.md"))
}
fn get(c: &Catalog, name: &str) -> Profile {
    c.profiles.iter().find(|p| p.name == name).unwrap().clone()
}
fn cli_model(t: &Target, name: &str) -> String {
    let out = Command::new(&t.cli)
        .current_dir(t.project.as_ref().unwrap_or(&t.config_dir))
        .arg("--config-dir")
        .arg(&t.config_dir)
        .arg("config")
        .output()
        .unwrap();
    assert!(out.status.success());
    let value: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    value["profiles"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["name"] == name)
        .unwrap()["runner"]["model"]
        .as_str()
        .unwrap()
        .to_owned()
}
fn linked(r: &Runner) -> Runner {
    Runner {
        alias: Some("обычный".into()),
        ..r.clone()
    }
}

#[test]
fn explicit_links_clone_and_projects_follow_one_global_update() {
    let (_tmp, user, project) = setup();
    let c = user.load().unwrap();
    let old = get(&c, "one").runner;
    c.save_alias("обычный", &old, None).unwrap();
    let c = user.load().unwrap();
    let mut a = get(&c, "one");
    assert_eq!(a.runner.alias, None);
    a.runner = linked(&old);
    c.save("one", &a).unwrap();
    let c = user.load().unwrap();
    let mut a = get(&c, "one");
    a.name = "two".into();
    a.verify = Some(linked(&old));
    c.save("one", &a).unwrap();
    let c = project.load().unwrap();
    let mut a = get(&c, "two");
    assert_eq!(a.runner, linked(&old));
    a.agents[1].runner = Some(linked(&old));
    c.save("two", &a).unwrap();
    let new = Runner {
        model: "replacement".into(),
        ..old.clone()
    };
    let c = user.load().unwrap();
    assert_eq!(c.alias_uses("обычный").len(), 3);
    assert!(
        c.delete_alias("обычный")
            .unwrap_err()
            .contains("используется")
    );
    c.save_alias("обычный", &linked(&new), None).unwrap();
    for (t, id) in [(&user, "one"), (&user, "two"), (&project, "two")] {
        assert_eq!(cli_model(t, id), "replacement");
        let a = get(&t.load().unwrap(), id);
        assert_eq!(a.runner, linked(&new));
        assert_eq!(a.agents[0].runner, None);
        assert_eq!(
            a.agents[1].runner,
            Some(if t.project.is_some() {
                linked(&new)
            } else {
                old.clone()
            })
        );
        assert_eq!(
            a.verify,
            Some(if id == "two" {
                linked(&new)
            } else {
                old.clone()
            })
        );
        assert!(
            fs::read(path(t, id))
                .unwrap()
                .ends_with(b"PRIVATE BODY\r\n\xff")
        );
        assert_eq!(
            fs::metadata(path(t, id)).unwrap().permissions().mode() & 0o777,
            0o640
        );
    }
    let meta = fs::read_to_string(user.config_dir.join(".studio-aliases.json")).unwrap();
    assert!(!meta.contains("PRIVATE BODY"));
    assert_eq!(user.load().unwrap().aliases["обычный"], new);
}

#[test]
fn adopt_only_exact_explicit_assignments_in_selected_layer() {
    let (_tmp, user, project) = setup();
    fs::write(
        user.config_dir.join("prompts/verify.md"),
        b"---\nmodel: codex/fixture:medium\n---\nverify",
    )
    .unwrap();
    let c = project.load().unwrap();
    let a = get(&c, "one");
    let new = Runner {
        model: "next".into(),
        ..a.runner.clone()
    };
    assert_eq!(c.alias_matches(&a.runner), vec!["one"]);
    c.save_alias("обычный", &new, Some(&a.runner)).unwrap();
    let after = project.load().unwrap();
    let a = get(&after, "one");
    assert_eq!(a.runner, linked(&new));
    assert_eq!(a.agents[0].runner, None);
    assert_eq!(a.agents[1].runner, Some(linked(&new)));
    assert_eq!(a.verify, Some(linked(&new)));
    assert_eq!(after.alias_uses("обычный").len(), 1);
    assert_eq!(cli_model(&user, "one"), "fixture");
    assert!(!path(&project, "focused").exists());
    let c = user.load().unwrap();
    let builtin = get(&c, "focused");
    c.save_alias("builtin", &builtin.runner, Some(&builtin.runner))
        .unwrap();
    assert_eq!(
        get(&user.load().unwrap(), "focused")
            .runner
            .alias
            .as_deref(),
        Some("builtin")
    );
}

#[test]
fn stale_or_invalid_changes_leave_every_destination_intact() {
    let (_tmp, user, project) = setup();
    let c = user.load().unwrap();
    let a = get(&c, "one");
    c.save_alias("обычный", &a.runner, Some(&a.runner)).unwrap();
    let c = project.load().unwrap();
    let a = get(&c, "one");
    c.save("one", &a).unwrap();
    let stale = user.load().unwrap();
    let meta = user.config_dir.join(".studio-aliases.json");
    let old_meta = fs::read(&meta).unwrap();
    let personal = fs::read(path(&user, "one")).unwrap();
    let local = path(&project, "one");
    let bytes = fs::read(&local).unwrap();
    let mut edit = bytes.clone();
    let i = edit.windows(7).position(|w| w == b"fixture").unwrap();
    edit[i..i + 7].copy_from_slice(b"outside");
    fs::write(&local, &edit).unwrap();
    let new = Runner {
        model: "after".into(),
        ..a.runner.clone()
    };
    let err = stale.save_alias("обычный", &new, None).unwrap_err();
    assert!(err.contains("назначение алиаса изменилось"), "{err}");
    assert_eq!(fs::read(&meta).unwrap(), old_meta);
    assert_eq!(fs::read(path(&user, "one")).unwrap(), personal);
    assert_eq!(fs::read(&local).unwrap(), edit);
    assert_eq!(get(&project.load().unwrap(), "one").runner.alias, None);
    let c = user.load().unwrap();
    assert!(c.save_alias("../escape", &new, None).is_err());
    let invalid = Runner {
        effort: "invalid".into(),
        ..new.clone()
    };
    assert!(c.save_alias("обычный", &invalid, None).is_err());
    c.save_alias("free", &new, None).unwrap();
    assert!(c.delete_alias("free").is_err());
    user.load().unwrap().delete_alias("free").unwrap();
    assert!(!user.load().unwrap().aliases.contains_key("free"));
}

#[test]
fn text_editor_can_remove_a_link_and_release_the_alias() {
    use revmux_mac::profiles::Kind;
    let (_tmp, user, _) = setup();
    let c = user.load().unwrap();
    let mut p = get(&c, "one");
    // The text editor requires UTF-8.
    let path = path(&user, "one");
    let bytes = fs::read(&path).unwrap();
    fs::write(&path, &bytes[..bytes.len() - 1]).unwrap();
    user.load()
        .unwrap()
        .save_alias("обычный", &p.runner, None)
        .unwrap();
    p.runner = linked(&p.runner);
    user.load().unwrap().save("one", &p).unwrap();
    let c = user.load().unwrap();
    let prompt = c.prompt(Kind::Profile, "one").unwrap();
    let edit = prompt.text.replacen("fixture", "external", 1);
    c.save_prompt(&prompt, "one", &edit).unwrap();
    assert!(c.delete_alias("обычный").is_err());
    let c = user.load().unwrap();
    assert!(c.alias_uses("обычный").is_empty());
    c.delete_alias("обычный").unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), edit);
}
