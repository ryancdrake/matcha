#!/bin/bash
# harness.sh — register matcha with an agent harness, idempotently.
#
# Usage: harness.sh <claude|codex|opencode|hermes|all> [--check]
#
# --check reports status without changing anything (non-zero exit if anything
# is missing). Without it, the target is registered (or confirmed already
# registered). Registration is always deliberate: this script is the "wiring"
# step a user runs after `make install`; nothing here runs automatically.
#
# Each harness gets two things where they apply:
#   - the skill symlink  → <repo>/skills/matcha (live, no copy drift)
#   - the harness-native integration (hooks / MCP / plugin / memory provider)
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="$(dirname "$SCRIPT_DIR")"
PREFIX="$HOME/.matcha"
BIN="$PREFIX/bin/matcha"

name="${1:-}"
check="${2:-}"

usage() {
    echo "usage: harness.sh <claude|codex|opencode|hermes|all> [--check]" >&2
    exit 2
}

[ -n "$name" ] || usage

# --- helpers -----------------------------------------------------------------

# Symlink <repo>/skills/matcha into <dir>. Idempotent; never clobbers a real
# file/dir that isn't our symlink.
link_skill() {
    local dir="$1" target="$REPO/skills/matcha"
    mkdir -p "$dir"
    local link="$dir/matcha"
    if [ -L "$link" ]; then
        local cur; cur="$(readlink "$link")"
        if [ "$cur" = "$target" ]; then
            echo "  skill:    already linked → $target"
        else
            echo "  skill:    relinking $link (was → $cur)"
            rm -f "$link"
            ln -s "$target" "$link"
        fi
    elif [ -e "$link" ]; then
        echo "  skill:    SKIP — $link exists and is not a symlink (leave it alone)"
    else
        ln -s "$target" "$link"
        echo "  skill:    linked → $target"
    fi
}

# Merge matcha's hook groups from hooks/hooks.json into a settings JSON file's
# "hooks" key. Adds only groups whose first command is not already present.
# Preserves everything else in the file. Writes atomically via a temp file.
merge_hooks() {
    local dest="$1" src="$REPO/hooks/hooks.json"
    [ -f "$dest" ] || echo '{}' > "$dest"
    local tmp; tmp="$(tmpfile)"
    jq --slurpfile src "$src" '
        ($src[0].hooks) as $srcevents
        | (.hooks // {}) as $existing
        | .hooks = reduce ($srcevents | keys[]) as $ev ($existing;
            .[$ev] = (
                (.[$ev] // []) as $cur
                | ($cur | map([.hooks[]?.command]) | add // []) as $cc
                | $cur + [ $srcevents[$ev][]
                    | select(([.hooks[]?.command][0]) as $c | ($cc | index($c)) == null)
                  ]
            )
          )
    ' "$dest" > "$tmp" && mv "$tmp" "$dest"
}

# Does the settings JSON already carry a matcha hook command?
has_matcha_hook() {
    local dest="$1"
    [ -f "$dest" ] || return 1
    jq -e '[.hooks // {} | .. | objects | .command? // empty] | any(test("\\.matcha/hooks/"))' "$dest" >/dev/null 2>&1
}

report() { echo "$1"; }

# Portable temp file. Bare `mktemp` (no template) is a GNU-ism that fails on
# macOS/BSD; both accept an explicit template, so always pass one.
tmpfile() { mktemp "${TMPDIR:-/tmp}/matcha.XXXXXX"; }

# --- per-harness -------------------------------------------------------------

do_claude() {
    report "claude:"
    link_skill "$HOME/.claude/skills"
    local settings="$HOME/.claude/settings.json"
    if has_matcha_hook "$settings"; then
        echo "  hooks:    already registered in settings.json"
    else
        cp "$settings" "$settings.bak-prematcha" 2>/dev/null || true
        merge_hooks "$settings"
        echo "  hooks:    registered (backup: settings.json.bak-prematcha)"
    fi
}

do_codex() {
    report "codex:"
    link_skill "$HOME/.codex/skills"
    # MCP server (the skill catalog over the protocol).
    if codex mcp get matcha >/dev/null 2>&1; then
        echo "  mcp:      already registered"
    else
        codex mcp add matcha -- "$BIN" mcp >/dev/null 2>&1 \
            && echo "  mcp:      registered (matcha mcp)" \
            || echo "  mcp:      FAILED — run: codex mcp add matcha -- '$BIN' mcp"
    fi
    # Hooks (same hooks.json shape as Claude Code). Trust review is a separate,
    # deliberate step: /hooks in the codex CLI.
    local hooks="$HOME/.codex/hooks.json"
    if [ ! -e "$hooks" ]; then
        cp "$REPO/hooks/hooks.json" "$hooks"
        echo "  hooks:    written to ~/.codex/hooks.json (review trust: /hooks)"
    elif has_matcha_hook "$hooks"; then
        echo "  hooks:    already registered"
    else
        cp "$hooks" "$hooks.bak-prematcha" 2>/dev/null || true
        merge_hooks "$hooks"
        echo "  hooks:    merged (backup: hooks.json.bak-prematcha; review trust: /hooks)"
    fi
}

do_opencode() {
    report "opencode:"
    link_skill "$HOME/.config/opencode/skills"
    local cfg="$HOME/.config/opencode/opencode.json"
    local plugin="$REPO/plugins/opencode"
    [ -f "$cfg" ] || echo '{}' > "$cfg"
    if jq -e --arg p "$plugin" '(.plugin // []) | index($p)' "$cfg" >/dev/null 2>&1; then
        echo "  plugin:   already registered"
    else
        cp "$cfg" "$cfg.bak-prematcha" 2>/dev/null || true
        local tmp; tmp="$(tmpfile)"
        jq --arg p "$plugin" '.plugin = ((.plugin // []) + [$p])' "$cfg" > "$tmp" && mv "$tmp" "$cfg"
        echo "  plugin:   registered (backup: opencode.json.bak-prematcha)"
    fi
    echo "  note:     restart OpenCode for plugin changes to take effect"
}

do_hermes() {
    report "hermes:"
    link_skill "$HOME/.hermes/skills"
    # Memory provider plugin symlink.
    local plug="$HOME/.hermes/plugins/matcha"
    local target="$REPO/plugins/hermes/memory"
    if [ -L "$plug" ]; then
        [ "$(readlink "$plug")" = "$target" ] \
            && echo "  plugin:   already linked → $target" \
            || { rm -f "$plug"; ln -s "$target" "$plug"; echo "  plugin:   relinked → $target"; }
    elif [ -e "$plug" ]; then
        echo "  plugin:   SKIP — $plug exists and is not a symlink"
    else
        ln -s "$target" "$plug"
        echo "  plugin:   linked → $target"
    fi
    # memory.provider: 'matcha' in config.yaml (no yaml lib here; targeted edit).
    local cfg="$HOME/.hermes/config.yaml"
    if [ -f "$cfg" ] && awk '/^memory:/{f=1;next} f&&/^[a-z]/{exit} f&&/provider:/{print}' "$cfg" | grep -q "matcha"; then
        echo "  memory:   provider already 'matcha'"
    else
        cp "$cfg" "$cfg.bak-prematcha" 2>/dev/null || true
        if grep -q '^memory:' "$cfg" 2>/dev/null; then
            # provider line exists under memory:? replace, else insert after 'memory:'.
            # awk + temp file + mv, not `sed -i`: BSD/macOS sed requires a backup
            # suffix and its `a` command syntax differs from GNU's; awk behaves
            # identically on both.
            local repl="  provider: 'matcha'"
            local tmp; tmp="$(tmpfile)"
            if awk '/^memory:/{f=1;next} f&&/^[a-z]/{exit} f&&/^  provider:/{found=1} END{exit !found}' "$cfg"; then
                awk -v r="$repl" '/^memory:/{inm=1;print;next} inm&&/^[a-z]/{inm=0} inm&&/^  provider:/{print r;next} {print}' "$cfg" > "$tmp"
            else
                awk -v r="$repl" '/^memory:/{print;print r;next} {print}' "$cfg" > "$tmp"
            fi
            mv "$tmp" "$cfg"
        else
            printf '\nmemory:\n  provider: '"'"'matcha'"'"'\n' >> "$cfg"
        fi
        echo "  memory:   provider set to 'matcha' (backup: config.yaml.bak-prematcha)"
    fi
}

# --- check mode (read-only status) -------------------------------------------

check_one() {
    local h="$1" ok=0 want=2
    case "$h" in
        claude)
            [ -L "$HOME/.claude/skills/matcha" ] && ok=$((ok+1))
            has_matcha_hook "$HOME/.claude/settings.json" && ok=$((ok+1))
            want=2
            ;;
        codex)
            [ -L "$HOME/.codex/skills/matcha" ] && ok=$((ok+1))
            codex mcp get matcha >/dev/null 2>&1 && ok=$((ok+1))
            has_matcha_hook "$HOME/.codex/hooks.json" && ok=$((ok+1))
            want=3
            ;;
        opencode)
            [ -L "$HOME/.config/opencode/skills/matcha" ] && ok=$((ok+1))
            jq -e --arg p "$REPO/plugins/opencode" '(.plugin // []) | index($p)' "$HOME/.config/opencode/opencode.json" >/dev/null 2>&1 && ok=$((ok+1))
            want=2
            ;;
        hermes)
            [ -L "$HOME/.hermes/skills/matcha" ] && ok=$((ok+1))
            [ -L "$HOME/.hermes/plugins/matcha" ] && ok=$((ok+1))
            awk '/^memory:/{f=1;next} f&&/^[a-z]/{exit} f&&/provider:/{print}' "$HOME/.hermes/config.yaml" 2>/dev/null | grep -q matcha && ok=$((ok+1))
            want=3
            ;;
        *) return 2 ;;
    esac
    echo "$h: $ok/$want registered"
    [ "$ok" -eq "$want" ]
}

# --- dispatch ----------------------------------------------------------------

run_one() {
    case "$1" in
        claude) do_claude ;;
        codex) do_codex ;;
        opencode) do_opencode ;;
        hermes) do_hermes ;;
        *) usage ;;
    esac
}

if [ "$check" = "--check" ]; then
    if [ "$name" = "all" ]; then
        rc=0
        for h in claude codex opencode hermes; do check_one "$h" || rc=1; done
        exit $rc
    fi
    check_one "$name"
    exit $?
fi

if [ "$name" = "all" ]; then
    for h in claude codex opencode hermes; do run_one "$h"; done
else
    run_one "$name"
fi

[ -x "$BIN" ] || echo "note: $BIN not found — run 'make install' first" >&2