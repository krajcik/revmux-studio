use crate::metrics::Lens;
use std::{collections::BTreeMap, path::Path};

pub fn lenses(_dir: &Path) -> BTreeMap<String, Lens> {
    BTreeMap::new()
}
