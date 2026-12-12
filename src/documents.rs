use crate::{Action, Delegate, ui::*};
use objc2_app_kit::*;
use objc2_foundation::{MainThreadMarker, NSRange, NSString, ns_string};
use revmux_mac::profiles::{Catalog, Kind, Prompt, Target};
use std::thread::{self, JoinHandle};

mod library;

#[derive(Clone, Copy, Eq, PartialEq)]
enum Screen {
    Texts,
    Library,
    ReloadLibrary,
    Lens,
}

#[derive(Clone, Copy)]
pub enum Cmd {
    NewLens,
    ReloadLenses,
    EditLens(usize),
    CopyLens(usize),
    Assign(usize),
    Library,
    Kind(usize),
    Select(usize),
    Copy,
    Validate,
    Save,
    Help,
    Field(usize),
    Insert,
}

enum ResultView {
    Opened(Prompt),
    CopyDraft(Prompt, String),
    Descriptions(Vec<String>),
    Valid,
    Saved(Box<(Catalog, Prompt)>),
    NeedReload(String, String),
    Reloaded(Box<Catalog>),
}
type Job = JoinHandle<Result<ResultView, String>>;

pub struct Documents {
    screen: Screen,
    descriptions: Vec<String>,
    catalog: Catalog,
    target: Target,
    doc: Option<Prompt>,
    kind: Kind,
    name: String,
    writing: bool,
    view: TextArea,
    job: Option<Job>,
    status: Option<Id<NSTextField>>,
    message: String,
    error: bool,
    field: Option<usize>,
    pub changed: bool,
}

const GENERAL: &[(&str, &str)] = &[
    (
        "{{SCOPE}}",
        "Путь к файлу, который задаёт область проверки.",
    ),
    ("{{GOAL}}", "Путь к файлу с целью и критериями проверки."),
    ("{{PROFILE}}", "Путь к правилам проекта для этого ревью."),
    ("{{CONTEXT}}", "Путь к папке с дополнительными материалами."),
    ("{{WORKDIR}}", "Рабочая папка, в которой проходит ревью."),
    (
        "description",
        "Краткое описание назначения. Хранится в заголовке YAML.",
    ),
];
const PROFILE: &[(&str, &str)] = &[
    (
        "model",
        "Базовое назначение в формате исполнитель/модель:усилие.",
    ),
    (
        "agents",
        "Список участников. Для каждого нужны имя (name) и линзы (lenses).",
    ),
    (
        "stages",
        "Отдельные назначения для синтеза (synthesis) и проверки (verify).",
    ),
    (
        "agents.name",
        "Уникальное имя участника. Отображается в журнале и отчёте.",
    ),
    (
        "agents.lenses",
        "Список направлений проверки. Имена должны быть в каталоге линз.",
    ),
    (
        "agents.model",
        "Модель одного участника. Без этого поля действует назначение профиля.",
    ),
    (
        "agents.color",
        "Цвет участника в терминале RevMux. Например, cyan.",
    ),
    (
        "stages.synthesis",
        "Модель, которая объединяет находки участников.",
    ),
    (
        "stages.verify",
        "Модель, которая проверяет каждое замечание.",
    ),
];

fn fields(kind: Kind) -> Vec<(&'static str, &'static str)> {
    let mut choices = GENERAL.to_vec();
    if kind == Kind::Profile {
        choices.extend_from_slice(PROFILE);
    }
    choices
}

fn front(text: &str) -> Option<&str> {
    let (first, after) = text.split_once('\n')?;
    if first.trim_end_matches('\r') != "---" {
        return None;
    }
    let mut end = 0;
    for line in after.split_inclusive('\n') {
        if line.trim_end() == "---" {
            return Some(&after[..end]);
        }
        end += line.len();
    }
    None
}

// Byte offset of a top-level key. The editor never reformats an entire header to add a child.
fn key_offset(text: &str, key: &str) -> Option<usize> {
    let yaml = front(text)?;
    let mut offset = text.find('\n')? + 1;
    for line in yaml.split_inclusive('\n') {
        if line.starts_with(&format!("{key}:")) {
            return Some(offset);
        }
        offset += line.len();
    }
    None
}

fn nested<'a>(
    yaml: &'a mut serde_yaml_ng::Value,
    parent: &str,
) -> Option<&'a mut serde_yaml_ng::Mapping> {
    let obj = yaml.get_mut(parent)?;
    if parent == "agents" {
        obj.as_sequence_mut()?.first_mut()?.as_mapping_mut()
    } else {
        obj.as_mapping_mut()
    }
}

fn locate(text: &str, key: &str) -> Option<NSRange> {
    let (parent, sub) = key.split_once('.').unwrap_or((key, ""));
    let start = key_offset(text, parent)?;
    let (pos, len) = if sub.is_empty() {
        (start, parent.len())
    } else {
        let mut yaml = serde_yaml_ng::from_str(front(text)?).ok()?;
        if !nested(&mut yaml, parent)?.contains_key(sub) {
            return None;
        }
        let stop = text.find('\n')? + 1 + front(text)?.len();
        let pos = text[start..stop].find(&format!("{sub}:"))? + start;
        (pos, sub.len())
    };
    Some(NSRange::new(text[..pos].encode_utf16().count(), len))
}

fn child_edit(
    text: &str,
    parent: &str,
    key: &str,
    value: &str,
    nl: &str,
) -> Option<(NSRange, String)> {
    let start = key_offset(text, parent)? + parent.len() + 1;
    let mut rest = text[start..].trim_start();
    if parent == "agents" {
        rest = rest.strip_prefix(['[', '-'])?.trim_start();
    }
    let pos = text.len() - rest.len();
    let (byte, patch) = if let Some(tail) = rest.strip_prefix('{') {
        let sep = if tail.trim_start().starts_with('}') {
            ""
        } else {
            ", "
        };
        (pos + 1, format!("{key}: {value}{sep}"))
    } else {
        let indent = pos - text[..pos].rfind('\n')? - 1;
        (pos, format!("{key}: {value}{nl}{}", " ".repeat(indent)))
    };
    // Verify that the edit adds exactly the requested key even in inline YAML.
    let mut expected = serde_yaml_ng::from_str(front(text)?).ok()?;
    let map = nested(&mut expected, parent)?;
    if map.contains_key(key) {
        return None;
    }
    map.insert(key.into(), serde_yaml_ng::from_str(value).ok()?);
    let mut next = text.to_owned();
    next.insert_str(byte, &patch);
    if serde_yaml_ng::from_str::<serde_yaml_ng::Value>(front(&next)?).ok()? != expected {
        return None;
    }
    Some((NSRange::new(text[..byte].encode_utf16().count(), 0), patch))
}

fn insertion(text: &str, key: &str, base: &str, lens: &str, caret: usize) -> (NSRange, String) {
    let nl = if text.starts_with("---\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let header = text.starts_with(&format!("---{nl}"));
    if key.starts_with("{{") {
        let body = front(text)
            .map(|yaml| {
                let mark = 3 + nl.len() + yaml.len();
                let closing = text[mark..]
                    .split_inclusive('\n')
                    .next()
                    .unwrap_or_default();
                text[..mark + closing.len()].encode_utf16().count()
            })
            .unwrap_or(0);
        let end = text.encode_utf16().count();
        return (
            NSRange::new(
                if caret < body || caret > end {
                    end
                } else {
                    caret
                },
                0,
            ),
            key.into(),
        );
    }
    if let Some(existing) = locate(text, key) {
        return (existing, String::new());
    }
    let spec = serde_json::to_string(base).unwrap_or_default();
    if let Some((parent, child)) = key.split_once('.')
        && key_offset(text, parent).is_some()
    {
        let value = match child {
            "color" => "cyan".into(),
            "name" => "reviewer".into(),
            "lenses" => format!("[{}]", serde_json::to_string(lens).unwrap_or_default()),
            _ => spec.clone(),
        };
        return child_edit(text, parent, child, &value, nl)
            .unwrap_or((NSRange::new(0, 0), String::new()));
    }
    let field = match key.split('.').next() {
        Some("model") => format!("model: {spec}"),
        Some("agents") => {
            let optional = match key {
                "agents.model" => format!("{nl}    model: {spec}"),
                "agents.color" => format!("{nl}    color: cyan"),
                _ => String::new(),
            };
            format!(
                "agents:{nl}  - name: reviewer{nl}    lenses: [{}]{optional}",
                serde_json::to_string(lens).unwrap_or_default()
            )
        }
        Some("stages") => format!("stages:{nl}  synthesis: {spec}{nl}  verify: {spec}"),
        _ => "description: \"\"".into(),
    };
    if header {
        (NSRange::new(3 + nl.len(), 0), format!("{field}{nl}"))
    } else {
        (NSRange::new(0, 0), format!("---{nl}{field}{nl}---{nl}"))
    }
}

impl Documents {
    pub fn new(
        mtm: MainThreadMarker,
        catalog: Catalog,
        target: Target,
        profile: &str,
    ) -> Result<Self, String> {
        let mut docs = Self::lenses(mtm, catalog, target)?;
        let request = docs.catalog.clone();
        let name = profile.to_owned();
        docs.job = Some(thread::spawn(move || {
            request.prompt(Kind::Profile, &name).map(ResultView::Opened)
        }));
        docs.screen = Screen::Texts;
        docs.kind = Kind::Profile;
        docs.name = profile.into();
        docs.message = "Загружаю профиль…".into();
        Ok(docs)
    }

    pub fn lenses(mtm: MainThreadMarker, catalog: Catalog, target: Target) -> Result<Self, String> {
        let view = TextArea::new(mtm, true, "Текст инструкции и заголовок YAML");
        view.view.setEditable(false);
        Ok(Self {
            screen: Screen::Library,
            descriptions: Vec::new(),
            catalog,
            target,
            doc: None,
            kind: Kind::Lens,
            name: String::new(),
            writing: false,
            view,
            job: None,
            message: String::new(),
            status: None,
            error: false,
            field: None,
            changed: false,
        })
    }

    fn dirty(&self) -> bool {
        self.doc.as_ref().is_some_and(|doc| {
            doc.is_new() || doc.name != self.name || doc.text != self.view.view.string().to_string()
        })
    }

    pub fn edited(&mut self) {
        if self.job.is_some() {
            return;
        }
        self.message = if self.dirty() {
            "Не сохранено".into()
        } else {
            String::new()
        };
        self.error = false;
        if let Some(label) = &self.status {
            label.setStringValue(&NSString::from_str(&self.message));
            label.setToolTip(None);
            label.setTextColor(Some(&NSColor::secondaryLabelColor()));
        }
    }

    pub fn can_leave(&self, mtm: MainThreadMarker) -> bool {
        if self.writing {
            alert(mtm, "Идёт запись", "Дождитесь результата сохранения.").runModal();
            return false;
        }
        if !self.dirty() {
            return true;
        }
        let a = alert(
            mtm,
            "Текст изменён",
            "При выходе несохранённые изменения будут потеряны.",
        );
        a.addButtonWithTitle(ns_string!("Остаться"));
        a.addButtonWithTitle(ns_string!("Не сохранять"));
        a.runModal() == NSAlertSecondButtonReturn
    }

    fn names(&self, kind: Kind) -> Vec<String> {
        match kind {
            Kind::Lens => self.catalog.lenses.clone(),
            Kind::Profile => self
                .catalog
                .profiles
                .iter()
                .map(|p| p.name.clone())
                .collect(),
        }
    }

    fn select(&mut self, mtm: MainThreadMarker, kind: Kind, index: usize) -> Result<(), String> {
        let names = self.names(kind);
        let name = names.get(index).ok_or("Нет документов этого типа.")?;
        if (self.doc.is_some() && kind == self.kind && *name == self.name) || !self.can_leave(mtm) {
            return Ok(());
        }
        let catalog = self.catalog.clone();
        let name = name.clone();
        let switching = kind != self.kind;
        self.view.view.setEditable(false);
        self.error = false;
        self.message = "Читаю документ…".into();
        self.job = Some(thread::spawn(move || {
            let mut result = catalog.prompt(kind, &name);
            if switching && result.is_err() {
                for next in names.iter().skip(1) {
                    if let Ok(doc) = catalog.prompt(kind, next) {
                        result = Ok(doc);
                        break;
                    }
                }
            }
            result.map(ResultView::Opened)
        }));
        Ok(())
    }

    fn replace(&mut self, mtm: MainThreadMarker, doc: Prompt) {
        self.view = TextArea::new(mtm, true, "Текст инструкции и заголовок YAML");
        self.view.view.setString(&NSString::from_str(&doc.text));
        self.view.view.setSelectedRange(NSRange::new(0, 0));
        self.kind = doc.kind;
        self.name = doc.name.clone();
        self.doc = Some(doc);
        self.field = None;
        self.error = false;
    }

    pub fn finish(&mut self, mtm: MainThreadMarker) -> bool {
        if !self.job.as_ref().is_some_and(JoinHandle::is_finished) {
            return false;
        }
        let result = self
            .job
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| Err("Ошибка проверки документа.".into()));
        self.writing = false;
        self.view.view.setEditable(self.doc.is_some());
        self.error = result.is_err();
        self.message = match result {
            Ok(ResultView::Descriptions(descriptions)) => {
                self.descriptions = descriptions;
                return true;
            }
            Ok(ResultView::CopyDraft(doc, name)) => {
                self.replace(mtm, doc);
                self.screen = Screen::Lens;
                self.name = name;
                "Черновик копии. Проверьте текст и нажмите «Сохранить».".into()
            }
            Ok(ResultView::Opened(doc)) => {
                if self.screen == Screen::Library {
                    self.screen = Screen::Lens;
                }
                self.replace(mtm, doc);
                String::new()
            }
            Ok(ResultView::Reloaded(catalog)) => {
                self.catalog = *catalog;
                self.descriptions.clear();
                self.screen = Screen::Library;
                "Каталог линз обновлён.".into()
            }
            Ok(ResultView::NeedReload(name, error)) => {
                self.changed = true;
                self.doc = None;
                self.error = true;
                self.view.view.setEditable(false);
                if self.screen == Screen::Lens {
                    self.screen = Screen::ReloadLibrary;
                    self.name = name;
                    format!("Файл записан. Обновите каталог линз. {error}")
                } else {
                    format!("Файл записан. Вернитесь в настройки для обновления. {error}")
                }
            }
            Ok(ResultView::Saved(result)) => {
                let (catalog, saved) = *result;
                self.catalog = catalog;
                self.replace(mtm, saved);
                self.changed = true;
                if self.screen == Screen::Lens {
                    self.screen = Screen::Library;
                    self.doc = None;
                    self.descriptions.clear();
                }
                format!("Сохранено и проверено в RevMux · {}", self.name)
            }
            Ok(ResultView::Valid) => "RevMux принял документ. Файл не изменён.".into(),
            Err(e) => e,
        };
        true
    }

    pub fn act(&mut self, mtm: MainThreadMarker, cmd: Cmd) -> Result<(), String> {
        if self.job.is_some() {
            return Ok(());
        }
        match cmd {
            Cmd::ReloadLenses => {
                let target = self.target.clone();
                self.message = "Обновляю каталог линз…".into();
                self.error = false;
                self.job = Some(thread::spawn(move || {
                    target.load().map(|c| ResultView::Reloaded(Box::new(c)))
                }));
            }
            Cmd::NewLens => self.new_lens(mtm)?,
            Cmd::EditLens(i) | Cmd::CopyLens(i) => {
                self.open_lens(mtm, i, matches!(cmd, Cmd::CopyLens(_)))?
            }
            Cmd::Assign(_index) => {}
            Cmd::Library => {
                self.back(mtm);
            }
            Cmd::Kind(i) => self.select(mtm, if i == 0 { Kind::Profile } else { Kind::Lens }, 0)?,
            Cmd::Select(i) => self.select(mtm, self.kind, i)?,
            Cmd::Help => self.field = if self.field.is_none() { Some(0) } else { None },
            Cmd::Field(i) => {
                if i < fields(self.kind).len() {
                    self.field = Some(i);
                }
            }
            Cmd::Insert => {
                let choices = fields(self.kind);
                let (key, _) = choices
                    .get(self.field.unwrap_or(0))
                    .ok_or("Выберите поле.")?;
                let value = self.view.view.string().to_string();
                let base = self
                    .catalog
                    .profiles
                    .iter()
                    .find(|p| p.name == self.name)
                    .or_else(|| self.catalog.profiles.first())
                    .ok_or("Нет профиля.")?;
                let r = &base.runner;
                let mut spec = r.executor.clone();
                if !r.model.is_empty() {
                    spec.push('/');
                    spec.push_str(&r.model);
                }
                if !r.effort.is_empty() {
                    spec.push(':');
                    spec.push_str(&r.effort);
                }
                let lens = self
                    .catalog
                    .lenses
                    .first()
                    .map(String::as_str)
                    .unwrap_or("bugs");
                let (range, insert) = insertion(
                    &value,
                    key,
                    &spec,
                    lens,
                    self.view.view.selectedRange().location,
                );
                if range.length == 0 && insert.is_empty() {
                    return Err(
                        "Не удалось безопасно вставить поле. Проверьте структуру заголовка YAML."
                            .into(),
                    );
                }
                self.view.view.setSelectedRange(range);
                if !insert.is_empty() {
                    let edit = NSString::from_str(&insert);
                    let v = &self.view.view;
                    if v.shouldChangeTextInRange_replacementString(range, Some(&edit)) {
                        v.replaceCharactersInRange_withString(range, &edit);
                        v.didChangeText();
                        v.setSelectedRange(NSRange::new(range.location + edit.length(), 0));
                    }
                }
                self.view
                    .view
                    .scrollRangeToVisible(self.view.view.selectedRange());
                self.edited();
            }
            Cmd::Copy | Cmd::Save | Cmd::Validate => {
                if self.doc.is_none() {
                    return Ok(());
                }
                let mut name = self.name.clone();
                if matches!(cmd, Cmd::Copy) {
                    let Some(copy) =
                        library::copy_name(mtm, &name, "В копию войдут текущие правки.", "Создать")
                    else {
                        return Ok(());
                    };
                    name = copy;
                    self.catalog.check_new_name(self.kind, &name)?;
                }
                let text = self.view.view.string().to_string();
                if matches!(cmd, Cmd::Save) && !self.dirty() {
                    self.message = "Изменений нет".into();
                    self.error = false;
                    return Ok(());
                }
                let original = self.doc.clone().ok_or("Сначала откройте документ.")?;
                self.view.view.setEditable(false);
                self.writing = !matches!(cmd, Cmd::Validate);
                let catalog = self.catalog.clone();
                let target = self.target.clone();
                self.message = "Проверяю документ…".into();
                self.error = false;
                self.job = Some(thread::spawn(move || {
                    if matches!(cmd, Cmd::Validate) {
                        catalog.validate_prompt(&original, &name, &text)?;
                        return Ok(ResultView::Valid);
                    }
                    catalog.save_prompt(&original, &name, &text)?;
                    let after = target.load().and_then(|catalog| {
                        let saved = catalog.prompt(original.kind, &name)?;
                        if saved.text != text {
                            return Err("Документ ещё раз изменился после записи.".into());
                        }
                        Ok((catalog, saved))
                    });
                    Ok(match after {
                        Ok(pair) => ResultView::Saved(Box::new(pair)),
                        Err(error) => ResultView::NeedReload(name, error),
                    })
                }));
            }
        }
        Ok(())
    }
}

impl Documents {
    pub fn draw(&mut self, root: &NSView, d: &Delegate, w: f64, h: f64) -> Id<NSView> {
        if matches!(self.screen, Screen::Library | Screen::ReloadLibrary) {
            return self.draw_library(root, d, w, h);
        }
        let idle = self.job.is_none();
        let enabled = idle && self.doc.is_some();
        if self.screen == Screen::Lens {
            let back = d.button(
                root,
                rect(17., 14., 112., 30.),
                "‹ Линзы",
                Action::Document(Cmd::Library),
            );
            back.setToolTip(Some(ns_string!("Вернуться к списку линз")));
            back.setEnabled(idle);
            text(root, rect(140., 20., w - 345., 24.), &self.name, 16., true);
        } else {
            d.back(root, "Настройки");
            let kind = popup(
                root,
                rect(132., 14., 112., 30.),
                &["Профиль".into(), "Линза".into()],
                if self.kind == Kind::Profile {
                    "Профиль"
                } else {
                    "Линза"
                },
                "Тип документа",
            );
            d.bind(&kind, Action::Document(Cmd::Kind(0)));
            let names = self.names(self.kind);
            let select = popup(
                root,
                rect(253., 14., w - 454., 30.),
                &names,
                &self.name,
                "Открыть документ",
            );
            d.bind(&select, Action::Document(Cmd::Select(0)));
            kind.setEnabled(idle);
            select.setEnabled(idle);
        }
        d.icon(
            root,
            rect(w - 192., 14., 37., 31.),
            "doc.on.doc",
            "Сохранить текст под новым именем",
            Action::Document(Cmd::Copy),
        )
        .setEnabled(enabled);
        let save = d.button(
            root,
            rect(w - 145., 13., 122., 32.),
            "Сохранить",
            Action::Document(Cmd::Save),
        );
        save.setEnabled(enabled);
        save.setToolTip(Some(ns_string!(
            "Проверить текст в RevMux, затем записать файл · ⌘S"
        )));
        let layer = match self.doc.as_ref().map(|p| p.source.as_str()).unwrap_or("") {
            "" if self.doc.as_ref().is_some_and(Prompt::is_new) => "Новая линза",
            "" => "Документ",
            "builtin" => "Встроенный",
            "project" => "Проект",
            _ => "Личный",
        };
        let path = self
            .target
            .project
            .as_ref()
            .map(|p| p.join(".revmux"))
            .unwrap_or_else(|| self.target.config_dir.clone());
        let sub = if self.kind == Kind::Profile {
            "prompts/profiles"
        } else {
            "lenses"
        };
        let full = path.join(sub).join(format!("{}.md", self.name));
        let dest = if self.target.project.is_some() {
            "в проект"
        } else {
            "в личные настройки"
        };
        hint(
            root,
            rect(24., 60., w - 257., 19.),
            &format!("{layer} · Запись {dest}"),
        )
        .setToolTip(Some(&NSString::from_str(&full.to_string_lossy())));
        let b = d.button(
            root,
            rect(w - 224., 51., 201., 31.),
            if self.field.is_some() {
                "Скрыть подсказки"
            } else {
                "Поля и переменные…"
            },
            Action::Document(Cmd::Help),
        );
        b.setToolTip(Some(ns_string!(
            "Что можно добавить в заголовок YAML и текст инструкции"
        )));
        b.setEnabled(enabled);
        let mut top = 91.;
        if let Some(i) = self.field {
            let hints = fields(self.kind);
            let (key, explain) = hints[i];
            let list = hints
                .iter()
                .map(|(name, _)| name.to_string())
                .collect::<Vec<_>>();
            let chooser = popup(
                root,
                rect(22., top, 219., 28.),
                &list,
                key,
                "Поля заголовка и подстановки",
            );
            d.bind(&chooser, Action::Document(Cmd::Field(0)));
            chooser.setEnabled(enabled);
            let known = locate(&self.view.view.string().to_string(), key).is_some();
            let insert = d.button(
                root,
                rect(250., top - 1., 145., 30.),
                if known {
                    "Перейти к полю"
                } else {
                    "Вставить"
                },
                Action::Document(Cmd::Insert),
            );
            insert.setToolTip(Some(&NSString::from_str(explain)));
            insert.setEnabled(enabled);
            let detail = if key.starts_with("agents.") {
                format!("Первая роль · {explain}")
            } else {
                explain.into()
            };
            hint(root, rect(25., top + 35., w - 50., 20.), &detail);
            top += 62.;
        }
        self.view
            .mount(root, rect(22., top, w - 44., h - top - 66.));
        let label = hint(root, rect(24., h - 53., w - 182., 47.), &self.message);
        label.setUsesSingleLineMode(false);
        label.setLineBreakMode(NSLineBreakMode::ByWordWrapping);
        label.setMaximumNumberOfLines(3);
        label.setSelectable(true);
        if self.error {
            label.setTextColor(Some(&NSColor::systemRedColor()));
        }
        self.status = Some(label);
        self.view
            .view
            .setDelegate(Some(objc2::runtime::ProtocolObject::from_ref(d)));
        let check = d.button(
            root,
            rect(w - 145., h - 50., 122., 31.),
            "Проверить",
            Action::Document(Cmd::Validate),
        );
        check.setEnabled(enabled);
        check.setToolTip(Some(ns_string!(
            "Проверить поля, переменные и настройки на копии без записи"
        )));
        self.view.scroll.clone().into_super()
    }

    pub fn focus(&self) {
        if let Some(window) = self.view.view.window() {
            window.makeFirstResponder(Some(&self.view.view));
        }
        self.view
            .view
            .scrollRangeToVisible(self.view.view.selectedRange());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_fields_preserve_yaml_and_mixed_newlines() {
        for (header, key) in [
            ("stages: {synthesis: codex}", "stages.verify"),
            ("stages:\n  synthesis: codex", "stages.verify"),
            (
                "agents: [{name: первый, lenses: [bugs]}, {name: second, color: cyan}]",
                "agents.color",
            ),
            ("agents:\n- name: первый\n  lenses: [bugs]", "agents.model"),
        ] {
            let value = format!("---\n{header}\n---\nТекст\r\n");
            assert!(locate(&value, key).is_none());
            let (range, add) = insertion(&value, key, "codex", "bugs", 0);
            assert!(!add.is_empty(), "{key}");
            let mut bytes = value.encode_utf16().collect::<Vec<_>>();
            bytes.splice(range.location..range.location, add.encode_utf16());
            let updated = String::from_utf16(&bytes).unwrap();
            assert!(locate(&updated, key).is_some());
            assert_eq!(updated.matches("---").count(), 2);
            assert!(updated.ends_with("Текст\r\n"));
        }
        let (pos, add) = insertion(
            "---\nagents: []\n---\nТекст\r\n",
            "model",
            "codex",
            "bugs",
            0,
        );
        assert_eq!(pos.location, 4);
        assert_eq!(add, "model: \"codex\"\n");
    }

    #[test]
    fn variable_insertion_uses_actual_closing_line() {
        let sample = "---\r\ndescription: X\r\n---\nHello";
        let start = sample.find("Hello").unwrap();
        let (at, _) = insertion(sample, "{{GOAL}}", "", "", start);
        assert_eq!(at.location, start);
    }

    #[test]
    fn add_fields_without_duplicate_headers() {
        let value = "---\r\ndescription: 🛠 Тест\r\nmodel: agy\r\n---\r\nТекст";
        let (range, s) = insertion(value, "model", "agy", "bugs", 0);
        assert!(s.is_empty());
        assert_eq!(
            range.location,
            "---\r\ndescription: 🛠 Тест\r\n".encode_utf16().count()
        );
        let (where_, body) = insertion(value, "{{GOAL}}", "", "", 0);
        assert_eq!(where_.location, value.encode_utf16().count());
        assert_eq!(body, "{{GOAL}}");
        let (_, yaml) = insertion("Текст", "description", "", "", 0);
        assert_eq!(yaml, "---\ndescription: \"\"\n---\n");
    }
}
