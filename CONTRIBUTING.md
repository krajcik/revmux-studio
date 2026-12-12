# Contributing to RevMux Studio

Thank you for helping improve Studio. The UI and its tooltips are in Russian. Issues and pull requests can be in English or Russian.

## Local development

1. Use a Mac with Apple silicon, Xcode Command Line Tools and a stable Rust toolchain. Install the `rustfmt` and `clippy` components if needed.
2. Install [RevMux](https://github.com/umputun/revmux). Check that `revmux --version` works in your shell. Tests resolve the CLI through `PATH`.
3. Build a debug app and work with an isolated configuration and archive.

```sh
./build-app.sh debug
sandbox="$(mktemp -d)"
mkdir -p "$sandbox/config" "$sandbox/tasks"
"target/debug/RevMux Studio.app/Contents/MacOS/revmux-ui" \
  --config-dir "$sandbox/config" --tasks-dir "$sandbox/tasks"
```

These flags keep the test instance out of your normal Studio history. Opening the model picker can still query installed executors. Use synthetic reviews for screenshots and fixtures. Never attach a real configuration, prompt, session database, transcript, backup or unredacted archive to an issue.

## Checks

```sh
cargo fmt --all --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked --all-targets
cargo test --locked --test monitor_cli -- --ignored
./build-app.sh
```

The monitor test launches two real RevMux processes with local fake executors. A separate test, `cargo test --locked --test models_cli -- --ignored`, contacts the installed AGY, Codex and Claude Code catalogs. Run that test only on a configured machine. CI skips it.

## Packaging

Run `./scripts/package.sh` on Apple silicon to build the release ZIP and `SHA256SUMS` in `target/dist`. Keep `Cargo.toml`, `assets/Info.plist` and `THIRD_PARTY_NOTICES.txt` in sync when changing versions or dependencies. The script checks the app signature before archiving.

## Pull requests

- Explain the problem, the change and how you verified it. Include a small regression test for a behavior change.
- For UI changes, try both appearances and the minimum window size. Include a screenshot with example data when it helps.
- Keep the RevMux CLI independent. Profile changes should validate the actual bytes to be saved and preserve concurrent manual edits.
- For analytics, distinguish missing measurements from zero. Do not count both a stage total and the same participants' totals.

For security reports, see [SECURITY.md](SECURITY.md).
