#!/bin/bash
# PostToolUse hook (matcher: ExitPlanMode): auto-store the approved plan —
# the highest-signal artifact a session produces, captured mechanically.
# Plan text source, in order: payload fields if present, else the most
# recently modified plan file (~/.claude/plans, <10 min old). Never blocks.
set -u

MATCHA="${MATCHA:-$HOME/.matcha/bin/matcha}"
PLANS_DIR="${CLAUDE_PLANS_DIR:-$HOME/.claude/plans}"
[ -x "$MATCHA" ] || exit 0

payload=$(cat 2>/dev/null) || exit 0
plan=$(printf '%s' "$payload" | jq -r '.tool_input.plan // .tool_response.plan // .prompt // .text // empty' 2>/dev/null)

if [ -z "$plan" ] && [ -d "$PLANS_DIR" ]; then
    newest=$(find "$PLANS_DIR" -name "*.md" -mmin -10 -type f 2>/dev/null | head -1)
    [ -n "$newest" ] && plan=$(cat "$newest" 2>/dev/null)
fi
[ -n "$plan" ] || exit 0

# Title: first markdown heading, else first non-empty line.
title=$(printf '%s\n' "$plan" | grep -m1 '^#' | sed 's/^#* *//')
[ -z "$title" ] && title=$(printf '%s\n' "$plan" | grep -m1 . | cut -c1-80)
[ -n "$title" ] || exit 0

# Cap stored size; the plan file remains the full source.
body=$(printf '%s\n' "$plan" | head -c 4000)
"$MATCHA" store --kind plan --title "approved plan: $title" --tags plan,auto "$body" >/dev/null 2>&1 || true
exit 0
