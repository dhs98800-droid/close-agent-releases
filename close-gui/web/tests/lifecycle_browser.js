// Browser/WebView lifecycle acceptance test.
// Run against an isolated Close server through the in-app Browser run_script
// action (this file is a function body with `page` in scope). No model/API key
// is used; the test drives the real production frontend and isolated config.

const report = await page.evaluate(async () => {
  const results = [];
  const appFetch = window.fetch;
  const waitFor = async (predicate, timeout = 5000) => {
    const start = Date.now();
    while (!predicate()) {
      if (Date.now() - start > timeout) throw new Error("waitFor timeout");
      await new Promise((resolve) => setTimeout(resolve, 25));
    }
  };
  const resetUi = (session) => {
    ++historyLoadToken;
    Object.keys(historyToolBuffers).forEach((key) => { delete historyToolBuffers[key]; });
    currentSessionId = session;
    taskSessionMap = {};
    messageListEl.innerHTML = "";
    renderedMsgIds = new Set();
    currentAssistantBubble = null;
    historyLoading = false;
    historyOldestSeq = null;
  };
  const startEvent = (id) => ({
    type: "tool_call_started", task_id: "task-A", session_id: "session-A",
    tool_call_id: id, name: "run_shell", args: { command: "echo test" },
  });
  const finishEvent = (id) => ({
    type: "tool_call_finished", task_id: "task-A", session_id: "session-A",
    tool_call_id: id, name: "run_shell", status: "ok", output: "final result",
    duration_ms: 7, args: { command: "echo test" },
  });
  const cards = (id) => toolCardEls(id);
  const occurrences = (text, needle) => String(text).split(needle).length - 1;
  const test = async (name, fn) => {
    try { await fn(); results.push({ name, ok: true }); }
    catch (error) { results.push({ name, ok: false, error: String(error && error.stack || error) }); }
  };
  const assert = (condition, message) => { if (!condition) throw new Error(message); };

  await waitFor(() => vendorCatalogOrder && vendorWireInput && vendorWireInput.options.length > 0);

  await test("builder asset is loaded before live events", async () => {
    assert(typeof CloseToolCard === "object", "CloseToolCard missing");
    resetUi("session-A");
    handleAgentEvent(startEvent("live-1"));
    assert(cards("live-1").length === 1, "live start did not render exactly one card");
  });

  await test("duplicate starts and finishes are idempotent", async () => {
    resetUi("session-A");
    handleAgentEvent(startEvent("dup-1"));
    handleAgentEvent(startEvent("dup-1"));
    assert(cards("dup-1").length === 1, "duplicate start created a second card");
    handleAgentEvent(finishEvent("dup-1"));
    handleAgentEvent(finishEvent("dup-1"));
    const card = cards("dup-1")[0];
    assert(card.dataset.finalized === "1", "card did not reach terminal state");
    assert(occurrences(card.querySelector(".tool-out").textContent, "final result") === 1, "terminal output duplicated");
  });

  await test("terminal replay plus delayed finish keeps one result", async () => {
    resetUi("session-A");
    renderToolRef({
      id: 101, role: "tool", content: "run_shell ok",
      tool_summary: [{ name: "run_shell", status: "ok", call_id: "replay-1", args: "{}", result: "final result" }],
    }, messageListEl);
    handleAgentEvent(finishEvent("replay-1"));
    assert(cards("replay-1").length === 1, "terminal replay duplicated");
    assert(occurrences(cards("replay-1")[0].querySelector(".tool-out").textContent, "final result") === 1, "replayed result duplicated");
  });

  await test("minimal fallback accepts progress and terminal output", async () => {
    resetUi("session-A");
    appendMinimalToolCard(messageListEl, {
      role: "tool", content: "run_shell running",
      tool_summary: [{ name: "run_shell", status: "running", call_id: "minimal-1", args: "{}" }],
    });
    handleToolProgress({ tool_call_id: "minimal-1", output_delta: "partial" });
    handleAgentEvent(finishEvent("minimal-1"));
    const card = cards("minimal-1")[0];
    assert(card.dataset.finalized === "1", "minimal card did not finish");
    assert(occurrences(card.querySelector(".tool-out").textContent, "final result") === 1, "minimal card output missing/duplicated");
  });

  await test("unknown and other-session events cannot mutate the visible timeline", async () => {
    resetUi("session-B");
    const before = messageListEl.innerHTML;
    handleAgentEvent({ type: "tool_call_started", task_id: "unknown", tool_call_id: "unknown-1", name: "run_shell", args: {} });
    handleAgentEvent(startEvent("wrong-session"));
    handleAgentEvent({ type: "stream_reset", task_id: "task-A", session_id: "session-A" });
    handleAgentEvent({ type: "cancelled", task_id: "task-A", session_id: "session-A" });
    assert(messageListEl.innerHTML === before, "cross-session event changed the timeline");
    assert(cards("unknown-1").length === 0 && cards("wrong-session").length === 0, "cross-session card rendered");
  });

  await test("start racing an older empty history snapshot survives once", async () => {
    resetUi("session-A");
    let release;
    window.fetch = () => new Promise((resolve) => { release = resolve; }).then(() => ({
      ok: true, json: async () => [],
    }));
    const loading = loadHistory("session-A");
    handleAgentEvent(startEvent("race-start"));
    release();
    await loading;
    assert(cards("race-start").length === 1, "racing start was erased or duplicated");
    assert(cards("race-start")[0].dataset.finalized !== "1", "racing start has wrong state");
  });

  await test("finish racing a running snapshot cannot regress to running", async () => {
    resetUi("session-A");
    let release;
    const row = {
      id: 202, seq: 1, role: "tool", content: "run_shell running",
      tool_summary: [{ name: "run_shell", status: "running", call_id: "race-finish", args: "{}", result: "" }],
    };
    window.fetch = () => new Promise((resolve) => { release = resolve; }).then(() => ({
      ok: true, json: async () => [row],
    }));
    const loading = loadHistory("session-A");
    handleAgentEvent(finishEvent("race-finish"));
    release();
    await loading;
    assert(cards("race-finish").length === 1, "racing finish was erased or duplicated");
    assert(cards("race-finish")[0].dataset.finalized === "1", "stale running snapshot won");
    assert(occurrences(cards("race-finish")[0].querySelector(".tool-out").textContent, "final result") === 1, "racing result duplicated");
  });

  await test("stale full and paginated responses cannot enter a new view", async () => {
    resetUi("session-A");
    let release;
    window.fetch = () => new Promise((resolve) => { release = resolve; }).then(() => ({
      ok: true, json: async () => [],
    }));
    const loading = loadHistory("session-A");
    currentSessionId = "session-B";
    ++historyLoadToken;
    messageListEl.innerHTML = "";
    release();
    await loading;
    assert(messageListEl.querySelectorAll(".tool-card").length === 0, "stale full history entered the new view");

    resetUi("session-A");
    historyOldestSeq = 10;
    let releasePage;
    window.fetch = () => new Promise((resolve) => { releasePage = resolve; }).then(() => ({
      ok: true, json: async () => [{ id: 1, seq: 1, role: "assistant", content: "OLD A" }],
    }));
    const pageLoad = loadEarlierHistory();
    currentSessionId = "session-B";
    ++historyLoadToken;
    historyLoading = false;
    messageListEl.innerHTML = "CURRENT B";
    releasePage();
    await pageLoad;
    assert(messageListEl.innerHTML === "CURRENT B", "stale pagination entered the new view");
  });

  await test("replay keeps markdown AND the persisted thinking block", async () => {
    // v1.0.106 regression: replaying an assistant row that carries `reasoning`
    // used to throw NotFoundError inside insertBefore (the thinking block was
    // inserted into the outer .msg instead of its real parent). The whole pane
    // then fell back to plain text: markdown unrendered, thinking gone, tool
    // cards minimal. This case was missing from the previous acceptance run.
    resetUi("session-A");
    const row = {
      id: 909, seq: 1, role: "assistant",
      content: "# Heading\n\n**bold** and `code`\n\n- item a\n- item b",
      reasoning: "step one\nstep two",
    };
    window.fetch = () => Promise.resolve({ ok: true, json: async () => [row] });
    await loadHistory("session-A");
    const body = messageListEl.querySelector(".md-body");
    assert(!!body, "assistant bubble missing after replay");
    assert(!!body.querySelector("h1"), "markdown heading not rendered on replay");
    assert(!!body.querySelector("strong"), "inline markdown not rendered on replay");
    assert(!!body.querySelector("li"), "markdown list not rendered on replay");
    assert(body.textContent.indexOf("# Heading") === -1, "raw markdown leaked as text");
    const think = messageListEl.querySelector(".ref-think");
    assert(!!think, "persisted thinking block missing on replay");
    assert(String(think.dataset.full).indexOf("step one") !== -1, "thinking text not retained");
  });

  await test("one unrenderable row cannot strip formatting from the rest", async () => {
    resetUi("session-A");
    const rows = [
      { id: 910, seq: 1, role: "assistant", content: "**first** is fine", reasoning: "" },
      { id: 911, seq: 2, role: "assistant", content: "**second** must survive", reasoning: "think harder" },
    ];
    window.fetch = () => Promise.resolve({ ok: true, json: async () => rows });
    await loadHistory("session-A");
    const bodies = messageListEl.querySelectorAll(".md-body");
    assert(bodies.length === 2, "both assistant rows must render, got " + bodies.length);
    let strong = 0;
    for (let i = 0; i < bodies.length; i++) if (bodies[i].querySelector("strong")) strong++;
    assert(strong === 2, "markdown must stay rendered in every row, got " + strong);
    assert(!!messageListEl.querySelector(".ref-think"), "thinking block must survive");
  });

  await test("custom vendor preset works through the real settings UI and API", async () => {
    window.fetch = appFetch;
    resetVendorPresetForm();
    vendorIdInput.value = "acme-browser";
    vendorLabelInput.value = "Acme Browser";
    vendorHostsInput.value = "api.acme-browser.example/v1";
    vendorKindInput.value = "remote";
    vendorWireInput.value = "openai";
    vendorDefaultEffortInput.value = "low";
    vendorEffortsInput.value = "low, high";
    vendorContextInput.value = "222000";
    vendorVisionInput.checked = true;
    saveVendorPreset();
    await waitFor(() => vendorCatalogById["acme-browser"]);
    setVendor.value = "acme-browser";
    applySelectedVendorPreset();
    assert(setThinkingWire.value === "openai", "preset dialect not applied");
    assert(setReasoning.value === "low", "preset default effort not applied");
    assert(setContext.value === "222000", "preset context not applied");
    assert(setVision.checked, "preset vision not applied");
    deleteVendorPreset("acme-browser");
    await waitFor(() => !vendorCatalogById["acme-browser"]);
  });

  window.fetch = appFetch;
  return { ok: results.every((r) => r.ok), results };
});

if (!report.ok) {
  throw new Error("Lifecycle browser acceptance failed: " + JSON.stringify(report.results));
}
return report;
