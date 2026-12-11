use crate::{Action, Delegate, ui::*};
use objc2::MainThreadOnly;
use objc2_app_kit::*;
use objc2_foundation::{MainThreadMarker, NSRect, NSString, ns_string};
use revmux_mac::profiles::{Agent, Catalog, Profile, Runner, Target};
use std::path::PathBuf;

const INHERIT: &str = "По профилю";
const AUTO: &str = "Авто";
const ROW: f64 = 55.;

pub struct Editor {
    target: Target,
    catalog: Result<Catalog, String>,
    pub draft: Option<Profile>,
    form: Option<Form>,
    note: String,
    expanded: Option<usize>,
}

struct Form {
    base: Assignment,
    extra: Option<Assignment>,
    name: Option<Id<NSTextField>>,
    save: Id<NSButton>,
    status: Id<NSTextField>,
}

struct Assignment {
    original: String,
    executor: Id<NSPopUpButton>,
    model: Id<NSComboBox>,
    effort: Id<NSPopUpButton>,
}

fn models(c: &Catalog, executor: &str) -> Vec<String> {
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
    names
}

impl Assignment {
    fn read(&self) -> Option<Runner> {
        let executor = selected(&self.executor);
        if executor == INHERIT {
            return None;
        }
        let effort = selected(&self.effort);
        Some(Runner {
            executor,
            model: self.model.stringValue().to_string().trim().to_owned(),
            effort: if effort == AUTO {
                String::new()
            } else {
                effort
            },
        })
    }

    fn draw(
        parent: &NSView,
        d: &Delegate,
        catalog: &Catalog,
        index: usize,
        name: &str,
        runner: Option<&Runner>,
        area: NSRect,
    ) -> Self {
        let x = area.origin.x;
        let y = area.origin.y;
        let w = area.size.width;
        let mut executors = catalog.executors.clone();
        if index != 0 {
            executors.insert(0, INHERIT.into());
        }
        let harness = runner.map_or(INHERIT, |r| r.executor.as_str());
        let executor = popup(
            parent,
            rect(x, y, 135., 27.),
            &executors,
            harness,
            &format!("{name}, исполнитель"),
        );
        d.bind(&executor, Action::ChangeRunner(index));
        let model = NSComboBox::initWithFrame(
            NSComboBox::alloc(d.mtm()),
            rect(x + 142., y + 2., w - 255., 24.),
        );
        for value in models(catalog, harness) {
            // Strings are retained by this non-data-source combo box.
            unsafe { model.addItemWithObjectValue(&NSString::from_str(&value)) };
        }
        model.setStringValue(&NSString::from_str(runner.map_or("", |r| &r.model)));
        model.setPlaceholderString(Some(if runner.is_some() {
            ns_string!("Модель исполнителя")
        } else {
            ns_string!("Как в профиле")
        }));
        model.setToolTip(Some(ns_string!(
            "Выберите модель из профилей или введите идентификатор"
        )));
        model.setEnabled(runner.is_some());
        model.setAccessibilityLabel(Some(&NSString::from_str(&format!("{name}, модель"))));
        parent.addSubview(&model);
        let mut efforts = vec![AUTO.to_string()];
        efforts.extend(catalog.efforts.iter().cloned());
        let level = runner
            .filter(|r| !r.effort.is_empty())
            .map_or(AUTO, |r| &r.effort);
        let effort = popup(
            parent,
            rect(x + w - 106., y, 106., 27.),
            &efforts,
            level,
            &format!("{name}, усилие"),
        );
        effort.setEnabled(runner.is_some());
        Self {
            original: harness.into(),
            executor,
            model,
            effort,
        }
    }
}

impl Editor {
    pub fn new(target: Target) -> Self {
        let catalog = target.load();
        let draft = catalog
            .as_ref()
            .ok()
            .and_then(|c| {
                c.profiles
                    .iter()
                    .find(|p| p.name == c.default_profile)
                    .or_else(|| c.profiles.first())
            })
            .cloned();
        Self {
            target,
            catalog,
            draft,
            form: None,
            expanded: None,
            note: String::new(),
        }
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
        let (Some(form), Some(p)) = (&self.form, &mut self.draft) else {
            return;
        };
        if let Some(r) = form.base.read() {
            p.runner = r;
        }
        if let (Some(idx), Some(row)) = (self.expanded, &form.extra) {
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

    pub fn indicate(&mut self) {
        self.capture();
        let Some(form) = &self.form else { return };
        let dirty = self.dirty();
        if form.save.isEnabled() != dirty {
            form.save.setEnabled(dirty);
            form.status.setStringValue(&NSString::from_str(if dirty {
                "Не сохранено"
            } else {
                ""
            }));
        }
    }

    fn load(&mut self, name: &str, note: &str) {
        *self = Self::new(self.target.clone());
        if let Ok(c) = &self.catalog
            && let Some(p) = c.profiles.iter().find(|p| p.name == name)
        {
            self.draft = Some(p.clone());
            self.note = note.to_string();
        }
    }

    pub fn act(&mut self, mtm: MainThreadMarker, action: Action) -> Result<(), String> {
        self.note.clear();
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
                Action::Reload => self.load(&name, "Настройки перечитаны"),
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
            Action::Expand(idx) => self.expanded = (self.expanded != Some(idx)).then_some(idx),
            Action::ChangeRunner(idx) => {
                let effort = p.runner.effort.clone();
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
                if let Some(r) = runner
                    && previous.is_none_or(|v| v.original != r.executor)
                {
                    r.model = models(c, &r.executor)
                        .into_iter()
                        .next()
                        .unwrap_or_default();
                    if idx != 0 && r.effort.is_empty() {
                        r.effort = effort;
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
                    "Назначить базовую модель всем участникам?",
                    "Участники будут наследовать исполнителя, модель и усилие профиля. Назначения этапов сохранятся.",
                );
                a.addButtonWithTitle(ns_string!("Назначить"));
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
                    c.save(&name, &copy)?;
                    self.load(&copy.name, "Копия создана");
                }
            }
            Action::Default => {
                if dirty {
                    return Err("Сначала сохраните изменения в профиле.".into());
                }
                c.set_default(&name)?;
                self.load(&name, "Профиль выбран по умолчанию");
            }
            Action::Save => {
                if !dirty {
                    self.note = "Изменений нет".into();
                    return Ok(());
                }
                c.save(&name, p)?;
                self.load(&name, "Сохранено и проверено в RevMux");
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
    pub fn draw(
        &mut self,
        root: &NSView,
        d: &Delegate,
        w: f64,
        h: f64,
    ) -> (Id<NSView>, Id<NSView>) {
        self.form = None;
        let project = self.target.project.as_ref();
        let dir = project
            .map(|p| p.join(".revmux"))
            .unwrap_or_else(|| self.target.config_dir.clone());
        let scope = project
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str())
            .unwrap_or("Мои профили");
        hint(root, rect(22., TOP + 6., SIDE - 70., 18.), scope)
            .setToolTip(Some(&NSString::from_str(&dir.to_string_lossy())));
        d.icon(
            root,
            rect(SIDE - 46., TOP, 32., 28.),
            "arrow.clockwise",
            "Обновить профили",
            Action::Reload,
        );
        let list = self.catalog.as_ref().map(|c| c.profiles.len()).unwrap_or(0);
        let side = scroll(
            root,
            rect(0., TOP + 33., SIDE, h - TOP - 91.),
            list as f64 * 38. + 12.,
        );
        let (title, action) = if project.is_some() {
            ("К моим профилям", Action::Global)
        } else {
            ("Открыть проект…", Action::Project)
        };
        let folder = d.button(root, rect(14., h - 47., SIDE - 28., 31.), title, action);
        folder.setBordered(false);
        folder.setAlignment(NSTextAlignment::Left);
        if let Some(icon) =
            NSImage::imageWithSystemSymbolName_accessibilityDescription(ns_string!("folder"), None)
        {
            folder.setImage(Some(&icon));
            folder.setImagePosition(NSCellImagePosition::ImageLeading);
        }
        folder.setToolTip(Some(&NSString::from_str(&dir.to_string_lossy())));
        let width = w - SIDE - 1.;
        let (Ok(c), Some(p)) = (&self.catalog, &self.draft) else {
            let pane = scroll(root, rect(SIDE + 1., 0., width, h), 210.);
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
            return (side, pane);
        };
        let sw = side.bounds().size.width;
        for (i, item) in c.profiles.iter().enumerate() {
            let y = 3. + 38. * i as f64;
            let active = item.name == p.name;
            let area = rect(12., y, sw - 24., 35.);
            if active {
                fill(
                    &side,
                    area,
                    &NSColor::controlAccentColor().colorWithAlphaComponent(0.15),
                    8.,
                );
            }
            let t = text(
                &side,
                rect(24., y + 8., sw - 65., 21.),
                &item.name,
                14.,
                active,
            );
            if active {
                t.setTextColor(Some(&NSColor::controlAccentColor()));
            }
            let mut label = item.name.clone();
            if item.name == c.default_profile {
                text(&side, rect(sw - 40., y + 8., 23., 20.), "★", 14., false)
                    .setTextColor(Some(&NSColor::systemOrangeColor()));
                label.push_str(", по умолчанию");
            }
            d.hit(&side, area, &label, Action::Profile(i))
                .setToolTip(Some(&NSString::from_str(&format!(
                    "{label} · {}",
                    runner_name(&item.runner)
                ))));
        }
        let dirty = self.dirty();
        let default = p.name == c.default_profile;
        let right = w - 29.;
        let title = text(
            root,
            rect(SIDE + 32., 19., width - 377., 35.),
            &p.name,
            23.,
            true,
        );
        title.setToolTip(Some(&NSString::from_str(&p.description)));
        let star = d.icon(
            root,
            rect(right - 206., 20., 35., 31.),
            if default { "star.fill" } else { "star" },
            if default {
                "Профиль по умолчанию"
            } else {
                "Сделать профилем по умолчанию"
            },
            Action::Default,
        );
        star.setEnabled(!default);
        if default {
            star.setContentTintColor(Some(&NSColor::systemOrangeColor()));
        }
        d.icon(
            root,
            rect(right - 164., 20., 35., 31.),
            "doc.on.doc",
            "Создать копию",
            Action::Copy,
        );
        let save = d.button(
            root,
            rect(right - 117., 19., 117., 32.),
            "Сохранить",
            Action::Save,
        );
        save.setEnabled(dirty);
        save.setBezelColor(Some(&NSColor::controlAccentColor()));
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
        let caption = if !self.note.is_empty() {
            self.note.as_str()
        } else if dirty {
            "Не сохранено"
        } else {
            source
        };
        let status = hint(root, rect(SIDE + 33., 52., width - 70., 18.), caption);
        status.setToolTip(Some(&NSString::from_str(&dir.to_string_lossy())));
        let extra_height = match self.expanded {
            Some(1 | 2) => 56.,
            Some(_) => 100.,
            None => 0.,
        };
        let height = 332. + p.agents.len() as f64 * ROW + extra_height;
        let pane = scroll(root, rect(SIDE + 1., 82., width, h - 82.), height);
        let width = pane.bounds().size.width;
        let panel = width - 60.;
        let controls = panel - 32.;
        let mut form = Form {
            base: {
                group(&pane, rect(30., 6., panel, 79.));
                for (x, label) in [
                    (48., "Исполнитель"),
                    (190., "Модель профиля"),
                    (width - 149., "Усилие"),
                ] {
                    hint(&pane, rect(x, 19., 150., 18.), label);
                }
                Assignment::draw(
                    &pane,
                    d,
                    c,
                    0,
                    "Профиль",
                    Some(&p.runner),
                    rect(46., 41., controls, 27.),
                )
            },
            name: None,
            extra: None,
            save,
            status,
        };
        text(&pane, rect(32., 114., 210., 22.), "Участники", 16., true);
        if p.agents.iter().any(|a| a.runner.is_some()) {
            let reset = d.button(
                &pane,
                rect(width - 230., 108., 153., 30.),
                "Снять исключения",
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
                y += 26.;
                text(&pane, rect(32., y, 290., 24.), "После поиска", 16., true);
                y += 32.;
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
            let label = r.map(runner_name).unwrap_or_else(|| INHERIT.into());
            let summary = if let Some(a) = agent {
                let lenses = a.lenses.join(", ");
                text(&pane, rect(48., y + 8., panel * 0.47, 21.), name, 14., true);
                hint(&pane, rect(48., y + 29., panel * 0.47, 18.), &lenses);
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
                    width - panel * 0.48 - 78.,
                    y + row_h / 2. - 9.,
                    panel * 0.48,
                    20.,
                ),
                &label,
                13.,
                false,
            );
            value.setAlignment(NSTextAlignment::Right);
            if r.is_none() {
                value.setTextColor(Some(&NSColor::secondaryLabelColor()));
            }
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
                &summary,
                Action::Expand(idx),
            );
            y += row_h;
            if expanded {
                let top = y;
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
                form.extra = Some(Assignment::draw(
                    &pane,
                    d,
                    c,
                    idx,
                    name,
                    r,
                    rect(46., y + 6., controls, 28.),
                ));
                y = top + extra_height;
            }
        }
        self.form = Some(form);
        (side, pane)
    }
}
