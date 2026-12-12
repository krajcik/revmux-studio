# Security

## Reporting a vulnerability

Please use [GitHub private vulnerability reporting](https://github.com/krajcik/revmux-studio/security/advisories/new). Keep exploit details and sensitive data out of public issues.

Include the Studio version, macOS version, RevMux version, impact and minimal steps to reproduce with synthetic data. Remove credentials, personal paths, project names, source code, prompts and review content.

## Local data

Studio can read review archives, observe open files of your own RevMux processes and write the configuration you choose to edit. To fill in missing Codex counters, it can query the local Codex database in read-only mode and inspect matching usage records. Stored summaries include task names and paths. Configuration backups can contain private instructions.

Open only archives and projects you trust. Review Markdown instructions before using them in a CLI run. Inspect screenshots and logs before sharing them, even if you see redaction markers.

Release archives are ad hoc signed. Check the SHA-256 digest from the [release](https://github.com/krajcik/revmux-studio/releases) before opening a download. You can also build the corresponding tag locally.
