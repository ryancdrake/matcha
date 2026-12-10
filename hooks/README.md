# matcha — hooks

Shell scripts, stdin-JSON, never-block. One set serves every harness with a
command-hook lifecycle event (Claude Code, Codex, and anything else speaking
the same contract). The full survey — the contract, each script, and how each
harness implements hooks — is [docs/hooks.md](../docs/hooks.md).

- `session-start.sh` — `SessionStart`: ground a fresh session (tasks + recent entries)
- `prompt-recall.sh` — `UserPromptSubmit`: ambient recall (`matcha ctx --hook`)
- `post-edit-index.sh` — `PostToolUse` (Edit|Write, async): keep the code index fresh
- `plan-approved.sh` — `PostToolUse` (ExitPlanMode, async): store the approved plan
- `turn-end.sh` — `Stop` (async): mechanical turn retention (`matcha turn-end`)

Registration artifact: `hooks/hooks.json` (paste into your harness's hook
settings; installed to `~/.matcha/hooks/` by `make install`). Registration is
the user's deliberate step — matcha never auto-registers.
