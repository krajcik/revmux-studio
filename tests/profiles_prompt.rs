use revmux_mac::profiles::{Kind, Target};
use std::{
    fs,
    os::unix::fs::{PermissionsExt, symlink},
    path::Path,
};

fn setup() -> (tempfile::TempDir, Target) {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let config_dir = root.join("user");
    fs::create_dir(&config_dir).unwrap();
    (
        tmp,
        Target {
            cli: "/opt/homebrew/bin/revmux".into(),
            config_dir,
            project: None,
        },
    )
}

const PROFILE: &str = "---\r\n# сохранить комментарий\r\ndescription: проверка\r\nagents: [{name: review, lenses: [bugs]}]\r\nstages: {verify: codex}\r\n---\r\nТекст {{SCOPE}}\r\n";
const LENS: &str = "---\ndescription: проверка\n---\nТекст {{WORKDIR}}";

#[test]
fn raw_prompt_and_form_reject_control_characters_in_model_names() {
    let (_tmp, target) = setup();
    let c = target.load().unwrap();
    let original = c.prompt(Kind::Profile, "focused").unwrap();
    let text = "---\nmodel: \"codex/bad\\u001bname\"\nagents: [{name: review, lenses: [bugs]}]\n---\nReview.";
    assert!(c.save_prompt(&original, "broken", text).is_err());
    let mut form = c
        .profiles
        .iter()
        .find(|p| p.name == "focused")
        .unwrap()
        .clone();
    form.runner.model = "bad\u{1b}name".to_string();
    assert!(c.save("focused", &form).is_err());
    assert!(fs::read_dir(&target.config_dir).unwrap().next().is_none());
}

#[test]
fn clone_and_override_both_kinds_in_each_layer() {
    let (tmp, user) = setup();
    let project_dir = tmp.path().canonicalize().unwrap().join("project");
    fs::create_dir(&project_dir).unwrap();
    let project = Target {
        project: Some(project_dir.clone()),
        ..user.clone()
    };
    for (kind, builtin, text, dir) in [
        (Kind::Profile, "focused", PROFILE, "prompts/profiles"),
        (Kind::Lens, "bugs", LENS, "lenses"),
    ] {
        let c = user.load().unwrap();
        let embedded = c.prompt(kind, builtin).unwrap();
        assert_eq!(embedded.source, "builtin");
        let rel = Path::new(dir).join("my-copy.md");
        c.validate_prompt(&embedded, "my-copy", text).unwrap();
        assert!(!user.config_dir.join(&rel).exists());
        c.save_prompt(&embedded, "my-copy", text).unwrap();
        let c = project.load().unwrap();
        assert_eq!(c.prompt(kind, builtin).unwrap().text, embedded.text);
        let inherited = c.prompt(kind, "my-copy").unwrap();
        assert_eq!(inherited.source, "user");
        assert_eq!(inherited.text, text);
        let changed = format!("{text} another");
        c.save_prompt(&inherited, "my-copy", &changed).unwrap();
        let c = project.load().unwrap();
        let local = c.prompt(kind, "my-copy").unwrap();
        assert_eq!(local.source, "project");
        assert_eq!(local.text, changed);
        c.save_prompt(&local, "my-copy", text).unwrap();
        let path = project_dir.join(".revmux").join(&rel);
        assert_eq!(fs::read(&path).unwrap(), text.as_bytes());
        assert_eq!(
            fs::read(user.config_dir.join(rel)).unwrap(),
            text.as_bytes()
        );
        let backup = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|e| e == "bak"))
            .unwrap();
        assert_eq!(fs::read(backup).unwrap(), changed.as_bytes());
        assert!(c.save_prompt(&local, "my-copy", &changed).is_err());
    }
}

#[test]
fn invalid_input_is_specific_and_does_not_disclose_the_body() {
    let (_tmp, user) = setup();
    let c = user.load().unwrap();
    let lens = c.prompt(Kind::Lens, "bugs").unwrap();
    let profile = c.prompt(Kind::Profile, "focused").unwrap();
    for (original, text, expected) in [
        (&lens, "---\ndescription: test\n---\n \r\n", "Введите текст"),
        (
            &lens,
            "---\nsecret_field: secret\n---\nsecret",
            "description",
        ),
        (&lens, "secret {{UNKNOWN}}", "WORKDIR"),
        (&lens, "secret {{SOURCES}}", "WORKDIR"),
        (&lens, "secret {{FINDINGS}}", "WORKDIR"),
        (&profile, "body only secret", "YAML"),
        (
            &profile,
            "---\nagents: []\nsecret: true\n---\nsecret",
            "заголовке профиля",
        ),
        (&profile, "---\nagents: []\n---\nsecret", "список ролей"),
        (
            &profile,
            "---\nagents: [{name: a, secret: y}]\n---\nsecret",
            "роли №1",
        ),
        (
            &profile,
            "---\nstages: {secret: x}\nagents: []\n---\nsecret",
            "synthesis",
        ),
        (
            &profile,
            "---\nagents: [{name: a,lenses: [secret]}]\n---\nsecret",
            "линзу",
        ),
        (
            &profile,
            "---\nagents: [{name: a,lenses: [bugs]}, {name: a,lenses: [bugs]}]\n---\nsecret",
            "различаться",
        ),
        (
            &profile,
            "---\nmodel: pi\nagents: [{name: a,lenses: [bugs]}]\n---\nsecret",
            "исполнителя",
        ),
    ] {
        let err = c.save_prompt(original, "draft", text).unwrap_err();
        assert!(err.contains(expected), "{err}");
        assert!(!err.contains("secret") && !err.contains(&*user.config_dir.to_string_lossy()));
    }
    assert!(fs::read_dir(&user.config_dir).unwrap().next().is_none());
}

#[test]
fn builtin_names_symlinks_and_external_edits_cannot_be_overwritten() {
    let (tmp, user) = setup();
    let c = user.load().unwrap();
    let lens = c.prompt(Kind::Lens, "bugs").unwrap();
    for invalid in ["docs", "DOCS", "../other"] {
        assert!(c.save_prompt(&lens, invalid, LENS).is_err());
    }
    c.save_prompt(&lens, "bugs", "plain Markdown").unwrap();
    let c = user.load().unwrap();
    let editable = c.prompt(Kind::Lens, "bugs").unwrap();
    let path = user.config_dir.join("lenses/bugs.md");
    fs::write(&path, "external update").unwrap();
    assert!(c.save_prompt(&editable, "bugs", LENS).is_err());
    assert_eq!(fs::read_to_string(&path).unwrap(), "external update");
    let c = user.load().unwrap();
    let current = c.prompt(Kind::Lens, "bugs").unwrap();
    let other = tmp.path().join("other");
    fs::write(&other, "private").unwrap();
    symlink(&other, user.config_dir.join("lenses/draft.md")).unwrap();
    assert!(c.save_prompt(&current, "draft", LENS).is_err());
    fs::remove_file(&path).unwrap();
    symlink(&other, &path).unwrap();
    assert!(c.prompt(Kind::Lens, "bugs").is_err());
    assert!(c.save_prompt(&current, "bugs", LENS).is_err());
    assert_eq!(fs::read_to_string(other).unwrap(), "private");
}

#[test]
fn validate_uses_real_stage_and_lens_overrides_without_reading_body_on_load() {
    let (_tmp, user) = setup();
    fs::create_dir_all(user.config_dir.join("prompts/profiles")).unwrap();
    fs::create_dir(user.config_dir.join("lenses")).unwrap();
    fs::write(
        user.config_dir.join("lenses/private.md"),
        "no YAML or final newline",
    )
    .unwrap();
    let text = PROFILE
        .replace("[bugs]", "[private]")
        .replace("stages: {verify: codex}\r\n", "model: codex\r\n");
    fs::write(user.config_dir.join("prompts/profiles/custom.md"), &text).unwrap();
    fs::write(
        user.config_dir.join("prompts/verify.md"),
        "---\nmodel: agy\n---\nstage",
    )
    .unwrap();
    let c = user.load().unwrap();
    let custom = c.prompt(Kind::Profile, "custom").unwrap();
    c.validate_prompt(&custom, "custom", &custom.text).unwrap();
    let form = c.profiles.iter().find(|p| p.name == "custom").unwrap();
    assert_eq!(form.verify.as_ref().unwrap().executor, "agy");
    // save compares the staged runner with the effective runner from the real CLI.
    c.save("custom", form).unwrap();
    let lens = c.prompt(Kind::Lens, "private").unwrap();
    c.validate_prompt(
        &lens,
        "private",
        "{{SCOPE}} {{GOAL}} {{PROFILE}} {{CONTEXT}} {{WORKDIR}}",
    )
    .unwrap();
    let path = user.config_dir.join("prompts/profiles/custom.md");
    fs::write(&path, [text.as_bytes(), &[0xff]].concat()).unwrap();
    let c = user.load().unwrap();
    assert!(
        c.prompt(Kind::Profile, "custom")
            .unwrap_err()
            .contains("UTF-8")
    );
}

#[test]
fn literal_braces_and_shadowed_global_documents_follow_cli() {
    let (tmp, user) = setup();
    let project = tmp.path().canonicalize().unwrap().join("project");
    let project_lenses = project.join(".revmux/lenses");
    fs::create_dir_all(&project_lenses).unwrap();
    fs::create_dir(user.config_dir.join("lenses")).unwrap();
    let broken = "---\ndescription: unfinished header";
    fs::write(user.config_dir.join("lenses/bugs.md"), broken).unwrap();
    fs::write(project_lenses.join("bugs.md"), "current").unwrap();
    let target = Target {
        project: Some(project),
        ..user
    };
    let c = target.load().unwrap();
    let prompt = c.prompt(Kind::Lens, "bugs").unwrap();
    let text = "Go: [][2]int{{1, 2}, {3, 4}}. Literal {{ SCOPE }}, {{, and token {{SCOPE}}.";
    c.save_prompt(&prompt, "bugs", text).unwrap();
    assert_eq!(
        fs::read_to_string(project_lenses.join("bugs.md")).unwrap(),
        text
    );
    assert_eq!(
        fs::read_to_string(target.config_dir.join("lenses/bugs.md")).unwrap(),
        broken
    );
}

#[test]
fn diagnostics_ignore_labels_inside_quoted_values() {
    let (_tmp, user) = setup();
    let c = user.load().unwrap();
    let original = c.prompt(Kind::Profile, "focused").unwrap();
    let candidate = PROFILE.replace(
        "name: review",
        r#"name: review, color: 'unknown executor: bad "value": unknown effort'"#,
    );
    let error = c
        .validate_prompt(&original, "draft", &candidate)
        .unwrap_err();
    assert!(error.contains("color"), "{error}");
    assert!(!error.contains("value"));
}

#[test]
fn tempdir_alias_allows_builtin_open_validate_and_save() {
    const FIXTURE: &str = "REVMUX_MAC_PROMPT_TEMP_TEST";
    if let Some(root) = std::env::var_os(FIXTURE) {
        let target = Target {
            cli: "/opt/homebrew/bin/revmux".into(),
            config_dir: root.into(),
            project: None,
        };
        let c = target.load().unwrap();
        let lens = c.prompt(Kind::Lens, "bugs").unwrap();
        c.save_prompt(&lens, "bugs", LENS).unwrap();
        let c = target.load().unwrap();
        let profile = c.prompt(Kind::Profile, "focused").unwrap();
        c.save_prompt(&profile, "copy", PROFILE).unwrap();
        let local = c.prompt(Kind::Lens, "bugs").unwrap();
        c.validate_prompt(&local, "bugs", &local.text).unwrap();
        return;
    }
    let (tmp, target) = setup();
    let real = tmp.path().join("real");
    let alias = tmp.path().join("alias");
    fs::create_dir(&real).unwrap();
    symlink(&real, &alias).unwrap();
    assert!(
        std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "tempdir_alias_allows_builtin_open_validate_and_save"
            ])
            .env("TMPDIR", alias)
            .env(FIXTURE, target.config_dir)
            .status()
            .unwrap()
            .success()
    );
}

#[test]
fn variable_diagnostic_identifies_only_the_template_on_its_source_line() {
    let (_tmp, user) = setup();
    let c = user.load().unwrap();
    let profile = c.prompt(Kind::Profile, "focused").unwrap();
    let text = format!(
        "{PROFILE}private text {{literal}} {{ SCOPE }}\r\nsecret: {{{{UX_UNKNOWN_1212}}}}\r\n"
    );
    let err = c.validate_prompt(&profile, "copy", &text).unwrap_err();
    assert!(
        err.contains("Строка 9.") && err.contains("{{UX_UNKNOWN_1212}}"),
        "{err}"
    );
    assert!(!err.contains("secret") && !err.contains("private"));
    let err = c
        .validate_prompt(
            &profile,
            "copy",
            &text.replace("UX_UNKNOWN_1212", "private_value"),
        )
        .unwrap_err();
    assert!(err.contains("WORKDIR") && !err.contains("private_value"));
}

#[test]
fn removed_lens_prevents_form_and_markdown_publication() {
    use std::os::fd::AsRawFd;
    use std::time::{Duration, Instant};

    for markdown in [false, true] {
        let (tmp, mut target) = setup();
        let root = tmp.path().canonicalize().unwrap();
        target.cli = root.join("cli");
        let profiles = target.config_dir.join("prompts/profiles");
        fs::create_dir_all(&profiles).unwrap();
        let lenses = target.config_dir.join("lenses");
        fs::create_dir(&lenses).unwrap();
        fs::write(lenses.join("local.md"), "local").unwrap();
        // Pause after the live CLI has read the settings, before it exits.
        fs::write(
            &target.cli,
            r#"#!/bin/sh
root=${0%/*}
if [ "$2" = "$root/user" ] && [ "$3" = config ] && [ -f "$root/armed" ]; then
    /opt/homebrew/bin/revmux "$@" || exit $?
    touch "$root/ready"
    while [ -f "$root/armed" ]; do sleep 0.02; done
    exit 0
fi
exec /opt/homebrew/bin/revmux "$@"
"#,
        )
        .unwrap();
        fs::set_permissions(&target.cli, fs::Permissions::from_mode(0o700)).unwrap();
        let c = target.load().unwrap();
        fs::write(root.join("armed"), "").unwrap();
        std::thread::scope(|scope| {
            let writer = scope.spawn(|| {
                if markdown {
                    let p = c.prompt(Kind::Profile, "focused").unwrap();
                    c.save_prompt(&p, "copy", &PROFILE.replace("[bugs]", "[local]"))
                } else {
                    let mut p = c
                        .profiles
                        .iter()
                        .find(|p| p.name == "focused")
                        .unwrap()
                        .clone();
                    p.name = "copy".into();
                    p.agents[0].lenses = vec!["local".into()];
                    c.save("focused", &p)
                }
            });
            let deadline = Instant::now() + Duration::from_secs(5);
            while !root.join("ready").exists() && !writer.is_finished() && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(10));
            }
            let dir = fs::File::open(&profiles).unwrap();
            let lock = unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
            let lock_error = std::io::Error::last_os_error();
            drop(dir);
            fs::remove_file(lenses.join("local.md")).unwrap();
            fs::remove_file(root.join("armed")).unwrap();
            assert!(root.join("ready").exists());
            assert_eq!(lock, -1);
            assert_eq!(lock_error.kind(), std::io::ErrorKind::WouldBlock);
            assert!(writer.join().unwrap().unwrap_err().contains("изменились"));
        });
        assert_eq!(fs::read_dir(profiles).unwrap().count(), 0);
    }
}
