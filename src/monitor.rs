//! Read-only observation of local RevMux rounds.
mod measure;

use measure::{Events, Report};
use std::path::PathBuf;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub runs: Vec<Run>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Run {
    pub metrics: crate::metrics::Metrics,
    #[serde(skip)]
    pub archived_only: bool,
    pub dir: PathBuf,
    pub task: String,
    pub round: String,
    pub profile: String,
    pub stage: String,
    pub state: State,
    pub started: String,
    pub updated: String,
    #[serde(skip)]
    pub agents: Vec<Agent>,
    #[serde(skip)]
    pub events: Vec<String>,
    pub findings: Option<usize>,
}

impl Run {
    pub fn has_result(&self) -> bool {
        self.metrics.finished && matches!(self.state, State::Complete | State::Degraded)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum State {
    Running,
    Complete,
    Degraded,
    Canceled,
    Interrupted,
    #[default]
    Unknown,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Agent {
    pub name: String,
    pub runner: String,
    pub lenses: Vec<String>,
    pub status: String,
    pub detail: String,
}

#[derive(Default)]
pub struct Monitor {
    rounds: HashMap<PathBuf, Cached>,
    active_order: Vec<PathBuf>,
    roots: Vec<PathBuf>,
    listed: Option<Instant>,
    archive_warnings: Vec<String>,
}

use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::unix::{
    ffi::OsStrExt,
    fs::{MetadataExt, OpenOptionsExt},
};
use std::path::Path;
use std::time::{Duration, Instant};

// Darwin sys/proc_info.h, vnode_fdinfowithpath: proc_fileinfo followed by vnode_info_path.
#[repr(C)]
struct VnodeFdPath {
    flags: u32,
    status: u32,
    offset: i64,
    kind: i32,
    guard_flags: u32,
    vnode: libc::vnode_info_path,
}

fn descriptor_path(pid: i32, fd: i32) -> io::Result<PathBuf> {
    let mut info = std::mem::MaybeUninit::<VnodeFdPath>::zeroed();
    let size = size_of::<VnodeFdPath>() as i32;
    // SAFETY: PROC_PIDFDVNODEPATHINFO (2) writes this Darwin struct to the supplied buffer.
    let count = unsafe { libc::proc_pidfdinfo(pid, fd, 2, info.as_mut_ptr().cast(), size) };
    if count != size {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: the kernel returned a full struct; read only its fixed-size byte array.
    let name = unsafe { info.assume_init() }.vnode.vip_path;
    let bytes: Vec<u8> = name
        .into_iter()
        .flatten()
        .take_while(|&b| b != 0)
        .map(|b| b as u8)
        .collect();
    Ok(PathBuf::from(OsStr::from_bytes(&bytes)))
}

/// Only file descriptors held by a RevMux process owned by this user.
fn live_dirs(warnings: &mut Vec<String>) -> io::Result<HashSet<PathBuf>> {
    const PROC_UID_ONLY: u32 = 4; // Darwin sys/proc_info.h
    // SAFETY: libproc writes PIDs only, within the byte count passed to it.
    let uid = unsafe { libc::getuid() };
    let mut pids = vec![0i32; 1024];
    loop {
        let capacity = std::mem::size_of_val(pids.as_slice());
        let n = unsafe {
            libc::proc_listpids(
                PROC_UID_ONLY,
                uid,
                pids.as_mut_ptr().cast(),
                capacity as i32,
            )
        };
        if n <= 0 {
            return Err(io::Error::last_os_error());
        }
        if (n as usize) < capacity {
            pids.truncate(n as usize / size_of::<i32>());
            break;
        }
        pids.resize(pids.len() * 2, 0);
    }
    let mut dirs = HashSet::new();
    for pid in pids {
        let mut name = [0u8; 64];
        // SAFETY: the name buffer is writable and its capacity is given in bytes.
        let len = unsafe { libc::proc_name(pid, name.as_mut_ptr().cast(), name.len() as u32) };
        if len != 6 || &name[..6] != b"revmux" {
            continue;
        }
        let mut entries = vec![
            libc::proc_fdinfo {
                proc_fd: 0,
                proc_fdtype: 0
            };
            64
        ];
        loop {
            let capacity = std::mem::size_of_val(entries.as_slice());
            // SAFETY: PROC_PIDLISTFDS returns a packed array of proc_fdinfo records.
            let n = unsafe {
                libc::proc_pidinfo(
                    pid,
                    libc::PROC_PIDLISTFDS,
                    0,
                    entries.as_mut_ptr().cast(),
                    capacity as i32,
                )
            };
            if n <= 0 {
                if io::Error::last_os_error().raw_os_error() != Some(libc::ESRCH) {
                    warnings.push(format!("Нет доступа к процессу RevMux {pid}"));
                }
                entries.clear();
                break;
            }
            if (n as usize) < capacity {
                entries.truncate(n as usize / size_of::<libc::proc_fdinfo>());
                break;
            }
            entries.resize(entries.len() * 2, entries[0]);
        }
        for entry in entries {
            if entry.proc_fd <= 2 || entry.proc_fdtype != libc::PROX_FDTYPE_VNODE as u32 {
                continue;
            }
            match descriptor_path(pid, entry.proc_fd) {
                Ok(path)
                    if matches!(
                        path.file_name().and_then(OsStr::to_str),
                        Some("events.jsonl" | "manifest.json")
                    ) =>
                {
                    if let Some(dir) = path.parent()
                        && let Ok(dir) = dir.canonicalize()
                    {
                        dirs.insert(dir);
                    }
                }
                Err(e) if matches!(e.raw_os_error(), Some(libc::EPERM | libc::EACCES)) => {
                    warnings.push(format!("Нет доступа к дескрипторам процесса {pid}"));
                }
                _ => {}
            }
        }
    }
    Ok(dirs)
}

fn subdirs(root: &Path, warnings: &mut Vec<String>) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    match fs::read_dir(root) {
        Ok(entries) => {
            for entry in entries {
                match entry.and_then(|e| Ok((e.file_type()?.is_dir(), e.path()))) {
                    Ok((true, path)) => paths.push(path),
                    Ok(_) => {}
                    Err(_) => warnings.push(format!("Ошибка чтения каталога {}", root.display())),
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => warnings.push(format!("Нет доступа к каталогу {}", root.display())),
    }
    paths
}

impl Monitor {
    pub fn scan(&mut self, roots: &[PathBuf]) -> Snapshot {
        let mut warnings = Vec::new();
        let live = live_dirs(&mut warnings)
            .map_err(|_| warnings.push("Не удалось проверить процессы RevMux".into()))
            .ok();
        let complete = warnings.is_empty();
        let mut dirs = live.clone().unwrap_or_default();
        if self.roots != roots
            || self
                .listed
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
        {
            self.listed = Some(Instant::now());
            self.roots = roots.to_vec();
            let archive_warnings = warnings.len();
            let unique: HashSet<_> = roots
                .iter()
                .map(|p| p.canonicalize().unwrap_or_else(|_| p.clone()))
                .collect();
            for root in unique {
                for task in subdirs(&root, &mut warnings) {
                    for round in subdirs(&task, &mut warnings) {
                        for file in ["events.jsonl", "manifest.json"] {
                            match fs::symlink_metadata(round.join(file)) {
                                Ok(m) if m.is_file() => {
                                    dirs.insert(round);
                                    break;
                                }
                                Err(e) if e.kind() != io::ErrorKind::NotFound => {
                                    warnings.push(format!(
                                        "Нет доступа к {} в {}",
                                        file,
                                        round.display()
                                    ));
                                    break;
                                }
                                _ => {}
                            }
                        }
                    }
                }
            }
            if warnings.len() == archive_warnings {
                self.rounds.retain(|dir, c| {
                    dirs.contains(dir) || c.seen_live && dir.try_exists().unwrap_or(true)
                });
            }
            self.archive_warnings = warnings[archive_warnings..].to_vec();
        } else {
            warnings.extend_from_slice(&self.archive_warnings);
        }
        dirs.extend(
            self.rounds
                .iter()
                .filter(|(_, c)| c.follow)
                .map(|(p, _)| p.clone()),
        );
        for path in dirs {
            let active = live.as_ref().and_then(|paths| {
                if paths.contains(&path) {
                    Some(true)
                } else {
                    complete.then_some(false)
                }
            });
            let cached = self
                .rounds
                .entry(path.clone())
                .or_insert_with(|| Cached::new(path));
            cached.refresh(active, &mut warnings);
        }
        let runs = self.sorted_runs();
        warnings.sort_unstable();
        warnings.dedup();
        Snapshot { runs, warnings }
    }

    fn sorted_runs(&mut self) -> Vec<Run> {
        let mut runs: Vec<_> = self.rounds.values().map(|c| c.run.clone()).collect();
        // An incomplete process scan can temporarily hide a still-running round.
        self.active_order.retain(|dir| {
            self.rounds.get(dir).is_some_and(|c| {
                c.run.state == State::Running || (c.run.state == State::Unknown && c.follow)
            })
        });
        let ranks: HashMap<_, _> = self.active_order.iter().zip(0..).collect();
        runs.sort_by(|a, b| {
            match (a.state, b.state) {
                (State::Running, State::Running) => {
                    let rank = |r: &Run| ranks.get(&r.dir).copied().unwrap_or(usize::MAX);
                    rank(a)
                        .cmp(&rank(b))
                        .then_with(|| a.started.is_empty().cmp(&b.started.is_empty()))
                        .then_with(|| instant_key(&a.started).cmp(&instant_key(&b.started)))
                }
                (State::Running, _) => std::cmp::Ordering::Less,
                (_, State::Running) => std::cmp::Ordering::Greater,
                _ => instant_key(&b.updated).cmp(&instant_key(&a.updated)),
            }
            .then_with(|| a.dir.cmp(&b.dir))
        });
        let first_new =
            runs.partition_point(|r| r.state == State::Running && ranks.contains_key(&r.dir));
        self.active_order.extend(
            runs[first_new..]
                .iter()
                .take_while(|r| r.state == State::Running)
                .map(|r| r.dir.clone()),
        );
        runs
    }
}

fn field<'a>(v: &'a Value, k: &str) -> &'a str {
    v[k].as_str().unwrap_or_default()
}
fn timestamp<'a>(v: &'a Value, key: &str) -> &'a str {
    let s = field(v, key);
    if !s.is_ascii() || s.len() < 20 {
        return "";
    }
    let date = &s.as_bytes()[..19];
    let template = b"0000-00-00T00:00:00";
    if !date.iter().zip(template).all(|(b, t)| {
        if *t == b'0' {
            b.is_ascii_digit()
        } else {
            b == t
        }
    }) {
        return "";
    }
    let yyyy = s[..4].parse::<u16>().unwrap_or(0);
    let leap = yyyy.is_multiple_of(4) && (!yyyy.is_multiple_of(100) || yyyy.is_multiple_of(400));
    let days = match &s[5..7] {
        "02" => {
            if leap {
                "29"
            } else {
                "28"
            }
        }
        "04" | "06" | "09" | "11" => "30",
        "01" | "03" | "05" | "07" | "08" | "10" | "12" => "31",
        _ => return "",
    };
    if &s[8..10] == "00"
        || &s[8..10] > days
        || &s[11..13] > "23"
        || &s[14..16] > "59"
        || &s[17..19] > "60"
    {
        return "";
    }
    let mut zone = &s[19..];
    if let Some(fraction) = zone.strip_prefix('.') {
        zone = fraction.trim_start_matches(|c: char| c.is_ascii_digit());
        if zone.len() == fraction.len() {
            return "";
        }
    }
    if zone == "Z"
        || (zone.len() == 6
            && zone.starts_with(['+', '-'])
            && &zone[3..4] == ":"
            && [&zone[1..3], &zone[4..6]]
                .iter()
                .all(|n| n.bytes().all(|b| b.is_ascii_digit()))
            && &zone[1..3] <= "23"
            && &zone[4..6] <= "59")
    {
        s
    } else {
        ""
    }
}
// Called only for timestamps accepted by timestamp(). Keep all fractional digits.
fn instant_key(s: &str) -> Option<(i64, &str)> {
    if s.is_empty() {
        return None;
    }
    let number = |digits: &str| digits.parse::<i32>().unwrap();
    // SAFETY: tm is a C record of integers and a nullable pointer. timegm reads UTC.
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    tm.tm_year = number(&s[..4]) - 1900;
    tm.tm_mon = number(&s[5..7]) - 1;
    tm.tm_mday = number(&s[8..10]);
    tm.tm_hour = number(&s[11..13]);
    tm.tm_min = number(&s[14..16]);
    tm.tm_sec = number(&s[17..19]);
    let (fraction, zone) = s[19..].split_at(s[19..].find(['Z', '+', '-'])?);
    let offset = if zone == "Z" {
        0
    } else {
        let minutes = 60 * number(&zone[1..3]) + number(&zone[4..6]);
        if zone.starts_with('-') {
            -minutes
        } else {
            minutes
        }
    };
    // SAFETY: timegm receives a valid, exclusively borrowed tm.
    Some((
        unsafe { libc::timegm(&mut tm) } - i64::from(offset) * 60,
        fraction.trim_start_matches('.').trim_end_matches('0'),
    ))
}
fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn regular(path: &Path) -> io::Result<File> {
    // Darwin maps its standard temporary directories to /private.
    let private;
    let path = if path.starts_with("/var") || path.starts_with("/tmp") {
        private = Path::new("/private").join(path.strip_prefix("/").unwrap());
        &private
    } else {
        path
    };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Ожидался обычный файл"));
    }
    Ok(file)
}

fn absent(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::NotFound || err.raw_os_error() == Some(libc::ELOOP)
}

type Stamp = (u64, u64, i64, i64);

fn json_if_changed(path: &Path, last: &mut Option<Stamp>) -> io::Result<Option<Value>> {
    let f = regular(path)?;
    let m = f.metadata()?;
    let stamp = (m.ino(), m.len(), m.mtime(), m.mtime_nsec());
    if m.len() == 0 {
        return Err(io::ErrorKind::NotFound.into());
    }
    if Some(stamp) == *last {
        return Ok(None);
    }
    if m.len() > 32 * 1024 * 1024 {
        return Err(io::Error::other("Слишком большой файл"));
    }
    let doc = serde_json::from_reader(BufReader::new(f.take(32 * 1024 * 1024)))?;
    *last = Some(stamp);
    Ok(Some(doc))
}

struct Cached {
    run: Run,
    offset: u64,
    inode: u64,
    event_metrics: Events,
    manifest_metrics: Report,
    reports: [Report; 4],
    stage_stamps: [Option<Stamp>; 3],
    manifest: Option<Stamp>,
    findings: Option<Stamp>,
    skipping: bool,
    seen_live: bool,
    canceled: bool,
    degraded: bool,
    follow: bool,
}

impl Cached {
    fn new(dir: PathBuf) -> Self {
        let name = |p: &Path| {
            p.file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned()
        };
        Self {
            run: Run {
                task: dir.parent().map(name).unwrap_or_default(),
                round: name(&dir),
                dir,
                ..Run::default()
            },
            offset: 0,
            inode: 0,
            event_metrics: Events::default(),
            manifest_metrics: Report::default(),
            reports: Default::default(),
            stage_stamps: [None; 3],
            manifest: None,
            findings: None,
            skipping: false,
            seen_live: false,
            canceled: false,
            degraded: false,
            follow: false,
        }
    }
    fn refresh(&mut self, active: Option<bool>, warnings: &mut Vec<String>) {
        let mut failed = false;
        let dir = self.run.dir.clone();
        let old_events = (self.inode, self.offset);
        let previous = self.run.state;
        let ev = self.tail(&dir.join("events.jsonl"));
        let mf = json_if_changed(&dir.join("manifest.json"), &mut self.manifest);
        let ff = json_if_changed(&dir.join("findings.json"), &mut self.findings);
        let mut changed = false;
        for (i, name) in [
            "stages/1-found.json",
            "stages/2-synthesized.json",
            "stages/3-verified.json",
        ]
        .iter()
        .enumerate()
        {
            match json_if_changed(&dir.join(name), &mut self.stage_stamps[i]) {
                Ok(Some(v)) => {
                    self.reports[i] = Report::read(&v, false);
                    changed = true;
                }
                Err(e) if absent(&e) && self.stage_stamps[i].take().is_some() => {
                    self.reports[i] = Report::default();
                    changed = true;
                }
                _ => {}
            }
        }
        let mut check = |err: io::Error, file: &str| {
            if err.kind() != io::ErrorKind::NotFound {
                failed = true;
                warnings.push(format!("Ошибка чтения {} в {}", file, dir.display()));
            }
        };
        if let Err(e) = ev {
            check(e, "events.jsonl")
        }
        match mf {
            Ok(Some(v)) => {
                changed = true;
                self.manifest_metrics = Report::read(&v, true);
                if self.manifest_metrics.finished() {
                    if self.manifest_metrics.started() {
                        self.run.started = timestamp(&v, "started_at").into();
                    }
                    self.run.updated = timestamp(&v, "finished_at").into();
                    self.run.profile = field(&v, "profile").into();
                    self.degraded |= items(&v["degraded"]).next().is_some();
                    if let Some(stage) = items(&v["stages"]).last() {
                        self.run.stage = field(stage, "name").into();
                    }
                    for a in items(&v["agents"]) {
                        let bad = a["degraded"] == true;
                        self.degraded |= bad;
                        if let Some(agent) = self.agent(field(a, "name")) {
                            agent.status = if bad {
                                "Ошибка"
                            } else {
                                "Завершён"
                            }
                            .into();
                            if agent.runner.is_empty() {
                                agent.runner = field(a, "executor").into();
                            }
                            if agent.lenses.is_empty() {
                                agent.lenses = lenses(a);
                            }
                        }
                    }
                }
            }
            Err(e) => {
                if absent(&e) && self.manifest.take().is_some() {
                    self.manifest_metrics = Report::default();
                    changed = true;
                }
                check(e, "manifest.json");
            }
            _ => {}
        }
        match ff {
            Ok(Some(v)) => {
                changed = true;
                self.reports[3] = Report::read(&v, false);
                self.run.findings = v["findings"].as_array().map(Vec::len);
                let s = &v["sources"];
                self.degraded |=
                    s["expected"] != s["reported"] || items(&s["degraded"]).next().is_some();
            }
            Err(e) => {
                if absent(&e) && self.findings.take().is_some() {
                    self.reports[3] = Report::default();
                    self.run.findings = None;
                    changed = true;
                }
                check(e, "findings.json");
            }
            _ => {}
        }
        self.seen_live |= active == Some(true);
        self.run.state = if self.canceled {
            State::Canceled
        } else if self.manifest_metrics.finished() && self.degraded {
            State::Degraded
        } else if self.manifest_metrics.finished() && !failed {
            State::Complete
        } else if active == Some(true) {
            State::Running
        } else if self.degraded {
            State::Degraded
        } else if failed || active.is_none() || self.run.started.is_empty() {
            State::Unknown
        } else {
            State::Interrupted
        };
        if changed || previous != self.run.state || old_events != (self.inode, self.offset) {
            let mut metrics =
                self.event_metrics
                    .measure(&self.reports, &self.manifest_metrics, self.run.state);
            metrics.lenses = if changed || previous != self.run.state {
                crate::outcomes::lenses(&dir)
            } else {
                std::mem::take(&mut self.run.metrics.lenses)
            };
            self.run.metrics = metrics;
        }
        self.follow = active != Some(false);
    }

    fn tail(&mut self, path: &Path) -> io::Result<()> {
        let mut f = regular(path)?;
        let meta = f.metadata()?;
        if self.inode != meta.ino() || self.offset > meta.len() {
            let seen_live = self.seen_live;
            *self = Self::new(self.run.dir.clone());
            self.seen_live = seen_live;
            self.inode = meta.ino();
        }
        if self.offset == meta.len() {
            return Ok(());
        }
        f.seek(SeekFrom::Start(self.offset))?;
        let mut reader = BufReader::new(f.take(meta.len() - self.offset));
        let mut line = Vec::new();
        loop {
            line.clear();
            let n = (&mut reader)
                .take(1024 * 1024)
                .read_until(b'\n', &mut line)?;
            if n == 0 {
                break;
            }
            let complete = line.last() == Some(&b'\n');
            if self.skipping || n == 1024 * 1024 {
                self.skipping = !complete;
                self.offset += n as u64;
                continue;
            }
            if !complete {
                break;
            }
            self.offset += n as u64;
            if let Ok(v) = serde_json::from_slice(&line) {
                self.event(&v);
            }
        }
        Ok(())
    }
    fn agent(&mut self, name: &str) -> Option<&mut Agent> {
        if name.is_empty() {
            return None;
        }
        let pos = self
            .run
            .agents
            .iter()
            .position(|a| a.name == name)
            .unwrap_or_else(|| {
                self.run.agents.push(Agent {
                    name: name.into(),
                    status: "Ожидает".into(),
                    ..Agent::default()
                });
                self.run.agents.len() - 1
            });
        self.run.agents.get_mut(pos)
    }
    fn event(&mut self, v: &Value) {
        const WORKING: &str = "Работает";
        const ANSWERING: &str = "Готовит ответ";
        let at = timestamp(v, "at");
        self.event_metrics.add(v, at);
        if self.run.started.is_empty() {
            self.run.started = at.into();
        }
        if !at.is_empty() {
            self.run.updated = at.into();
        }
        let name = field(v, "agent");
        let kind = field(v, "kind");
        let label = match kind {
            "resolved" => {
                let launch = &v["launch"];
                self.run.profile = field(&launch["profile"], "name").into();
                for a in items(&launch["agents"]) {
                    if let Some(agent) = self.agent(field(a, "name")) {
                        agent.runner = field(a, "runner").into();
                        agent.lenses = lenses(a);
                    }
                }
                "Запуск"
            }
            "stage" => {
                self.run.stage = field(v, "stage").into();
                "Стадия"
            }
            "run_canceled" => {
                self.canceled = true;
                "Запуск отменён"
            }
            "agent_started" => "Запущен",
            "agent_done" => "Завершён",
            "agent_degraded" => {
                self.degraded = true;
                "Ошибка"
            }
            "agent_retried" => "Повтор",
            "agent_progress" if name.is_empty() => return,
            "agent_progress" if field(v, "text") == "answering" => ANSWERING,
            "agent_progress" => WORKING,
            "agent_state" if field(v, "text").starts_with("idle timeout:") => {
                "Настроен таймер ожидания"
            }
            "agent_state" => "Изменение состояния",
            "findings" => "Получен результат",
            _ => return,
        };
        if let Some(agent) = self.agent(name) {
            // Log only the start of a progress burst, even when agents interleave.
            if kind == "agent_progress" && matches!(agent.status.as_str(), WORKING | ANSWERING) {
                label.clone_into(&mut agent.status);
                return;
            }
            agent.status = label.into();
            agent.detail = if kind == "agent_degraded" {
                failure_reason(field(v, "text")).into()
            } else {
                at.into()
            };
        }
        let subject = if kind == "stage" {
            &self.run.stage
        } else {
            name
        };
        self.run.events.push(format!("{at} {subject} {label}"));
        if self.run.events.len() > 40 {
            self.run.events.remove(0);
        }
    }
}
// Raw CLI messages can include credentials, commands and repository contents.
fn failure_reason(message: &str) -> &'static str {
    if message.contains("executable file not found") {
        "Исполнитель не найден"
    } else if message.contains("returned no findings object") {
        "Ответ без результата"
    } else if message.contains("timeout") || message.contains("timed out") {
        "Истекло время ожидания"
    } else if message.contains("rate limit") || message.contains("429") {
        "Лимит запросов"
    } else if message.contains("permission denied") {
        "Нет доступа"
    } else if message.contains("exit status") {
        "Исполнитель завершился с ошибкой"
    } else {
        "Подробности в журнале"
    }
}

fn lenses(v: &Value) -> Vec<String> {
    items(&v["lenses"])
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn partial_record_retry_error_and_late_participant() {
        let tmp = tempfile::tempdir().unwrap();
        let mut c = Cached::new(tmp.path().to_owned());
        let mut f = File::create(tmp.path().join("events.jsonl")).unwrap();
        writeln!(f, "broken").unwrap();
        write!(
            f,
            r#"{{"kind":"agent_retried","agent":"late","text":"private""#
        )
        .unwrap();
        c.refresh(Some(true), &mut vec![]);
        assert!(c.run.events.is_empty());
        writeln!(f, "}}").unwrap();
        c.refresh(Some(true), &mut vec![]);
        assert_eq!(c.run.agents[0].status, "Повтор");
        c.refresh(Some(true), &mut vec![]);
        assert_eq!(c.run.events.len(), 1);
        assert!(!c.run.events[0].contains("private"));
        writeln!(f, r#"{{"kind":"agent_degraded","agent":"late"}}"#).unwrap();
        c.refresh(Some(false), &mut vec![]);
        assert_eq!(c.run.state, State::Degraded);
    }
    #[test]
    fn progress_keeps_stage_and_outcomes_in_the_log() {
        use serde_json::json;
        let mut c = Cached::new(PathBuf::new());
        c.event(&json!({"kind":"stage","stage":"find"}));
        c.event(&json!({"kind":"agent_done","agent":"success"}));
        c.event(&json!({"kind":"agent_degraded","agent":"failed"}));
        for i in 0..100 {
            let at = format!("2026-12-01T00:00:00.{i:02}Z");
            c.event(&json!({"kind":"agent_progress","agent":"a","at":at}));
            let text = if i % 2 == 0 { "private" } else { "answering" };
            c.event(&json!({"kind":"agent_progress","agent":"b","at":at,"text":text}));
        }
        assert_eq!(c.run.events.len(), 5);
        assert!(c.run.events[0].ends_with("find Стадия"));
        assert!(c.run.events[1].ends_with("success Завершён"));
        assert!(c.run.events[2].ends_with("failed Ошибка"));
        assert_eq!(c.run.updated, "2026-12-01T00:00:00.99Z");
        assert_eq!(c.run.agents[3].status, "Готовит ответ");
        assert_eq!(c.run.agents[3].detail, "2026-12-01T00:00:00.00Z");
        c.event(&json!({"kind":"agent_retried","agent":"a"}));
        c.event(&json!({"kind":"agent_progress","agent":"a"}));
        assert_eq!(c.run.events.len(), 7);
    }
    #[test]
    fn cancellation_overrides_agent_error() {
        let tmp = tempfile::tempdir().unwrap();
        let mut c = Cached::new(tmp.path().to_owned());
        fs::write(
            tmp.path().join("events.jsonl"),
            "{\"kind\":\"agent_degraded\"}\n{\"kind\":\"run_canceled\"}\n",
        )
        .unwrap();
        c.refresh(Some(false), &mut vec![]);
        assert_eq!(c.run.state, State::Canceled);
        assert!(c.run.events.last().unwrap().ends_with("Запуск отменён"));
    }
    #[test]
    fn archive_warning_survives_intermediate_scan() {
        let tmp = tempfile::tempdir().unwrap();
        let invalid = tmp.path().join("not-a-directory");
        fs::write(&invalid, b"").unwrap();
        let roots = [invalid];
        let mut monitor = Monitor::default();
        let first = monitor.scan(&roots);
        assert!(!first.warnings.is_empty());
        assert_eq!(monitor.scan(&roots).warnings, first.warnings);
    }
    #[test]
    fn errors_never_repeat_cli_text() {
        assert_eq!(
            failure_reason("private prompt: executable file not found"),
            "Исполнитель не найден"
        );
        assert_eq!(
            failure_reason("private prompt: unknown error"),
            "Подробности в журнале"
        );
    }
    #[test]
    fn history_follows_selected_roots() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("task/round");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("events.jsonl"), "").unwrap();
        let dir = dir.canonicalize().unwrap();
        let roots = [tmp.path().to_owned()];
        let mut monitor = Monitor::default();
        assert!(monitor.scan(&roots).runs.iter().any(|r| r.dir == dir));
        assert!(!monitor.scan(&[]).runs.iter().any(|r| r.dir == dir));
    }
    #[test]
    fn removes_deleted_history_and_deduplicates_aliases() {
        let root = tempfile::tempdir().unwrap();
        let alias = root.path().join("alias");
        let tasks = root.path().join("tasks");
        let dir = tasks.join("task/round");
        fs::create_dir_all(&dir).unwrap();
        std::os::unix::fs::symlink(&tasks, &alias).unwrap();
        fs::write(dir.join("manifest.json"), "incomplete").unwrap();
        let roots = [tasks, alias];
        let dir = dir.canonicalize().unwrap();
        let mut monitor = Monitor::default();
        let snap = monitor.scan(&roots);
        assert_eq!(snap.runs.iter().filter(|r| r.dir == dir).count(), 1);
        assert_eq!(
            snap.warnings
                .iter()
                .filter(|w| w.ends_with(&*dir.to_string_lossy()))
                .count(),
            1
        );
        fs::remove_dir_all(&dir).unwrap();
        monitor.rounds.get_mut(&dir).unwrap().seen_live = true;
        monitor.listed = None;
        assert!(!monitor.scan(&roots).runs.iter().any(|r| r.dir == dir));
    }
    #[test]
    fn active_order_survives_updates_and_appends_new_rounds() {
        let early = "2026-12-01T00:00:00Z";
        let middle = "2026-12-01T00:00:01Z";
        let late = "2026-12-01T00:00:02Z";
        let mut monitor = Monitor::default();
        let mut scan = |changes: &[(&str, State, &str, &str)], expected: &[&str]| {
            for &(dir, state, started, updated) in changes {
                let dir = PathBuf::from(dir);
                let mut c = Cached::new(dir.clone());
                c.run.state = state;
                c.run.started = started.into();
                c.run.updated = updated.into();
                c.follow = matches!(state, State::Running | State::Unknown);
                monitor.rounds.insert(dir, c);
            }
            let runs = monitor.sorted_runs();
            let dirs: Vec<_> = runs.iter().map(|r| r.dir.to_str().unwrap()).collect();
            assert_eq!(dirs, expected);
        };
        use State::{Complete, Running, Unknown};

        scan(
            &[("a", Running, middle, early), ("b", Running, early, middle)],
            &["b", "a"],
        );
        scan(&[("a", Running, middle, late)], &["b", "a"]);
        scan(
            &[
                ("d", Running, middle, late),
                ("e", Running, early, early),
                ("c", Running, middle, early),
                ("f", Running, "", ""),
            ],
            &["b", "a", "e", "c", "d", "f"],
        );
        scan(
            &[("f", Running, early, middle), ("b", Running, late, late)],
            &["b", "a", "e", "c", "d", "f"],
        );
        scan(
            &[("b", Unknown, late, late), ("g", Running, early, middle)],
            &["a", "e", "c", "d", "f", "g", "b"],
        );
        scan(
            &[
                ("b", Running, late, late),
                ("a", Complete, middle, middle),
                ("e", Complete, early, late),
            ],
            &["b", "c", "d", "f", "g", "e", "a"],
        );
        scan(
            &[("e", Running, early, late)],
            &["b", "c", "d", "f", "g", "e", "a"],
        );
    }
    #[test]
    fn ordering_uses_utc_and_subseconds() {
        assert!(
            instant_key("2026-11-01T01:10:00-05:00") > instant_key("2026-11-01T01:50:00-04:00")
        );
        assert!(instant_key("2026-11-01T00:00:00.1Z") > instant_key("2026-11-01T00:00:00Z"));
        assert_eq!(
            instant_key("2026-11-01T00:00:00.10Z"),
            instant_key("2026-11-01T01:00:00.1+01:00")
        );
    }
    #[test]
    fn agent_done_is_not_completion() {
        let tmp = tempfile::tempdir().unwrap();
        let mut c = Cached::new(tmp.path().to_owned());
        fs::write(
            tmp.path().join("events.jsonl"),
            "{\"kind\":\"agent_done\",\"agent\":\"a\",\"at\":\"2026-12-01T00:00:00Z\"}\n",
        )
        .unwrap();
        fs::write(tmp.path().join("manifest.json"), "").unwrap();
        c.refresh(Some(false), &mut vec![]);
        assert_eq!(c.run.state, State::Interrupted);
        c.refresh(None, &mut vec![]);
        assert_eq!(c.run.state, State::Unknown);
    }
}

#[cfg(test)]
mod measurement_tests {
    use super::*;
    use serde_json::json;
    use std::io::Write;

    #[test]
    fn empty_removed_and_zero_time_reports_release_cached_results() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let manifest = dir.join("manifest.json");
        let findings = dir.join("findings.json");
        fs::write(
            dir.join("events.jsonl"),
            r#"{"kind":"stage","stage":"find","at":"1970-01-01T00:00:01Z"}
"#,
        )
        .unwrap();
        let mut cache = Cached::new(dir.into());
        for empty in [true, false] {
            fs::write(&manifest, r#"{"started_at":"0001-01-01T00:00:00Z","finished_at":"1970-01-01T00:00:02Z","duration_ms":1000}"#).unwrap();
            fs::write(&findings, r#"{"findings":[]}"#).unwrap();
            cache.refresh(Some(true), &mut vec![]);
            assert_eq!(cache.run.state, State::Complete);
            assert_eq!(cache.run.started, "1970-01-01T00:00:01Z");
            assert_eq!(cache.run.findings, Some(0));
            if empty {
                fs::write(&manifest, "").unwrap();
                fs::write(&findings, "").unwrap();
            } else {
                fs::remove_file(&manifest).unwrap();
                fs::remove_file(&findings).unwrap();
            }
            cache.refresh(Some(true), &mut vec![]);
            assert_eq!(cache.run.state, State::Running);
            assert!(!cache.run.metrics.finished);
            assert_eq!(cache.run.metrics.duration_ms, None);
            assert_eq!(cache.run.findings, None);
        }
        fs::write(
            &manifest,
            r#"{"finished_at":"0001-01-01T00:00:00Z","duration_ms":0}"#,
        )
        .unwrap();
        cache.refresh(Some(true), &mut vec![]);
        assert_eq!(cache.run.state, State::Running);
        assert!(!cache.run.metrics.finished);
        assert_eq!(cache.run.metrics.duration_ms, None);
    }

    #[test]
    fn live_snapshots_and_manifest_overlay_parallel_steps_once() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        fs::create_dir(dir.join("stages")).unwrap();
        let mut events = File::create(dir.join("events.jsonl")).unwrap();
        for event in [
            json!({"kind":"resolved","at":"1970-01-01T01:00:00.123456+01:00","launch":{
                "agents":[{"name":"find","runner":"codex/a:high"},{"name":"b","runner":"agy/z"}],
                "stages":[{"name":"verify","runner":"opencode/provider/model:high"}]}}),
            json!({"kind":"stage","stage":"find","at":"1969-12-31T20:00:00.124-04:00"}),
            json!({"kind":"agent_started","agent":"find","at":"1970-01-01T00:00:00.125Z"}),
            json!({"kind":"agent_started","agent":"b","at":"1970-01-01T00:00:00.130Z"}),
            json!({"kind":"agent_retried","agent":"find","at":"1970-01-01T00:00:00.140Z"}),
            json!({"kind":"agent_started","agent":"find","at":"1970-01-01T00:00:00.145Z"}),
            json!({"kind":"agent_state","agent":"find","text":"model: actual"}),
            json!({"kind":"agent_done","agent":"b","at":"1970-01-01T00:00:00.150Z"}),
            json!({"kind":"agent_done","agent":"find","at":"1970-01-01T00:00:00.160Z"}),
            json!({"kind":"stage","stage":"verify","at":"1970-01-01T00:00:00.170Z"}),
            json!({"kind":"agent_started","agent":"verify src/a","at":"1970-01-01T00:00:00.175Z"}),
            json!({"kind":"agent_started","agent":"verify b","at":"1970-01-01T00:00:00.178Z"}),
        ] {
            writeln!(events, "{event}").unwrap();
        }
        let mut cache = Cached::new(dir.into());
        cache.refresh(Some(true), &mut vec![]);
        let m = &cache.run.metrics;
        assert_eq!(
            (m.started_ms, m.duration_ms, m.finished, m.retries),
            (Some(123), None, false, 1)
        );
        assert_eq!(m.stages.len(), 2);
        assert_eq!(m.stages[0].duration_ms, Some(46));
        assert!(m.stages[0].model.is_empty());
        assert_eq!((m.steps[0].duration_ms, m.steps[0].retries), (Some(35), 1));
        assert_eq!(
            (&*m.steps[0].model, &*m.steps[0].executor),
            ("actual", "codex")
        );
        assert_eq!(m.steps[1].duration_ms, Some(20));
        assert_eq!(
            (
                &*m.steps[2].name,
                &*m.steps[2].stage,
                &*m.steps[2].model,
                &*m.steps[2].executor
            ),
            ("verify src/a", "verify", "provider/model", "opencode")
        );
        assert_eq!(
            (m.steps[2].started_ms, m.steps[2].duration_ms),
            (Some(175), None)
        );

        let snapshot = json!({"stats":{"tokens":12,"stages":[{"name":"find","duration_ms":42,"tokens":12}]},"sources":{"agents":[{"name":"find","raised":0,"tokens":12,"requested_model":"fallback"}]}});
        fs::write(dir.join("stages/1-found.json"), snapshot.to_string()).unwrap();
        fs::write(dir.join("stages/2-synthesized.json"), snapshot.to_string()).unwrap();
        write!(events, r#"{{"kind":"agent_done","agent":"verify src/a""#).unwrap();
        fs::write(
            dir.join("manifest.json"),
            r#"{"finished_at":"2026-02-30T00:00:00Z","tokens":0,"duration_ms":0}"#,
        )
        .unwrap();
        cache.refresh(Some(true), &mut vec![]);
        let m = &cache.run.metrics;
        assert!(!m.finished);
        assert_eq!(m.duration_ms, None);
        assert_eq!(m.tokens, Some(12));
        assert_eq!(
            (m.stages[0].duration_ms, m.stages[0].tokens),
            (Some(42), Some(12))
        );
        assert_eq!((m.steps[0].raised, m.steps[0].tokens), (Some(0), Some(12)));
        assert_eq!(m.steps[0].model, "actual");
        assert_eq!(m.steps[2].duration_ms, None);

        writeln!(events, r#","at":"1970-01-01T00:00:00.190Z"}}"#).unwrap();
        writeln!(
            events,
            r#"{{"kind":"agent_done","agent":"verify b","at":"1970-01-01T00:00:00.210Z"}}"#
        )
        .unwrap();
        cache.refresh(Some(false), &mut vec![]);
        let m = &cache.run.metrics;
        assert_eq!(m.duration_ms, Some(87));
        assert_eq!(m.stages[1].duration_ms, Some(40));
        assert_eq!(
            (m.steps[2].duration_ms, m.steps[3].duration_ms),
            (Some(15), Some(32))
        );

        let manifest = json!({
            "finished_at":"1970-01-01T00:00:00.220Z", "duration_ms":0, "tokens":0,
            "stages":[{"name":"verify","duration_ms":0}],
            "agents":[{"name":"find","actual_model":"final","tokens":0},
                      {"name":"b","model":"","requested_model":"requested"}]
        });
        fs::write(dir.join("manifest.json"), manifest.to_string()).unwrap();
        cache.refresh(Some(false), &mut vec![]);
        let m = cache.run.metrics.clone();
        assert!(m.finished);
        assert_eq!(
            (m.duration_ms, m.tokens, m.stages[1].duration_ms),
            (Some(0), None, Some(0))
        );
        assert_eq!((&*m.steps[0].model, m.steps[0].tokens), ("final", None));
        assert_eq!(m.steps[1].model, "requested");
        assert_eq!(m.steps.len(), 4);
        cache.refresh(Some(false), &mut vec![]);
        assert_eq!(cache.run.metrics, m);
    }
}
