// chart-block.js - a fenced chart the model can put inside an answer (v3.0).
//
// Why a separate file: an answer used to be text, tables and code. A chart is
// the one thing that cannot be expressed as any of them, and a chart the model
// has to ask a tool for arrives after the sentence it belongs to has scrolled
// away. The block is inline: the model writes it where it belongs.
//
// The pipeline is three clean steps, because the answer HTML is sanitised (no
// <style>, no inline style, no scripts) and an SVG built before sanitising
// would be stripped:
//
//   1. extract()  - pull chart fences out of the raw text and leave a token
//                   behind, so marked keeps parsing the rest normally;
//   2. (app.js parses + sanitises the markdown as it always has);
//   3. inject()   - replace the token in the sanitised HTML with markup this
//                   file generated itself, and nothing else.
//
// Every value is escaped here; a malformed spec never throws out of inject().
// A spec that cannot be parsed degrades to its own source with a one-line
// notice - a broken chart must look like the user's text, not an empty box.
(function () {
  "use strict";

  var KINDS = { bar: 1, line: 1, pie: 1 };
  var WIDTH = 680;
  var PAD = { l: 56, r: 20, t: 34, b: 46 };
  // The fence is three backticks. Written from char codes so this file has no
  // literal fence in its own source.
  var BT = String.fromCharCode(96, 96, 96);

  function esc(s) {
    return String(s == null ? "" : s)
      .replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
      .replace(/"/g, "&quot;").replace(/'/g, "&#39;");
  }

  function num(v) {
    var n = typeof v === "number" ? v : parseFloat(String(v).replace(/,/g, ""));
    return isFinite(n) ? n : null;
  }

  // 1,234.5 / 0.75 -> a short, stable label for an axis tick.
  function fmt(n) {
    var a = Math.abs(n);
    if (a >= 1000000) return (n / 1000000).toFixed(a % 1000000 === 0 ? 0 : 1) + "M";
    if (a >= 1000) return (n / 1000).toFixed(a % 1000 === 0 ? 0 : 1) + "k";
    if (Number.isInteger(n)) return String(n);
    return String(Math.round(n * 100) / 100);
  }

  // --- 1. extraction ------------------------------------------------------
  //
  // The info string is tolerated: a fence tagged chart or chart json means the
  // same thing, because a model that writes either is trying to make a chart
  // and refusing it would be pedantry.
  function extract(text) {
    var blocks = [];
    if (typeof text !== "string" || text.indexOf("chart") === -1) {
      return { text: text, blocks: blocks };
    }
    var re = new RegExp("(^|\\n)([ \\t]*)" + BT + "[ \\t]*chart[ \\t]*(?:json)?[ \\t]*\\r?\\n([\\s\\S]*?)\\r?\\n[ \\t]*" + BT + "[ \\t]*(?=\\n|$)", "g");
    var out = "";
    var i = 0;
    var m;
    while ((m = re.exec(text)) !== null) {
      var start = m.index + m[1].length;
      out += text.slice(i, start);
      var token = "@@CLOSE-CHART-" + blocks.length + "@@";
      blocks.push({ token: token, source: m[3] });
      out += token;
      i = m.index + m[0].length;
    }
    if (!blocks.length) return { text: text, blocks: blocks };
    out += text.slice(i);
    return { text: out, blocks: blocks };
  }

  // --- 2. spec parsing ----------------------------------------------------
  //
  // The canonical form is small JSON:
  //   {"type":"bar","title":"...","labels":["A","B"],"values":[1,2],"unit":"x"}
  // A bare array is read as values with generated labels, and a series array is
  // accepted for multi-line charts. Nothing else is guessed: an unknown shape is
  // a parse failure, and a parse failure degrades visibly.
  function parseSpec(source) {
    var raw = String(source || "").trim();
    if (!raw) return null;
    var spec;
    try { spec = JSON.parse(raw); } catch (e) { return null; }
    if (!spec || typeof spec !== "object") return null;
    if (Array.isArray(spec)) spec = { type: "bar", values: spec };
    var type = String(spec.type || "bar").toLowerCase();
    if (!KINDS[type]) type = "bar";

    var labels = Array.isArray(spec.labels) ? spec.labels.map(function (l) { return String(l); }) : [];
    var series = [];
    if (Array.isArray(spec.series) && spec.series.length) {
      spec.series.forEach(function (s) {
        if (!s || !Array.isArray(s.values)) return;
        series.push({ name: String(s.name == null ? "" : s.name), values: s.values.map(num) });
      });
    } else if (Array.isArray(spec.values)) {
      series.push({ name: String(spec.title || ""), values: spec.values.map(num) });
    }
    series = series.filter(function (s) { return s.values.length; });
    if (!series.length) return null;

    var n = Math.max.apply(null, series.map(function (s) { return s.values.length; }));
    if (!labels.length) {
      for (var k = 0; k < n; k++) labels.push(String(k + 1));
    }
    // Pad every series to the same length so a short one cannot shift the
    // others off their labels.
    series.forEach(function (s) {
      while (s.values.length < n) s.values.push(0);
      s.values = s.values.slice(0, n).map(function (v) { return v == null ? 0 : v; });
    });
    labels = labels.slice(0, n);

    return {
      type: type,
      title: spec.title == null ? "" : String(spec.title),
      unit: spec.unit == null ? "" : String(spec.unit),
      labels: labels,
      series: series
    };
  }

  // --- 3. SVG builders ----------------------------------------------------

  function axis(spec, plot) {
    var all = [];
    spec.series.forEach(function (s) { s.values.forEach(function (v) { all.push(v); }); });
    var max = Math.max.apply(null, all);
    var min = Math.min.apply(null, all);
    if (min > 0) min = 0;
    if (max === min) max = min + 1;
    var span = max - min;
    // Round the top up to a readable number so the ticks are not 3.7142...
    var step = Math.pow(10, Math.floor(Math.log(span) / Math.LN10)) / 2;
    max = Math.ceil(max / step) * step;
    var ticks = 4;
    var g = "";
    for (var t = 0; t <= ticks; t++) {
      var value = max - (max - min) * (t / ticks);
      var y = plot.y + plot.h * (t / ticks);
      g += "<line class=\"cc-grid\" x1=\"" + plot.x + "\" y1=\"" + y.toFixed(1) +
        "\" x2=\"" + (plot.x + plot.w) + "\" y2=\"" + y.toFixed(1) + "\"/>";
      g += "<text class=\"cc-tick\" x=\"" + (plot.x - 8) + "\" y=\"" + (y + 4).toFixed(1) +
        "\" text-anchor=\"end\">" + esc(fmt(value)) + "</text>";
    }
    return { min: min, max: max, svg: g, yOf: function (v) {
      return plot.y + plot.h - ((v - min) / (max - min)) * plot.h;
    } };
  }

  function xLabels(labels, plot) {
    var n = labels.length;
    var out = "";
    var slot = plot.w / Math.max(1, n);
    // More than 8 labels: print every other one, or the axis turns into a smear.
    var everyN = n > 8 ? Math.ceil(n / 8) : 1;
    labels.forEach(function (l, i) {
      if (i % everyN !== 0 && i !== n - 1) return;
      var x = plot.x + slot * (i + 0.5);
      var text = l.length > 10 ? l.slice(0, 9) + "..." : l;
      out += "<text class=\"cc-xlabel\" x=\"" + x.toFixed(1) + "\" y=\"" + (plot.y + plot.h + 20) +
        "\" text-anchor=\"middle\">" + esc(text) + "</text>";
    });
    return out;
  }

  var PALETTE = ["#6c5ce7", "#00b894", "#e17055", "#0984e3", "#fdcb6e", "#636e72"];

  function baseline(plot) {
    return "<line class=\"cc-axis\" x1=\"" + plot.x + "\" y1=\"" + (plot.y + plot.h) +
      "\" x2=\"" + (plot.x + plot.w) + "\" y2=\"" + (plot.y + plot.h) + "\"/>";
  }

  function buildBar(spec) {
    var plot = { x: PAD.l, y: PAD.t, w: WIDTH - PAD.l - PAD.r, h: 220 };
    var ax = axis(spec, plot);
    var n = spec.labels.length;
    var groups = Math.max(1, spec.series.length);
    var slot = plot.w / Math.max(1, n);
    var barW = Math.max(3, (slot * 0.62) / groups);
    var body = ax.svg;
    spec.series.forEach(function (s, si) {
      s.values.forEach(function (v, i) {
        var h = Math.abs(plot.y + plot.h - ax.yOf(v));
        var x = plot.x + slot * i + (slot - barW * groups) / 2 + barW * si;
        body += "<rect class=\"cc-bar\" x=\"" + x.toFixed(1) + "\" y=\"" + ax.yOf(v).toFixed(1) +
          "\" width=\"" + barW.toFixed(1) + "\" height=\"" + Math.max(0, h).toFixed(1) +
          "\" rx=\"2\" fill=\"" + PALETTE[si % PALETTE.length] + "\"><title>" +
          esc(spec.labels[i] + ": " + fmt(v) + (spec.unit ? " " + spec.unit : "")) +
          "</title></rect>";
      });
    });
    body += xLabels(spec.labels, plot);
    return body + baseline(plot);
  }

  function buildLine(spec) {
    var plot = { x: PAD.l, y: PAD.t, w: WIDTH - PAD.l - PAD.r, h: 220 };
    var ax = axis(spec, plot);
    var slot = plot.w / Math.max(1, spec.labels.length);
    var body = ax.svg;
    spec.series.forEach(function (s, si) {
      var pts = s.values.map(function (v, i) {
        return (plot.x + slot * (i + 0.5)).toFixed(1) + "," + ax.yOf(v).toFixed(1);
      }).join(" ");
      var colour = PALETTE[si % PALETTE.length];
      body += "<polyline class=\"cc-line\" points=\"" + pts + "\" fill=\"none\" stroke=\"" +
        colour + "\" stroke-width=\"2\"/>";
      s.values.forEach(function (v, i) {
        body += "<circle class=\"cc-dot\" cx=\"" + (plot.x + slot * (i + 0.5)).toFixed(1) +
          "\" cy=\"" + ax.yOf(v).toFixed(1) + "\" r=\"3\" fill=\"" + colour + "\"><title>" +
          esc(spec.labels[i] + ": " + fmt(v)) + "</title></circle>";
      });
    });
    body += xLabels(spec.labels, plot);
    return body + baseline(plot);
  }

  function buildPie(spec) {
    var s = spec.series[0];
    var total = s.values.reduce(function (a, b) { return a + Math.abs(b); }, 0);
    if (!total) return "<text class=\"cc-tick\" x=\"" + (WIDTH / 2) + "\" y=\"120\" text-anchor=\"middle\">0</text>";
    var cx = 150, cy = 120, r = 92;
    var a0 = -Math.PI / 2;
    var body = "";
    s.values.forEach(function (v, i) {
      var frac = Math.abs(v) / total;
      var a1 = a0 + frac * Math.PI * 2;
      var large = frac > 0.5 ? 1 : 0;
      var x0 = cx + r * Math.cos(a0), y0 = cy + r * Math.sin(a0);
      var x1 = cx + r * Math.cos(a1), y1 = cy + r * Math.sin(a1);
      // A single 100% slice cannot be drawn as an arc (start == end): use a circle.
      if (frac >= 0.9999) {
        body += "<circle class=\"cc-slice\" cx=\"" + cx + "\" cy=\"" + cy + "\" r=\"" + r +
          "\" fill=\"" + PALETTE[i % PALETTE.length] + "\"/>";
      } else {
        body += "<path class=\"cc-slice\" d=\"M" + cx + "," + cy + " L" + x0.toFixed(2) + "," +
          y0.toFixed(2) + " A" + r + "," + r + " 0 " + large + " 1 " + x1.toFixed(2) + "," +
          y1.toFixed(2) + " Z\" fill=\"" + PALETTE[i % PALETTE.length] + "\"><title>" +
          esc(spec.labels[i] + ": " + fmt(v)) + "</title></path>";
      }
      a0 = a1;
    });
    // Legend on the right: colour chip + label + share.
    var ly = 48;
    spec.labels.forEach(function (l, i) {
      var pct = Math.round((Math.abs(s.values[i]) / total) * 100);
      body += "<rect x=\"320\" y=\"" + ly + "\" width=\"10\" height=\"10\" rx=\"2\" fill=\"" +
        PALETTE[i % PALETTE.length] + "\"/>";
      body += "<text class=\"cc-legend\" x=\"338\" y=\"" + (ly + 9) + "\">" +
        esc(l.length > 14 ? l.slice(0, 13) + "..." : l) + "  " + pct + "%</text>";
      ly += 22;
    });
    return body;
  }

  function render(spec) {
    var body = spec.type === "line" ? buildLine(spec) : spec.type === "pie" ? buildPie(spec) : buildBar(spec);
    var legend = "";
    if (spec.type !== "pie" && spec.series.length > 1) {
      var lx = PAD.l;
      spec.series.forEach(function (s, i) {
        legend += "<rect x=\"" + lx + "\" y=\"10\" width=\"10\" height=\"10\" rx=\"2\" fill=\"" +
          PALETTE[i % PALETTE.length] + "\"/>";
        legend += "<text class=\"cc-legend\" x=\"" + (lx + 18) + "\" y=\"19\">" + esc(s.name || ("#" + (i + 1))) + "</text>";
        lx += 24 + Math.min(120, (s.name || "").length * 8);
      });
    }
    var title = spec.title
      ? "<text class=\"cc-title\" x=\"" + PAD.l + "\" y=\"18\">" + esc(spec.title) +
        (spec.unit ? " <tspan class=\"cc-unit\">(" + esc(spec.unit) + ")</tspan>" : "") + "</text>"
      : "";
    var height = spec.type === "pie" ? 250 : 300;
    return "<figure class=\"close-chart\" data-chart=\"" + esc(spec.type) + "\">" +
      "<svg viewBox=\"0 0 " + WIDTH + " " + height + "\" role=\"img\" aria-label=\"" +
      esc(spec.title || "chart") + "\" preserveAspectRatio=\"xMidYMid meet\">" +
      legend + title + body + "</svg></figure>";
  }

  // A spec that does not parse is shown as its own source, with a notice: the
  // user still sees what the model wrote and can copy it out.
  function degraded(source) {
    var note = typeof t === "function" ? t("chart.parseFailed") : "Could not parse the chart; showing the raw content below";
    return "<figure class=\"close-chart close-chart-bad\">" +
      "<figcaption class=\"cc-bad-note\">" + esc(note) + "</figcaption>" +
      "<pre><code>" + esc(source) + "</code></pre></figure>";
  }

  // --- 4. injection -------------------------------------------------------

  function inject(html, blocks) {
    if (!blocks || !blocks.length || typeof html !== "string") return html;
    for (var i = 0; i < blocks.length; i++) {
      var b = blocks[i];
      var spec = parseSpec(b.source);
      var piece = spec ? render(spec) : degraded(b.source);
      html = html.split(b.token).join(piece);
    }
    return html;
  }

  window.CloseCharts = {
    extract: extract,
    inject: inject,
    // Exposed for tests: the same functions the pipeline uses.
    parseSpec: parseSpec,
    render: render
  };
})();
