# matcha hooks — the contract and every harness

matcha's hooks are **shell scripts that read a harness's JSON payload on
stdin and never block a turn**. One set of scripts serves every harness that
exposes a command-hook lifecycle event, because they all speak the same
contract. This page is the survey: the contract, the scripts, and how each
harness implements hooks.

## The contract

Every matcha hook:

1. Reads one JSON object on stdin (the harness's event payload).
2. Calls the `matcha` binary (resolution: `$MATCHA` → `~/.matcha/bin/matcha`
   → `PATH`).
3. Exits `0` on every path — binary missing, no db, malformed payload,
   embedding unavailable. A hook failure must never interrupt or delay a
   session.
4. Emits nothing on success except where the harness expects context
   (`hookSpecificOutput.additionalContext` for injection hooks).

The shared payload fields (Claude Code and Codex both send these):

```json
{ "hook_event_name": "...", "session_id": "...", "cwd": "...", "extra": { } }
```

`extra` may carry `{ text, role }` — the finished turn's content, sent by
adapters that can read it (OpenCode plugin, Hermes provider). matcha's
`turn-end` retains it as a deduped project entry when present and above the
signal floor; harnesses that only fire the event send no text and retain
nothing.

## The scripts

| script | event | what it does |
|---|---|---|
| `session-start.sh` | `SessionStart` | Grounds a fresh session: injects in-progress tasks + recent entries as `additionalContext`. Static queries only (no embedding), so it works with the model unavailable. Also self-seeds the code index in the background when the project is verified and un-indexed (opt out: `MATCHA_NO_SELFSEED=1`). Delegates entirely to `matcha session-start --hook` — no logic duplicated in the script. |
| `prompt-recall.sh` | `UserPromptSubmit` | Ambient recall: `matcha ctx --hook` on the prompt, injecting high-confidence matches (cosine ≤ 0.8). Skips trivial prompts (<25 chars, slash commands). |
| `post-edit-index.sh` | `PostToolUse` (`Edit\|Write`, async) | Keeps the code index fresh: `matcha index --file <touched>`. Hash-gated, so a no-op edit is ~free. Exits immediately for file types the index does not cover. |
| `plan-approved.sh` | `PostToolUse` (`ExitPlanMode`, async) | Stores the approved plan as a `kind=plan` entry — the highest-signal artifact a session produces. Plan text from the payload, else the newest plan file (<10 min old). |
| `turn-end.sh` | `Stop` (async) | Mechanical retention: hands the payload to `matcha turn-end`, which stores the finished exchange as a deduped entry when the harness supplied text. Also **reconciles the code index** against the git changed-set (`git status --porcelain`) — or an mtime-gated walk when there is no git — so renames, moves, and external edits are picked up even though the per-edit hook only sees `Edit`/`Write` tool calls. |

Registration artifact: [`hooks/hooks.json`](../hooks/hooks.json) — all five
hooks, paste into your harness's hook settings. Installed to
`~/.matcha/hooks/` by `make install`. **Registration is always the user's
deliberate step; matcha never auto-registers.**

## How each harness implements hooks

### Claude Code

Hooks live in `~/.claude/settings.json` (or managed settings when the org
policy sets `allowManagedHooksOnly`). Events: `SessionStart`,
`UserPromptSubmit`, `PostToolUse` (with matchers like `Edit|Write`,
`ExitPlanMode`), `Stop`. Handlers are `{type: "command", command, timeout,
async, statusMessage}`. matcha's `hooks.json` is this shape verbatim — paste
it in, point `command` at `~/.matcha/hooks/*.sh`.

Claude Code sends `tool_input.file_path` on edits (matcha's
`post-edit-index.sh` reads it) and fires `Stop` at turn end. It does not put
the finished turn text in the payload, so `turn-end.sh` retains nothing under
Claude Code — retention there is the plugin's job, or the agent calling
`matcha store` deliberately.

### Codex

Codex uses the **same `hooks.json` shape** as Claude Code (verified against
the Codex hooks reference): `~/.codex/hooks.json` at user scope,
`.codex/hooks.json` at project scope, or inline `[hooks]` tables in
`config.toml`. Same events (`SessionStart`, `UserPromptSubmit`,
`PostToolUse`, `Stop`, plus `SubagentStart`/`SubagentStop`), same
`{type: "command"}` handlers, same stdin payload, same `async`/`timeout`/
`statusMessage` fields. matcha's scripts work unchanged — the one adaptation
is the edit-file field: Codex reports `tool_input.command` for `apply_patch`
rather than `file_path`, so `post-edit-index.sh` falls back to scanning the
command for file arguments (or is skipped; the index rebuilds on `matcha
index`).

Codex requires hooks to be **reviewed and trusted** before they run (`/hooks`
in the CLI); trust is recorded against the hook's hash, so editing a script
re-prompts. This is a feature, not a friction: matcha never self-registers.

### OpenCode

OpenCode has no shell-hook layer; it has a **plugin API** (v2). matcha ships
`plugins/opencode/opencode.mjs`, which wires the same five behaviors through
the plugin events instead of shell scripts:

| matcha behavior | OpenCode event |
|---|---|
| session-start grounding | first `prompt` of a session → `matcha session-start --hook` |
| ambient recall | `ctx.session.hook("prompt")` → `matcha ctx --hook` |
| post-edit reindex | `file.edited` → `matcha index --file` |
| turn-end retention | `session.idle` / `session.execution.*` → `matcha turn-end` |
| compaction reset | `session.compaction.ended` |

The plugin also registers four agent tools (`matcha_recall`,
`matcha_findings`, `matcha_where`, `matcha_store`) via `ctx.tool.transform`.
It delegates entirely to the binary and never blocks a turn.

#### The transcript-shape contract

Retention only works if an adapter can read the finished exchange and put it in
`extra.text`. That read is a **contract with the host**, and a wrong assumption
there fails silently: `never-block` is correct, but it also makes "the adapter
is dead" indistinguishable from "the machine was quiet."

`ctx.session.context()` returns flat records — there is no `.info` wrapper and
no `.parts` array:

```json
{ "type": "user",      "text": "..." }
{ "type": "assistant", "content": [{ "type": "reasoning", "text": "..." },
                                   { "type": "text",      "text": "..." }] }
{ "type": "idle",      "outcome": "succeeded" }
```

Role is `type`; assistant text lives in `content[]`; reasoning and tool parts
are noise and are skipped. Hermes is different again: its `messages` are
OpenAI-style, where `content` is usually a string but is also a **list of
content blocks** (multimodal turns, tool results, runtime notices), so a bare
string check drops those turns.

Two rules follow, both learned the hard way:

1. **Verify the shape against a live call before writing the reader.** Do not
   infer it from a neighboring API or an older version.
2. **Test the adapter's shaping, not just the binary's retention.**
   `tests/hook_unit.rs` feeds a synthetic `{extra:{text}}` payload and stays
   green no matter what the adapter produces.
   `plugins/opencode/opencode.test.mjs` (`make test-js`) exercises the real
   shape, so a host change breaks a test instead of silently emptying the db.

When retention does die, `matcha doctor` says so: it counts retained
`kind='message'` entries and warns when a db has seen sessions but captured
nothing.

### Hermes

Hermes has a **memory-provider plugin** contract, not a hook layer. matcha
ships `plugins/hermes/memory/` implementing `MemoryProvider`
(`prefetch`, `sync_turn`, `on_pre_compress`, `on_session_switch`,
`on_session_end`, plus tools). It is activated by `memory.provider: matcha`
in `~/.hermes/config.yaml`. The provider feeds the same `matcha turn-end`
retention path (it can read the finished exchange, so retention works here).

### Omarchy

Omarchy is a desktop environment, not an agent harness — it has no hook
layer for agents. It surfaces matcha through the **skill** (`skills/matcha/`
symlinked into the runtime skill directories Omarchy's agents read) and the
binary on `PATH`. No hook registration applies.

## Why hooks rather than instructions

Agents underuse voluntary memory for three observed reasons: a speculative
lookup loses to visible progress; a sparsely-populated db returns little,
which discourages future lookups; and capture moments (a plan approved, a
decision made) pass with no prompt to act. Skill instructions mitigate this;
hooks remove the dependence on per-session compliance entirely — retrieval
and capture happen at defined lifecycle moments regardless.

## Verification

Each script can be tested by piping a synthetic payload, with no harness:

```sh
echo '{"prompt":"why did we pick LIKE over FTS?"}' | hooks/prompt-recall.sh
printf '%s' '{"tool_input":{"file_path":"/path/to/edited.rs"}}' | hooks/post-edit-index.sh
echo '{}' | hooks/session-start.sh
printf '%s' '{"tool_input":{"plan":"# My plan\n1. step"}}' | hooks/plan-approved.sh
echo '{"session_id":"s1","cwd":"/tmp","extra":{"text":"a finished turn worth keeping"}}' | hooks/turn-end.sh
```

Pipe tests establish script correctness only — not that the harness executes
them. To verify harness execution, add a sentinel (`echo fired >>
/tmp/matcha-hook-check.txt`) to a script, trigger the event, and check for
the sentinel.
