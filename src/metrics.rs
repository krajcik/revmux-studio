//! Measurements recorded by RevMux and locally matched executor counters.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Metrics {
    pub started_ms: Option<i64>,
    pub duration_ms: Option<u64>,
    pub tokens: Option<u64>,
    #[serde(default)]
    pub lacks_stage_counters: bool,
    pub finished: bool,
    pub stages: Vec<Step>,
    pub steps: Vec<Step>,
    pub lenses: BTreeMap<String, Lens>,
    pub retries: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub stage: String,
    pub name: String,
    pub executor: String,
    pub model: String,
    pub started_ms: Option<i64>,
    pub duration_ms: Option<u64>,
    pub tokens: Option<u64>,
    pub raised: Option<u64>,
    pub retries: u64,
    pub usage: Vec<Usage>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub model: String,
    #[serde(default)]
    pub total_only: bool,
    pub input: u64,
    pub cached: u64,
    pub cache_write: u64,
    pub output: u64,
    pub total: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Lens {
    pub raised: u64,
    pub confirmed: u64,
    pub rejected: u64,
    pub unverified: u64,
    pub immaterial: u64,
    pub pre_existing: u64,
    pub ambiguous: u64,
}
