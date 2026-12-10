# How matcha's hooks work

Same shape as Claude Code's managed hooks: every script reads the harness's
JSON payload on stdin and NEVER blocks a turn.

```
matcha ctx --hook --k 3 --max-d 0.8 "<prompt>"
```

Emits `hookSpecificOutput.additionalContext` with high-confidence matches
(cosine distance ≤ 0.8).

Failure paths: binary missing, embedding unavailable, no db — exits 0,
no output.

Registration: paste this JSON into `settings.json` (or managed settings if
subject to `allowManagedHooksOnly`); the scripts themselves live at
`~/.matcha/hooks/` and are installed via `make install`.
