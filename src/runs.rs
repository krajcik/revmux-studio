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
        self.selected = self.snapshot.runs.get(index).map(|r| r.dir.clone());
    }

    fn current(&self) -> Option<&Run> {
        self.snapshot
            .runs
            .iter()
            .find(|r| self.visible(r) && Some(&r.dir) == self.selected.as_ref())
            .or_else(|| self.snapshot.runs.iter().find(|r| self.visible(r)))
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

    pub fn draw(
        &mut self,
        root: &NSView,
        d: &Delegate,
        w: f64,
        h: f64,
    ) -> (Id<NSView>, Id<NSView>) {
        self.clock = None;
        let rows: Vec<_> = self
            .snapshot
            .runs
            .iter()
            .enumerate()
            .filter(|(_, r)| self.visible(r))
            .collect();
        if let Some(dir) = &self.filter {
            let b = d.button(
                root,
                rect(14., TOP - 1., SIDE - 28., 30.),
                "‹  Все запуски на Mac",
                Action::ShowAll,
            );
            b.setToolTip(Some(&NSString::from_str(&dir.to_string_lossy())));
        } else {
            hint(
                root,
                rect(22., TOP + 6., SIDE - 30., 18.),
                &format!("Все запуски на Mac  ·  {}", rows.len()),
            );
        }
        let archive = d.button(
            root,
            rect(14., h - 47., SIDE - 28., 31.),
            "Открыть архив…",
            Action::Archive,
        );
        archive.setAlignment(NSTextAlignment::Left);
        archive.setBordered(false);
        archive.setToolTip(Some(&NSString::from_str(
            "Добавить папку задач RevMux к списку запусков",
        )));
        let side = scroll(
            root,
            rect(0., TOP + 33., SIDE, h - TOP - 91.),
            24. + rows.len() as f64 * 53.,
        );
        if self.selected.is_none()
            && let Some((_, r)) = rows.first().filter(|(_, r)| r.state == State::Running)
        {
            self.selected = Some(r.dir.clone());
        }
        let current = self.current();
        for (i, (index, r)) in rows.iter().enumerate() {
            let title = format!("{} / {}", r.task, r.round);
            let desc = format!("{}  ·  {}", state(r.state).0, project(r));
            d.choice(
                &side,
                12. + 53. * i as f64,
                &title,
                &desc,
                current.is_some_and(|s| s.dir == r.dir),
                Action::Run(*index),
            );
        }
        let warnings = &self.snapshot.warnings;
        let warning_h = if warnings.is_empty() { 0. } else { 38. };
        let usable = w - SIDE;
        if let Some(msg) = warnings.first() {
            let label = text(
                root,
                rect(SIDE + 26., 11., usable - 50., 22.),
                msg,
                13.,
                true,
            );
            label.setTextColor(Some(&NSColor::systemOrangeColor()));
            label.setToolTip(Some(&NSString::from_str(&warnings.join("\n"))));
        }
        let area = rect(SIDE + 1., warning_h, usable - 1., h - warning_h);
        let Some(run) = current else {
            let pane = scroll(root, area, 260.);
            let y = (pane.bounds().size.height * 0.37).max(30.);
            if let Some(icon) = NSImage::imageWithSystemSymbolName_accessibilityDescription(
                &NSString::from_str("waveform.path.ecg"),
                None,
            ) {
                let img = NSImageView::imageViewWithImage(&icon, d.mtm());
                img.setContentTintColor(Some(&NSColor::controlAccentColor()));
                img.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
                img.setFrame(rect(usable / 2. - 30., y - 58., 60., 48.));
                pane.addSubview(&img);
            }
            text(
                &pane,
                rect(0., y, usable, 28.),
                if self.filter.is_some() {
                    "В этом архиве нет запусков"
                } else {
                    "Ожидаю запуск RevMux"
                },
                20.,
                true,
            )
            .setAlignment(NSTextAlignment::Center);
            hint(
                &pane,
                rect(0., y + 40., usable, 20.),
                if self.filter.is_some() {
                    "Для наблюдения за всеми проектами нажмите «Все запуски на Mac»."
                } else {
                    "Запустите ревью из терминала или Orca. Оно появится здесь автоматически."
                },
            )
            .setAlignment(NSTextAlignment::Center);
            hint(
                &pane,
                rect(0., y + 62., usable, 20.),
                "Чтобы увидеть прошлые раунды, откройте каталог задач.",
            )
            .setAlignment(NSTextAlignment::Center);
            return (side, pane);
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
        let stage = match run.stage.as_str() {
            "find" => "Поиск",
            "synthesis" => "Синтез",
            "verify" => "Проверка",
            "" => "—",
            other => other,
        };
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
        if !events.is_empty() {
            text(
                &doc,
                rect(26., y + 12., width - 52., 23.),
                "Последние события",
                16.,
                true,
            );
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
        (side, doc)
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
