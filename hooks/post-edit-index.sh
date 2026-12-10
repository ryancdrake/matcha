#!/bin/bash
# PostToolUse hook (matcher: Edit|Write, async): keep the code index fresh as a
# side effect of editing. Reindexes only the touched file (hash-checked).
# The binary extracts via tree-sitter (go/rust/python/ts/java/bash/zig/swift/sql/jinja/md).
# never-block: any failure exits 0 silently.
set -u

MATCHA="${MATCHA:-$HOME/.matcha/bin/matcha}"
[ -x "$MATCHA" ] || exit 0

f=$(jq -r '.tool_response.filePath // .tool_input.file_path // empty' 2>/dev/null) || exit 0
[ -n "$f" ] || exit 0

case "$f" in
  *.go|*.py|*.ts|*.tsx|*.java|*.rs|*.swift|*.sql|*.zig|*.jinja|*.j2|*.md) ;;
  *) exit 0 ;;
esac

"$MATCHA" index --file "$f" >/dev/null 2>&1 || true
exit 0
