// v1.0.133: continuous-curvature corners, painted on EVERY platform.
//
// Why a painter and not `corner-shape` alone: this WKWebView does not support
// the property (verified at runtime), and Chromium/Firefox do not either, so a
// CSS-only squircle is invisible on most installs. This script draws one inline
// SVG path per rounded surface whose single subpath carries BOTH the fill and
// the hairline. A path stroke has constant width, so borders stay even at every
// corner; nothing is clipped, so focus rings and shadows survive.
//
// v1.0.133 rewrite:
//   * every rounded element is considered, not a fixed list of 11 cards;
//   * a refresh clears the inline paint to read the AUTHOR's colours, then
//     ALWAYS repaints. The old code cleared first and returned early when its
//     cache key matched — which erased the shape and never put it back. That is
//     the 'corners disappear' bug;
//   * ResizeObserver repaints when a card/input grows, so the path always matches
//     the real pixel size (a stretched SVG distorted the corners before);
//   * pointer/focus/active/change + class changes repaint the affected element,
//     so hover colours and `.active` states are never frozen under an inline
//     background;
//   * pills, circles, inline fragments, form controls, images and gradient/image
//     backgrounds are left alone: a capsule must stay a capsule, and a gradient
//     cannot be flattened into one SVG fill.
//
// Depends on nothing. Loads after app.js; safe on file:// and any webview.
// v1.1.8 — the painter must never be the reason a surface loses its colour.
//
// It clears an element's inline background to read the AUTHOR colours, which
// works only when those colours come from a stylesheet. The file/diff viewer card
// carries its colour ONLY inline, so the clear left getComputedStyle answering
// "transparent": the painter then drew fill="none" with just the border, and the
// card opened hollow with the transcript showing through. That was the reported
// bug. Fixed by (a) leaving #content-viewer alone, (b) falling back to the
// remembered inline colour, (c) restoring the inline paint when the element turns
// out not to be paintable. Values the painter itself wrote are excluded from (b),
// or a hover that leaves would keep its highlight.
//
// (d) Every way out of the clear-then-measure block gives the author's inline
// values back, and only THOSE: a colour the stylesheet supplies is never copied
// into the inline slot, where it would freeze the next rule change. The
// one-frame hold (a layout that measures 0px mid-reflow) re-establishes the
// whole paint including the border sentinel — without it the author's inline
// border colour was dropped there and the next pass took the stylesheet's.
(function () {
  if (!document.createElementNS) return;

  var K = 0.45;          // cubic handle as a fraction of the radius
  var MIN_SIZE = 8;      // smaller than this, a squircle is invisible noise
  var seen = new WeakSet();
  var tracked = [];
  var dirty = new Set();
  var dirtyRaf = 0;
  var resizeObserver = null;
  var resizeTimer = 0;

  function squirclePx(v) {
    var n = parseFloat(v);
    return isFinite(n) ? n : 0;
  }

  function squircleRadii(cs, w, h) {
    var max = Math.min(w, h) / 2;
    function c(r) { return Math.max(0, Math.min(squirclePx(r), max)); }
    return [
      c(cs.borderTopLeftRadius),
      c(cs.borderTopRightRadius),
      c(cs.borderBottomRightRadius),
      c(cs.borderBottomLeftRadius)
    ];
  }

  // A capsule/circle: every corner already uses the maximum radius. Painting a
  // squircle here would visibly flatten an avatar or a toggle track.
  function squircleIsPill(r, w, h) {
    var max = Math.min(w, h) / 2;
    return r[0] >= max - 0.5 && r[1] >= max - 0.5 &&
           r[2] >= max - 0.5 && r[3] >= max - 0.5;
  }

  function squirclePath(w, h, r, sw) {
    var tl = r[0], tr = r[1], br = r[2], bl = r[3];
    var o = sw / 2;
    var W = Math.max(1, w - sw);
    var H = Math.max(1, h - sw);
    var cap = Math.min(W, H) / 2;
    tl = Math.min(tl, cap); tr = Math.min(tr, cap);
    br = Math.min(br, cap); bl = Math.min(bl, cap);
    var d = [];
    d.push('M' + (o + tl) + ',' + o);
    d.push('H' + (o + W - tr));
    if (tr > 0) d.push('C' + (o + W - tr + tr * K) + ',' + o + ' ' + (o + W) + ',' + (o + tr - tr * K) + ' ' + (o + W) + ',' + (o + tr));
    d.push('V' + (o + H - br));
    if (br > 0) d.push('C' + (o + W) + ',' + (o + H - br + br * K) + ' ' + (o + W - br + br * K) + ',' + (o + H) + ' ' + (o + W - br) + ',' + (o + H));
    d.push('H' + (o + bl));
    if (bl > 0) d.push('C' + (o + bl - bl * K) + ',' + (o + H) + ' ' + o + ',' + (o + H - bl + bl * K) + ' ' + o + ',' + (o + H - bl));
    d.push('V' + (o + tl));
    if (tl > 0) d.push('C' + o + ',' + (o + tl - tl * K) + ' ' + (o + tl - tl * K) + ',' + o + ' ' + (o + tl) + ',' + o);
    d.push('Z');
    return d.join(' ');
  }

  function squircleSvgUrl(w, h, d, fill, stroke, sw) {
    var f = fill || 'none';
    var svg =
      '<svg xmlns="http://www.w3.org/2000/svg" width="' + w + '" height="' + h +
      '" viewBox="0 0 ' + w + ' ' + h + '">' +
      '<path d="' + d + '" fill="' + f + '"' +
      (stroke && sw > 0 ? ' stroke="' + stroke + '" stroke-width="' + sw + '"' : '') +
      '/></svg>';
    return 'url("data:image/svg+xml,' + encodeURIComponent(svg) + '")';
  }

  function squircleComplex(cs) {
    var img = cs.backgroundImage || 'none';
    if (img.indexOf('gradient') !== -1) return true;
    if (img.indexOf('url(') === 0 && img.indexOf('data:image/svg+xml') === -1) return true;
    return false;
  }

  function squircleEligible(el) {
    if (!el || el.nodeType !== 1) return false;
    // v1.1.8: the file/diff viewer owns its card (radius + shadow + an intentionally
    // translucent scrim). Flattening it into an SVG path is not wanted there, and it
    // is the element the "hollow dialog" report was about.
    if (el.id === 'content-viewer' || el.id === 'content-viewer-scrim') return false;
    if (el.closest && el.closest('#content-viewer, #content-viewer-scrim')) return false;
    if (el.namespaceURI && el.namespaceURI !== 'http://www.w3.org/1999/xhtml') return false;
    var tag = el.tagName;
    if (tag === 'IMG' || tag === 'SVG' || tag === 'CANVAS' || tag === 'VIDEO') return false;
    if (tag === 'INPUT' || tag === 'TEXTAREA' || tag === 'SELECT' || tag === 'OPTION') return false;
    var cs = getComputedStyle(el);
    var display = cs.display;
    if (display === 'inline' || display === 'contents' || display === 'none') return false;
    var w = el.offsetWidth || 0;
    var h = el.offsetHeight || 0;
    if (w < MIN_SIZE || h < MIN_SIZE) return false;
    var r = squircleRadii(cs, w, h);
    if (!r[0] && !r[1] && !r[2] && !r[3]) return false;
    if (squircleIsPill(r, w, h)) return false;
    if (cs.borderTopStyle === 'dashed' || cs.borderTopStyle === 'dotted') return false;
    return true;
  }

  // Keep width/transform/opacity/shadow motion; drop the colour transitions.
  // Without this, clearing the inline paint for a measurement makes the CSS
  // background/border animate, and transitionend schedules another repaint:
  // a self-sustaining flicker on every edge.
  function squircleMotion(el, cs) {
    var props = String(cs.transitionProperty || 'none').split(',');
    var durs = String(cs.transitionDuration || '0s').split(',');
    var tims = String(cs.transitionTimingFunction || 'ease').split(',');
    var dels = String(cs.transitionDelay || '0s').split(',');
    if (props.length === 1 && props[0].trim() === 'none') return;
    function pick(a, i) { return String(a[i % a.length]).trim(); }
    var kp = [], kd = [], kt = [], ke = [];
    for (var i = 0; i < props.length; i++) {
      var p = props[i].trim();
      if (!p) continue;
      if (p === 'all' || p === 'background' || p === 'background-color' ||
          p === 'border' || p === 'border-color' ||
          p.indexOf('background') === 0 || p.indexOf('border-color') === 0) continue;
      kp.push(p);
      kd.push(pick(durs, i));
      kt.push(pick(tims, i));
      ke.push(pick(dels, i));
    }
    if (!kp.length) {
      el.style.transition = 'none';
      return;
    }
    el.style.transitionProperty = kp.join(', ');
    el.style.transitionDuration = kd.join(', ');
    el.style.transitionTimingFunction = kt.join(', ');
    el.style.transitionDelay = ke.join(', ');
  }

  function squircleUnmotion(el) {
    el.style.transition = '';
    el.style.transitionProperty = '';
    el.style.transitionDuration = '';
    el.style.transitionTimingFunction = '';
    el.style.transitionDelay = '';
  }

  function squircleApply(el) {
    if (!el || !el.isConnected) return;
    if (el.closest && el.closest('#content-viewer, #content-viewer-scrim')) return;
    // v1.1.1: measure with colour transitions suppressed ALWAYS, not only when a
    // shape is already painted. An attribute-driven background change
    // (aria-selected on the workspace tabs, :hover, .active) starts a CSS
    // transition, and getComputedStyle read mid-flight returns the OLD colour —
    // the painter then paints the state the element is LEAVING, so the highlight
    // lags one toggle behind and two tabs stay lit.
    squircleMotion(el, getComputedStyle(el));

    // v1.1.8: capture the inline paint; provenance is recovered after the clear
    // (see the header note). What WE painted is not an author colour.
    var ownBg = el.style.backgroundColor;
    var ownImg = el.style.backgroundImage;
    var ownBorder = el.style.borderColor;

    // Clear OUR paint so getComputedStyle answers with the author colours
    // (hover/active/focus included). Colour transitions are suppressed above,
    // so this read/write pair cannot animate the edge.
    el.style.backgroundImage = '';
    el.style.backgroundColor = '';
    el.style.borderColor = '';

    // Recover what the author really wrote. The inline slot now equals our own
    // paint when this element was painted before, and that paint must not be
    // mistaken for an author colour - but the author value we replaced has to
    // survive, or the SECOND repaint of an inline-only surface goes hollow again.
    if (ownBg === el.__sqFill) ownBg = el.__sqFromInline ? (el.__sqAuthorBg || '') : '';
    if (ownImg === el.__sqImg) ownImg = '';
    // A border colour the author wrote INLINE must be given back on every way
    // out; one the stylesheet supplies must NOT be copied into the inline slot,
    // or the hairline freezes on that colour and a later rule change cannot
    // reach it. `borderFromInline` therefore remembers which of the two it is.
    var borderFromInline = !!ownBorder && ownBorder !== 'transparent';
    // Our own painted sentinel is 'transparent'. It may only be resolved back to
    // an author value when the author wrote that colour INLINE: `__sqAuthorBorder`
    // also records the computed colour of a stylesheet border, and replaying that
    // would pin the hairline on the colour it had when it was painted — a later
    // rule change (theme switch, hover) could never reach it. Reset to '' so the
    // stroke falls back to cs.borderTopColor and the cascade speaks.
    if (ownBorder === 'transparent' && el.__sqAuthorBorderFromInline) {
      ownBorder = el.__sqAuthorBorder || '';
      borderFromInline = !!ownBorder;
    }

    var cs = getComputedStyle(el);
    var display = cs.display;
    var paintable = display !== 'inline' && display !== 'contents' && display !== 'none';
    var w = el.offsetWidth || 0;
    var h = el.offsetHeight || 0;
    if (paintable && (w < MIN_SIZE || h < MIN_SIZE)) paintable = false;
    var r = paintable ? squircleRadii(cs, w, h) : [0, 0, 0, 0];
    if (paintable && (!r[0] && !r[1] && !r[2] && !r[3])) paintable = false;
    if (paintable && squircleIsPill(r, w, h)) paintable = false;
    if (paintable && (cs.borderTopStyle === 'dashed' || cs.borderTopStyle === 'dotted')) paintable = false;
    // A gradient/image background cannot be flattened into one SVG fill, and the
    // clear above hides an inline one from squircleComplex(cs) — decide from the
    // remembered inline value as well.
    var ownComplex = !!ownImg && (ownImg.indexOf('gradient') !== -1 || ownImg.indexOf('url(') === 0);
    if (paintable && (squircleComplex(cs) || ownComplex)) paintable = false;

    var fill = cs.backgroundColor;
    var noFill = !fill || fill === 'rgba(0, 0, 0, 0)' || fill === 'transparent';
    var fromInline = noFill;
    // v1.1.8: fall back to the inline colour the author wrote. Reading only the
    // computed style here is what turned an inline-styled card into fill="none".
    if (paintable && noFill && ownBg && ownBg !== 'transparent' && ownBg !== 'rgba(0, 0, 0, 0)') {
      fill = ownBg;
      noFill = false;
    }
    var bw = Math.max(0, squirclePx(cs.borderTopWidth));
    // Our own painted sentinel is 'transparent'; only a real inline colour counts
    // as the author border (otherwise the second apply loses the stroke and the
    // cache key changes on every refresh).
    var stroke = bw > 0
      ? (ownBorder && ownBorder !== 'transparent' ? ownBorder : cs.borderTopColor)
      : '';
    if (stroke === 'rgba(0, 0, 0, 0)' || stroke === 'transparent') stroke = '';
    if (paintable && noFill && !stroke) paintable = false;

    if (!paintable) {
      // v1.1.2: a layout that is mid-change (a button momentarily 0px wide while
      // the composer re-flows, a tab between two frames) measures as
      // "not paintable" for ONE frame. Erasing the paint there is what made the
      // send key blink out and back on hover. Keep what is already painted for
      // one frame and re-check; a SECOND consecutive miss really does clear.
      //
      // The retry counter (not a boolean) is what makes that terminate: a flag
      // cleared before the re-check would read "no prior miss" on every pass and
      // keep the shape forever.
      if (el.__sqImg && (el.__sqMissRetries || 0) < 1) {
        el.__sqMissRetries = (el.__sqMissRetries || 0) + 1;
        el.style.backgroundImage = el.__sqImg;
        el.style.backgroundColor = el.__sqFill || 'transparent';
        // The held frame must re-establish the WHOLE paint, border included.
        if (el.__sqAuthorBorder) el.style.borderColor = 'transparent';
        requestAnimationFrame(function () {
          squircleEnqueue(el);
        });
        return;
      }
      el.__sqMissRetries = 0;
      el.__sqKey = '';
      el.__sqImg = '';
      // v1.1.8: give the inline paint back to the author. Bailing out after the
      // clear used to leave the element with no background at all.
      if (ownImg) el.style.backgroundImage = ownImg;
      if (ownBg) el.style.backgroundColor = ownBg;
      if (ownBorder && borderFromInline) el.style.borderColor = ownBorder;
      squircleUnmotion(el);
      return;
    }
    el.__sqMissRetries = 0;

    var sw = stroke ? bw : 0;
    var key = w + 'x' + h + '|' + r.join(',') + '|' + (noFill ? 'none' : fill) +
      '|' + stroke + '|' + bw;
    if (el.__sqKey === key && el.__sqImg) {
      // Unchanged: restore exactly what was already painted. The old code
      // returned here AFTER clearing, which erased the corner on every refresh.
      el.style.backgroundImage = el.__sqImg;
      el.style.backgroundColor = el.__sqFill || 'transparent';
      if (stroke) el.style.borderColor = 'transparent';
      squircleMotion(el, cs);
      return;
    }

    squircleMotion(el, cs);
    var img = squircleSvgUrl(
      Math.round(w), Math.round(h),
      squirclePath(w, h, r, sw),
      noFill ? 'none' : fill,
      stroke, sw
    );
    el.__sqKey = key;
    el.__sqImg = img;
    el.style.backgroundImage = img;
    el.style.backgroundSize = '100% 100%';
    el.style.backgroundRepeat = 'no-repeat';
    el.style.backgroundOrigin = 'border-box';
    // v1.1.3: never leave the box transparent behind the shape. The shape is an
    // IMAGE, and swapping background-image to a NEW data URI spends at least one
    // frame with no image painted; with a transparent backdrop that frame is an
    // empty control, which is the "the send key blinks when I hover it" report.
    // The author colour underneath turns the worst case into a rounded rect of
    // the right colour, and a superellipse covers its own circular corners, so
    // the shape still reads as a squircle in that frame.
    el.__sqFill = noFill ? 'transparent' : fill;
    el.__sqFromInline = fromInline;
    el.__sqAuthorBg = fromInline && !noFill ? fill : '';
    el.__sqAuthorBorder = stroke;
    // The flag is what makes `__sqAuthorBorder` replayable: a computed value is
    // recorded for the sentinel bookkeeping (the one-frame hold re-establishes
    // it), but only an INLINE-authored colour may be written back / resolved.
    el.__sqAuthorBorderFromInline = borderFromInline;
    el.style.backgroundColor = el.__sqFill;
    if (stroke) el.style.borderColor = 'transparent';
  }

  function squircleEnqueue(el) {
    if (!el || !el.__sqTracked) return;
    dirty.add(el);
    if (dirtyRaf) return;
    dirtyRaf = requestAnimationFrame(function () {
      dirtyRaf = 0;
      var list = [];
      dirty.forEach(function (x) { list.push(x); });
      dirty.clear();
      for (var i = 0; i < list.length; i++) squircleApply(list[i]);
    });
  }

  function squircleChain(node) {
    while (node && node !== document) {
      if (node.__sqTracked) squircleEnqueue(node);
      node = node.parentNode;
    }
  }

  function squircleTrack(el) {
    if (seen.has(el)) return;
    seen.add(el);
    el.__sqTracked = true;
    tracked.push(el);
    if (resizeObserver) resizeObserver.observe(el);
    squircleApply(el);
  }

  function squircleScan(root) {
    var all = [];
    if (root && root.nodeType === 1) all.push(root);
    var scope = (root && root.querySelectorAll) ? root : document;
    if (scope.querySelectorAll) {
      var nodes = scope.querySelectorAll('*');
      for (var i = 0; i < nodes.length; i++) all.push(nodes[i]);
    }
    var batch = [];
    for (var j = 0; j < all.length; j++) {
      var el = all[j];
      if (seen.has(el)) continue;
      if (squircleEligible(el)) batch.push(el);
    }
    for (var k = 0; k < batch.length; k++) squircleTrack(batch[k]);
  }

  // Re-apply every tracked element (theme, window resize, late fonts). Detached
  // nodes are dropped so the WeakSet and the observer list cannot grow forever.
  function squircleRefresh() {
    var live = [];
    for (var i = 0; i < tracked.length; i++) {
      var el = tracked[i];
      if (!el.isConnected) {
        seen.delete(el);
        el.__sqTracked = false;
        if (resizeObserver) resizeObserver.unobserve(el);
        continue;
      }
      squircleApply(el);
      live.push(el);
    }
    tracked = live;
    squircleScan(document);
  }

  try {
    if (window.ResizeObserver) {
      resizeObserver = new ResizeObserver(function (entries) {
        for (var i = 0; i < entries.length; i++) squircleApply(entries[i].target);
      });
    }
  } catch (e) { resizeObserver = null; }

  // New nodes: track and paint only what was added. Class flips (`.active`,
  // `.hidden`, tool states) repaint the element or make a hidden one eligible.
  try {
    new MutationObserver(function (records) {
      for (var i = 0; i < records.length; i++) {
        var rec = records[i];
        if (rec.type === 'childList') {
          for (var j = 0; j < rec.addedNodes.length; j++) {
            var n = rec.addedNodes[j];
            if (n.nodeType === 1) squircleScan(n);
          }
        } else if (rec.type === 'attributes') {
          // class flips (.active/.hidden/tool states) and the disabled attribute
          // change the author colours without a childList mutation.
          var t = rec.target;
          if (t && t.nodeType === 1) {
            if (t.__sqTracked) squircleEnqueue(t);
            else if (t !== document.documentElement && t !== document.body) squircleScan(t);
          }
        }
      }
    }).observe(document.documentElement, {
      childList: true,
      subtree: true,
      attributes: true,
      // v1.1.1: aria-selected is how the workspace tabs and several toggles
      // express "selected". Without it the painter never repaints on a tab
      // switch, so the tab you left keeps its painted highlight.
      attributeFilter: [
        'class',
        'disabled',
        'aria-selected',
        'aria-expanded',
        'aria-checked',
        'aria-pressed',
        'data-active'
      ]
    });
  } catch (e) {}

  // Theme switch changes the computed colours of every surface.
  try {
    new MutationObserver(squircleRefresh).observe(document.documentElement, {
      attributes: true,
      attributeFilter: ['class', 'data-theme', 'style']
    });
  } catch (e) {}

  // Hover / focus / active / checked colours must be repainted, otherwise the
  // inline SVG would freeze the rest-state colour (the old reason buttons were
  // excluded entirely). Capture phase sees the target before handlers mutate it.
  // v1.0.134: the browser applies the :hover flag in its lifecycle update, and
  // that update can land AFTER the pointer event we are handling. An apply in
  // the same frame then reads the PREVIOUS hover value: leaving a row painted
  // the highlight it was about to lose, cached it under a "hovered" key, and no
  // later event ever cleared it — every model row the pointer crossed stayed
  // lit. Re-run the chain once the frame has settled.
  function squircleSettle(node) {
    if (!node) return;
    requestAnimationFrame(function () {
      requestAnimationFrame(function () {
        squircleChain(node);
      });
    });
  }
  var stateEvents = ['pointerover', 'pointerout', 'pointerdown', 'pointerup', 'focusin', 'focusout', 'change'];
  for (var ev = 0; ev < stateEvents.length; ev++) {
    document.addEventListener(stateEvents[ev], function (e) {
      squircleChain(e.target);
      squircleSettle(e.target);
    }, true);
  }
  window.addEventListener('resize', function () {
    if (resizeTimer) clearTimeout(resizeTimer);
    resizeTimer = setTimeout(squircleRefresh, 120);
  });
  window.addEventListener('load', function () { squircleScan(document); });

  function squircleBoot() {
    squircleScan(document);
    // Late layout (fonts, images, the first transcript) gets a second pass.
    setTimeout(squircleRefresh, 250);
    setTimeout(squircleRefresh, 700);
    if (document.fonts && document.fonts.ready && document.fonts.ready.then) {
      document.fonts.ready.then(squircleRefresh);
    }
  }
  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', squircleBoot);
  } else {
    squircleBoot();
  }

  // Exposed for the review harness; not used by the app.
  window.__squircleScan = squircleScan;
  window.__squircleRefresh = squircleRefresh;
}());
