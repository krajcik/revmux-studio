//! Run the installed executors with the PATH a Finder app normally receives.
use revmux_mac::models::discover;

#[test]
#[ignore = "requires local agy, codex and claude with access to their catalogs"]
fn installed_catalogs() {
    if std::env::var("PATH").as_deref() != Ok("/usr/bin:/bin") {
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "installed_catalogs", "--ignored", "--nocapture"])
            .env("PATH", "/usr/bin:/bin")
            .status()
            .unwrap();
        assert!(status.success());
        return;
    }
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
