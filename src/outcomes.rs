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
    lenses: Option<Vec<String>>,
    raised: Option<u64>,
    degraded: bool,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Roster {
    agents: Option<Vec<Agent>>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Finding {
    sources: Option<Vec<String>>,
    lenses: Option<Vec<String>>,
    verdict: Option<String>,
}

#[derive(Deserialize)]
struct Report {
    sources: Option<Roster>,
    findings: Option<Vec<Finding>>,
    open_questions: Option<Vec<Finding>>,
    pre_existing: Option<Vec<Finding>>,
    immaterial: Option<Vec<Finding>>,
    rejected: Option<Vec<Finding>>,
}

impl Report {
    fn sections(&self) -> [(&Option<Vec<Finding>>, &'static str); 5] {
        [
            (&self.findings, ""),
            (&self.open_questions, ""),
            (&self.pre_existing, "pre_existing"),
            (&self.immaterial, "immaterial"),
            (&self.rejected, "rejected"),
        ]
    }

    fn load(dir: &Path, name: &str) -> Option<Self> {
        let doc: Self = read(dir, name)?;
        doc.sections()
            .iter()
            .any(|(items, _)| items.is_some())
            .then_some(doc)
    }

    fn items(&self) -> impl Iterator<Item = (&Finding, &str)> {
        self.sections()
            .into_iter()
            .flat_map(|(items, category)| items.iter().flatten().map(move |f| (f, category)))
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
                && s.len() <= 255
                && s.trim() == s
                && !s.starts_with('.')
                && !s.contains(['/', '\\'])
                && !s.chars().any(char::is_control))
            .then_some(s.as_str())
        })
        .collect()
}

fn lens_key(label: &str) -> String {
    // Reserve leading '[' for groups; backslash is forbidden in lens names.
    if label.starts_with('[') {
        format!("\\{label}")
    } else {
        label.to_owned()
    }
}

fn key(labels: &Names<'_>) -> Option<String> {
    match labels.len() {
        0 => None,
        1 => labels.first().map(|s| lens_key(s)),
        _ => Some(format!(
            "[{}]",
            labels
                .iter()
                .map(|s| s.replace('+', "\\+"))
                .collect::<Vec<_>>()
                .join(" + ")
        )),
    }
}

// A merged record carries the union of its labels. Credit distinct lenses only
// when every contributing source identifies one lens and explains the union.
fn attribution(f: &Finding, sources: &Sources<'_>, merged: bool) -> Option<Vec<String>> {
    let mut labels = names(f.lenses.as_deref().unwrap_or_default())?;
    let agents = names(f.sources.as_deref().unwrap_or_default())?;
    if labels.is_empty() {
        for name in &agents {
            labels.extend(sources.get(name)?);
            if labels.len() > 64 {
                return None;
            }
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
            return Some(labels.into_iter().map(lens_key).collect());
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
    let found = Report::load(dir, "stages/1-found.json");
    let result =
        Report::load(dir, "stages/3-verified.json").or_else(|| Report::load(dir, "findings.json"));
    let manifest = read::<Roster>(dir, "manifest.json");
    let mut roster = BTreeMap::new();
    for r in [
        result.as_ref().and_then(|r| r.sources.as_ref()),
        manifest.as_ref(),
        found.as_ref().and_then(|r| r.sources.as_ref()),
    ]
    .into_iter()
    .flatten()
    {
        for a in r.agents.iter().flatten() {
            let (agent, count) = roster.entry(a.name.as_str()).or_insert((a, None));
            if a.lenses.as_ref().is_some_and(|l| !l.is_empty()) {
                *agent = a;
            }
            *count = a.raised.or(*count);
        }
    }
    let mut rows = BTreeMap::new();
    let mut sources = Sources::new();
    for (name, (a, count)) in roster {
        let Some(labels) = names(a.lenses.as_deref().unwrap_or_default()) else {
            continue;
        };
        if !a.degraded {
            for label in &labels {
                rows.entry(lens_key(label)).or_default();
            }
            if found.is_none()
                && let Some(n) = count.filter(|&n| n > 0)
                && let Some(k) = key(&labels)
            {
                raised(&mut rows, k, n);
            }
        }
        if !labels.is_empty() {
            sources.insert(name, labels);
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
                f.verdict.as_deref().unwrap_or_default()
            } else {
                category
            };
            let increment: fn(&mut Lens) = match verdict {
                "confirmed" | "refined" => |r| r.confirmed += 1,
                "rejected" => |r| r.rejected += 1,
                "immaterial" => |r| r.immaterial += 1,
                "pre_existing" => |r| r.pre_existing += 1,
                "" | "unverified" => |r| r.unverified += 1,
                _ => continue,
            };
            for k in attribution(f, &sources, true).into_iter().flatten() {
                increment(rows.entry(k).or_default());
            }
        }
    }
    rows
}
