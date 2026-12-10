# Hindsight import

The Hindsight source implementation for the [import framework](import.md).
Goal: let a user carry their existing Hindsight memories into matcha so their
context stays largely intact during the switch — the adoption story for the
"Hindsight alternative" pitch: *bring your memories with you*.

**Status: implemented.** `matcha import hindsight` (src/import/hindsight.rs).
The framework contract every source follows (text migrates / vectors do not,
idempotent by ref, no synthesis, binding guard) is documented in
[import.md](import.md); this page is the Hindsight-specific mapping.

## Mapping

Hindsight's REST API (v1.2.x, `/v1/default/banks/<bank>/...`) is the source of
truth — a stable contract, not a db file scrape.

| Hindsight | endpoint | matcha | notes |
|---|---|---|---|
| observations | `GET /memories/list` (paginated) | `memories` | category mapped from `knowledge:*` tags, falling back to `fact_type`; `project` = bank name |
| pages | `GET /pages/tree` + `GET /pages/<id>` | `entries` (kind=reference, tags `page,migrated`) | deterministic content (`# name\n\nbody`), no synthesis |

Observations that are really *evidence-bearing facts* could map to `findings`,
but Hindsight's observation shape (text + tags + proof_count) does not carry a
distinct evidence object, so they map to memories. Pages carry their own
provenance in Hindsight and map cleanly to reference entries.

## Vectors are NOT migrated

Per the framework contract ([import.md](import.md)): Hindsight uses different
embedding models — its vectors are incomparable with matcha's. Imported rows
are embedded by **whatever provider is active** (bundled/http/none) through
the normal write path, and recorded in the sidecar. A Hindsight db's vectors
are never read.

## Idempotence + dedup

Per the framework contract: each imported row records its source object in
`memories.source` / `entries.metadata`:

```json
{"source": "hindsight", "bank": "<bank>", "ref_id": "<hindsight id>"}
```

Re-running the import skips every row whose `ref_id` is already present —
a no-op for already-imported rows, safe to re-run after adding new memories
in Hindsight.

## CLI

```sh
matcha import hindsight [--bank <name>] [--url <base>] [--token <t>] \
                        [--dry-run] [--limit N] [--no-pages]
```

- `--bank`: which Hindsight bank to import. Default: `$HINDSIGHT_BANK`, else
  the `bankId` in `~/.hindsight/coding-agent.json`, else `default`.
- `--url`: Hindsight API base. Default: `$HINDSIGHT_API_URL`, else
  `http://127.0.0.1:8888`.
- `--token`: bearer token (local servers usually need none). Default:
  `$HINDSIGHT_API_TOKEN`.
- `--dry-run`: print what would be imported, write nothing.
- `--limit N`: cap observations imported (pages are not capped).
- `--no-pages`: skip pages, import observations only.

The destination db is opened through the normal bound path, so the embedding
binding guard applies: import into a db whose stamp contradicts the active
config is a hard error (pick a provider first, or `matcha re-embed`).