use super::*;

#[derive(Clone, Copy)]
pub enum AliasCmd {
    New,
    Edit(usize),
    Adopt(usize),
    Save,
    Delete,
}

#[derive(Default)]
pub struct Aliases {
    edit: Option<Edit>,
    pending: bool,
    notice: String,
}

struct Edit {
    existing: bool,
    name: String,
    runner: Runner,
    initial: Runner,
    candidates: Vec<Runner>,
    adopt: Option<Runner>,
    field: Option<Id<NSTextField>>,
    controls: Option<Assignment>,
}

fn candidates(c: &Catalog) -> Vec<Runner> {
    let mut out = Vec::new();
    for profile in &c.profiles {
        for r in std::iter::once(&profile.runner)
            .chain(profile.agents.iter().filter_map(|a| a.runner.as_ref()))
            .chain(&profile.synthesis)
            .chain(&profile.verify)
        {
            if r.alias.is_none() && !out.contains(r) && !c.alias_matches(r).is_empty() {
                out.push(r.clone());
            }
        }
    }
    out
}

fn binding(c: &Catalog, index: usize) -> Result<Option<Runner>, String> {
    if index == 0 {
        return Ok(None);
    }
    let (name, value) = c
        .aliases
        .iter()
        .nth(index - 1)
        .ok_or("Алиас не найден. Обновите настройки.")?;
    let mut r = value.clone();
    r.alias = Some(name.clone());
    Ok(Some(r))
}

fn alias_names(c: &Catalog, initial: &str) -> Vec<String> {
    std::iter::once(initial.to_string())
        .chain(c.aliases.keys().map(|s| format!("@{s}")))
        .collect()
}

impl Edit {
    fn new(c: &Catalog, source: Option<(&String, &Runner)>) -> Self {
        let mut runner = source
            .map(|(_, r)| r)
            .or_else(|| {
                c.profiles
                    .iter()
                    .find(|p| p.name == c.default_profile)
                    .map(|p| &p.runner)
            })
            .cloned()
            .unwrap_or_default();
        runner.alias = None;
        Self {
            existing: source.is_some(),
            name: source.map(|(name, _)| name.clone()).unwrap_or_default(),
            runner: runner.clone(),
            initial: runner,
            candidates: if source.is_some() {
                vec![]
            } else {
                candidates(c)
            },
            adopt: None,
            field: None,
            controls: None,
        }
    }

    fn dirty(&self) -> bool {
        self.runner != self.initial
            || (!self.existing && !self.name.is_empty())
            || self.adopt.is_some()
    }

    fn capture(&mut self, discovery: &Discovery, c: &Catalog) {
        if let Some(field) = &self.field {
            self.name = field.stringValue().to_string();
        }
        if let Some(controls) = &self.controls
            && let Some(mut next) = controls.read()
        {
            if next.executor != self.runner.executor {
                next.model = discovery
                    .names(c, &next.executor)
                    .into_iter()
                    .next()
                    .unwrap_or_default();
            }
            if next.executor != self.runner.executor || next.model != self.runner.model {
                let model = discovery.model(&next, None);
                if !supports(model, &next.effort) {
                    next.effort = model
                        .and_then(|m| m.efforts.iter().find(|e| c.efforts.contains(e)))
                        .cloned()
                        .unwrap_or_default();
                }
            }
            self.runner = next;
        }
    }

    fn uses(&self, c: &Catalog) -> Vec<String> {
        if self.existing {
            c.alias_uses(&self.name)
        } else {
            self.adopt
                .as_ref()
                .map(|r| c.alias_matches(r))
                .unwrap_or_default()
        }
    }
}

impl Aliases {
    pub fn capture(&mut self, editor: &Editor) {
        if let (Some(edit), Ok(c)) = (&mut self.edit, &editor.catalog) {
            edit.capture(&editor.discovery, c);
        }
    }

    pub fn can_leave(&self, mtm: MainThreadMarker) -> bool {
        if self.pending {
            return false;
        }
        if !self.edit.as_ref().is_some_and(Edit::dirty) {
            return true;
        }
        let a = alert(
            mtm,
            "Есть изменения алиаса",
            "Если продолжить, изменения не сохранятся.",
        );
        a.addButtonWithTitle(ns_string!("Остаться"));
        a.addButtonWithTitle(ns_string!("Не сохранять"));
        a.runModal() == NSAlertSecondButtonReturn
    }

    pub fn back(&mut self, mtm: MainThreadMarker) -> bool {
        if !self.can_leave(mtm) {
            return false;
        }
        self.edit.take().is_none()
    }

    pub fn finish(&mut self, editor: &Editor) {
        if !self.pending {
            return;
        }
        self.pending = false;
        if !editor.note.is_empty() {
            self.edit = None;
            self.notice = editor.note.clone();
        }
    }

    pub fn act(
        &mut self,
        mtm: MainThreadMarker,
        editor: &mut Editor,
        cmd: AliasCmd,
    ) -> Result<(), String> {
        if self.pending || editor.busy() {
            return Ok(());
        }
        let c = editor.catalog.as_ref().map_err(Clone::clone)?;
        self.notice.clear();
        match cmd {
            AliasCmd::New => self.edit = Some(Edit::new(c, None)),
            AliasCmd::Edit(i) => {
                self.edit = Some(Edit::new(
                    c,
                    Some(c.aliases.iter().nth(i).ok_or("Алиас не найден.")?),
                ))
            }
            AliasCmd::Adopt(i) => {
                if let Some(edit) = &mut self.edit {
                    edit.adopt = i
                        .checked_sub(1)
                        .and_then(|j| edit.candidates.get(j))
                        .cloned();
                }
            }
            AliasCmd::Delete | AliasCmd::Save => {
                let Some(edit) = &self.edit else {
                    return Ok(());
                };
                let name = edit.name.trim().to_string();
                let runner = edit.runner.clone();
                let adopt = edit.adopt.clone();
                let uses = edit.uses(c);
                let remove = matches!(cmd, AliasCmd::Delete);
                if name.is_empty() || name.starts_with('@') {
                    return Err("Введите имя без знака @ в начале.".into());
                }
                if !edit.existing && c.aliases.keys().any(|k| k.eq_ignore_ascii_case(&name)) {
                    return Err("Алиас с этим именем уже есть.".into());
                }
                if remove && !uses.is_empty() {
                    return Err("Сначала замените алиас в связанных профилях.".into());
                }
                if !remove {
                    if edit.runner.model.is_empty() {
                        return Err("Для алиаса выберите конкретную модель.".into());
                    }
                    if !supports(editor.discovery.model(&runner, None), &runner.effort) {
                        return Err("Проверьте усилие для выбранной модели.".into());
                    }
                    if edit.existing && !edit.dirty() {
                        self.notice = "Изменений нет".into();
                        return Ok(());
                    }
                }
                if remove || !uses.is_empty() {
                    let title = if remove {
                        format!("Удалить @{name}?")
                    } else {
                        format!("Обновить профили ({})?", uses.len())
                    };
                    let msg = if remove {
                        "Связанных профилей нет.".into()
                    } else {
                        format!(
                            "@{name}  →  {}\n\n{}\n\nИзменения применятся к следующим запускам RevMux.",
                            runner_name(&runner),
                            uses.join("\n")
                        )
                    };
                    let dialog = alert(mtm, &title, &msg);
                    dialog.addButtonWithTitle(if remove {
                        ns_string!("Удалить")
                    } else {
                        ns_string!("Применить")
                    });
                    dialog.addButtonWithTitle(ns_string!("Отмена"));
                    if dialog.runModal() != NSAlertFirstButtonReturn {
                        return Ok(());
                    }
                }
                self.pending = true;
                editor.note.clear();
                let current = editor
                    .draft
                    .as_ref()
                    .map(|p| p.name.clone())
                    .unwrap_or_default();
                let catalog = c.clone();
                editor.begin(
                    current,
                    if remove {
                        "Алиас удалён"
                    } else {
                        "Алиас сохранён"
                    },
                    move || {
                        if remove {
                            catalog.delete_alias(&name)
                        } else {
                            catalog.save_alias(&name, &runner, adopt.as_ref())
                        }
                    },
                );
            }
        }
        Ok(())
    }

    pub fn draw(
        &mut self,
        editor: &Editor,
        root: &NSView,
        d: &Delegate,
        w: f64,
        h: f64,
    ) -> Id<NSView> {
        d.back(
            root,
            if self.edit.is_some() {
                "Алиасы"
            } else {
                "Обзор"
            },
        );
        let Ok(c) = &editor.catalog else {
            return scroll(root, rect(0., 60., w, h - 60.), 0.);
        };
        let Some(edit) = self.edit.as_mut() else {
            text(
                root,
                rect(134., 15., w - 340., 32.),
                "Глобальные алиасы",
                20.,
                true,
            );
            d.button(
                root,
                rect(w - 193., 12., 168., 33.),
                "Новый алиас",
                Action::Alias(AliasCmd::New),
            );
            let list = scroll(
                root,
                rect(0., 66., w, h - 66.),
                56. + c.aliases.len() as f64 * 89.,
            );
            let width = list.bounds().size.width;
            hint(
                &list,
                rect(29., 2., width - 56., 24.),
                if self.notice.is_empty() {
                    "Измените модель один раз. Studio обновит все связанные профили."
                } else {
                    &self.notice
                },
            );
            if c.aliases.is_empty() {
                text(
                    &list,
                    rect(30., 64., width - 60., 27.),
                    "Один алиас для нескольких профилей",
                    17.,
                    true,
                );
                hint(
                    &list,
                    rect(30., 101., width - 60., 21.),
                    "Например, «Основной» для проверки кода и «Быстрый» для документации.",
                );
            }
            for (i, (name, r)) in c.aliases.iter().enumerate() {
                let y = 36. + 89. * i as f64;
                let area = rect(25., y, width - 50., 80.);
                group(&list, area);
                text(
                    &list,
                    rect(42., y + 8., width - 251., 21.),
                    &format!("@{name}"),
                    15.,
                    true,
                );
                hint(
                    &list,
                    rect(42., y + 33., width - 230., 19.),
                    &runner_name(r),
                );
                let uses = c.alias_uses(name);
                let names = uses
                    .iter()
                    .map(|s| s.rsplit_once(" · ").map_or(s.as_str(), |(_, n)| n))
                    .collect::<Vec<_>>()
                    .join(", ");
                hint(
                    &list,
                    rect(42., y + 54., width - 84., 19.),
                    if names.is_empty() {
                        "Нет привязок. Выберите алиас в профиле или у линзы."
                    } else {
                        &names
                    },
                );
                hint(
                    &list,
                    rect(width - 195., y + 21., 145., 20.),
                    &format!("Профилей  {}     ›", uses.len()),
                )
                .setAlignment(NSTextAlignment::Right);
                let hit = d.hit(
                    &list,
                    area,
                    &format!("Изменить @{name} · {} · {names}", runner_name(r)),
                    Action::Alias(AliasCmd::Edit(i)),
                );
                if !uses.is_empty() {
                    hit.setToolTip(Some(&NSString::from_str(&uses.join("\n"))));
                }
            }
            return list;
        };
        text(
            root,
            rect(136., 15., w - 344., 31.),
            if edit.existing {
                "Изменить алиас"
            } else {
                "Новый алиас"
            },
            19.,
            true,
        );
        let save = d.button(
            root,
            rect(w - 168., 12., 143., 32.),
            "Сохранить",
            Action::Alias(AliasCmd::Save),
        );
        save.setEnabled(!self.pending);
        let uses = edit.uses(c);
        let pane = scroll(
            root,
            rect(0., 56., w, h - 56.),
            (if edit.existing { 235. } else { 331. }) + uses.len() as f64 * 23.,
        );
        let width = pane.bounds().size.width;
        hint(&pane, rect(30., 7., 250., 20.), "Имя алиаса");
        let name = input(
            &pane,
            rect(30., 31., width - 60., 26.),
            &edit.name,
            "Имя алиаса",
        );
        name.setPlaceholderString(Some(ns_string!("Например, Основной")));
        name.setEnabled(!edit.existing && !self.pending);
        edit.field = Some(name);
        group(&pane, rect(26., 82., width - 52., 79.));
        for (x, key) in [
            (44., "Исполнитель"),
            (169., "Модель"),
            (width - 143., "Усилие"),
        ] {
            hint(&pane, rect(x, 94., 138., 18.), key);
        }
        edit.controls = Some(Assignment::draw(
            &pane,
            d,
            (c, &editor.discovery),
            usize::MAX,
            "Алиас",
            (&edit.runner, None),
            rect(42., 116., width - 84., 28.),
        ));
        if !edit.existing {
            text(
                &pane,
                rect(30., 184., width - 60., 23.),
                "Привязать совпадения",
                15.,
                true,
            );
            let list = std::iter::once("Не привязывать автоматически".to_string())
                .chain(edit.candidates.iter().map(runner_name))
                .collect::<Vec<_>>();
            let pick = edit
                .adopt
                .as_ref()
                .map(runner_name)
                .unwrap_or_else(|| list[0].clone());
            let menu = popup(
                &pane,
                rect(27., 210., width - 54., 30.),
                &list,
                &pick,
                "Какое назначение заменить этим алиасом",
            );
            d.bind(&menu, Action::Alias(AliasCmd::Adopt(0)));
            let scope = if editor.target.project.is_some() {
                "выбранного проекта"
            } else {
                "личного каталога"
            };
            hint(
                &pane,
                rect(30., 246., width - 60., 21.),
                &format!(
                    "Выберите прежнее назначение. Поиск точных совпадений в профилях {scope}."
                ),
            );
        } else {
            let delete = d.button(
                &pane,
                rect(width - 174., 180., 147., 30.),
                "Удалить алиас",
                Action::Alias(AliasCmd::Delete),
            );
            delete.setEnabled(uses.is_empty() && !self.pending);
            if !uses.is_empty() {
                delete.setToolTip(Some(ns_string!(
                    "Сначала замените алиас в связанных профилях"
                )));
            }
        }
        let y = if edit.existing { 182. } else { 278. };
        let label = if self.pending {
            "Проверяю и записываю…".into()
        } else if !self.notice.is_empty() {
            self.notice.clone()
        } else if !edit.existing && edit.adopt.is_some() {
            format!("Будут изменены профили ({})", uses.len())
        } else {
            format!("Связанные профили ({})", uses.len())
        };
        text(&pane, rect(30., y, width - 220., 25.), &label, 15., true);
        for (i, usage) in uses.iter().enumerate() {
            hint(
                &pane,
                rect(31., y + 31. + 23. * i as f64, width - 62., 21.),
                usage,
            );
        }
        pane
    }
}

pub(super) fn picker(
    parent: &NSView,
    d: &Delegate,
    c: &Catalog,
    idx: usize,
    r: &Runner,
    area: NSRect,
    name: &str,
) {
    let options = alias_names(c, "Вручную");
    let current = r
        .alias
        .as_ref()
        .map(|s| format!("@{s}"))
        .unwrap_or_else(|| options[0].clone());
    let menu = popup(parent, area, &options, &current, &format!("{name}, алиас"));
    menu.setToolTip(Some(&NSString::from_str(&format!(
        "{name} · {current}. Выберите «Вручную», чтобы отвязать назначение."
    ))));
    d.bind(&menu, Action::UseAlias(idx, 0));
}

pub(super) fn choose(
    c: &Catalog,
    p: &mut Profile,
    index: usize,
    option: usize,
) -> Result<(), String> {
    let choice = binding(c, option)?;
    if index == 0 {
        if let Some(r) = choice {
            p.runner = r;
        } else {
            p.runner.alias = None;
        }
    } else {
        let target = match index {
            1 => &mut p.synthesis,
            2 => &mut p.verify,
            n => &mut p.agents.get_mut(n - 3).ok_or("Участник не найден.")?.runner,
        };
        if let Some(r) = choice {
            *target = Some(r);
        } else if let Some(r) = target {
            r.alias = None;
        }
    }
    Ok(())
}

// RevMux assigns a model to a participant, so a lens may need a separate participant.
fn apply_lens(
    p: &mut Profile,
    lens: &str,
    member: Option<usize>,
    mut runner: Option<Runner>,
    manual: bool,
) -> usize {
    let mut color = "cyan".to_owned();
    if let Some(i) = member {
        let agent = &mut p.agents[i];
        if manual {
            runner = agent.runner.clone();
            if let Some(r) = &mut runner {
                r.alias = None;
            }
        }
        if agent.lenses.iter().all(|l| l == lens) || (!manual && agent.runner == runner) {
            agent.runner = runner;
            return i;
        }
        agent.lenses.retain(|l| l != lens);
        color = agent.color.clone();
    }
    let mut name = lens.to_owned();
    let mut n = 2;
    while p.agents.iter().any(|a| a.name == name) {
        name = format!("{lens}-{n}");
        n += 1;
    }
    p.agents.push(Agent {
        name,
        lenses: vec![lens.into()],
        color,
        runner,
    });
    p.agents.len() - 1
}

impl Editor {
    pub fn lenses(&self, mtm: MainThreadMarker) -> Result<crate::Documents, String> {
        crate::Documents::lenses(
            mtm,
            self.catalog.as_ref().map_err(Clone::clone)?.clone(),
            self.target.clone(),
        )
    }

    pub fn assign_lens(
        &mut self,
        mtm: MainThreadMarker,
        c: &Catalog,
        lens: &str,
    ) -> Result<bool, String> {
        if !c.lenses.iter().any(|s| s == lens) {
            return Err("Линза не найдена.".into());
        }
        let help = "Выберите назначение. Для ручной настройки откроется строка участника с выбором исполнителя, модели и усилия. Изменения нужно сохранить в профиле.";
        let dialog = alert(mtm, &format!("Назначить линзу «{lens}»"), help);
        let view = canvas(mtm, rect(0., 0., 365., 90.));
        let profiles = c
            .profiles
            .iter()
            .map(|p| p.name.clone())
            .collect::<Vec<_>>();
        let selected_profile = self
            .draft
            .as_ref()
            .map(|p| p.name.as_str())
            .filter(|p| profiles.iter().any(|s| s == p))
            .unwrap_or(&c.default_profile);
        text(&view, rect(0., 10., 95., 19.), "Профиль", 13., false);
        let profile = popup(
            &view,
            rect(92., 4., 270., 28.),
            &profiles,
            selected_profile,
            "Профиль для линзы",
        );
        let mut options = alias_names(c, INHERIT);
        options.push("Выбрать модель вручную…".into());
        text(&view, rect(0., 52., 95., 19.), "Модель", 13., false);
        let aliases = popup(
            &view,
            rect(92., 46., 270., 28.),
            &options,
            &options[0],
            "Модель линзы",
        );
        dialog.setAccessoryView(Some(&view));
        dialog.addButtonWithTitle(ns_string!("Продолжить"));
        dialog.addButtonWithTitle(ns_string!("Отмена"));
        if dialog.runModal() != NSAlertFirstButtonReturn {
            return Ok(false);
        }
        let choice = aliases.indexOfSelectedItem() as usize;
        let manual = choice == options.len() - 1;
        let runner = if manual { None } else { binding(c, choice)? };
        let mut chosen = c
            .profiles
            .iter()
            .find(|p| p.name == selected(&profile))
            .cloned()
            .ok_or("Выберите профиль.")?;
        let members: Vec<_> = chosen
            .agents
            .iter()
            .enumerate()
            .filter(|(_, a)| a.lenses.iter().any(|l| l == lens))
            .map(|(i, _)| i)
            .collect();
        let member = if members.len() > 1 {
            let a = alert(
                mtm,
                "Кого изменить?",
                "Эта линза есть у нескольких участников. Назначения остальных сохранятся.",
            );
            let names: Vec<_> = members
                .iter()
                .map(|i| chosen.agents[*i].name.clone())
                .collect();
            let view = canvas(mtm, rect(0., 0., 300., 33.));
            let menu = popup(
                &view,
                rect(0., 0., 300., 30.),
                &names,
                &names[0],
                "Участник с этой линзой",
            );
            a.setAccessoryView(Some(&view));
            a.addButtonWithTitle(ns_string!("Продолжить"));
            a.addButtonWithTitle(ns_string!("Отмена"));
            if a.runModal() != NSAlertFirstButtonReturn {
                return Ok(false);
            }
            Some(
                *members
                    .get(menu.indexOfSelectedItem() as usize)
                    .ok_or("Выберите участника.")?,
            )
        } else {
            members.first().copied()
        };
        let old = chosen.clone();
        let index = apply_lens(&mut chosen, lens, member, runner, manual);
        if chosen.agents.len() > old.agents.len() {
            let a = alert(
                mtm,
                "Добавить отдельное назначение?",
                &format!(
                    "В профиле «{}» появится участник «{}». RevMux отправит ему отдельный запрос. Остальные линзы сохранят свои назначения.",
                    chosen.name, chosen.agents[index].name
                ),
            );
            a.addButtonWithTitle(ns_string!("Добавить в черновик"));
            a.addButtonWithTitle(ns_string!("Отмена"));
            if a.runModal() != NSAlertFirstButtonReturn {
                return Ok(false);
            }
        }
        self.note = if manual {
            "Выберите исполнителя, модель и усилие в открытой строке".into()
        } else if old == chosen {
            "Линза уже назначена".into()
        } else {
            String::new()
        };
        self.expanded = Some(index + 3);
        self.catalog = Ok(c.clone());
        self.draft = Some(chosen);
        self.form = None;
        self.advanced = false;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn runner(alias: &str) -> Runner {
        Runner {
            alias: Some(alias.into()),
            executor: "codex".into(),
            model: "test".into(),
            effort: "high".into(),
        }
    }
    #[test]
    fn one_lens_gets_its_own_alias_without_reassigning_its_peers() {
        let mut p = Profile {
            name: "p".into(),
            runner: runner("base"),
            description: String::new(),
            source: "user".into(),
            synthesis: None,
            verify: None,
            agents: vec![Agent {
                name: "bugs".into(),
                lenses: vec!["bugs".into(), "tests".into()],
                runner: Some(runner("ordinary")),
                color: "green".into(),
            }],
        };
        assert_eq!(
            apply_lens(&mut p, "bugs", Some(0), Some(runner("deep")), false),
            1
        );
        assert_eq!(p.agents[0].lenses, ["tests"]);
        assert_eq!(p.agents[0].runner, Some(runner("ordinary")));
        assert_eq!(p.agents[1].name, "bugs-2");
        assert_eq!(p.agents[1].runner, Some(runner("deep")));
        assert_eq!(
            apply_lens(&mut p, "bugs", Some(1), Some(runner("deep")), false),
            1
        );
        assert_eq!(apply_lens(&mut p, "bugs", Some(1), None, false), 1);
        assert!(p.agents[1].runner.is_none());
        assert_eq!(
            apply_lens(&mut p, "docs", None, Some(runner("other")), false),
            2
        );
        assert_eq!(p.agents.len(), 3);
        p.agents[0].lenses.push("docs".into());
        assert_eq!(apply_lens(&mut p, "docs", Some(0), None, true), 3);
        assert_eq!(p.agents[0].runner, Some(runner("ordinary")));
        assert_eq!(p.agents[2].runner, Some(runner("other")));
        assert_eq!(p.agents[3].runner.as_ref().unwrap().alias, None);
        assert_eq!(p.agents[3].runner.as_ref().unwrap().model, "test");
        p.agents[0].runner = None;
        p.agents[0].lenses.push("impl".into());
        assert_eq!(apply_lens(&mut p, "impl", Some(0), None, true), 4);
        assert_eq!(p.agents[0].lenses, ["tests"]);
        assert!(p.agents[4].runner.is_none());
    }

    #[test]
    fn manual_lens_keeps_the_other_lens_on_the_shared_model_after_cli_reload() {
        let tmp = tempfile::tempdir().unwrap();
        let target = Target {
            config_dir: tmp.path().canonicalize().unwrap(),
            cli: "/opt/homebrew/bin/revmux".into(),
            project: None,
        };
        let dir = target.config_dir.join("prompts/profiles");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("pair.md"),
            "---\nmodel: codex/gpt-6.3-astra:high\nagents:\n  - {name: pair, lenses: [bugs, impl]}\n---\nCheck the changes.\n",
        )
        .unwrap();
        let pair = |c: &Catalog| {
            c.profiles
                .iter()
                .find(|p| p.name == "pair")
                .unwrap()
                .clone()
        };
        let c = target.load().unwrap();
        let old = pair(&c).runner;
        c.save_alias("shared", &old, Some(&old)).unwrap();
        let c = target.load().unwrap();
        let mut p = pair(&c);
        assert_eq!(p.runner.alias.as_deref(), Some("shared"));
        let index = apply_lens(&mut p, "bugs", Some(0), None, true);
        let separate = Runner {
            alias: None,
            executor: "agy".into(),
            model: "gemini-4-neon".into(),
            effort: "high".into(),
        };
        p.agents[index].runner = Some(separate.clone());
        c.save("pair", &p).unwrap();
        let saved = pair(&target.load().unwrap());
        assert_eq!(saved.runner, p.runner);
        assert_eq!(saved.agents.len(), 2);
        assert_eq!(saved.agents[0].lenses, ["impl"]);
        assert!(saved.agents[0].runner.is_none());
        assert_eq!(saved.agents[1].lenses, ["bugs"]);
        assert_eq!(saved.agents[1].runner, Some(separate));
    }
}
