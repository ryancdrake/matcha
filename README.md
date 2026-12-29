<p align="center">
  <img src="assets/mascot.svg" alt="matcha mascot" width="120">
</p>

<h1 align="center">matcha</h1>

<p align="center">
  <strong>A local-first, daemon-free memory layer for coding agents.</strong><br>
  One Rust binary · one central db · no accounts · no cloud · no LLM in the write path.
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#whats-in-the-box">What's in the box</a> ·
  <a href="#docs">Docs</a> ·
  <a href="skills/matcha/SKILL.md">Agent skill</a>
</p>

- **Deterministic code navigation.** A tree-sitter index (10 languages) plus a
  pure-Rust Markdown heading walker parses the project into semantic chunks —
  functions, types, methods, sections — each with its signature and doc
  comment. `matcha where`
  merges vector hits with exact-name hits and returns `file:line`, so an agent
  finds the symbol, goes there, and reads the real code — instead of grepping
  for strings and reading back partial matches.
- **Local-first.** A plain local file (`~/.matcha/matcha.db`), central, with
  the project inferred from cwd — or an in-project db a git repo commits and
  shares with every clone. Inspect it with any SQLite tool; `matcha query` is
  the built-in escape hatch.
- **One install.** A single binary at `~/.matcha/bin/matcha`, plus a skill
  (`skills/matcha/SKILL.md`), never-block hooks, and thin harness adapters.
  `make install && matcha init && matcha doctor`.
- **Evidence-bearing.** Findings are facts with evidence JSON, a status
  (active / superseded / verified) and a `superseded_by` chain — not prose
  pages. Recall excludes superseded rows; history is preserved.
- **Pluggable vectorization.** Default: an embedded all-MiniLM-L6-v2 model
  (384-dim, in-process, no network). Or any OpenAI-compatible
  `/v1/embeddings` endpoint (llama.cpp, Ollama, vLLM, OpenAI…), any dim. Or
  no vectors at all (LIKE fallback). The db stamps its vectors' identity; an
  **embedding sidecar** keeps every provider's vectors so switching is a
  guarded, often zero-recompute migration.
- **No LLM synthesis.** Injection and retention are mechanical: ambient
  recall (`matcha ctx`), deterministic curated pages (`matcha page`), and
  verbatim turn retention deduped by content hash. Nothing summarizes your
  sessions without you asking.
- **Harness-neutral.** Every agent integration is a thin adapter over one
  stdin-JSON hook contract or the same CLI. No harness is preferred or
  required; Claude Code, Codex, OpenCode, Hermes and Omarchy all work.

## Why matcha

Memory layers for coding agents usually mean a server, a per-turn LLM
reflection loop, and synthesized pages you can't audit. matcha ships the
same pillars — curated context, project memory, cross-project lessons, and
deterministic code navigation — without the machinery: a store you own, every
row inspectable, every injection traceable to a command. Migrating from a
server-based memory layer? `matcha import hindsight` carries your existing
bank over (see [docs/import.md](docs/import.md)).

## Architecture

```mermaid
flowchart TB
    subgraph harnesses [agent harnesses — adapters]
        oc[OpenCode plugin]
        hm[Hermes memory provider]
        hk[hook scripts<br/>stdin-JSON, never-block]
        mcp[MCP server<br/>matcha mcp]
    end

    subgraph binary [matcha]
        cli[CLI dispatch]
        store[store layer<br/>entries · memories · findings<br/>tasks · skills · chunks]
        side[(row_vecs sidecar<br/>per-provider vectors)]
        emb[embedding segment<br/>bundled · http · none]
        ts[code + markdown index<br/>tree-sitter 10 lang · md walker]
    end

    db[(~/.matcha/matcha.db<br/>or <repo>/.matcha/memory.db<br/>turso, WAL, F8_BLOB)]

    oc --> cli
    hm --> cli
    hk --> cli
    mcp --> cli
    cli --> store
    cli --> ts
    store --> db
    store --> side
    emb --> side
    ts --> emb
```

Harnesses are adapters over the binary. Every adapter speaks the same hook
contract (`{hook_event_name, session_id, cwd, extra}`) or calls the same CLI.
No harness is preferred or required.

### The embedding segment

```mermaid
flowchart LR
    text[text] --> dispatch{provider}
    dispatch -->|bundled| fast[fastembed<br/>all-MiniLM-L6-v2, 384-d]
    dispatch -->|http| api[any OpenAI-compatible<br/>/v1/embeddings, any dim]
    dispatch -->|none| like[no vectors<br/>LIKE fallback]
    fast --> main[(main tables<br/>active binding only)]
    api --> main
    fast -.record.-> side[(row_vecs sidecar<br/>entity, row, provider,<br/>model, dim, embedding)]
    api -.record.-> side
    side -->|re-embed --mode promote| main
```

Vectors from different models/dims are incomparable, so the db stamps what it
holds (`meta`: provider/model/dim) and a contradicting config is a hard
error. The sidecar remembers every provider's vectors, so switching back
promotes them without recomputing (`matcha re-embed --mode promote`).

### Data flow: prompt → context

```mermaid
sequenceDiagram
    participant A as agent harness
    participant H as hook / plugin
    participant M as matcha
    participant D as db

    A->>H: user prompt
    H->>M: matcha ctx --hook (stdin JSON)
    M->>D: vector search (memories, entries, findings)
    D-->>M: ranked rows
    M-->>H: hookSpecificOutput.additionalContext
    H-->>A: injected context (verify-before-relying)
    Note over A,M: ... turn completes ...
    A->>H: turn end (last exchange text)
    H->>M: matcha turn-end (stdin JSON)
    M->>D: store entry (content-hash dedup) + sidecar record
```

### Code navigation: the code index

`matcha where` is the deterministic path to code. The index parses code with
tree-sitter (10 languages) and Markdown with a pure-Rust heading walker into
semantic chunks — functions, types, methods, markdown sections — each
carrying its signature and doc comment. A query merges vector hits with
exact-name hits (RRF) and returns `file:line`, so an agent jumps straight to
the definition.

It's the replacement for grep-for-strings: instead of reading back partial
matches and reasoning over them, an agent looks up the symbol it needs and
goes directly there.

The index stays fresh on its own — you never have to think about reindexing:

| When | How |
|---|---|
| Session start (verified, un-indexed project) | detached background `matcha index` seed |
| Every edit / write (Edit, Write tools) | `matcha index --file <touched>`, hash-gated |
| Turn end | reconcile the git changed-set (`git status --porcelain`), or an mtime-gated walk when there is no git |
| On demand | `matcha index --root <dir>` (full) or `matcha index --changed` (changed-set only) |

Every path is hash-gated and per-project, so unchanged files cost a hash
check, not a reparse, and one project's index never touches another's rows.
`MATCHA_ROOT` pins the project regardless of cwd; the index guard refuses
roots with no git repository, so a stray `matcha index` cannot sweep your
home directory into the db.

## What's in the box

| Piece | What it does |
|---|---|
| `matcha store/search` | project context entries (plan/decision/message/code/reference) |
| `matcha remember/recall` | cross-project memories with retrieval signals |
| `matcha finding …` | evidence-bearing facts with supersede chains |
| `matcha skill …` | versioned skill registry; `render` writes a SKILL.md |
| `matcha agent …` | agent registry (persona/evaluator); `render` writes a harness artifact |
| `matcha eval …` | evaluation loop — record intent and verdict, never run a model |
| `matcha task …` | work-item log per project, with agent-status attribution |
| `matcha status` | agent-status: what every agent has in flight |
| `matcha index/where` | tree-sitter code index; deterministic symbol → `file:line` navigation (no grep) |
| `matcha ctx` | ambient recall, hook-shaped output |
| `matcha page` | deterministic curated markdown (findings + tasks + entries) |
| `matcha session-start` | ground a fresh session (tasks + recent entries) |
| `matcha turn-end` | mechanical turn retention (never-block) |
| `matcha import hindsight` | carry a Hindsight bank over |
| `matcha capsule export/import` | a project's memory state as one portable JSON file |
| `matcha mcp` | MCP stdio server — the skill catalog as tools + resources |
| `matcha doctor` | self-check: binary, config, db, binding, provider, hooks, harnesses |
| `matcha init` | create the db (central `~/.matcha/matcha.db`, or in-project when the repo opts in) |
| `matcha backfill/re-embed/gc/forget/reset/query` | ops + escape hatch |

## Skills

matcha ships **one skill** — `skills/matcha/SKILL.md` — the binary's own
usage guide for agents: when to store, when to recall, which command for
which job, the embedding-provider story, and the isolation model. It is the
single source of truth for how an agent drives matcha, and it is deliberately
small so it costs minimal context.

A skill is just a `SKILL.md` with YAML frontmatter; every agent runtime reads
skills from a directory. matcha's skill is symlinked into each runtime from
the repo, so an update is live everywhere with no copy drift:

```sh
REPO=/path/to/matcha
ln -s "$REPO/skills/matcha" ~/.claude/skills/matcha           # Claude Code
ln -s "$REPO/skills/matcha" ~/.codex/skills/matcha            # Codex
ln -s "$REPO/skills/matcha" ~/.config/opencode/skills/matcha  # OpenCode
ln -s "$REPO/skills/matcha" ~/.hermes/skills/matcha           # Hermes
```

Omarchy's agents read those same four directories, so the links above cover
Omarchy too. Full matrix: [docs/install.md](docs/install.md).

Beyond the single shipped skill, matcha is a **skill registry**: `matcha skill
add/list/history/update/supersede/render` stores versioned skills (UUIDv7
log, same status/supersede discipline as findings), and `matcha skill render`
writes a deterministic `SKILL.md` for any of them. `matcha mcp` then exposes
the whole catalog over MCP — so a huge skill set costs minimal context: the
agent lists and loads on demand instead of carrying every skill in its prompt
(see [docs/mcp.md](docs/mcp.md)).

## Hooks

Five never-block shell scripts serve every harness with a command-hook
lifecycle event (Claude Code, Codex, and anything else speaking the same
stdin-JSON contract): session-start grounding, prompt recall, post-edit
reindex, plan capture, and turn-end retention. Registration is a paste of
`hooks/hooks.json` into your harness's settings — always your deliberate
step, never automatic. The contract, each script, and how each harness
implements hooks: [docs/hooks.md](docs/hooks.md).

## Storage

matcha resolves its db in order: `$MATCHA_PROJECT_DB` (explicit) →
**in-project** (`<git-root>/.matcha/memory.db`, when the repo has a `.matcha/`
dir — a repo that commits it shares memories with every clone through git) →
`$MATCHA_DB` (explicit central override) → **central**
(`~/.matcha/matcha.db`, the default). Capsules (`matcha capsule
export/import`) move a project's whole memory state as one portable JSON
file. See [docs/install.md](docs/install.md) and
[docs/encapsulation.md](docs/encapsulation.md).

**Worktrees** resolve to the owning repo's project name — a linked worktree
(`.git` file) is the same project as its main checkout, so tasks, findings
and entries accumulate under one identity no matter which checkout you run
from. The in-project db, though, is checkout-local: a committed
`.matcha/memory.db` exists in every worktree and each writes its own copy,
merging through git like any tracked file; an *uncommitted* `.matcha/` stays
in the checkout that has it, and a worktree (which only sees committed
content) falls back to central — a split you probably don't want. For
worktree-heavy repos: central storage everywhere (no `.matcha/`), or one
committed db accepted as per-checkout copies with git merges.

## Install

**Prebuilt binaries** (no Rust toolchain needed — Linux x86_64/aarch64 and
Apple silicon macOS):

```sh
curl --proto '=https' --tlsv1.2 -LsSf https://github.com/ryancdrake/matcha/releases/latest/download/matcha-installer.sh | sh
matcha init      # create db, stamp binding, write ~/.matcha/config.toml
matcha doctor    # self-check everything
```

Prebuilt Linux binaries need glibc 2.39+ (Ubuntu 24.04+, Debian 13+,
Fedora 39+): the embedding stack links ONNX Runtime, whose prebuilt
distribution is built against that baseline. Older Linux and Intel macOS
aren't prebuilt — building from source works, but you point matcha's
embedding stack at your own ONNX Runtime (`fastembed/ort-load-dynamic` +
`ORT_LIB_PATH`); Intel macOS has no prebuilt ONNX Runtime to point at.

**Or build from source** (requires `git`, `make`, a Rust toolchain via
[rustup](https://rustup.rs), and `jq` for the hooks):

```sh
git clone https://github.com/ryancdrake/matcha && cd matcha
make install     # binary → ~/.matcha/bin/matcha, hooks → ~/.matcha/hooks/
~/.matcha/bin/matcha init
~/.matcha/bin/matcha doctor
```

Either way, register your agent harness (deliberate, never automatic):
`make harness claude|codex|opencode|hermes` — see
[docs/install.md](docs/install.md).

The first vectorization downloads an ~87 MB embedding model
(all-MiniLM-L6-v2) to `~/.matcha/models/`; everything after that runs fully
offline. To avoid even that, point matcha at an OpenAI-compatible embeddings
endpoint instead (see below) or set `provider = "none"` for LIKE-only recall.

## Embedding providers

`~/.matcha/config.toml` `[embed]` (or `MATCHA_EMBED_*` env):

- `provider = "bundled"` (default) — all-MiniLM-L6-v2, in-process, no network.
- `provider = "http"` — any OpenAI-compatible endpoint; set `url`, `model`,
  optional `dim` (0 = probe), `key_env`.
- `provider = "none"` — no vectors; LIKE fallback everywhere.

Switching providers on an existing db: `matcha re-embed --yes` (promote mode
reuses sidecar vectors when the new provider's space already exists; rebuild
recomputes everything). A failed migration never re-stamps the binding.

## Layout

```
schema/            SQL DDL (schema.sql, wipe.sql) — git-tracked, versioned
src/               the binary (db, embed, sidecar, import, store, index, CLI)
hooks/             never-block shell hooks + hooks.json (contract: docs/hooks.md)
assets/            README mascot (assets/mascot.svg) + spare face variants
plugins/opencode/  OpenCode plugin (recall, grounding, retention, tools)
plugins/hermes/    Hermes plugins (memory provider)
skills/matcha/     the agent-facing usage skill (symlinked into each runtime)
scripts/           harness.sh — idempotent per-harness registration
docs/              install, hooks, mcp, agents, schema, ERD, import, encapsulation
tests/             hermetic unit tests (temp dbs, pinned providers, no network)
```

## Concurrency model

Short-lived CLI invocations against a WAL-mode db, several processes at once.
Turso takes an exclusive per-PROCESS file lock at open, so `open` retries with
shared jittered backoff, and `experimental_multiprocess_wal` turns that lock off
entirely — a measured 30-process race went from losing 16 rows to losing none.
SQL-level contention uses a 1.5 s busy timeout.

MVCC was evaluated and rejected: it resolves conflicts at COMMIT, while this
db's contention happens at open, so it never gets a chance to help (measured:
MVCC lost *more* rows than WAL). `MATCHA_NO_MULTIPROCESS_WAL=1` restores
single-process behaviour. Plain SQLite tools can read the files.

## Docs

- [docs/install.md](docs/install.md) — install matrix + per-harness registration + skill symlinks
- [docs/hooks.md](docs/hooks.md) — the hook contract + how each harness implements hooks
- [docs/mcp.md](docs/mcp.md) — the MCP server (skill catalog + agent registry over the protocol)
- [docs/agents.md](docs/agents.md) — the agents registry: persona vs evaluator, render targets, eval loop
- [docs/import.md](docs/import.md) — the import framework (carrying memories from other stores)
- [docs/hindsight-import.md](docs/hindsight-import.md) — the Hindsight source implementation
- [docs/encapsulation.md](docs/encapsulation.md) — memory capsules + restriction-model survey
- [docs/schema.md](docs/schema.md) — every table, every column
- [docs/erd.md](docs/erd.md) — entity-relationship diagram

## License

MIT — see [LICENSE](LICENSE).
