use crate::{Action, Delegate, ui::*};
use objc2::MainThreadOnly;
use objc2_app_kit::*;
use objc2_foundation::{NSDate, NSISO8601DateFormatter, NSString, NSURL};
use revmux_mac::monitor::{Monitor, Run, Snapshot, State};
use std::{
    path::PathBuf,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::Duration,
};

pub struct Runs {
    pub snapshot: Snapshot,
    pub events_open: bool,
    roots: Sender<PathBuf>,
    updates: Receiver<Snapshot>,
    selected: Option<PathBuf>,
    filter: Option<PathBuf>,
    clock: Option<(Id<NSTextField>, Id<NSDate>)>,
}

impl Runs {
    pub fn new(mut paths: Vec<PathBuf>) -> Self {
        let filter = paths.first().and_then(|p| p.canonicalize().ok());
        let (roots, added) = mpsc::channel();
        let (tx, updates) = mpsc::sync_channel(1);
        thread::spawn(move || {
            let mut monitor = Monitor::default();
            loop {
                if tx.send(monitor.scan(&paths)).is_err() {
                    break;
                }
                match added.recv_timeout(Duration::from_millis(750)) {
                    Ok(path) => {
                        if !paths.contains(&path) {
                            paths.push(path);
                        }
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => (),
                    Err(_) => break,
                }
            }
        });
        Self {
            roots,
            updates,
            snapshot: Snapshot::default(),
            events_open: false,
            selected: None,
            filter,
            clock: None,
        }
    }

    pub fn add_root(&self, root: PathBuf) {
        let _ = self.roots.send(root);
    }

    pub fn focus_archive(&mut self, root: PathBuf) {
        self.filter = Some(root.canonicalize().unwrap_or(root));
        self.selected = None;
        if let Some(dir) = &self.filter {
            self.add_root(dir.clone());
        }
    }

    pub fn show_all(&mut self) {
        self.filter = None;
        self.selected = None;
    }

    fn visible(&self, r: &Run) -> bool {
        self.filter
            .as_deref()
            .is_none_or(|p| r.dir.parent().and_then(|t| t.parent()) == Some(p))
    }

    pub fn update(&mut self) -> bool {
        if let Some((label, start)) = &self.clock {
            label.setStringValue(&NSString::from_str(&duration(
                -start.timeIntervalSinceNow(),
            )));
        }
        match self.updates.try_recv() {
            Ok(next) if next != self.snapshot => {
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

    fn current(&self) -> Option<&Run> {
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
        // Use a plain text viewer even when the user registered another JSON handler.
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
        self.clock = None;
        let rows: Vec<_> = self
            .snapshot
            .runs
            .iter()
            .enumerate()
            .filter(|(_, r)| self.visible(r) && (history || r.state == State::Running))
            .collect();
        let mut top = if history {
            d.back(root, "Обзор");
            text(root, rect(131., 17., w - 365., 28.), "История", 19., true);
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
                rect(30., 119., w - 213., 30.),
                "Активные ревью",
                21.,
                true,
            );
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
            rows.len() as f64 * 72. + 22.,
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
            let y = i as f64 * 72.;
            let frame = rect(26., y, width - 52., 64.);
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
            let subtitle = format!("{}  ·  {}", origin, r.profile);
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
            d.hit(
                &pane,
                frame,
                &format!("{title} · {subtitle} · {stage} · {detail}"),
                Action::Run(index),
            );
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
        self.clock = None;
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
        let height = 292. + 57. * run.agents.len() as f64 + 24. * events.len() as f64;
        let doc = scroll(root, area, height);
        let width = doc.bounds().size.width;
        let caption = format!("{} / {}", run.task, run.round);
        let mut edge = width - 81.;
        for (file, title) in [("report.md", "Открыть отчёт"), ("events.jsonl", "Журнал")]
        {
            if file == "events.jsonl" && run.state == State::Complete {
                continue;
            }
            if run
                .dir
                .join(file)
                .symlink_metadata()
                .is_ok_and(|m| m.is_file())
            {
                let size = if file == "report.md" { 130. } else { 86. };
                d.button(
                    &doc,
                    rect(edge - size, 20., size, 32.),
                    title,
                    Action::Artifact(file),
                );
                edge -= size + 6.;
            }
        }
        text(&doc, rect(30., 19., edge - 40., 34.), &caption, 23., true);
        d.icon(
            &doc,
            rect(width - 70., 20., 38., 32.),
            "folder",
            "Папка в Finder",
            Action::Reveal,
        );
        let path = hint(
            &doc,
            rect(31., 52., width - 64., 21.),
            &format!(
                "{}   ·   {}",
                project(run),
                run.started.get(..10).unwrap_or("")
            ),
        );
        path.setToolTip(Some(&NSString::from_str(&run.dir.to_string_lossy())));
        fill(
            &doc,
            rect(28., 90., width - 56., 88.),
            &NSColor::quaternaryLabelColor().colorWithAlphaComponent(0.04),
            12.,
        );
        let (status, color) = state(run.state);
        let stage = stage_name(&run.stage);
        let done = run.agents.iter().filter(|a| a.status == "Завершён").count();
        let errors = run.agents.iter().filter(|a| a.status == "Ошибка").count();
        let found = run.findings.map(|n| n.to_string()).unwrap_or("—".into());
        let profile = if run.profile.is_empty() {
            "—"
        } else {
            &run.profile
        };
        let columns = (width - 80.) / 5.;
        let date = NSISO8601DateFormatter::new();
        let parse = |raw: &str| {
            let mut stamp = raw.to_owned();
            if let Some((whole, sub)) = raw.split_once('.') {
                stamp = format!(
                    "{}{}",
                    whole,
                    sub.trim_start_matches(|c: char| c.is_ascii_digit())
                );
            }
            date.dateFromString(&NSString::from_str(&stamp))
        };
        let start = parse(&run.started);
        let elapsed = match (&start, run.state) {
            (Some(s), State::Running) => duration(-s.timeIntervalSinceNow()),
            (Some(s), _) => parse(&run.updated)
                .map(|e| duration(e.timeIntervalSinceDate(s)))
                .unwrap_or("—".into()),
            _ => "—".into(),
        };
        let mut clock = None;
        for (i, (key, val)) in [
            ("Состояние", status),
            ("Профиль", profile),
            (
                if run.state == State::Running {
                    "Этап"
                } else {
                    "Последний этап"
                },
                stage,
            ),
            ("Время", &elapsed),
            ("Замечания", &found),
        ]
        .iter()
        .enumerate()
        {
            let x = 40. + columns * i as f64;
            hint(&doc, rect(x, 104., columns - 6., 17.), key);
            let t = text(&doc, rect(x, 126., columns - 6., 23.), val, 15., true);
            if i == 0 {
                t.setTextColor(Some(&color));
            }
            if i == 3 && run.state == State::Running {
                clock = start.clone().map(|date| (t, date));
            }
        }
        let bar = NSProgressIndicator::initWithFrame(
            NSProgressIndicator::alloc(d.mtm()),
            rect(40., 155., width - 80., 10.),
        );
        bar.setIndeterminate(false);
        bar.setMinValue(0.);
        bar.setMaxValue(run.agents.len().max(1) as f64);
        bar.setDoubleValue(done as f64);
        bar.setAccessibilityLabel(Some(&NSString::from_str("Завершили работу без ошибки")));
        doc.addSubview(&bar);
        text(
            &doc,
            rect(26., 197., 300., 22.),
            &format!("Готово {done} из {}     Ошибок {errors}", run.agents.len()),
            16.,
            true,
        );
        let stamp = short_time(&run.updated);
        hint(
            &doc,
            rect(width - 330., 200., 300., 18.),
            &format!("Последнее событие   {stamp}"),
        )
        .setAlignment(NSTextAlignment::Right);
        let mut y = 230.;
        for a in &run.agents {
            fill(
                &doc,
                rect(26., y, width - 52., 1.),
                &NSColor::separatorColor(),
                0.,
            );
            text(
                &doc,
                rect(27., y + 9., width * 0.32, 20.),
                &a.name,
                14.,
                true,
            );
            hint(
                &doc,
                rect(27., y + 31., width * 0.5 - 35., 17.),
                &a.lenses.join(", "),
            );
            text(
                &doc,
                rect(width * 0.36, y + 10., width * 0.39, 19.),
                &a.runner,
                13.,
                false,
            );
            let label = text(
                &doc,
                rect(width * 0.75, y + 10., width * 0.25 - 28., 19.),
                &a.status,
                13.,
                true,
            );
            label.setAlignment(NSTextAlignment::Right);
            label.setToolTip(Some(&NSString::from_str(&format!(
                "{}  {}",
                a.status, a.detail
            ))));
            let color = match a.status.as_str() {
                "Завершён" => NSColor::systemGreenColor(),
                "Ошибка" => NSColor::systemRedColor(),
                "Ожидает" => NSColor::secondaryLabelColor(),
                _ => NSColor::controlAccentColor(),
            };
            if a.status == "Ошибка" && !a.detail.is_empty() {
                hint(
                    &doc,
                    rect(width * 0.5, y + 31., width * 0.5 - 28., 17.),
                    &a.detail,
                )
                .setAlignment(NSTextAlignment::Right);
            }
            label.setTextColor(Some(&color));
            y += 57.;
        }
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
        self.clock = clock;
        doc
    }
}

fn stage_name(stage: &str) -> &str {
    match stage {
        "find" => "Поиск",
        "synthesis" => "Синтез",
        "verify" => "Проверка",
        "" => "Запуск",
        other => other,
    }
}

fn project(run: &Run) -> String {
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

fn duration(seconds: f64) -> String {
    let n = seconds as u64;
    format!("{:02}:{:02}:{:02}", n / 3600, (n / 60) % 60, n % 60)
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
