use crate::monitor::Run;
use std::path::PathBuf;

#[derive(Default)]
pub struct CodexUsage;

impl CodexUsage {
    pub fn new(_root: PathBuf) -> Self {
        Self
    }
    pub fn enrich(&mut self, _runs: &mut [Run]) {}
}
