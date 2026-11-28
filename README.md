# opencode-ops

**OpenCode upkeep from the outside** — because the binary should not have to
know about its own WAL, logs and token bill.

Two failures this fixes, both measured on a real 24/7 install:

1. **The WAL ate the event loop.** Two OpenCode servers share `opencode.db`;
   the WAL was never truncated and grew to **318 MB**. A checkpoint of that size
   stalled the Bun event loop long enough that the TUI reported
   `Event stream stalled` and killed the service.
2. **The prompt floor.** A fresh session paid **49 089 tokens** before the first
   word was typed — skills catalog, `AGENTS.md`, MCP catalog, base prompt. On
   every request. After trimming it was **19 046 (−61 %)**.

| Tool | What it does |
|---|---|
| `oc-maint` | Rust. `status`, `db`, `logs`, `dcp`, `protect`, `warm`, `vacuum`, `all` |
| `oc-floor` | Measures the prompt floor of a fresh session |
| `oc-guard` | Weekly watchdog: warns when the floor grows past a limit |
| `oc-skill-trim` | Caps skill descriptions so the catalog stops bloating the prompt |

## oc-maint

```
oc-maint status    DB / WAL / log sizes, free pages, session count, DCP state files
oc-maint db        online WAL checkpoint (TRUNCATE when > 64 MB) + PRAGMA optimize
oc-maint logs      rotate opencode.log when > 20 MB (keeps .1.gz, .2.gz, copytruncate)
oc-maint dcp       delete plugin state files of sessions that no longer exist
oc-maint protect   move running OpenCode processes into no-swap scopes (no restart)
oc-maint warm      pre-load the newest sessions (cold 5–18 s -> warm ~30 ms)
oc-maint all       protect + db + logs + dcp + warm  (what the timer runs)
oc-maint vacuum    OFFLINE: stop service, checkpoint + VACUUM, start service
```

Design notes:

- `db` uses a 250 ms busy timeout so the live servers never wait on maintenance.
- `logs` uses copytruncate because OpenCode keeps an append-mode fd; renaming the
  file would leave the process writing into the old inode.
- `protect` starts a transient systemd scope per process with
  `MemorySwapMax=0` and `CPUWeight=800`. Swapped-out pages were the other source
  of multi-second stalls. It skips the system-level engine (it cannot be moved
  by the user) and `--stdio` children.
- `vacuum` stops the service, checkpoints, `VACUUM`s, runs `quick_check`, and
  always starts the service again — even when the vacuum failed.
- `warm` reads `~/.local/state/opencode/service.json` (Basic auth), lists the
  newest sessions and reads them sequentially, low priority.

## oc-floor / oc-guard / oc-skill-trim

```bash
oc-floor                       # uses the configured model
oc-floor opencode-go/beam-free # explicit model
oc-guard                       # measure + log + warn
oc-guard --quiet               # for the timer
oc-skill-trim --dry-run --list # see what would be cut
oc-skill-trim --max-chars 110  # enforce a cap
```

`oc-skill-trim` rewrites only single-line `description:` values in `SKILL.md`
frontmatter, cuts at a word boundary and is idempotent. It skips folded/quoted
block scalars.

## Install

```bash
git clone https://github.com/Enigmancrack/opencode-ops
cd opencode-ops
./install.sh
```

The installer builds `oc-maint`, installs all four tools into
`~/.local/bin`, copies the user units and starts the timers.

Manual:

```bash
cargo build --release
install -m 0755 target/release/oc-maint ~/.local/bin/
systemctl --user enable --now oc-maint.timer oc-guard.timer
```

## Configuration

| Variable | Default | Meaning |
|---|---|---|
| `OC_DATA_DIR` | `$XDG_DATA_HOME/opencode` | OpenCode data dir |
| `OC_BIN` | `~/.opencode/bin/opencode` | OpenCode binary for `vacuum` |
| `OC_FLOOR_MODEL` | OpenCode's default | model used by `oc-floor` |
| `OC_GUARD_LIMIT` | `25000` | token floor that triggers a warning |
| `OC_FLOOR_BIN` | `~/.local/bin/oc-floor` | binary used by `oc-guard` |

## Compatibility

Written against **OpenCode 2.x** (`session_v2` table, `opencode.db`,
`~/.local/state/opencode/service.json`). If a future version renames the table or
moves the service file, `status`/`warm` will report the error instead of
guessing. `protect` needs a systemd user session and cgroup v2.

## Licence

MIT.
