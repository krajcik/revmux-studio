mod aliases;
use crate::{Action, Delegate, ui::*};
pub use aliases::{AliasCmd, Aliases};
use objc2_app_kit::*;
use objc2_foundation::{MainThreadMarker, NSRect, NSString, ns_string};
use revmux_mac::models::{self, Model};
use revmux_mac::profiles::{Agent, Catalog, Profile, Runner, Target};
use std::{
    collections::BTreeMap,
    path::PathBuf,
    thread::{self, JoinHandle},
};

struct Loaded {
    catalog: Catalog,
    name: String,
    note: &'static str,
}

const INHERIT: &str = "Из профиля";
const AUTO: &str = "Не задавать модель";
const ROW: f64 = 55.;

pub struct Editor {
    discovery: Discovery,
    target: Target,
    job: Option<JoinHandle<Result<Loaded, String>>>,
    catalog: Result<Catalog, String>,
    pub draft: Option<Profile>,
    form: Option<Form>,
    note: String,
    expanded: Option<usize>,
    advanced: bool,
}

struct Form {
    base: Assignment,
    description: Option<Id<NSTextField>>,
    labels: Vec<(usize, Id<NSTextField>, Id<NSTextField>)>,
    reset: Option<Id<NSButton>>,
    reveal: Option<NSRect>,
    extra: Option<Assignment>,
    name: Option<Id<NSTextField>>,
    save: Id<NSButton>,
    status: Id<NSTextField>,
}

struct Assignment {
    inherited: bool,
    original: Runner,
    executor: Id<NSPopUpButton>,
    model: Id<NSPopUpButton>,
    effort: Id<NSPopUpButton>,
}

type Models = Result<Vec<Model>, String>;

#[derive(Default)]
struct Discovery {
    completed: BTreeMap<String, Models>,
    pending: Vec<(String, JoinHandle<Models>)>,
}

impl Discovery {
    fn poll(&mut self, c: &Catalog) -> bool {
        for id in &c.executors {
            if !self.completed.contains_key(id) && !self.pending.iter().any(|(name, _)| name == id)
            {
                let name = id.clone();
                self.pending
                    .push((id.clone(), thread::spawn(move || models::discover(&name))));
            }
        }
        let mut changed = false;
        for i in (0..self.pending.len()).rev() {
            if self.pending[i].1.is_finished() {
                let (name, job) = self.pending.swap_remove(i);
                let result = job.join().unwrap_or_else(|_| Err("Нет ответа".into()));
                self.completed.insert(name, result);
                changed = true;
            }
        }
        changed
    }

    fn live(&self, id: &str) -> Option<&[Model]> {
        self.completed
            .get(id)?
            .as_deref()
            .ok()
            .filter(|v| !v.is_empty())
    }

    fn names(&self, c: &Catalog, executor: &str) -> Vec<String> {
        if let Some(live) = self.live(executor) {
            return live.iter().map(|m| m.id.clone()).collect();
        }
        fallback(c, executor)
    }

    fn model(&self, r: &Runner, base: Option<&Runner>) -> Option<&Model> {
        let id = effective_model(r, base);
        self.live(&r.executor)?.iter().find(|m| m.id == id)
    }
}

fn fallback(c: &Catalog, executor: &str) -> Vec<String> {
    let mut names = Vec::new();
    for p in &c.profiles {
        for r in std::iter::once(&p.runner)
            .chain(p.agents.iter().filter_map(|a| a.runner.as_ref()))
            .chain(&p.synthesis)
            .chain(&p.verify)
        {
            if r.executor == executor && !r.model.is_empty() && !names.contains(&r.model) {
                names.push(r.model.clone());
            }
        }
    }
    for r in &c.built_in_models {
        if r.executor == executor && !names.contains(&r.model) {
            names.push(r.model.clone());
        }
    }
    names
}

fn effective_model<'a>(r: &'a Runner, base: Option<&'a Runner>) -> &'a str {
    if r.model.is_empty()
        && let Some(b) = base.filter(|b| b.executor == r.executor)
    {
        &b.model
    } else {
        &r.model
    }
}

fn effective_effort<'a>(r: &'a Runner, base: Option<&'a Runner>) -> &'a str {
    if r.effort.is_empty() {
        base.map_or("", |b| &b.effort)
    } else {
        &r.effort
    }
}

fn supports(model: Option<&Model>, effort: &str) -> bool {
    effort.is_empty() || model.is_none_or(|m| m.efforts.iter().any(|e| e == effort))
}

fn adjust_effort(r: &mut Runner, model: Option<&Model>, base: Option<&Runner>) {
    if !supports(model, &r.effort) && supports(model, base.map_or("", |b| &b.effort)) {
        r.effort.clear();
    }
}

fn effort_issue(discovery: &Discovery, p: &Profile, saved: &Profile) -> Option<String> {
    let check = |name: &str,
                 r: &Runner,
                 base: Option<&Runner>,
                 old: Option<&Runner>,
                 old_base: Option<&Runner>| {
        let model = effective_model(r, base);
        let effort = effective_effort(r, base);
        if old.is_some_and(|o| {
            r == o
                && model == effective_model(o, old_base)
                && effort == effective_effort(o, old_base)
        }) || supports(discovery.model(r, base), effort)
        {
            return None;
        }
        Some(format!(
            "{name}: модель {model} не поддерживает усилие {effort}. Измените усилие или модель."
        ))
    };
    check("Профиль", &p.runner, None, Some(&saved.runner), None).or_else(|| {
        let roles = p.agents.iter().enumerate().map(|(i, a)| {
            let previous = saved
                .agents
                .iter()
                .find(|old| old.name == a.name)
                .or_else(|| saved.agents.get(i));
            (
                a.name.as_str(),
                &a.runner,
                previous.and_then(|a| a.runner.as_ref()),
            )
        });
        roles
            .chain([
                ("Синтез", &p.synthesis, saved.synthesis.as_ref()),
                ("Проверка", &p.verify, saved.verify.as_ref()),
            ])
            .find_map(|(name, row, previous)| {
                check(
                    name,
                    row.as_ref()?,
                    Some(&p.runner),
                    previous,
                    Some(&saved.runner),
                )
            })
    })
}

// The empty value is a menu command. Its visible title can also be a real model ID.
fn label_empty(menu: &NSPopUpButton, label: &str, selected: bool) {
    if let Some(item) = menu.itemWithTitle(ns_string!("")) {
        item.setTag(1);
        item.setTitle(&NSString::from_str(label));
        if selected {
            menu.selectItem(Some(&item));
        }
    }
}

fn menu_value(menu: &NSPopUpButton) -> String {
    menu.selectedItem()
        .filter(|item| item.tag() != 1)
        .map(|item| item.title().to_string())
        .unwrap_or_default()
}

impl Assignment {
    fn read(&self) -> Option<Runner> {
        let current = Runner {
            alias: self.original.alias.clone(),
            executor: selected(&self.executor),
            model: menu_value(&self.model),
            effort: menu_value(&self.effort),
        };
        (!self.inherited || current != self.original).then_some(current)
    }

    fn draw(
        parent: &NSView,
        d: &Delegate,
        (catalog, discovery): (&Catalog, &Discovery),
        index: usize,
        name: &str,
        (runner, base): (&Runner, Option<&Runner>),
        area: NSRect,
    ) -> Self {
        let x = area.origin.x;
        let y = area.origin.y;
        let mut w = area.size.width;
        let mut x = x;
        if index != usize::MAX && !catalog.aliases.is_empty() {
            let alias_width = if w < 500. { 98. } else { 121. };
            aliases::picker(
                parent,
                d,
                catalog,
                index,
                runner,
                rect(x, y, alias_width, 27.),
                name,
            );
            x += alias_width + 6.;
            w -= alias_width + 6.;
        }
        let hw = if w < 460. { 91. } else { 119. };
        let ew = if w < 460. { 88. } else { 104. };
        let harness = &runner.executor;
        let executor = popup(
            parent,
            rect(x, y, hw, 27.),
            &catalog.executors,
            harness,
            &format!("{name}, исполнитель"),
        );
        d.bind(&executor, Action::ChangeRunner(index));
        let mut names = discovery.names(catalog, harness);
        let id = effective_model(runner, base);
        let found = id.is_empty() || names.iter().any(|m| m == id);
        let implicit_model = match base.filter(|b| b.executor == *harness) {
            Some(b) if !b.model.is_empty() => format!("Из профиля · {}", b.model),
            _ if index == usize::MAX => "Выберите модель".into(),
            _ => AUTO.to_string(),
        };
        if index != usize::MAX {
            names.push(String::new());
        }
        let model = popup(
            parent,
            rect(x + hw + 6., y, w - hw - ew - 12., 27.),
            &names,
            &runner.model,
            &format!("{name}, модель"),
        );
        label_empty(&model, &implicit_model, runner.model.is_empty());
        d.bind(&model, Action::ChangeRunner(index));
        let origin = if discovery.live(harness).is_some() {
            if found {
                "Каталог исполнителя"
            } else {
                "Сохранённая модель не найдена у исполнителя"
            }
        } else if discovery.completed.contains_key(harness) {
            "Нет ответа от исполнителя. Список из профилей RevMux"
        } else {
            "Загружаю каталог исполнителя. Пока показаны модели из профилей"
        };
        model.setToolTip(Some(&NSString::from_str(&format!(
            "{origin} · {harness} · {}",
            selected(&model)
        ))));
        let known = discovery.model(runner, base);
        let inherited_effort = base.map_or("", |b| b.effort.as_str());
        let mut efforts: Vec<_> = catalog
            .efforts
            .iter()
            .filter(|e| supports(known, e))
            .cloned()
            .collect();
        let implicit_allowed = supports(known, inherited_effort);
        if implicit_allowed {
            efforts.insert(0, String::new());
        }
        let effort = popup(
            parent,
            rect(x + w - ew, y, ew, 27.),
            &efforts,
            &runner.effort,
            &format!("{name}, усилие"),
        );
        let implicit = match base {
            Some(_) if !inherited_effort.is_empty() => format!("↳ {inherited_effort}"),
            Some(_) => INHERIT.into(),
            None => "Авто".into(),
        };
        label_empty(&effort, &implicit, runner.effort.is_empty());
        let level = effective_effort(runner, base);
        if !supports(known, level)
            && let Some(item) = effort.selectedItem()
        {
            effort.setAutoenablesItems(false);
            item.setEnabled(false);
            effort.setToolTip(Some(&NSString::from_str(&format!(
                "Модель не поддерживает усилие {level}"
            ))));
        } else if index == usize::MAX {
            effort.setToolTip(Some(ns_string!(
                "«Авто» оставит усилие незаданным. Участники и этапы унаследуют усилие профиля."
            )));
        } else if base.is_some() && runner.effort.is_empty() {
            effort.setToolTip(Some(&NSString::from_str(&format!(
                "Усилие из профиля · {}",
                if level.is_empty() { "Авто" } else { level }
            ))));
        } else {
            effort.setToolTip(Some(ns_string!("Выберите усилие для модели")));
        }
        d.bind(&effort, Action::ChangeRunner(index));
        if runner.alias.is_some() {
            executor.setEnabled(false);
            model.setEnabled(false);
            effort.setEnabled(false);
        }

        Self {
            inherited: false,
            original: runner.clone(),
            executor,
            model,
            effort,
        }
    }
}

impl Editor {
    pub fn new(target: Target) -> Self {
        let mut editor = Self {
            discovery: Discovery::default(),
            target,
            job: None,
            catalog: Err(String::new()),
            draft: None,
            form: None,
            expanded: None,
            advanced: false,
            note: String::new(),
        };
        editor.begin(String::new(), "", || Ok(()));
        editor
    }

    pub fn documents(&self, mtm: MainThreadMarker) -> Result<crate::Documents, String> {
        if self.dirty() {
            return Err(
                "Сначала сохраните изменения профиля. Для отмены перечитайте настройки.".into(),
            );
        }
        let catalog = self.catalog.as_ref().map_err(Clone::clone)?;
        let p = self.draft.as_ref().ok_or("Выберите профиль.")?;
        crate::Documents::new(mtm, catalog.clone(), self.target.clone(), &p.name)
    }

    pub fn update_models(&mut self) -> bool {
        if self.busy() {
            return false;
        }
        self.catalog.as_ref().is_ok_and(|c| self.discovery.poll(c))
    }

    pub fn project_archive(&self) -> Option<PathBuf> {
        self.target.project.as_ref()?;
        Some(self.catalog.as_ref().ok()?.tasks_dir.clone())
    }

    pub fn dirty(&self) -> bool {
        self.draft
            .as_ref()
            .is_some_and(|p| self.catalog.as_ref().is_ok_and(|c| !c.profiles.contains(p)))
    }

    pub fn discard_draft(&mut self) {
        if let (Ok(c), Some(p)) = (&self.catalog, &self.draft) {
            self.draft = c
                .profiles
                .iter()
                .find(|saved| saved.name == p.name)
                .cloned();
        }
        self.form = None;
        self.expanded = None;
        self.note.clear();
    }

    pub fn confirm_discard(&self, mtm: MainThreadMarker) -> bool {
        if !self.dirty() {
            return true;
        }
        let a = alert(
            mtm,
            "Есть несохранённые изменения",
            "Если продолжить, изменения в профиле будут потеряны.",
        );
        a.addButtonWithTitle(ns_string!("Остаться"));
        a.addButtonWithTitle(ns_string!("Не сохранять"));
        a.runModal() == NSAlertSecondButtonReturn
    }

    pub fn capture(&mut self) {
        let (Some(form), Some(p)) = (&mut self.form, &mut self.draft) else {
            return;
        };
        if let Some(field) = &form.description {
            p.description = field.stringValue().to_string();
        }
        if let Some(r) = form.base.read() {
            p.runner = r;
        }
        if let (Some(idx), Some(row)) = (self.expanded, &mut form.extra) {
            match idx {
                1 => p.synthesis = row.read(),
                2 => p.verify = row.read(),
                i if i >= 3 => {
                    if let Some(a) = p.agents.get_mut(i - 3) {
                        a.runner = row.read();
                        if let Some(field) = &form.name {
                            a.name = field.stringValue().to_string();
                        }
                    }
                }
                _ => {}
            }
        }
    }

    pub fn reveal(&self) -> Option<NSRect> {
        self.form.as_ref()?.reveal
    }

    pub fn indicate(&mut self) {
        let before = self.draft.clone();
        self.capture();
        if before == self.draft {
            return;
        }
        let (Some(form), Some(p)) = (&self.form, &self.draft) else {
            return;
        };
        let dirty = self.dirty();
        form.save.setEnabled(dirty);
        form.save
            .setBezelColor(dirty.then(NSColor::controlAccentColor).as_deref());
        form.status
            .setStringValue(&NSString::from_str(&self.changes()));
        for (idx, label, sub) in &form.labels {
            let runner = match idx {
                1 => p.synthesis.as_ref(),
                2 => p.verify.as_ref(),
                i => p.agents.get(*i - 3).and_then(|a| a.runner.as_ref()),
            };
            sub.setStringValue(&NSString::from_str(&detail_label(runner)));
            if Some(*idx) == self.expanded
                && let Some(reset) = &form.reset
            {
                reset.setEnabled(runner.is_some());
            }
            label.setStringValue(&NSString::from_str(&role_model(
                runner.unwrap_or(&p.runner),
                &p.runner,
            )));
        }
    }

    fn changes(&self) -> String {
        let (Ok(c), Some(p)) = (&self.catalog, &self.draft) else {
            return String::new();
        };
        let Some(saved) = c.profiles.iter().find(|s| s.name == p.name) else {
            return String::new();
        };
        if p == saved {
            return self.note.clone();
        }
        if let Some(message) = effort_issue(&self.discovery, p, saved) {
            return message;
        }
        let mut parts = Vec::new();
        if saved.runner != p.runner {
            parts.push("модель профиля".to_owned());
        }
        if saved.agents != p.agents {
            let changed = p
                .agents
                .iter()
                .filter(|a| !saved.agents.contains(a))
                .count()
                .max(saved.agents.len().saturating_sub(p.agents.len()));
            parts.push(format!("участники ({changed})"));
        }
        if saved.synthesis != p.synthesis || saved.verify != p.verify {
            parts.push("этапы".into());
        }
        if saved.description != p.description {
            parts.push("описание".into());
        }
        format!("Не сохранено · {}", parts.join(", "))
    }

    pub fn busy(&self) -> bool {
        self.job.is_some()
    }

    fn begin(
        &mut self,
        name: String,
        note: &'static str,
        change: impl FnOnce() -> Result<(), String> + Send + 'static,
    ) {
        let target = self.target.clone();
        self.job = Some(thread::spawn(move || {
            change()?;
            let catalog = target.load().map_err(|e| {
                if note.is_empty() {
                    e
                } else {
                    format!("{note}. Не удалось перечитать настройки. {e}")
                }
            })?;
            Ok(Loaded {
                catalog,
                name,
                note,
            })
        }));
    }

    pub fn finish(&mut self, mtm: MainThreadMarker) -> bool {
        if !self.job.as_ref().is_some_and(JoinHandle::is_finished) {
            return false;
        }
        self.form = None;
        let result = self
            .job
            .take()
            .unwrap()
            .join()
            .unwrap_or_else(|_| Err("Ошибка фонового чтения настроек.".into()));
        match result {
            Ok(Loaded {
                catalog,
                name,
                note,
            }) => {
                let previous = self.draft.as_ref().map(|p| &p.name);
                let chosen = catalog
                    .profiles
                    .iter()
                    .find(|p| p.name == name)
                    .or_else(|| {
                        catalog
                            .profiles
                            .iter()
                            .find(|p| p.name == catalog.default_profile)
                    })
                    .or_else(|| catalog.profiles.first());
                if previous != chosen.map(|p| &p.name) {
                    self.advanced = false;
                }
                self.expanded = None;
                self.draft = chosen.cloned();
                self.catalog = Ok(catalog);
                self.note = note.into();
            }
            Err(e) if self.catalog.is_err() => self.catalog = Err(e),
            Err(e) => {
                alert(mtm, "Проверьте настройки", &e).runModal();
            }
        }
        true
    }

    pub fn act(&mut self, mtm: MainThreadMarker, action: Action) -> Result<(), String> {
        if self.busy() {
            return Ok(());
        }
        self.note.clear();
        if let Action::ChooseDefault(index) = action {
            let c = self.catalog.as_ref().map_err(Clone::clone)?;
            let Some(p) = c.profiles.get(index) else {
                return Ok(());
            };
            if p.name == c.default_profile || !self.confirm_discard(mtm) {
                return Ok(());
            }
            let name = p.name.clone();
            let catalog = c.clone();
            self.begin(name.clone(), "Применено", move || {
                catalog.set_default(&name)
            });
            return Ok(());
        }
        if matches!(
            action,
            Action::Reload | Action::Project | Action::Global | Action::Profile(_)
        ) {
            if let Action::Profile(i) = action
                && let Ok(c) = &self.catalog
                && c.profiles.get(i).map(|p| &p.name) == self.draft.as_ref().map(|p| &p.name)
            {
                return Ok(());
            }
            if !self.confirm_discard(mtm) {
                return Ok(());
            }
            let name = self
                .draft
                .as_ref()
                .map(|p| p.name.clone())
                .unwrap_or_default();
            match action {
                Action::Reload => {
                    self.discard_draft();
                    self.discovery.completed.clear();
                    self.begin(name, "", || Ok(()));
                }
                Action::Project => {
                    if let Some(path) = choose_dir(
                        mtm,
                        "Выберите проект. Его настройки будут записаны в .revmux",
                    ) {
                        self.target.project = Some(path);
                        *self = Self::new(self.target.clone());
                    }
                }
                Action::Global => {
                    self.target.project = None;
                    *self = Self::new(self.target.clone());
                }
                Action::Profile(i) => {
                    if let Ok(c) = &self.catalog {
                        self.draft = c.profiles.get(i).cloned();
                        self.expanded = None;
                        self.advanced = false;
                    }
                }
                _ => {}
            }
            return Ok(());
        }
        let dirty = self.dirty();
        let c = self.catalog.as_ref().map_err(Clone::clone)?;
        let Some(p) = &mut self.draft else {
            return Ok(());
        };
        let name = p.name.clone();
        if matches!(action, Action::Save | Action::Copy)
            && let Some(saved) = c.profiles.iter().find(|o| o.name == name)
            && let Some(message) = effort_issue(&self.discovery, p, saved)
        {
            return Err(message);
        }
        match action {
            Action::Advanced => {
                self.advanced = !self.advanced;
                self.expanded = None;
            }
            Action::Expand(idx) => self.expanded = (self.expanded != Some(idx)).then_some(idx),
            Action::Inherit(idx) => match idx {
                1 => p.synthesis = None,
                2 => p.verify = None,
                i if i >= 3 => {
                    if let Some(a) = p.agents.get_mut(i - 3) {
                        a.runner = None;
                    }
                }
                _ => {}
            },
            Action::UseAlias(idx, choice) => aliases::choose(c, p, idx, choice)?,
            Action::ChangeRunner(idx) => {
                let base = p.runner.clone();
                let runner = match idx {
                    0 => Some(&mut p.runner),
                    1 => p.synthesis.as_mut(),
                    2 => p.verify.as_mut(),
                    _ => p.agents.get_mut(idx - 3).and_then(|a| a.runner.as_mut()),
                };
                let previous = self.form.as_ref().and_then(|f| {
                    if idx == 0 {
                        Some(&f.base)
                    } else {
                        f.extra.as_ref()
                    }
                });
                if let (Some(r), Some(previous)) = (runner, previous) {
                    let base = (idx != 0).then_some(&base);
                    if previous.original.executor != r.executor {
                        r.model = if base.is_some_and(|b| b.executor == r.executor) {
                            String::new()
                        } else {
                            self.discovery
                                .names(c, &r.executor)
                                .into_iter()
                                .next()
                                .unwrap_or_default()
                        };
                    }
                    if previous.original.executor != r.executor
                        || previous.original.model != r.model
                    {
                        adjust_effort(r, self.discovery.model(r, base), base);
                    }
                }
            }
            Action::AddAgent => {
                let n = (1..)
                    .find(|i| !p.agents.iter().any(|a| a.name == format!("reviewer-{i}")))
                    .unwrap();
                let lens = c
                    .lenses
                    .iter()
                    .find(|l| !p.agents.iter().any(|a| a.lenses.contains(l)))
                    .or_else(|| c.lenses.first())
                    .ok_or("Нет доступных линз")?;
                self.expanded = Some(p.agents.len() + 3);
                p.agents.push(Agent {
                    name: format!("reviewer-{n}"),
                    lenses: vec![lens.clone()],
                    color: "cyan".into(),
                    runner: None,
                });
            }
            Action::RemoveAgent(i) => {
                if i < p.agents.len() && p.agents.len() > 1 {
                    p.agents.remove(i);
                    self.expanded = None;
                }
            }
            Action::Lenses(i) => {
                if let Some(a) = p.agents.get_mut(i) {
                    edit_lenses(mtm, c, a)?;
                }
            }
            Action::AllAgents => {
                let a = alert(
                    mtm,
                    &format!(
                        "Сбросить отдельные назначения ({})?",
                        p.agents.iter().filter(|a| a.runner.is_some()).count()
                    ),
                    "Участники будут наследовать исполнителя, модель и усилие профиля. Назначения этапов сохранятся.",
                );
                a.addButtonWithTitle(ns_string!("Сбросить"));
                a.addButtonWithTitle(ns_string!("Отмена"));
                if a.runModal() == NSAlertFirstButtonReturn {
                    for a in &mut p.agents {
                        a.runner = None;
                    }
                }
            }
            Action::Copy => {
                let a = alert(
                    mtm,
                    "Копия профиля",
                    "Введите новое имя. Копия сохранит текущие правки и текст инструкции.",
                );
                let field = NSTextField::textFieldWithString(
                    &NSString::from_str(&format!("{name}-copy")),
                    mtm,
                );
                field.setFrame(rect(0., 0., 330., 25.));
                field.setAccessibilityLabel(Some(ns_string!("Новое имя")));
                a.setAccessoryView(Some(&field));
                a.addButtonWithTitle(ns_string!("Создать копию"));
                a.addButtonWithTitle(ns_string!("Отмена"));
                a.window().setInitialFirstResponder(Some(&field));
                if a.runModal() == NSAlertFirstButtonReturn {
                    let mut copy = p.clone();
                    copy.name = field.stringValue().to_string().trim().into();
                    if copy.name == name {
                        return Err("Укажите другое имя.".into());
                    }
                    let catalog = c.clone();
                    self.begin(copy.name.clone(), "Копия создана", move || {
                        catalog.save(&name, &copy)
                    });
                }
            }
            Action::Default => {
                if dirty {
                    return Err("Сначала сохраните изменения в профиле.".into());
                }
                let catalog = c.clone();
                self.begin(
                    name.clone(),
                    "Профиль выбран по умолчанию",
                    move || catalog.set_default(&name),
                );
            }
            Action::Save => {
                if !dirty {
                    self.note = "Изменений нет".into();
                    return Ok(());
                }
                let catalog = c.clone();
                let profile = p.clone();
                self.begin(
                    name.clone(),
                    "Сохранено и проверено в RevMux",
                    move || catalog.save(&name, &profile),
                );
            }
            _ => {}
        }
        Ok(())
    }
}

fn edit_lenses(mtm: MainThreadMarker, c: &Catalog, a: &mut Agent) -> Result<(), String> {
    let dlg = alert(
        mtm,
        &format!("Линзы участника {}", a.name),
        "Выберите направления проверки.",
    );
    let view = canvas(
        mtm,
        rect(0., 0., 370., 28. * c.lenses.len().div_ceil(2) as f64),
    );
    let mut choices = Vec::new();
    for (i, lens) in c.lenses.iter().enumerate() {
        let b = unsafe {
            NSButton::checkboxWithTitle_target_action(&NSString::from_str(lens), None, None, mtm)
        };
        b.setFrame(rect((i % 2) as f64 * 185., (i / 2) as f64 * 28., 184., 26.));
        b.setState(a.lenses.contains(lens) as isize);
        b.setToolTip(Some(&NSString::from_str(&format!(
            "Назначить линзу {lens} этому участнику"
        ))));
        view.addSubview(&b);
        choices.push(b);
    }
    dlg.setAccessoryView(Some(&view));
    dlg.addButtonWithTitle(ns_string!("Применить"));
    dlg.addButtonWithTitle(ns_string!("Отмена"));
    if dlg.runModal() == NSAlertFirstButtonReturn {
        let lenses: Vec<_> = c
            .lenses
            .iter()
            .zip(&choices)
            .filter(|(_, b)| b.state() != 0)
            .map(|(s, _)| s.clone())
            .collect();
        if lenses.is_empty() {
            return Err("Укажите хотя бы одну линзу.".into());
        }
        if lenses.len() != a.lenses.len() || !lenses.iter().all(|s| a.lenses.contains(s)) {
            a.lenses = lenses;
        }
    }
    Ok(())
}

fn group(parent: &NSView, frame: NSRect) {
    fill(parent, frame, &NSColor::controlBackgroundColor(), 12.);
    fill(
        parent,
        frame,
        &NSColor::quaternaryLabelColor().colorWithAlphaComponent(0.035),
        12.,
    );
}

fn detail_label(r: Option<&Runner>) -> String {
    match r {
        None => INHERIT.into(),
        Some(Runner {
            alias: Some(name), ..
        }) => format!("@{name}"),
        Some(r) if r.effort.is_empty() => "Усилие из профиля".into(),
        Some(r) => r.effort.clone(),
    }
}

fn role_model(r: &Runner, base: &Runner) -> String {
    let model = effective_model(r, Some(base));
    if model.is_empty() {
        r.executor.clone()
    } else {
        format!("{}  ·  {model}", r.executor)
    }
}

fn runner_name(r: &Runner) -> String {
    let mut s = r
        .alias
        .as_ref()
        .map_or_else(|| r.executor.clone(), |n| format!("@{n} · {}", r.executor));
    if !r.model.is_empty() {
        s.push_str("  ·  ");
        s.push_str(&r.model);
    }
    if !r.effort.is_empty() {
        s.push_str("  ·  ");
        s.push_str(&r.effort);
    }
    s
}

impl Editor {
    pub fn resume(&mut self) {
        if !self.dirty()
            && let Ok(c) = &self.catalog
        {
            if let Some(p) = c.profiles.iter().find(|p| p.name == c.default_profile) {
                self.draft = Some(p.clone());
            }
            self.expanded = None;
            self.advanced = false;
            self.note.clear();
        }
    }

    pub fn overview(&mut self, root: &NSView, d: &Delegate, w: f64) {
        self.form = None;
        let scope = self
            .target
            .project
            .as_ref()
            .and_then(|p| p.file_name())
            .map(|s| s.to_string_lossy());
        let heading = scope
            .map(|s| format!("Профиль по умолчанию · {s}"))
            .unwrap_or_else(|| "Профиль CLI по умолчанию".into());
        hint(root, rect(30., 17., w - 415., 20.), &heading);
        let Ok(c) = &self.catalog else {
            let message = if self.busy() {
                "Загружаю профили…"
            } else {
                "Настройки RevMux недоступны"
            };
            text(root, rect(30., 48., w - 240., 24.), message, 15., true);
            if !self.busy() {
                d.button(
                    root,
                    rect(w - 195., 41., 167., 32.),
                    "Проверить настройки",
                    Action::Edit,
                );
            }
            return;
        };
        let names = c
            .profiles
            .iter()
            .map(|p| p.name.clone())
            .collect::<Vec<_>>();
        let picker = popup(
            root,
            rect(27., 42., 219., 32.),
            &names,
            &c.default_profile,
            "Выбрать профиль CLI по умолчанию",
        );
        picker.setFont(Some(&NSFont::boldSystemFontOfSize(15.)));
        picker.setEnabled(!self.busy());
        d.bind(&picker, Action::ChooseDefault(0));
        let subtitle = if self.busy() {
            "Проверяю…".into()
        } else if self.dirty() {
            format!(
                "Черновик · {}",
                self.draft.as_ref().map(|p| p.name.as_str()).unwrap_or("")
            )
        } else {
            c.profiles
                .iter()
                .find(|p| p.name == c.default_profile)
                .map(|p| runner_name(&p.runner))
                .unwrap_or_else(|| "Выберите доступный профиль".into())
        };
        d.icon(
            root,
            rect(w - 62., 12., 37., 30.),
            "circle.lefthalf.filled",
            "Тема оформления",
            Action::Theme,
        );
        let meta = text(root, rect(260., 49., w - 290., 22.), &subtitle, 13., false);
        meta.setTextColor(Some(&NSColor::secondaryLabelColor()));
        if let Some(p) = c.profiles.iter().find(|p| p.name == c.default_profile) {
            meta.setToolTip(Some(&NSString::from_str(&runner_name(&p.runner))));
        }
        d.button(
            root,
            rect(w - 381., 11., 117., 30.),
            if self.dirty() {
                "К черновику"
            } else {
                "Профили"
            },
            Action::Edit,
        )
        .setEnabled(!self.busy());
        d.button(
            root,
            rect(w - 260., 11., 91., 30.),
            "Линзы",
            Action::Library,
        )
        .setEnabled(!self.busy());
        d.button(
            root,
            rect(w - 166., 11., 99., 30.),
            "Алиасы",
            Action::Aliases,
        )
        .setEnabled(!self.busy());
    }

    pub fn draw(&mut self, root: &NSView, d: &Delegate, w: f64, h: f64) -> Id<NSView> {
        self.form = None;
        d.back(root, "Обзор");
        let project = self.target.project.as_ref();
        let dir = project
            .map(|p| p.join(".revmux"))
            .unwrap_or_else(|| self.target.config_dir.clone());
        let (folder, action) = if project.is_some() {
            ("Личные профили", Action::Global)
        } else {
            ("Открыть проект…", Action::Project)
        };
        let folder_button = d.button(root, rect(w - 185., h - 39., 162., 29.), folder, action);
        folder_button.setBordered(false);
        folder_button.setAlignment(NSTextAlignment::Right);
        folder_button.setToolTip(Some(&NSString::from_str(&dir.to_string_lossy())));
        d.icon(
            root,
            rect(21., h - 39., 29., 29.),
            "arrow.clockwise",
            "Перечитать профили и обновить списки моделей",
            Action::Reload,
        );
        let width = w;
        let (Ok(c), Some(p)) = (&self.catalog, &self.draft) else {
            let pane = scroll(root, rect(0., 50., width, h - 98.), 210.);
            if self.busy() {
                hint(&pane, rect(32., 40., width - 60., 22.), "Загружаю профили…");
                return pane;
            }
            text(
                &pane,
                rect(30., 38., width - 60., 30.),
                "Не удалось загрузить профили",
                21.,
                true,
            );
            let err = self
                .catalog
                .as_ref()
                .err()
                .map(String::as_str)
                .unwrap_or("В конфигурации нет профилей.");
            hint(&pane, rect(30., 83., width - 60., 20.), err);
            hint(
                &pane,
                rect(30., 115., width - 60., 20.),
                "Проверьте revmux config в терминале и обновите список. Монитор доступен.",
            );
            return pane;
        };
        let docs = d.button(
            root,
            rect(w - 344., h - 40., 158., 31.),
            "Текст профиля…",
            Action::Texts,
        );
        docs.setToolTip(Some(ns_string!(
            "Изменить или клонировать инструкции профиля и линзы"
        )));
        let dirty = self.dirty();
        let default = p.name == c.default_profile;
        let right = w - 24.;
        let default_x = right - 333.;
        let names = c
            .profiles
            .iter()
            .map(|p| p.name.clone())
            .collect::<Vec<_>>();
        let picker = popup(
            root,
            rect(135., 14., (default_x - 141.).min(290.), 31.),
            &names,
            &p.name,
            "Профиль для настройки",
        );
        picker.setToolTip(Some(&NSString::from_str(&p.description)));
        d.bind(&picker, Action::Profile(0));
        if !default {
            let star = d.button(
                root,
                rect(default_x, 14., 162., 32.),
                "По умолчанию в CLI",
                Action::Default,
            );
            star.setToolTip(Some(ns_string!("Сделать профилем CLI по умолчанию")));
        }
        d.icon(
            root,
            rect(right - 164., 14., 35., 31.),
            "doc.on.doc",
            "Создать копию",
            Action::Copy,
        );
        let save = d.button(
            root,
            rect(right - 117., 14., 117., 32.),
            "Сохранить",
            Action::Save,
        );
        save.setEnabled(dirty);
        if dirty {
            save.setBezelColor(Some(&NSColor::controlAccentColor()));
        }
        save.setToolTip(Some(&NSString::from_str(&format!(
            "Записать в {}/prompts/profiles/{}.md",
            dir.display(),
            p.name
        ))));
        let source = match p.source.as_str() {
            "project" => "Настройки проекта",
            "user" if project.is_some() => "Личный профиль · изменения сохранятся в проекте",
            "user" => "Личный профиль",
            _ => "Встроенный профиль",
        };
        let scope = project
            .and_then(|p| p.file_name())
            .map(|s| format!("{} · ", s.to_string_lossy()))
            .unwrap_or_default();
        let summary = format!(
            "{scope}{}{}",
            if default {
                "★ По умолчанию в CLI  ·  "
            } else {
                ""
            },
            source
        );
        let source_label = hint(root, rect(56., h - 33., width - 407., 18.), &summary);
        source_label.setToolTip(Some(&NSString::from_str(&dir.to_string_lossy())));
        let status = hint(root, rect(30., 50., w - 60., 18.), &self.changes());
        status.setAlignment(NSTextAlignment::Right);
        let extra_height = match self.expanded {
            Some(1 | 2) => 56.,
            Some(_) => 100.,
            None => 0.,
        };
        let height = 228.
            + p.agents.len() as f64 * ROW
            + extra_height
            + if self.advanced { 178. } else { 0. };
        let pane = scroll(root, rect(0., 71., width, h - 115.), height);
        let width = pane.bounds().size.width;
        let panel = width - 60.;
        let controls = panel - 32.;
        if self.busy() {
            status.setStringValue(ns_string!("Проверяю настройки…"));
        }
        let mut form = Form {
            base: {
                group(&pane, rect(30., 6., panel, 79.));
                let title = if self.discovery.live(&p.runner.executor).is_some() {
                    &format!("Модель · каталог {}", p.runner.executor)
                } else {
                    "Модель из профилей"
                };
                let shift = if c.aliases.is_empty() { 0. } else { 127. };
                if shift > 0. {
                    hint(&pane, rect(48., 19., 115., 18.), "Алиас");
                }
                let hw = if controls - shift < 460. { 91. } else { 119. };
                hint(&pane, rect(48. + shift, 19., hw, 18.), "Исполнитель");
                hint(
                    &pane,
                    rect(54. + shift + hw, 19., controls - shift - hw - 122., 18.),
                    title,
                );
                hint(&pane, rect(width - 144., 19., 88., 18.), "Усилие");
                Assignment::draw(
                    &pane,
                    d,
                    (c, &self.discovery),
                    0,
                    "Профиль",
                    (&p.runner, None),
                    rect(46., 41., controls, 27.),
                )
            },
            name: None,
            description: None,
            labels: vec![],
            reset: None,
            reveal: None,
            extra: None,
            save,
            status,
        };

        text(&pane, rect(32., 114., 210., 22.), "Участники", 16., true);
        let count = p.agents.iter().filter(|a| a.runner.is_some()).count();
        if count > 0 {
            let reset = d.button(
                &pane,
                rect(width - 311., 108., 234., 30.),
                &format!("Сбросить отдельные назначения ({count})"),
                Action::AllAgents,
            );
            reset.setBordered(false);
            reset.setFont(Some(&NSFont::systemFontOfSize(12.)));
            reset.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
        }
        d.icon(
            &pane,
            rect(width - 69., 108., 37., 29.),
            "plus.circle",
            "Добавить участника",
            Action::AddAgent,
        )
        .setContentTintColor(Some(&NSColor::controlAccentColor()));
        let roster_height = ROW * p.agents.len() as f64
            + if self.expanded.is_some_and(|i| i >= 3) {
                extra_height
            } else {
                0.
            };
        let mut y = 147.;
        group(&pane, rect(30., y, panel, roster_height));
        let participants = p
            .agents
            .iter()
            .enumerate()
            .map(|(i, a)| (i + 3, a.name.as_str(), a.runner.as_ref(), Some(a)));
        let stages = [
            (1, "Синтез", p.synthesis.as_ref(), None),
            (2, "Проверка", p.verify.as_ref(), None),
        ];
        for (idx, name, r, agent) in participants.chain(stages) {
            if idx == 1 {
                y += 20.;
                text(
                    &pane,
                    rect(32., y + 4., 210., 23.),
                    if self.advanced {
                        "⌄   Дополнительно"
                    } else {
                        "›   Дополнительно"
                    },
                    15.,
                    true,
                );
                hint(
                    &pane,
                    rect(width - 360., y + 5., 324., 20.),
                    "Описание, синтез и проверка",
                )
                .setAlignment(NSTextAlignment::Right);
                d.hit(
                    &pane,
                    rect(30., y - 3., panel, 34.),
                    "Дополнительно · синтез и проверка",
                    Action::Advanced,
                );
                if !self.advanced {
                    break;
                }
                form.reveal = Some(rect(30., y, panel, 205.));
                y += 40.;
                hint(&pane, rect(35., y + 5., 140., 18.), "Описание");

                form.description = Some(input(
                    &pane,
                    rect(138., y + 2., width - 171., 24.),
                    &p.description,
                    "Описание профиля",
                ));
                y += 43.;
                group(
                    &pane,
                    rect(
                        30.,
                        y,
                        panel,
                        92. + if self.expanded.is_some_and(|i| i <= 2) {
                            extra_height
                        } else {
                            0.
                        },
                    ),
                );
            } else if idx != 3 {
                fill(
                    &pane,
                    rect(47., y, controls, 1.),
                    &NSColor::separatorColor(),
                    0.,
                );
            }
            let expanded = self.expanded == Some(idx);
            let row_h = if agent.is_some() { ROW } else { 46. };
            let label = role_model(r.unwrap_or(&p.runner), &p.runner);
            let summary = if let Some(a) = agent {
                let lenses = a.lenses.join(", ");
                text(
                    &pane,
                    rect(48., y + 8., (width - 142.) * 0.46, 21.),
                    name,
                    14.,
                    true,
                );
                hint(
                    &pane,
                    rect(48., y + 29., (width - 142.) * 0.46, 18.),
                    &lenses,
                );
                format!("{name} · {lenses} · {label}")
            } else {
                text(
                    &pane,
                    rect(48., y + 14., panel * 0.43, 22.),
                    name,
                    14.,
                    false,
                );
                format!("{name} · {label}")
            };
            let value = text(
                &pane,
                rect(
                    width - (width - 142.) * 0.54 - 78.,
                    y + row_h / 2. - 19.,
                    (width - 142.) * 0.54,
                    20.,
                ),
                &label,
                13.,
                false,
            );
            value.setAlignment(NSTextAlignment::Right);
            let detail = detail_label(r);
            let sub = hint(
                &pane,
                rect(
                    width - (width - 142.) * 0.54 - 78.,
                    y + row_h / 2. + 2.,
                    (width - 142.) * 0.54,
                    18.,
                ),
                &detail,
            );
            sub.setAlignment(NSTextAlignment::Right);
            form.labels.push((idx, value, sub));
            let arrow = if expanded { "⌄" } else { "›" };
            hint(
                &pane,
                rect(width - 61., y + row_h / 2. - 13., 24., 27.),
                arrow,
            )
            .setFont(Some(&NSFont::systemFontOfSize(19.)));
            d.hit(
                &pane,
                rect(30., y, panel, row_h),
                &format!("Изменить назначение · {summary}"),
                Action::Expand(idx),
            );
            y += row_h;
            if expanded {
                let top = y;
                form.reveal = Some(rect(30., y - row_h, panel, row_h + extra_height));
                if let Some(a) = agent {
                    form.name = Some(input(
                        &pane,
                        rect(47., y + 6., panel - 339., 25.),
                        &a.name,
                        "Имя участника",
                    ));
                    d.button(
                        &pane,
                        rect(width - 210., y + 2., 122., 30.),
                        "Линзы…",
                        Action::Lenses(idx - 3),
                    );
                    d.icon(
                        &pane,
                        rect(width - 80., y + 2., 32., 30.),
                        "trash",
                        "Убрать участника",
                        Action::RemoveAgent(idx - 3),
                    )
                    .setEnabled(p.agents.len() > 1);
                    y += 42.;
                }
                let reset_area = if agent.is_some() {
                    rect(width - 328., top + 2., 113., 30.)
                } else {
                    rect(width - 157., y + 5., 113., 30.)
                };
                let reset = d.button(&pane, reset_area, INHERIT, Action::Inherit(idx));
                reset.setToolTip(Some(&NSString::from_str(&format!(
                    "Вернуть назначение профиля для {name}"
                ))));
                reset.setEnabled(r.is_some());
                form.reset = Some(reset);
                let base = Runner {
                    executor: p.runner.executor.clone(),
                    ..Runner::default()
                };
                let mut row = Assignment::draw(
                    &pane,
                    d,
                    (c, &self.discovery),
                    idx,
                    name,
                    (r.unwrap_or(&base), Some(&p.runner)),
                    rect(
                        46.,
                        y + 6.,
                        if agent.is_some() {
                            controls
                        } else {
                            controls - 118.
                        },
                        28.,
                    ),
                );
                // Merely opening an inherited row must not pin its values.
                row.inherited = r.is_none();
                form.extra = Some(row);
                y = top + extra_height;
            }
        }
        self.form = Some(form);
        pane
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runner(executor: &str, model: &str, effort: &str) -> Runner {
        Runner {
            alias: None,
            executor: executor.into(),
            model: model.into(),
            effort: effort.into(),
        }
    }

    fn discovery() -> Discovery {
        let mut d = Discovery::default();
        for executor in ["codex", "claude"] {
            d.completed.insert(
                executor.into(),
                Ok(vec![Model {
                    id: "limited".into(),
                    efforts: vec!["low".into()],
                }]),
            );
        }
        d
    }

    #[test]
    fn inherited_model_limits_effort_without_pinning_it() {
        let d = discovery();
        let base = runner("codex", "limited", "low");
        let r = runner("codex", "", "low");
        let model = d.model(&r, Some(&base));
        assert!(supports(model, "low"));
        assert!(!supports(model, "high"));
        assert_eq!(role_model(&r, &base), "codex  ·  limited");
        assert!(r.model.is_empty());
        assert!(d.model(&runner("claude", "", ""), Some(&base)).is_none());
    }

    #[test]
    fn model_change_preserves_effort_or_uses_supported_inheritance() {
        let d = discovery();
        let mut r = runner("claude", "limited", "low");
        let base = runner("codex", "other", "high");
        let model = d.model(&r, Some(&base));
        adjust_effort(&mut r, model, Some(&base));
        assert_eq!(r.effort, "low");
        r.effort = "high".into();
        adjust_effort(&mut r, model, Some(&base));
        assert_eq!(r.effort, "high");
        adjust_effort(&mut r, None, None);
        assert_eq!(r.effort, "high");
        let base = runner("codex", "other", "low");
        adjust_effort(&mut r, model, Some(&base));
        assert!(r.effort.is_empty());
        assert_eq!(effective_effort(&r, Some(&base)), "low");
    }

    #[test]
    fn incompatible_change_requires_a_choice_and_preserves_old_profiles() {
        let d = discovery();
        let base = runner("codex", "other", "high");
        let saved = Profile {
            name: "profile".into(),
            source: "user".into(),
            description: String::new(),
            agents: vec![Agent {
                name: "review".into(),
                lenses: vec![],
                color: String::new(),
                runner: Some(runner("codex", "", "")),
            }],
            synthesis: None,
            verify: None,
            runner: base,
        };
        let mut p = saved.clone();
        p.agents[0].runner = Some(runner("claude", "limited", ""));
        assert!(effort_issue(&d, &p, &saved).unwrap().contains("review"));
        assert!(effort_issue(&Discovery::default(), &p, &saved).is_none());
        let mut edited_description = p.clone();
        edited_description.description = "Описание".into();
        assert!(effort_issue(&d, &edited_description, &p).is_none());
        p.agents[0].runner.as_mut().unwrap().effort = "low".into();
        assert!(effort_issue(&d, &p, &saved).is_none());
        p.verify = Some(runner("codex", "limited", ""));
        assert!(effort_issue(&d, &p, &saved).unwrap().contains("Проверка"));
        p.runner.effort = "low".into();
        assert!(effort_issue(&d, &p, &saved).is_none());
        let saved = p.clone();
        p.runner.effort = "high".into();
        assert!(effort_issue(&d, &p, &saved).unwrap().contains("Проверка"));
    }
}
