<p align="center">
  <img src="assets/RevMux.svg" width="92" height="92" alt="">
</p>
<h1 align="center">RevMux Studio</h1>

<p align="center">
  A native macOS companion for <a href="https://github.com/umputun/revmux">RevMux</a> code reviews.
</p>

<p align="center">
  <a href="https://github.com/krajcik/revmux-studio/actions/workflows/ci.yml"><img src="https://github.com/krajcik/revmux-studio/actions/workflows/ci.yml/badge.svg?branch=main" alt="macOS CI"></a>
  <a href="https://github.com/krajcik/revmux-studio/releases/latest"><img src="https://img.shields.io/github/v/release/krajcik/revmux-studio?label=macOS%20arm64" alt="Latest release"></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-blue" alt="MIT license"></a>
</p>

<p align="center">
  <a href="https://github.com/krajcik/revmux-studio/releases/latest"><strong>Download for Apple silicon</strong></a>
  · <a href="docs/guide.ru.md">Руководство на русском</a>
  · <a href="CONTRIBUTING.md">Contributing</a>
</p>

Change a model across several review profiles, follow a run started in any terminal, and compare time, tokens and findings across rounds. Studio is written in Rust with AppKit. **The app interface is in Russian.**

![Review duration chart with mean and median, shown in dark mode with sample data](docs/images/statistics.png)

## Install

1. Install [RevMux CLI](https://github.com/umputun/revmux) and configure the executors you use. If you already use RevMux, keep your existing setup.

   ```sh
   brew install umputun/apps/revmux
   revmux --version
   ```

2. Download the **arm64 ZIP** from [Releases](https://github.com/krajcik/revmux-studio/releases/latest). Save `SHA256SUMS` in the same directory and run `shasum -a 256 --check SHA256SUMS`. Extract the ZIP and move `RevMux Studio.app` to Applications.
3. Open Studio and start a review with your usual RevMux command. The review appears under **Активные ревью**. Closing Studio leaves the CLI running.

The app has a local ad hoc signature and is not notarized by Apple. If your Mac requires a notarized download, you can [build from source](#build-from-source). The CLI is installed separately. Studio checks `/opt/homebrew/bin`, `/usr/local/bin`, `~/.local/bin` and the app's `PATH`.

## What you can do

| In Studio | What happens |
| --- | --- |
| **Профили** · Profiles | Select the default CLI profile. Assign an executor, model and reasoning effort to a reviewer, synthesis or verification. |
| **Алиасы** · Aliases | Link matching assignments to a name such as `@main`. Preview affected profiles before switching them together. |
| **Линзы** · Lenses | Create, clone and edit Markdown instructions. Studio checks them with RevMux on a temporary copy before saving. |
| **История** · History | Open a round, inspect each stage and filter the journal by participant. Compare all rounds of the same task. |
| **Статистика** · Statistics | Choose an archive, task and date range. Compare mean and median duration, token usage, estimated API cost and lens outcomes. |

<details>
<summary>Profile editor and review details</summary>

![Profile editor showing inherited and custom model assignments](docs/images/profiles.png)

![Round details showing stage duration, tokens and estimated API costs](docs/images/review.png)

</details>

All screenshots use synthetic reviews.

## Data and limits

- Studio detects RevMux processes owned by the current user through open files. Very short runs can finish between scans. To import past runs, select **История → Открыть архив…** and choose the tasks directory, typically `.revmux/tasks`.
- Studio writes standard RevMux configuration and Markdown files. Alias links live in `~/.config/revmux/.studio-aliases.json`. Project overrides stay in the selected project's `.revmux` directory.
- Local summaries in `~/Library/Application Support/RevMux Studio/analytics-v1.json` include paths, names and counters. They omit prompt text, responses and findings text. For missing Codex counters, Studio looks for a unique local `codex exec` match by full prompt and start time. See [data sources and price calculations](docs/guide.ru.md#время-токены-и-цена-ревью).
- API prices are estimates. A range means the input/output split is missing. **≥** marks partial coverage and **—** marks unavailable data. A new round does not prove that code changed between reviews.
- Model lists come from locally installed executors where available. The executors may contact their providers. Studio does not require a separate server.

## Build from source

Use macOS on Apple silicon, Xcode Command Line Tools, and Rust 1.91 or later with Cargo. The CLI compatibility checks use RevMux **0.4.1** and **0.6.0**.

```sh
git clone https://github.com/krajcik/revmux-studio.git
cd revmux-studio
./build-app.sh
open "target/release/RevMux Studio.app"
```

See [Contributing](CONTRIBUTING.md) for tests, a debug build and a separate configuration directory.

## License

[MIT](LICENSE). RevMux Studio is an independent project. [RevMux](https://github.com/umputun/revmux) is maintained separately by its upstream authors.
