# matcha — Hermes memory provider plugin

A real Hermes provider plugin (one at a time, `memory.provider: matcha`).
Delegates entirely to the `matcha` binary: every operation shells out to
`matcha <command>`; the plugin never holds state it owns. The binary is
the source of truth (central db at `~/.matcha/matcha.db`).

## Shape

- `name` — `"matcha"`
- `is_available()` — binary is installed and the central db exists (no network)
- `initialize(session_id, **kwargs)` — binds session/cwd/agent_context; no network; ensures the central db exists (idempotent)
- `system_prompt_block()` — static command block
- `prefetch(query)` — `matcha ctx --hook --k 3 --max-d 0.8 <query>` → parses `hookSpecificOutput.additionalContext` → returns block (fast)
- `queue_prefetch()` — no-op (prefetch runs synchronously at turn start)
- `recall_status()` — honest count of sections injected by the last prefetch (`None` if nothing was)
- `sync_turn(user_content, assistant_content, ...)` — persists the turn as a finding (non-blocking daemon thread; skips non-primary contexts)
- `on_session_switch(...)` — rebinds per-session state; compression (reset=False) keeps the turn counter; reset=True flushes buffers
- `on_pre_compress(...)` — durable evidence-bearing flush of the last user/assistant messages before compression discards them (no LLM synthesis), plus a short summary block returned into the summary prompt
- `shutdown()` — joins the in-flight sync thread
- `get_tool_schemas()` — `matcha_recall`, `matcha_findings`, `matcha_where` (OpenAI function schemas)
- `handle_tool_call(tool_name, args)` — returns a JSON string via `tools.registry.tool_error`
- `get_config_schema()` — `[]` (no cloud/credential fields)

## Contract notes

- NEVER blocks a turn: every subprocess call is wrapped; failures exit silently.
- Multiplexing contract: one instance per agent; no module-level mutable profile state
  (the binary path is resolved once, as a binary location not a profile binding).
- `sync_turn` is gated on `agent_context == "primary"` — subagent/cron/flush turns are NOT written.
- Honest recall status: the count is the number of non-empty lines in the injected block,
  not a guess.
- Injection is a thin ambient recall, not LLM-synthesized context; no per-turn reflection.

Registration: symlinked into `~/.hermes/plugins/matcha` (a user-source install, not
bundled) + `memory.provider: matcha` in `~/.hermes/config.yaml`. Activated live as
the external memory provider (built-in MEMORY.md/USER.md stay active alongside).
Not exercised against a live Hermes turn yet (headless `hermes chat` failed on
billing: HTTP 402 insufficient balance).
