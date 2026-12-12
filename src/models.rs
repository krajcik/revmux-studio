//! Model and effort discovery from installed executors.
use serde_json::{Value, json};
use std::env;
use std::io::{BufRead, BufReader, Write};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    pub id: String,
    pub efforts: Vec<String>,
}

const FORMAT: &str = "Исполнитель вернул неверный формат списка моделей.";
const IO: &str = "Не удалось получить список моделей от исполнителя.";
const TIMEOUT: &str = "Истекло время ожидания списка моделей.";
const LIMIT: usize = 4 * 1024 * 1024;

pub fn discover(executor: &str) -> Result<Vec<Model>, String> {
    let args: &[&str] = match executor {
        "agy" => &["models"],
        "codex" => &["app-server"],
        "claude" => &[
            "--print",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--verbose",
            "--no-session-persistence",
            "--bare",
        ],
        _ => return Err("Исполнитель не поддерживает поиск моделей.".into()),
    };

    let mut paths: Vec<_> = env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|p| p.is_absolute())
        .collect();
    paths.push("/opt/homebrew/bin".into());
    if let Some(home) = env::home_dir() {
        paths.push(home.join(".local/bin"));
    }
    paths.extend(["/usr/local/bin", "/usr/bin", "/bin", "/usr/sbin", "/sbin"].map(PathBuf::from));
    let cwd = tempfile::tempdir().map_err(|_| IO)?;
    let mut cmd = Command::new(executor);
    cmd.args(args)
        .current_dir(cwd.path())
        .env("PATH", env::join_paths(paths).map_err(|_| IO)?);
    let models = query(executor, cmd, Duration::from_secs(15))?;
    if models.is_empty() {
        return Err("Исполнитель вернул пустой список моделей.".into());
    }
    Ok(models)
}

fn query(executor: &str, mut cmd: Command, timeout: Duration) -> Result<Vec<Model>, String> {
    let deadline = Instant::now() + timeout;
    let (socket, peer) = UnixStream::pair().map_err(|_| IO)?;
    let stdin = if executor == "agy" {
        Stdio::null()
    } else {
        OwnedFd::from(peer.try_clone().map_err(|_| IO)?).into()
    };
    let mut child = cmd
        .stdin(stdin)
        .stdout(OwnedFd::from(peer))
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(|_| format!("Не удалось запустить {executor}."))?;
    drop(cmd);
    let mut stream = Stream {
        reader: BufReader::new(socket),
        deadline,
        remaining: LIMIT,
    };
    let result = match executor {
        "agy" => agy(&mut stream, &child),
        "codex" => codex(&mut stream),
        _ => claude(&mut stream),
    };
    // The unreaped leader reserves this process group ID until all signals have been sent.
    unsafe { libc::killpg(child.id() as _, libc::SIGKILL) };
    child.wait().map_err(|_| IO)?;
    result
}

struct Stream {
    reader: BufReader<UnixStream>,
    deadline: Instant,
    remaining: usize,
}

impl Stream {
    fn time_left(&self) -> Result<Duration, String> {
        self.deadline
            .checked_duration_since(Instant::now())
            .filter(|d| !d.is_zero())
            .ok_or_else(|| TIMEOUT.into())
    }

    fn line(&mut self) -> Result<Option<Vec<u8>>, String> {
        let mut line = Vec::new();
        loop {
            let left = self.time_left()?;
            if self.reader.buffer().is_empty() {
                let mut pollfd = libc::pollfd {
                    fd: self.reader.get_ref().as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                };
                // Only this reader consumes stdout. A ready socket can be read without blocking.
                let ready = unsafe { libc::poll(&mut pollfd, 1, left.as_millis().max(1) as i32) };
                if ready == 0 {
                    return Err(TIMEOUT.into());
                }
                if ready < 0 {
                    if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                        continue;
                    }
                    return Err(IO.into());
                }
            }
            let buf = self.reader.fill_buf().map_err(|_| IO)?;
            if buf.is_empty() {
                return Ok((!line.is_empty()).then_some(line));
            }
            let newline = buf.iter().position(|b| *b == b'\n');
            let n = newline.map_or(buf.len(), |i| i + 1);
            self.remaining = self.remaining.checked_sub(n).ok_or(FORMAT)?;
            line.extend_from_slice(&buf[..n]);
            self.reader.consume(n);
            if newline.is_some() {
                return Ok(Some(line));
            }
        }
    }

    fn send(&mut self, msg: Value) -> Result<(), String> {
        let left = self.time_left()?;
        let socket = self.reader.get_mut();
        socket
            .set_write_timeout(Some(Duration::from_millis(left.as_millis().max(1) as u64)))
            .map_err(|_| IO)?;
        let mut bytes = msg.to_string().into_bytes();
        bytes.push(b'\n');
        socket.write_all(&bytes).map_err(|_| IO.into())
    }

    fn response(&mut self, matches: impl Fn(&Value) -> bool) -> Result<Value, String> {
        while let Some(line) = self.line()? {
            let msg: Value = serde_json::from_slice(&line).map_err(|_| FORMAT)?;
            if matches(&msg) {
                return Ok(msg);
            }
        }
        Err(IO.into())
    }
}

fn valid_token(s: &str) -> bool {
    !s.is_empty() && !s.contains(|c: char| c.is_control() || c.is_whitespace())
}

fn token(v: &Value) -> Result<String, String> {
    v.as_str()
        .filter(|s| valid_token(s))
        .map(str::to_owned)
        .ok_or_else(|| FORMAT.into())
}

fn codex_result(s: &mut Stream, id: u64) -> Result<Value, String> {
    let mut reply = s.response(|m| m["id"] == id && m.get("method").is_none())?;
    if !reply["error"].is_null() {
        return Err("Codex отклонил запрос каталога моделей.".into());
    }
    if !reply["result"].is_object() {
        return Err(FORMAT.into());
    }
    Ok(reply["result"].take())
}

fn codex(s: &mut Stream) -> Result<Vec<Model>, String> {
    s.send(json!({"id":1,"method":"initialize","params":{"clientInfo":{"name":"revmux-ui","version":env!("CARGO_PKG_VERSION")}}}))?;
    codex_result(s, 1)?;
    s.send(json!({"method":"initialized"}))?;
    let mut models = Vec::new();
    let mut params = json!({"limit":100});
    let mut id = 2u64;
    loop {
        s.send(json!({"id":id,"method":"model/list","params":params}))?;
        let result = codex_result(s, id)?;
        for row in result["data"].as_array().ok_or(FORMAT)? {
            if row["hidden"] == true {
                continue;
            }
            let efforts = row["supportedReasoningEfforts"]
                .as_array()
                .ok_or(FORMAT)?
                .iter()
                .map(|e| token(&e["reasoningEffort"]))
                .collect::<Result<_, _>>()?;
            models.push(Model {
                id: token(&row["model"])?,
                efforts,
            });
        }
        match &result["nextCursor"] {
            Value::Null => return Ok(models),
            Value::String(c) if !c.is_empty() && c.len() <= 1024 && params["cursor"] != *c => {
                params["cursor"] = Value::String(c.clone())
            }
            _ => return Err(FORMAT.into()),
        }
        id += 1;
    }
}

fn claude(s: &mut Stream) -> Result<Vec<Model>, String> {
    s.send(
        json!({"type":"control_request","request_id":"models","request":{"subtype":"initialize"}}),
    )?;
    let reply =
        s.response(|m| m["type"] == "control_response" && m["response"]["request_id"] == "models")?;
    let response = &reply["response"];
    if response["subtype"] != "success" {
        return Err(IO.into());
    }
    response["response"]["models"]
        .as_array()
        .ok_or(FORMAT)?
        .iter()
        .map(|row| {
            let efforts = match &row["supportedEffortLevels"] {
                Value::Null => Vec::new(),
                Value::Array(v) => v.iter().map(token).collect::<Result<_, _>>()?,
                _ => return Err(FORMAT.into()),
            };
            Ok(Model {
                id: token(&row["value"])?,
                efforts,
            })
        })
        .collect()
}

fn agy(s: &mut Stream, child: &Child) -> Result<Vec<Model>, String> {
    let mut models: Vec<Model> = Vec::new();
    while let Some(line) = s.line()? {
        let line = std::str::from_utf8(&line)
            .map_err(|_| FORMAT)?
            .trim_end_matches(['\r', '\n']);
        let id = match line.split_once('\t') {
            Some((id, _)) => id,
            None if line.is_empty() || line.contains(char::is_whitespace) => continue,
            None => line,
        };
        if !valid_token(id) {
            return Err(FORMAT.into());
        }
        let variant = id
            .rsplit_once('-')
            .filter(|(_, e)| matches!(*e, "minimal" | "low" | "medium" | "high" | "xhigh" | "max"));
        let base = variant.map_or(id, |(base, _)| base);
        if base.is_empty() {
            return Err(FORMAT.into());
        }
        let i = models.iter().position(|m| m.id == base).unwrap_or_else(|| {
            models.push(Model {
                id: base.into(),
                efforts: Vec::new(),
            });
            models.len() - 1
        });
        if let Some((_, e)) = variant
            && !models[i].efforts.iter().any(|v| v == e)
        {
            models[i].efforts.push(e.into());
        }
    }
    // agy may close stdout before exiting. Observe exit without releasing its group ID.
    loop {
        let mut info = unsafe { std::mem::zeroed::<libc::siginfo_t>() };
        if unsafe {
            libc::waitid(
                libc::P_PID,
                child.id(),
                &mut info,
                libc::WEXITED | libc::WNOHANG | libc::WNOWAIT,
            )
        } < 0
        {
            return Err(IO.into());
        }
        if info.si_pid != 0 {
            return if info.si_code == libc::CLD_EXITED && info.si_status == 0 {
                Ok(models)
            } else {
                Err(IO.into())
            };
        }
        std::thread::sleep(s.time_left()?.min(Duration::from_millis(10)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture(executor: &str, script: &str) -> Result<Vec<Model>, String> {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-c", script]);
        query(executor, cmd, Duration::from_secs(2))
    }

    fn model(id: &str, efforts: &[&str]) -> Model {
        Model {
            id: id.into(),
            efforts: efforts.iter().map(|s| s.to_string()).collect(),
        }
    }

    #[test]
    fn agy_groups_variants_and_preserves_standalone_models() {
        let models = fixture("agy", r#"printf 'new-low\tNew (Low)\nother-id\t\r\nnew-high\nstandalone\nnew-low\tDuplicate\nnew\tNew\n'"#).unwrap();
        assert_eq!(
            models,
            [
                model("new", &["low", "high"]),
                model("other-id", &[]),
                model("standalone", &[])
            ]
        );
        assert_eq!(
            fixture("agy", r#"printf 'bad\007id\tTitle\n'"#),
            Err(FORMAT.into())
        );
        assert_eq!(fixture("agy", r#"printf '\t\n'"#), Err(FORMAT.into()));
        assert!(fixture("agy", r#"printf 'x\tX\n'; exit 1"#).is_err());
    }

    #[test]
    fn codex_waits_for_initialize_and_lists_visible_models_across_pages() {
        let models = fixture("codex", r#"
            read -r init && case "$init" in *'"method":"initialize"'*) ;; *) exit 1;; esac
            echo '{"id":1,"method":"server/request"}'
            echo '{"id":1,"result":{}}'
            read -r ready && case "$ready" in *'"method":"initialized"'*) ;; *) exit 1;; esac
            read -r list && case "$list" in *'"method":"model/list"'*'"limit":100'*) ;; *) exit 1;; esac
            echo '{"method":"notification"}'
            echo '{"id":2,"method":"server/request"}'
            echo '{"id":2,"result":{"data":[{"hidden":true},{"model":"new","hidden":false,"supportedReasoningEfforts":[{"reasoningEffort":"future"}]}],"nextCursor":"more"}}'
            read -r page && case "$page" in *'"cursor":"more"'*) ;; *) exit 1;; esac
            echo '{"id":3,"result":{"data":[{"model":"other","supportedReasoningEfforts":[]}],"nextCursor":null}}'
        "#).unwrap();
        assert_eq!(models, [model("new", &["future"]), model("other", &[])]);
    }

    #[test]
    fn codex_reports_rpc_error_without_leaking_its_message() {
        let result = fixture(
            "codex",
            r#"
            read -r init; echo '{"id":1,"result":{}}'
            read -r ready; read -r list
            echo '{"id":2,"error":{"code":-32600,"message":"private details"}}'
        "#,
        );
        assert_eq!(
            result,
            Err("Codex отклонил запрос каталога моделей.".into())
        );
    }

    #[test]
    fn claude_selects_its_control_response_without_a_prompt() {
        let models = fixture("claude", r#"
            read -r init && case "$init" in *'"subtype":"initialize"'*'"type":"control_request"'*) ;; *) exit 1;; esac
            echo '{"type":"control_response","response":{"request_id":"unrelated"}}'
            echo '{"type":"control_response","response":{"request_id":"models","subtype":"success","response":{"models":[{"value":"new","supportedEffortLevels":["future"]},{"value":"other"}]}}}'
        "#).unwrap();
        assert_eq!(models, [model("new", &["future"]), model("other", &[])]);
        assert!(fixture("claude", "echo '{bad-json'").is_err());
        assert!(discover("pi").is_err());
    }

    #[test]
    fn timeout_reaps_own_group_even_when_descendants_hold_stdout() {
        let temp = tempfile::tempdir().unwrap();
        let record = temp.path().join("pids");
        let mut cmd = Command::new("/bin/sh");
        cmd.current_dir(temp.path())
            .args(["-c", "sleep 30 & echo \"$$ $!\" > pids; wait"]);
        assert_eq!(
            query("agy", cmd, Duration::from_secs(3)),
            Err(TIMEOUT.into())
        );
        let record = std::fs::read_to_string(record).unwrap();
        for pid in record.split_whitespace().map(|s| s.parse::<i32>().unwrap()) {
            let end = Instant::now() + Duration::from_secs(2);
            while unsafe { libc::kill(pid, 0) } == 0 {
                assert!(Instant::now() < end, "process {pid} survived cleanup");
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }
}
