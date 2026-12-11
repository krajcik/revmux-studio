//! Read-only observation of local RevMux rounds.
use std::path::PathBuf;

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Snapshot {
    pub runs: Vec<Run>,
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Run {
    pub dir: PathBuf,
    pub task: String,
    pub round: String,
    pub profile: String,
    pub stage: String,
    pub state: State,
    pub started: String,
    pub updated: String,
    pub agents: Vec<Agent>,
    pub events: Vec<String>,
    pub findings: Option<usize>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum State {
    Running,
    Complete,
    Degraded,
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
    roots: Vec<PathBuf>,
    listed: Option<Instant>,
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
use std::process::Command;
use std::time::{Duration, Instant};

/// Only file descriptors held by a RevMux process owned by this user.
fn live_dirs() -> io::Result<HashSet<PathBuf>> {
    // SAFETY: getuid takes no arguments and reads the real user ID.
    let uid = unsafe { libc::getuid() }.to_string();
    let processes = Command::new("/usr/bin/pgrep")
        .args(["-U", &uid, "-x", "revmux"])
        .output()?;
    if processes.status.code() == Some(1) {
        return Ok(HashSet::new());
    }
    if !processes.status.success() {
        return Err(io::Error::other("pgrep"));
    }
    let pids = String::from_utf8_lossy(&processes.stdout)
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(",");
    let files = Command::new("/usr/sbin/lsof")
        .args([
            "-nP",
            "-a",
            "-p",
            &pids,
            "-u",
            &uid,
            "-c",
            "/^revmux$/",
            "-F0fn",
        ])
        .output()?;
    if !files.status.success() && files.stdout.is_empty() {
        return Err(io::Error::other("lsof"));
    }
    let mut dirs = HashSet::new();
    let mut descriptor = false;
    for field in files.stdout.split(|b| *b == 0) {
        let field = field.strip_prefix(b"\n").unwrap_or(field);
        match field.split_first() {
            Some((b'f', value)) => descriptor = value.first().is_some_and(u8::is_ascii_digit),
            Some((b'n', value)) if descriptor => {
                let path = Path::new(OsStr::from_bytes(value));
                if path.is_absolute()
                    && matches!(
                        path.file_name().and_then(OsStr::to_str),
                        Some("events.jsonl" | "manifest.json")
                    )
                    && let Some(dir) = path.parent()
                {
                    dirs.insert(dir.canonicalize().unwrap_or_else(|_| dir.to_owned()));
                }
            }
            _ => {}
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
        let live = live_dirs()
            .map_err(|_| warnings.push("Не удалось проверить процессы RevMux".into()))
            .ok();
        let mut dirs = live.clone().unwrap_or_default();
        if self.roots != roots
            || self
                .listed
                .is_none_or(|t| t.elapsed() >= Duration::from_secs(30))
        {
            self.listed = Some(Instant::now());
            self.roots = roots.to_vec();
            let mut recent = Vec::new();
            for root in roots {
                for task in subdirs(root, &mut warnings) {
                    for round in subdirs(&task, &mut warnings) {
                        for file in ["events.jsonl", "manifest.json"] {
                            match fs::symlink_metadata(round.join(file)) {
                                Ok(m) if m.is_file() => {
                                    recent.push((m.modified().ok(), round));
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
            recent.sort_unstable_by(|a, b| b.cmp(a));
            dirs.extend(recent.into_iter().take(50).map(|(_, p)| p));
        }
        dirs.extend(
            self.rounds
                .iter()
                .filter(|(_, c)| c.follow)
                .map(|(p, _)| p.clone()),
        );
        for dir in dirs {
            let path = dir.canonicalize().unwrap_or_else(|_| dir.clone());
            let active = live
                .as_ref()
                .map(|paths| paths.contains(&dir) || paths.contains(&path));
            let cached = self
                .rounds
                .entry(path.clone())
                .or_insert_with(|| Cached::new(path));
            cached.refresh(active, &mut warnings);
        }
        let mut runs: Vec<_> = self.rounds.values().map(|c| c.run.clone()).collect();
        runs.sort_by(|a, b| {
            (b.state == State::Running)
                .cmp(&(a.state == State::Running))
                .then(b.updated.cmp(&a.updated))
                .then(a.dir.cmp(&b.dir))
        });
        Snapshot { runs, warnings }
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
fn items(v: &Value) -> impl Iterator<Item = &Value> {
    v.as_array().into_iter().flatten()
}

fn regular(path: &Path) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Ожидался обычный файл"));
    }
    Ok(file)
}

type Stamp = (u64, u64, i64, i64);

fn json_if_changed(path: &Path, last: &mut Option<Stamp>) -> io::Result<Option<Value>> {
    let f = regular(path)?;
    let m = f.metadata()?;
    let stamp = (m.ino(), m.len(), m.mtime(), m.mtime_nsec());
    if m.len() == 0 || Some(stamp) == *last {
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
    manifest: Option<Stamp>,
    findings: Option<Stamp>,
    skipping: bool,
    finished: bool,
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
            manifest: None,
            findings: None,
            skipping: false,
            finished: false,
            degraded: false,
            follow: false,
        }
    }
    fn refresh(&mut self, active: Option<bool>, warnings: &mut Vec<String>) {
        let mut failed = false;
        let dir = self.run.dir.clone();
        let ev = self.tail(&dir.join("events.jsonl"));
        let mf = json_if_changed(&dir.join("manifest.json"), &mut self.manifest);
        let ff = json_if_changed(&dir.join("findings.json"), &mut self.findings);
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
                self.finished = !timestamp(&v, "finished_at").is_empty();
                if self.finished {
                    self.run.started = timestamp(&v, "started_at").into();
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
            Err(e) => check(e, "manifest.json"),
            _ => {}
        }
        match ff {
            Ok(Some(v)) => {
                self.run.findings = v["findings"].as_array().map(Vec::len);
                let s = &v["sources"];
                self.degraded |=
                    s["expected"] != s["reported"] || items(&s["degraded"]).next().is_some();
            }
            Err(e) => check(e, "findings.json"),
            _ => {}
        }
        self.run.state = if self.finished && self.degraded {
            State::Degraded
        } else if self.finished && !failed {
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
        self.follow = active != Some(false);
    }

    fn tail(&mut self, path: &Path) -> io::Result<()> {
        let mut f = regular(path)?;
        let meta = f.metadata()?;
        if self.inode != meta.ino() || self.offset > meta.len() {
            *self = Self::new(self.run.dir.clone());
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
        let at = timestamp(v, "at");
        if self.run.started.is_empty() {
            self.run.started = at.into();
        }
        if !at.is_empty() {
            self.run.updated = at.into();
        }
        let name = field(v, "agent");
        let label = match field(v, "kind") {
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
            "agent_started" => "Запущен",
            "agent_done" => "Завершён",
            "agent_degraded" => {
                self.degraded = true;
                "Ошибка"
            }
            "agent_retried" => "Повтор",
            "agent_progress" if field(v, "text") == "answering" => "Готовит ответ",
            "agent_progress" => "Работает",
            "agent_state" if field(v, "text").starts_with("idle timeout:") => {
                "Настроен таймер ожидания"
            }
            "agent_state" => "Изменение состояния",
            "findings" => "Получен результат",
            _ => return,
        };
        if let Some(agent) = self.agent(name) {
            agent.status = label.into();
            agent.detail = at.into();
        }
        let subject = if field(v, "kind") == "stage" {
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
