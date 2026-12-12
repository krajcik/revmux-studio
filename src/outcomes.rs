//! Per-round counts. Raised items belong to the find snapshot. Verdicts belong to
//! the verify snapshot (or final report) and can cover several merged inputs.
use crate::metrics::Lens;
use serde::{Deserialize, de::DeserializeOwned};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::OpenOptions,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

const MAX_BYTES: u64 = 8 * 1024 * 1024;

fn read<T: DeserializeOwned>(dir: &Path, name: &str) -> Option<T> {
    let path = std::path::absolute(dir.join(name)).ok()?;
    // /tmp and /var are system aliases on macOS. Reject every other symlink.
    let path = if path.starts_with("/tmp") || path.starts_with("/var") {
        Path::new("/private").join(path.strip_prefix("/").ok()?)
    } else {
        path
    };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW_ANY | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(MAX_BYTES + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() as u64 > MAX_BYTES {
        return None;
    }
    serde_json::from_slice(&bytes).ok()
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Agent {
    name: String,
    lenses: Vec<String>,
    raised: u64,
    degraded: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Roster {
    agents: Vec<Agent>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Finding {
    sources: Vec<String>,
    lenses: Vec<String>,
    verdict: String,
}

#[derive(Deserialize)]
struct Report {
    findings: Vec<Finding>,
    #[serde(default)]
    sources: Roster,
    #[serde(default)]
    open_questions: Vec<Finding>,
    #[serde(default)]
    pre_existing: Vec<Finding>,
    #[serde(default)]
    immaterial: Vec<Finding>,
    #[serde(default)]
    rejected: Vec<Finding>,
}

impl Report {
    fn items(&self) -> impl Iterator<Item = (&Finding, &str)> {
        [
            (&self.findings, ""),
            (&self.open_questions, ""),
            (&self.pre_existing, "pre_existing"),
            (&self.immaterial, "immaterial"),
            (&self.rejected, "rejected"),
        ]
        .into_iter()
        .flat_map(|(items, category)| items.iter().map(move |f| (f, category)))
    }
}

type Names<'a> = BTreeSet<&'a str>;
type Sources<'a> = BTreeMap<&'a str, Names<'a>>;

fn names(list: &[String]) -> Option<Names<'_>> {
    if list.len() > 64 {
        return None;
    }
    list.iter()
        .map(|s| {
            (!s.is_empty()
                && s.len() <= 128
                && s.chars().all(|c| c.is_alphanumeric() || "-_.+".contains(c)))
            .then_some(s.as_str())
        })
        .collect()
}

fn key(labels: &Names<'_>) -> Option<String> {
    match labels.len() {
        0 => None,
        1 => labels.first().map(|s| s.to_string()),
        _ => Some(format!(
            "[{}]",
            labels.iter().copied().collect::<Vec<_>>().join(" + ")
        )),
    }
}

// A merged record carries the union of its labels. Credit distinct lenses only
// when every contributing source identifies one lens and explains the union.
fn attribution(f: &Finding, sources: &Sources<'_>, merged: bool) -> Option<Vec<String>> {
    let mut labels = names(&f.lenses)?;
    let agents = names(&f.sources)?;
    if labels.is_empty() {
        for name in &agents {
            labels.extend(sources.get(name)?);
        }
    }
    if merged && agents.len() > 1 && labels.len() > 1 {
        let independent = agents
            .iter()
            .map(|name| {
                let mut candidates = sources.get(name)?.intersection(&labels);
                let first = *candidates.next()?;
                candidates.next().is_none().then_some(first)
            })
            .collect::<Option<Names<'_>>>();
        if independent.as_ref() == Some(&labels) {
            return Some(labels.into_iter().map(str::to_owned).collect());
        }
    }
    key(&labels).map(|k| vec![k])
}

fn raised(rows: &mut BTreeMap<String, Lens>, key: String, count: u64) {
    let ambiguous = key.starts_with('[');
    let row = rows.entry(key).or_default();
    row.raised = row.raised.saturating_add(count);
    if ambiguous {
        row.ambiguous = row.raised;
    }
}

pub fn lenses(dir: &Path) -> BTreeMap<String, Lens> {
    let found = read::<Report>(dir, "stages/1-found.json");
    let result =
        read::<Report>(dir, "stages/3-verified.json").or_else(|| read(dir, "findings.json"));
    let mut rows = BTreeMap::new();
    let manifest;
    let roster = match found
        .iter()
        .chain(&result)
        .find(|r| !r.sources.agents.is_empty())
    {
        Some(r) => &r.sources,
        None => {
            manifest = read::<Roster>(dir, "manifest.json").unwrap_or_default();
            &manifest
        }
    };
    let mut sources = Sources::new();
    for a in roster.agents.iter().filter(|a| !a.degraded) {
        if let Some(labels) = names(&a.lenses) {
            for label in &labels {
                rows.entry(label.to_string()).or_default();
            }
            if found.is_none()
                && a.raised > 0
                && let Some(k) = key(&labels)
            {
                raised(&mut rows, k, a.raised);
            }
            sources.insert(&a.name, labels);
        }
    }
    if let Some(found) = &found {
        for (f, _) in found.items() {
            for k in attribution(f, &sources, false).into_iter().flatten() {
                raised(&mut rows, k, 1);
            }
        }
    }
    if let Some(result) = &result {
        for (f, category) in result.items() {
            let verdict = if category.is_empty() {
                f.verdict.as_str()
            } else {
                category
            };
            for k in attribution(f, &sources, true).into_iter().flatten() {
                let row = rows.entry(k).or_default();
                match verdict {
                    "confirmed" | "refined" => row.confirmed += 1,
                    "rejected" => row.rejected += 1,
                    "immaterial" => row.immaterial += 1,
                    "pre_existing" => row.pre_existing += 1,
                    "" | "unverified" => row.unverified += 1,
                    _ => {}
                }
            }
        }
    }
    rows
}
