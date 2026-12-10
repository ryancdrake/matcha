"""matcha — Hermes memory provider plugin (real implementation).

Delegates entirely to the `matcha` binary. Every operation shells out to
`matcha <command>`; the plugin never holds state it owns. The binary is the
source of truth (central db at ~/.matcha/matcha.db).

Contract (agent/memory_provider.py, Hermes memory provider):
  name               — "matcha"
  is_available       — the binary is installed and the central db exists
  initialize         — bind session/cwd; no network
  system_prompt_block— static block of commands
  prefetch(query)    — emit ambient context for a query
  queue_prefetch     — background prime for the next turn (synchronous, simple)
  recall_status      — honest count of sections injected by the last prefetch
  sync_turn          — persist durable turn content (non-blocking, primary ctx only)
  on_session_switch  — rebind per-session state mid-process
  shutdown           — join the in-flight sync thread

NEVER blocks a turn: every subprocess call is wrapped; failures exit silently.
"""

from __future__ import annotations

import json
import logging
import os
import subprocess
import threading
from pathlib import Path
from typing import Any, Dict, List, Optional

from agent.memory_provider import MemoryProvider, RecallStatus, spawn_context_thread
from tools.registry import tool_error

logger = logging.getLogger(__name__)

_MIN_QUERY_LEN = 8
_MIN_OUTPUT_LEN = 20

_binary_lock = threading.Lock()
_resolved_binary: Optional[str] = None


def _find_matcha_binary() -> Optional[str]:
    """Find the matcha binary: MATCHA env, ~/.matcha/bin/matcha, PATH ("matcha"). Resolved once."""
    global _resolved_binary
    with _binary_lock:
        if _resolved_binary is not None:
            return _resolved_binary or None
    for cand in (
        os.environ.get("MATCHA", ""),
        str(Path.home() / ".matcha" / "bin" / "matcha"),
        "matcha",
    ):
        if not cand:
            continue
        try:
            r = subprocess.run(
                [cand, "version"],
                capture_output=True,
                text=True,
                timeout=5,
                stdin=subprocess.DEVNULL,
                check=False,
            )
            if r.returncode == 0:
                _resolved_binary = cand
                return cand
        except Exception:
            continue
    _resolved_binary = ""
    return None


def _central_db_path() -> Path:
    return Path.home() / ".matcha" / "matcha.db"


def _run_matcha(args: list[str], timeout: int = 30, cwd: str | None = None, stdin: str = "") -> dict:
    """Run a matcha command. Returns {success, output, error}. Never raises."""
    bin = _find_matcha_binary()
    if not bin:
        return {"success": False, "error": "matcha binary not found"}
    try:
        r = subprocess.run(
            [bin] + args,
            capture_output=True,
            text=True,
            timeout=timeout,
            cwd=cwd or None,
            # input must be a string (text mode) or None; subprocess.DEVNULL is an
            # int and crashes communicate(). Empty string closes stdin after writing
            # nothing — same effect as DEVNULL here, but valid for `input=`.
            input=stdin if stdin else "",
            check=False,
        )
    except subprocess.TimeoutExpired:
        return {"success": False, "error": f"matcha timed out after {timeout}s"}
    except Exception as e:
        return {"success": False, "error": str(e)}
    stdout = (r.stdout or "").strip()
    stderr = (r.stderr or "").strip()
    if r.returncode == 0:
        return {"success": True, "output": stdout}
    return {"success": False, "error": stderr or stdout or f"matcha exited {r.returncode}"}


def _flatten_content(content: Any) -> str:
    """Message content as plain text, for mechanical retention.

    Hermes documents ``messages`` as an OpenAI-style list, where ``content`` is
    *usually* a string but is also a list of content blocks (multimodal turns,
    tool results, runtime notices). A bare ``isinstance(content, str)`` check
    silently drops every block-shaped turn, which is how retention goes dead
    without an error anywhere. Blocks are joined in order; text lives under
    ``text``. Unknown shapes yield "" rather than raising.
    """
    if isinstance(content, str):
        return content
    if not isinstance(content, list):
        return ""
    texts = []
    for block in content:
        if isinstance(block, str):
            texts.append(block)
        elif isinstance(block, dict):
            t = block.get("text")
            if isinstance(t, str):
                texts.append(t)
    return "\n".join(texts)


class MatchaMemoryProvider(MemoryProvider):
    """matcha — local evidence-bearing memory layer, delegating to the matcha binary."""

    def __init__(self, config: Optional[dict[str, Any]] = None):
        self._config = dict(config) if config is not None else {}
        self._session_id = ""
        self._agent_context = "primary"
        self._cwd = ""
        self._turn_count = 0
        self._sync_thread: Optional[threading.Thread] = None
        self._last_prefetch_count = 0
        self._last_prefetch_returned = False

    @property
    def name(self) -> str:
        return "matcha"

    def is_available(self) -> bool:
        """The binary is installed and the central db exists."""
        if not _find_matcha_binary():
            return False
        db = _central_db_path()
        return db.exists() or self._try_init_if_missing()

    def _try_init_if_missing(self) -> bool:
        """No network here; `matcha init` is idempotent and cheap (WAL schema)."""
        try:
            r = _run_matcha(["init"], timeout=30)
            return r.get("success", False) and _central_db_path().exists()
        except Exception:
            return False

    def unavailable_reason(self) -> str:
        if _find_matcha_binary() is None:
            return "matcha binary not found (install: make install → ~/.matcha/bin/matcha)"
        return ""

    def initialize(self, session_id: str, **kwargs) -> None:
        """Bind the provider to this profile; no network."""
        self._session_id = str(session_id or "").strip()
        # "primary" | "subagent" | "cron" | "flush" — skip writes for non-primary.
        self._agent_context = str(kwargs.get("agent_context") or "primary").strip() or "primary"
        self._cwd = str(kwargs.get("agent_workspace") or os.environ.get("HERMES_PROJECT_DIR") or "").strip()
        self._turn_count = 0
        self._last_prefetch_count = 0
        self._last_prefetch_returned = False
        # Ensure the central db exists (idempotent); never raised — a missing
        # binary or db surfaces in is_available().
        if not _central_db_path().exists():
            _run_matcha(["init"], timeout=30)

    def system_prompt_block(self) -> str:
        """Static commands block; recalls go through prefetch()."""
        return (
            "# matcha Memory\nActive. Local evidence-bearing memory (no daemon, no LLM synthesis).\n"
            "Commands: `matcha search` (semantic, project entries), `matcha recall` (cross-project memories),\n"
            "`matcha finding recall` (active findings), `matcha where` (code symbols), `matcha page` (curated page).\n"
            "The binary delegates to ~/.matcha/matcha.db — verify before relying on stored context."
        )

    def prefetch(self, query: str, *, session_id: str = "") -> str:
        """Run `matcha ctx --hook` to build an ambient context block. Must be fast."""
        text = (query or "").strip()
        if len(text) < _MIN_QUERY_LEN:
            self._last_prefetch_returned, self._last_prefetch_count = False, 0
            return ""
        result = _run_matcha(["ctx", "--hook", "--k", "3", "--max-d", "0.8", text], timeout=15, cwd=self._cwd or None)
        if not result.get("success"):
            self._last_prefetch_returned, self._last_prefetch_count = False, 0
            return ""
        raw = result.get("output", "").strip()
        if not raw:
            self._last_prefetch_returned, self._last_prefetch_count = False, 0
            return ""
        # The hook payload is JSON with hookSpecificOutput.additionalContext;
        # the plain block is what we inject.
        try:
            parsed = json.loads(raw)
            block = parsed.get("hookSpecificOutput", {}).get("additionalContext", "")
        except Exception:
            block = raw
        block = (block or "").strip()
        if len(block) < _MIN_OUTPUT_LEN:
            self._last_prefetch_returned, self._last_prefetch_count = False, 0
            return ""
        # Honest count: the number of non-empty lines in the block (sections + items).
        count = sum(1 for line in block.split("\n") if line.strip())
        self._last_prefetch_returned = True
        self._last_prefetch_count = count
        return block

    def recall_status(self) -> Optional[RecallStatus]:
        """Honest count of what the last prefetch injected; None if nothing was."""
        if not self._last_prefetch_returned:
            return None
        return RecallStatus(provider_label="matcha", count=self._last_prefetch_count, glyph="🧠")

    def queue_prefetch(self, query: str, *, session_id: str = "") -> None:
        """No-op: prefetch() runs synchronously at turn start."""

    def sync_turn(self, user_content: str, assistant_content: str, *, session_id: str = "") -> None:
        """Persist durable turn content via the turn-end retention path (non-blocking,
        primary ctx only). Uses `matcha turn-end` with the exchange in extra.text —
        the binary dedups by content hash and applies the signal floor, so this no
        longer floods the findings store with one raw row per turn."""
        if self._agent_context != "primary":
            return
        self._turn_count += 1
        if not user_content or len(user_content.strip()) < _MIN_QUERY_LEN:
            return
        if self._sync_thread and self._sync_thread.is_alive():  # wait for the previous sync so writes don't pile up
            self._sync_thread.join(timeout=5.0)
        def _work():
            try:
                text = f"user: {user_content[:1200]}\nassistant: {assistant_content[:1200]}"
                payload = json.dumps({
                    "hook_event_name": "sync_turn",
                    "session_id": session_id or self._session_id,
                    "cwd": self._cwd or "",
                    "extra": {"text": text, "role": "assistant"},
                })
                _run_matcha(["turn-end"], timeout=10, cwd=self._cwd or None, stdin=payload)
            except Exception as e:
                logger.debug("matcha sync_turn failed: %s", e)
        self._sync_thread = spawn_context_thread(_work, name="matcha-sync")
        self._sync_thread.start()

    def on_session_switch(
        self, new_session_id: str, *, parent_session_id: str = "", reset: bool = False, rewound: bool = False, **kwargs
    ) -> None:
        """Rebind per-session state so later writes land in the right session's records."""
        self._session_id = str(new_session_id or "").strip()
        # Compression (reset=False) keeps the conversation going — keep the
        # turn counter and cached prefetch honest, but drop the session id's
        # per-session cache. A genuinely new conversation (reset=True) flushes
        # buffers. rewound=True: transcript truncated; treat like a switch.
        if reset:
            self._turn_count = 0
            self._last_prefetch_count = 0
            self._last_prefetch_returned = False
        else:
            self._last_prefetch_count = 0
            self._last_prefetch_returned = False

    def on_pre_compress(self, messages: list[dict[str, Any]], **kwargs) -> str:
        """Durable, evidence-bearing flush of the last user/assistant messages before compression
        discards them. Returns a short summary block fed into the summary prompt. No LLM synthesis.
        """
        if not self._agent_context == "primary" or not messages:
            return ""
        parts = []
        for msg in messages[-10:]:
            role = str(msg.get("role", "") or "")
            if role not in {"user", "assistant"}:
                continue
            text = _flatten_content(msg.get("content", ""))
            if text.strip():
                parts.append(f"{role}: {text[:500]}")
        if not parts:
            return ""
        try:
            body = "\n".join(parts)
            evidence = json.dumps({"source": "pre_compress", "messages": len(parts)})
            _run_matcha(
                ["finding", "add", "--title", "pre-compression context",
                 "--body", body[:2000], "--evidence", evidence,
                 "--status", "active", body[:1000]],
                timeout=10, cwd=self._cwd or None,
            )
        except Exception as e:
            logger.debug("matcha on_pre_compress failed: %s", e)
        return "Pre-compression context stored to matcha."

    def on_session_end(self, messages: list[dict[str, Any]]) -> None:
        """Flush any in-flight sync thread; nothing else to do."""
        if self._sync_thread and self._sync_thread.is_alive():
            self._sync_thread.join(timeout=10.0)

    def shutdown(self) -> None:
        """Join the in-flight sync thread; no daemon to stop."""
        if self._sync_thread and self._sync_thread.is_alive():
            self._sync_thread.join(timeout=10.0)
        self._sync_thread = None
        self._turn_count = 0
        self._last_prefetch_returned = False
        self._last_prefetch_count = 0

    def get_tool_schemas(self) -> list[dict[str, Any]]:
        """Tools: recall, findings, where, page."""
        return [
            {
                "name": "matcha_recall",
                "description": "Search matcha's cross-project memories for relevant context.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": {"type": "string", "description": "What to search for."},
                        "k": {"type": "integer", "description": "Max results (default 5)."},
                    },
                    "required": ["query"],
                },
            },
            {
                "name": "matcha_findings",
                "description": "Search matcha's active findings for evidence-bearing context.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": {"type": "string", "description": "What to search for."},
                    },
                    "required": ["query"],
                },
            },
            {
                "name": "matcha_where",
                "description": "Find code symbols (tree-sitter index) — functions, types, markdown sections.",
                "parameters": {
                    "type": "object",
                    "properties": {
                        "query": {"type": "string", "description": "Symbol name or query."},
                    },
                    "required": ["query"],
                },
            },
        ]

    def handle_tool_call(self, tool_name: str, args: dict[str, Any], **kwargs) -> str:
        """Handle one of this provider's tools; must return a JSON string."""
        try:
            if tool_name == "matcha_recall":
                query = str(args.get("query", "") or "").strip()
                k = int(args.get("k", 5) or 5)
                result = _run_matcha(["recall", "--k", str(k), query], timeout=15, cwd=self._cwd or None)
                if result.get("success"):
                    return json.dumps({"result": result.get("output", "").strip() or "No results."})
                return tool_error(result.get("error", "matcha recall failed"))
            if tool_name == "matcha_findings":
                query = str(args.get("query", "") or "").strip()
                result = _run_matcha(["finding", "recall", "--k", "5", "--max-d", "0.8", query], timeout=15, cwd=self._cwd or None)
                if result.get("success"):
                    return json.dumps({"result": result.get("output", "").strip() or "No findings."})
                return tool_error(result.get("error", "matcha finding recall failed"))
            if tool_name == "matcha_where":
                query = str(args.get("query", "") or "").strip()
                result = _run_matcha(["where", "--k", "5", query], timeout=15, cwd=self._cwd or None)
                if result.get("success"):
                    return json.dumps({"result": result.get("output", "").strip() or "No matches."})
                return tool_error(result.get("error", "matcha where failed"))
            return tool_error(f"Unknown tool: {tool_name}")
        except Exception as e:
            return tool_error(str(e))

    def get_config_schema(self) -> list[dict[str, Any]]:
        """No config fields: matcha has no cloud/credential settings. Empty schema."""
        return []


def register(ctx) -> None:
    """Register matcha as a memory provider plugin."""
    ctx.register_memory_provider(MatchaMemoryProvider())
