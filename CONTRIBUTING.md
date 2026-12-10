# `matcha` — a local, personal, daemon-free agent memory layer

## Build

Rust binary. `cargo build --release` → `target/release/matcha`.

## Test

```
make test        # the Rust suite (hermetic: temp dbs, no network)
make test-js     # the OpenCode plugin's tests
```

Two properties the suite is built around, both learned the hard way:

- **A test must be able to fail.** Several have existed that asserted against a
  copy of the production logic, or checked a property that held no matter what
  the code did. When you add a guard, sabotage what it protects and confirm it
  fails — and confirm the sabotage changed something observable first. A stale
  `target/release` build will make a good test look vacuous.
- **Tests that drive the CLI must `drop(conn)` first**, and a test that exercises
  concurrent writers must spawn real processes. Every single-connection test
  leaves turso's per-PROCESS file lock untested.

Integration tests use `matcha::`, not `crate::`.

## Install

`make install` builds the release binary and installs it to
`~/.matcha/bin/matcha`, plus the hook scripts to `~/.matcha/hooks/`.
Nothing is auto-registered with any harness — registration (hook settings,
plugin config, skill symlink) is a deliberate per-user step. See README.md
for the full install matrix.

## Concurrency

Several short-lived CLI processes may write one WAL-mode db. Turso's exclusive
per-PROCESS file lock is disabled at open (`experimental_multiprocess_wal`) and
contended opens and writes retry with shared jittered backoff. `MATCHA_NO_MULTIPROCESS_WAL=1`
restores single-process behaviour.

MVCC was evaluated and rejected on measurement, not taste: it resolves conflicts
at COMMIT, while this db's contention happens at open, so it never gets to help.

Turso's experimental multiprocess WAL keeps a `-tshm` coordination file beside
the db. A corrupt one is detected before turso opens it (a bad file can make
turso panic rather than error). matcha discards it and rebuilds when the `-wal`
is empty, and **refuses to open** when the `-wal` still holds uncheckpointed
bytes — turso truncates the wal it cannot coordinate, which would discard those
writes. `main` additionally wraps the runtime in `catch_unwind`: matcha is called
by hooks and agents, so a panic must surface as exit 1 with one line, not a
backtrace.

## Docs

`docs/` is the reference; `skills/matcha/SKILL.md` is what agents read. They
overlap, and `tests/docs_drift_unit.rs` exists because they drifted silently —
it compares `docs/schema.md` against a real db and `docs/mcp.md` against the
real `tools/list`, both read from the binary rather than from the source.

If you change the schema, the MCP surface, or a render path, run `make test`.

## Hooks

never-block. Stdin-JSON contract, silent on every failure path. See
[hooks/hooks.md](hooks/hooks.md) for the short version and
[docs/hooks.md](docs/hooks.md) for the full per-harness contract.

## Open-source

MIT (see [LICENSE](LICENSE)). This repo's audience is personal-use +
opensource community. No cloud, no accounts.