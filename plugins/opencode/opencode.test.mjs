// Adapter-shape tests for the OpenCode plugin.
//
// These guard the transcript shape `ctx.session.context()` actually returns.
// The Rust suite (tests/hook_unit.rs) proves the binary retains a payload it
// is GIVEN; it cannot prove the plugin ever produces one. That gap is how
// retention went silently dead: lastExchangeText read a `.info.role`/`.parts[]`
// shape that the live API never returns, every message rendered to null, and
// every turn was discarded with no error anywhere.
//
// The fixtures below are captured verbatim from a live call, not invented.
// Run: node --test plugins/opencode/

import { test } from "node:test";
import assert from "node:assert/strict";

import { lastExchangeText } from "./opencode.mjs";

// Captured from `opencode api get /api/session/<id>/context`.
const REAL_CONTEXT = [
  {
    id: "msg_2491b88f6001oqMSuivNmsPFfO",
    time: { created: 1796522871138 },
    text: "Do not use any tools. Reply with exactly: INJECTED-TEST-DONE",
    files: [],
    type: "user",
  },
  {
    id: "msg_2491b8967001qisFQfebv4Lg39",
    time: { created: 1796522871145, firstToken: 1796522876740 },
    type: "assistant",
    agent: "build",
    model: { id: "inkling-fast", providerID: "model-facade" },
    content: [
      { type: "reasoning", text: "The user asks to do not use any tools... long hidden deliberation" },
      { type: "text", text: "INJECTED-TEST-DONE" },
    ],
    snapshot: { start: "4b825dc", end: "4b825dc" },
    finish: "stop",
    rawFinish: "stop",
    cost: 0,
    tokens: { input: 1268, output: 25 },
  },
  {
    id: "msg_idle",
    time: { created: 1796522878083 },
    type: "idle",
    outcome: "succeeded",
  },
];

test("retains a real OpenCode context (the regression that broke retention)", () => {
  const out = lastExchangeText(REAL_CONTEXT);
  assert.notEqual(out, "", "a real turn must produce text, or retention is dead");
  assert.match(out, /INJECTED-TEST-DONE/);
  assert.match(out, /^user: /, "the preceding user message is included");
  assert.match(out, /assistant: /, "the assistant message is labelled");
});

test("reasoning and tool parts are skipped as noise", () => {
  const out = lastExchangeText([
    { type: "user", text: "review this diff please" },
    {
      type: "assistant",
      content: [
        { type: "reasoning", text: "SECRET-HIDDEN-DELIBERATION" },
        { type: "tool", id: "call_1", name: "shell" },
        { type: "text", text: "Two issues found." },
      ],
    },
  ]);
  assert.match(out, /Two issues found\./);
  assert.doesNotMatch(out, /SECRET-HIDDEN-DELIBERATION/, "reasoning must not be retained");
  assert.doesNotMatch(out, /shell/, "tool parts must not be retained");
});

test("assistant-only turn still retains", () => {
  const out = lastExchangeText([{ type: "assistant", content: [{ type: "text", text: "done here" }] }]);
  assert.equal(out, "assistant: done here");
});

test("user-only turn still retains", () => {
  const out = lastExchangeText([{ type: "user", text: "just the question" }]);
  assert.equal(out, "user: just the question");
});

test("multiple text parts are joined", () => {
  const out = lastExchangeText([
    { type: "assistant", content: [{ type: "text", text: "first" }, { type: "text", text: "second" }] },
  ]);
  assert.equal(out, "assistant: first\nsecond");
});

test("unknown, empty, and malformed shapes degrade instead of throwing", () => {
  assert.equal(lastExchangeText([]), "");
  assert.equal(lastExchangeText(undefined), "");
  assert.equal(lastExchangeText(null), "");
  assert.equal(lastExchangeText("not an array"), "");
  assert.equal(lastExchangeText([null, undefined, 42]), "");
  assert.equal(lastExchangeText([{ type: "system", text: "ignored" }]), "");
  assert.equal(lastExchangeText([{ type: "assistant", content: [] }]), "");
  assert.equal(lastExchangeText([{ type: "assistant" }]), "");
  // An assistant turn whose content is a string (host change) yields nothing
  // rather than crashing the turn.
  assert.equal(lastExchangeText([{ type: "assistant", content: "plain string" }]), "");
});

test("only the last exchange is retained, not the whole transcript", () => {
  const long = [];
  for (let i = 0; i < 5; i++) {
    long.push({ type: "user", text: `question number ${i}` });
    long.push({ type: "assistant", content: [{ type: "text", text: `answer number ${i}` }] });
  }
  const out = lastExchangeText(long);
  assert.match(out, /answer number 4/);
  assert.doesNotMatch(out, /answer number 0/, "old turns must not be retained");
});