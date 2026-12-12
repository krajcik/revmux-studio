//! Read and save complete Markdown documents in the selected RevMux layer.
use super::*;
use std::fs::File;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Profile,
    Lens,
}

impl Kind {
    pub(super) fn relative(self, name: &str) -> PathBuf {
        let dir = match self {
            Self::Profile => "prompts/profiles",
            Self::Lens => "lenses",
        };
        Path::new(dir).join(format!("{name}.md"))
    }
}

#[derive(Clone, Debug)]
pub struct Prompt {
    pub kind: Kind,
    pub name: String,
    pub text: String,
    pub source: String,
    version: Stamp,
}

pub(super) fn resolve(
    roots: &[PathBuf],
    builtin: &Path,
    relative: &Path,
) -> Res<(PathBuf, &'static str, File)> {
    for (root, source) in roots
        .iter()
        .map(PathBuf::as_path)
        .zip(["user", "project"])
        .rev()
        .chain([(builtin, "builtin")])
    {
        let path = root.join(relative);
        if let Some(file) = storage::prompt(&path)? {
            return Ok((path, source, file));
        }
    }
    Err(CHANGED.into())
}

// CLI diagnostics can contain absolute paths and arbitrary text from the document.
const VARIABLES: &str =
    "Допустимые подстановки: {{SCOPE}}, {{GOAL}}, {{PROFILE}}, {{CONTEXT}}, {{WORKDIR}}.";

pub(super) fn cli_error(stderr: &[u8]) -> &'static str {
    let message = String::from_utf8_lossy(stderr);
    // Go quotes user-supplied operands. A value can itself contain a diagnostics label.
    let mut quoted = false;
    let mut escaped = false;
    let detail: String = message
        .chars()
        .filter(|&c| {
            if escaped {
                escaped = false;
            } else if quoted && c == '\\' {
                escaped = true;
            } else if c == '"' {
                quoted = !quoted;
            } else {
                return !quoted;
            }
            false
        })
        .collect();
    let diagnostics = [
        ("unknown variable", VARIABLES),
        (
            "unknown executor",
            "Поле model содержит неизвестного исполнителя.",
        ),
        (
            "unknown effort",
            "Поле model содержит неизвестный уровень усилия.",
        ),
        (
            "invalid color",
            "Поле color должно содержать цвет ANSI-16 или #RRGGBB.",
        ),
        (
            "no model after the slash",
            "После / укажите модель или удалите /.",
        ),
        (
            "contains a path separator",
            "Имя роли не должно содержать разделители пути.",
        ),
        (
            "starts with a dot",
            "Имя роли не должно начинаться с точки.",
        ),
        ("unknown lens", "Роль ссылается на неизвестную линзу."),
        ("duplicate agent name", "Имена ролей должны различаться."),
        ("roster is empty", "Нужна хотя бы одна роль в поле agents."),
        ("entry has no name", "Для каждой роли задайте поле name."),
        ("no lenses", "Для каждой роли выберите хотя бы одну линзу."),
        (
            "parse front matter",
            "RevMux отклонил формат полей заголовка YAML.",
        ),
    ];
    detail
        .rsplit(": ")
        .find_map(|part| {
            diagnostics
                .iter()
                .find(|(label, _)| part.trim().starts_with(label) || part.trim().ends_with(label))
                .map(|(_, text)| *text)
        })
        .unwrap_or("RevMux отклонил настройки.")
}

fn keys(value: &Y, allowed: &[&str], section: &str) -> Res<()> {
    let map = value
        .as_mapping()
        .ok_or_else(|| format!("В {section} нужен список полей YAML."))?;
    if map
        .keys()
        .any(|k| !k.as_str().is_some_and(|s| allowed.contains(&s)))
    {
        return Err(format!(
            "Неизвестное поле в {section}. Допустимые поля: {}.",
            allowed.join(", ")
        ));
    }
    Ok(())
}

fn metadata(kind: Kind, text: &str) -> Res<(Y, &str)> {
    let mut body = text.as_bytes();
    if !text.starts_with("---\n") && !text.starts_with("---\r\n") {
        return if kind == Kind::Lens {
            Ok((Y::Null, text))
        } else {
            Err("Начните профиль с заголовка YAML между строками ---.".into())
        };
    }
    let bytes = header(&mut body).map_err(
        |_| "Закройте заголовок YAML строкой ---. Максимальный размер заголовка — 1 МиБ.",
    )?;
    let mut h = yaml(&bytes).map_err(|_| "Проверьте синтаксис заголовка YAML.")?;
    h.apply_merge()
        .map_err(|_| "Проверьте ссылки в заголовке YAML.")?;
    match kind {
        Kind::Lens if !h.is_null() => keys(&h, &["description"], "заголовке линзы")?,
        Kind::Profile => {
            keys(
                &h,
                &["description", "model", "agents", "stages"],
                "заголовке профиля",
            )?;
            if !h["stages"].is_null() {
                keys(&h["stages"], &["synthesis", "verify"], "поле stages")?;
            }
            let roles = h["agents"]
                .as_sequence()
                .filter(|a| !a.is_empty())
                .ok_or("Поле agents должно содержать список ролей.")?;
            for (index, role) in roles.iter().enumerate() {
                keys(
                    role,
                    &["name", "model", "lenses", "color"],
                    &format!("роли №{}", index + 1),
                )?;
            }
        }
        Kind::Lens => {}
    }
    Ok((h, &text[text.len() - body.len()..]))
}

fn validate_body(body: &str) -> Res<()> {
    if body.trim().is_empty() {
        return Err("Введите текст инструкции.".into());
    }
    // RevMux checks token syntax and vocabulary. These two tokens only resolve in later stages.
    if body.contains("{{FINDINGS}}") || body.contains("{{SOURCES}}") {
        return Err(VARIABLES.into());
    }
    Ok(())
}

impl Catalog {
    fn prompt_file(&self, kind: Kind, name: &str) -> Res<(PathBuf, &'static str, File)> {
        safe_name(name)?;
        let known = match kind {
            Kind::Profile => self.documents.contains_key(name),
            Kind::Lens => self.lenses.iter().any(|s| s == name),
        };
        if !known {
            return Err("Документ отсутствует в каталоге.".into());
        }
        resolve(
            &self.target.roots(),
            &self.templates.path().join("built"),
            &kind.relative(name),
        )
    }

    pub fn prompt(&self, kind: Kind, name: &str) -> Res<Prompt> {
        let (_, source, mut file) = self.prompt_file(kind, name)?;
        let version = stamp(&file)?;
        let mut text = String::new();
        file.read_to_string(&mut text)
            .map_err(|_| "Не удалось прочитать документ как текст UTF-8.")?;
        if version != stamp(&file)? {
            return Err(CHANGED.into());
        }
        Ok(Prompt {
            kind,
            name: name.into(),
            text,
            source: source.into(),
            version,
        })
    }

    pub fn validate_prompt(&self, original: &Prompt, name: &str, text: &str) -> Res<()> {
        safe_name(name)?;
        let exists = match original.kind {
            Kind::Profile => self.documents.keys().any(|s| s.eq_ignore_ascii_case(name)),
            Kind::Lens => self.lenses.iter().any(|s| s.eq_ignore_ascii_case(name)),
        };
        if name != original.name && exists {
            return Err("Документ с таким именем уже существует.".into());
        }
        let (h, body) = metadata(original.kind, text)?;
        validate_body(body)?;
        let rel = original.kind.relative(name);
        let config = self.staged_config(Some((&rel, text.as_bytes())), None, None)?;
        if original.kind == Kind::Profile {
            let profile = items(&config["profiles"])?
                .iter()
                .find(|p| p["name"] == name)
                .ok_or(CHANGED)?;
            self.validate(&effective(profile, &h, &original.source)?)?;
        } else if !items(&config["lenses"])?.iter().any(|l| l["name"] == name) {
            return Err(CHANGED.into());
        }
        Ok(())
    }

    pub fn save_prompt(&self, original: &Prompt, name: &str, text: &str) -> Res<()> {
        self.validate_prompt(original, name, text)?;
        self.unchanged()?;
        let (path, source, mut file) = self.prompt_file(original.kind, &original.name)?;
        if stamp(&file)? != original.version || source != original.source {
            return Err(CHANGED.into());
        }
        let dest = self
            .target
            .roots()
            .last()
            .ok_or(IO)?
            .join(original.kind.relative(name));
        let mut old = Vec::new();
        if path == dest {
            file.read_to_end(&mut old).map_err(|_| IO)?;
            if stamp(&file)? != original.version {
                return Err(CHANGED.into());
            }
        }
        storage::publish(
            &dest,
            text.as_bytes(),
            (path == dest).then_some(old.as_slice()),
            Some(&file),
            Some((&path, &original.version)),
        )
    }
}
