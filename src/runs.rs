use crate::{
    Action, Delegate,
    display::*,
    stats::data::{self, PHASES, Round},
    ui::*,
};
use objc2::MainThreadOnly;
use objc2_app_kit::*;
use objc2_foundation::{NSDate, NSString, NSURL, ns_string};
use revmux_mac::{
    accounting::Bill,
    history,
    metrics::Step,
    monitor::{Agent, Run, Snapshot, State},
};
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
    thread,
};

pub struct Runs {
    pub snapshot: Snapshot,
    pub events_open: bool,
    roots: Sender<Option<PathBuf>>,
    updates: Receiver<Snapshot>,
    selected: Option<PathBuf>,
    pub filter: Option<PathBuf>,
    pub rounds: Vec<Round>,
    clocks: Vec<(Id<NSTextField>, i64)>,
}

impl Runs {
    pub fn new(paths: Vec<PathBuf>, home: PathBuf, persist: bool) -> Self {
        let filter = paths.first().and_then(|p| p.canonicalize().ok());
        let (roots, added) = mpsc::channel();
        let (tx, updates) = mpsc::sync_channel(1);
        thread::spawn(move || history::observe(home, paths, persist, added, tx));
        Self {
            roots,
            updates,
            snapshot: Snapshot::default(),
            events_open: false,
            selected: None,
            filter,
            clocks: vec![],
            rounds: vec![],
        }
    }

    pub fn add_root(&self, root: PathBuf) {
        let _ = self.roots.send(Some(root));
    }

    pub fn focus_archive(&mut self, root: PathBuf) {
        self.filter = Some(root.canonicalize().unwrap_or(root));
        self.selected = None;
        if let Some(dir) = &self.filter {
            self.add_root(dir.clone());
        }
    }

    pub fn show_all(&mut self) {
        let _ = self.roots.send(None);
        self.filter = None;
        self.selected = None;
    }

    fn visible(&self, r: &Run) -> bool {
        self.filter
            .as_deref()
            .is_none_or(|p| r.dir.parent().and_then(|t| t.parent()) == Some(p))
    }

    pub fn update(&mut self) -> bool {
        let now = now_ms();
        for (label, start) in &self.clocks {
            label.setStringValue(&NSString::from_str(&elapsed(
                now.saturating_sub(*start).max(0) as u64,
            )));
        }
        match self.updates.try_recv() {
            Ok(next) if next != self.snapshot => {
                self.rounds = data::rounds(&next.runs);
                self.snapshot = next;
                true
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                let stopped = Snapshot {
                    runs: vec![],
                    warnings: vec!["Наблюдение остановлено. Перезапустите приложение.".into()],
                };
                if self.snapshot == stopped {
                    return false;
                }
                self.rounds.clear();
                self.snapshot = stopped;
                true
            }
            _ => false,
        }
    }

    pub fn select(&mut self, index: usize) {
        self.events_open = false;
        self.selected = self.snapshot.runs.get(index).map(|r| r.dir.clone());
    }

    pub fn current(&self) -> Option<&Run> {
        self.snapshot
            .runs
            .iter()
            .find(|r| self.visible(r) && Some(&r.dir) == self.selected.as_ref())
    }

    pub fn reveal(&self) {
        if let Some(r) = self.current() {
            let url = NSURL::fileURLWithPath_isDirectory(
                &NSString::from_str(&r.dir.to_string_lossy()),
                true,
            );
            NSWorkspace::sharedWorkspace().openURL(&url);
        }
    }

    pub fn open(&self, file: &str) -> bool {
        let Some(run) = self.current() else {
            return false;
        };
        let path = run.dir.join(file);
        if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
            return false;
        }
        let Some(name) = path.to_str() else {
            return false;
        };
        // Always open Markdown as plain text.
        #[allow(deprecated)]
        NSWorkspace::sharedWorkspace().openFile_withApplication(
            &NSString::from_str(name),
            Some(&NSString::from_str("/System/Applications/TextEdit.app")),
        )
    }

    fn warning(&self, root: &NSView, y: f64, w: f64) -> f64 {
        let Some(first) = self.snapshot.warnings.first() else {
            return 0.;
        };
        let label = text(root, rect(30., y, w - 60., 22.), first, 13., true);
        label.setTextColor(Some(&NSColor::systemOrangeColor()));
        label.setToolTip(Some(&NSString::from_str(
            &self.snapshot.warnings.join("\n"),
        )));
        30.
    }

    pub fn list(
        &mut self,
        root: &NSView,
        d: &Delegate,
        w: f64,
        h: f64,
        history: bool,
    ) -> Id<NSView> {
        self.clocks.clear();
        let rows: Vec<_> = self
            .snapshot
            .runs
            .iter()
            .enumerate()
            .filter(|(_, r)| self.visible(r) && (history || r.state == State::Running))
            .collect();
        let mut top = if history {
            d.back(root, "Обзор");
            text(root, rect(131., 17., w - 470., 28.), "История", 19., true);
            stats_button(root, d, w - 335., 13.);
            d.button(
                root,
                rect(w - 200., 13., 176., 32.),
                "Открыть архив…",
                Action::Archive,
            );
            64.
        } else {
            fill(
                root,
                rect(30., 94., w - 60., 1.),
                &NSColor::separatorColor(),
                0.,
            );
            text(
                root,
                rect(30., 119., w - 300., 30.),
                "Активные ревью",
                21.,
                true,
            );
            stats_button(root, d, w - 263., 115.);
            let b = d.button(
                root,
                rect(w - 126., 115., 97., 31.),
                "История",
                Action::History,
            );
            b.setBordered(false);
            b.setAlignment(NSTextAlignment::Right);
            b.setContentTintColor(Some(&NSColor::controlAccentColor()));
            if let Some(image) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str("clock.arrow.circlepath"),
                None,
            ) {
                b.setImage(Some(&image));
                b.setImagePosition(NSCellImagePosition::ImageLeading);
            }
            162.
        };
        if let Some(dir) = &self.filter {
            let scope = dir
                .parent()
                .filter(|p| p.ends_with(".revmux"))
                .and_then(|p| p.parent())
                .unwrap_or(dir);
            let label = format!(
                "Архив  ·  {}",
                scope.file_name().unwrap_or_default().to_string_lossy()
            );
            hint(root, rect(30., top, w - 242., 21.), &label)
                .setToolTip(Some(&NSString::from_str(&dir.to_string_lossy())));
            d.button(
                root,
                rect(w - 190., top - 7., 164., 30.),
                "Все запуски на Mac",
                Action::ShowAll,
            );
            top += 37.;
        }
        top += self.warning(root, top, w);
        let pane = scroll(
            root,
            rect(0., top, w, h - top),
            rows.len() as f64 * 93. + 14.,
        );
        let width = pane.bounds().size.width;
        if rows.is_empty() {
            let center = (h - top) * 0.45;
            let (title, note) = if history {
                (
                    "Нет прошлых запусков",
                    "Откройте папку задач RevMux, чтобы загрузить историю.",
                )
            } else if self.filter.is_some() {
                (
                    "В архиве нет активных ревью",
                    "Перейдите ко всем запускам на Mac или откройте историю.",
                )
            } else {
                (
                    "Сейчас нет активных ревью",
                    "Запустите RevMux из терминала или Orca. Ход ревью появится здесь.",
                )
            };
            if let Some(icon) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str(if history {
                    "clock"
                } else {
                    "waveform.path.ecg"
                }),
                None,
            ) {
                let img = NSImageView::imageViewWithImage(&icon, d.mtm());
                img.setContentTintColor(Some(&NSColor::controlAccentColor()));
                img.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
                img.setFrame(rect(width / 2. - 27., center - 59., 54., 39.));
                pane.addSubview(&img);
            }
            text(&pane, rect(0., center, width, 25.), title, 18., true)
                .setAlignment(NSTextAlignment::Center);
            hint(&pane, rect(0., center + 34., width, 20.), note)
                .setAlignment(NSTextAlignment::Center);
        }
        for (i, (index, r)) in rows.into_iter().enumerate() {
            let y = i as f64 * 93.;
            let frame = rect(26., y, width - 52., 85.);
            fill(
                &pane,
                frame,
                &NSColor::quaternaryLabelColor().colorWithAlphaComponent(0.042),
                12.,
            );
            let (status, color) = state(r.state);
            fill(&pane, rect(44., y + 28., 9., 9.), &color, 4.5);
            let title = format!("{} / {}", r.task, r.round);
            let origin = project(r);
            let subtitle = format!(
                "{}  ·  {}{}",
                origin,
                r.profile,
                if r.archived_only {
                    "  ·  Сводка"
                } else {
                    ""
                }
            );
            text(
                &pane,
                rect(68., y + 11., width - 342., 22.),
                &title,
                15.,
                true,
            );
            hint(&pane, rect(68., y + 35., width - 342., 18.), &subtitle);
            let active = r.state == State::Running;
            let stage = if active { stage_name(&r.stage) } else { status };
            let detail = if active {
                let done = r.agents.iter().filter(|a| a.status == "Завершён").count();
                format!("Готово {done} из {}", r.agents.len())
            } else {
                r.updated.get(..16).unwrap_or("—").replace('T', "  ")
            };
            let t = text(
                &pane,
                rect(width - 257., y + 12., 178., 20.),
                stage,
                14.,
                true,
            );
            t.setTextColor(Some(&color));
            t.setAlignment(NSTextAlignment::Right);
            hint(&pane, rect(width - 257., y + 35., 178., 18.), &detail)
                .setAlignment(NSTextAlignment::Right);
            hint(&pane, rect(width - 58., y + 18., 20., 28.), "›")
                .setFont(Some(&NSFont::systemFontOfSize(21.)));
            let bill = r.metrics.bill();
            let round = self.rounds.get(index).copied().unwrap_or_default();
            let mut meta = format!(
                "{} ток.    ·    API {}    ·    {}",
                tokens(&bill),
                price(&bill),
                round_label(round)
            );
            if r.metrics.retries > 0 {
                meta.push_str(&format!("   ·   повторов {}", r.metrics.retries));
            }
            let timer = hint(&pane, rect(68., y + 58., 67., 18.), "—");
            time_field(
                &timer,
                r.metrics.started_ms,
                r.metrics.duration_ms,
                active,
                &mut self.clocks,
            );
            hint(&pane, rect(138., y + 58., width - 201., 18.), &meta);
            let hit = d.hit(
                &pane,
                frame,
                &format!("{title} · {subtitle} · {stage} · {detail} · {meta}"),
                Action::Run(index),
            );
            hit.setToolTip(Some(&NSString::from_str(&format!(
                "{title}  ·  {subtitle}\n{}\n{}",
                crate::display::detail(&bill),
                round_hint(round)
            ))));
        }
        pane
    }

    pub fn draw(
        &mut self,
        root: &NSView,
        d: &Delegate,
        w: f64,
        h: f64,
        history: bool,
    ) -> Id<NSView> {
        self.clocks.clear();
        d.back(
            root,
            if history {
                "История"
            } else {
                "Обзор"
            },
        );
        let top = 48. + self.warning(root, 48., w);
        let area = rect(0., top, w, h - top);
        let Some(run) = self.current() else {
            let pane = scroll(root, area, 100.);
            hint(
                &pane,
                rect(30., 24., w - 60., 22.),
                "Данные запуска больше недоступны.",
            );
            return pane;
        };
        let mut events: Vec<_> = run
            .events
            .iter()
            .rev()
            .filter(|line| {
                ![
                    " Работает",
                    " Настроен таймер ожидания",
                    " Изменение состояния",
                    " Получен результат",
                ]
                .iter()
                .any(|part| line.ends_with(part))
            })
            .take(8)
            .collect();
        if events.is_empty() {
            events.extend(run.events.last());
        }
        if !self.events_open {
            events.clear();
        }
        let rows = measure_rows(run);
        let height = 342. + 52. * rows.len() as f64 + 24. * events.len() as f64;
        let doc = scroll(root, area, height);
        let width = doc.bounds().size.width;
        let caption = format!("{} / {}", run.task, run.round);
        let mut edge = width - 28.;
        if !run.archived_only {
            edge = width - 183.;
            d.button(&doc, rect(edge, 20., 96., 32.), "Журнал", Action::Journal);
        }
        if !run.archived_only
            && run
                .dir
                .join("report.md")
                .symlink_metadata()
                .is_ok_and(|m| m.is_file())
        {
            edge -= 137.;
            d.button(
                &doc,
                rect(edge, 20., 131., 32.),
                "Открыть отчёт",
                Action::Artifact("report.md"),
            );
        }
        text(&doc, rect(30., 19., edge - 40., 34.), &caption, 23., true);
        if !run.archived_only {
            d.icon(
                &doc,
                rect(width - 70., 20., 38., 32.),
                "folder",
                "Папка в Finder",
                Action::Reveal,
            );
        }
        let round = self
            .snapshot
            .runs
            .iter()
            .position(|r| r.dir == run.dir)
            .and_then(|i| self.rounds.get(i))
            .copied()
            .unwrap_or_default();
        let path = hint(
            &doc,
            rect(31., 55., width - 249., 21.),
            &format!(
                "{}   ·   {}   ·   {}{}",
                project(run),
                run.profile,
                run.started.get(..10).unwrap_or(""),
                if run.archived_only {
                    "   ·   Сводка без журнала"
                } else {
                    ""
                }
            ),
        );
        path.setToolTip(Some(&NSString::from_str(&run.dir.to_string_lossy())));
        let badge = d.button(
            &doc,
            rect(width - 205., 53., 178., 25.),
            &format!("{}  ›", round_label(round)),
            Action::TaskSummary,
        );
        badge.setBordered(false);
        badge.setAlignment(NSTextAlignment::Right);
        badge.setContentTintColor(Some(&NSColor::controlAccentColor()));
        badge.setToolTip(Some(&NSString::from_str(&round_hint(round))));
        fill(
            &doc,
            rect(28., 84., width - 56., 79.),
            &NSColor::quaternaryLabelColor().colorWithAlphaComponent(0.045),
            12.,
        );
        let (status, color) = state(run.state);
        let active = run.state == State::Running;
        let bill = run.metrics.bill();
        let mut clocks = vec![];
        let found = run.findings.map(|n| n.to_string()).unwrap_or("—".into());
        let col = (width - 85.) / 5.;
        let price_text = price(&bill);
        let token_text = tokens(&bill);
        for (i, (key, val)) in [
            (
                "Статус",
                if active {
                    stage_name(&run.stage)
                } else {
                    status
                },
            ),
            ("Время", "—"),
            ("Замечания", &found),
            ("Токены", &token_text),
            ("Цена API", &price_text),
        ]
        .into_iter()
        .enumerate()
        {
            let x = 42. + col * i as f64;
            hint(&doc, rect(x, 99., col - 4., 18.), key);
            let label = text(
                &doc,
                rect(x, 121., if i == 4 { col + 7. } else { col - 4. }, 24.),
                val,
                if i == 4 && val.chars().count() > 12 {
                    12.
                } else {
                    15.
                },
                true,
            );
            if i == 0 {
                label.setTextColor(Some(&color));
            }
            if i == 1 {
                time_field(
                    &label,
                    run.metrics.started_ms,
                    run.metrics.duration_ms,
                    active,
                    &mut clocks,
                );
            }
            if i >= 3 {
                label.setToolTip(Some(&NSString::from_str(&detail(&bill))));
            }
        }
        let last = short_time(&run.updated);
        let done = run.agents.iter().filter(|a| a.status == "Завершён").count();
        let errors = run.agents.iter().filter(|a| a.status == "Ошибка").count();
        let mut summary = if run.archived_only {
            "Сохранённая статистика".into()
        } else {
            format!(
                "Готово {done} из {}   ·   Ошибок {errors}",
                run.agents.len()
            )
        };
        summary.push_str(&format!("   ·   Повторов {}", run.metrics.retries));
        let retry = hint(&doc, rect(31., 176., width - 248., 20.), &summary);
        retry.setToolTip(Some(ns_string!(
            "Повторы исполнителей в этом раунде. Нажмите номер раунда для сводки задачи."
        )));
        hint(
            &doc,
            rect(width - 213., 176., 184., 20.),
            &format!("Обновлено   {last}"),
        )
        .setAlignment(NSTextAlignment::Right);
        let x = width - 347.;
        text(
            &doc,
            rect(31., 210., x - 34., 21.),
            "Этапы и участники",
            15.,
            true,
        );
        for (a, z, key) in [
            (x, 78., "Время"),
            (x + 82., 91., "Токены"),
            (x + 179., 135., "Цена API"),
        ] {
            hint(&doc, rect(a, 212., z, 20.), key).setAlignment(NSTextAlignment::Right);
        }
        let mut y = 240.;
        for row in rows {
            row.draw(&doc, y, width, active, &mut clocks);
            y += 52.;
        }
        let note = if bill.tokens == 0 {
            "Нет счётчиков токенов. Цена API неизвестна."
        } else if bill.missing_cost() || bill.incomplete {
            "≥  Показана известная часть расхода. Наведите на сумму для деталей."
        } else if bill.low != bill.high {
            "Диапазон цены — для части токенов нет разбивки на вход и выход."
        } else {
            "Цена API рассчитана по стандартным тарифам с учётом кеша."
        };
        hint(&doc, rect(30., y + 5., width - 60., 19.), note)
            .setToolTip(Some(&NSString::from_str(&detail(&bill))));
        y += 26.;
        if !run.events.is_empty() {
            let b = d.button(
                &doc,
                rect(24., y + 9., 236., 31.),
                if self.events_open {
                    "⌄  Последние события"
                } else {
                    "›  Последние события"
                },
                Action::ToggleEvents,
            );
            b.setBordered(false);
            b.setAlignment(NSTextAlignment::Left);
        }
        y += 48.;
        for line in events {
            let event = line
                .split_once(' ')
                .map(|(ts, msg)| format!("{}     {}", short_time(ts), msg))
                .unwrap_or_else(|| line.clone());
            text(&doc, rect(27., y, width - 54., 20.), &event, 13., false).setSelectable(true);
            y += 24.;
        }
        self.clocks = clocks;
        doc
    }
}

pub(crate) fn stage_name(stage: &str) -> &str {
    match stage {
        "find" => "Поиск",
        "synthesis" => "Синтез",
        "verify" => "Проверка",
        "" => "Запуск",
        other => other,
    }
}

pub(crate) fn project(run: &Run) -> String {
    let root = run.dir.parent().and_then(|d| d.parent());
    let dir = match root {
        Some(r) if r.ends_with(".revmux/tasks") => r.parent().and_then(|d| d.parent()),
        other => other,
    };
    dir.and_then(|d| d.file_name())
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn short_time(s: &str) -> &str {
    s.get(11..19).unwrap_or("—")
}

fn state(state: State) -> (&'static str, Id<NSColor>) {
    match state {
        State::Running => ("В работе", NSColor::controlAccentColor()),
        State::Complete => ("Завершён", NSColor::systemGreenColor()),
        State::Degraded => ("С ошибками", NSColor::systemOrangeColor()),
        State::Canceled => ("Отменён", NSColor::systemOrangeColor()),
        State::Interrupted => ("Прерван", NSColor::systemRedColor()),
        State::Unknown => ("Нет данных", NSColor::secondaryLabelColor()),
    }
}
fn stats_button(parent: &NSView, d: &Delegate, x: f64, y: f64) {
    let b = d.button(parent, rect(x, y, 132., 31.), "Статистика", Action::Stats);
    b.setBordered(false);
    b.setContentTintColor(Some(&NSColor::controlAccentColor()));
    b.setToolTip(Some(ns_string!(
        "Время, токены, цена API и результаты линз по всем ревью"
    )));
    if let Some(img) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        ns_string!("chart.bar.xaxis"),
        None,
    ) {
        b.setImage(Some(&img));
        b.setImagePosition(NSCellImagePosition::ImageLeading);
    }
}

fn now_ms() -> i64 {
    (NSDate::now().timeIntervalSince1970() * 1000.) as i64
}

fn time_field(
    label: &Id<NSTextField>,
    start: Option<i64>,
    ms: Option<u64>,
    active: bool,
    clocks: &mut Vec<(Id<NSTextField>, i64)>,
) {
    if let Some(ms) = ms {
        let value = if ms < 1000 {
            time(ms as f64)
        } else {
            elapsed(ms)
        };
        label.setStringValue(&NSString::from_str(&value));
        label.setToolTip(Some(&NSString::from_str(&format!("{} мс", ms))));
    } else if let Some(start) = start.filter(|_| active) {
        label.setStringValue(&NSString::from_str(&elapsed(
            now_ms().saturating_sub(start).max(0) as u64,
        )));
        label.setToolTip(Some(ns_string!("Прошло с начала работы")));
        clocks.push((label.clone(), start));
    }
}

fn round_label(r: Round) -> String {
    if r.number == 0 {
        "Сводка задачи".into()
    } else if r.count > 1 {
        format!("Раунд {} из {}", r.number, r.count)
    } else {
        "Раунд 1".into()
    }
}

fn round_hint(r: Round) -> String {
    format!(
        "{} · Повторных раундов {}. Откройте сводку задачи, чтобы сравнить раунды.",
        round_label(r),
        r.count.saturating_sub(1)
    )
}

impl Runs {
    pub fn task_summary(&self, d: &Delegate) {
        let Some(current) = self.current() else {
            return;
        };
        let mut rounds: Vec<_> = self
            .snapshot
            .runs
            .iter()
            .filter(|r| r.dir.parent() == current.dir.parent() && r.metrics.started_ms.is_some())
            .collect();
        rounds.sort_by_key(|r| (r.metrics.started_ms, &r.dir));
        let mut cost = Bill::default();
        let mut ms = 0_u64;
        let mut retries = 0_u64;
        for r in &rounds {
            let mut b = r.metrics.bill();
            if b.tokens == 0 || !r.metrics.finished {
                b.incomplete = true;
            }
            cost.add(b);
            ms = ms.saturating_add(r.metrics.duration_ms.unwrap_or(0));
            retries = retries.saturating_add(r.metrics.retries);
        }
        let msg = format!(
            "Раундов {}   ·   Повторных {}   ·   Повторов исполнителей {}\nСуммарное время ревью · {}\n{} ток.   ·   Цена API {}\n\nRevMux не сообщает, вносились ли правки между раундами.",
            rounds.len(),
            rounds.len().saturating_sub(1),
            retries,
            if ms > 0 {
                time(ms as f64)
            } else {
                "—".into()
            },
            tokens(&cost),
            price(&cost)
        );
        let a = alert(d.mtm(), &current.task, &msg);
        let view = canvas(
            d.mtm(),
            rect(0., 0., 492., (rounds.len() as f64 * 32.).min(252.)),
        );
        let body = scroll(&view, view.bounds(), rounds.len() as f64 * 32.);
        let width = body.bounds().size.width;
        for (i, r) in rounds.iter().enumerate() {
            let b = r.metrics.bill();
            let y = i as f64 * 32.;
            text(
                &body,
                rect(0., y + 4., width - 296., 23.),
                &r.round,
                13.,
                r.dir == current.dir,
            );
            let note = format!(
                "{}    ·    {} ток.    ·    {}",
                r.metrics
                    .duration_ms
                    .map(elapsed)
                    .unwrap_or_else(|| state(r.state).0.into()),
                tokens(&b),
                price(&b)
            );
            let row = hint(&body, rect(width - 294., y + 5., 291., 21.), &note);
            row.setAlignment(NSTextAlignment::Right);
            row.setToolTip(Some(&NSString::from_str(&detail(&b))));
        }
        a.setAccessoryView(Some(&view));
        a.runModal();
    }
}

struct Row<'a> {
    name: &'a str,
    caption: String,
    step: Option<&'a Step>,
    bill: Bill,
    header: bool,
    failed: bool,
}

fn measure_rows(run: &Run) -> Vec<Row<'_>> {
    let mut rows = vec![];
    for phase in PHASES {
        let stage = run.metrics.stages.iter().find(|s| s.stage == phase);
        let steps: Vec<_> = run
            .metrics
            .steps
            .iter()
            .filter(|s| s.stage == phase)
            .collect();
        let waiting: Vec<_> = run
            .agents
            .iter()
            .filter(|a| {
                phase == "find" && !a.lenses.is_empty() && steps.iter().all(|s| s.name != a.name)
            })
            .collect();
        if stage.is_none() && steps.is_empty() && waiting.is_empty() {
            continue;
        }
        let bill = run.metrics.stage_bill(phase);
        let single = phase != "find" && steps.len() == 1;
        let desc = if single {
            let s = steps[0];
            let prefix = if phase == "verify" {
                s.name.strip_prefix("verify ").unwrap_or(&s.name)
            } else {
                ""
            };
            [
                prefix,
                s.model.as_str(),
                run.agents
                    .iter()
                    .find(|a| a.name == s.name && a.lenses.is_empty())
                    .map_or("", |a| a.status.as_str()),
            ]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("  ·  ")
        } else if steps.is_empty() && waiting.is_empty() {
            stage.map(|s| s.model.clone()).unwrap_or_default()
        } else {
            format!("Участников {}", steps.len() + waiting.len())
        };
        let failed = single
            && run
                .agents
                .iter()
                .any(|a| a.name == steps[0].name && a.status == "Ошибка");
        rows.push(Row {
            name: stage_name(phase),
            caption: desc,
            step: stage.or_else(|| steps.first().copied()),
            bill,
            header: true,
            failed,
        });
        if single {
            continue;
        }
        for s in steps {
            let a = run.agents.iter().find(|a| a.name == s.name);
            rows.push(member_row(&s.name, a, Some(s)));
        }
        for a in waiting {
            rows.push(member_row(&a.name, Some(a), None));
        }
    }
    let unassigned = run.metrics.bill().unattributed;
    if unassigned > 0 {
        let mut bill = Bill::default();
        bill.tokens = unassigned;
        rows.push(Row {
            name: "Без разбивки",
            caption: "RevMux не указал этап".into(),
            step: None,
            bill,
            header: true,
            failed: false,
        });
    }
    rows
}

fn member_row<'a>(name: &'a str, a: Option<&Agent>, step: Option<&'a Step>) -> Row<'a> {
    let mut fields = vec![];
    let failed = a.is_some_and(|a| a.status == "Ошибка");
    if let Some(a) = a {
        if failed {
            fields.push(format!("Ошибка · {}", a.detail));
        } else {
            fields.push(a.status.clone());
        }
    }
    let model = step
        .map(|s| s.model.as_str())
        .filter(|m| !m.is_empty())
        .or_else(|| a.map(|a| a.runner.as_str()))
        .unwrap_or_default();
    if !model.is_empty() {
        fields.push(model.into());
    }
    if let Some(s) = step {
        if s.retries > 0 {
            fields.insert(0, format!("Повторов {}", s.retries));
        }
        if let Some(n) = s.raised {
            fields.push(format!("Найдено {n}"));
        }
    }
    if let Some(a) = a
        && !a.lenses.is_empty()
        && a.lenses.join("+") != name
    {
        fields.push(a.lenses.join(", "));
    }
    Row {
        name,
        caption: fields.join("  ·  "),
        step,
        bill: step.map(Step::bill).unwrap_or_default(),
        header: false,
        failed,
    }
}

impl Row<'_> {
    fn draw(
        &self,
        p: &NSView,
        y: f64,
        w: f64,
        active: bool,
        clocks: &mut Vec<(Id<NSTextField>, i64)>,
    ) {
        let x = w - 347.;
        let left = if self.header { 38. } else { 54. };
        if self.header {
            fill(
                p,
                rect(26., y, w - 52., 49.),
                &NSColor::quaternaryLabelColor().colorWithAlphaComponent(0.058),
                8.,
            );
        }
        let label = text(
            p,
            rect(left, y + 5., x - left - 3., 21.),
            self.name,
            if self.header { 14. } else { 13. },
            true,
        );
        let sub = hint(p, rect(left, y + 26., x - left + 2., 19.), &self.caption);
        if self.failed {
            sub.setTextColor(Some(&NSColor::systemRedColor()));
        } else if self.header
            && active
            && self
                .step
                .is_some_and(|s| s.started_ms.is_some() && s.duration_ms.is_none())
        {
            label.setTextColor(Some(&NSColor::controlAccentColor()));
        }
        let timer = text(p, rect(x, y + 14., 78., 23.), "—", 13., self.header);
        timer.setAlignment(NSTextAlignment::Right);
        if let Some(s) = self.step {
            time_field(&timer, s.started_ms, s.duration_ms, active, clocks);
        }
        for (a, z, value) in [
            (x + 82., 91., tokens(&self.bill)),
            (x + 179., 135., price(&self.bill)),
        ] {
            let t = text(
                p,
                rect(a, y + 14., z, 23.),
                &value,
                if value.chars().count() > 13 { 12. } else { 13. },
                self.header,
            );
            t.setAlignment(NSTextAlignment::Right);
            t.setToolTip(Some(&NSString::from_str(&detail(&self.bill))));
            if value == "—" {
                t.setTextColor(Some(&NSColor::tertiaryLabelColor()));
            }
        }
    }
}
