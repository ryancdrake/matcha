# matcha — install matrix

matcha is harness-agnostic: one Rust binary + a central db. Each harness gets
a thin adapter. Nothing auto-registers — every registration is a deliberate
step you take.

## Canonical paths

| What | Where |
|---|---|
| Binary | `~/.matcha/bin/matcha` (override: `$MATCHA`) |
| Db | `~/.matcha/matcha.db` (override: `$MATCHA_DB`, `$MATCHA_PROJECT_DB`) |
| Config | `~/.matcha/config.toml` (override: `$MATCHA_CONFIG`) |
| Model cache | `~/.matcha/models/` (bundled provider only) |
| Hooks | `~/.matcha/hooks/*.sh` |
| Skill | `skills/matcha/SKILL.md` (symlink into each runtime — see below) |

Resolution order for the binary (all adapters agree): `$MATCHA` →
`~/.matcha/bin/matcha` → `matcha` on `PATH`.

## Install

```sh
make install          # build + install binary and hooks to ~/.matcha/
matcha init           # once per machine: create db, stamp binding, write config
matcha doctor         # self-check everything below
```

## The skill: one file, every runtime

matcha ships one skill — `skills/matcha/SKILL.md` — the binary's own usage
guide for agents. Every agent runtime reads skills from a directory; the
canonical source is this repo, and each runtime gets a **symlink** to it (so
an update to the repo is live everywhere, with no copy drift):

```sh
REPO=/path/to/matcha
ln -s "$REPO/skills/matcha" ~/.claude/skills/matcha        # Claude Code
ln -s "$REPO/skills/matcha" ~/.codex/skills/matcha         # Codex
ln -s "$REPO/skills/matcha" ~/.config/opencode/skills/matcha  # OpenCode
ln -s "$REPO/skills/matcha" ~/.hermes/skills/matcha        # Hermes
```

Omarchy's agents read the same `~/.claude/skills`, `~/.codex/skills`,
`~/.hermes/skills` and `~/.config/opencode/skills` directories, so the four
links above cover Omarchy too — no separate registration.

If a runtime prefers a copy over a symlink, copy `SKILL.md` instead; the
symlink is preferred because it stays current.

## Per-harness registration

Every registration below is also automated: `make harness <name>` (or
`./scripts/harness.sh <name>`) performs it idempotently — skill symlink plus
the harness-native integration, with a `.bak-prematcha` backup before any
config edit. `make harness-check` (or `./scripts/harness.sh all --check`)
reports status read-only. The manual steps below are what the script does,
for anyone who'd rather wire it by hand.

### Claude Code (hooks)

Paste `hooks/hooks.json` into your Claude Code `settings.json` (or managed
settings). The scripts live at `~/.matcha/hooks/` and read the harness's
stdin-JSON payload; they never block (every failure path exits 0 silently).
Plus the skill symlink above.

### Codex (hooks + MCP)

Codex uses the **same `hooks.json` shape** as Claude Code. Place
`hooks/hooks.json` at `~/.codex/hooks.json` (user scope) or
`.codex/hooks.json` (project scope), or inline it as `[hooks]` tables in
`~/.codex/config.toml`. Codex requires hooks to be reviewed and trusted
before they run (`/hooks` in the CLI) — trust is recorded against the hook's
hash, so editing a script re-prompts. Plus the skill symlink above, and the
MCP server (`codex mcp add matcha -- ~/.matcha/bin/matcha mcp`) so the skill
catalog is available over the protocol.

### OpenCode (plugin)

Register the plugin directory in `~/.config/opencode/opencode.json`:

```json
{
  "plugin": ["/path/to/matcha/plugins/opencode"]
}
```

The plugin (`plugins/opencode/`) provides:
- ambient recall on each prompt (`matcha ctx --hook` → synthetic injection)
- session-start grounding on a session's first prompt
- turn-end retention (last exchange → deduped project entry)
- post-edit reindex (`file.edited` → `matcha index --file`)
- 4 agent tools: `matcha_recall`, `matcha_findings`, `matcha_where`, `matcha_store`

Set `MATCHA_DIAG=1` for diagnostic logging to stderr. Plus the skill symlink
above (OpenCode reads `~/.config/opencode/skills`).

### Hermes (memory provider)

```sh
ln -s /path/to/matcha/plugins/hermes/memory ~/.hermes/plugins/matcha
```

Then in `~/.hermes/config.yaml`:

```yaml
memory:
  provider: matcha
```

The provider implements the MemoryProvider contract (prefetch, sync_turn,
on_pre_compress, tools: matcha_recall / matcha_findings / matcha_where).
Plus the skill symlink above.

### MCP server (any MCP-capable harness)

`matcha mcp` exposes the skill catalog over the Model Context Protocol —
tools (`skill_list`, `skill_show`, `skill_search`) and resources
(`matcha://skills/<name>`). Register it in your harness's MCP config; see
[docs/mcp.md](mcp.md) for Claude Code, OpenCode, and generic client snippets.
This is the harness-neutral path: one server, every MCP-speaking agent.

## Embedding providers

Default is `bundled` (all-MiniLM-L6-v2, 384-dim, in-process, ~87 MB model
cached under `~/.matcha/models/`). To use an external endpoint, edit
`~/.matcha/config.toml`:

```toml
[embed]
provider = "http"
url = "http://127.0.0.1:8080/v1"     # any OpenAI-compatible server
model = "your-embedding-model"
dim = 0                               # 0 = probe on first use
# key_env = "OPENAI_API_KEY"          # if the endpoint needs auth
```

Or via env: `MATCHA_EMBED_PROVIDER`, `MATCHA_EMBED_URL`, `MATCHA_EMBED_MODEL`,
`MATCHA_EMBED_DIM`, `MATCHA_EMBED_KEY`, `MATCHA_EMBED_KEY_ENV`.

`provider = "none"` disables vectors entirely (LIKE fallback everywhere).

**Switching providers on an existing db is a hard error** until you migrate:
`matcha re-embed --yes` rebuilds every vector under the new provider and
re-stamps the binding. Vectors from different models/dims are incomparable.

## Storage: central, in-project, or explicit

matcha resolves its db in this order:

1. `$MATCHA_PROJECT_DB` — an explicit path (wins over everything).
2. **In-project** — if the cwd's git root has a `.matcha/` directory, the db
   is `<git-root>/.matcha/memory.db`. A repo opts in by committing (or
   creating) that directory; `matcha init` inside it creates the db. This is
   how a git repo **shares memories, context and the code index with every
   clone through git** — no sync server.
3. `$MATCHA_DB` — an explicit central override (demos, tests, scratch).
4. **Central** (default) — `~/.matcha/matcha.db`.

**Worktrees.** A linked worktree carries a `.git` file, not a directory;
matcha resolves it to the owning repo, so project identity is the repo's
name from any checkout. The in-project db is checkout-local, though: a
committed `.matcha/memory.db` exists in every worktree and each writes its
own copy (merging through git like any tracked file), while an uncommitted
`.matcha/` never reaches a worktree at all — that checkout falls back to
central. For worktree-heavy repos, pick central storage (no `.matcha/`) or
accept per-checkout copies with git merges.

The hook contract is stdin JSON `{hook_event_name, session_id, cwd, extra}`.
