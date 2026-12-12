//! Match recorded RevMux prompts to local Codex exec threads.
use crate::{
    metrics::{Step, Usage},
    monitor::Run,
};
use serde_json::Value;
use std::{
    collections::{HashMap, HashSet, VecDeque},
    ffi::{CStr, CString, c_char, c_int, c_void},
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::{Component, Path, PathBuf},
    ptr,
    time::{Duration, Instant, SystemTime},
};

const WINDOW_MS: i64 = 10_000;
const MAX_ROUNDS: usize = 4096;
const REFRESH: Duration = Duration::from_secs(5);
const PROMPT_LIMIT: u64 = 2 << 20;
const ROLLOUT_TAIL: u64 = 2 << 20;

#[derive(Default)]
pub struct CodexUsage {
    root: PathBuf,
    rounds: HashMap<PathBuf, Cached>,
    order: VecDeque<PathBuf>,
}

struct Cached {
    started: Option<i64>,
    finished: bool,
    checked: Instant,
    steps: Vec<Option<Key>>,
    usage: Vec<Option<Usage>>,
    files: HashMap<PathBuf, Counters>,
}

#[derive(PartialEq)]
struct Key {
    stage: String,
    name: String,
    start: i64,
    end: i64,
}

impl Key {
    fn new(step: &Step) -> Option<Self> {
        let start = step.started_ms.filter(|v| *v > 0)?;
        if step.executor != "codex" || step.retries != 0 {
            return None;
        }
        let window = step
            .duration_ms
            .unwrap_or(WINDOW_MS as u64)
            .min(WINDOW_MS as u64);
        Some(Self {
            stage: step.stage.clone(),
            name: step.name.clone(),
            start,
            end: start.checked_add(window as i64)?,
        })
    }

    fn prompt(&self, dir: &Path) -> Option<String> {
        let prompts = dir.join("prompts");
        let path = match self.stage.as_str() {
            "find" if safe_label(&self.name) => {
                prompts.join("agents").join(format!("{}.md", self.name))
            }
            "synthesis" if self.name == "synthesis" => prompts.join("stages/synthesis.md"),
            "verify" => {
                let label = self.name.strip_prefix("verify ")?;
                if !safe_label(label) {
                    return None;
                }
                let stages = prompts.join("stages");
                // The display label omits the group path, e.g. profiles for src/profiles.
                if stages.canonicalize().ok()? != stages {
                    return None;
                }
                let mut matches = Vec::new();
                for (i, entry) in stages.read_dir().ok()?.enumerate() {
                    if i >= 512 {
                        return None;
                    }
                    let name = entry.ok()?.file_name().into_string().ok()?;
                    let Some(group) = name
                        .strip_prefix("verify-")
                        .and_then(|s| s.strip_suffix(".md"))
                    else {
                        continue;
                    };
                    if group == label || group.strip_suffix(label).is_some_and(|p| p.ends_with('-'))
                    {
                        matches.push(name);
                    }
                }
                let [name] = matches.as_slice() else {
                    return None;
                };
                if name != &format!("verify-{label}.md")
                    && name != &format!("verify-src-{label}.md")
                {
                    return None;
                }
                stages.join(name)
            }
            _ => return None,
        };
        let mut prompt = String::new();
        regular(&path)?
            .take(PROMPT_LIMIT + 1)
            .read_to_string(&mut prompt)
            .ok()?;
        (prompt.len() <= PROMPT_LIMIT as usize
            && !prompt.trim().is_empty()
            && !prompt.contains('\0'))
        .then_some(prompt)
    }
}

fn safe_label(name: &str) -> bool {
    !name.is_empty()
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        && name != "."
        && name != ".."
}

impl CodexUsage {
    pub fn new(root: PathBuf) -> Self {
        Self {
            root,
            ..Self::default()
        }
    }

    pub fn enrich(&mut self, runs: &mut [Run]) {
        let mut db = None;
        for run in runs {
            let steps: Vec<_> = run.metrics.steps.iter().map(Key::new).collect();
            let cached = self.rounds.get(&run.dir);
            let same = cached.is_some_and(|c| {
                c.started == run.metrics.started_ms
                    && c.steps == steps
                    && c.finished == run.metrics.finished
            });
            let throttled =
                cached.is_some_and(|c| !run.metrics.finished && c.checked.elapsed() < REFRESH);
            if !(throttled || same && run.metrics.finished) {
                if cached.is_none() {
                    if self.order.len() == MAX_ROUNDS
                        && let Some(oldest) = self.order.pop_front()
                    {
                        self.rounds.remove(&oldest);
                    }
                    self.order.push_back(run.dir.clone());
                }
                let mut files = self
                    .rounds
                    .remove(&run.dir)
                    .map(|c| c.files)
                    .unwrap_or_default();
                let usage = if steps.iter().any(Option::is_some) {
                    let db = db.get_or_insert_with(|| Db::open(&self.root));
                    measure(db.as_ref(), &self.root, &run.dir, &steps, &mut files)
                } else {
                    vec![None; steps.len()]
                };
                if run.metrics.finished {
                    files.clear();
                }
                self.rounds.insert(
                    run.dir.clone(),
                    Cached {
                        started: run.metrics.started_ms,
                        finished: run.metrics.finished,
                        checked: Instant::now(),
                        steps,
                        usage,
                        files,
                    },
                );
            } else if !same {
                for step in run
                    .metrics
                    .steps
                    .iter_mut()
                    .filter(|s| s.executor == "codex")
                {
                    step.usage.clear();
                }
                continue;
            }
            for (step, usage) in run
                .metrics
                .steps
                .iter_mut()
                .zip(&self.rounds[&run.dir].usage)
                .filter(|(step, _)| step.executor == "codex")
            {
                step.usage.clear();
                step.usage.extend(usage.iter().cloned());
            }
        }
    }
}

fn measure(
    db: Option<&Db>,
    root: &Path,
    dir: &Path,
    steps: &[Option<Key>],
    files: &mut HashMap<PathBuf, Counters>,
) -> Vec<Option<Usage>> {
    let mut seen = HashSet::new();
    let mut duplicates = HashSet::new();
    let matches: Vec<_> = steps
        .iter()
        .map(|step| {
            let step = step.as_ref()?;
            let (path, model) = db?.unique(step, step.prompt(dir)?.trim())?;
            let relative = path.strip_prefix(root).ok()?;
            let mut parts = relative.components();
            let tree = parts.next()?;
            if tree != Component::Normal("sessions".as_ref())
                && tree != Component::Normal("archived_sessions".as_ref())
            {
                return None;
            }
            if !parts.all(|p| matches!(p, Component::Normal(_)))
                || !path.file_name()?.to_str()?.starts_with("rollout-")
                || path.extension()? != "jsonl"
            {
                return None;
            }
            if !seen.insert(path.clone()) {
                duplicates.insert(path.clone());
            }
            Some((path, model))
        })
        .collect();
    files.retain(|p, _| seen.contains(p));
    matches
        .into_iter()
        .map(|m| {
            let (path, model) = m?;
            if duplicates.contains(&path) {
                return None;
            }
            let file = regular(&path)?;
            let meta = file.metadata().ok()?;
            use std::os::unix::fs::MetadataExt;
            if meta.nlink() != 1 {
                return None;
            }
            let stamp = (meta.dev(), meta.ino(), meta.len(), meta.modified().ok()?);
            if files.get(&path).is_none_or(|entry| entry.stamp != stamp) {
                files.insert(
                    path.clone(),
                    Counters {
                        stamp,
                        usage: last_usage(file, meta.len()),
                    },
                );
            }
            let mut usage = files.get(&path)?.usage.clone()?;
            usage.model = model;
            Some(usage)
        })
        .collect()
}

struct Counters {
    stamp: (u64, u64, u64, SystemTime),
    usage: Option<Usage>,
}

fn regular(path: &Path) -> Option<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

fn last_usage(mut file: File, len: u64) -> Option<Usage> {
    let offset = len.saturating_sub(ROLLOUT_TAIL);
    file.seek(SeekFrom::Start(offset)).ok()?;
    let mut tail = Vec::new();
    file.take(len - offset).read_to_end(&mut tail).ok()?;
    let mut lines = tail.split(|b| *b == b'\n');
    if offset != 0 {
        lines.next();
    }
    for line in lines.rev() {
        if !line.windows(13).any(|s| s == br#""token_count""#) {
            continue;
        }
        let Ok(event) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        if event["type"] != "event_msg" || event["payload"]["type"] != "token_count" {
            continue;
        }
        let total = &event["payload"]["info"]["total_token_usage"];
        if total.is_null() {
            continue;
        }
        let input = total["input_tokens"].as_u64()?;
        let cached = total["cached_input_tokens"].as_u64()?;
        let output = total["output_tokens"].as_u64()?;
        let count = total["total_tokens"].as_u64()?;
        if cached > input
            || input.checked_add(output)? != count
            || total["reasoning_output_tokens"]
                .as_u64()
                .is_some_and(|n| n > output)
        {
            return None;
        }
        return Some(Usage {
            input,
            cached,
            output,
            total: count,
            ..Usage::default()
        });
    }
    None
}

// System libsqlite3. The connection and its statements never leave this thread.
#[link(name = "sqlite3")]
unsafe extern "C" {
    fn sqlite3_open_v2(
        path: *const c_char,
        db: *mut *mut c_void,
        flags: c_int,
        vfs: *const c_char,
    ) -> c_int;
    fn sqlite3_close(db: *mut c_void) -> c_int;
    fn sqlite3_prepare_v2(
        db: *mut c_void,
        sql: *const c_char,
        len: c_int,
        stmt: *mut *mut c_void,
        tail: *mut *const c_char,
    ) -> c_int;
    fn sqlite3_finalize(stmt: *mut c_void) -> c_int;
    fn sqlite3_bind_int64(stmt: *mut c_void, i: c_int, value: i64) -> c_int;
    fn sqlite3_bind_text(
        stmt: *mut c_void,
        i: c_int,
        text: *const c_char,
        len: c_int,
        destructor: Option<unsafe extern "C" fn(*mut c_void)>,
    ) -> c_int;
    fn sqlite3_step(stmt: *mut c_void) -> c_int;
    fn sqlite3_column_text(stmt: *mut c_void, col: c_int) -> *const u8;
    fn sqlite3_column_bytes(stmt: *mut c_void, col: c_int) -> c_int;
}
struct Db(*mut c_void);
struct Statement(*mut c_void);

impl Drop for Db {
    fn drop(&mut self) {
        unsafe {
            sqlite3_close(self.0);
        }
    }
}
impl Drop for Statement {
    fn drop(&mut self) {
        unsafe {
            sqlite3_finalize(self.0);
        }
    }
}

impl Db {
    fn open(root: &Path) -> Option<Self> {
        if !root.is_absolute() {
            return None;
        }
        let path = root.join("state_5.sqlite");
        let mut header = [0; 20];
        regular(&path)?.read_exact(&mut header).ok()?;
        // A WAL reader can create missing sidecars even with SQLITE_OPEN_READONLY.
        if header[18] == 2 || header[19] == 2 {
            regular(&root.join("state_5.sqlite-wal"))?;
            regular(&root.join("state_5.sqlite-shm"))?;
        }
        let path = CString::new(path.as_os_str().as_bytes()).ok()?;
        let mut db = ptr::null_mut();
        // SQLITE_OPEN_READONLY | SQLITE_OPEN_NOFOLLOW. Extensions are off by default.
        let rc = unsafe { sqlite3_open_v2(path.as_ptr(), &mut db, 0x0100_0001, ptr::null()) };
        let db = Self(db);
        (rc == 0).then_some(db)
    }

    fn prepare(&self, sql: &CStr) -> Option<Statement> {
        let mut stmt = ptr::null_mut();
        let rc =
            unsafe { sqlite3_prepare_v2(self.0, sql.as_ptr(), -1, &mut stmt, ptr::null_mut()) };
        (rc == 0).then_some(Statement(stmt))
    }

    fn unique(&self, key: &Key, prompt: &str) -> Option<(PathBuf, String)> {
        let s = self.prepare(c"SELECT rollout_path,model FROM threads WHERE source COLLATE BINARY='exec' AND created_at_ms BETWEEN ?1 AND ?2 AND trim(first_user_message,?4)=?3 COLLATE BINARY LIMIT 2")?;
        // Bound SQLite text is borrowed until s is finalized, before prompt goes out of scope.
        const SPACE: &str = " \t\n\r\x0b\x0c\u{85}\u{a0}\u{1680}\u{2000}\u{2001}\u{2002}\u{2003}\u{2004}\u{2005}\u{2006}\u{2007}\u{2008}\u{2009}\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}";
        unsafe {
            if sqlite3_bind_int64(s.0, 1, key.start) != 0
                || sqlite3_bind_int64(s.0, 2, key.end) != 0
                || sqlite3_bind_text(
                    s.0,
                    3,
                    prompt.as_ptr().cast(),
                    prompt.len().try_into().ok()?,
                    None,
                ) != 0
                || sqlite3_bind_text(s.0, 4, SPACE.as_ptr().cast(), SPACE.len() as c_int, None) != 0
                || sqlite3_step(s.0) != 100
            {
                return None;
            } // SQLITE_ROW
            let path = PathBuf::from(s.text(0)?);
            let model = s.text(1)?;
            if !safe_label(&model) || sqlite3_step(s.0) != 101 {
                return None;
            } // SQLITE_DONE
            Some((path, model))
        }
    }
}

impl Statement {
    fn text(&self, col: c_int) -> Option<String> {
        unsafe {
            let p = sqlite3_column_text(self.0, col);
            if p.is_null() {
                return None;
            }
            let len = sqlite3_column_bytes(self.0, col) as usize;
            std::str::from_utf8(std::slice::from_raw_parts(p, len))
                .ok()
                .map(str::to_owned)
        }
    }
}
