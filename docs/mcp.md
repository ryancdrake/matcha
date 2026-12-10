# matcha — MCP server

`matcha mcp` runs a [Model Context Protocol](https://modelcontextprotocol.io)
server over stdio that exposes the **skill catalog** as tools and resources.

## Why MCP for skills

The problem MCP solves: a skill catalog is potentially huge, but a model's
context is not. Loading every skill into the system prompt is unaffordable;
loading none means the model can't use them. MCP puts the catalog *behind a
protocol* — the agent sees cheap listings and loads a full skill on demand.

MCP is also the one skill-exposure protocol every major harness speaks
(Claude Code, OpenCode, Codex, Cursor, Zed, …), so one server serves all of
them with no per-harness adapter. That harness-neutrality is the reason this
is an MCP server and not another plugin.

## Transport

stdio, newline-delimited JSON-RPC 2.0:

```
request  in  on stdin
response out  on stdout
logs       on stderr (never stdout — it would corrupt the protocol)
```

## Surface

### Tools

| tool | what it does |
|---|---|
| `skill_list` | catalog listing (name, title, version, status) — no bodies, cheap |
| `skill_show` | one skill's full rendered SKILL.md (body + evidence + version log) |
| `skill_search` | semantic search over active skills, ranked by cosine distance |
| `agent_list` | registry listing (name, title, kind, mode, version, scope) — no bodies |
| `agent_show` | one agent's full rendered persona (body, rubric, permission intent, model hint, version log; `format` selects the render target) |
| `agent_search` | semantic search over active agents, ranked by cosine distance |

`skill_search` and `agent_search` need vectors. With `provider = "none"`
there is no embedding, so a search is a JSON-RPC error
(`embedding unavailable`) — the CLI's LIKE fallback is deliberately not
wired into MCP (search is a vector feature). `skill_list`, `skill_show`,
`agent_list`, `agent_show` and the resources do not need vectors and work.

### Resources

One resource per active skill: `matcha://skills/<name>`, `text/markdown`.
`resources/read` returns the same rendered SKILL.md as `skill_show`.

One resource per active agent: `matcha://agents/<name>`, `text/markdown`.
`resources/read` returns the same rendered persona as `agent_show` (generic
format).

Both listings are capped at 500 entries (no pagination): a catalog larger than
that is truncated silently, so `resources/list` is a convenience surface, not a
complete inventory — use `skill_list`/`agent_list` (with `--k`) for the full
catalog.

### Lifecycle

`initialize` (reports protocol version `2024-11-05` + capabilities), `ping`,
`shutdown`/`exit`. Notifications (no `id`) get no response.

## Register it

### Claude Code

`~/.claude/settings.json` (or `.mcp.json`):

```json
{
  "mcpServers": {
    "matcha": {
      "command": "/home/you/.matcha/bin/matcha",
      "args": ["mcp"]
    }
  }
}
```

### OpenCode

`~/.config/opencode/opencode.json`:

```json
{
  "mcp": {
    "matcha": {
      "type": "local",
      "command": ["/home/you/.matcha/bin/matcha", "mcp"]
    }
  }
}
```

### Any other MCP client

Point it at `matcha mcp` (the binary resolves via `$MATCHA` →
`~/.matcha/bin/matcha` → `PATH`).

## Notes

- The server opens the central db (`$MATCHA_DB` or `~/.matcha/matcha.db`)
  through the normal bound path — the embedding binding guard applies.
- `skill_search`/`agent_search` need vectors; with `provider = "none"` they
  return a JSON-RPC error (the CLI's LIKE fallback is not wired into MCP —
  search is a vector feature).
- Responses are deterministic renders; no LLM in the loop.