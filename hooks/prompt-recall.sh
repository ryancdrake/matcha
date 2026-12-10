#!/bin/bash
# UserPromptSubmit hook: make stored context ambient. Delegates to
# `matcha ctx --hook`, which embeds the prompt once and queries all three
# stores (central memories, project entries, findings) in one process.
# Must NEVER block a prompt: every failure path exits 0 with no output.
set -u

MATCHA="${MATCHA:-$HOME/.matcha/bin/matcha}"
MAX_D="${MATCHA_HOOK_MAX_D:-0.80}"

[ -x "$MATCHA" ] || exit 0
prompt=$(jq -r '.prompt // .text // empty' 2>/dev/null) || exit 0
# Skip trivial prompts ("yes", "continue", slash commands).
[ "${#prompt}" -lt 25 ] && exit 0
case "$prompt" in /*) exit 0 ;; esac

exec "$MATCHA" ctx --hook --k 3 --max-d "$MAX_D" "$prompt" 2>/dev/null || exit 0
