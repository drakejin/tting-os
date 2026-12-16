# tting-os

tting-os is a local-first AI work desktop app for **Windows, macOS and Linux**.
It runs tasks, chats, delegated runs, memory and a knowledge graph on your own computer, and adds:

- **Marketplace** — agents, skills and workflows served by the tting service (`api.tting.ai`), installed locally or run in tting.
- **Plugins** — tting-os-only plugins, installed **only** from signed GitHub releases of [`VMS-Holdings/tting-os-plugin`](https://github.com/VMS-Holdings/tting-os-plugin).
- **OAuth-first connections** — third-party MCP servers are connected with OAuth 2.1 (CIMD / DCR / PKCE / resource indicators) wherever the provider allows it.
- **7 UI languages** — English, 日本語, 简体中文, 한국어, Español, Français, Português (Brasil).

> Status: early development. The foundation (settings, secret store, 7 languages, desktop shell, CI on three OSes,
> automatic releases) is in place; tasks, chats and runs come next. Builds are unsigned previews.

## Develop

Requirements: Rust (stable), Node.js 22, pnpm 10. On Linux, the Tauri system packages listed in `.github/workflows/ci.yml`.

```bash
cd apps
pnpm install
pnpm desktop            # runs the app (servers are started by the desktop app)
cargo test --workspace  # Rust tests
pnpm i18n:check         # every UI string must exist in all 7 languages
```

Use `TTING_HOME=/some/empty/folder` to run against a throwaway data folder instead of `~/.tting`.

## Moving data

Backups, restores, moves to another computer and imports from other tools go through the app server's data MCP,
`http://127.0.0.1:7990/mcp/data` (chat and Run sessions do not get it). Both servers keep running during a transfer.

- `get_data_schema` — every transferable table of `app.sqlite` and `memory.sqlite`, read from the open files: primary key,
  natural key, import order, row count, change column, JSON Schema of the columns and foreign keys, plus the data
  folder's fixed `instance` id. Derived indexes, caches, marketplace runs, OAuth registrations and per-folder state are
  listed as excluded, with the reason.
- `export_rows` — one page of a table in primary key order (`after` cursor, `limit` up to 500, `since` for changed rows).
- `import_rows` — up to 500 rows of one table in one transaction (`insert` or `upsert`, `dry_run`), matched by natural
  key. Rows keep the SQLite storage shape; only row numbers (`INTEGER PRIMARY KEY`) are given anew. The app's own side
  records are written (search index changes, screen updates, `runtime/judgments.jsonl`) and nothing is started: queued
  outputs come in held and live Runs stopped, listed in `adjusted`.

`claude mcp add --transport http tting-os-data http://127.0.0.1:7990/mcp/data` adds it to an agent; the tool
descriptions are in `apps/skills/app-sessions/data-mcp-tools/SKILL.md`. Attachment contents (`data/files`), Note pages,
the vault, settings and secrets are not rows: copy or reconnect them separately.

## Releases

Releases (`app-v0.1.<N>`) are currently built locally on an Apple Silicon Mac with `bash apps/scripts/release.sh`
and published for macOS (Apple Silicon) only. Windows and Linux builds are paused. Versions are never bumped by hand.

## Design

The design documents are maintained in the VMS-Holdings internal workspace and are not published in this repository.

## Secrets policy

No credential of any kind belongs in this repository. Every setting is configured from the in-app **Settings** screen;
secret values are stored only in the secret store (an encrypted file on macOS, Windows Credential Manager, Linux Secret Service).
Every push is scanned with gitleaks (`.github/workflows/secret-scan.yml`). Please enable GitHub secret scanning push protection on forks as well.

If you find a leaked secret, do not open a public issue — contact the maintainers privately.
