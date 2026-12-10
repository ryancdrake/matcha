# matcha — OpenCode plugin

A Node.js OpenCode plugin mirroring the hindsight opencode plugin shape.
Delegates entirely to the `matcha` binary (one subprocess call per operation).
NEVER blocks a turn.

## What it does

- `session.hook("prompt", ...)` — ambient recall before a turn. Runs
  `matcha ctx --hook --k 3 --max-d 0.8 <prompt>`, parses the JSON payload
  (`hookSpecificOutput.additionalContext`) and injects it via
  `ctx.session.synthetic({ sessionID, text, description: "matcha memory", resume: false })`.
  Skips prompts shorter than 8 chars or starting with `/`.
- Session grounding — on a session's FIRST prompt, also runs
  `matcha session-start --hook` (in-flight tasks + recent entries) and
  injects it as a synthetic `matcha session start` message. The OpenCode
  equivalent of the session-start.sh hook Claude Code gets.
- `session.compaction.ended` / `session.deleted` — clears the session from the
  ambient state (compaction treated as a new session start).
- `session.idle` / `session.execution.succeeded` / `session.execution.failed` /
  `session.execution.interrupted` — turn-end. Fetches the finished exchange via
  `ctx.session.context()`, extracts the last user+assistant exchange as plain
  text, and invokes `matcha turn-end` with a stdin-JSON payload
  `{hook_event_name, session_id, cwd, extra: {text, role}}` (never blocks). The
  binary retains the text as a deduped project entry — no LLM involved.
- `file.edited` — post-edit code-index refresh via `matcha index --file <path>`
  (hash-gated, so repeats are cheap).
- Agent tools — registers four tools via `ctx.tool.transform`:
  `matcha_recall` (ambient memory search), `matcha_findings` (active findings),
  `matcha_where` (code symbols), and `matcha_store` (deliberate write: entry or
  memory). Mirrors the Hermes provider's read tools plus the write tools an
  agent needs to build memory on purpose.
- Cleanup — aborts the event subscription.

## What it does NOT do

No synthetic LLM context; no per-turn reflection; no summarization of the
retained exchange — retention is mechanical (the last exchange's text, deduped
by content hash in the binary). It is ambient-recall + grounding + turn-end +
deliberate-tool wiring, nothing more.

## Honest status

The entry file is written, syntax-checked via `node --check`, and **validated in a
real OpenCode runtime**: the run logs show `loading plugin id=.../plugins/opencode`
plus the plugin wiring — `matcha diag: inject_ok` (a 251-char block injected via
`ctx.session.synthetic`) and `matcha diag: turn_end session.execution.succeeded`
(turn-end retention via `matcha turn-end`). The session-start grounding and the
four registered tools are exercised by the same run (`session_start_ok`,
`tools_registered`). Compaction-reset behavior is not yet observed in a run:
`session.compaction.ended` is never emitted by `opencode run` (it is a
TUI-slash action; a `/compact` message passes through as a chat prompt, not a
host compaction event — no compaction event observed in the logged runs). The
code path is identical to the idle/turn-end path and is never-blocked by design;
it remains unverified live.

## Registration

Register in OpenCode's plugin config (the user's harness-side step). Expected
path: `plugins/opencode/opencode.mjs` (export `MatchaOpencodePlugin`).
`plugins/opencode/README.md` describes the shape only — the plugin is never
auto-registered.