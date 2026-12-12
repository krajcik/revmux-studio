use revmux_mac::profiles::{Kind, Prompt, Target};
use std::{fs, os::unix::fs::symlink};
use tempfile::tempdir;

#[test]
fn new_lens_works_without_readable_lens_texts() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let user = Target {
        cli: "/opt/homebrew/bin/revmux".into(),
        config_dir: root.join("user"),
        project: None,
    };
    let lenses = user.config_dir.join("lenses");
    fs::create_dir_all(&lenses).unwrap();
    for name in user.load().unwrap().lenses {
        fs::write(lenses.join(format!("{name}.md")), [0xff]).unwrap();
    }
    let project_dir = root.join("project");
    fs::create_dir(&project_dir).unwrap();
    let project = Target {
        project: Some(project_dir.clone()),
        ..user.clone()
    };
    let description = "Кавычки \" и двоеточие: # проверка";
    let draft = Prompt::new_lens("new-lens", description).unwrap();
    let text = format!("{}Проверьте {{{{SCOPE}}}}.\n", draft.text);
    for (target, dest, layer) in [
        (&project, project_dir.join(".revmux/lenses"), "project"),
        (&user, lenses.clone(), "user"),
    ] {
        let c = target.load().unwrap();
        assert!(!c.lenses.is_empty());
        assert!(
            c.lenses
                .iter()
                .all(|name| c.prompt(Kind::Lens, name).is_err())
        );
        assert!(
            c.validate_prompt(&draft, &draft.name, &draft.text)
                .unwrap_err()
                .contains("Введите текст")
        );
        assert!(
            c.save_prompt(&draft, &draft.name, &text.replace("SCOPE", "UNKNOWN"))
                .unwrap_err()
                .contains("UNKNOWN")
        );
        c.validate_prompt(&draft, &draft.name, &text).unwrap();
        let file = dest.join("new-lens.md");
        assert!(!file.exists());
        c.save_prompt(&draft, &draft.name, &text).unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), text);
        let updated = target.load().unwrap();
        let saved = updated.prompt(Kind::Lens, "new-lens").unwrap();
        assert_eq!(saved.source, layer);
        assert_eq!(updated.lens_description("new-lens").unwrap(), description);
        assert!(updated.save_prompt(&draft, "NEW-LENS", &text).is_err());
        updated.save_prompt(&saved, "copy", &text).unwrap();
        assert_eq!(fs::read_to_string(dest.join("copy.md")).unwrap(), text);
        if layer == "project" {
            assert!(!lenses.join("new-lens.md").exists());
        }
    }
}

#[test]
fn new_lens_preserves_existing_files_and_rejects_unsafe_names() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let user = Target {
        cli: "/opt/homebrew/bin/revmux".into(),
        config_dir: root.join("user"),
        project: None,
    };
    let lenses = user.config_dir.join("lenses");
    fs::create_dir_all(&lenses).unwrap();
    let c = user.load().unwrap();
    for name in ["../escape", "", ".hidden", "a/b"] {
        assert!(Prompt::new_lens(name, "").is_err());
    }
    let draft = Prompt::new_lens("fresh", "").unwrap();
    assert!(c.save_prompt(&draft, "bugs", "New text").is_err());
    fs::write(lenses.join("fresh.md"), "External edit").unwrap();
    assert!(c.save_prompt(&draft, "fresh", "New text").is_err());
    assert_eq!(
        fs::read_to_string(lenses.join("fresh.md")).unwrap(),
        "External edit"
    );
    let c = user.load().unwrap();
    c.validate_prompt(&draft, "symlink", "New text").unwrap();
    let target = root.join("private.md");
    fs::write(&target, "Private").unwrap();
    symlink(&target, lenses.join("symlink.md")).unwrap();
    assert!(c.save_prompt(&draft, "symlink", "New text").is_err());
    assert_eq!(fs::read_link(lenses.join("symlink.md")).unwrap(), target);
    assert_eq!(fs::read_to_string(target).unwrap(), "Private");
}
