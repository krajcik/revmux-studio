pub(crate) mod data;
use crate::{
    Action, Delegate,
    display::*,
    runs::{Runs, project, stage_name, state},
    trend,
    ui::*,
};
use data::{PHASES, Stats, center, date_label, day};
use objc2::MainThreadOnly;
use objc2_app_kit::*;
use objc2_foundation::{NSDate, NSRect, NSString, ns_string};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

#[derive(Clone, Copy)]
pub enum Cmd {
    Range(usize),
    Metric(usize),
    Tab(usize),
    Project(usize),
    Task(usize),
    Add,
    Help,
}
impl Cmd {
    pub fn selected(self, n: usize) -> Self {
        match self {
            Self::Range(_) => Self::Range(n),
            Self::Metric(_) => Self::Metric(n),
            Self::Tab(_) => Self::Tab(n),
            Self::Project(_) => Self::Project(n),
            Self::Task(_) => Self::Task(n),
            _ => self,
        }
    }
}

#[derive(Default)]
pub struct Screen {
    scope: Option<PathBuf>,
    roots: Vec<PathBuf>,
    task: Option<PathBuf>,
    tasks: Vec<PathBuf>,
    range: usize,
    custom: Option<(f64, f64)>,
    metric: usize,
    tab: usize,
}

fn segments(parent: &NSView, d: &Delegate, frame: NSRect, labels: &[&str], idx: usize, cmd: Cmd) {
    let menu = NSSegmentedControl::initWithFrame(NSSegmentedControl::alloc(d.mtm()), frame);
    menu.setSegmentCount(labels.len() as isize);
    menu.setSegmentStyle(NSSegmentStyle::Rounded);
    for (i, label) in labels.iter().enumerate() {
        let val = NSString::from_str(label);
        menu.setLabel_forSegment(&val, i as isize);
        menu.setWidth_forSegment((frame.size.width - 11.) / labels.len() as f64, i as isize);
        menu.setToolTip_forSegment(Some(&val), i as isize);
    }
    menu.setSelectedSegment(idx as isize);
    d.bind(&menu, Action::Insights(cmd));
    parent.addSubview(&menu);
}

fn right(label: &NSTextField) {
    label.setAlignment(NSTextAlignment::Right);
}
fn total_label(n: usize, of: usize) -> String {
    format!("{n} из {of}")
}
fn both(values: &[f64], format: fn(f64) -> String) -> (String, String) {
    center(values)
        .map(|(a, b)| (format(a), format(b)))
        .unwrap_or_else(|| ("—".into(), "—".into()))
}

impl Screen {
    pub fn open(&mut self, archive: Option<PathBuf>) {
        self.scope = archive;
        self.task = None;
        if self.tab == 3 {
            self.tab = 0;
        }
    }
    pub fn compare(&mut self, run: &revmux_mac::monitor::Run) {
        self.task = run.dir.parent().map(Path::to_owned);
        self.scope = self
            .task
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_owned);
        self.range = 0;
        self.tab = 3;
    }
    fn period(&self) -> Option<(i64, i64)> {
        if self.range == 4 {
            return self
                .custom
                .map(|(a, b)| (day((a * 1000.) as i64), day((b * 1000.) as i64)));
        }
        let span = [0, 7, 30, 90].get(self.range).copied().unwrap_or_default();
        let today = day((NSDate::now().timeIntervalSince1970() * 1000.) as i64);
        (span != 0).then_some((today - span + 1, today))
    }
    fn dates(&mut self, d: &Delegate) {
        let mtm = d.mtm();
        let dialog = alert(
            mtm,
            "Период статистики",
            "Обе даты включены. Используется местное время начала ревью.",
        );
        let content = canvas(mtm, rect(0., 0., 344., 62.));
        let now = NSDate::now().timeIntervalSince1970();
        let (a, b) = self.custom.unwrap_or((now - 29. * 86400., now));
        let field = |x: f64, title: &str, value: f64| {
            hint(&content, rect(x, 1., 160., 18.), title);
            let p = NSDatePicker::new(mtm);
            p.setFrame(rect(x, 22., 161., 30.));
            p.setDatePickerStyle(NSDatePickerStyle::TextFieldAndStepper);
            p.setDatePickerElements(NSDatePickerElementFlags::YearMonthDay);
            p.setDateValue(&NSDate::dateWithTimeIntervalSince1970(value));
            p.setAccessibilityLabel(Some(&NSString::from_str(title)));
            content.addSubview(&p);
            p
        };
        let from = field(0., "С", a);
        let to = field(179., "По", b);
        dialog.setAccessoryView(Some(&content));
        dialog.addButtonWithTitle(ns_string!("Применить"));
        dialog.addButtonWithTitle(ns_string!("Отмена"));
        if dialog.runModal() == NSAlertFirstButtonReturn {
            let a = from.dateValue().timeIntervalSince1970();
            let b = to.dateValue().timeIntervalSince1970();
            if day((b * 1000.) as i64) < day((a * 1000.) as i64) {
                alert(
                    mtm,
                    "Проверьте даты",
                    "Дата начала должна быть раньше даты окончания или совпадать с ней.",
                )
                .runModal();
                return;
            }
            self.range = 4;
            self.custom = Some((a, b));
        }
    }

    pub fn act(&mut self, cmd: Cmd, d: &Delegate, runs: &mut Runs) {
        match cmd {
            Cmd::Range(4) => self.dates(d),
            Cmd::Range(n) => self.range = n,
            Cmd::Metric(n) => self.metric = n,
            Cmd::Tab(n) => self.tab = n,
            Cmd::Project(i) => self.open(i.checked_sub(1).and_then(|n| self.roots.get(n)).cloned()),
            Cmd::Task(i) => {
                self.task = i.checked_sub(1).and_then(|n| self.tasks.get(n)).cloned();
                if self.task.is_none() && self.tab == 3 {
                    self.tab = 0;
                }
            }
            Cmd::Add => {
                if let Some(dir) =
                    choose_dir(d.mtm(), "Выберите архив RevMux, например .revmux/tasks")
                {
                    let dir = dir.canonicalize().unwrap_or(dir);
                    runs.add_root(dir.clone());
                    self.open(Some(dir));
                }
            }
            Cmd::Help => {
                alert(d.mtm(),"Как читать статистику",
                "В расчёт входят завершённые раунды доступных архивов, включая частичные результаты. Время — от начала до конца раунда. Одновременные шаги не суммируются.\n\nПовторный раунд — ещё одно ревью в той же папке задачи. RevMux не подтверждает, что между запусками были правки. Повтор исполнителя — отдельная попытка внутри раунда.\n\nТокены берутся из RevMux. Для Codex Studio сопоставляет точный текст инструкции и время запуска с локальной записью exec. Стандартные тарифы API на 12.12.2026 дают оценку в долларах с учётом кеша. Списания по подписке могут отличаться.\n\nДиапазон означает, что известна только сумма токенов. Знак ≥ означает неполные данные, прочерк — нет данных. В среднее и медиану входят только полные значения выбранного показателя.").runModal();
            }
        }
    }

    fn projects(&mut self, runs: &Runs, root: &NSView, d: &Delegate, w: f64) {
        let mut scopes = BTreeMap::new();
        for r in &runs.snapshot.runs {
            if let Some(p) = r.dir.parent().and_then(Path::parent) {
                scopes.entry(p.to_owned()).or_insert_with(|| project(r));
            }
        }
        if let Some(p) = &self.scope {
            scopes.entry(p.clone()).or_insert_with(|| {
                p.file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned()
            });
        }
        let mut tasks = BTreeMap::new();
        for r in &runs.snapshot.runs {
            if let Some(p) = r.dir.parent()
                && self.scope.as_deref().is_none_or(|s| p.parent() == Some(s))
            {
                tasks.entry(p.to_owned()).or_insert_with(|| r.task.clone());
            }
        }
        let width = ((w - 400.) / 2.).min(260.);
        for (x, entries, list, chosen, title, cmd) in [
            (
                w - 126. - width * 2.,
                scopes,
                &mut self.roots,
                &self.scope,
                "Все архивы",
                Cmd::Project(0),
            ),
            (
                w - 120. - width,
                tasks,
                &mut self.tasks,
                &self.task,
                "Все задачи",
                Cmd::Task(0),
            ),
        ] {
            *list = entries.keys().cloned().collect();
            let mut labels = vec![title.to_owned()];
            let mut counts = BTreeMap::new();
            for v in entries.values() {
                *counts.entry(v).or_insert(0) += 1;
            }
            for (path, name) in &entries {
                if counts[name] > 1 || name == title || name.is_empty() {
                    labels.push(format!("{name}  ·  {}", path.display()));
                } else {
                    labels.push(name.clone());
                }
            }
            let index = chosen
                .as_ref()
                .and_then(|p| list.iter().position(|r| r == p))
                .map_or(0, |i| i + 1);
            let menu = popup(
                root,
                rect(x, 14., width, 31.),
                &labels,
                &labels[index],
                title,
            );
            if let Some(p) = chosen {
                menu.setToolTip(Some(&NSString::from_str(&p.to_string_lossy())));
            }
            d.bind(&menu, Action::Insights(cmd));
        }
        d.icon(
            root,
            rect(w - 113., 13., 38., 31.),
            "folder.badge.plus",
            "Добавить архив RevMux",
            Action::Insights(Cmd::Add),
        );
        d.icon(
            root,
            rect(w - 65., 13., 38., 31.),
            "questionmark.circle",
            "Источники данных и правила расчёта",
            Action::Insights(Cmd::Help),
        );
    }

    pub fn draw(
        &mut self,
        runs: &Runs,
        root: &NSView,
        d: &Delegate,
        w: f64,
        h: f64,
        back: &str,
    ) -> Id<NSView> {
        d.back(root, back);
        text(root, rect(133., 15., 136., 29.), "Статистика", 20., true);
        self.projects(runs, root, d, w);
        let window = self.period();
        segments(
            root,
            d,
            rect(23., 52., w - 46., 30.),
            &["Всё время", "7 дней", "30 дней", "90 дней", "Даты…"],
            self.range,
            Cmd::Range(0),
        );
        let s = Stats::collect(
            &runs.snapshot.runs,
            &runs.rounds,
            self.scope.as_ref(),
            self.task.as_ref(),
            window,
            self.metric,
        );
        let period = if let Some((first, last)) = window {
            format!(
                "{} – {}   ·   ",
                date_label(first, true),
                date_label(last, true)
            )
        } else {
            String::new()
        };
        let mut meta = format!(
            "{period}Запусков {}   ·   Завершено {}   ·   В работе {}",
            s.total, s.finished, s.active
        );
        if s.retained > 0 {
            meta.push_str(&format!("   ·   Только сводка {}", s.retained));
        }
        hint(root, rect(28., 89., w - 56., 19.), &meta);
        let top = 113.;
        let height = match self.tab {
            1 => 492.,
            2 => 250. + s.lenses.len() as f64 * 44.,
            3 => 259. + s.comparison.len() as f64 * 41.,
            _ => 503.,
        };
        let pane = scroll(
            root,
            rect(0., top, w, h - top),
            if s.finished == 0 && !(self.tab == 3 && s.total > 0) {
                0.
            } else {
                height
            },
        );
        let width = pane.bounds().size.width;
        if s.finished == 0 && !(self.tab == 3 && s.total > 0) {
            let y = ((h - top) / 2. - 57.).max(6.);
            let label = text(
                &pane,
                rect(26., y, width - 52., 29.),
                "Нет завершённых ревью за этот период",
                17.,
                true,
            );
            label.setAlignment(NSTextAlignment::Center);
            hint(
                &pane,
                rect(15., y + 34., width - 30., 22.),
                "Измените период или откройте папку задач RevMux.",
            )
            .setAlignment(NSTextAlignment::Center);
            d.button(
                &pane,
                rect(width / 2. - 92., y + 66., 184., 32.),
                "Открыть архив…",
                Action::Insights(Cmd::Add),
            );
            return pane;
        }
        let col = (width - 48.) / 3.;
        for (i, (title, value, sub)) in [
            (
                "Общее время",
                if s.timed == 0 {
                    "—".into()
                } else {
                    time(s.duration as f64)
                },
                format!("Задач {} · замеров {}", s.tasks, s.timed),
            ),
            (
                "Учтено токенов",
                tokens(&s.bill),
                format!(
                    "Полные данные · {}",
                    total_label(s.tokens_known, s.finished)
                ),
            ),
            (
                "Цена API, оценка",
                price(&s.bill),
                format!("Одна оценка · {}", total_label(s.cost_known, s.finished)),
            ),
        ]
        .into_iter()
        .enumerate()
        {
            let x = 24. + i as f64 * col;
            fill(
                &pane,
                rect(x, 3., col - 5., 81.),
                &NSColor::quaternaryLabelColor().colorWithAlphaComponent(0.05),
                11.,
            );
            hint(&pane, rect(x + 13., 10., col - 25., 17.), title);
            let t = text(
                &pane,
                rect(x + 13., 29., col - 24., 28.),
                &value,
                if value.chars().count() > 13 { 16. } else { 20. },
                true,
            );
            if i > 0 {
                t.setToolTip(Some(&NSString::from_str(&detail(&s.bill))));
            }
            hint(&pane, rect(x + 13., 59., col - 22., 19.), &sub);
        }
        segments(
            &pane,
            d,
            rect(24., 97., width - 48., 31.),
            if self.task.is_some() {
                &["Динамика", "Этапы", "Линзы", "Раунды"]
            } else {
                &["Динамика", "Этапы", "Линзы"]
            },
            self.tab,
            Cmd::Tab(0),
        );
        match self.tab {
            1 => phases(&pane, width, &s),
            2 => lenses(&pane, width, &s),
            3 => comparison(&pane, width, &s, runs),
            _ => self.graph(&pane, d, width, &s, window),
        }
        pane
    }

    fn graph(&self, p: &NSView, d: &Delegate, w: f64, s: &Stats, window: Option<(i64, i64)>) {
        let fmt: fn(f64) -> String = match self.metric {
            1 | 3 => compact,
            2 => money,
            _ => time,
        };
        let vals: Vec<_> = s.series.iter().map(|(_, v)| *v).collect();
        let (mean, median) = both(&vals, fmt);
        let options = ["Время", "Токены", "Цена API", "Замечания"].map(str::to_owned);
        let pick = popup(
            p,
            rect(24., 141., 148., 30.),
            &options,
            &options[self.metric],
            "Показатель графика",
        );
        d.bind(&pick, Action::Insights(Cmd::Metric(0)));
        let title = format!("Среднее  {mean}     ·     Медиана  {median}");
        let summary = text(p, rect(181., 147., w - 211., 22.), &title, 14., true);
        right(&summary);
        if vals.is_empty() {
            text(
                p,
                rect(21., 221., w - 42., 24.),
                "Нет полных значений для графика",
                16.,
                true,
            )
            .setAlignment(NSTextAlignment::Center);
            hint(
                p,
                rect(21., 255., w - 42., 21.),
                "Неполные данные входят в общий расход, но не в среднее и медиану.",
            )
            .setAlignment(NSTextAlignment::Center);
        } else {
            let points = data::trend(&s.series, window, fmt);
            trend::draw(p, rect(28., 178., w - 56., 194.), &points, fmt);
        }
        hint(
            p,
            rect(29., 380., w - 58., 21.),
            &format!(
                "На графике {} завершённых ревью. Дата соответствует началу ревью.",
                total_label(vals.len(), s.finished)
            ),
        );
        fill(
            p,
            rect(29., 407., w - 58., 1.),
            &NSColor::separatorColor(),
            0.,
        );
        text(
            p,
            rect(29., 421., w - 58., 22.),
            &format!(
                "Повторных раундов {}    ·    Повторов исполнителей {}    ·    С ошибками {}",
                s.repeats, s.retries, s.degraded
            ),
            13.,
            true,
        );
        hint(
            p,
            rect(29., 451., w - 58., 21.),
            "Раунды считаются по папке задачи. Наличие правок между ними неизвестно.",
        );
    }
}

fn comparison(p: &NSView, w: f64, s: &Stats, runs: &Runs) {
    let Some(first) = s
        .comparison
        .first()
        .and_then(|i| runs.snapshot.runs.get(*i))
    else {
        return;
    };
    text(p, rect(29., 141., w - 335., 23.), &first.task, 15., true);
    right(&hint(
        p,
        rect(w - 305., 144., 275., 19.),
        &format!(
            "Повторных {}   ·   Повторов агента {}",
            s.repeats, s.retries
        ),
    ));
    hint(p, rect(30., 175., w - 375., 20.), "Раунд");
    let cols = [
        (w - 365., 93., "Время"),
        (w - 264., 90., "Токены"),
        (w - 170., 140., "Цена API"),
    ];
    for (x, width, name) in cols {
        right(&hint(p, rect(x, 175., width, 19.), name));
    }
    for (i, index) in s.comparison.iter().enumerate() {
        let r = &runs.snapshot.runs[*index];
        let b = r.metrics.bill();
        let y = 199. + i as f64 * 41.;
        fill(p, rect(30., y, w - 60., 1.), &NSColor::separatorColor(), 0.);
        let (status, color) = state(r.state);
        fill(p, rect(32., y + 17., 8., 8.), &color, 4.);
        let name = text(p, rect(48., y + 11., w - 414., 22.), &r.round, 13., true);
        name.setToolTip(Some(&NSString::from_str(&format!(
            "{} · {} · {}",
            r.round, r.profile, status
        ))));
        for ((x, width, _), value) in cols.into_iter().zip([
            r.metrics
                .duration_ms
                .map(elapsed)
                .unwrap_or_else(|| status.into()),
            tokens(&b),
            price(&b),
        ]) {
            let l = text(p, rect(x, y + 11., width, 21.), &value, 13., false);
            right(&l);
            l.setToolTip(Some(&NSString::from_str(&detail(&b))));
        }
    }
    hint(
        p,
        rect(29., 211. + s.comparison.len() as f64 * 41., w - 58., 19.),
        "В итогах только завершённые раунды. RevMux не сообщает, были ли правки.",
    );
}

fn phases(p: &NSView, w: f64, s: &Stats) {
    let times = s.phases.each_ref().map(|r| r.times.iter().sum::<f64>());
    let sum = times.iter().sum::<f64>();
    let colors = [
        NSColor::systemBlueColor(),
        NSColor::systemPurpleColor(),
        NSColor::systemOrangeColor(),
    ];
    let mut x = 30.;
    for (v, c) in times.iter().zip(&colors) {
        let width = if sum > 0. { (w - 60.) * v / sum } else { 0. };
        if width > 0. {
            fill(p, rect(x, 148., width, 12.), c, 2.);
        }
        x += width;
    }
    hint(
        p,
        rect(30., 171., w - 60., 20.),
        "Доля от времени этапов. Параллельные участники не увеличивают длительность этапа.",
    );
    for (i, row) in s.phases.iter().enumerate() {
        let y = 205. + i as f64 * 81.;
        let share = if sum > 0. {
            format!("{:.0} %", 100. * times[i] / sum)
        } else {
            "—".into()
        };
        fill(p, rect(30., y + 6., 9., 9.), &colors[i], 4.5);
        text(
            p,
            rect(48., y, w * 0.34, 23.),
            &format!("{}    {share}", stage_name(PHASES[i])),
            15.,
            true,
        );
        let (mean, median) = both(&row.times, time);
        let summary = if row.times.is_empty() {
            "—".into()
        } else {
            time(times[i])
        };
        let t = text(
            p,
            rect(w * 0.40, y, w * 0.60 - 30., 23.),
            &format!(
                "{}   ·   {} ток.   ·   {}",
                summary,
                tokens(&row.bill),
                price(&row.bill)
            ),
            14.,
            true,
        );
        right(&t);
        t.setToolTip(Some(&NSString::from_str(&detail(&row.bill))));
        hint(
            p,
            rect(48., y + 29., w - 77., 21.),
            &format!(
                "Среднее  {mean}    ·    Медиана  {median}    ·    Раундов {}    ·    Повторов {}",
                row.times.len(),
                row.retries
            ),
        );
        fill(
            p,
            rect(30., y + 63., w - 60., 1.),
            &NSColor::separatorColor(),
            0.,
        );
    }
    hint(
        p,
        rect(29., 453., w - 58., 19.),
        "Этап без длительности не участвует в расчёте долей. Цена API указана в долларах.",
    );
}

fn lenses(p: &NSView, w: f64, s: &Stats) {
    let mut rows: Vec<_> = s.lenses.iter().collect();
    rows.sort_by(|(a, x), (b, y)| {
        a.starts_with('[')
            .cmp(&b.starts_with('['))
            .then_with(|| y.data.confirmed.cmp(&x.data.confirmed))
            .then_with(|| y.data.raised.cmp(&x.data.raised))
            .then_with(|| a.cmp(b))
    });
    if rows.is_empty() {
        hint(
            p,
            rect(29., 169., w - 58., 22.),
            "Нет данных о линзах в выбранных раундах.",
        );
        return;
    }
    hint(
        p,
        rect(30., 141., w - 60., 20.),
        "Доля подтверждённых среди проверенных. Если автор неизвестен, показана группа линз.",
    );
    let columns = [
        (w - 450., 67., "Раунды"),
        (w - 382., 64., "Нашли"),
        (w - 315., 113., "Подтв. / проверено"),
        (w - 201., 85., "Отклонили"),
        (w - 109., 75., "Доля"),
    ];
    hint(p, rect(30., 176., w - 495., 19.), "Линза");
    for (x, width, label) in columns {
        right(&hint(p, rect(x, 176., width, 19.), label));
    }
    for (i, (name, row)) in rows.into_iter().enumerate() {
        let y = 198. + i as f64 * 44.;
        let a = &row.data;
        fill(p, rect(30., y, w - 60., 1.), &NSColor::separatorColor(), 0.);
        let caption = text(p, rect(30., y + 11., w - 484., 21.), name, 14., true);
        let tip = NSString::from_str(&format!(
            "{name}\nПодтверждено или уточнено · {}\nОтклонено · {}\nНесущественно · {}\nБыло до правок · {}\nБез проверки · {}\nНеоднозначная атрибуция · {}",
            a.confirmed, a.rejected, a.immaterial, a.pre_existing, a.unverified, a.ambiguous
        ));
        caption.setToolTip(Some(&tip));
        let share = if row.judged() == 0 {
            "—".into()
        } else {
            format!("{:.0} %", 100. * a.confirmed as f64 / row.judged() as f64)
        };
        for ((x, width, _), value) in columns.into_iter().zip([
            row.count.to_string(),
            a.raised.to_string(),
            if row.judged() == 0 {
                "—".into()
            } else {
                format!("{} / {}", a.confirmed, row.judged())
            },
            a.rejected.to_string(),
            share,
        ]) {
            let field = text(p, rect(x, y + 11., width, 21.), &value, 13., false);
            right(&field);
            field.setToolTip(Some(&tip));
        }
    }
    hint(
        p,
        rect(30., 209. + s.lenses.len() as f64 * 44., w - 60., 21.),
        "Наведите на линзу для разбивки. Синтез может объединить несколько находок.",
    );
}
