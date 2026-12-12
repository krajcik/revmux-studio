//! Run the installed executors with the PATH a Finder app normally receives.
use revmux_mac::models::discover;

#[test]
#[ignore = "requires local agy, codex and claude with access to their catalogs"]
fn installed_catalogs() {
    for executor in ["agy", "codex", "claude"] {
        let models = discover(executor).unwrap_or_else(|e| panic!("{executor}: {e}"));
        assert!(!models.is_empty());
        let with_effort = models.iter().filter(|m| !m.efforts.is_empty()).count();
        println!(
            "{executor}: {} models, {with_effort} with effort",
            models.len()
        );
    }
}
