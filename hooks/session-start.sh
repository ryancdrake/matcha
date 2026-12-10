#!/bin/bash
# SessionStart hook: ground a fresh session in what's already known —
# work left in flight (tasks) and the most recent entries — and self-seed
# the code index in the background when this is a verified, un-indexed
# project. The binary owns all of it: `matcha session-start --hook` runs the
# static grounding queries (cheap, no embedding, works with the model
# unavailable) and spawns a detached `matcha index` when the project's index
# is empty. This script is a thin delegator so every harness gets the same
# behavior as the OpenCode plugin, with no logic duplicated here.
#
# Never blocks: every failure path exits 0 silently. Self-seeding is opt-out
# via MATCHA_NO_SELFSEED=1 (the binary honors it).
set -u

MATCHA="${MATCHA:-$HOME/.matcha/bin/matcha}"
[ -x "$MATCHA" ] || exit 0

# The binary prints the hookSpecificOutput JSON (or nothing when there is
# nothing to ground). Pass stdin through so a harness payload is available if
# a future version wants it; the grounding itself is cwd-driven.
"$MATCHA" session-start --hook 2>/dev/null || true
exit 0
