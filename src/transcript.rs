//! A bounded view of the selected RevMux round. Only public message fields reach the UI.
use serde_json::Value;
use std::{
    ffi::CString,
    fs::{File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Component, Path},
};

const WINDOW: u64 = 512 * 1024;
const DISPLAY: usize = 128 * 1024;
const IO: &str = "Не удалось прочитать локальный журнал.";
const HIDDEN: &str = "[скрыто]";

#[derive(Default)]
pub struct Transcript {
    selection: Filter,
    stamps: Vec<(u64, u64, u64, i64, i64)>,
    text: String,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub enum Filter {
    #[default]
    All,
    Stage(String),
    Agent(String),
}

impl Filter {
    pub fn valid(&self) -> bool {
        match self {
            Self::All => true,
            Self::Agent(name) => ident(name),
            Self::Stage(name) => {
                matches!(name.as_str(), "find" | "synthesis" | "verify") || verify_group(name)
            }
        }
    }
}

fn round(dir: &Path) -> io::Result<File> {
    if !dir.is_absolute() || dir.components().any(|part| part == Component::ParentDir) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    // macOS maps its standard /var and /tmp paths to /private.
    let path = if dir.starts_with("/var") || dir.starts_with("/tmp") {
        Path::new("/private").join(dir.strip_prefix("/").unwrap())
    } else {
        dir.to_owned()
    };
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW_ANY)
        .open(path)
}

fn local(dir: &File, path: &str) -> io::Result<Option<File>> {
    let name = CString::new(path).map_err(|_| io::ErrorKind::InvalidInput)?;
    // SAFETY: path contains only validated components. Darwin rejects a symlink at any component.
    let fd = unsafe {
        libc::openat(
            dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if fd < 0 {
        let err = io::Error::last_os_error();
        return if err.kind() == io::ErrorKind::NotFound {
            Ok(None)
        } else {
            Err(err)
        };
    }
    let file = unsafe { File::from_raw_fd(fd) };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(Some(file))
}

fn ident(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s.trim() == s
        && !s.starts_with('.')
        && !s.contains(['/', '\\'])
        && !s.chars().any(char::is_control)
}
fn verify_group(s: &str) -> bool {
    s.strip_prefix("verify ")
        .is_some_and(|group| ident(s) || group.len() <= 128 && group.split('/').all(ident))
}
fn field<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or_default()
}

fn public(s: &str) -> String {
    let normalized = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let lower = normalized.to_ascii_lowercase();
    if s.chars()
        .any(|c| c.is_control() && !matches!(c, '\r' | '\n' | '\t'))
        || [
            "authorization",
            "bearer ",
            "basic ",
            "token",
            "password",
            "passwd",
            "secret",
            "cookie",
            "api_key",
            "api-key",
            "apikey",
            "private key",
            "github_pat_",
            "ghp_",
            "gho_",
            "sk-",
            "xox",
            "akia",
            "system prompt",
            "system_prompt",
            "<think",
            "</think",
            "<analysis",
            "<system",
            "[system]",
            "reasoning_content",
            "credential",
            "access_key",
            "access-key",
            "client_secret",
            "set-cookie",
            "system message",
            "developer message",
            "<|",
            "[inst]",
            "<thinking",
            "<reasoning",
            "session_id",
            "sessionid",
            "ssh-rsa",
            "ssh-ed25519",
            "eyj",
            "-----begin",
            "tool_result",
            "tool_output",
            "```",
            "://",
            "@",
        ]
        .iter()
        .any(|marker| lower.contains(marker))
        || s.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_' | '-' | '.' | '/'))
            .any(|word| word.len() >= 32 && word.bytes().any(|b| b.is_ascii_digit()))
    {
        return HIDDEN.into();
    }
    normalized.chars().take(2400).collect()
}

fn progress(s: &str) -> String {
    let mut words = s.split_whitespace();
    let first = words.next().unwrap_or_default();
    // Arguments can contain arbitrary source, credentials, or the whole prompt.
    let command = if first == "run_command" {
        words.next().unwrap_or("")
    } else {
        first
    };
    if matches!(command, "read_file" | "view_file") {
        let target = words.next().unwrap_or("");
        if let Some(name) = Path::new(target).file_name().and_then(|s| s.to_str())
            && name
                .chars()
                .all(|c| c.is_alphanumeric() || "._-".contains(c))
            && ident(name)
            && public(name) != HIDDEN
        {
            return format!("{command} {name}");
        }
    }
    match command {
        "git" | "cargo" | "rg" | "cat" | "sed" | "ls" | "read_file" | "grep_search"
        | "find_by_name" | "list_dir" | "view_file" | "answering" => command.into(),
        _ => "Выполняет действие".into(),
    }
}

fn failure(text: &str) -> &'static str {
    let lower = text.to_ascii_lowercase();
    for reason in [
        "timeout",
        "timed out",
        "permission denied",
        "rate limit",
        "executable file not found",
        "returned no findings object",
        "exit status",
    ] {
        if lower.contains(reason) {
            return reason;
        }
    }
    "Сбой исполнителя"
}

fn findings(v: &Value, group: Option<&str>) -> String {
    let mut lines = Vec::new();
    for key in [
        "findings",
        "open_questions",
        "pre_existing",
        "immaterial",
        "rejected",
    ] {
        for f in v[key].as_array().into_iter().flatten() {
            if let Some(group) = group {
                let file = Path::new(field(f, "file"));
                if !(if group == "root" {
                    !file.as_os_str().is_empty() && file.components().count() == 1
                } else {
                    file.starts_with(group)
                }) {
                    continue;
                }
            }
            let fields: Vec<_> = ["title", "body", "verdict", "reason", "fix"]
                .into_iter()
                .filter_map(|k| f[k].as_str())
                .filter(|s| !s.is_empty())
                .map(public)
                .collect();
            if !fields.is_empty() {
                lines.push(fields.join(" — "));
            }
        }
    }
    if lines.is_empty() && v["findings"].as_array().is_some_and(Vec::is_empty) {
        return "Замечаний нет".into();
    }
    lines.join("\n")
}

fn stamp_at(v: &Value) -> &str {
    let at = field(v, "at");
    if !at.is_empty()
        && at.len() <= 40
        && at
            .bytes()
            .all(|b| b.is_ascii_digit() || b"-TtZz:+.".contains(&b))
    {
        at
    } else {
        "—"
    }
}

fn events(rows: &[u8], filter: &Filter, clipped: bool) -> (String, bool) {
    let mut out = String::new();
    let mut results = false;
    let mut stage = String::new();
    for v in records(rows) {
        let kind = field(&v, "kind");
        let who = match kind {
            "stage" => field(&v, "stage"),
            _ => field(&v, "agent"),
        };
        if kind == "stage" {
            field(&v, "stage").clone_into(&mut stage);
        }
        if !who.is_empty() && !ident(who) && !verify_group(who) {
            continue;
        }
        // A clipped prefix cannot identify which stage emitted an event under a shared name.
        let implied = match who {
            "synthesis" | "verify" => who,
            s if s.starts_with("verify ") => "verify",
            _ => "find",
        };
        let phase = if stage.is_empty() && (!clipped || implied == "find") {
            implied
        } else {
            &stage
        };
        let show = match filter {
            Filter::All => true,
            Filter::Agent(name) => {
                kind != "stage" && who == name && (implied == "find" || phase == "find")
            }
            Filter::Stage(name) if name.starts_with("verify ") => phase == "verify" && who == name,
            Filter::Stage(name) => phase == name && !who.is_empty(),
        };
        if !show {
            continue;
        }
        let label = match kind {
            "resolved" => "Запуск",
            "stage" => "Этап",
            "run_canceled" => "Запуск отменён",
            "agent_started" => "Старт",
            "agent_done" => "Завершён",
            "agent_retried" | "retry" => "Повтор",
            "agent_degraded" | "degraded" => "Ошибка",
            "agent_activity" => "Сообщение",
            "agent_progress" | "progress" => "Действие",
            "agent_state" | "state" => "Состояние",
            "findings" => "Результат",
            _ => continue,
        };
        let text = field(&v, "text");
        let body = match kind {
            "agent_progress" | "progress" => progress(text),
            "agent_degraded" | "degraded" | "agent_retried" | "retry" => failure(text).into(),
            "findings" => {
                let details = findings(&v, None);
                results |= matches!(filter, Filter::Stage(name) if name != "find" && name == who)
                    && !details.is_empty();
                details
            }
            _ => public(text),
        };
        let who = if who.is_empty() {
            "RevMux".into()
        } else {
            public(who)
        };
        out.push_str(&format!("{}  {}  {}  {}\n", stamp_at(&v), who, label, body));
    }
    (out, results)
}

fn records(rows: &[u8]) -> impl Iterator<Item = Value> + '_ {
    rows.split_inclusive(|&b| b == b'\n')
        .filter_map(|r| serde_json::from_slice(r.strip_suffix(b"\n")?).ok())
}

fn reply(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.starts_with('{') {
        return serde_json::from_str(trimmed)
            .map(|v| findings(&v, None))
            .unwrap_or_default();
    }
    public(trimmed)
}

fn responses(rows: &[u8], whole: bool, clipped: bool) -> String {
    if whole
        && let Ok(v) = serde_json::from_slice::<Value>(rows)
        && v.as_object().is_some_and(|object| object.len() == 1)
        && v["findings"].is_array()
    {
        return findings(&v, None);
    }
    let mut out = Vec::new();
    let mut step = None;
    // A clipped step may start inside a credential or a hidden block.
    let mut first_step_clipped = clipped;
    let mut deltas = String::new();
    for v in records(rows) {
        let update = &v["step_update"];
        if field(&v, "event") == "step_update" {
            if field(update, "step_type") != "agent_response" {
                first_step_clipped = false;
                deltas.clear();
                continue;
            }
            let index = update["step_index"].as_u64();
            if step != index {
                if step.is_some() {
                    first_step_clipped = false;
                }
                deltas.clear();
                step = index;
            }
            deltas.push_str(field(update, "text_delta"));
            if field(update, "state") == "DONE" {
                if !first_step_clipped {
                    out.push(reply(&deltas));
                }
                first_step_clipped = false;
                deltas.clear();
            }
            continue;
        }
        if field(&v, "event") == "result"
            && let Some(s) = v.pointer("/result/response").and_then(Value::as_str)
        {
            out.push(reply(s));
        }
        match field(&v, "type") {
            "item.completed" if v["item"]["type"] == "agent_message" => {
                out.push(reply(field(&v["item"], "text")))
            }
            "assistant" if v["message"]["role"] == "assistant" => {
                for block in v["message"]["content"].as_array().into_iter().flatten() {
                    if block["type"] == "text" {
                        out.push(reply(field(block, "text")));
                    }
                }
            }
            "text" if v["part"]["type"] == "text" && v["part"]["synthetic"] != true => {
                out.push(reply(field(&v["part"], "text")))
            }
            _ => {}
        }
    }
    // Complete JSONL records can report an active answer. Withhold its unfinished word.
    if !first_step_clipped && let Some(end) = deltas.rfind(char::is_whitespace) {
        out.push(reply(&deltas[..end]));
    }
    out.retain(|s| !s.is_empty());
    out.join("\n")
}

impl Transcript {
    pub fn read(&mut self, dir: &Path, agent: Option<&str>) -> Result<String, String> {
        let filter = match agent {
            None => Filter::All,
            Some(a) if matches!(a, "find" | "synthesis" | "verify") || a.starts_with("verify ") => {
                Filter::Stage(a.into())
            }
            Some(a) => Filter::Agent(a.into()),
        };
        self.read_filtered(dir, &filter)
    }

    pub fn read_filtered(&mut self, dir: &Path, filter: &Filter) -> Result<String, String> {
        if !filter.valid() {
            return Err("Недопустимое имя участника.".into());
        }
        let root = round(dir).map_err(|_| IO)?;
        let mut paths = vec![String::from("events.jsonl")];
        let name = match filter {
            Filter::All => "",
            Filter::Stage(s) => {
                paths.push(
                    match s.as_str() {
                        "find" => "stages/1-found.json",
                        "synthesis" => "stages/2-synthesized.json",
                        _ => "stages/3-verified.json",
                    }
                    .into(),
                );
                s.as_str()
            }
            Filter::Agent(a) => {
                paths.push(format!("agents/{a}.log"));
                paths.push(format!("agents/{a}.jsonl"));
                a.as_str()
            }
        };
        let mut files = Vec::new();
        let mut stamps = Vec::new();
        for path in &paths {
            let file = local(&root, path).map_err(|_| IO)?;
            let meta = file
                .as_ref()
                .map(File::metadata)
                .transpose()
                .map_err(|_| IO)?;
            stamps.push(
                meta.map(|m| (m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec()))
                    .unwrap_or_default(),
            );
            files.push(file);
        }
        if stamps == self.stamps && &self.selection == filter {
            return Ok(self.text.clone());
        }
        let mut out = String::new();
        let mut has_results = false;
        for ((path, file), stamp) in paths.iter().zip(files).zip(&stamps) {
            let Some(mut file) = file else {
                continue;
            };
            let stage = path.starts_with("stages/");
            let size = stamp.2;
            if stage && (has_results || size > WINDOW) {
                continue;
            }
            // Read one look-behind byte so an exact record boundary is preserved.
            let start = size.saturating_sub(WINDOW + 1);
            file.seek(SeekFrom::Start(start)).map_err(|_| IO)?;
            let mut bytes = Vec::new();
            file.take(size - start)
                .read_to_end(&mut bytes)
                .map_err(|_| IO)?;
            let rows = if start == 0 {
                &bytes[..]
            } else {
                bytes.splitn(2, |&b| b == b'\n').nth(1).unwrap_or_default()
            };
            if path == "events.jsonl" {
                (out, has_results) = events(rows, filter, start != 0);
                if start != 0 {
                    out.insert_str(0, "…\n");
                }
            } else {
                let details = if stage {
                    serde_json::from_slice(rows)
                        .map(|v| findings(&v, name.strip_prefix("verify ")))
                        .unwrap_or_default()
                } else {
                    responses(rows, start == 0 && path.ends_with(".log"), start != 0)
                };
                if !details.is_empty() {
                    out.push_str(&format!(
                        "\n{} · {}\n{}\n",
                        public(name),
                        if stage {
                            "Итог этапа"
                        } else {
                            "Ответ участника"
                        },
                        details
                    ));
                }
            }
        }
        if out.len() > DISPLAY {
            let cut = out.ceil_char_boundary(out.len() - DISPLAY);
            out.replace_range(..cut, "…\n");
        }
        self.stamps = stamps;
        self.selection.clone_from(filter);
        self.text.clone_from(&out);
        Ok(out)
    }
}
