use crate::{Action, Delegate, ui::*};
use objc2_app_kit::*;
use objc2_foundation::{MainThreadMarker, NSRange, NSString, ns_string};
use revmux_mac::profiles::{Catalog, Kind, Prompt, Target};
use std::thread::{self, JoinHandle};

#[derive(Clone, Copy)]
pub enum Cmd {
    Kind(usize),
    Select(usize),
    Copy,
    Validate,
    Save,
    Help,
    Field(usize),
    Insert,
}

type Job = JoinHandle<Result<Option<(Catalog, Prompt)>, String>>;

pub struct Documents {
    catalog: Catalog,
    target: Target,
    doc: Prompt,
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

// AppKit counts text positions in UTF-16, including in Russian text and emoji.
fn locate(text: &str, key: &str) -> Option<NSRange> {
    let mut offset = 0;
    for (line_no, line) in text.split_inclusive('\n').enumerate() {
        if line_no == 0 && line.trim_end() != "---" || line_no > 0 && line.trim_end() == "---" {
            break;
        }
        let parent = key.split('.').next().unwrap_or(key);
        if line.starts_with(&format!("{parent}:")) {
            return Some(NSRange::new(offset, parent.len()));
        }
        offset += line.encode_utf16().count();
    }
    None
}

fn insertion(text: &str, key: &str, base: &str, lens: &str, caret: usize) -> (NSRange, String) {
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    let header = text.starts_with(&format!("---{nl}"));
    if key.starts_with("{{") {
        let body = if header {
            text.split_inclusive('\n')
                .skip(1)
                .take_while(|l| l.trim_end() != "---")
                .map(|l| l.encode_utf16().count())
                .sum::<usize>()
                + 2 * (3 + nl.len())
        } else {
            0
        };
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
    let field = match key.split('.').next() {
        Some("model") => format!("model: {spec}"),
        Some("agents") => format!(
            "agents:{nl}  - name: reviewer{nl}    lenses: [{}]",
            serde_json::to_string(lens).unwrap_or_default()
        ),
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
        let doc = catalog.prompt(Kind::Profile, profile)?;
        let view = TextArea::new(mtm, true, "Текст инструкции и заголовок YAML");
        view.view.setString(&NSString::from_str(&doc.text));
        Ok(Self {
            catalog,
            target,
            doc,
            view,
            job: None,
            message: String::new(),
            status: None,
            error: false,
            field: None,
            changed: false,
        })
    }

    pub fn edited(&mut self) {
        if self.job.is_some() {
            return;
        }
        self.message = if self.view.view.string().to_string() == self.doc.text {
            String::new()
        } else {
            "Не сохранено".into()
        };
        self.error = false;
        if let Some(label) = &self.status {
            label.setStringValue(&NSString::from_str(&self.message));
            label.setToolTip(None);
            label.setTextColor(Some(&NSColor::secondaryLabelColor()));
        }
    }

    pub fn can_leave(&self, mtm: MainThreadMarker) -> bool {
        if self.job.is_some() {
            return false;
        }
        if self.doc.text == self.view.view.string().to_string() {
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
        if kind == self.doc.kind && *name == self.doc.name || !self.can_leave(mtm) {
            return Ok(());
        }
        let doc = self.catalog.prompt(kind, name)?;
        self.replace(mtm, doc);
        self.message.clear();
        Ok(())
    }

    fn replace(&mut self, mtm: MainThreadMarker, doc: Prompt) {
        // Each document owns an independent undo history.
        self.view = TextArea::new(mtm, true, "Текст инструкции и заголовок YAML");
        self.view.view.setString(&NSString::from_str(&doc.text));
        self.view.view.setSelectedRange(NSRange::new(0, 0));
        self.doc = doc;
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
        self.view.view.setEditable(true);
        self.error = result.is_err();
        self.message = match result {
            Ok(Some((catalog, saved))) => {
                self.catalog = catalog;
                self.replace(mtm, saved);
                self.changed = true;
                "Сохранено и проверено в RevMux".into()
            }
            Ok(None) => "RevMux принял документ. Файл не изменён.".into(),
            Err(e) => e,
        };
        true
    }

    pub fn act(&mut self, mtm: MainThreadMarker, cmd: Cmd) -> Result<(), String> {
        if self.job.is_some() {
            return Ok(());
        }
        match cmd {
            Cmd::Kind(i) => self.select(mtm, if i == 0 { Kind::Profile } else { Kind::Lens }, 0)?,
            Cmd::Select(i) => self.select(mtm, self.doc.kind, i)?,
            Cmd::Help => self.field = if self.field.is_none() { Some(0) } else { None },
            Cmd::Field(i) => {
                if i < fields(self.doc.kind).len() {
                    self.field = Some(i);
                }
            }
            Cmd::Insert => {
                let choices = fields(self.doc.kind);
                let (key, _) = choices
                    .get(self.field.unwrap_or(0))
                    .ok_or("Выберите поле.")?;
                let value = self.view.view.string().to_string();
                let base = self
                    .catalog
                    .profiles
                    .iter()
                    .find(|p| p.name == self.doc.name)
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
                let mut name = self.doc.name.clone();
                if matches!(cmd, Cmd::Copy) {
                    let dialog = alert(
                        mtm,
                        "Создать копию",
                        "Введите имя без расширения. В копию войдут текущие правки.",
                    );
                    let input = NSTextField::textFieldWithString(
                        &NSString::from_str(&format!("{name}-copy")),
                        mtm,
                    );
                    input.setFrame(rect(0., 0., 300., 25.));
                    input.setAccessibilityLabel(Some(ns_string!("Имя копии")));
                    dialog.setAccessoryView(Some(&input));
                    dialog.window().setInitialFirstResponder(Some(&input));
                    dialog.addButtonWithTitle(ns_string!("Создать"));
                    dialog.addButtonWithTitle(ns_string!("Отмена"));
                    if dialog.runModal() != NSAlertFirstButtonReturn {
                        return Ok(());
                    }
                    name = input.stringValue().to_string().trim().into();
                    if name == self.doc.name {
                        return Err("Введите другое имя.".into());
                    }
                }
                let text = self.view.view.string().to_string();
                if matches!(cmd, Cmd::Save) && text == self.doc.text {
                    self.message = "Изменений нет".into();
                    self.error = false;
                    return Ok(());
                }
                self.view.view.setEditable(false);
                let original = self.doc.clone();
                let catalog = self.catalog.clone();
                let target = self.target.clone();
                self.message = "Проверяю документ…".into();
                self.error = false;
                self.job = Some(thread::spawn(move || {
                    if matches!(cmd, Cmd::Validate) {
                        catalog.validate_prompt(&original, &name, &text)?;
                        return Ok(None);
                    }
                    catalog.save_prompt(&original, &name, &text)?;
                    let updated = target
                        .load()
                        .map_err(|e| format!("Файл сохранён. Не удалось обновить список. {e}"))?;
                    let saved = updated.prompt(original.kind, &name)?;
                    if saved.text != text {
                        return Err("Файл изменился после записи. Обновите список.".into());
                    }
                    Ok(Some((updated, saved)))
                }));
            }
        }
        Ok(())
    }
}

impl Documents {
    pub fn draw(&mut self, root: &NSView, d: &Delegate, w: f64, h: f64) -> Id<NSView> {
        let enabled = self.job.is_none();
        d.back(root, "Настройки");
        let kind = popup(
            root,
            rect(132., 14., 112., 30.),
            &["Профиль".into(), "Линза".into()],
            if self.doc.kind == Kind::Profile {
                "Профиль"
            } else {
                "Линза"
            },
            "Тип документа",
        );
        d.bind(&kind, Action::Document(Cmd::Kind(0)));
        let names = self.names(self.doc.kind);
        let select = popup(
            root,
            rect(253., 14., w - 454., 30.),
            &names,
            &self.doc.name,
            "Открыть документ",
        );
        d.bind(&select, Action::Document(Cmd::Select(0)));
        kind.setEnabled(enabled);
        select.setEnabled(enabled);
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
        let layer = match self.doc.source.as_str() {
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
        let sub = if self.doc.kind == Kind::Profile {
            "prompts/profiles"
        } else {
            "lenses"
        };
        let full = path.join(sub).join(format!("{}.md", self.doc.name));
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
            let hints = fields(self.doc.kind);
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
            hint(root, rect(25., top + 35., w - 50., 20.), explain);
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
