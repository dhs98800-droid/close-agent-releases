// v3.0 R20 — ONE error list for the whole product.
//
// The keychain error used to be a paragraph per provider, printed straight
// into a red box: six broken keys meant six copies of the same advice, and
// the settings page could not be used at all (the user reported the right
// side cropped and no control reachable). This module is the list every
// pane will use from now on:
//
//   - ONE summary line, always. The count, and what went wrong.
//   - the reason is written ONCE for the whole list, not once per row;
//   - the default is COLLAPSED, so a wall of errors never eats the page;
//   - the block is height-capped and scrolls: it can never push the
//     settings page out of the window;
//   - only the MOST RECENT error set is kept. Rendering again replaces the
//     list; history never stacks up.
//
// The document is passed IN (the module never reaches for a global), so it
// can be unit-tested against the tiny DOM shim in tests/dom.js — no
// browser, no bundler. UMD, like tool_card.js.
(function (root, factory) {
  if (typeof module === "object" && module.exports) {
    module.exports = factory();
  } else {
    root.CloseErrorList = factory();
  }
})(typeof self !== "undefined" ? self : this, function () {
  "use strict";

  /// The height cap, in pixels. The stylesheet agrees (`.errlist` has the
  /// same `max-height`), so the two can never drift into a page that
  /// overflows.
  var MAX_HEIGHT = 220;

  /// The distinct reason codes of the items, in the order they appear.
  ///
  /// This is what makes "the same reason is written once" a property of
  /// the COMPONENT rather than a promise the caller has to keep: six rows
  /// with one cause produce one reason line.
  function distinctReasons(items) {
    var seen = {};
    var out = [];
    (items || []).forEach(function (it) {
      var code = it && it.reason;
      if (!code || seen[code]) return;
      seen[code] = true;
      out.push(code);
    });
    return out;
  }

  /// The TEXT of the whole list — the same words the DOM shows.
  ///
  /// PURE: no DOM, no globals, so a snapshot test can pin every word of
  /// it. The shape is:
  ///
  ///   <summary> [<toggle>]
  ///   <reason>
  ///   <label> · <status> [<action> ...]

  function renderErrorListText(spec) {
    spec = spec || {};
    var items = spec.items || [];
    var toggle = spec.toggle || {};
    var reasons = spec.reasons || {};
    var expanded = !!spec.expanded;
    var lines = [];
    var head = String(spec.summary || "");
    // v3.0 R20-B: the summary line carries the ONE action that needs no
    // input at all (retry everything), and the disclosure.
    if (spec.summaryAction && spec.summaryAction.label) {
      head += " [" + String(spec.summaryAction.label) + "]";
    }
    head += " [" + (expanded ? (toggle.expanded || "") : (toggle.collapsed || "")) + "]";
    lines.push(head);
    if (!expanded) return lines.join("\n");
    distinctReasons(items).forEach(function (code) {
      var text = reasons[code];
      if (text) lines.push(String(text));
    });
    items.forEach(function (it) {
      var row = String(it.label || "") + " · " + String(it.status || "");
      var acts = (it.actions || []).map(function (a) { return String(a.label || ""); });
      if (acts.length) row += " [" + acts.join(" ") + "]";
      lines.push(row);
    });
    return lines.join("\n");
  }

  function el(doc, tag, className, text) {
    var node = doc.createElement(tag);
    if (className) node.className = className;
    if (text != null) node.textContent = String(text);
    return node;
  }

  /// Render the list into `container`.
  ///
  /// spec:
  ///   summary  — the one line (the count and what went wrong)
  ///   reasons  — {code: sentence}; each DISTINCT code is written once
  ///   items    — [{id, label, status, reason, actions: [{id, label}]}]
  ///   expanded — default false; the list starts collapsed
  ///   toggle   — {collapsed, expanded}: the button labels
  ///   summaryAction — {id, label}: the one action that needs no input
  ///                   (retry everything), shown on the summary line
  ///   emptyText — what to show when there is nothing wrong
  ///
  /// options:
  ///   doc      — the document (defaults to the container's ownerDocument)
  ///   onToggle — called with the new expanded flag
  ///   onAction — called with (actionId, item, event)
  ///   onSummaryAction — called with (actionId, spec, event)
  ///
  /// Returns {expanded, items, reasons}.
  function renderErrorList(container, spec, options) {
    if (!container) return null;
    spec = spec || {};
    options = options || {};
    var doc = options.doc
      || container.ownerDocument
      || (typeof document !== "undefined" ? document : null);
    if (!doc) return null;
    var items = spec.items || [];
    var toggle = spec.toggle || {};
    var reasons = spec.reasons || {};
    var expanded = !!spec.expanded;

    // The MOST RECENT set replaces the previous one. History never stacks.
    container.textContent = "";
    if (container.classList) {
      container.classList.add("errlist");
      container.classList.remove("errlist-expanded");
      container.classList.remove("errlist-collapsed");
    }

    // Nothing wrong: the block is hidden and empty. It must not leave a
    // red line on the page.
    if (!items.length) {
      if (container.classList) container.classList.add("hidden");
      if (spec.emptyText) container.appendChild(el(doc, "span", "errlist-empty", spec.emptyText));
      return { expanded: false, items: 0, reasons: 0 };
    }
    if (container.classList) container.classList.remove("hidden");

    // --- the summary line -------------------------------------------
    var head = el(doc, "div", "errlist-summary");
    head.appendChild(el(doc, "span", "errlist-summary-text", spec.summary || ""));
    // v3.0 R20-B: the one-click recovery for the WHOLE list, on the summary
    // line. It needs no input, so it is the only action that belongs here.
    if (spec.summaryAction && spec.summaryAction.label) {
      var sumBtn = el(doc, "button", "errlist-summary-btn", spec.summaryAction.label);
      sumBtn.setAttribute("type", "button");
      sumBtn.setAttribute("data-action", String(spec.summaryAction.id || ""));
      if (options.onSummaryAction) {
        sumBtn.addEventListener("click", function (ev) {
          if (ev && ev.preventDefault) ev.preventDefault();
          options.onSummaryAction(spec.summaryAction.id, spec, ev);
        });
      }
      head.appendChild(sumBtn);
    }
    var toggleBtn = el(doc, "button", "errlist-toggle",
      expanded ? (toggle.expanded || "") : (toggle.collapsed || ""));
    toggleBtn.setAttribute("type", "button");
    toggleBtn.setAttribute("aria-expanded", expanded ? "true" : "false");
    if (options.onToggle) {
      toggleBtn.addEventListener("click", function (ev) {
        if (ev && ev.preventDefault) ev.preventDefault();
        options.onToggle(!expanded, spec);
      });
    }
    head.appendChild(toggleBtn);
    container.appendChild(head);

    if (!expanded) {
      if (container.classList) container.classList.add("errlist-collapsed");
      return { expanded: false, items: items.length, reasons: 0 };
    }
    if (container.classList) container.classList.add("errlist-expanded");

    // --- the rows ----------------------------------------------------
    var body = el(doc, "div", "errlist-body");
    distinctReasons(items).forEach(function (code) {
      var text = reasons[code];
      if (text) body.appendChild(el(doc, "div", "errlist-reason", text));
    });
    items.forEach(function (it) {
      var row = el(doc, "div", "errlist-row");
      if (it.id) row.setAttribute("data-slot", String(it.id));
      if (it.reason) row.setAttribute("data-reason", String(it.reason));
      row.appendChild(el(doc, "span", "errlist-row-label", it.label || ""));
      row.appendChild(el(doc, "span", "errlist-row-status", it.status || ""));
      var acts = it.actions || [];
      if (acts.length) {
        var box = el(doc, "span", "errlist-row-actions");
        acts.forEach(function (a) {
          var btn = el(doc, "button", "errlist-row-btn", a.label || "");
          btn.setAttribute("type", "button");
          btn.setAttribute("data-action", String(a.id || ""));
          if (options.onAction) {
            btn.addEventListener("click", function (ev) {
              if (ev && ev.preventDefault) ev.preventDefault();
              options.onAction(a.id, it, ev, spec);
            });
          }
          box.appendChild(btn);
        });
        row.appendChild(box);
      }
      body.appendChild(row);
    });
    container.appendChild(body);
    return { expanded: true, items: items.length, reasons: distinctReasons(items).length };
  }

  return {
    render: renderErrorList,
    renderText: renderErrorListText,
    distinctReasons: distinctReasons,
    MAX_HEIGHT: MAX_HEIGHT,
  };
});
