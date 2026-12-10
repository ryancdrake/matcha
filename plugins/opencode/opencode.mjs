// matcha — OpenCode plugin entry.
//
// Mirrors the shape of the hindsight opencode2 plugin: a v2 entry with `id` + `setup`,
// plus a `server` async entry (the same one the v1 host uses, returning `{}`).
// Ambient recall on prompt via ctx.session.hook("prompt") + ctx.session.synthetic,
// turn-end retention via matcha turn-end, compaction reset via session.compaction.ended.
// Delegates entirely to the matcha binary. NEVER blocks a turn: every failure path is silent.

import { spawn } from "node:child_process";

const IDLE_EVENTS = new Set([
  "session.idle",
  "session.execution.succeeded",
  "session.execution.failed",
  "session.execution.interrupted",
]);

// Canonical binary resolution: $MATCHA env → ~/.matcha/bin/matcha.
//
// There is NO PATH fallback: a missing binary is a degraded state the plugin
// must report, not paper over. runMatcha surfaces the spawn error (via the
// child's 'error' event) so MATCHA_DIAG=1 shows why every call failed, and the
// tools return an explicit error instead of an empty "No results." that would
// be indistinguishable from a healthy-but-empty store.
const MATCHA_BIN =
  process.env.MATCHA ||
  `${process.env.HOME || "~"}/.matcha/bin/matcha`;

function isFilesystemRoot(path) {
  return path === "/" || path === "\\" || path === "C:\\" || /^[A-Za-z]:\\$/.test(path);
}

function resolveProjectDirectory(input) {
  const worktree = input?.worktree;
  const directory = input?.directory;
  if (worktree && !isFilesystemRoot(worktree)) return worktree;
  return directory;
}

function runMatcha(args, { cwd, timeout = 15000, stdin = "" } = {}) {
  return new Promise((resolve) => {
    const child = spawn(MATCHA_BIN, args, {
      cwd: cwd || process.cwd(),
      stdio: ["pipe", "pipe", "pipe"],
    });
    const timer = setTimeout(() => {
      try { child.kill("SIGKILL"); } catch {}
      resolve({ success: false, output: "", error: "timeout" });
    }, timeout);
    let stdout = "";
    let stderr = "";
    // Every stdio stream needs an 'error' listener: when spawn fails (missing
    // or non-executable MATCHA_BIN) or the child exits before consuming stdin,
    // the streams are destroyed and an in-flight write emits 'error' on the
    // stream. With no listener, Node throws an uncaught exception that kills
    // the HOST process — the plugin must never take the host down. The
    // try/catch below only catches synchronous throws, not these async events.
    const swallow = () => {};
    child.stdout.on("error", swallow);
    child.stderr.on("error", swallow);
    child.stdin.on("error", swallow);
    child.stdout.on("data", (d) => (stdout += d));
    child.stderr.on("data", (d) => (stderr += d));
    try {
      child.stdin.write(stdin);
      child.stdin.end();
    } catch {}
    child.on("close", (code) => {
      clearTimeout(timer);
      resolve({ success: code === 0, output: stdout.trim(), error: code === 0 ? "" : (stderr.trim() || `exit ${code}`) });
    });
    child.on("error", (e) => {
      clearTimeout(timer);
      resolve({ success: false, output: "", error: String(e) });
    });
  });
}

const DIAG = process.env.MATCHA_DIAG === "1";

function diag(event, extra = {}) {
  if (!DIAG) return;
  try {
    console.error?.(`matcha diag: ${event}`, extra);
  } catch {}
}

async function wireMatchaRuntime(ctx) {
  // Bounded LRU of session ids this plugin has seen (prevents unbounded growth
  // in a long-lived server; compaction and session deletion also prune it).
  const MAX_OWN_SESSIONS = 256;
  const ownSessions = new Set();
  const touchSession = (id) => {
    ownSessions.delete(id);
    ownSessions.add(id);
    while (ownSessions.size > MAX_OWN_SESSIONS) {
      const oldest = ownSessions.values().next().value;
      ownSessions.delete(oldest);
    }
  };

  // Prompt: ambient recall via matcha ctx --hook, injected as a synthetic message.
  // On a session's FIRST prompt, also ground it with session-start context
  // (in-flight tasks + recent entries) — the OpenCode equivalent of the
  // session-start.sh hook Claude Code gets.
  const groundedSessions = new Set();
  await ctx.session.hook("prompt", async (input) => {
    touchSession(input.sessionID);
    const cwd = ctx.location?.directory || ctx.location?.project?.directory || process.cwd();
    if (!groundedSessions.has(input.sessionID)) {
      groundedSessions.add(input.sessionID);
      while (groundedSessions.size > MAX_OWN_SESSIONS) {
        const oldest = groundedSessions.values().next().value;
        groundedSessions.delete(oldest);
      }
      const start = await runMatcha(["session-start", "--hook"], { cwd });
      if (start.success && start.output) {
        let block = "";
        try {
          const parsed = JSON.parse(start.output);
          block = parsed?.hookSpecificOutput?.additionalContext ?? "";
        } catch {
          block = start.output;
        }
        block = block.trim();
        if (block.length >= 20) {
          try {
            await ctx.session.synthetic({
              sessionID: input.sessionID,
              text: block,
              description: "matcha session start",
              resume: false,
            });
            diag("session_start_ok", { session: input.sessionID, chars: block.length });
          } catch (e) {
            diag("session_start_failed", { error: String(e), session: input.sessionID });
          }
        }
      }
    }
    const prompt = (input.prompt?.text ?? "").trim();
    if (prompt.length < 8 || prompt.startsWith("/")) return;
    const result = await runMatcha(["ctx", "--hook", "--k", "3", "--max-d", "0.8", prompt], { cwd });
    if (!result.success || !result.output) {
      diag("ctx_failed", { success: result.success, chars: result.output.length });
      return;
    }
    let block = "";
    try {
      const parsed = JSON.parse(result.output);
      block = parsed?.hookSpecificOutput?.additionalContext ?? "";
    } catch {
      block = result.output;
    }
    block = block.trim();
    if (block.length < 20) {
      diag("inject_empty", { chars: block.length });
      return;
    }
    try {
      await ctx.session.synthetic({
        sessionID: input.sessionID,
        text: block,
        description: "matcha memory",
        resume: false,
      });
      diag("inject_ok", { session: input.sessionID, chars: block.length });
    } catch (e) {
      diag("inject_failed", { error: String(e), session: input.sessionID });
    }
  });

  // Turn-end: retain via matcha turn-end (never blocks, exits 0 silently).
  // Fetch the finished exchange via ctx.session.context and send its text in
  // extra.text — the binary retains it as a deduped project entry (no LLM).
  const events = new AbortController();
  void (async () => {
    for await (const event of ctx.event.subscribe({ signal: events.signal })) {
      const e = event;
      const sessionID = e.data?.sessionID;
      if (!sessionID || !ownSessions.has(sessionID)) continue;
      if (e.type === "session.compaction.ended" || e.type === "session.deleted") {
        ownSessions.delete(sessionID);
        // Compaction drops the session's context, so it must be re-grounded on
        // its next prompt — clearing groundedSessions makes the next prompt run
        // session-start again. (Deleting alone would leave the session marked
        // grounded forever, so a compacted session never re-grounds.) A deleted
        // session is gone; clearing its grounding is harmless housekeeping.
        groundedSessions.delete(sessionID);
        diag(e.type === "session.deleted" ? "session_deleted" : "session_compacted", { session: sessionID });
        continue;
      }
      if (!e.type || !IDLE_EVENTS.has(e.type)) {
        // Post-edit: keep the code index fresh (hash-gated, so cheap on repeats).
        if (e.type === "file.edited") {
          const file = e.data?.file?.path || e.data?.path;
          if (file) {
            const cwd = ctx.location?.directory || ctx.location?.project?.directory || process.cwd();
            const res = await runMatcha(["index", "--file", file], { cwd, timeout: 30000 });
            diag("post_edit_index", { file, success: res.success });
          }
        }
        continue;
      }
      const cwd = ctx.location?.directory || ctx.location?.project?.directory || process.cwd();
      let extra = {};
      try {
        const messages = await ctx.session.context({ sessionID });
        const text = lastExchangeText(messages);
        if (text) extra = { text, role: "assistant" };
      } catch (err) {
        diag("turn_end_context_failed", { error: String(err), session: sessionID });
      }
      const payload = JSON.stringify({ hook_event_name: "session.idle", session_id: sessionID, cwd, extra });
      const res = await runMatcha(["turn-end"], { cwd, stdin: payload });
      diag("turn_end", { event: e.type, session: sessionID, success: res.success, retained: !!extra.text });
    }
  })().catch((e) => {
    // The event loop died: ambient recall, turn-end retention and post-edit
    // indexing all stop. An empty catch would leave the plugin looking alive
    // while it is dead — at least leave a trace when MATCHA_DIAG=1.
    diag("event_loop_died", { error: String(e) });
  });

  // Agent tools: deliberate recall + storage. Mirrors the Hermes provider's
  // tool surface (matcha_recall / matcha_findings / matcha_where) plus the
  // two write tools an agent needs to build memory deliberately.
  try {
    await ctx.tool.transform((draft) => {
      draft.add({
        name: "matcha_recall",
        description:
          "Search matcha's local memory (cross-project memories + project entries + active findings) for relevant context. Returns the most similar stored items. Use before assuming something is unknown.",
        input: {
          type: "object",
          properties: {
            query: { type: "string", description: "What to search for." },
            k: { type: "number", description: "Max results (default 5)." },
          },
          required: ["query"],
        },
        options: { codemode: false },
        async execute(input) {
          const cwd = ctx.location?.directory || ctx.location?.project?.directory || process.cwd();
          const args = ["ctx", "--k", String(input.k ?? 5), input.query];
          const r = await runMatcha(args, { cwd });
          // A failed call (missing binary, timeout, db error) must not be
          // indistinguishable from a healthy-but-empty store: surface the
          // error, the same way matcha_store does.
          if (!r.success) {
            return { content: [{ type: "text", text: `matcha_recall failed: ${r.error}` }], isError: true };
          }
          return { content: [{ type: "text", text: r.output || "No results." }] };
        },
      });
      draft.add({
        name: "matcha_findings",
        description:
          "Search matcha's active, evidence-bearing findings (facts with evidence + supersede status). Use for durable project knowledge.",
        input: {
          type: "object",
          properties: { query: { type: "string", description: "What to search for." } },
          required: ["query"],
        },
        options: { codemode: false },
        async execute(input) {
          const cwd = ctx.location?.directory || ctx.location?.project?.directory || process.cwd();
          const r = await runMatcha(["finding", "recall", "--k", "5", input.query], { cwd });
          if (!r.success) {
            return { content: [{ type: "text", text: `matcha_findings failed: ${r.error}` }], isError: true };
          }
          return { content: [{ type: "text", text: r.output || "No findings." }] };
        },
      });
      draft.add({
        name: "matcha_where",
        description:
          "Find code symbols (functions, types, classes, markdown sections) in the indexed codebase via tree-sitter + semantic search.",
        input: {
          type: "object",
          properties: { query: { type: "string", description: "Symbol name or description." } },
          required: ["query"],
        },
        options: { codemode: false },
        async execute(input) {
          const cwd = ctx.location?.directory || ctx.location?.project?.directory || process.cwd();
          const r = await runMatcha(["where", "--k", "5", input.query], { cwd });
          if (!r.success) {
            return { content: [{ type: "text", text: `matcha_where failed: ${r.error}` }], isError: true };
          }
          return { content: [{ type: "text", text: r.output || "No matches." }] };
        },
      });
      draft.add({
        name: "matcha_store",
        description:
          "Store a durable fact in matcha: a project context entry or a cross-project memory. Use to record decisions, conventions, and lessons worth keeping.",
        input: {
          type: "object",
          properties: {
            kind: {
              type: "string",
              enum: ["entry", "memory"],
              description: "entry = project-scoped context; memory = cross-project lesson.",
            },
            entry_kind: {
              type: "string",
              enum: ["plan", "decision", "message", "code", "reference"],
              description: "Entry subtype (entries only). Default: reference.",
            },
            title: { type: "string", description: "Short title (entries only)." },
            category: {
              type: "string",
              enum: ["correction", "insight", "user", "discovery"],
              description: "Memory category (memories only).",
            },
            content: { type: "string", description: "The fact to store." },
          },
          required: ["kind", "content"],
        },
        options: { codemode: false },
        async execute(input) {
          const cwd = ctx.location?.directory || ctx.location?.project?.directory || process.cwd();
          let args;
          if (input.kind === "memory") {
            args = ["remember", "--category", input.category || "insight", input.content];
          } else {
            // The entry subtype is the caller's choice (a decision is not a
            // reference); default to reference when unspecified. Mapping
            // "entry" to a fixed kind would silently mislabel a decision.
            const entryKind = input.entry_kind || "reference";
            args = ["store", "--kind", entryKind, "--title", input.title || "note", input.content];
          }
          const r = await runMatcha(args, { cwd });
          return { content: [{ type: "text", text: r.success ? (r.output || "stored") : `store failed: ${r.error}` }] };
        },
      });
    });
    diag("tools_registered", {});
  } catch (e) {
    diag("tools_register_failed", { error: String(e) });
  }

  return () => events.abort();
}

// The last user+assistant exchange as plain text, for mechanical retention.
//
// Shape verified against a live `ctx.session.context()` call (flat records —
// there is no `.info` wrapper and no `.parts` array):
//   { type: "user",      text: "..." }
//   { type: "assistant", content: [{ type: "reasoning"|"text"|"tool", ... }] }
//   { type: "idle", outcome: "succeeded" }
//
// The role is `type`; assistant text lives in `content[]`. Reasoning and tool
// parts are skipped: reasoning is noise and often long, tool parts are not
// prose. An unknown or malformed shape yields "" rather than throwing, so a
// host change degrades retention instead of breaking the turn.
function lastExchangeText(messages) {
  const msgs = Array.isArray(messages) ? messages : [];
  const render = (m) => {
    if (!m || typeof m !== "object") return null;
    const role = m.type;
    if (role !== "user" && role !== "assistant") return null;
    const texts = [];
    if (role === "user") {
      if (typeof m.text === "string" && m.text.trim()) texts.push(m.text.trim());
    } else {
      for (const p of Array.isArray(m.content) ? m.content : []) {
        if (p && p.type === "text" && typeof p.text === "string" && p.text.trim()) {
          texts.push(p.text.trim());
        }
      }
    }
    const joined = texts.join("\n").trim();
    return joined ? { role, content: joined } : null;
  };
  const rendered = msgs.map(render).filter(Boolean);
  if (rendered.length === 0) return "";
  // Take the last assistant message plus the user message before it, if any.
  const last = rendered[rendered.length - 1];
  const prev = rendered.length > 1 ? rendered[rendered.length - 2] : null;
  const parts = [];
  if (prev && prev.role === "user") parts.push(`user: ${prev.content}`);
  parts.push(`${last.role}: ${last.content}`);
  return parts.join("\n");
}

function createMatchaOpencodePluginEntry() {
  return {
    id: "matcha-opencode",
    async setup(ctx) {
      const projectDir = resolveProjectDirectory({
        worktree: ctx.location?.directory,
        directory: ctx.location?.project?.directory,
      });
      const dir = projectDir || process.cwd();
      void dir;
      const cleanup = await wireMatchaRuntime(ctx);
      return cleanup;
    },
  };
}

function createPluginEntry(harness) {
  return async (input) => {
    const projectDir = resolveProjectDirectory(input);
    const dir = projectDir || process.cwd();
    void dir;
    // The v1 host does not consume the entry; matcha re-registers nothing here.
    // Ambient recall runs through the v2 setup path.
    void harness;
    return {};
  };
}

var MatchaOpencodePlugin = {
  ...createMatchaOpencodePluginEntry(),
  server: createPluginEntry("opencode"),
};

export { MatchaOpencodePlugin, MatchaOpencodePlugin as default, lastExchangeText };
