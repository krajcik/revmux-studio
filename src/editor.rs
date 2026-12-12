use crate::{Action, Delegate, ui::*};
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

const INHERIT: &str = "Базовое";
const AUTO: &str = "Авто";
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
    inherited: Option<Runner>,
    original: String,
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

    fn effort_choices(&self, c: &Catalog, r: &Runner) -> Vec<String> {
        let Some(model) = self
            .live(&r.executor)
            .and_then(|list| list.iter().find(|m| m.id == r.model))
        else {
            return c.efforts.clone();
        };
        c.efforts
            .iter()
            .filter(|v| model.efforts.contains(v))
            .cloned()
            .collect()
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

impl Assignment {
    fn read(&self) -> Option<Runner> {
        let executor = selected(&self.executor);
        let effort = selected(&self.effort);
        let current = Runner {
            executor,
            model: match selected(&self.model) {
                s if s == AUTO => String::new(),
                s => s,
            },
            effort: if effort == AUTO || effort == INHERIT {
                String::new()
            } else {
                effort
            },
        };
        (self.inherited.as_ref() != Some(&current)).then_some(current)
    }

    fn draw(
        parent: &NSView,
        d: &Delegate,
        (catalog, discovery): (&Catalog, &Discovery),
        index: usize,
        name: &str,
        runner: &Runner,
        area: NSRect,
    ) -> Self {
        let x = area.origin.x;
        let y = area.origin.y;
        let w = area.size.width;
        let harness = &runner.executor;
        let executor = popup(
            parent,
            rect(x, y, 135., 27.),
            &catalog.executors,
            harness,
            &format!("{name}, исполнитель"),
        );
        d.bind(&executor, Action::ChangeRunner(index));
        let mut names = discovery.names(catalog, harness);
        let found = runner.model.is_empty() || names.contains(&runner.model);
        let current = if runner.model.is_empty() {
            AUTO
        } else {
            &runner.model
        };
        names.push(AUTO.into());
        let model = popup(
            parent,
            rect(x + 141., y, w - 253., 27.),
            &names,
            current,
            &format!("{name}, модель"),
        );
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
            "{origin} · {harness} · {current}"
        ))));
        let implicit = if index == 0 { AUTO } else { INHERIT };
        let mut efforts = vec![implicit.to_string()];
        efforts.extend(discovery.effort_choices(catalog, runner));
        let level = if runner.effort.is_empty() {
            implicit
        } else {
            &runner.effort
        };
        let effort = popup(
            parent,
            rect(x + w - 106., y, 106., 27.),
            &efforts,
            level,
            &format!("{name}, усилие"),
        );

        Self {
            inherited: None,
            original: harness.clone(),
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

    fn dirty(&self) -> bool {
        self.draft
            .as_ref()
            .is_some_and(|p| self.catalog.as_ref().is_ok_and(|c| !c.profiles.contains(p)))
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
            if row.read().is_none()
                && let Some(prev) = &mut row.inherited
                && prev.model != p.runner.model
            {
                prev.model = p.runner.model.clone();
                let title = NSString::from_str(if prev.model.is_empty() {
                    AUTO
                } else {
                    &prev.model
                });
                if row.model.itemWithTitle(&title).is_none() {
                    row.model.addItemWithTitle(&title);
                }
                row.model.selectItemWithTitle(&title);
            }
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
            sub.setStringValue(&NSString::from_str(detail_label(runner)));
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
                if let Some(r) = runner {
                    if previous.is_none_or(|v| v.original != r.executor) {
                        r.model = if r.executor == base.executor && idx != 0 {
                            base.model
                        } else {
                            self.discovery
                                .names(c, &r.executor)
                                .into_iter()
                                .next()
                                .unwrap_or_default()
                        };
                    }
                    if !r.effort.is_empty()
                        && !self.discovery.effort_choices(c, r).contains(&r.effort)
                    {
                        r.effort.clear();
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

fn detail_label(r: Option<&Runner>) -> &str {
    match r {
        None => "Из профиля",
        Some(r) if r.effort.is_empty() => "Усилие из профиля",
        Some(r) => &r.effort,
    }
}

fn role_model(r: &Runner, base: &Runner) -> String {
    if r.executor == base.executor && r.model.is_empty() && !base.model.is_empty() {
        return format!("{}  ·  {}", base.executor, base.model);
    }
    if r.model.is_empty() {
        r.executor.clone()
    } else {
        format!("{}  ·  {}", r.executor, r.model)
    }
}

fn runner_name(r: &Runner) -> String {
    let mut s = r.executor.clone();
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
        hint(root, rect(30., 20., w - 70., 20.), &heading);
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
                .map(|p| role_model(&p.runner, &p.runner))
                .unwrap_or_else(|| "Выберите доступный профиль".into())
        };
        d.icon(
            root,
            rect(w - 67., 41., 37., 32.),
            "circle.lefthalf.filled",
            "Тема оформления",
            Action::Theme,
        );
        let meta = text(root, rect(261., 49., w - 461., 22.), &subtitle, 13., false);
        meta.setTextColor(Some(&NSColor::secondaryLabelColor()));
        if let Some(p) = c.profiles.iter().find(|p| p.name == c.default_profile) {
            meta.setToolTip(Some(&NSString::from_str(&runner_name(&p.runner))));
        }
        d.button(
            root,
            rect(w - 192., 41., 117., 33.),
            if self.dirty() {
                "К черновику"
            } else {
                "Настроить…"
            },
            Action::Edit,
        );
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
            "Тексты и линзы…",
            Action::Texts,
        );
        docs.setToolTip(Some(ns_string!(
            "Изменить или клонировать инструкции профиля и линзы"
        )));
        let dirty = self.dirty();
        let default = p.name == c.default_profile;
        let right = w - 24.;
        let names = c
            .profiles
            .iter()
            .map(|p| p.name.clone())
            .collect::<Vec<_>>();
        let picker = popup(
            root,
            rect(119., 14., (w - 469.).clamp(173., 290.), 31.),
            &names,
            &p.name,
            "Профиль для настройки",
        );
        picker.setToolTip(Some(&NSString::from_str(&p.description)));
        d.bind(&picker, Action::Profile(0));
        if !default {
            let star = d.button(
                root,
                rect(right - 333., 14., 162., 32.),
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
                    "Модель профиля"
                } else if self.discovery.completed.contains_key(&p.runner.executor) {
                    "Модель из профилей"
                } else {
                    "Модель · загрузка…"
                };
                for (x, label) in [
                    (48., "Исполнитель"),
                    (190., title),
                    (width - 148., "Усилие"),
                ] {
                    hint(&pane, rect(x, 19., 150., 18.), label);
                }
                Assignment::draw(
                    &pane,
                    d,
                    (c, &self.discovery),
                    0,
                    "Профиль",
                    &p.runner,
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
                detail,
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
                        rect(47., y + 6., panel - 221., 25.),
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
                let reset = d.button(
                    &pane,
                    rect(width - 157., y + 5., 113., 30.),
                    "Из профиля",
                    Action::Inherit(idx),
                );
                reset.setToolTip(Some(&NSString::from_str(&format!(
                    "Вернуть назначение профиля для {name}"
                ))));
                reset.setEnabled(r.is_some());
                form.reset = Some(reset);
                let mut base = p.runner.clone();
                base.effort.clear();
                let mut row = Assignment::draw(
                    &pane,
                    d,
                    (c, &self.discovery),
                    idx,
                    name,
                    r.unwrap_or(&base),
                    rect(46., y + 6., controls - 118., 28.),
                );
                // Merely opening an inherited row must not pin its values.
                if r.is_none() {
                    row.inherited = Some(base);
                }
                form.extra = Some(row);
                y = top + extra_height;
            }
        }
        self.form = Some(form);
        pane
    }
}
