use crate::{Action, Delegate, ui::*};
use objc2_app_kit::*;
use objc2_foundation::{MainThreadMarker, NSString};
use revmux_mac::{monitor::Run, transcript::Transcript};
use std::{
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::Duration,
};

pub struct Journal {
    text: TextArea,
    names: Vec<String>,
    labels: Vec<String>,
    selected: usize,
    tx: Sender<(usize, String)>,
    rx: Receiver<(usize, String)>,
    data: String,
    title: String,
}

impl Journal {
    pub fn new(mtm: MainThreadMarker, r: &Run) -> Self {
        let (tx, requests) = mpsc::channel();
        let (updates, rx) = mpsc::sync_channel(1);
        let dir = r.dir.clone();
        let mut names = vec![String::new()];
        let mut labels = vec!["Все участники и этапы".to_owned()];
        for (name, label) in [
            ("find", "Поиск"),
            ("synthesis", "Синтез"),
            ("verify", "Проверка"),
        ] {
            names.push(name.into());
            labels.push(label.into());
        }

        thread::spawn(move || {
            let mut reader = Transcript::default();
            let mut index = 0;
            let mut key = String::new();
            let mut last = None;
            loop {
                let agent = (!key.is_empty()).then_some(key.as_str());
                let line = reader.read(&dir, agent).unwrap_or_else(|e| e);
                if last.as_ref() != Some(&line) {
                    if updates.send((index, line.clone())).is_err() {
                        break;
                    }
                    last = Some(line);
                }
                match requests.recv_timeout(Duration::from_millis(700)) {
                    Ok((i, who)) => {
                        key = who;
                        index = i;
                        last = None;
                    }
                    Err(mpsc::RecvTimeoutError::Timeout) => (),
                    Err(_) => break,
                }
            }
        });
        let mut log = Self {
            text: TextArea::new(mtm, false, "Журнал RevMux"),
            names,
            labels,
            selected: 0,
            tx,
            rx,
            data: String::new(),
            title: format!("{} / {}", r.task, r.round),
        };
        log.sync_sources(r);
        log
    }

    pub fn sync_sources(&mut self, r: &Run) -> bool {
        let before = self.names.len();
        for a in &r.agents {
            if self.names.contains(&a.name) {
                continue;
            }
            self.names.push(a.name.clone());
            let label = if let Some(group) = a.name.strip_prefix("verify ") {
                format!("Проверка · {group}")
            } else if a.lenses.is_empty() || a.lenses.len() == 1 && a.lenses[0] == a.name {
                a.name.clone()
            } else {
                format!("{} · {}", a.name, a.lenses.join(", "))
            };
            self.labels.push(label);
        }
        self.names.len() != before
    }

    pub fn select(&mut self, index: usize) {
        if index >= self.names.len() || self.selected == index {
            return;
        }
        self.selected = index;
        self.data.clear();
        self.text
            .view
            .setString(&NSString::from_str("Читаю журнал…"));
        let _ = self.tx.send((index, self.names[index].clone()));
    }

    pub fn update(&mut self) {
        while let Ok((i, line)) = self.rx.try_recv() {
            if self.selected != i {
                continue;
            }
            let visible = self.text.scroll.documentVisibleRect();
            let follow = self.data.is_empty()
                || visible.origin.y + visible.size.height
                    >= self.text.view.bounds().size.height - 12.;
            let selected = self.text.view.selectedRange();
            self.data = line;
            let s = NSString::from_str(if self.data.is_empty() {
                "Пока нет сообщений."
            } else {
                &self.data
            });
            self.text.view.setString(&s);
            if selected.length > 0
                && selected.location.saturating_add(selected.length) <= s.length()
            {
                self.text.view.setSelectedRange(selected);
            } else if follow {
                self.text.end();
            } else {
                self.text.view.scrollPoint(visible.origin);
            }
        }
    }
    pub fn draw(&self, root: &NSView, d: &Delegate, w: f64, h: f64) -> Id<NSView> {
        d.back(root, "К ревью");
        text(
            root,
            rect(126., 17., w - 165., 25.),
            &format!("Журнал · {}", self.title),
            17.,
            true,
        );
        let filter = popup(
            root,
            rect(23., 54., w - 194., 29.),
            &self.labels,
            &self.labels[self.selected],
            "Показать сообщения участника или этапа",
        );
        d.bind(&filter, Action::FilterLog(0));
        d.button(
            root,
            rect(w - 150., 53., 127., 31.),
            "В конец ↓",
            Action::LogEnd,
        );
        self.text.mount(root, rect(22., 96., w - 44., h - 116.));
        self.text.scroll.clone().into_super()
    }
    pub fn end(&self) {
        self.text.end();
    }
}
