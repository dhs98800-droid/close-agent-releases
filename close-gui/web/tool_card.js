// v1.0.104 (audit **C-05a / F-05 / F-11 / ARCHITECTURE-IMPROVEMENTS §4**) —
// ONE tool-card builder for BOTH the live card and the replayed card.
//
// 1.0.104 had two renderers that produced DIFFERENT DOM trees for the same
// conceptual object:
//
//   live   : .tool-card[data-call]  > .tool-head > … + .tool-detail (args+out)
//   replay : .tool-card[data-replay] > .tool-head > … + .tool-status-line
//
// The replayed card carried no `data-call`, so no live event could ever bind
// to it, and it carried no `.tool-detail`, so the transcript the user saw
// after switching back was NOT the transcript they saw before switching: no
// arguments, no output, no error text. That difference is what the user
// reported as "the tool UI disappeared".
//
// v3.0 R24: the replayed card's `.tool-status-line` block is GONE - the row
// says what happened and the pane behind the chevron holds the rest. A live
// call and a replayed call are the same sentence, drawn by the same
// `buildRowLine`, fed by the same `rowSpec`.
//
// This module is the single builder. The `document` is passed IN (the module
// never reaches for a global), so it can be unit-tested against a tiny DOM
// shim with plain Node — no browser, no bundler.
//
// UMD, like `subagent_group.js`.
(function (root, factory) {
  if (typeof module === "object" && module.exports) {
    module.exports = factory();
  } else {
    root.CloseToolCard = factory();
  }
})(typeof self !== "undefined" ? self : this, function () {
  "use strict";

  /// Single-line args summary for the tool head preview.
  /// v3.0 (#7): the head line has to answer "what did it actually run?".
  ///
  /// The old order checked code/path/query and then dumped raw JSON, so the one
  /// tool users watch most — run_shell — showed `{"command":"…"}` or nothing at
  /// all, and a file edit showed a path plus a blob of diff JSON. The primary
  /// argument of each tool now leads, newlines collapsed (a heredoc must not
  /// break the row), capped so the row stays one line.
  function clip(v, n) {
    return String(v == null ? "" : v).replace(/\s+/g, " ").trim().slice(0, n || 80);
  }
  // v3.0.5 (B-15): a row NEVER shows raw JSON.
  //
  // The old last resort was `JSON.stringify(args)`, so a tool the template
  // table does not know (or a payload the parser rescued into a single
  // `preview` key) printed `{"preview":"{\"content\":\"#!/usr/bin/env python3…`
  // into the one line the user reads. A tool ROW is a summary; raw JSON belongs
  // in the detail pane, which is what the expander is for.
  //
  // The rule: take the FIRST meaningful string from the keys that name a tool
  // call's subject, in a fixed order; if none has one, say the parameters are
  // unavailable (the same wording B-02 settled on) instead of inventing text.
  var ARG_KEYS = [
    "command", "cmd", "path", "file_path", "name", "query", "pattern",
    "url", "goal", "task", "code", "preview"
  ];

  // True when a candidate is really a string the row can print: not an object,
  // not a JSON blob, not a single character.
  function usableArgText(v) {
    if (v == null) return "";
    if (typeof v === "object") return "";
    var s = clip(v, 200);
    if (!s) return "";
    // A value that IS json (the salvage path stores raw text in `preview`)
    // is not a summary. One leading bracket is enough to know.
    var c = s.charAt(0);
    if (c === "{" || c === "[") return "";
    if (s === "null" || s === "true" || s === "false") return "";
    if (s.charAt(0) === "\"" && s.charAt(s.length - 1) === "\"") return "";
    return s;
  }

  function summarizeArgs(args) {
    if (!args) return "";
    if (typeof args === "string") return usableArgText(args);
    // v3.0.11: a call whose arguments were cut into `{"preview":"<raw json>"}`
    // can still name its object. Recover the original fields first; the raw
    // wrapper is not a parameter any tool understands.
    var rec = recoverPreviewArgs(args, true);
    const a = (rec.fromPreview && rec.args && typeof rec.args === "object") ? rec.args : args;
    // R24-B: an argument object with no keys has nothing to say. "{}" used to
    // be printed as if it were the call's object; it is not, and a row that
    // says "{}" says nothing at all.
    if (Object.keys(a).length === 0) return "";
    for (var i = 0; i < ARG_KEYS.length; i++) {
      var k = ARG_KEYS[i];
      var s = usableArgText(a[k]);
      if (!s) continue;
      if (k === "command" || k === "cmd") return "$ " + clip(a[k], 90);
      if (k === "pattern") return "pattern: " + clip(s, 60);
      if (k === "query") return "query: " + clip(s, 80);
      if (k === "code") return "code: " + clip(s, 80);
      if (k === "preview") return clip(s, 80);
      return clip(s, 80);
    }
    // v3.0.5 (B-15): no JSON, ever. An object whose keys are all numbers,
    // booleans or nested objects says nothing on one line.
    return "";
  }

  /// v3.0.11: recover the ORIGINAL argument object out of a salvage preview.
  ///
  /// The protocol cuts big arguments to a 200-char JSON prefix; the salvage
  /// path stores that prefix under `preview`. A complete prefix parses back
  /// directly. A TRUNCATED prefix is missing its closing braces/quotes, so we
  /// scan its top-level key/value pairs and keep every field that did arrive
  /// (path, file_path, content, command, pattern, ...). The result is marked
  /// incomplete, so no count is measured from half a payload.
  function scanJsonObjectPrefix(text) {
    var s = String(text || "");
    var n = s.length;
    var i = 0;
    var obj = {};
    var any = false;
    function isWs(c) {
      return c === " " || c === "\t" || c === "\n" || c === "\r";
    }
    function ws() { while (i < n && isWs(s.charAt(i))) i++; }
    function parseString() {
      // s.charAt(i) === '"'
      i++;
      var out = "";
      var closed = false;
      while (i < n) {
        var c = s.charAt(i++);
        if (c === '"') { closed = true; break; }
        if (c === "\\") {
          if (i >= n) break;
          var e = s.charAt(i++);
          if (e === '"' || e === "\\" || e === "/") out += e;
          else if (e === "b") out += "\b";
          else if (e === "f") out += "\f";
          else if (e === "n") out += "\n";
          else if (e === "r") out += "\r";
          else if (e === "t") out += "\t";
          else if (e === "u") {
            var hex = s.slice(i, i + 4);
            if (hex.length === 4 && /^[0-9a-fA-F]{4}$/.test(hex)) {
              out += String.fromCharCode(parseInt(hex, 16));
              i += 4;
            } else {
              break;
            }
          } else {
            out += e;
          }
        } else {
          out += c;
        }
      }
      return { value: out, closed: closed };
    }
    function skipContainer() {
      var depth = 0;
      var inStr = false;
      while (i < n) {
        var c = s.charAt(i++);
        if (inStr) {
          if (c === "\\") { if (i < n) i++; continue; }
          if (c === '"') inStr = false;
          continue;
        }
        if (c === '"') inStr = true;
        else if (c === "{" || c === "[") depth++;
        else if (c === "}" || c === "]") {
          depth--;
          if (depth <= 0) return true;
        }
      }
      return false;
    }
    function parseValue() {
      ws();
      if (i >= n) return { ok: false };
      var c = s.charAt(i);
      if (c === '"') {
        var str = parseString();
        if (!str.closed) return { ok: true, value: str.value, truncated: true };
        return { ok: true, value: str.value };
      }
      if (c === "{" || c === "[") {
        var closed = skipContainer();
        return { ok: closed, value: undefined, truncated: !closed };
      }
      var start = i;
      while (i < n) {
        var ch = s.charAt(i);
        if (ch === "," || ch === "}" || ch === "]" || isWs(ch)) break;
        i++;
      }
      var tok = s.slice(start, i);
      if (!tok) return { ok: false };
      var val;
      try { val = JSON.parse(tok); } catch (e) { return { ok: false }; }
      return { ok: true, value: val };
    }
    ws();
    if (s.charAt(i) !== "{") return { obj: {}, complete: false };
    i++;
    while (i < n) {
      ws();
      if (s.charAt(i) === "}") break;
      if (s.charAt(i) !== '"') break;
      var key = parseString();
      if (!key.closed) break;
      ws();
      if (s.charAt(i) !== ":") break;
      i++;
      var val = parseValue();
      if (!val.ok) break;
      if (val.value !== undefined) {
        obj[key.value] = val.value;
        any = true;
      }
      if (val.truncated) break;
      ws();
      if (s.charAt(i) === ",") { i++; continue; }
      break;
    }
    return { obj: any ? obj : {}, complete: false };
  }

  function recoverPreviewText(text) {
    var trimmed = String(text || "").trim();
    if (trimmed.charAt(0) !== "{") return null;
    try {
      var parsed = JSON.parse(trimmed);
      if (parsed && typeof parsed === "object" && !Array.isArray(parsed)) {
        return { args: parsed, complete: true };
      }
    } catch (e) { /* a cut prefix: scan the fields that arrived */ }
    return { args: scanJsonObjectPrefix(trimmed).obj, complete: false };
  }

  /// v3.0.11: parse an argument value from an event or a persisted row.
  /// A truncated raw JSON prefix is salvaged field by field instead of being
  /// dropped as "no arguments yet". "null"/"" still means not arrived.
  function parseArgsValue(args) {
    var a = args;
    if (typeof a === "string") {
      var trimmed = a.trim();
      if (!trimmed || trimmed === "null") return null;
      try {
        a = JSON.parse(trimmed);
      } catch (e) {
        if (trimmed.charAt(0) === "{") return scanJsonObjectPrefix(trimmed).obj;
        return null;
      }
    }
    if (a == null || typeof a !== "object") return null;
    return a;
  }

  function recoverPreviewArgs(a, complete) {
    if (!a || typeof a !== "object" || Array.isArray(a)) {
      return { args: a, complete: complete, fromPreview: false };
    }
    if (typeof a.preview !== "string") {
      return { args: a, complete: complete, fromPreview: false };
    }
    // The salvage wrapper is only `preview`; the protocol's ToolCallArgs may
    // also carry its byte/truncated metadata. Any other key is a real argument
    // and must not be replaced.
    var keys = Object.keys(a);
    var metaOnly = keys.every(function (k) {
      return k === "preview" || k === "bytes" || k === "truncated" || k === "full";
    });
    if (!metaOnly) {
      return { args: a, complete: complete, fromPreview: false };
    }
    var trimmed = a.preview.trim();
    if (trimmed.charAt(0) !== "{") {
      return { args: a, complete: complete, fromPreview: false };
    }
    var rec = recoverPreviewText(trimmed);
    return {
      args: rec.args || {},
      complete: complete && rec.complete,
      fromPreview: true
    };
  }

  /// v3.0.11: the object name a SUCCESSFUL call reported in its own output.
  ///
  /// Only reached when the arguments could not name the object. Only the name
  /// is taken; no count or size is read from the result text. A failed call
  /// never calls this — the 3.0.9 rule keeps failed rows to what the
  /// arguments carried plus the failure reason.
  function resultObjectName(tool, result) {
    var t = String(tool || "").toLowerCase();
    var text = result == null ? "" : String(result);
    if (!text) return "";
    var lines = text.split("\n");
    var i;
    if (t === "write_file" || t === "create_file") {
      for (i = 0; i < lines.length; i++) {
        var line = lines[i];
        if (line.indexOf("wrote ") !== 0) continue;
        var at = line.indexOf(" bytes to ");
        if (at < 0) continue;
        var rest = line.slice(at + 10).trim();
        var open = rest.lastIndexOf(" (");
        if (open > 0 && rest.charAt(rest.length - 1) === ")") {
          rest = rest.slice(0, open).trim();
        }
        if (rest) return baseName(rest);
      }
      return "";
    }
    if (t === "edit_file" || t === "multi_edit") {
      for (i = 0; i < lines.length; i++) {
        if (lines[i].indexOf("edited:") === 0) return baseName(lines[i].slice(7).trim());
      }
      return "";
    }
    if (t === "delete_file") {
      for (i = 0; i < lines.length; i++) {
        if (lines[i].indexOf("moved to trash:") !== 0) continue;
        var rest = lines[i].slice(15).trim();
        var arrow = rest.indexOf(" -> ");
        if (arrow >= 0) rest = rest.slice(0, arrow).trim();
        if (rest) return baseName(rest);
      }
      return "";
    }
    if (t === "smart_apply") {
      try {
        var obj = JSON.parse(text);
        if (obj && typeof obj === "object" && obj.ok !== false && typeof obj.path === "string") {
          return baseName(obj.path);
        }
      } catch (e) { /* not json: no name */ }
      return "";
    }
    if (t === "apply_patch") {
      if (!lines.length || lines[0].indexOf("Success.") !== 0) return "";
      for (i = 1; i < lines.length; i++) {
        var line = lines[i];
        if (line.indexOf("R ") === 0) {
          var a = line.indexOf(" -> ");
          if (a < 0) continue;
          var b = line.indexOf(" (+", a);
          var end = b >= 0 ? b : line.length;
          var target = line.slice(a + 4, end).trim();
          if (target) return baseName(target);
          continue;
        }
        if (line.indexOf("M ") === 0 || line.indexOf("A ") === 0 || line.indexOf("D ") === 0) {
          var plus = line.indexOf(" (+");
          if (plus > 2) return baseName(line.slice(2, plus).trim());
          continue;
        }
        var suffix = " (no change)";
        if (line.indexOf("  ") === 0 && line.slice(-suffix.length) === suffix) {
          return baseName(line.slice(0, line.length - suffix.length).trim());
        }
      }
      return "";
    }
    if (t === "smart_patch") {
      for (i = 0; i < lines.length; i++) {
        var line = lines[i];
        if (line.indexOf("+++ b/") === 0) return baseName(line.slice(6).trim());
        if (line.indexOf("## ") === 0) return baseName(line.slice(3).trim());
      }
      return "";
    }
    if (t === "read_file" || t === "read_multiple_files" || t === "read") {
      for (i = 0; i < lines.length; i++) {
        if (lines[i].indexOf("path:") !== 0) continue;
        var rest = lines[i].slice(5).trim();
        var open = rest.lastIndexOf(" (");
        if (open > 0 && rest.charAt(rest.length - 1) === ")") {
          rest = rest.slice(0, open).trim();
        }
        if (rest) return baseName(rest);
      }
      return "";
    }
    if (t === "list_dir") {
      if (!lines.length) return "";
      var line = lines[0];
      var at = line.indexOf(" in ");
      if (at < 0) return "";
      var rest = line.slice(at + 4).trim();
      if (rest.charAt(rest.length - 1) === ":") rest = rest.slice(0, -1).trim();
      return rest ? baseName(rest) : "";
    }
    if (t === "directory_tree") {
      if (!lines.length) return "";
      var first = lines[0].trim().replace(/[\\/]+$/, "");
      return first ? baseName(first) : "";
    }
    if (t === "glob_files" || t === "glob" || t === "find_files") {
      if (!lines.length) return "";
      var marker = " for `";
      var at = lines[0].indexOf(marker);
      if (at < 0) return "";
      var rest = lines[0].slice(at + marker.length);
      var end = rest.indexOf("`");
      return end >= 0 ? baseName(rest.slice(0, end)) : "";
    }
    if (t === "grep" || t === "grep_files" || t === "smart_grep" || t === "search"
        || t === "find_symbol" || t === "find_references") {
      if (t === "smart_grep") {
        try {
          var obj = JSON.parse(text);
          if (obj && typeof obj === "object" && typeof obj.pattern === "string" && obj.pattern) {
            return obj.pattern.trim();
          }
        } catch (e) { /* fall through to the plain header */ }
      }
      for (i = 0; i < lines.length && i < 3; i++) {
        var line = lines[i];
        if (!/^(\d|no )/.test(line)) continue;
        var idx = line.indexOf(" for '");
        var skip = 6;
        if (idx < 0) { idx = line.indexOf(" of '"); skip = 5; }
        if (idx < 0) continue;
        var rest = line.slice(idx + skip);
        var end = rest.lastIndexOf("'");
        if (end < 0) continue;
        var val = rest.slice(0, end).trim();
        if (val) return val;
      }
      return "";
    }
    if (t === "web_search") {
      for (i = 0; i < lines.length && i < 3; i++) {
        var line = lines[i];
        var marker = "no results for '";
        if (line.indexOf(marker) !== 0) continue;
        var rest = line.slice(marker.length);
        var end = rest.lastIndexOf("'");
        if (end >= 0) {
          var val = rest.slice(0, end).trim();
          if (val) return val;
        }
      }
      return "";
    }
    if (t === "fetch_page" || t === "web_fetch") {
      if (!lines.length || lines[0].indexOf("url:") !== 0) return "";
      var u = lines[0].slice(4).trim();
      if (!u) return "";
      return hostOf(u) || clipTail(u, 40);
    }
    return "";
  }


  // --- v3.0 R4-A: the ONE line a tool call gets -------------------------
  //
  // A call used to be a card: 12px padding + 12px radius + border + margin =
  // 56px of chrome around a 24px row, and 72% wide. Ten calls filled a screen.
  // The line below is the whole visible record: verb, object, the numbers that
  // matter, nothing else. It is a PURE function - no DOM, no globals - so a
  // snapshot test can pin all of it.
  //
  // Rule 4 of the spec: a number that did not come from the call is NOT
  // invented. When the count is unknown the line says unknown rather than a
  // plausible-looking figure.
  // --- v3.0 R6-A: the ONE line a tool call gets -------------------------
  //
  // The row answers two questions — WHAT happened, to WHAT — and nothing
  // else. The exit code and the duration moved to the expanded pane first
  // line; the numbers of the whole run moved to the turn receipt. Every
  // word here comes from close-core/data/tool-text.json, the same table the
  // CLI reads (generated into tool_text.js), so the two front ends cannot
  // drift into two different sentences.
  //
  // The line is still a PURE function (no DOM), so a snapshot test pins it.

  /// The language tool rows are written in: the app own choice, English otherwise.
  function langNow() {
    try {
      if (typeof currentLang === "string" && currentLang) return currentLang;
    } catch (e) { /* app-core has not run yet */ }
    return "en";
  }

  /// The shared row table, as shipped in tool_text.js.
  function rowTable() {
    var T = (typeof CloseToolText !== "undefined") ? CloseToolText : null;
    if (!T) return null;
    var lang = langNow();
    if (T[lang]) return T[lang];
    // The table ships exactly one built-in language, so anything else falls
    // back to English; the default when currentLang is unset is English too.
    return T.en || null;
  }

  /// One template from the table, or "" when the table is absent.
  function tpl(key) {
    var dict = rowTable();
    var s = dict && dict[key];
    return typeof s === "string" ? s : "";
  }

  /// Fill {name} placeholders in a template.
  function fill(key, vars) {
    var s = tpl(key);
    if (!s) return "";
    Object.keys(vars || {}).forEach(function (k) {
      s = s.split("{" + k + "}").join(String(vars[k]));
    });
    return s;
  }

  /// The fixed order of a run summary: think -> view files -> run commands -> edit -> search -> other.
  ///
  /// R24-D: the reference order puts the FILES a run looked at before the
  /// commands it ran, and calls that class view, not read — the
  /// row below already says read file for the call itself.
  var SUMMARY_ORDER = ["think", "read", "run", "write", "search", "other"];

  /// One phrase per class that actually happened, in that fixed order.
  /// Returned as template + number so the DOM can keep the digits tabular.
  function summaryParts(counts) {
    var out = [];
    for (var i = 0; i < SUMMARY_ORDER.length; i += 1) {
      var cat = SUMMARY_ORDER[i];
      var n = counts && counts[cat] ? counts[cat] : 0;
      if (!n) continue;
      var t = tpl("sum." + cat);
      if (!t) continue;
      out.push({ tpl: t, n: n });
    }
    return out;
  }

  /// The sentence a run gets: 2 thoughts, 3 commands. Comma-joined, no
  /// duration — the duration belongs to the turn receipt, not to this line.
  function summaryLine(counts) {
    var parts = summaryParts(counts);
    var sep = tpl("sum.join") || ", ";
    return parts
      .map(function (part) { return part.tpl.split("{n}").join(String(part.n)); })
      .join(sep);
  }

  /// v3.0 R7-0: which group owns which chain-of-thought.
  ///
  /// `bodies` and `thinks` are positions in the SAME document order (the turn's
  /// children walked top to bottom; every reasoning block takes one slot). A
  /// thought counts for the last group that starts at or before it, and for the
  /// first group of the turn when it comes before all of them. Pure, so the rule
  /// is pinned without a DOM.
  function assignThinks(bodyPositions, thinkPositions) {
    var bodies = Array.isArray(bodyPositions) ? bodyPositions : [];
    var thinks = Array.isArray(thinkPositions) ? thinkPositions : [];
    var counts = [];
    for (var b = 0; b < bodies.length; b += 1) counts.push(0);
    if (!bodies.length) return counts;
    for (var i = 0; i < thinks.length; i += 1) {
      var at = Number(thinks[i]);
      var owner = 0;
      for (var j = 0; j < bodies.length; j += 1) {
        if (Number(bodies[j]) <= at) owner = j;
      }
      counts[owner] += 1;
    }
    return counts;
  }

  /// Count non-empty lines - the honest way to say "12 items" from a listing.
  function countLines(text) {
    if (text == null) return -1;
    var lines = String(text).split("\n").filter(function (l) { return l.trim() !== ""; });
    return lines.length;
  }

  /// The exit code a shell result actually reported, or null when it did not.
  function exitCodeFrom(result) {
    if (result == null) return null;
    var m = String(result).match(/exit(?:ed)?\s*(?:code|status)?[:\s]*(-?\d+)/i);
    return m ? Number(m[1]) : null;
  }

  /// The first line of a failure, clipped: a tooltip is one line too.
  /// v3.1.1: an exec tool that exited non-zero reports `exit_code=N` on its
  /// first line; use the shared localized exit code N template so the GUI, the
  /// replayed card and the CLI print the same failure reason — never a raw
  /// "exit_code=1" and never an output amount.
  function failureReason(result) {
    if (result == null) return "";
    var first = String(result).split("\n").find(function (l) { return l.trim() !== ""; });
    if (!first) return "";
    var line = first.replace(/\r$/, "").trim();
    var ex = /^exit_code\s*=\s*(-?\d+)/i.exec(line);
    if (ex) {
      var templ = tpl("detail.exit.notime");
      if (templ) return clipTail(templ.split("{code}").join(String(Number(ex[1]))), 60);
      return clipTail("exit " + Number(ex[1]), 60);
    }
    return clipTail(line.replace(/^error:\s*/i, "").trim(), 60);
  }

  /// The +N -M of an edit. The numbers are counted from the payload the call
  /// actually carried; a file that only adds says -0 rather than omitting it.
  /// v3.0 R7-A: the numbers of an edit, or nulls when the call carried no
  /// diff. null is NOT zero — a write_file payload has added lines and no
  /// removed ones to count, and printing -0 would be a number nobody measured.
  function editCounts(a) {
    var src = String((a && (a.patch || a.diff || a.input)) || "");
    var add = 0;
    var del = 0;
    var sawDiffLine = false;
    src.split("\n").forEach(function (l) {
      if (l.indexOf("+++") === 0 || l.indexOf("---") === 0) return;
      if (l.charAt(0) === "+") { add += 1; sawDiffLine = true; }
      else if (l.charAt(0) === "-") { del += 1; sawDiffLine = true; }
    });
    if (!sawDiffLine) return { add: null, del: null };
    return { add: add, del: del };
  }

  /// `↓ +61 ↑ -0` — the arrows the spec asks for. A null count renders as `?`
  /// and never as a plausible zero, so the row cannot claim a diff it did not
  /// read. The digits keep their sign so the stylesheet can colour them apart.
  /// v3.0.3 B-01: the runtime's measured counts, when it sent them.
  ///
  /// `extra.edit` is filled by the host from the `tool_file_changes` event (the
  /// journal's before-image against the file on disk). A change with no
  /// measurement carries a note instead, and the row keeps "?".
  function editMeasured(extra) {
    var e = extra && extra.edit;
    if (!e || typeof e !== "object") return null;
    if (e.newFile) return { newFile: true, added: 0, removed: 0 };
    if (e.added == null || e.removed == null) return null;
    return { newFile: false, added: Number(e.added), removed: Number(e.removed) };
  }

  /// v3.0.3 B-02: whether a finished row reads as FAILED.
  ///
  /// The ONLY input is the tool's terminal status. Missing parameters change
  /// the sentence (parameters unavailable) and nothing else — the call itself succeeded, so
  /// a red "failed" row next to a written file was a lie the user could see.
  function rowFailed(status) {
    return isErrorStatus(status);
  }

  function editCountText(add, del) {
    var t = tpl("edit.count") || "↓ {add} ↑ {del}";
    var a = (add == null) ? "?" : ("+" + add);
    var d = (del == null) ? "?" : ("-" + del);
    return t.split("{add}").join(a).split("{del}").join(d);
  }

  /// The real name of a sub-agent: the task title the model gave it, or the
  /// first clause of the task. Both are data the call carried, never a guess.
  function subagentName(a, extra) {
    if (extra && extra.subagentName) return clipTail(extra.subagentName, 24);
    var raw = String((a && (a.title || a.task || a.goal || a.description)) || "");
    var first = raw.split(/[\n\u3002\uff1b;]/)[0];
    return clipTail(first, 24) || (typeof t === "function" ? t("tool.subagentName") : "subagent");
  }

  /// v3.0.9: a FAILED row names the call's object and nothing else.
  ///
  /// A failed call did not complete, so its row must not carry a completion
  /// verb (read / edited / ran …) and must not print a number derived from
  /// the error text (a one-line error is not "whole file, 1 line"). Only the object
  /// the call was about survives; the failure marker appends the reason.
  function failureObject(key, v) {
    v = v || {};
    switch (key) {
      case "line.run": return v.cmd;
      case "line.read.plain":
      case "line.read.range":
      case "line.read.whole":
      case "line.edit":
      case "line.list":
      case "line.symbol":
      case "line.refs":
      case "line.help":
      case "line.skill":
      case "line.delete":
      case "line.agent.start":
      case "line.agent.done": return v.name;
      case "line.search": return v.pattern;
      case "line.web": return v.query;
      case "line.fetch": return v.host;
      case "line.advisor": return v.model;
      case "line.image": return v.prompt;
      case "line.ask": return v.q;
      case "line.workspace":
        return oneLine(String(v.action == null ? "" : v.action) + " " + String(v.target == null ? "" : v.target));
      case "line.task": return tpl("line.obj.task");
      case "line.todo": return tpl("line.obj.todo");
      case "line.think": return tpl("line.think");
      case "line.schedule_create": return v.title;
      case "line.schedule_view":
      case "line.schedule_edit":
      case "line.team_task_get":
      case "line.memory_delete": return v.id;
      case "line.create_goal":
      case "line.ralph": return v.objective;
      case "line.update_goal":
      case "line.team_task_update":
        return oneLine(String(v.id == null ? "" : v.id) + " " + String(v.action == null ? "" : v.action));
      case "line.team_task_create": return v.subject;
      case "line.workflow": return v.name;
      case "line.memory_write": return v.text;
      case "line.memory_search": return v.query;
      case "line.fork_agent": return v.task;
      case "line.delegate_external_agent": return v.provider;
      case "line.unknown": return v.args;
      default: return "";
    }
  }

  /// The row a call gets, as data: template key, values, which value is a
  /// file name that needs a file icon, and whether the count is +N -M.
  ///
  /// Extra carries what only the host knows (the live sub-agent name).
  function rowSpec(name, args, status, result, extra) {
    var tool = String(name || "tool").toLowerCase();
    var failed = isErrorStatus(status);
    // R24-B: "the arguments are an empty object" and "the arguments have not
    // arrived yet" are two different facts. Only the first one is a failure -
    // a call whose arguments are still streaming is not a broken call.
    var known = args != null && typeof args === "object";
    // R24: whether the arguments arrived WHOLE. A truncated payload has no
    // counts to give - a row that says "+17 -0" after seeing half a patch is
    // a number nobody measured, so an incomplete payload counts nothing.
    var complete = !(extra && extra.argsComplete === false);
    // v3.0.11: a call whose big arguments were cut into a `preview` wrapper
    // is parsed back into the original fields. A cut prefix is incomplete, so
    // no count may be taken from half a payload.
    var rec = known ? recoverPreviewArgs(args, complete)
      : { args: known ? args : {}, complete: complete, fromPreview: false };
    var a = rec.args && typeof rec.args === "object" ? rec.args : {};
    complete = rec.complete;
    var fromPreview = rec.fromPreview;
    var succeeded = status === "ok" || status === "success";
    var spec = { key: "line.unknown", vars: {}, roles: {}, fileIcon: false, cls: "other", argsKnown: known };
    function put(k, v) { spec.vars[k] = v; spec.roles[k] = "object"; }
    // R24-B: the arguments could not be read. The row says WHICH call it was
    // and that its parameters are unavailable - never "{}" and never an empty
    // gap where the object should be. v3.0.8 B-16: this flag rewrites the
    // SENTENCE only. Whether the row reads as failed is rowFailed(status),
    // below and in every renderer - the two are not the same question.
    function noParams(key) {
      if (!known) return;
      // v3.0.11: a failed preview remnant must still read as the 3.0.9 failed
      // row (object if recoverable + reason), not as "parameters unavailable".
      if (fromPreview && failed) return;
      spec.key = key;
      spec.noParams = true;
    }
    // v3.0.11: a SUCCESSFUL call never says "parameters unavailable". When neither the
    // arguments nor the result name the object, the row names the call and
    // its completed status from the shared table.
    function doneRow() {
      var label = clipTail(String(name || ""), 24);
      spec.key = "line.done";
      spec.vars = { name: label };
      spec.roles = { name: "object" };
      spec.noParams = false;
      spec.fileIcon = false;
      spec.toolName = label;
      if (!tpl("line.done")) {
        spec.parts = label ? [{ text: label, role: "object" }] : [];
      }
    }

    if (/^(run_shell|python_exec|cargo_exec|bash|shell|run_command|exec_command)$/.test(tool)) {
      spec.cls = "run";
      var cmdText = a.command || a.cmd || "";
      if (!cmdText && known) {
        if (succeeded) doneRow();
        else noParams("line.run.noparams");
      } else {
        spec.key = "line.run";
        put("cmd", clipTail(cmdText, 64));
      }
    } else if (/^(read_file|read_multiple_files|read)$/.test(tool)) {
      spec.cls = "read";
      var bn = baseName(a.path || a.file_path || "");
      if (!bn) {
        var rnRead = succeeded ? resultObjectName(tool, result) : "";
        if (rnRead) {
          spec.key = "line.read.plain";
          put("name", rnRead);
        } else if (succeeded) {
          doneRow();
        } else if (known) {
          noParams("line.read.noparams");
        } else {
          spec.key = "line.read.plain";
          put("name", "");
        }
      } else {
      // v3.0 R14-F (D-05): the read_file schema names the range start_line /
      // end_line; the row was reading offset / limit, which that schema never
      // carries, so every ranged read rendered as a plain "read x".
      var from = a.start_line != null ? Number(a.start_line)
        : (a.offset != null ? Number(a.offset) : null);
      var to = a.end_line != null ? Number(a.end_line) : null;
      if (to == null && from != null && a.limit != null) {
        to = Math.max(0, from + Number(a.limit) - 1);
      }
      if (from != null || to != null) {
        spec.key = "line.read.range";
        put("name", bn);
        put("from", from == null ? 1 : from);
        put("to", to == null ? "…" : to);
      } else if (!failed && countLines(result) > 0) {
        spec.key = "line.read.whole";
        put("name", bn);
        put("n", countLines(result));
      } else {
        spec.key = "line.read.plain";
        put("name", bn);
      }
      }
    } else if (/^(write_file|create_file)$/.test(tool)) {
      spec.key = "line.edit";
      spec.cls = "write";
      spec.fileIcon = true;
      var content = a.content == null ? "" : String(a.content);
      var n = content === "" ? 0 : content.split("\n").length;
      // v3.0 R14-F (D-09): a name that is missing must not become an empty gap in
      // the sentence ("Edited  ↓ +0 ↑ ?"). R24-B: when the call carries no
      // usable path either, the row says the parameters are unavailable -
      // "{}" is not a file name.
      var wname = baseName(a.path || a.file_path || "");
      if (!wname) {
        var rnWrite = succeeded ? resultObjectName(tool, result) : "";
        if (rnWrite) {
          spec.key = "line.edit";
          put("name", rnWrite);
          spec.vars.count = editCountText(null, tool === "create_file" ? 0 : null);
          spec.roles.count = "num";
        } else if (succeeded) {
          doneRow();
        } else if (known) {
          noParams("line.edit.noparams");
        } else {
          spec.key = "line.edit";
          put("name", "");
        }
      } else {
        spec.key = "line.edit";
        put("name", wname);
      // A create_file writes a file that did not exist, so nothing was removed;
      // a write_file may overwrite, and the call does not carry what it
      // replaced. One of those numbers is knowable and the other is not.
      //
      // v3.0.3 B-01: when the runtime measured the change (journal before-image
      // vs the file on disk), THOSE numbers win: a write_file overwrite now
      // says -3 instead of "?", and a created file says new file instead of
      // inventing a diff. No measurement = the old, honest "?".
      var measured = editMeasured(extra);
      if (measured && measured.newFile) {
        spec.vars.count = tpl("edit.newfile") || "new file";
        spec.roles.count = "num";
      } else if (measured) {
        spec.vars.count = editCountText(measured.added, measured.removed);
        spec.roles.count = "num";
      } else if (known) {
        spec.vars.count = editCountText(complete ? n : null, tool === "create_file" ? 0 : null);
        spec.roles.count = "num";
      }
      }
    } else if (/^(apply_patch|edit_file|multi_edit|smart_patch|smart_apply)$/.test(tool)) {
      spec.cls = "write";
      spec.fileIcon = true;
      var targets = patchTargets(a);
      var c = editCounts(a);
      var pname = targets[0] || baseName(a.path || a.file_path || "");
      if (!pname) {
        var rnPatch = succeeded ? resultObjectName(tool, result) : "";
        if (rnPatch) {
          spec.key = "line.edit";
          put("name", rnPatch);
          spec.vars.count = editCountText(null, null);
          spec.roles.count = "num";
        } else if (succeeded) {
          doneRow();
        } else if (known) {
          noParams("line.edit.noparams");
        } else {
          spec.key = "line.edit";
          put("name", "");
        }
      } else {
        spec.key = "line.edit";
        put("name", pname);
        // v3.0.3 B-01: the measured pair (journal backup vs disk) is the
        // ground truth and also covers a patch that arrives truncated.
        var measuredPatch = editMeasured(extra);
        if (measuredPatch && measuredPatch.newFile) {
          spec.vars.count = tpl("edit.newfile") || "new file";
        } else if (measuredPatch) {
          spec.vars.count = editCountText(measuredPatch.added, measuredPatch.removed);
        } else {
          spec.vars.count = editCountText(complete ? c.add : null, complete ? c.del : null);
        }
        spec.roles.count = "num";
      }
    } else if (/^(grep|grep_files|smart_grep|search)$/.test(tool)) {
      spec.cls = "search";
      var pattern = a.pattern || a.query || a.regex || a.needle || "";
      if (!pattern && succeeded) {
        var rnGrep = resultObjectName(tool, result);
        if (rnGrep) {
          spec.key = "line.search";
          put("pattern", clipTail(rnGrep, 40));
          put("n", tpl("unknown") || "unknown");
        } else {
          doneRow();
        }
      } else {
        spec.key = "line.search";
        put("pattern", clipTail(pattern, 40));
        var hits = failed ? -1 : countLines(result);
        put("n", hits < 0 ? (tpl("unknown") || "unknown") : hits);
      }
    } else if (/^(list_dir|glob_files|glob|find_files|ls|directory_tree)$/.test(tool)) {
      spec.cls = "search";
      var rawListName = baseName(a.path || a.dir || a.root || a.pattern || "");
      if (!rawListName && succeeded) {
        var rnList = resultObjectName(tool, result);
        if (rnList) {
          spec.key = "line.list";
          put("name", rnList);
          put("n", tpl("unknown") || "unknown");
        } else {
          doneRow();
        }
      } else {
        spec.key = "line.list";
        put("name", rawListName || ".");
        var items = failed ? -1 : countLines(result);
        put("n", items < 0 ? (tpl("unknown") || "unknown") : items);
      }
    } else if (tool === "find_symbol") {
      spec.cls = "search";
      var symName = a.name || a.symbol || a.query || "";
      if (!symName && succeeded) {
        var rnSym = resultObjectName(tool, result);
        if (rnSym) {
          spec.key = "line.symbol";
          put("name", rnSym);
          put("n", tpl("unknown") || "unknown");
        } else {
          doneRow();
        }
      } else {
        spec.key = "line.symbol";
        put("name", symName);
        var defs = failed ? -1 : countLines(result);
        put("n", defs < 0 ? (tpl("unknown") || "unknown") : defs);
      }
    } else if (tool === "find_references") {
      spec.cls = "search";
      var refName = a.name || a.symbol || a.query || "";
      if (!refName && succeeded) {
        var rnRef = resultObjectName(tool, result);
        if (rnRef) {
          spec.key = "line.refs";
          put("name", rnRef);
          put("n", tpl("unknown") || "unknown");
        } else {
          doneRow();
        }
      } else {
        spec.key = "line.refs";
        put("name", refName);
        var refs = failed ? -1 : countLines(result);
        put("n", refs < 0 ? (tpl("unknown") || "unknown") : refs);
      }
    } else if (tool === "web_search") {
      spec.cls = "search";
      var webQuery = a.query || a.q || "";
      if (!webQuery && succeeded) {
        var rnWeb = resultObjectName(tool, result);
        if (rnWeb) {
          spec.key = "line.web";
          put("query", clipTail(rnWeb, 40));
          put("n", tpl("unknown") || "unknown");
        } else {
          doneRow();
        }
      } else {
        spec.key = "line.web";
        put("query", clipTail(webQuery, 40));
        var lines = failed ? -1 : countLines(result);
        var found = lines < 0 ? -1 : Math.max(1, Math.round(lines / 3));
        put("n", found < 0 ? (tpl("unknown") || "unknown") : found);
      }
    } else if (/^(fetch_page|web_fetch)$/.test(tool)) {
      spec.cls = "browse";
      var fetchHost = hostOf(a.url || "") || clipTail(a.url || "", 40);
      if (!fetchHost && succeeded) {
        var rnFetch = resultObjectName(tool, result);
        if (rnFetch) {
          spec.key = "line.fetch";
          put("host", rnFetch);
        } else {
          doneRow();
        }
      } else {
        spec.key = "line.fetch";
        put("host", fetchHost);
      }
    } else if (tool === "view_task") {
      spec.key = "line.task";
      spec.cls = "read";
    } else if (/^(spawn_agent|close_dispatch)$/.test(tool)) {
      spec.cls = "agent";
      spec.key = succeeded ? "line.agent.done" : "line.agent.start";
      put("name", subagentName(a, extra));
    } else if (tool === "consult_advisor") {
      spec.cls = "agent";
      var advisorModel = clipTail(a.model || a.profile || "", 32);
      if (!advisorModel && succeeded) {
        doneRow();
      } else {
        spec.key = "line.advisor";
        put("model", advisorModel);
      }
    } else if (tool === "todo_write") {
      spec.key = "line.todo";
      spec.cls = "todo";
      var todosKnown = Array.isArray(a.todos) || Array.isArray(a.items);
      var todos = Array.isArray(a.todos) ? a.todos.length : (Array.isArray(a.items) ? a.items.length : 0);
      put("n", todosKnown ? todos : (complete ? 0 : (tpl("unknown") || "unknown")));
    } else if (tool === "ask_user") {
      spec.cls = "tool";
      var askQ = clipTail(a.question || "", 32);
      if (!askQ && succeeded) {
        doneRow();
      } else {
        spec.key = "line.ask";
        put("q", askQ);
      }
    } else if (/^(context_budget|context_checkpoint|new_context_window)$/.test(tool)) {
      spec.cls = "tool";
      spec.key = "line." + tool;
    } else if (tool === "schedule_list" || tool === "team_task_list" || tool === "memory_list") {
      spec.cls = "read";
      spec.key = "line." + tool;
    } else if (tool === "get_goal") {
      spec.cls = "read";
      spec.key = "line.get_goal";
    } else if (/^schedule_/.test(tool)) {
      spec.cls = "tool";
      if (tool === "schedule_create") {
        var scTitle = clipTail(a.title || "", 40);
        if (!scTitle && succeeded) doneRow();
        else { spec.key = "line.schedule_create"; put("title", scTitle); }
      } else {
        var scId = clipTail(a.id || a.task_id || a.schedule_id || "", 24);
        if (!scId && succeeded) doneRow();
        else {
          spec.key = tool === "schedule_view" ? "line.schedule_view" : "line.schedule_edit";
          put("id", scId);
        }
      }
    } else if (tool === "create_goal") {
      spec.cls = "tool";
      var gObjective = clipTail(a.objective || "", 40);
      if (!gObjective && succeeded) doneRow();
      else { spec.key = "line.create_goal"; put("objective", gObjective); }
    } else if (tool === "update_goal") {
      spec.cls = "tool";
      var gId = clipTail(a.goal_id || a.id || "", 24);
      var gAction = clipTail(a.action || "", 16);
      if (!gId && !gAction && succeeded) doneRow();
      else { spec.key = "line.update_goal"; put("id", gId); put("action", gAction); }
    } else if (/^team_task_/.test(tool)) {
      spec.cls = "tool";
      if (tool === "team_task_create") {
        var ttSubject = clipTail(a.subject || a.title || "", 40);
        if (!ttSubject && succeeded) doneRow();
        else { spec.key = "line.team_task_create"; put("subject", ttSubject); }
      } else if (tool === "team_task_get") {
        var ttGetId = clipTail(a.task_id || a.id || "", 24);
        if (!ttGetId && succeeded) doneRow();
        else { spec.key = "line.team_task_get"; put("id", ttGetId); }
      } else {
        var ttId = clipTail(a.task_id || a.id || "", 24);
        var ttAction = clipTail(a.action || "", 16);
        if (!ttId && !ttAction && succeeded) doneRow();
        else { spec.key = "line.team_task_update"; put("id", ttId); put("action", ttAction); }
      }
    } else if (tool === "workflow") {
      spec.cls = "agent";
      var wfName = clipTail(a.definition || a.name || "", 32);
      if (!wfName && succeeded) doneRow();
      else { spec.key = "line.workflow"; put("name", wfName); }
    } else if (tool === "ralph") {
      spec.cls = "agent";
      var ralphObjective = clipTail(a.objective || "", 40);
      if (!ralphObjective && succeeded) doneRow();
      else { spec.key = "line.ralph"; put("objective", ralphObjective); }
    } else if (/^memory_/.test(tool)) {
      spec.cls = "tool";
      if (tool === "memory_write") {
        var memText = clipTail(a.text || a.content || "", 40);
        if (!memText && succeeded) doneRow();
        else { spec.key = "line.memory_write"; put("text", memText); }
      } else if (tool === "memory_search") {
        var memQuery = clipTail(a.query || a.q || "", 32);
        if (!memQuery && succeeded) doneRow();
        else { spec.key = "line.memory_search"; put("query", memQuery); }
      } else if (tool === "memory_list") {
        spec.key = "line.memory_list";
      } else {
        var memId = clipTail(a.id || "", 24);
        if (!memId && succeeded) doneRow();
        else { spec.key = "line.memory_delete"; put("id", memId); }
      }
    } else if (tool === "fork_agent") {
      spec.cls = "agent";
      var forkTask = clipTail(a.task || a.title || "", 32);
      if (!forkTask && succeeded) doneRow();
      else { spec.key = "line.fork_agent"; put("task", forkTask); }
    } else if (tool === "delegate_external_agent") {
      spec.cls = "agent";
      var delegProvider = clipTail(a.provider || "", 16);
      var delegTask = clipTail(a.task || "", 32);
      if (!delegProvider && !delegTask && succeeded) doneRow();
      else { spec.key = "line.delegate_external_agent"; put("provider", delegProvider); put("task", delegTask); }
    } else if (/^terminal_/.test(tool)) {
      spec.cls = (tool === "terminal_read" || tool === "terminal_list") ? "read" : "run";
      var tSession = clipTail(a.sessionId || "", 24);
      if (tool === "terminal_list") {
        spec.key = "line.terminal_list";
      } else if (tool === "terminal_open") {
        var tOpen = clipTail(a.name || a.type || "", 32);
        if (!tOpen && succeeded) doneRow();
        else { spec.key = "line.terminal_open"; put("name", tOpen); }
      } else if (tool === "terminal_send") {
        var tText = clipTail(a.text || "", 40);
        if (!tText && succeeded) doneRow();
        else { spec.key = "line.terminal_send"; put("text", tText); }
      } else if (tool === "terminal_signal") {
        var tSig = clipTail(a.signal || "", 12);
        if (!tSig && succeeded) doneRow();
        else { spec.key = "line.terminal_signal"; put("signal", tSig); put("session", tSession); }
      } else if (tool === "terminal_read") {
        if (!tSession && succeeded) doneRow();
        else { spec.key = "line.terminal_read"; put("session", tSession); }
      } else {
        if (!tSession && succeeded) doneRow();
        else { spec.key = "line.terminal_close"; put("session", tSession); }
      }
    } else if (tool === "run_code") {
      spec.cls = "run";
      var rcDesc = clipTail(a.description || "", 40);
      if (!rcDesc && succeeded) doneRow();
      else { spec.key = "line.run_code"; put("desc", rcDesc); }
    } else if (tool === "present") {
      spec.cls = "write";
      var filesKnown = Array.isArray(a.files);
      var filesCount = filesKnown ? a.files.length : 0;
      spec.key = "line.present";
      put("n", filesKnown ? filesCount : (complete ? 0 : (tpl("unknown") || "unknown")));
    } else if (/^document_/.test(tool)) {
      var docName = baseName(a.input || "");
      var docFmt = clipTail(a.format || "", 8);
      if (tool === "document_create") {
        spec.cls = "write";
        var createName = baseName(a.path || "");
        if (!createName && succeeded) doneRow();
        else { spec.key = "line.document_create"; put("fmt", docFmt); put("name", clipTail(createName, 32)); }
      } else if (tool === "document_convert") {
        spec.cls = "write";
        if (!docName && succeeded) doneRow();
        else { spec.key = "line.document_convert"; put("name", clipTail(docName, 32)); put("fmt", docFmt); }
      } else if (tool === "document_render") {
        spec.cls = "read";
        if (!docName && succeeded) doneRow();
        else { spec.key = "line.document_render"; put("name", clipTail(docName, 32)); }
      } else if (tool === "document_recalculate") {
        spec.cls = "write";
        if (!docName && succeeded) doneRow();
        else { spec.key = "line.document_recalculate"; put("name", clipTail(docName, 32)); }
      } else {
        spec.cls = "read";
        if (!docName && succeeded) doneRow();
        else { spec.key = "line.document_read"; put("name", clipTail(docName, 32)); }
      }
    } else if (/^session_/.test(tool)) {
      spec.cls = "search";
      if (tool === "session_search" || tool === "session_event_search") {
        var sq = clipTail(a.query || "", 40);
        if (!sq && succeeded) doneRow();
        else {
          spec.key = tool === "session_search" ? "line.session_search" : "line.session_event_search";
          put("query", sq);
        }
      } else if (tool === "session_trace") {
        var stSession = clipTail(a.session_id || "", 24);
        if (!stSession && succeeded) doneRow();
        else { spec.key = "line.session_trace"; put("session", stSession); }
      } else {
        spec.cls = "read";
        var stSeq = a.seq != null ? clipTail(String(a.seq), 12) : "";
        if (!stSeq && succeeded) doneRow();
        else {
          spec.key = tool === "session_event_trace" ? "line.session_event_trace" : "line.session_event_read";
          put("seq", stSeq);
        }
      }
    } else if (tool === "list_session" || tool === "list_workspace" || tool === "job_list") {
      spec.cls = "read";
      spec.key = "line." + tool;
    } else if (tool === "job_output" || tool === "job_kill") {
      spec.cls = tool === "job_output" ? "read" : "run";
      var jobId = clipTail(a.job_id || "", 24);
      if (!jobId && succeeded) doneRow();
      else { spec.key = tool === "job_output" ? "line.job_output" : "line.job_kill"; put("id", jobId); }
    } else if (tool === "mcp_invoke" || tool === "enter_worktree" || tool === "exit_worktree" || tool === "list_agents" || tool === "send_message" || tool === "wait_agent" || tool === "interrupt_agent") {
      // v5.3.1: the MCP escape hatch, the git worktree and the sub-agent
      // control verbs share the one table; each has its own sentence.
      spec.cls = "tool";
      spec.key = "line." + tool;
    } else if (tool === "tool_help") {
      spec.cls = "tool";
      var helpName = a.name || a.tool || "";
      if (!helpName && succeeded) {
        doneRow();
      } else {
        spec.key = "line.help";
        put("name", helpName);
      }
    } else if (tool === "use_skill") {
      spec.cls = "tool";
      var skillName = a.name || a.skill || "";
      if (!skillName && succeeded) {
        doneRow();
      } else {
        spec.key = "line.skill";
        put("name", skillName);
      }
    } else if (tool === "generate_image") {
      spec.cls = "tool";
      var imagePrompt = clipTail(a.prompt || "", 32);
      if (!imagePrompt && succeeded) {
        doneRow();
      } else {
        spec.key = "line.image";
        put("prompt", imagePrompt);
      }
    } else if (tool === "delete_file") {
      spec.cls = "write";
      spec.fileIcon = true;
      var deleteName = baseName(a.path || a.file_path || "");
      if (!deleteName && succeeded) {
        var rnDelete = resultObjectName(tool, result);
        if (rnDelete) {
          spec.key = "line.delete";
          put("name", rnDelete);
        } else {
          doneRow();
        }
      } else {
        spec.key = "line.delete";
        put("name", deleteName);
      }
    } else if (tool.indexOf("workspace_") === 0) {
      spec.cls = "tool";
      var wsAction = a.action || a.kind || tool.slice(10);
      var wsTarget = clipTail(a.target || a.path || "", 40);
      if (!wsTarget && succeeded) {
        doneRow();
      } else {
        spec.key = "line.workspace";
        put("action", wsAction);
        put("target", wsTarget);
      }
    } else if (/^(think|thinking|reason|reasoning)$/.test(tool)) {
      spec.key = "line.think";
      spec.cls = "think";
    } else {
      // v3.0.5 (B-15): no summary means the row SAYS SO. It used to fall
      // through to `put("args", JSON.stringify(...))`, which printed raw JSON
      // - or to an empty string, which printed a row with nothing after
      // "Tool". "parameters unavailable" is the honest answer, in both languages.
      var summary = summarizeArgs(a);
      if (!summary) {
        if (succeeded) {
          doneRow();
        } else if (fromPreview && failed) {
          // Failed preview remnant: fall through to the 3.0.9 failure row
          // (tool name + reason), never "parameters unavailable".
        } else {
          spec.key = "line.unknown.noparams";
          spec.noParams = true;
        }
      } else {
        put("args", clipTail(summary, 60));
      }
    }
    // v3.0.9: a failed call did not complete. Rewrite the sentence to the
    // object it was about (from the ARGUMENTS only); no completion verb and no
    // count measured from the error text may survive into the failed row.
    if (failed && !spec.noParams) {
      var failObj = oneLine(failureObject(spec.key, spec.vars));
      if (!failObj) failObj = clipTail(String(name || ""), 24);
      spec.key = "line.obj";
      spec.vars = { obj: failObj };
      spec.roles = { obj: "object" };
    }
    // The failure reason belongs to the row's tail, not to a second line. A
    // row whose parameters could not be read says so in its own text, so it
    // carries the bare marker instead of repeating the reason.
    //
    // The host may know the reason better than the payload does (it reads the
    // event's error text); when it does, its words win.
    if (!spec.noParams && isErrorStatus(status)) {
      var reason = (extra && extra.reason) ? clipTail(String(extra.reason), 60)
        : failureReason(result);
      if (reason) spec.reason = reason;
    }
    // v3.0.8 B-16: a row whose parameters cannot be read still has to say
    // WHICH call it was. The template's head is the class word (tool / Tool),
    // and `.tool-name` - the only other place the name lives - is hidden by
    // the stylesheet, so this row was the one row the user had to identify
    // from the payload. The head becomes the event's own `name` field; the
    // tail stays the shared table's sentence. Nothing is inferred, no new
    // word is invented, and the failure flag is untouched by this.
    if (spec.noParams) {
      var label = clipTail(String(name || ""), 24);
      if (label) {
        var nptail = noparamsTail(spec.key);
        spec.toolName = label;
        spec.parts = nptail
          ? [{ text: label, role: "object" }, { lit: nptail }]
          : [{ text: label, role: "object" }];
      }
    }
    return spec;
  }

  /// The tail of a "parameters unavailable" row, taken from the shared table:
  /// " · parameters unavailable" / " · params unavailable". Only the HEAD of that
  /// template is replaced (it is the generic class word); the tail is the
  /// one sentence both front ends print, so the wording cannot drift.
  function noparamsTail(key) {
    var base = oneLine(tpl(key) || "");
    if (!base) return "";
    var i = base.indexOf(" · ");
    return i >= 0 ? base.slice(i) : "";
  }

  /// The statuses that mean "this call did not work".
  function isErrorStatus(status) {
    return status === "error" || status === "denied"
      || status === "timed_out" || status === "cancelled";
  }

  /// v3.2: a recorded tool call whose outcome was never durably recorded
  /// (crash recovery / fork cut). The card must say so and never look failed
  /// or spinning: the unknown side effect is not replayed automatically.
  function isUnknownStatus(status) {
    return status === "unknown";
  }

  /// Split a template into literal runs and filled values, so the DOM can
  /// colour the verb, the object and the numbers without a second sentence.
  function rowParts(spec) {
    // v3.0.8 B-16: a spec may arrive with its parts already built (the
    // "parameters unavailable" row puts the tool's name before the table's
    // tail). The text and the DOM both come through here, so they agree.
    if (spec && spec.parts) return spec.parts.slice();
    var s = tpl(spec.key) || tpl("line.unknown") || "tool";
    var out = [];
    var i = 0;
    while (i < s.length) {
      var open = s.indexOf("{", i);
      if (open < 0) { out.push({ lit: s.slice(i) }); break; }
      var close = s.indexOf("}", open);
      if (close < 0) { out.push({ lit: s.slice(i) }); break; }
      if (open > i) out.push({ lit: s.slice(i, open) });
      var key = s.slice(open + 1, close);
      out.push({
        key: key,
        text: spec.vars[key] == null ? "" : String(spec.vars[key]),
        role: spec.roles[key] || "object"
      });
      i = close + 1;
    }
    return out;
  }

  /// The one line, as text. A failed call says so on the SAME line:
  /// "<what happened> · Failed: <reason>". The reason is the error's first line,
  /// clipped; a call that failed without an error text gets the bare marker.
  ///
  /// The marker is never cut off: the head is clipped to leave room for it.
  function rowText(spec, status) {
    var s = "";
    rowParts(spec).forEach(function (part) {
      s += part.lit != null ? part.lit : part.text;
    });
    s = oneLine(s);
    // v3.0.8 B-16: the ONLY input is the terminal status, the same rule
    // updateRow has used since B-02. A call whose parameters could not be read
    // says so in its own sentence (parameters unavailable); the call did not fail, so the
    // row must not carry the failure marker. The old condition here also read
    // spec.noParams, which turned a successful call red.
    if (rowFailed(status)) {
      var marker = failMarker(spec);
      var head = clipTail(s, Math.max(10, 80 - marker.length - 1));
      s = head + " " + marker;
    }
    return clipTail(s, 80);
  }

  /// The tail a failed row carries: "· Failed: <reason>", or the bare marker
  /// when the row already says why (a call whose parameters are unavailable).
  function failMarker(spec) {
    var reason = spec && spec.reason ? String(spec.reason) : "";
    var txt = reason ? fill("line.failed", { line: "", reason: reason })
      : fill("line.failed.bare", { line: "" });
    txt = oneLine(txt).trim();
    return txt || (typeof t === "function" ? t("outcome.failed") : "Failed");
  }

  /// The line, for the snapshot test and for anything that wants text only.
  function toolLine(name, args, status, result, extra) {
    // R24-B: null means "the arguments have not arrived" - the row is the
    // verb alone, not a failed call. An empty object means the call really
    // carried no arguments.
    var a = parseArgsValue(args);
    return rowText(rowSpec(name, a, status, result, extra), status);
  }

  /// The verb of a tool, for callers that only want the first word.
  function toolVerb(name) {
    var t = tpl(rowSpec(name, {}, "ok", null, null).key) || "";
    var cut = t.indexOf("{");
    return oneLine(cut < 0 ? t : t.slice(0, cut)) || "tool";
  }

  /// The tool call's arguments, as raw JSON text.
  ///
  /// The live event carries a parsed object, the persisted row a string; both
  /// must end up as text so the card renders the same either way.
  function argsTextOf(args) {
    if (args == null) return "";
    if (typeof args === "string") return args;
    try {
      return JSON.stringify(args);
    } catch (e) {
      return String(args);
    }
  }

  /// v1.6.1: inline geometry, not `<use href="#...">`. In the app's webview the
  /// sprite reference painted nothing inside these rows, so a page of calls read
  /// as plain grey text. Inline paths always paint.
  const TOOL_GLYPH = {
    "i-terminal": '<rect x="2" y="4" width="20" height="16" rx="2"/><path d="m7 9 3 3-3 3M13 15h4"/>',
    "i-file": '<path d="M14 2H6a2 2 0 0 0-2 2v16a2 2 0 0 0 2 2h12a2 2 0 0 0 2-2V8Z"/><path d="M14 2v6h6"/>',
    "i-folder": '<path d="M22 19a2 2 0 0 1-2 2H4a2 2 0 0 1-2-2V5a2 2 0 0 1 2-2h5l2 3h9a2 2 0 0 1 2 2Z"/>',
    "i-wrench": '<path d="M14.7 6.3a1 1 0 0 0 0 1.4l1.6 1.6a1 1 0 0 0 1.4 0l3.77-3.77a6 6 0 0 1-7.94 7.94l-6.91 6.91a2.12 2.12 0 0 1-3-3l6.91-6.91a6 6 0 0 1 7.94-7.94l-3.76 3.76z"/>',
    "i-list": '<path d="M8 6h13M8 12h13M8 18h13M3 6h.01M3 12h.01M3 18h.01"/>',
    "i-bot": '<rect x="4" y="8" width="16" height="12" rx="3"/><path d="M12 8V4M9 4h6"/><circle cx="9" cy="14" r="1" fill="currentColor"/><circle cx="15" cy="14" r="1" fill="currentColor"/><path d="M9 17h6"/>',
    "i-panel": '<rect x="3" y="4" width="18" height="16" rx="2"/><path d="M3 9h18M6.5 6.5h.01M9.5 6.5h.01"/>',
    "i-cpu": '<rect x="6" y="6" width="12" height="12" rx="2"/><path d="M9 2v4M15 2v4M9 18v4M15 18v4M2 9h4M2 15h4M18 9h4M18 15h4"/>',
    // v3.0 R6-A: the four shapes the new rows need. Same 24x24 stroke grid as
    // the rest, so nothing in a row looks pasted in from another set.
    "i-brain": '<path d="M12 5a3 3 0 0 0-3 3 3 3 0 0 0-1 5.8V17a3 3 0 0 0 4 2.8V5Z"/><path d="M12 5a3 3 0 0 1 3 3 3 3 0 0 1 1 5.8V17a3 3 0 0 1-4 2.8V5Z"/>',
    "i-pencil": '<path d="m4 20 4-1 10-10a2.1 2.1 0 0 0-3-3L5 16l-1 4Z"/><path d="m14 5 3 3"/>',
    "i-arrow-turn": '<path d="M4 5v6a4 4 0 0 0 4 4h11"/><path d="m15 11 4 4-4 4"/>',
    "i-doc": '<path d="M13 3H7a2 2 0 0 0-2 2v14a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2V9Z"/><path d="M13 3v6h6M9 13h6M9 17h4"/>'
  };

  /// v2.0: one sentence of "what to do next" for the failures a user actually
  /// hits. The raw string stays available (errorBlock) so diagnosis is still
  /// possible — it just stops being the first thing on screen.
  function errorNext(errorText) {
    const raw = String(errorText == null ? "" : errorText);
    if (!raw) return "";
    const say = function (key) {
      return (typeof t === "function") ? String(t(key)) : "";
    };
    if (/(ETIMEDOUT|timed?\s?out|timeout|deadline exceeded)/i.test(raw)) return say("err.next.timeout");
    if (/(permission denied|EACCES|EPERM|operation not permitted|access denied|not permitted)/i.test(raw)) return say("err.next.permission");
    if (/(ENOENT|ENOTDIR|no such file|no such directory|does not exist|cannot find|not found)/i.test(raw)) return say("err.next.missing");
    if (/(context.{0,24}(length|window|limit)|maximum context|token limit|too many tokens|prompt is too long)/i.test(raw)) return say("err.next.context");
    if (/(exit code|exit status|exited with|non-?zero|command failed)/i.test(raw)) return say("err.next.exit");
    return "";
  }

  /// A section of the expanded pane: a small 11px head and the body under it.
  /// Two of these — Input and Output — are fixed; a failed call adds a third.
  function detailSection(doc, kind, title) {
    const sec = doc.createElement("section");
    sec.className = "tool-detail-sec";
    sec.setAttribute("data-sec", kind);
    const h = doc.createElement("div");
    h.className = "tool-detail-h";
    h.textContent = title;
    sec.appendChild(h);
    return sec;
  }

  /// The pane's own words. They are chrome, not a row sentence, so they come
  /// from the app's dictionary when it is loaded and from the shipped default
  /// otherwise (the contract harness has no app-core).
  function uiLabel(key, fallback) {
    try {
      if (typeof t === "function") {
        const v = t(key);
        if (v && v !== key) return v;
      }
    } catch (e) { /* no dictionary in a bare harness */ }
    return fallback;
  }

  /// v3.0 R7-A: the third section — Advice — exists only when the call FAILED.
  /// One sentence of what to try, then the one button that is actually useful
  /// here: copy the raw error so it can be pasted where it is diagnosable.
  /// The raw text is already visible in Output, so it is not duplicated as a
  /// <details> the way the old single-block pane had to.
  function adviceSection(doc, errorText, hooks) {
    const hint = errorNext(errorText);
    if (!hint) return null;
    hooks = hooks || {};
    const sec = detailSection(doc, "advice", uiLabel("tool.detail.advice", "Next step"));
    const next = doc.createElement("div");
    next.className = "tool-err-next";
    next.textContent = hint;
    sec.appendChild(next);
    const row = doc.createElement("div");
    row.className = "tool-advice-actions";
    const btn = doc.createElement("button");
    btn.type = "button";
    btn.className = "tool-advice-btn";
    btn.textContent = uiLabel("tool.advice.copy", "Copy error");
    btn.addEventListener("click", function () {
      const text = String(errorText == null ? "" : errorText);
      const done = function () { btn.textContent = uiLabel("tool.advice.copied", "Copied"); };
      try {
        if (typeof hooks.copyText === "function") { hooks.copyText(text); done(); return; }
        if (typeof navigator !== "undefined" && navigator.clipboard && navigator.clipboard.writeText) {
          navigator.clipboard.writeText(text).then(done, function () {});
        }
      } catch (e) { /* a blocked clipboard leaves the label alone */ }
    });
    row.appendChild(btn);
    sec.appendChild(row);
    return sec;
  }

  /// The quiet placeholder for a detail pane with nothing recorded in it.
  /// Same stroke geometry as the tool glyphs, so no new asset is introduced.
  function emptyDetail(doc) {
    const box = doc.createElement("div");
    box.className = "tool-empty";
    const glyph = doc.createElementNS("http://www.w3.org/2000/svg", "svg");
    glyph.setAttribute("class", "ic sm");
    glyph.setAttribute("viewBox", "0 0 24 24");
    glyph.setAttribute("aria-hidden", "true");
    glyph.innerHTML = TOOL_GLYPH["i-list"];
    const txt = doc.createElement("span");
    txt.textContent = t("tool.empty.detail");
    box.appendChild(glyph);
    box.appendChild(txt);
    return box;
  }

  /// v1.6.1: one compact row per tool call. The icon and verb say WHAT the
  /// model is doing; the raw args and output stay behind the chevron.
  function toolVisual(name) {
    const n = String(name || "").toLowerCase();
    const rules = [
      [/^(run_shell|python_exec|cargo_exec|bash|shell)$/, "i-terminal", "tool.verb.run", "Ran", "shell"],
      [/^(read_file|read_multiple_files|read)$/, "i-file", "tool.verb.read", "Read", "file"],
      [/^(write_file|create_file)$/, "i-pencil", "tool.verb.write", "Wrote", "file"],
      [/^(edit_file|multi_edit|apply_patch|smart_patch|smart_apply)$/, "i-pencil", "tool.verb.edit", "Edited", "edit"],
      [/^(list_dir|glob|find_files)$/, "i-folder", "tool.verb.list", "Listed", "search"],
      [/^(grep|search|grep_files)$/, "i-folder", "tool.verb.search", "Searched", "search"],
      [/^(browser|web_search|fetch_page|screenshot)$/, "i-panel", "tool.verb.browse", "Opened", "browse"],
      // v3.0 R6-A: a task's output is read, not "updated like a plan".
      [/^view_task$/, "i-arrow-turn", "tool.verb.taskout", "Read output", "read"],
      [/^(think|thinking|reason|reasoning)$/, "i-brain", "tool.verb.think", "Thought", "think"],
      [/^(todo_write)$/, "i-list", "tool.verb.todo", "Updated list", "todo"],
      [/^(spawn_agent|close_plan|close_dispatch)$/, "i-bot", "tool.verb.dispatch", "Dispatched", "agent"],
      [/^close_status$/, "i-list", "tool.verb.status", "Checked", "agent"],
      [/^consult_advisor$/, "i-cpu", "tool.verb.advice", "Consulted", "agent"],
      [/^tool_help$/, "i-list", "tool.verb.help", "Looked up", "tool"]
    ];
    for (let i = 0; i < rules.length; i += 1) {
      if (rules[i][0].test(n)) {
        return { icon: rules[i][1], key: rules[i][2], fallback: rules[i][3], cat: rules[i][4] };
      }
    }
    return { icon: "i-wrench", key: "tool.verb.tool", fallback: "Called", cat: "tool" };
  }

  function verbLabel(key, fallback) {
    if (typeof t === "function") {
      const v = t(key);
      if (v && v !== key) return v;
    }
    return fallback;
  }

  // v2.1: localised fragments. A unit word (item/file/place) sits in a different place
  // in each language, so the WHOLE phrase is a template and only the number is
  // substituted. An unknown key returns "" — the caller then keeps the old
  // untranslated fallback instead of printing a key name on screen.
  function say(key, vars) {
    if (typeof t !== "function") return "";
    var s = t(key);
    if (!s || s === key) return "";
    if (vars) {
      Object.keys(vars).forEach(function (k) {
        s = s.split("{" + k + "}").join(String(vars[k]));
      });
    }
    return s;
  }

  function oneLine(s) {
    return String(s == null ? "" : s).replace(/\s+/g, " ").trim();
  }

  // v3.0 R6-A: a long object is cut at the TAIL. The head names the binary and
  // the subcommand, which is what tells two commands apart; the middle-ellipsis
  // this replaces hid exactly that part.
  function clipTail(s, max) {
    var text = oneLine(s);
    var cap = max || 64;
    if (text.length <= cap) return text;
    return text.slice(0, Math.max(0, cap - 1)) + "…";
  }

  // Kept for the older call sites (approval previews) that still want both ends.
  function clipMiddle(s, max) {
    var text = oneLine(s);
    var cap = max || 60;
    if (text.length <= cap) return text;
    var head = Math.ceil((cap - 1) / 2);
    var tail = Math.floor((cap - 1) / 2);
    return text.slice(0, head) + "…" + (tail ? text.slice(text.length - tail) : "");
  }

  function baseName(p) {
    var s = oneLine(p).replace(/[\\/]+$/, "");
    if (!s) return "";
    var cut = Math.max(s.lastIndexOf("/"), s.lastIndexOf("\\"));
    return cut >= 0 ? s.slice(cut + 1) : s;
  }

  function hostOf(u) {
    var s = oneLine(u);
    var m = s.match(/^[a-z]+:\/\/([^\/?#]+)/i);
    return m ? m[1] : "";
  }

  // The tools whose row must render a REAL command line.
  var SHELL_RE = /^(run_shell|python_exec|cargo_exec|bash|shell|run_command|exec_command)$/;
  function isShellTool(name) {
    return SHELL_RE.test(String(name || "").toLowerCase());
  }

  // The group header counts what the run DID, not the tool names it used.
  // "think" is a real class so a reasoning card lands in the thoughts bucket; no ordinary
  // tool is one, so the header never invents that item.
  function summaryCat(name) {
    var n = String(name || "").toLowerCase();
    if (/^(think|thinking|reason|reasoning)$/.test(n)) return "think";
    if (isShellTool(n)) return "run";
    if (/^(read_file|read_multiple_files|read|view_image|read_image)$/.test(n)) return "read";
    if (/^(write_file|create_file|edit_file|multi_edit|apply_patch|smart_patch|smart_apply|delete_file)$/.test(n)) return "write";
    if (/^(grep|grep_files|search|smart_grep|glob|glob_files|find_files|list_dir|directory_tree|ls|web_search|fetch_page|web_fetch)$/.test(n)) return "search";
    return "other";
  }

  function patchHunks(a) {
    var src = String((a && (a.patch || a.diff || a.input)) || "");
    var m = src.match(/^@@/gm);
    return m ? m.length : 0;
  }

  // File names named inside an apply_patch body: *** Update File: a.rs
  function patchTargets(a) {
    var src = String((a && (a.patch || a.diff)) || "");
    var hits = [];
    var re = /\*\*\*\s*(?:Update|Add|Delete)\s+File:\s*(.+)/g;
    var m;
    while ((m = re.exec(src)) && hits.length < 3) {
      var b = baseName(m[1]);
      if (b && hits.indexOf(b) === -1) hits.push(b);
    }
    return hits;
  }

  // The full, untruncated "what was this call about" string.
  function fullTargetOf(a, name) {
    if (!a) return "";
    var tool = String(name || "").toLowerCase();
    if (Array.isArray(a.tools)) return a.tools.join(", ");
    if (isShellTool(tool)) {
      return oneLine(a.command || a.cmd || a.script || a.code || a.input || "");
    }
    if (tool === "grep_files" || tool === "smart_grep" || tool === "grep") {
      var q = oneLine(a.pattern || a.query || a.regex || a.needle || "");
      var where = a.path ? baseName(a.path) : "";
      if (!q) return where;
      return where ? '"' + q + '" · ' + where : '"' + q + '"';
    }
    if (tool === "glob_files" || tool === "glob" || tool === "find_files" ||
        tool === "list_dir" || tool === "directory_tree" || tool === "ls") {
      var dir = baseName(a.dir || a.path || a.root || a.cwd || "");
      if (dir) return dir;
      return oneLine(a.pattern || "");
    }
    if (tool === "browser" || tool === "screenshot" || tool === "show_image" || tool === "open_url") {
      var title = oneLine(a.title || "");
      if (title) return title;
      var host = hostOf(a.url || a.href || "");
      if (host) return host;
      return baseName(a.path || a.file || a.image || a.src || "") || oneLine(a.query || "");
    }
    if (tool === "web_search" || tool === "fetch_page" || tool === "web_fetch") {
      var qq = oneLine(a.query || a.q || "");
      if (qq) return qq;
      return hostOf(a.url || "") || oneLine(a.url || "");
    }
    if (tool === "spawn_agent") {
      return oneLine(a.title || a.task || a.description || a.prompt || a.goal || "");
    }
    if (tool === "todo_write" || tool === "view_task") {
      if (Array.isArray(a.items)) {
        var items = a.items.length;
        return say("tool.sum.items", { n: items }) || (items + " items");
      }
      return oneLine(a.title || a.plan || a.goal || "");
    }
    var isRead = /^(read_file|read|read_multiple_files|view_image|read_image)$/.test(tool);
    var isWrite = /^(write_file|create_file|edit_file|multi_edit|apply_patch|smart_patch|smart_apply|delete_file)$/.test(tool);
    if (isRead || isWrite) {
      var list = Array.isArray(a.files) ? a.files : (Array.isArray(a.paths) ? a.paths : null);
      if (list && list.length) {
        return say("tool.sum.files", { n: list.length }) || (list.length + " files");
      }
      var named = baseName(a.path || a.file || a.target || "");
      var hunks = patchHunks(a);
      if (named && hunks && isWrite) {
        var unit = say("tool.sum.hunks", { n: hunks }) || ("+" + hunks);
        return named + " " + unit;
      }
      if (named) return named;
      var files = patchTargets(a);
      if (files.length) return files.join(" ");
    }
    if (Array.isArray(a.files)) {
      return say("tool.sum.files", { n: a.files.length }) || (a.files.length + " files");
    }
    var pick = a.query || a.pattern || a.url || a.dir || a.file || a.name || a.title || "";
    if (pick) return oneLine(pick);
    return a.path ? baseName(a.path) : "";
  }

  // One line of target text for the row: at most 60 characters, middle-clipped.
  function targetOf(a, name) {
    return clipMiddle(fullTargetOf(a, name), 60);
  }

  // The exit code a finished call reported. The event field wins; a command
  // own error text ("exit code 1", "exited with 2") is the fallback, because
  // that is all a replayed row still carries.
  function exitCodeOf(evt) {
    if (!evt) return null;
    var direct = evt.exit_code != null ? evt.exit_code : (evt.exitCode != null ? evt.exitCode : null);
    if (direct != null && direct !== "" && isFinite(Number(direct))) return Number(direct);
    // Only a real "exit ..." sentence, never a bare number: an HTTP error
    // saying "code 403" is not a process exit code.
    var raw = String(evt.error || evt.output || "");
    var m = raw.match(/\bexit(?:ed)?\s*(?:with\s+)?(?:code|status)?\s*[:=]?\s*(-?\d+)/i);
    return m ? Number(m[1]) : null;
  }

  // v2.1: a command says WHICH exit code it produced; every other tool keeps
  // the old "✓ · 4ms" so the line does not grow for reads and writes.
  function okStatusText(name, ms, evt) {
    var dur = ms ? " · " + ms + "ms" : "";
    if (!isShellTool(name)) return "✓" + dur;
    // A successful call IS exit 0. The output text is never scanned here: a
    // passing command may happily print "exit code 1" in its own log.
    var explicit = evt && (evt.exit_code != null ? evt.exit_code : (evt.exitCode != null ? evt.exitCode : null));
    var code = explicit != null && explicit !== "" && isFinite(Number(explicit)) ? Number(explicit) : 0;
    return "✓ " + code + dur;
  }

  // A failure leads with the exit code when one is known (that is the fact the
  // user needs); otherwise it keeps the translated status word.
  function errorStatusText(name, ms, evt, labels) {
    // Exit codes belong to processes. A non-command tool keeps its translated
    // status word unless the event carries a code explicitly.
    var explicit = evt && (evt.exit_code != null || evt.exitCode != null);
    var code = (isShellTool(name) || explicit) ? exitCodeOf(evt) : null;
    if (code != null) return "✗ " + (say("tool.sum.exit", { n: code }) || ("exit " + code));
    var status = evt && evt.status ? String(evt.status) : "";
    var named = labels && status ? labels[status] : "";
    var dur = ms ? " · " + ms + "ms" : "";
    return named ? "× " + named + dur : "×" + dur;
  }

  /// A duration the way a row's receipt reads it: 320ms / 1.2s / 1m 5s.
  function formatDuration(ms) {
    const n = Number(ms) || 0;
    if (!n) return "";
    if (n < 1000) return n + "ms";
    const s = n / 1000;
    if (s < 60) return (Math.round(s * 10) / 10) + "s";
    const m = Math.floor(s / 60);
    return fill("dur.min", { m: m, s: Math.round(s) % 60 }) || (Math.round(s) + "s");
  }

  /// 7m 55s of runtime — the whole turn. This is the ONE place a run duration
  /// appears; the group header stopped carrying it in R6.
  function turnReceiptText(ms) {
    const n = Number(ms) || 0;
    if (n <= 0) return "";
    const secs = Math.round(n / 1000);
    const d = secs < 60
      ? (fill("dur.sec", { s: secs }) || (secs + "s"))
      : (fill("dur.min", { m: Math.floor(secs / 60), s: secs % 60 }) || (Math.floor(secs / 60) + "m"));
    return fill("turn.total", { d: d }) || (d + " total");
  }

  /// 304 token/s, from the shared table so the CLI footer matches.
  function rateText(n) {
    return fill("rate", { n: n }) || (n + " token/s");
  }

  /// The comma the run summary is joined with.
  function summarySeparator() {
    return tpl("sum.join") || ", ";
  }

  /// The expanded pane's first line: the facts that left the row.
  /// A command says exit code N · 1.2s; everything else says how long it took.
  function detailMetaText(name, spec, ms, status) {
    const known = spec.error || spec.result || null;
    const code = (isShellTool(name) || (spec.exit_code != null || spec.exitCode != null))
      ? exitCodeOf({ exit_code: spec.exit_code != null ? spec.exit_code : spec.exitCode, error: known, output: known })
      : null;
    const dur = formatDuration(ms);
    if (code != null) {
      return dur
        ? (fill("detail.exit", { code: code, d: dur }) || ("exit " + code + " · " + dur))
        : (fill("detail.exit.notime", { code: code }) || ("exit " + code));
    }
    return dur;
  }

  /// Build the row's DOM from the SAME parts its text comes from: the verb in
  /// the muted colour, the object in ink, +N / -N in the diff colours, and an
  /// edit carries the file icon between them. One template, two renderings.
  function buildRowLine(doc, spec, status) {
    const lineEl = doc.createElement("div");
    lineEl.className = "tool-line";
    const parts = rowParts(spec);
    let iconDone = false;
    for (let i = 0; i < parts.length; i += 1) {
      const part = parts[i];
      if (part.lit != null) {
        const lit = doc.createElement("span");
        lit.className = "tl-lit";
        lit.textContent = part.lit;
        lineEl.appendChild(lit);
        continue;
      }
      if (part.role === "num") {
        const tokens = String(part.text).split(/\s+/).filter(Boolean);
        for (let k = 0; k < tokens.length; k += 1) {
          if (k) lineEl.appendChild(doc.createTextNode(" "));
          const num = doc.createElement("span");
          // v3.0 R7-A: ↓ / ↑ are labels, not magnitudes — they must not borrow
          // the diff colours. Only the signed number is green or red.
          const first = tokens[k].charAt(0);
          num.className = first === "-" ? "tl-del"
            : (first === "+" ? "tl-add"
              : (first === "↓" || first === "↑" ? "tl-arrow" : "tl-num"));
          num.textContent = tokens[k];
          lineEl.appendChild(num);
        }
        continue;
      }
      if (spec.fileIcon && !iconDone) {
        const fileIc = doc.createElementNS("http://www.w3.org/2000/svg", "svg");
        fileIc.setAttribute("class", "ic file-ic");
        fileIc.setAttribute("viewBox", "0 0 24 24");
        fileIc.setAttribute("aria-hidden", "true");
        fileIc.innerHTML = TOOL_GLYPH["i-doc"];
        lineEl.appendChild(fileIc);
        iconDone = true;
      }
      const obj = doc.createElement("span");
      obj.className = "tl-obj";
      obj.textContent = part.text;
      lineEl.appendChild(obj);
    }
    if (rowFailed(status)) {
      const fail = doc.createElement("span");
      fail.className = "tl-fail";
      fail.textContent = " " + failMarker(spec);
      lineEl.appendChild(fail);
    }
    return lineEl;
  }

  /// Rebuild a card's row with the SAME pure function the builder uses.
  ///
  /// R24-A: the live path does not have a second renderer - it has this one,
  /// called again with the call's REAL arguments. A skeleton that is taken
  /// over by the authoritative call is rebuilt here, so the row says what the
  /// call really was instead of what it was guessed to be.
  function updateRow(doc, card, name, args, status, result, extra) {
    if (!card) return null;
    var a = parseArgsValue(args);
    var lineStatus = isErrorStatus(status) ? "error" : (status || "");
    var spec = rowSpec(name, a, lineStatus, result == null ? null : result, extra || {});
    var row = card.querySelector(".tool-line");
    if (!row || !row.parentNode) return null;
    var next = buildRowLine(doc, spec, lineStatus);
    row.parentNode.replaceChild(next, row);
    if (card.dataset) {
      card.dataset.status = status || "running";
      if (isUnknownStatus(status)) card.dataset.outcome = "unknown";
      else delete card.dataset.outcome;
      if (rowFailed(lineStatus)) {
        card.dataset.failed = "1";
        if (card.setAttribute) card.setAttribute("data-failed", "1");
      } else {
        delete card.dataset.failed;
        if (card.removeAttribute) card.removeAttribute("data-failed");
      }
    }
    return next;
  }

  /// The expanded pane's FIRST line: the exit code and the duration, once the
  /// call is over. A live card is built before the call finishes, so the meta
  /// line is inserted here - and kept first - instead of being rebuilt.
  function setDetailMeta(doc, card, name, spec, ms, status) {
    if (!card) return null;
    var detail = card.querySelector(".tool-detail");
    if (!detail) return null;
    var text = detailMetaText(name, spec || {}, ms, status);
    var meta = card.querySelector(".tool-meta");
    if (!text) {
      if (meta && meta.parentNode) meta.parentNode.removeChild(meta);
      return null;
    }
    if (!meta) {
      meta = doc.createElement("div");
      meta.className = "tool-meta";
      detail.insertBefore(meta, detail.firstChild);
    }
    meta.textContent = text;
    return meta;
  }

  /// Build one tool card.
  ///
  /// `spec`:
  ///   id      — the tool call's unique identity (the card's `data-call`)
  ///   name    — the tool's name
  ///   args    — the arguments (object or JSON text)
  ///   status  — "running" | "awaiting_approval" | "ok" | "error" |
  ///             "denied" | "timed_out" | "cancelled" | "invalidated" | ""
  ///   ms      — duration in milliseconds
  ///   result  — the tool's output
  ///   error   — the tool's error text
  ///   replay  — true when the card is built from persisted history
  ///   approval— {id, title, riskLabel, previewText, remainingText,
  ///              approveText, denyText, disabled} for an in-place approval
  ///   labels  — optional translated status labels
  ///
  /// `hooks.onToggle(card)` is called after the detail pane is expanded or
  /// collapsed (the host uses it to re-measure a folded tool group).
  /// `hooks.onDecision(card, approvalId, "approve"|"deny")` is called when the
  /// user clicks; the host POSTs /api/approve and calls back
  /// `CloseToolCard.approvalResult` / `approvalFailed`.
  function buildToolCard(doc, spec, hooks) {
    spec = spec || {};
    hooks = hooks || {};
    const name = spec.name ? String(spec.name) : "tool";
    const isTodo = name === "todo_write";
    const status = spec.status ? String(spec.status) : "";
    const ms = spec.ms != null ? Number(spec.ms) || 0 : 0;
    const ok = status === "ok";
    const waiting = status === "awaiting_approval";
    const running = status === "running" || status === "";
    const unknownOutcome = isUnknownStatus(status);
    const labels = spec.labels || {};

    const argsText = argsTextOf(spec.args);
    const argsObj = parseArgsValue(argsText);

    const card = doc.createElement("div");
    card.className = "tool-card";
    // v1.0.104 (audit C-04): EVERY card carries `data-call` when an id is
    // known — replayed ones included. That is what lets a late
    // `tool_call_finished` event bind to a card that came back from the DB.
    if (spec.id) card.setAttribute("data-call", String(spec.id));
    if (spec.replay) card.setAttribute("data-replay", "1");
    card.dataset.tool = name;
    // v3.0 R7-A: the one attribute the shine reads. It is written here, in the
    // single builder, so the live card and the replayed card cannot disagree.
    card.dataset.status = status || "running";
    if (unknownOutcome) card.dataset.outcome = "unknown";
    // A failed row is marked by its left edge, not by a coloured card.
    if (isErrorStatus(status)) {
      card.dataset.failed = "1";
    }

    const head = doc.createElement("div");
    head.className = "tool-head";
    const visual = toolVisual(name);
    card.dataset.cat = visual.cat;
    // v2.1: the group header counts by what the call DID, so every card carries
    // its own class (the host counts the cards, it is never told the numbers).
    card.dataset.sum = summaryCat(name);
    const icon = doc.createElementNS("http://www.w3.org/2000/svg", "svg");
    icon.setAttribute("class", "ic tool-icon");
    icon.setAttribute("viewBox", "0 0 24 24");
    icon.setAttribute("aria-hidden", "true");
    icon.innerHTML = TOOL_GLYPH[visual.icon] || TOOL_GLYPH["i-wrench"];
    const main = doc.createElement("div");
    main.className = "tool-main";
    const nameEl = doc.createElement("div");
    nameEl.className = "tool-name";
    nameEl.textContent = isTodo ? "Task list" : name;
    // v3.0 R4-A: the visible record is ONE line, produced by a pure function.
    // `.tool-name` stays in the DOM (the persisted-card contract and the JSC
    // probe read it) but the stylesheet hides it: the user sees the line.
    const lineStatus = isErrorStatus(status) ? "error" : status;
    // v3.0 R6-A: the row is built from ONE template split into verb / object /
    // numbers, so the text a snapshot pins and the text on screen are literally
    // the same sentence. The exit code and the duration are not in it any more.
    const rowOf = rowSpec(name, argsObj, lineStatus, spec.error || spec.result || null, spec);
    // v3.0.8 B-16: the row's parameters being unavailable is NOT a failed
    // call. The edge follows the tool's terminal status, the same rule
    // updateRow applies, so a live card and a rebuilt one cannot disagree.
    if (rowFailed(lineStatus)) card.dataset.failed = "1";
    const lineEl = buildRowLine(doc, rowOf, lineStatus);
    main.appendChild(nameEl);
    main.appendChild(lineEl);
    const sub = doc.createElement("div");
    sub.className = "tool-sub";
    if (running) sub.classList.add("running");
    if (waiting) sub.classList.add("waiting");
    if (running) {
      sub.textContent = labels.running || "⏳ running";
    } else if (waiting) {
      sub.textContent = labels.awaiting_approval || "⏳ awaiting approval";
    } else if (unknownOutcome) {
      sub.textContent = labels.unknown || (typeof t === "function" ? t("tool.unknownOutcome") : "Unknown outcome (not replayed)");
      sub.classList.add("unknown");
    } else {
      // The row already says what happened. A second right-aligned status put
      // the exit code back into the line, which is what R6 removed.
      sub.textContent = "";
      if (spec.error) sub.title = oneLine(String(spec.error).split("\n")[0]);
    }
    const toggle = doc.createElement("button");
    toggle.type = "button";
    toggle.className = "tool-toggle";
    toggle.innerHTML = '<svg class="ic sm"><use href="#i-chevron-down"/></svg>';
    toggle.addEventListener("click", function () {
      const d = card.querySelector(".tool-detail");
      const open = d.classList.toggle("open");
      toggle.classList.toggle("open", open);
      if (typeof hooks.onToggle === "function") hooks.onToggle(card);
    });
    head.appendChild(icon);
    head.appendChild(main);
    head.appendChild(sub);
    // R24-A: EVERY card carries exactly ONE chevron. The row is the record
    // and the pane behind it is where the arguments, the output and the
    // duration live; a card without an arrow is a card whose details cannot
    // be opened, which is exactly the defect this round removes.
    head.appendChild(toggle);
    const detail = doc.createElement("div");
    detail.className = "tool-detail";
    // The facts that left the row land here, first thing: exit code 0 · 1.2s.
    const metaText = detailMetaText(name, spec, ms, status);
    if (metaText) {
      const meta = doc.createElement("div");
      meta.className = "tool-meta";
      meta.textContent = metaText;
      detail.appendChild(meta);
    }
    const argsPre = doc.createElement("pre");
    argsPre.className = "tool-args";
    argsPre.textContent = argsText;
    const out = doc.createElement("pre");
    out.className = "tool-out" + (isTodo ? " todo-out" : "");
    // v2.0: a failure leads with one sentence of "what to do next"; the raw
    // runtime string is folded into a <details> instead of being the headline.
    // When no known failure matches, the previous single-line form is kept
    // verbatim (a card must never lose the error text).
    if (spec.error) out.textContent = t("tool.errorPrefix", { msg: spec.error });
    else if (spec.result) out.textContent = spec.result;
    // v3.0 R7-A (spec §A2): the pane is TWO fixed sections — Input and Output — and
    // they never share a block again. The input/output nodes keep their class
    // names because the live pipeline appends into them by selector.
    const secInput = detailSection(doc, "input", uiLabel("tool.detail.input", "Input"));
    secInput.appendChild(argsPre);
    detail.appendChild(secInput);
    const secOutput = detailSection(doc, "output", uiLabel("tool.detail.output", "Output"));
    secOutput.appendChild(out);
    detail.appendChild(secOutput);
    // A failure gets the third section, after the output it explains.
    if (spec.error) {
      const advice = adviceSection(doc, spec.error, hooks);
      if (advice) detail.appendChild(advice);
    }
    // v2.0: a replayed call that recorded neither arguments nor output used to
    // open onto an empty pane. Say what is missing instead of showing nothing.
    if (spec.replay && !argsText && !spec.error && !spec.result) {
      detail.appendChild(emptyDetail(doc));
    }
    card.appendChild(head);
    if (spec.approval && (waiting || spec.keepApproval)) {
      card.classList.add("has-approval");
      card.appendChild(buildApproval(doc, spec.approval, hooks));
    }
    card.appendChild(detail);
    return card;
  }

  /// Human title for one approval. Kept in this UMD module (not app.js) so the
  /// JSC probe can execute every mapping; reverting a case to the generic title
  /// is a test failure, not an untested copy edit.
  function approvalTitle(tool, n, t) {
    switch (tool) {
      case "delete_file":
        return t("approval.title.delete", { n: n || 1 });
      case "write_file":
        return t("approval.title.write");
      case "edit_file":
      case "multi_edit":
      case "smart_apply":
      case "smart_patch":
        return t("approval.title.edit");
      case "run_shell":
      case "python_exec":
      case "cargo_exec":
        return t("approval.title.shell");
      case "git_restore":
        return t("approval.title.git");
      case "browser":
        return t("approval.title.browser");
      default:
        return t("approval.title.generic", { tool: tool });
    }
  }

  /// One approval card. Data comes from the PERSISTED tool row (or the live
  /// event carrying the same fields), never from frontend-only state.
  function buildApproval(doc, a, hooks) {
    hooks = hooks || {};
    const box = doc.createElement("div");
    box.className = "approval-card";
    if (a.id) box.setAttribute("data-approval", String(a.id));
    if (a.disabled) box.classList.add("disabled");

    const head = doc.createElement("div");
    head.className = "approval-head";
    const icon = doc.createElement("span");
    icon.className = "approval-icon";
    icon.innerHTML = '<svg class="ic sm"><use href="#i-wrench"/></svg>';
    const copy = doc.createElement("div");
    copy.className = "approval-copy";
    const title = doc.createElement("div");
    title.className = "approval-title";
    title.textContent = a.title || "Allow this tool call?";
    const sub = doc.createElement("div");
    sub.className = "approval-sub";
    sub.textContent = a.subtitle || "";
    copy.appendChild(title);
    copy.appendChild(sub);
    const badge = doc.createElement("span");
    badge.className = "approval-badge";
    badge.textContent = a.badge || "High risk";
    head.appendChild(icon);
    head.appendChild(copy);
    head.appendChild(badge);
    box.appendChild(head);

    if (a.previewText) {
      const preview = doc.createElement("div");
      preview.className = "approval-preview";
      preview.textContent = a.previewText;
      box.appendChild(preview);
    }

    const meta = doc.createElement("div");
    meta.className = "approval-meta";
    if (a.riskLabel) {
      const risk = doc.createElement("span");
      risk.className = "approval-risk";
      risk.textContent = a.riskLabel;
      meta.appendChild(risk);
    }
    if (a.remainingText) {
      const left = doc.createElement("span");
      left.className = "approval-remaining";
      left.setAttribute("data-expires-at", String(a.expiresAt || ""));
      left.textContent = a.remainingText;
      meta.appendChild(left);
    }
    box.appendChild(meta);

    // v5.3.1 (T07): the one-sentence risk explanation. It says what the call
    // can cost; it never answers for the user.
    if (a.riskExplanation) {
      const explanation = doc.createElement("div");
      explanation.className = "approval-risk-explanation";
      explanation.textContent = a.riskExplanation;
      box.appendChild(explanation);
    }

    // v5.3.1 (T07): the remember box. Ticking it stores the choice as a
    // local rule for THIS command (or this tool) and the gate answers the
    // next identical call without a card; every other safety layer still
    // runs. Unticked keeps the old one-call-only behaviour.
    const rememberRow = doc.createElement("label");
    rememberRow.className = "approval-remember";
    const rememberBox = doc.createElement("input");
    rememberBox.type = "checkbox";
    rememberBox.className = "approval-remember-box";
    const rememberLabel = doc.createElement("span");
    rememberLabel.textContent = a.rememberText || "Remember this choice";
    rememberRow.appendChild(rememberBox);
    rememberRow.appendChild(rememberLabel);
    box.appendChild(rememberRow);

    const actions = doc.createElement("div");
    actions.className = "approval-actions";
    const approve = doc.createElement("button");
    approve.type = "button";
    approve.className = "btn-primary approval-btn approve";
    approve.setAttribute("data-decision", "approve");
    approve.textContent = a.approveText || "Allow once";
    const deny = doc.createElement("button");
    deny.type = "button";
    deny.className = "btn-ghost approval-btn deny";
    deny.setAttribute("data-decision", "deny");
    deny.textContent = a.denyText || "Deny";
    if (a.disabled) {
      approve.disabled = true;
      deny.disabled = true;
    }
    const note = doc.createElement("div");
    note.className = "approval-note";
    note.textContent = a.note || "";
    function decide(decision, remember) {
      if (box.dataset.busy === "1") return;
      box.dataset.busy = "1";
      approve.disabled = true;
      deny.disabled = true;
      box.classList.add("deciding");
      note.textContent = "";
      const state = doc.createElement("div");
      state.className = "approval-state";
      // I2: do NOT claim "approved" yet. The card only says the click is
      // being delivered; the host calls approvalResult on a 200 and
      // approvalFailed on a 409/network error.
      state.textContent = a.submittingText || "Sending…";
      box.appendChild(state);
      if (typeof hooks.onDecision === "function") {
        hooks.onDecision(box, String(a.id || ""), decision, remember);
      }
    }
    approve.addEventListener("click", function () {
      decide("approve", rememberBox.checked);
    });
    deny.addEventListener("click", function () {
      decide("deny", rememberBox.checked);
    });
    // v5.3.1 (T07): keyboard parity with the terminal card. The host wires
    // Enter/Esc globally (IME-guarded) and calls these clickers, so a
    // keyboard answer takes the same busy/state path as a mouse answer.
    box.__closeDecide = decide;
    actions.appendChild(approve);
    actions.appendChild(deny);
    box.appendChild(actions);
    box.appendChild(note);
    return box;
  }

  /// The click succeeded: keep the card, say the call is running.
  function approvalResult(card, label, decision) {
    const box = card && card.querySelector ? card.querySelector(".approval-card") : null;
    if (!box) return;
    box.dataset.busy = "1";
    box.classList.remove("deciding");
    if (decision === "deny") {
      box.classList.add("denied");
      const note = box.querySelector(".approval-note");
      if (note) note.textContent = "";
      const state = box.querySelector(".approval-state");
      if (state) state.textContent = label || "Denied";
      return;
    }
    box.classList.add("approved");
    const note = box.querySelector(".approval-note");
    if (note) note.textContent = "";
    const state = box.querySelector(".approval-state");
    if (state) state.textContent = label || "Allowed — running…";
    card.dataset.approved = "1";
  }

  /// The click failed (409 / network): the approval is no longer valid. The
  /// card must NOT look approved — that is the ghost-approval failure.
  function approvalFailed(card, label) {
    const box = card && card.querySelector ? card.querySelector(".approval-card") : null;
    if (!box) return;
    box.classList.remove("deciding");
    box.classList.add("invalid");
    const state = box.querySelector(".approval-state") || (function () {
      const s = box.ownerDocument.createElement("div");
      s.className = "approval-state";
      box.appendChild(s);
      return s;
    })();
    state.textContent = label || "This approval is no longer valid — ask the model to request it again.";
    const buttons = box.querySelectorAll(".approval-btn");
    for (let i = 0; i < buttons.length; i++) buttons[i].disabled = true;
  }

  /// The parked call finished. A refusal is an ordinary red result, so the
  /// approval card goes away; an approval that ran keeps a one-line state.
  function finishApproval(card, status) {
    if (!card || !card.querySelector) return;
    const box = card.querySelector(".approval-card");
    if (!box) return;
    if (status === "denied" || status === "timed_out" || status === "cancelled" || status === "invalidated") {
      if (box.parentElement) box.parentElement.removeChild(box);
      return;
    }
    if (status === "ok" || status === "error") {
      box.dataset.busy = "1";
      box.classList.add(status === "ok" ? "approved" : "failed");
      const state = box.querySelector(".approval-state");
      const buttons = box.querySelectorAll(".approval-btn");
      for (let i = 0; i < buttons.length; i++) buttons[i].disabled = true;
      if (state) {
        state.textContent = status === "ok"
          ? (card.dataset.approved === "1" ? t("approval.approved") : "")
          : t("approval.approvedFailed");
      }
    }
  }

  return {
    buildToolCard: buildToolCard,
    approvalTitle: approvalTitle,
    buildApproval: buildApproval,
    approvalResult: approvalResult,
    approvalFailed: approvalFailed,
    finishApproval: finishApproval,
    summarizeArgs: summarizeArgs,
    // v3.0 R4-A: the pure line builder, executable by the snapshot test.
    toolLine: toolLine,
    toolVerb: toolVerb,
    // v3.0 R6-A: the row as data, so the host can colour it and a test can
    // read the same sentence the DOM was built from.
    rowSpec: rowSpec,
    rowParts: rowParts,
    rowText: rowText,
    buildRowLine: buildRowLine,
    // R24-A: the live path rebuilds a card's row through these two, so there
    // is ONE renderer for a live row and a replayed row.
    updateRow: updateRow,
    setDetailMeta: setDetailMeta,
    failMarker: failMarker,
    isErrorStatus: isErrorStatus,
    // The shared table's templates, so a host that needs one of them (the
    // exit code in a failure's reason) reads the SAME words the row uses.
    fill: fill,
    tpl: tpl,
    // v3.0.3 B-02: the failure rule as data, so a test can pin both directions
    // without a DOM.
    rowFailed: rowFailed,
    editMeasured: editMeasured,
    summaryLine: summaryLine,
    summaryParts: summaryParts,
    assignThinks: assignThinks,
    summarySeparator: summarySeparator,
    turnReceiptText: turnReceiptText,
    rateText: rateText,
    summaryOrder: SUMMARY_ORDER,
    formatDuration: formatDuration,
    detailMetaText: detailMetaText,
    glyph: function (name) { return TOOL_GLYPH[name] || ""; },
    argsTextOf: argsTextOf,
    errorNext: errorNext,
    adviceSection: adviceSection,
    detailSection: detailSection,
    targetOf: targetOf,
    fullTargetOf: fullTargetOf,
    summaryCat: summaryCat,
    isShellTool: isShellTool,
    exitCodeOf: exitCodeOf,
    okStatusText: okStatusText,
    errorStatusText: errorStatusText,
  };
});
