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
    version: Option<Stamp>,
}

impl Prompt {
    /// An unpublished lens has no source file to read or overwrite.
    pub fn new_lens(name: &str, description: &str) -> Res<Self> {
        safe_name(name)?;
        let description = serde_json::to_string(description).map_err(|_| FORMAT)?;
        Ok(Self {
            kind: Kind::Lens,
            name: name.into(),
            text: format!("---\ndescription: {description}\n---\n"),
            source: String::new(),
            version: None,
        })
    }

    pub fn is_new(&self) -> bool {
        self.version.is_none()
    }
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

fn variable_error(document: &[u8], at: usize, token: &str) -> String {
    let line = 1 + document[..at].iter().filter(|&&b| b == b'\n').count();
    format!("Строка {line}. Недопустимая подстановка {token}. {VARIABLES}")
}

fn unknown_variable(stderr: &str, path: &Path, document: &[u8]) -> Option<String> {
    let tail = stderr
        .strip_prefix("error: load prompts: ")?
        .strip_prefix(path.to_str()?)?
        .strip_prefix(": unknown variable {{")?;
    let (name, _) = tail.split_once("}}, vocabulary is ")?;
    if name.len() > 32
        || !name.as_bytes().first()?.is_ascii_uppercase()
        || !name
            .bytes()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == b'_')
    {
        return None;
    }
    let token = format!("{{{{{name}}}}}");
    let mut body = document;
    if body.starts_with(b"---\n") || body.starts_with(b"---\r\n") {
        header(&mut body).ok()?;
    }
    let at = body
        .windows(token.len())
        .position(|w| w == token.as_bytes())?;
    Some(variable_error(
        document,
        document.len() - body.len() + at,
        &token,
    ))
}

pub(super) fn cli_error(stderr: &[u8], document: Option<(&Path, &[u8])>) -> String {
    let message = String::from_utf8_lossy(stderr);
    if let Some((path, document)) = document
        && let Some(error) = unknown_variable(&message, path, document)
    {
        return error;
    }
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
        .into()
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

fn validate_body(document: &str, body: &str) -> Res<()> {
    if body.trim().is_empty() {
        return Err("Введите текст инструкции.".into());
    }
    // RevMux checks token syntax and vocabulary. These two tokens only resolve in later stages.
    if let Some((at, token)) = ["{{FINDINGS}}", "{{SOURCES}}"]
        .into_iter()
        .filter_map(|token| body.find(token).map(|at| (at, token)))
        .min()
    {
        return Err(variable_error(
            document.as_bytes(),
            document.len() - body.len() + at,
            token,
        ));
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
            version: Some(version),
        })
    }

    /// Read only the lens header when drawing its catalog entry.
    pub fn lens_description(&self, name: &str) -> Res<String> {
        let (_, _, file) = self.prompt_file(Kind::Lens, name)?;
        let mut reader = BufReader::new(file);
        let first = reader.fill_buf().map_err(|_| IO)?;
        if !first.starts_with(b"---\n") && !first.starts_with(b"---\r\n") {
            return Ok(String::new());
        }
        let mut fields = yaml(&header(&mut reader)?)?;
        fields.apply_merge().map_err(|_| FORMAT)?;
        Ok(fields["description"].as_str().unwrap_or_default().into())
    }

    pub fn validate_prompt(&self, original: &Prompt, name: &str, text: &str) -> Res<()> {
        self.check_prompt(original, name, text).map(|_| ())
    }

    pub fn check_new_name(&self, kind: Kind, name: &str) -> Res<()> {
        safe_name(name)?;
        let exists = match kind {
            Kind::Profile => self.documents.keys().any(|s| s.eq_ignore_ascii_case(name)),
            Kind::Lens => self.lenses.iter().any(|s| s.eq_ignore_ascii_case(name)),
        };
        if exists {
            return Err("Документ с таким именем уже существует.".into());
        }
        Ok(())
    }

    fn check_prompt(&self, original: &Prompt, name: &str, text: &str) -> Res<Inputs> {
        if original.is_new() || name != original.name {
            self.check_new_name(original.kind, name)?;
        } else {
            safe_name(name)?;
        }
        let (h, body) = metadata(original.kind, text)?;
        validate_body(text, body)?;
        let rel = original.kind.relative(name);
        let (config, inputs) = self.staged_config(Some((&rel, text.as_bytes())), None, None)?;
        if original.kind == Kind::Profile {
            let profile = items(&config["profiles"])?
                .iter()
                .find(|p| p["name"] == name)
                .ok_or(CHANGED)?;
            self.validate(&effective(profile, &h, &original.source)?)?;
        } else if !items(&config["lenses"])?.iter().any(|l| l["name"] == name) {
            return Err(CHANGED.into());
        }
        Ok(inputs)
    }

    /// Если переименование в .bak не удалось, новая версия уже записана.
    /// Проверьте указанный временный файл с прежней версией. После ошибки
    /// резервирования или отката перечитайте документ перед новой правкой.
    pub fn save_prompt(&self, original: &Prompt, name: &str, text: &str) -> Res<()> {
        let inputs = self.check_prompt(original, name, text)?;
        let dest = self
            .target
            .roots()
            .last()
            .ok_or(IO)?
            .join(original.kind.relative(name));
        let Some(version) = &original.version else {
            return storage::publish(&dest, text.as_bytes(), None, None, None, || {
                self.unchanged(&inputs)
            });
        };
        let (path, source, mut file) = self.prompt_file(original.kind, &original.name)?;
        if &stamp(&file)? != version || source != original.source {
            return Err(CHANGED.into());
        }
        let mut old = Vec::new();
        if path == dest {
            file.read_to_end(&mut old).map_err(|_| IO)?;
            if &stamp(&file)? != version {
                return Err(CHANGED.into());
            }
        }
        let mut changes = vec![storage::Change {
            expected: (path == dest).then_some(old),
            path: dest,
            data: text.as_bytes().to_vec(),
            source: Some(file),
            guard: Some((path, version.clone())),
        }];
        if original.kind == Kind::Profile {
            self.prompt_aliases(&original.name, name, text, &mut changes)?;
        }
        storage::publish_all(&changes, || self.unchanged(&inputs))
    }
}
