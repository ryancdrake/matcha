#!/bin/bash
# Turn-end hook: mechanical retention of the finished exchange. Reads the
# harness's stdin-JSON payload ({hook_event_name, session_id, cwd, extra}) and
# hands it to `matcha turn-end`, which stores the last exchange as a deduped
# project entry (content-hash dedup, no LLM synthesis).
#
# Harnesses that deliver the finished turn text in `extra.text` (OpenCode
# plugin, Hermes provider) retain it. Harnesses that only fire the event
# (Claude Code / Codex Stop) send no text — the binary registers the session
# and exits, retaining nothing. Never blocks: every failure path exits 0.
set -u

MATCHA="${MATCHA:-$HOME/.matcha/bin/matcha}"
[ -x "$MATCHA" ] || exit 0

payload=$(cat 2>/dev/null) || exit 0
[ -n "$payload" ] || exit 0

printf '%s' "$payload" | "$MATCHA" turn-end >/dev/null 2>&1 || true
exit 0
