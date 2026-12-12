//! Match recorded RevMux prompts to local Codex exec threads.
use crate::{
    metrics::{Step, Usage},
    monitor::Run,
};
use serde_json::Value;
use std::{
    borrow::Cow,
    cell::Cell,
    collections::{HashMap, HashSet, VecDeque},
    ffi::{CStr, CString, c_char, c_int, c_void},
    fs::{File, OpenOptions},
    hash::{BuildHasher, RandomState},
    io::{Read, Seek, SeekFrom},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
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
    retry: bool,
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

    fn prompt(&self, dir: &Path, verify_labels: &[&str]) -> Option<String> {
        if !dir.is_absolute() || dir.components().any(|part| part == Component::ParentDir) {
            return None;
        }
        let prompts = system_path(dir).join("prompts");
        let path = match self.stage.as_str() {
            "find" if safe_label(&self.name) => {
                prompts.join("agents").join(format!("{}.md", self.name))
            }
            "synthesis" if self.name == "synthesis" => prompts.join("stages/synthesis.md"),
            "verify" if self.name == "verify" => prompts.join("stages/verify.md"),
            "verify" => {
                let label = self.name.strip_prefix("verify ")?;
                if !label.split('/').all(safe_label) {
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
                    if group_matches(group, label) {
                        if verify_labels
                            .iter()
                            .any(|other| *other != label && group_matches(group, other))
                        {
                            return None;
                        }
                        matches.push(name);
                    }
                }
                let [name] = matches.as_slice() else {
                    return None;
                };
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

fn group_matches(group: &str, label: &str) -> bool {
    // Combined verification files use the first group's basename in the event.
    let first = group.split('+').next().unwrap_or(group);
    if label.contains('/') {
        return label.split('/').all(safe_label) && group == label.replace('/', "-");
    }
    group == label
        || first == label
        || first
            .strip_suffix(label)
            .is_some_and(|prefix| prefix.ends_with('-'))
}

fn safe_label(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
}

impl CodexUsage {
    pub(crate) fn retryable(&self, dir: &Path) -> bool {
        self.rounds.get(dir).is_some_and(|c| c.retry)
    }

    pub fn new(root: PathBuf) -> Self {
        Self {
            root: system_path(&root).into_owned(),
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
            let reuse = cached.is_some_and(|c| {
                (same && run.metrics.finished && !c.retry)
                    || (c.checked.elapsed() < REFRESH && (!run.metrics.finished || same && c.retry))
            });
            if !reuse {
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
                let (usage, retry) = if steps.iter().all(Option::is_none) {
                    (vec![None; steps.len()], false)
                } else if let Some(db) = db.get_or_insert_with(|| Db::open(&self.root)).as_ref() {
                    db.retry.set(false);
                    let usage = measure(db, &self.root, run, &steps, &mut files);
                    (usage, db.retry.get())
                } else {
                    (vec![None; steps.len()], true)
                };
                if run.metrics.finished {
                    files.clear();
                }
                self.rounds.insert(
                    run.dir.clone(),
                    Cached {
                        started: run.metrics.started_ms,
                        finished: run.metrics.finished,
                        retry,
                        checked: Instant::now(),
                        steps,
                        usage,
                        files,
                    },
                );
            } else if !same {
                let cached = &self.rounds[&run.dir];
                for (i, step) in run.metrics.steps.iter_mut().enumerate() {
                    if step.executor != "codex" {
                        continue;
                    }
                    step.usage.clear();
                    if cached.started == run.metrics.started_ms
                        && cached.steps.get(i) == steps.get(i)
                    {
                        step.usage.extend(cached.usage[i].iter().cloned());
                    }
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
    db: &Db,
    root: &Path,
    run: &Run,
    steps: &[Option<Key>],
    files: &mut HashMap<PathBuf, Counters>,
) -> Vec<Option<Usage>> {
    let verify_labels: Vec<_> = run
        .metrics
        .steps
        .iter()
        .filter(|s| s.stage == "verify")
        .filter_map(|s| s.name.strip_prefix("verify "))
        .collect();
    let mut seen = HashSet::new();
    let mut duplicates = HashSet::new();
    let hash = RandomState::new();
    let mut windows: HashMap<u64, Vec<(usize, &Key)>> = HashMap::new();
    let mut ambiguous = HashSet::new();
    let matches: Vec<_> = steps
        .iter()
        .enumerate()
        .map(|(i, step)| {
            let step = step.as_ref()?;
            let prompt = step.prompt(&run.dir, &verify_labels)?;
            let prompt = prompt.trim();
            // A wider window may match two threads while a competing step matches just one.
            // A hash collision can only suppress a result. SQLite always compares the full text.
            let prior = windows.entry(hash.hash_one(prompt)).or_default();
            for &(j, other) in prior.iter() {
                if other.start <= step.end && step.start <= other.end {
                    ambiguous.extend([i, j]);
                }
            }
            prior.push((i, step));
            let (path, model, total) = db.unique(step, prompt)?;
            let path = system_path(&path).into_owned();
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
            Some((path, model, total))
        })
        .collect();
    if db.retry.get() || !db.stable() {
        db.retry.set(true);
        return vec![None; steps.len()];
    }
    files.retain(|p, _| seen.contains(p));
    matches
        .into_iter()
        .enumerate()
        .map(|(i, m)| {
            let (path, model, total) = m?;
            if ambiguous.contains(&i) || duplicates.contains(&path) {
                return None;
            }
            let file = match try_regular(&path) {
                Ok(f) => f,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound && run.metrics.finished => {
                    return Some(Usage {
                        model,
                        total: total?,
                        total_only: true,
                        ..Usage::default()
                    });
                }
                Err(_) => return None,
            };
            let meta = file.metadata().ok()?;
            let stamp = stamp(&meta)?;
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
    stamp: Stamp,
    usage: Option<Usage>,
}

type Stamp = (u64, u64, u64, SystemTime);

fn stamp(meta: &std::fs::Metadata) -> Option<Stamp> {
    Some((meta.dev(), meta.ino(), meta.len(), meta.modified().ok()?))
}

// macOS exposes these two system directories through aliases under /.
fn system_path(path: &Path) -> Cow<'_, Path> {
    if path.starts_with("/tmp") || path.starts_with("/var") {
        Cow::Owned(Path::new("/private").join(path.strip_prefix("/").unwrap_or(path)))
    } else {
        Cow::Borrowed(path)
    }
}

fn regular(path: &Path) -> Option<File> {
    try_regular(path).ok()
}

fn try_regular(path: &Path) -> std::io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK)
        .open(path)?;
    let meta = file.metadata()?;
    (meta.is_file() && meta.nlink() == 1)
        .then_some(file)
        .ok_or_else(|| std::io::ErrorKind::InvalidInput.into())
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
        let cache_write = total
            .get("cache_write_input_tokens")
            .map_or(Some(0), Value::as_u64)?;
        let output = total["output_tokens"].as_u64()?;
        let count = total["total_tokens"].as_u64()?;
        if cached.checked_add(cache_write)? > input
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
            cache_write,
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
    fn sqlite3_busy_timeout(db: *mut c_void, ms: c_int) -> c_int;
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
struct Db {
    handle: *mut c_void,
    checkpoint: Option<(PathBuf, Stamp)>,
    retry: Cell<bool>,
}
struct Statement(*mut c_void);

impl Drop for Db {
    fn drop(&mut self) {
        unsafe {
            sqlite3_close(self.handle);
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

fn no_sidecars(path: &Path) -> bool {
    ["sqlite-wal", "sqlite-shm"].iter().all(|ext| {
        path.with_extension(ext)
            .symlink_metadata()
            .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    })
}

impl Db {
    fn open(root: &Path) -> Option<Self> {
        if !root.is_absolute() || root.components().any(|part| part == Component::ParentDir) {
            return None;
        }
        let path = root.join("state_5.sqlite");
        let file = regular(&path)?;
        let mut header = [0; 20];
        (&file).read_exact(&mut header).ok()?;
        // SQLITE_OPEN_READONLY | SQLITE_OPEN_NOFOLLOW. Extensions are off by default.
        let mut flags = 0x0100_0001;
        let mut filename = path.as_os_str().as_bytes().to_vec();
        let mut checkpoint = None;
        if header[18] == 2 || header[19] == 2 {
            if no_sidecars(&path) {
                // SQLite can create WAL sidecars on a read-only open. Read the checkpoint only
                // while its inode and contents stay unchanged and no live WAL appears.
                flags |= 0x40; // SQLITE_OPEN_URI
                let mut uri = b"file:".to_vec();
                for b in filename {
                    match b {
                        b'%' => uri.extend_from_slice(b"%25"),
                        b'?' => uri.extend_from_slice(b"%3F"),
                        b'#' => uri.extend_from_slice(b"%23"),
                        _ => uri.push(b),
                    }
                }
                uri.extend_from_slice(b"?immutable=1");
                filename = uri;
                checkpoint = Some((path, stamp(&file.metadata().ok()?)?));
            } else {
                regular(&path.with_extension("sqlite-wal"))?;
                regular(&path.with_extension("sqlite-shm"))?;
            }
        }
        let filename = CString::new(filename).ok()?;
        let mut handle = ptr::null_mut();
        let rc = unsafe { sqlite3_open_v2(filename.as_ptr(), &mut handle, flags, ptr::null()) };
        let db = Self {
            handle,
            checkpoint,
            retry: Cell::new(false),
        };
        (rc == 0 && unsafe { sqlite3_busy_timeout(handle, 50) } == 0 && db.stable()).then_some(db)
    }

    fn stable(&self) -> bool {
        self.checkpoint.as_ref().is_none_or(|(path, original)| {
            no_sidecars(path)
                && regular(path)
                    .and_then(|f| stamp(&f.metadata().ok()?))
                    .as_ref()
                    == Some(original)
        })
    }

    fn status(&self, rc: c_int) -> c_int {
        // Busy, locked, interrupted, I/O, open and schema-change errors are retryable.
        if matches!(rc & 0xff, 5 | 6 | 7 | 9 | 10 | 14 | 15 | 17) {
            self.retry.set(true);
        }
        rc
    }

    fn prepare(&self, sql: &CStr) -> Option<Statement> {
        let mut stmt = ptr::null_mut();
        let rc = unsafe {
            sqlite3_prepare_v2(self.handle, sql.as_ptr(), -1, &mut stmt, ptr::null_mut())
        };
        (self.status(rc) == 0).then_some(Statement(stmt))
    }

    fn unique(&self, key: &Key, prompt: &str) -> Option<(PathBuf, String, Option<u64>)> {
        if self.retry.get() {
            return None;
        }
        // Unary + lets SQLite use the narrow creation-time index instead of scanning every exec.
        let s = self.prepare(c"SELECT rollout_path,model,tokens_used FROM threads WHERE +source COLLATE BINARY='exec' AND created_at_ms BETWEEN ?1 AND ?2 AND trim(first_user_message,?4)=?3 COLLATE BINARY LIMIT 2")
            .or_else(|| self.prepare(c"SELECT rollout_path,model,NULL FROM threads WHERE +source COLLATE BINARY='exec' AND created_at_ms BETWEEN ?1 AND ?2 AND trim(first_user_message,?4)=?3 COLLATE BINARY LIMIT 2"))?;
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
                || self.status(sqlite3_step(s.0)) != 100
            {
                return None;
            } // SQLITE_ROW
            let path = PathBuf::from(s.text(0)?);
            let model = s.text(1)?;
            let total = s
                .text(2)
                .and_then(|n| n.parse::<u64>().ok())
                .filter(|n| *n > 0);
            if model.is_empty()
                || model.len() > 255
                || model.chars().any(|c| c.is_control() || c.is_whitespace())
                || model.contains('\\')
                || model.starts_with('/')
                || model.split('/').any(|v| matches!(v, "" | "." | ".."))
                || self.status(sqlite3_step(s.0)) != 101
            {
                return None;
            } // SQLITE_DONE
            Some((path, model, total))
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
