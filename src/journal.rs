mod format;
use crate::{Action, Delegate, ui::*};
use objc2::MainThreadOnly;
use objc2_app_kit::*;
use objc2_foundation::{MainThreadMarker, NSString};
use revmux_mac::{
    monitor::Run,
    transcript::{Entry, Filter, Transcript},
};
use std::{
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::Duration,
};

pub struct Journal {
    text: TextArea,
    filters: Vec<Filter>,
    labels: Vec<String>,
    selected: usize,
    tx: Sender<(usize, Filter)>,
    rx: Receiver<(usize, Vec<Entry>)>,
    data: Vec<Entry>,
    title: String,
    dark: bool,
}

impl Journal {
    pub fn new(mtm: MainThreadMarker, r: &Run) -> Self {
        let (tx, requests) = mpsc::channel();
        let (updates, rx) = mpsc::sync_channel(1);
        let dir = r.dir.clone();
        let mut filters = vec![Filter::All];
        let mut labels = vec!["Все участники и этапы".to_owned()];
        for (name, label) in [
            ("find", "Поиск"),
            ("synthesis", "Синтез"),
            ("verify", "Проверка"),
        ] {
            filters.push(Filter::Stage(name.into()));
            labels.push(label.into());
        }

        thread::spawn(move || {
            let mut reader = Transcript::default();
            let mut index = 0;
            let mut filter = Filter::All;
            let mut last = None;
            loop {
                let line = reader.entries(&dir, &filter).unwrap_or_else(|message| {
                    vec![Entry {
                        at: String::new(),
                        author: "RevMux".into(),
                        kind: "Ошибка".into(),
                        body: message,
                    }]
                });
                if last.as_ref() != Some(&line) {
                    if updates.send((index, line.clone())).is_err() {
                        break;
                    }
                    last = Some(line);
                }
                match requests.recv_timeout(Duration::from_millis(700)) {
                    Ok((i, selected)) => {
                        filter = selected;
                        index = i;
                        last = None;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => (),
                    Err(_) => break,
                }
            }
        });
        let text = TextArea::new(mtm, false, "Журнал RevMux");
        text.view.setRichText(true);
        text.scroll.setAutohidesScrollers(false);
        text.view
            .setTextContainerInset(objc2_foundation::NSSize::new(11., 12.));
        let mut log = Self {
            text,
            filters,
            labels,
            selected: 0,
            tx,
            rx,
            data: vec![],
            dark: false,
            title: format!("{} / {}", r.task, r.round),
        };
        log.sync_sources(r);
        log
    }

    pub fn sync_sources(&mut self, r: &Run) -> bool {
        let before = self.filters.len();
        for a in &r.agents {
            if let Some(group) = a.name.strip_prefix("verify ") {
                let stage = Filter::Stage(a.name.clone());
                if stage.valid() && !self.filters.contains(&stage) {
                    self.filters.push(stage);
                    self.labels.push(format!("Проверка · {group}"));
                }
            }
            // Stage events also create monitor rows. Only roster members have assignments.
            if a.lenses.is_empty()
                && a.runner.is_empty()
                && (matches!(a.name.as_str(), "synthesis" | "verify")
                    || a.name.starts_with("verify "))
            {
                continue;
            }
            let agent = Filter::Agent(a.name.clone());
            if !agent.valid() || self.filters.contains(&agent) {
                continue;
            }
            self.filters.push(agent);
            let label = if a.lenses.is_empty() || a.lenses.len() == 1 && a.lenses[0] == a.name {
                format!("Участник · {}", a.name)
            } else {
                format!("Участник · {} · {}", a.name, a.lenses.join(", "))
            };
            self.labels.push(label);
        }
        self.filters.len() != before
    }

    pub fn select(&mut self, index: usize) {
        if index >= self.filters.len() || self.selected == index {
            return;
        }
        self.selected = index;
        self.data.clear();
        self.text
            .view
            .setString(&NSString::from_str("Читаю журнал…"));
        let _ = self.tx.send((index, self.filters[index].clone()));
    }

    pub fn update(&mut self) {
        let dark = self
            .text
            .view
            .effectiveAppearance()
            .name()
            .to_string()
            .contains("Dark");
        if dark != self.dark {
            self.dark = dark;
            if !self.data.is_empty() {
                let old = std::mem::take(&mut self.data);
                self.display(old, false);
            }
        }
        while let Ok((i, line)) = self.rx.try_recv() {
            if self.selected != i {
                continue;
            }
            self.display(line, true);
        }
    }

    fn display(&mut self, line: Vec<Entry>, update: bool) {
        let visible = self.text.scroll.documentVisibleRect();
        let follow = update && self.data.is_empty()
            || visible.origin.y + visible.size.height >= self.text.view.bounds().size.height - 12.;
        let selected = self.text.view.selectedRange();
        let append = !self.data.is_empty() && line.starts_with(&self.data);
        let next = if append {
            &line[self.data.len()..]
        } else {
            &line[..]
        };
        let formatted = format::render(next, &self.filters, self.dark);
        // The enclosing NSTextView owns the layout system for this entire edit.
        if let Some(storage) = unsafe { self.text.view.textStorage() } {
            if append {
                storage.appendAttributedString(&formatted);
            } else {
                storage.setAttributedString(&formatted);
            }
        }
        self.data = line;
        if selected.length > 0 && (append || !update) {
            self.text.view.setSelectedRange(selected);
        } else if follow {
            self.end();
        } else {
            self.text.view.scrollPoint(visible.origin);
        }
    }
    pub fn draw(&self, root: &NSView, d: &Delegate, w: f64, h: f64) -> Id<NSView> {
        d.back(root, "К ревью");
        text(
            root,
            rect(126., 17., w - 288., 25.),
            &format!("Журнал · {}", self.title),
            17.,
            true,
        );
        d.button(
            root,
            rect(w - 145., 13., 123., 31.),
            "В конец ↓",
            Action::LogEnd,
        );
        let stages = NSSegmentedControl::initWithFrame(
            NSSegmentedControl::alloc(d.mtm()),
            rect(21., 54., w - 42., 31.),
        );
        stages.setSegmentCount(4);
        stages.setSegmentStyle(NSSegmentStyle::Rounded);
        for (i, (label, tip)) in [
            (
                "Все",
                "Все события RevMux. Нажмите на участника для его подробного ответа.",
            ),
            ("Поиск", "Ход проверки по линзам и найденные замечания"),
            ("Синтез", "Объединение замечаний участников"),
            ("Проверка", "Проверка замечаний по всем группам"),
        ]
        .iter()
        .enumerate()
        {
            stages.setLabel_forSegment(&NSString::from_str(label), i as isize);
            stages.setWidth_forSegment((w - 52.) / 4., i as isize);
            stages.setToolTip_forSegment(Some(&NSString::from_str(tip)), i as isize);
        }
        stages.setSelectedSegment(if self.selected < 4 {
            self.selected as isize
        } else {
            -1
        });
        d.bind(&stages, Action::FilterLog(0));
        root.addSubview(&stages);
        let top = self.source_buttons(root, d, w);
        self.text
            .mount(root, rect(21., top, w - 42., h - top - 19.));
        self.text.scroll.clone().into_super()
    }
    fn source_buttons(&self, root: &NSView, d: &Delegate, w: f64) -> f64 {
        if self.filters.len() <= 4 {
            return 97.;
        }
        let mut x = 0.;
        let mut y = 0.;
        let mut buttons = vec![];
        let temp = canvas(d.mtm(), rect(0., 0., w, 30.));
        for (i, filter) in self.filters.iter().enumerate().skip(4) {
            let label = &self.labels[i];
            let title = match filter {
                Filter::Agent(name) => name,
                _ => label,
            };
            let button = d.button(&temp, rect(0., 0., 80., 28.), title, Action::FilterLog(i));
            button.setToolTip(Some(&NSString::from_str(label)));
            button.setAccessibilityLabel(Some(&NSString::from_str(label)));
            button.setButtonType(NSButtonType::PushOnPushOff);
            button.setFont(Some(&NSFont::systemFontOfSize(12.)));
            button.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
            button.sizeToFit();
            let width = (button.frame().size.width + 8.).clamp(78., 200.);
            if x + width > w - 64. {
                x = 0.;
                y += 31.;
            }
            button.setFrame(rect(x, y, width, 28.));
            button.setState((self.selected == i) as isize);
            x += width + 5.;
            buttons.push(button);
        }
        let height = y + 30.;
        let viewport = height.min(62.);
        let panel = scroll(root, rect(22., 91., w - 44., viewport), height);
        for (i, b) in buttons.iter().enumerate() {
            panel.addSubview(b);
            if i + 4 == self.selected {
                panel.scrollRectToVisible(b.frame());
            }
        }
        99. + viewport
    }

    pub fn end(&self) {
        self.text.scroll.layoutSubtreeIfNeeded();
        self.text.end();
        self.text.view.scrollPoint(objc2_foundation::NSPoint::new(
            0.,
            self.text.view.bounds().size.height,
        ));
    }
}
