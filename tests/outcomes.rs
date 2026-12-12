use revmux_mac::{metrics::Lens, outcomes::lenses};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::symlink, path::Path};

fn write(dir: &Path, name: &str, doc: Value) {
    fs::write(dir.join(name), serde_json::to_vec(&doc).unwrap()).unwrap();
}

#[test]
fn merges_use_independent_sources_and_count_verdicts_before_filtering() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("stages")).unwrap();
    let agents = json!([{"name":"a","lenses":["bugs"]},{"name":"b","lenses":["tests"]},
        {"name":"quiet","lenses":["docs"]},{"name":"failed","lenses":["design"],"degraded":true}]);
    let a = json!({"sources":["a"],"lenses":["bugs"]});
    let b = json!({"sources":["b"],"lenses":["tests"]});
    write(
        dir,
        "stages/1-found.json",
        json!({"sources":{"agents":agents},"findings":[a,a,a,a,a,a,b]}),
    );
    write(
        dir,
        "stages/3-verified.json",
        json!({
            "findings":[{"sources":["a","b"],"lenses":["bugs","tests"],"verdict":"refined"},a],
            "rejected":[a], "pre_existing":[a], "immaterial":[a]
        }),
    );
    write(dir, "findings.json", json!({"findings":[]}));
    let rows = lenses(dir);
    assert_eq!(rows.len(), 3);
    assert_eq!(
        rows["bugs"],
        Lens {
            raised: 6,
            confirmed: 1,
            rejected: 1,
            pre_existing: 1,
            immaterial: 1,
            unverified: 1,
            ambiguous: 0
        }
    );
    assert_eq!(
        rows["tests"],
        Lens {
            raised: 1,
            confirmed: 1,
            ..Lens::default()
        }
    );
    assert_eq!(rows["docs"], Lens::default());
}

#[test]
fn shared_lenses_count_once_and_missing_results_stay_unknown() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("stages")).unwrap();
    let agents = json!([{"name":"pair","lenses":["tests","bugs"],"raised":2}]);
    write(dir, "manifest.json", json!({"agents":agents}));
    let f = json!({"sources":["pair"],"lenses":["tests","bugs"]});
    write(
        dir,
        "stages/1-found.json",
        json!({"findings":[f,{"sources":["pair"]}]}),
    );
    let pending = lenses(dir);
    assert_eq!(
        pending["[bugs + tests]"],
        Lens {
            raised: 2,
            ambiguous: 2,
            ..Lens::default()
        }
    );
    write(dir, "findings.json", json!({"findings":[], "rejected":[f]}));
    let done = lenses(dir);
    assert_eq!(
        done["[bugs + tests]"],
        Lens {
            raised: 2,
            ambiguous: 2,
            rejected: 1,
            ..Lens::default()
        }
    );
    assert_eq!(done["bugs"], Lens::default());
    assert_eq!(done["tests"], Lens::default());
    fs::remove_file(dir.join("stages/1-found.json")).unwrap();
    assert_eq!(lenses(dir), done);
}

#[test]
fn empty_malformed_oversized_and_linked_inputs_are_ignored() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    assert!(lenses(dir).is_empty());
    fs::write(dir.join("manifest.json"), "{").unwrap();
    let outer = tempfile::tempdir().unwrap();
    let found = json!({"findings":[{"lenses":["secret"]}]});
    write(outer.path(), "1-found.json", found.clone());
    symlink(outer.path(), dir.join("stages")).unwrap();
    symlink(outer.path().join("1-found.json"), dir.join("findings.json")).unwrap();
    assert!(lenses(dir).is_empty());
    fs::remove_file(dir.join("findings.json")).unwrap();
    fs::File::create(dir.join("findings.json"))
        .unwrap()
        .set_len(9 * 1024 * 1024)
        .unwrap();
    assert!(lenses(dir).is_empty());
    write(
        dir,
        "findings.json",
        json!({"findings":[{"lenses":["looks like a finding\n"]}]}),
    );
    assert!(lenses(dir).is_empty());
}

#[test]
fn partial_reports_keep_manifest_counts_and_only_credit_observed_outcomes() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    let agents = json!([{"name":"code review: 1","lenses":["code quality"],"raised":6},
        {"name":"failed","lenses":["sanity"],"degraded":true},
        {"name":"legacy","lenses":null}]);
    write(dir, "manifest.json", json!({"agents":agents}));
    write(
        dir,
        "findings.json",
        json!({
            "sources":{"agents":[{"name":"code review: 1","lenses":["code quality"]}]},
            "rejected":[{"sources":["code review: 1","failed"],"lenses":null}],
            "open_questions":[{"lenses":["unknown"],"verdict":"future"}],
            "pre_existing":null
        }),
    );
    let rows = lenses(dir);
    assert_eq!(rows.len(), 2);
    assert_eq!(
        rows["code quality"],
        Lens {
            raised: 6,
            rejected: 1,
            ..Lens::default()
        }
    );
    assert_eq!(
        rows["sanity"],
        Lens {
            rejected: 1,
            ..Lens::default()
        }
    );
}

#[test]
fn ambiguous_final_credit_does_not_invent_ambiguous_inputs() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    fs::create_dir(dir.join("stages")).unwrap();
    write(
        dir,
        "stages/1-found.json",
        json!({"findings":[
            {"sources":["pair"],"lenses":["bugs"]},{"sources":["pair"],"lenses":["tests"]}
        ]}),
    );
    fs::write(dir.join("stages/3-verified.json"), "{").unwrap();
    write(
        dir,
        "findings.json",
        json!({"findings":[
            {"sources":["pair"],"lenses":["bugs","tests"],"verdict":"confirmed"}
        ]}),
    );
    let rows = lenses(dir);
    assert_eq!(
        rows["[bugs + tests]"],
        Lens {
            confirmed: 1,
            ..Lens::default()
        }
    );
    assert_eq!(
        rows["bugs"],
        Lens {
            raised: 1,
            ..Lens::default()
        }
    );
    assert_eq!(
        rows["tests"],
        Lens {
            raised: 1,
            ..Lens::default()
        }
    );
}
