use revmux_mac::profiles::{Kind, Target};
use std::{fs, os::unix::fs::symlink, path::Path};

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
        (&lens, "secret {{ SCOPE }}", "WORKDIR"),
        (&lens, "secret {{SCOPE", "Закройте"),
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
    let text = PROFILE.replace("[bugs]", "[private]");
    fs::write(user.config_dir.join("prompts/profiles/custom.md"), &text).unwrap();
    fs::write(
        user.config_dir.join("prompts/verify.md"),
        "---\nmodel: agy\n---\nstage",
    )
    .unwrap();
    let c = user.load().unwrap();
    let custom = c.prompt(Kind::Profile, "custom").unwrap();
    c.validate_prompt(&custom, "custom", &custom.text).unwrap();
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
