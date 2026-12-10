# Import — carrying memories from other stores

Import is matcha's adoption story: *bring your memories with you*. A user
switching to matcha from another memory layer runs one command and their
existing context comes with them.

Import is deliberately **not** core-store code. It is a set of one-shot,
source-specific adapters behind a shared dispatch, so the store never learns
where data came from and adding a source is a new file, never a change to the
store.

```
src/import/
  mod.rs          — dispatch (matcha import <source>)
  hindsight.rs    — the Hindsight source (REST API)
  <source>.rs     — one file per source; add one + a dispatch arm
```

## The contract every source follows

1. **Text migrates; vectors do not.** Every source's vectors come from a
   different model and are incomparable with matcha's. Imported rows are
   embedded by *whatever provider is active* (bundled/http/none) through the
   normal write path and recorded in the sidecar. A source db's vectors are
   never read. This is the same rule as capsule import.
2. **Idempotent by source ref.** Each imported row records its source object
   (`{"source": "<name>", "ref_id": "<id>", …}`) in `memories.source` /
   `entries.metadata`. Re-running the import skips rows whose ref is already
   present — safe to re-run after the source grows.
3. **No synthesis.** Imported content is the source's content, verbatim
   (deterministic rendering only). Import is the one deliberate exception to
   the no-LLM stance: it moves existing data, it does not generate any.
4. **The binding guard applies.** The destination db is opened through the
   normal bound path: importing into a db whose vector stamp contradicts the
   active config is a hard error (pick a provider first, or `matcha re-embed`).

## CLI

```sh
matcha import <source> [source flags]
```

Each source owns its flags (see its doc). `--dry-run` is the universal
escape hatch: print what would be imported, write nothing.

## Sources

| Source | Command | Doc |
|---|---|---|
| Hindsight | `matcha import hindsight` | [hindsight-import.md](hindsight-import.md) |

Adding a source: new file in `src/import/`, one dispatch arm in `mod.rs`, a
row in the table above. The store, the CLI surface, and every harness adapter
are untouched.
