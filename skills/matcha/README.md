# matcha — skill directory

This directory is the harness-side skill artifact. The agent should symlink
(or copy) it into its skill directory so the agent learns the shape of
`matcha`. The skill itself is not part of the binary and is never auto-registered.

## `skills/matcha/`

Symlink into `~/.claude/skills/matcha` (or the agent's skill directory). The
skill teaches the agent the commands and the shape of `matcha`. Example symlink:

```bash
ln -s ~/code/github.com/ryancdrake/matcha/skills/matcha ~/.claude/skills/matcha
```

## Skills module (second step, built)

`matcha skill` manages a durable, evidence-bearing skill registry in the
central db — `skills` + `skill_versions` tables. Same discipline as findings:
status (active|superseded|verified), `superseded_by` FK, JSON evidence, and a
UUIDv7 version log. No LLM synthesis.

- `matcha skill add --name <name> --title t --body b --evidence JSON [--status active] <content>` — store a skill (current version 1).
- `matcha skill list [--status s] [--k 20]` — list skills.
- `matcha skill history --id N` — show a skill + its version log + superseded chain.
- `matcha skill update --id N --title t --body b --evidence JSON` — revise a skill (appends a new version, version N+1).
- `matcha skill supersede --id N --superseded-by M [--status verified]` — mark superseded.
- `matcha skill render --name <name> [--out path]` — write a deterministic, LLM-free SKILL.md (`<name>.md` or the `--out` path). The render is the durable skill artifact; it is not the same as the agent-side skill directory.

The skills registry is the durable source of record for a skill; the render
file is the durable SKILL.md that the agent's skill directory consumes. The
`skills/matcha/` symlink is still the agent-side pointer — the two artifacts are
distinct.

## `plugins/hermes/memory/`

A real Hermes memory provider plugin (bundled, one at a time, `memory.provider`).
Implements initialize / system_prompt_block / prefetch / sync_turn / shutdown /
tool schemas per `agent/memory_provider.py`. See `plugins/hermes/memory/README.md`.

## `plugins/opencode/`

A real Node.js OpenCode plugin entry (`ctx.session.hook("prompt")` ambient recall +
`session.compaction.ended` reset + `session.idle` turn-end). See
`plugins/opencode/README.md`.

## Hooks

Never-block hooks (stdin JSON `{hook_event_name, session_id, cwd, extra}`):
`hooks/prompt-recall.sh`, `hooks/session-start.sh`, `hooks/post-edit-index.sh`,
`hooks/plan-approved.sh`. Registration is the user's harness-side step (settings.json). See `hooks/hooks.json` and `hooks/hooks.md`.
