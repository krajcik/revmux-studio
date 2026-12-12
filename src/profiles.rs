//! RevMux profile files and effective configuration.
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct Target {
    pub cli: PathBuf,
    pub config_dir: PathBuf,
    pub project: Option<PathBuf>,
}
#[derive(Clone, Debug)]
pub struct Catalog {
    pub aliases: BTreeMap<String, Runner>,
    pub profiles: Vec<Profile>,
    pub built_in_models: Vec<Runner>,
    pub executors: Vec<String>,
    pub efforts: Vec<String>,
    pub lenses: Vec<String>,
    pub default_profile: String,
    pub default_source: String,
    pub tasks_dir: PathBuf,
    alias_file: aliases::AliasFile,
    target: Target,
    documents: BTreeMap<String, Document>,
    configs: Vec<Option<Vec<u8>>>,
    templates: std::sync::Arc<tempfile::TempDir>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub name: String,
    pub description: String,
    pub runner: Runner,
    pub agents: Vec<Agent>,
    pub synthesis: Option<Runner>,
    pub verify: Option<Runner>,
    pub source: String,
}
#[derive(Clone, Debug, PartialEq, Default, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct Runner {
    #[serde(skip)]
    pub alias: Option<String>,
    pub executor: String,
    pub model: String,
    pub effort: String,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Agent {
    pub name: String,
    pub lenses: Vec<String>,
    pub color: String,
    pub runner: Option<Runner>,
}

mod aliases;
mod prompt;
pub use prompt::{Kind, Prompt};
mod storage;
use serde_json::Value as J;
use serde_yaml_ng::Value as Y;
use std::{
    fs,
    io::{BufRead, BufReader, Read},
    os::unix::fs::{FileExt, PermissionsExt},
    path::Path,
    process::{Child, Command, ExitStatus, Output, Stdio},
    time::{Duration, Instant},
};
use storage::{Stamp, open, stamp};

type Res<T> = Result<T, String>;
const FORMAT: &str = "Неверный формат данных RevMux.";
const CHANGED: &str = "Настройки изменились. Загрузите каталог ещё раз.";
const IO: &str = "Не удалось прочитать или записать настройки.";
fn strings(j: &J) -> Res<Vec<String>> {
    serde_json::from_value(j.clone()).map_err(|_| FORMAT.into())
}
fn items(j: &J) -> Res<&Vec<J>> {
    j.as_array().ok_or_else(|| FORMAT.into())
}
fn string(j: &J) -> Res<String> {
    j.as_str().map(str::to_owned).ok_or_else(|| FORMAT.into())
}
fn runner(j: &J) -> Res<Runner> {
    serde_json::from_value(j.clone()).map_err(|_| FORMAT.into())
}
fn safe_name(s: &str) -> Res<()> {
    if s.is_empty()
        || s.starts_with('.')
        || s.contains(['/', '\\'])
        || s.trim() != s
        || s.chars().any(char::is_control)
    {
        Err("Недопустимое имя.".into())
    } else {
        Ok(())
    }
}

#[derive(Clone, Debug)]
struct Document {
    header: Y,
    path: PathBuf,
    version: Stamp,
    builtin: bool,
}
fn header(r: &mut impl BufRead) -> Res<Vec<u8>> {
    let mut buf = Vec::new();
    loop {
        let start = buf.len();
        let n = r
            .take((1024 * 1024 - start) as u64)
            .read_until(b'\n', &mut buf)
            .map_err(|_| IO)?;
        let line = buf[start..].strip_suffix(b"\n").unwrap_or(&buf[start..]);
        let delimiter = line.strip_suffix(b"\r").unwrap_or(line) == b"---";
        if start > 0 && delimiter {
            return Ok(buf);
        }
        if n == 0 || buf.len() >= 1024 * 1024 || (start == 0 && !delimiter) {
            return Err(FORMAT.into());
        }
    }
}
fn yaml(bytes: &[u8]) -> Res<Y> {
    let start = bytes.iter().position(|b| *b == b'\n').ok_or(FORMAT)? + 1;
    let end = bytes
        .strip_suffix(b"\n")
        .unwrap_or(bytes)
        .iter()
        .rposition(|b| *b == b'\n')
        .ok_or(FORMAT)?
        + 1;
    serde_yaml_ng::from_slice(&bytes[start..end]).map_err(|_| FORMAT.into())
}
fn effective(j: &J, y: &Y, source: &str) -> Res<Profile> {
    let base = runner(&j["runner"])?;
    // RevMux fills omitted fields. Keep omissions so changing the base still propagates.
    let assignment = |mut resolved: Runner, value: Option<&str>| {
        let Some(spec) = value.filter(|s| !s.is_empty()) else {
            return (resolved != base).then_some(resolved);
        };
        if !spec.contains(':') {
            resolved.effort.clear();
        }
        if !spec.contains('/') {
            resolved.model.clear();
        }
        Some(resolved)
    };
    let mut agents = vec![];
    for a in items(&j["roster"])? {
        let name = string(&a["name"])?;
        let raw = y["agents"]
            .as_sequence()
            .and_then(|v| v.iter().find(|v| v["name"].as_str() == Some(&name)));
        let r = runner(a)?;
        agents.push(Agent {
            name,
            lenses: strings(&a["lenses"])?,
            color: raw
                .and_then(|v| {
                    v["color"]
                        .as_str()
                        .map(str::to_owned)
                        .or_else(|| v["color"].as_u64().map(|n| n.to_string()))
                })
                .unwrap_or_default(),
            runner: assignment(r, raw.and_then(|v| v["model"].as_str())),
        });
    }
    let stage = |key: &str| -> Res<Option<Runner>> {
        let item = items(&j["stages"])?
            .iter()
            .find(|v| v["name"] == key)
            .ok_or(FORMAT)?;
        let r = runner(item)?;
        Ok(assignment(r, y["stages"][key].as_str()))
    };
    Ok(Profile {
        name: string(&j["name"])?,
        description: j["description"].as_str().unwrap_or("").into(),
        agents,
        synthesis: stage("synthesis")?,
        verify: stage("verify")?,
        runner: base,
        source: source.into(),
    })
}

fn temp_dir() -> Res<tempfile::TempDir> {
    // Keep our own temporary paths usable when TMPDIR itself is a symlink.
    let parent = std::env::temp_dir().canonicalize().map_err(|_| IO)?;
    tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(parent)
        .map_err(|_| IO.into())
}

const CLI_TIMEOUT: Duration = Duration::from_secs(15);

fn wait_cli(mut child: Child, timeout: Duration) -> Res<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Some(status) = child.try_wait().map_err(|_| IO)? {
            return Ok(status);
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            child.kill().map_err(|_| IO)?;
            child.wait().map_err(|_| IO)?;
            return Err("Истекло время ожидания RevMux.".into());
        }
        std::thread::sleep(left.min(Duration::from_millis(10)));
    }
}

fn cli_output(command: &mut Command, timeout: Duration) -> Res<Output> {
    // Anonymous files let the child write either stream without filling a pipe.
    let stdout = tempfile::tempfile().map_err(|_| IO)?;
    let stderr = tempfile::tempfile().map_err(|_| IO)?;
    let child = command
        .stdin(Stdio::null())
        .stdout(stdout.try_clone().map_err(|_| IO)?)
        .stderr(stderr.try_clone().map_err(|_| IO)?)
        .spawn()
        .map_err(|_| "Не удалось запустить RevMux.")?;
    let status = wait_cli(child, timeout)?;
    let read = |f: fs::File| -> Res<Vec<u8>> {
        let size = f.metadata().map_err(|_| IO)?.len();
        let mut bytes = vec![0; usize::try_from(size).map_err(|_| IO)?];
        f.read_exact_at(&mut bytes, 0).map_err(|_| IO)?;
        Ok(bytes)
    };
    Ok(Output {
        status,
        stdout: read(stdout)?,
        stderr: read(stderr)?,
    })
}

impl Target {
    fn roots(&self) -> Vec<PathBuf> {
        std::iter::once(self.config_dir.clone())
            .chain(self.project.iter().map(|p| p.join(".revmux")))
            .collect()
    }
    fn command(&self, cwd: &Path) -> Command {
        let mut c = Command::new(&self.cli);
        c.current_dir(cwd).arg("--config-dir").arg(&self.config_dir);
        c
    }
    fn config(&self, cwd: &Path, tasks: Option<&Path>, document: Option<(&Path, &[u8])>) -> Res<J> {
        let mut c = self.command(cwd);
        if let Some(t) = tasks {
            c.arg("--tasks-dir").arg(t);
        }
        let out = cli_output(c.arg("config"), CLI_TIMEOUT)?;
        if !out.status.success() {
            return Err(prompt::cli_error(&out.stderr, document));
        }
        serde_json::from_slice(&out.stdout).map_err(|_| FORMAT.into())
    }
    pub fn load(&self) -> Res<Catalog> {
        let temp = temp_dir()?;
        let neutral = temp.path().to_owned();
        let cwd = self.project.as_deref().unwrap_or(&neutral);
        let roots = self.roots();
        let configs = roots
            .iter()
            .map(|p| storage::bytes(&p.join("config")))
            .collect::<Res<Vec<_>>>()?;
        let config = self.config(cwd, None, None)?;
        let built = neutral.join("built");
        let out = cli_output(
            self.command(&neutral).arg("--dump-defaults").arg(&built),
            CLI_TIMEOUT,
        )?;
        if !out.status.success() {
            return Err("RevMux не выдал встроенные шаблоны.".into());
        }
        let mut documents = BTreeMap::new();
        let mut profiles = vec![];
        for j in items(&config["profiles"])? {
            let name = string(&j["name"])?;
            safe_name(&name)?;
            let (path, source, f) =
                prompt::resolve(&roots, &built, &Kind::Profile.relative(&name))?;
            let version = stamp(&f)?;
            let h = yaml(&header(&mut BufReader::new(f))?)?;
            profiles.push(effective(j, &h, source)?);
            documents.insert(
                name,
                Document {
                    header: h,
                    path,
                    version,
                    builtin: source == "builtin",
                },
            );
        }
        let lenses = items(&config["lenses"])?
            .iter()
            .map(|v| {
                let name = string(&v["name"])?;
                safe_name(&name)?;
                Ok(name)
            })
            .collect::<Res<_>>()?;
        let knob = items(&config["knobs"])?
            .iter()
            .find(|v| v["name"] == "profile")
            .ok_or(FORMAT)?;
        let defaults = Target {
            cli: self.cli.clone(),
            config_dir: built,
            project: None,
        }
        .config(&neutral, None, None)?;
        let mut built_in_models = Vec::new();
        for profile in items(&defaults["profiles"])? {
            for item in std::iter::once(&profile["runner"])
                .chain(items(&profile["roster"])?)
                .chain(items(&profile["stages"])?)
            {
                let r = runner(item)?;
                if !r.model.is_empty() && !built_in_models.contains(&r) {
                    built_in_models.push(r);
                }
            }
        }
        let alias_file = aliases::AliasFile::load(self)?;
        alias_file.attach(self, &mut profiles, &documents)?;
        Ok(Catalog {
            aliases: alias_file.aliases.clone(),
            alias_file,
            profiles,
            built_in_models,
            executors: strings(&config["vocabulary"]["executors"])?,
            efforts: strings(&config["vocabulary"]["efforts"])?,
            lenses,
            default_profile: string(&knob["value"])?,
            default_source: string(&knob["source"])?,
            tasks_dir: PathBuf::from(string(&config["paths"]["tasks_dir"])?),
            target: self.clone(),
            documents,
            configs,
            templates: std::sync::Arc::new(temp),
        })
    }
}

fn field(map: &mut Y, key: &str, value: Option<Y>) -> Res<()> {
    if map.is_null() {
        *map = Y::Mapping(Default::default())
    }
    let m = map.as_mapping_mut().ok_or(FORMAT)?;
    if let Some(v) = value {
        m.insert(key.into(), v);
    } else {
        m.remove(key);
    }
    Ok(())
}
impl Runner {
    fn specification(&self) -> Res<Y> {
        if self.executor.is_empty()
            || [&self.executor, &self.model, &self.effort]
                .iter()
                .any(|s| s.chars().any(|c| c.is_whitespace() || c.is_control()))
            || self.executor.contains([':', '/'])
            || self.model.contains(':')
        {
            return Err("Недопустимое назначение исполнителя.".into());
        }
        let mut s = self.executor.clone();
        if !self.model.is_empty() {
            s.push('/');
            s.push_str(&self.model)
        }
        if !self.effort.is_empty() {
            s.push(':');
            s.push_str(&self.effort)
        }
        Ok(s.into())
    }
}
fn encode(y: &Y) -> Res<Vec<u8>> {
    let text = serde_yaml_ng::to_string(y).map_err(|_| FORMAT)?;
    Ok(format!("---\n{text}---\n").into_bytes())
}
fn edit_header(old: &Profile, new: &Profile, mut y: Y) -> Res<Y> {
    if new.description != old.description {
        y["description"] = new.description.clone().into()
    }
    if new.runner != old.runner {
        y["model"] = new.runner.specification()?
    }
    if new.agents != old.agents {
        let mut sequence = vec![];
        for (i, a) in new.agents.iter().enumerate() {
            let at = old
                .agents
                .iter()
                .position(|v| v.name == a.name)
                .or_else(|| {
                    (old.agents.len() == new.agents.len()
                        && !new.agents.iter().any(|v| v.name == old.agents[i].name))
                    .then_some(i)
                });
            let mut v = at
                .and_then(|p| y["agents"].as_sequence()?.get(p))
                .cloned()
                .unwrap_or_default();
            field(&mut v, "name", Some(a.name.clone().into()))?;
            field(
                &mut v,
                "lenses",
                Some(serde_yaml_ng::to_value(&a.lenses).map_err(|_| FORMAT)?),
            )?;
            field(
                &mut v,
                "color",
                (!a.color.is_empty()).then(|| a.color.clone().into()),
            )?;
            if at.is_none() || at.is_some_and(|p| old.agents[p].runner != a.runner) {
                field(
                    &mut v,
                    "model",
                    a.runner.as_ref().map(Runner::specification).transpose()?,
                )?;
            }
            sequence.push(v);
        }
        y["agents"] = Y::Sequence(sequence);
    }
    for (k, n, o) in [
        ("synthesis", &new.synthesis, &old.synthesis),
        ("verify", &new.verify, &old.verify),
    ] {
        if n != o {
            field(
                &mut y["stages"],
                k,
                n.as_ref().map(Runner::specification).transpose()?,
            )?;
        }
    }
    Ok(y)
}
fn config_profile(line: &str) -> bool {
    line.split_once('=')
        .is_some_and(|(k, _)| k.trim() == "profile")
}
fn choose(config: &[u8], name: &str) -> Res<Vec<u8>> {
    let text = std::str::from_utf8(config).map_err(|_| FORMAT)?;
    let mut out = String::new();
    let nl = if text.contains("\r\n") { "\r\n" } else { "\n" };
    for line in text.split_inclusive('\n') {
        if !config_profile(line) {
            out.push_str(line)
        }
    }
    if !out.is_empty() && !out.ends_with('\n') {
        out.push_str(nl)
    }
    out.push_str(&format!("profile = {name}{nl}"));
    Ok(out.into_bytes())
}
fn put(root: &Path, rel: &Path, data: &[u8]) -> Res<()> {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().ok_or(IO)?)
        .and_then(|()| fs::write(p, data))
        .map_err(|_| IO.into())
}
type Inputs = Vec<(PathBuf, Option<Stamp>)>;

impl Catalog {
    fn validate(&self, p: &Profile) -> Res<()> {
        safe_name(&p.name)?;
        if p.agents.is_empty() {
            return Err("Нужна хотя бы одна роль.".into());
        }
        for (i, a) in p.agents.iter().enumerate() {
            safe_name(&a.name)?;
            if p.agents[..i].iter().any(|b| a.name == b.name)
                || a.lenses.is_empty()
                || a.lenses.iter().any(|v| !self.lenses.contains(v))
            {
                return Err("Недопустимая роль или линза.".into());
            }
        }
        for r in std::iter::once(&p.runner)
            .chain(p.agents.iter().filter_map(|a| a.runner.as_ref()))
            .chain(&p.synthesis)
            .chain(&p.verify)
        {
            if !self.executors.contains(&r.executor)
                || (!r.effort.is_empty() && !self.efforts.contains(&r.effort))
            {
                return Err("Недопустимый исполнитель или уровень усилия.".into());
            }
            r.specification()?;
        }
        Ok(())
    }
    fn unchanged(&self, inputs: &[(PathBuf, Option<Stamp>)]) -> Res<()> {
        let now = self.target.load()?;
        if self.alias_file != now.alias_file
            || self.lenses != now.lenses
            || self.configs != now.configs
            || self.profiles != now.profiles
            || self.documents.iter().any(|(k, d)| {
                !d.builtin && now.documents.get(k).is_none_or(|n| n.version != d.version)
            })
        {
            return Err(CHANGED.into());
        }
        for (path, expected) in inputs {
            if storage::prompt(path)?.as_ref().map(stamp).transpose()? != *expected {
                return Err(CHANGED.into());
            }
        }
        Ok(())
    }
    // Mirror only settings that affect profile resolution. Never traverse the task archive.
    fn staged_config(
        &self,
        document: Option<(&Path, &[u8])>,
        chosen: Option<&str>,
        default_config: Option<&[u8]>,
    ) -> Res<(J, Inputs)> {
        let mut inputs = Inputs::new();
        let tmp = temp_dir()?;
        let cwd = tmp.path().join("project");
        fs::create_dir(&cwd).map_err(|_| IO)?;
        let user = tmp.path().join("user");
        let project = cwd.join(".revmux");
        let roots = self.target.roots();
        let layers = [&user, &project];
        for (i, layer) in layers.iter().take(roots.len()).enumerate() {
            let config = if i + 1 == roots.len() {
                default_config.or(self.configs[i].as_deref())
            } else {
                self.configs[i].as_deref()
            }
            .unwrap_or_default();
            let profiles = std::str::from_utf8(config)
                .map_err(|_| FORMAT)?
                .lines()
                .filter(|l| config_profile(l))
                .collect::<Vec<_>>()
                .join("\n");
            put(layer, Path::new("config"), profiles.as_bytes())?;
        }
        for rel in self
            .lenses
            .iter()
            .map(|s| format!("lenses/{s}.md"))
            .chain(["prompts/verify.md".into(), "prompts/synthesis.md".into()])
        {
            for (i, root) in roots.iter().enumerate().rev() {
                let path = root.join(&rel);
                let file = storage::prompt(&path)?;
                // A new override in a previously empty layer also invalidates the check.
                inputs.push((path, file.as_ref().map(stamp).transpose()?));
                if let Some(f) = file {
                    let mut r = BufReader::new(f);
                    let first = r.fill_buf().map_err(|_| IO)?;
                    let starts = first.starts_with(b"---\n") || first.starts_with(b"---\r\n");
                    let b = if starts { header(&mut r)? } else { vec![] };
                    put(layers[i], Path::new(&rel), &b)?;
                    break;
                }
            }
        }
        for (name, d) in &self.documents {
            if !d.builtin {
                let i = usize::from(roots.len() > 1 && d.path.starts_with(&roots[1]));
                put(
                    layers[i],
                    Path::new(&format!("prompts/profiles/{name}.md")),
                    &encode(&d.header)?,
                )?;
            }
        }
        let layer = layers[roots.len() - 1];
        if let Some((filename, data)) = document {
            let staged = layer.join(filename);
            if staged.exists() && storage::prompt(&staged)?.is_none() {
                return Err("Имя документа совпадает с другим именем на этом диске.".into());
            }
            put(layer, filename, data)?;
        }
        if let Some(chosen) = chosen {
            put(
                layer,
                Path::new("config"),
                &choose(&fs::read(layer.join("config")).map_err(|_| IO)?, chosen)?,
            )?;
        }
        let target = Target {
            cli: self.target.cli.clone(),
            config_dir: user,
            project: Some(cwd.clone()),
        };
        let config = target.config(&cwd, Some(&tmp.path().join("archive")), document)?;
        Ok((config, inputs))
    }
    fn check(
        &self,
        candidate: &Profile,
        h: &Y,
        data: Option<&[u8]>,
        default_config: Option<&[u8]>,
    ) -> Res<Inputs> {
        let chosen = candidate.name.as_str();
        let filename = Kind::Profile.relative(chosen);
        let (c, inputs) = self.staged_config(
            data.map(|data| (filename.as_path(), data)),
            default_config.is_none().then_some(chosen),
            default_config,
        )?;
        let j = items(&c["profiles"])?
            .iter()
            .find(|v| v["name"] == candidate.name)
            .ok_or(FORMAT)?;
        let mut plain = candidate.clone();
        aliases::assignments(&mut plain, |_, r| r.alias = None);
        let resolved = effective(j, h, &candidate.source)?;
        // Without a profile override a stage prompt can resolve differently after a base change.
        if data.is_some() {
            for (key, expected, actual) in [
                ("synthesis", &mut plain.synthesis, &resolved.synthesis),
                ("verify", &mut plain.verify, &resolved.verify),
            ] {
                if h["stages"][key].as_str().is_none_or(str::is_empty) {
                    expected.clone_from(actual);
                }
            }
        }
        if resolved != plain
            || !items(&c["knobs"])?
                .iter()
                .any(|v| v["name"] == "profile" && v["value"] == chosen)
            || !items(&c["profiles"])?.iter().any(|v| v["name"] == chosen)
        {
            return Err("RevMux разрешил настройки иначе. Запись отменена.".into());
        }
        Ok(inputs)
    }
    fn profile_change(&self, original: &str, edited: &Profile) -> Res<(storage::Change, Inputs)> {
        self.validate(edited)?;
        if original != edited.name
            && self
                .profiles
                .iter()
                .any(|p| p.name.eq_ignore_ascii_case(&edited.name))
        {
            return Err("Профиль с таким именем уже существует.".into());
        }
        let old = self
            .profiles
            .iter()
            .find(|v| v.name == original)
            .ok_or(FORMAT)?;
        let d = self.documents.get(original).ok_or(FORMAT)?;
        let h = edit_header(old, edited, d.header.clone())?;
        let mut f = storage::prompt(&d.path)?.ok_or(CHANGED)?;
        if stamp(&f)? != d.version {
            return Err(CHANGED.into());
        }
        let mut raw = vec![];
        f.read_to_end(&mut raw).map_err(|_| IO)?;
        let mut body = raw.as_slice();
        header(&mut body)?;
        let mut data = encode(&h)?;
        data.extend_from_slice(body);
        let dest = self
            .target
            .roots()
            .last()
            .ok_or(IO)?
            .join(format!("prompts/profiles/{}.md", edited.name));
        let inputs = self.check(edited, &h, Some(&data), None)?;
        Ok((
            storage::Change {
                expected: (dest == d.path).then_some(raw),
                path: dest,
                data,
                source: Some(f),
                guard: Some((d.path.clone(), d.version.clone())),
            },
            inputs,
        ))
    }
    pub fn set_default(&self, name: &str) -> Res<()> {
        let profile = self
            .profiles
            .iter()
            .find(|v| v.name == name)
            .ok_or("Такого профиля нет.")?;
        let dest = self.target.roots().last().ok_or(IO)?.join("config");
        let expected = self.configs.last().ok_or(IO)?.as_deref();
        let new = choose(expected.unwrap_or_default(), name)?;
        let document = self.documents.get(name).ok_or(CHANGED)?;
        let inputs = self.check(profile, &document.header, None, Some(&new))?;
        let source = open(&dest)?;
        let version = source.as_ref().map(stamp).transpose()?;
        storage::publish(
            &dest,
            &new,
            expected,
            source.as_ref(),
            version.as_ref().map(|s| (dest.as_path(), s)),
            || self.unchanged(&inputs),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_output_captures_both_streams_larger_than_a_pipe() {
        let dir = temp_dir().unwrap();
        assert_eq!(
            fs::metadata(dir.path()).unwrap().permissions().mode() & 0o077,
            0
        );
        let mut command = Command::new("/bin/sh");
        command.current_dir(dir.path()).args([
            "-c",
            "head -c 262144 /dev/zero; head -c 262144 /dev/zero >&2",
        ]);
        let output = cli_output(&mut command, Duration::from_secs(5)).unwrap();
        assert!(output.status.success());
        assert_eq!(output.stdout.len(), 262144);
        assert_eq!(output.stderr.len(), 262144);
    }

    #[test]
    fn cli_timeout_reaps_its_child() {
        let child = Command::new("/bin/sleep").arg("20").spawn().unwrap();
        let pid = child.id() as libc::pid_t;
        let error = wait_cli(child, Duration::ZERO).unwrap_err();
        assert!(error.contains("Истекло время"));
        assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
        assert_eq!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ESRCH)
        );
    }
}
