//! The CLI sees ordinary runner specifications. Studio owns the links in the user's catalog.
use super::*;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

const FILE: &str = ".studio-aliases.json";
type Slots = BTreeMap<String, String>;
type Profiles = BTreeMap<String, Slots>;

// The empty scope is the personal layer. Project keys are absolute directory names.
#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub(super) struct AliasFile {
    pub(super) aliases: BTreeMap<String, Runner>,
    links: BTreeMap<PathBuf, Profiles>,
    #[serde(skip)]
    raw: Option<Vec<u8>>,
}

fn scope(target: &Target) -> Res<PathBuf> {
    target
        .project
        .as_ref()
        .map(|p| p.canonicalize().map_err(|_| CHANGED.to_owned()))
        .transpose()
        .map(Option::unwrap_or_default)
}

pub(super) fn assignments(p: &mut Profile, mut f: impl FnMut(&str, &mut Runner)) {
    f("base", &mut p.runner);
    for a in &mut p.agents {
        if let Some(r) = &mut a.runner {
            f(&format!("agent/{}", a.name), r);
        }
    }
    if let Some(r) = &mut p.synthesis {
        f("synthesis", r);
    }
    if let Some(r) = &mut p.verify {
        f("verify", r);
    }
}

fn slots(p: &Profile) -> impl Iterator<Item = (String, &Runner)> {
    std::iter::once(("base".into(), &p.runner))
        .chain(
            p.agents
                .iter()
                .filter_map(|a| Some((format!("agent/{}", a.name), a.runner.as_ref()?))),
        )
        .chain(p.synthesis.iter().map(|r| ("synthesis".into(), r)))
        .chain(p.verify.iter().map(|r| ("verify".into(), r)))
}

fn adopt_matches(h: &Y, slot: &str, r: &Runner, adopt: &Runner) -> bool {
    r.alias.is_none()
        && explicit(h, slot).is_some()
        && (r.executor.as_str(), r.model.as_str(), r.effort.as_str())
            == (
                adopt.executor.as_str(),
                adopt.model.as_str(),
                adopt.effort.as_str(),
            )
}

fn explicit<'a>(h: &'a Y, slot: &str) -> Option<&'a str> {
    let value = match slot {
        "base" => &h["model"],
        "verify" | "synthesis" => &h["stages"][slot],
        _ => {
            let name = slot.strip_prefix("agent/")?;
            let agent = h["agents"]
                .as_sequence()?
                .iter()
                .find(|a| a["name"].as_str() == Some(name))?;
            &agent["model"]
        }
    };
    value.as_str().filter(|spec| !spec.is_empty())
}

fn label(layer: &Path, profile: &str) -> String {
    if layer.as_os_str().is_empty() {
        format!("Личные · {profile}")
    } else {
        format!("{} · {profile}", layer.display())
    }
}

impl AliasFile {
    fn path(target: &Target) -> PathBuf {
        target.config_dir.join(FILE)
    }

    pub(super) fn load(target: &Target) -> Res<Self> {
        let Some(raw) = storage::bytes(&Self::path(target))? else {
            return Ok(Self::default());
        };
        let mut value: Self =
            serde_json::from_slice(&raw).map_err(|_| "Повреждён файл связей Studio.")?;
        for (name, runner) in &value.aliases {
            safe_name(name)?;
            runner.specification()?;
        }
        for (layer, profiles) in &value.links {
            if !layer.as_os_str().is_empty()
                && (!layer.is_absolute()
                    || layer
                        .components()
                        .any(|c| c == std::path::Component::ParentDir))
            {
                return Err("Недопустимый путь проекта в файле связей Studio.".into());
            }
            for (profile, slots) in profiles {
                safe_name(profile)?;
                for alias in slots.values() {
                    if !value.aliases.contains_key(alias) {
                        return Err("В файле связей Studio указан неизвестный алиас.".into());
                    }
                }
            }
        }
        value.raw = Some(raw);
        Ok(value)
    }

    pub(super) fn attach(
        &self,
        target: &Target,
        profiles: &mut [Profile],
        docs: &BTreeMap<String, Document>,
    ) -> Res<()> {
        let project = scope(target)?;
        for p in profiles {
            let layer = if p.source == "project" {
                project.as_path()
            } else {
                Path::new("")
            };
            let Some(slots) = self
                .links
                .get(layer)
                .and_then(|profiles| profiles.get(&p.name))
            else {
                continue;
            };
            // Every saved link has a materialized profile in its own layer.
            if p.source == "builtin" {
                continue;
            }
            let h = &docs[&p.name].header;
            assignments(p, |slot, r| {
                if let Some(alias) = slots.get(slot)
                    && self.aliases.get(alias) == Some(r)
                    && explicit(h, slot).is_some()
                {
                    r.alias = Some(alias.clone());
                }
            });
        }
        Ok(())
    }

    fn record(&mut self, layer: &Path, p: &Profile) -> Res<()> {
        let mut links = Slots::new();
        for (slot, r) in slots(p) {
            if let Some(alias) = &r.alias {
                let mut plain = r.clone();
                plain.alias = None;
                if self.aliases.get(alias) != Some(&plain) {
                    return Err("Назначение отличается от значения выбранного алиаса.".into());
                }
                links.insert(slot, alias.clone());
            }
        }
        self.set_links(layer, &p.name, links);
        Ok(())
    }

    fn set_links(&mut self, layer: &Path, name: &str, links: Slots) {
        let profiles = self.links.entry(layer.to_owned()).or_default();
        if links.is_empty() {
            profiles.remove(name);
        } else {
            profiles.insert(name.into(), links);
        }
        if profiles.is_empty() {
            self.links.remove(layer);
        }
    }

    fn change(&self, c: &Catalog, changes: &mut Vec<storage::Change>) -> Res<()> {
        if self == &c.alias_file {
            return Ok(());
        }
        let path = Self::path(&c.target);
        let source = open(&path)?;
        let guard = source
            .as_ref()
            .map(|f| stamp(f).map(|s| (path.clone(), s)))
            .transpose()?;
        changes.push(storage::Change {
            expected: c.alias_file.raw.clone(),
            source,
            path,
            data: serde_json::to_vec_pretty(self).map_err(|_| FORMAT)?,
            guard,
        });
        Ok(())
    }
}

impl Catalog {
    pub(super) fn prompt_aliases(
        &self,
        original: &str,
        name: &str,
        text: &str,
        changes: &mut Vec<storage::Change>,
    ) -> Res<()> {
        let old = self
            .profiles
            .iter()
            .find(|p| p.name == original)
            .ok_or(CHANGED)?;
        let before = &self.documents[original].header;
        let after = yaml(&header(&mut text.as_bytes())?)?;
        let links = slots(old)
            .filter_map(|(slot, r)| {
                let alias = r.alias.as_ref()?;
                let spec = explicit(before, &slot)?;
                (explicit(&after, &slot) == Some(spec)).then(|| (slot, alias.clone()))
            })
            .collect();
        let mut state = self.alias_file.clone();
        state.set_links(&scope(&self.target)?, name, links);
        state.change(self, changes)
    }

    pub fn save(&self, original: &str, edited: &Profile) -> Res<()> {
        let mut state = self.alias_file.clone();
        state.record(&scope(&self.target)?, edited)?;
        let (profile, inputs) = self.profile_change(original, edited)?;
        let mut changes = vec![profile];
        state.change(self, &mut changes)?;
        storage::publish_all(&changes, || self.unchanged(&inputs))
    }

    // A fresh load exposes only links whose saved slot still matches the Markdown.
    // Drop obsolete links in the selected layer when the next alias operation commits.
    fn live_alias_file(&self, layer: &Path) -> AliasFile {
        let mut state = self.alias_file.clone();
        let source = if self.target.project.is_some() {
            "project"
        } else {
            "user"
        };
        if let Some(profiles) = state.links.get_mut(layer) {
            profiles.retain(|name, links| {
                let Some(p) = self
                    .profiles
                    .iter()
                    .find(|p| &p.name == name && p.source == source)
                else {
                    return false;
                };
                links.retain(|slot, alias| {
                    slots(p).any(|(s, r)| &s == slot && r.alias.as_ref() == Some(alias))
                });
                !links.is_empty()
            });
            if profiles.is_empty() {
                state.links.remove(layer);
            }
        }
        state
    }

    pub fn alias_matches(&self, adopt: &Runner) -> Vec<String> {
        self.profiles
            .iter()
            .filter(|p| {
                slots(p).any(|(slot, r)| {
                    adopt_matches(&self.documents[&p.name].header, &slot, r, adopt)
                })
            })
            .map(|p| p.name.clone())
            .collect()
    }

    pub fn alias_uses(&self, name: &str) -> Vec<String> {
        scope(&self.target)
            .map(|layer| self.live_alias_file(&layer))
            .unwrap_or_else(|_| self.alias_file.clone())
            .links
            .iter()
            .flat_map(|(layer, profiles)| {
                profiles
                    .iter()
                    .filter(|(_, slots)| slots.values().any(|a| a == name))
                    .map(|(profile, _)| label(layer, profile))
            })
            .collect()
    }

    pub fn delete_alias(&self, name: &str) -> Res<()> {
        let mut state = self.live_alias_file(&scope(&self.target)?);
        if !self.alias_uses(name).is_empty() {
            return Err("Алиас используется в профилях.".into());
        }
        state.aliases.remove(name).ok_or("Алиас отсутствует.")?;
        let mut changes = vec![];
        state.change(self, &mut changes)?;
        storage::publish_all(&changes, || self.unchanged(&[]))
    }

    pub fn save_alias(&self, name: &str, runner: &Runner, adopt: Option<&Runner>) -> Res<()> {
        safe_name(name)?;
        let mut plain = runner.clone();
        plain.alias = None;
        plain.specification()?;
        if !self.executors.contains(&plain.executor)
            || (!plain.effort.is_empty() && !self.efforts.contains(&plain.effort))
        {
            return Err("Недопустимый исполнитель или уровень усилия.".into());
        }
        let current = scope(&self.target)?;
        let live = self.live_alias_file(&current);
        let mut state = live.clone();
        let previous = state.aliases.insert(name.into(), plain.clone());
        let adopt = adopt.filter(|_| previous.is_none());
        let mut layers = BTreeSet::new();
        if adopt.is_some() {
            layers.insert(current.clone());
        }
        for (layer, profiles) in &live.links {
            if profiles
                .values()
                .any(|slots| slots.values().any(|a| a == name))
            {
                layers.insert(layer.clone());
            }
        }

        let mut changes = vec![];
        let mut checks = vec![];
        for layer in layers {
            let catalog = if layer == current {
                self.clone()
            } else {
                Target {
                    project: (!layer.as_os_str().is_empty()).then(|| layer.clone()),
                    ..self.target.clone()
                }
                .load()
                .map_err(|e| format!("Не удалось проверить область {}: {e}", label(&layer, name)))?
            };
            if catalog.alias_file != self.alias_file {
                return Err(CHANGED.into());
            }
            let mut inputs = Inputs::new();
            let known = live.links.get(&layer);
            if let Some(profiles) = known {
                for (profile, slots) in profiles {
                    if slots.values().any(|a| a == name)
                        && !catalog.profiles.iter().any(|p| &p.name == profile)
                    {
                        return Err(format!("{}: {CHANGED}", label(&layer, profile)));
                    }
                }
            }
            for old in &catalog.profiles {
                let mut edited = old.clone();
                let bound = known.and_then(|m| m.get(&old.name));
                let mut count = 0;
                let h = &catalog.documents[&old.name].header;
                assignments(&mut edited, |slot, r| {
                    let own_link = bound.and_then(|s| s.get(slot)).is_some_and(|a| a == name)
                        && old.source
                            == if layer.as_os_str().is_empty() {
                                "user"
                            } else {
                                "project"
                            }
                        && r.alias.as_deref() == Some(name);
                    let matches =
                        layer == current && adopt.is_some_and(|a| adopt_matches(h, slot, r, a));
                    if own_link || matches {
                        *r = plain.clone();
                        r.alias = Some(name.into());
                        count += usize::from(own_link);
                    }
                });
                if count != bound.map_or(0, |s| s.values().filter(|a| *a == name).count()) {
                    return Err(format!(
                        "{}: назначение алиаса изменилось. Перечитайте профиль и сохраните привязки.",
                        label(&layer, &old.name)
                    ));
                }
                if &edited != old {
                    state.record(&layer, &edited)?;
                    let (change, deps) = catalog.profile_change(&old.name, &edited)?;
                    changes.push(change);
                    inputs.extend(deps);
                }
            }
            checks.push((catalog, inputs));
        }
        state.change(self, &mut changes)?;
        storage::publish_all(&changes, || {
            if !checks.iter().any(|(c, _)| c.target == self.target) {
                self.unchanged(&[])?;
            }
            for (catalog, inputs) in &checks {
                catalog.unchanged(inputs)?;
            }
            Ok(())
        })
    }
}
