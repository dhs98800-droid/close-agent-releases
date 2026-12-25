// v4.2.2: cross-platform file drag-and-drop helpers.
//
// Desktop (Tauri) drops arrive as native paths from the Rust shell on every OS
// (Windows WebView2, macOS WKWebView, Linux WebKitGTK) and are imported through
// the `import_dropped_paths` command (files and folders, Unicode/Windows paths).
// A plain browser has no native bridge, so the same drop handler falls back to
// HTML5 dataTransfer (including folder expansion via webkitGetAsEntry where the
// browser provides it). Pure helpers are exported for tests.
(function (root, factory) {
  if (typeof module === "object" && module.exports) {
    module.exports = factory();
  } else {
    root.CloseDrop = factory();
  }
})(typeof self !== "undefined" ? self : this, function () {
  "use strict";

  function normalizePaths(input) {
    var list = input;
    if (list && !Array.isArray(list) && Array.isArray(list.paths)) list = list.paths;
    if (!Array.isArray(list)) return [];
    var out = [];
    var seen = {};
    for (var i = 0; i < list.length; i += 1) {
      var p = list[i];
      if (typeof p !== "string") continue;
      if (p.indexOf("\u0000") !== -1) continue;
      if (p.length >= 2) {
        var q = p.charAt(0);
        if ((q === '"' || q === "'") && p.charAt(p.length - 1) === q) p = p.slice(1, -1);
      }
      if (!p) continue;
      if (Object.prototype.hasOwnProperty.call(seen, p)) continue;
      seen[p] = true;
      out.push(p);
    }
    return out;
  }

  function basename(path) {
    if (typeof path !== "string") return "";
    var trimmed = path.replace(/[\\/]+$/, "");
    if (!trimmed) return path;
    var idx = Math.max(trimmed.lastIndexOf("/"), trimmed.lastIndexOf("\\"));
    return idx >= 0 ? trimmed.slice(idx + 1) : trimmed;
  }

  function isWindowsAbsolute(path) {
    if (typeof path !== "string") return false;
    if (path.indexOf("\\\\") === 0 || path.indexOf("//") === 0) return true;
    return /^[A-Za-z]:[\\/]/.test(path);
  }

  function importResult(result) {
    var files = [];
    var errors = [];
    if (typeof result === "string") {
      errors.push(result);
      return { files: files, errors: errors };
    }
    if (!result || typeof result !== "object") return { files: files, errors: errors };
    var rawFiles = Array.isArray(result.files) ? result.files : [];
    for (var i = 0; i < rawFiles.length; i += 1) {
      var f = rawFiles[i];
      if (!f || typeof f !== "object" || typeof f.path !== "string" || !f.path) continue;
      files.push({
        path: f.path,
        name: typeof f.name === "string" && f.name ? f.name : basename(f.path),
        mime: typeof f.mime === "string" && f.mime ? f.mime : "application/octet-stream",
        size: typeof f.size === "number" && isFinite(f.size) && f.size >= 0 ? f.size : 0,
      });
    }
    var rawErrors = Array.isArray(result.errors) ? result.errors : [];
    for (var j = 0; j < rawErrors.length; j += 1) {
      if (rawErrors[j] != null && String(rawErrors[j])) errors.push(String(rawErrors[j]));
    }
    if (typeof result.error === "string" && result.error) errors.push(result.error);
    return { files: files, errors: errors };
  }

  function attachmentFromImported(meta) {
    var mime = (meta && meta.mime) || "application/octet-stream";
    return {
      name: (meta && meta.name) || basename(meta && meta.path) || "upload.bin",
      type: mime,
      size: (meta && meta.size) || 0,
      __preuploaded: true,
      path: meta && meta.path,
      mime: mime,
    };
  }

  function collectDroppedFiles(dataTransfer, maxFiles) {
    var limit = maxFiles || 200;
    if (!dataTransfer) return Promise.resolve([]);
    var items = dataTransfer.items;
    var entries = [];
    if (items && items.length) {
      for (var i = 0; i < items.length; i += 1) {
        var item = items[i];
        if (item && item.kind === "file" && typeof item.webkitGetAsEntry === "function") {
          var entry = null;
          try { entry = item.webkitGetAsEntry(); } catch (e) { entry = null; }
          if (entry) entries.push(entry);
        }
      }
    }
    if (!entries.length) {
      var files = [];
      if (dataTransfer.files) {
        for (var j = 0; j < dataTransfer.files.length && files.length < limit; j += 1) files.push(dataTransfer.files[j]);
      }
      return Promise.resolve(files);
    }
    var out = [];
    function addEntryFile(entry) {
      if (out.length >= limit) return Promise.resolve();
      return new Promise(function (resolve) {
        entry.file(function (file) {
          if (out.length < limit) out.push(file);
          resolve();
        }, function () { resolve(); });
      });
    }
    function readEntries(reader) {
      return new Promise(function (resolve) {
        var all = [];
        function step() {
          reader.readEntries(function (batch) {
            if (!batch || !batch.length) { resolve(all); return; }
            for (var k = 0; k < batch.length; k += 1) all.push(batch[k]);
            step();
          }, function () { resolve(all); });
        }
        step();
      });
    }
    function walk(entry) {
      if (!entry || out.length >= limit) return Promise.resolve();
      if (entry.isFile) return addEntryFile(entry);
      if (entry.isDirectory) {
        return readEntries(entry.createReader()).then(function (children) {
          var chain = Promise.resolve();
          children.forEach(function (child) {
            chain = chain.then(function () { return walk(child); });
          });
          return chain;
        });
      }
      return Promise.resolve();
    }
    var chain = Promise.resolve();
    entries.forEach(function (entry) {
      chain = chain.then(function () { return walk(entry); });
    });
    return chain.then(function () { return out; });
  }

  return {
    normalizePaths: normalizePaths,
    basename: basename,
    isWindowsAbsolute: isWindowsAbsolute,
    importResult: importResult,
    attachmentFromImported: attachmentFromImported,
    collectDroppedFiles: collectDroppedFiles,
  };
});

// Desktop integration. The Rust shell evaluates `window.__closeNativeDrag(phase,
// paths)` for native Tauri drag-drop events on every platform; the HTML5
// listeners stay as the browser fallback. `__CLOSE_NATIVE_DND__` is set by the
// shell's initialization script so the DOM drop listener yields to the native
// event instead of importing the same drop twice.
(function (root) {
  if (!root || typeof document === "undefined") return;
  if (!root.CloseDrop) return;

  function addImportedAttachment(meta) {
    if (typeof pendingAttachments === "undefined" || !Array.isArray(pendingAttachments)) return;
    pendingAttachments.push(root.CloseDrop.attachmentFromImported(meta));
  }

  function importDroppedPaths(paths) {
    var list = root.CloseDrop.normalizePaths(paths);
    if (!list.length) return Promise.resolve({ files: [], errors: [] });
    var tauri = root.__TAURI__;
    if (!tauri || !tauri.core || typeof tauri.core.invoke !== "function") {
      if (typeof showError === "function" && typeof t === "function") {
        showError(t("upload.fail", { err: "native drag-and-drop is unavailable" }));
      }
      return Promise.resolve({ files: [], errors: ["native drag-and-drop is unavailable"] });
    }
    var session = (typeof currentSessionId !== "undefined" && currentSessionId) ? String(currentSessionId) : "";
    return tauri.core.invoke("import_dropped_paths", { paths: list, sessionId: session }).then(function (res) {
      var out = root.CloseDrop.importResult(res);
      if (out.files.length) {
        out.files.forEach(function (f) { addImportedAttachment(f); });
        if (typeof renderAttachmentChips === "function") renderAttachmentChips();
      }
      if (typeof showError === "function" && typeof t === "function") {
        out.errors.forEach(function (msg) { showError(t("upload.fail", { err: msg })); });
        if (!out.files.length && !out.errors.length) {
          showError(t("upload.fail", { err: "no files found in the dropped item" }));
        }
      }
      return out;
    }).catch(function (err) {
      var msg = (err && err.message) ? err.message : String(err);
      if (typeof showError === "function" && typeof t === "function") {
        showError(t("upload.fail", { err: msg }));
      }
      return { files: [], errors: [msg] };
    });
  }

  function applyDropActive(active) {
    if (typeof setDropActive === "function") setDropActive(!!active);
  }

  root.CloseDrop.importDroppedPaths = importDroppedPaths;
  root.CloseDrop.collectDroppedFiles = root.CloseDrop.collectDroppedFiles;
  if (!root.__closeNativeDrag) {
    root.__closeNativeDrag = function (phase, paths) {
      if (phase === "leave") { applyDropActive(false); return; }
      if (phase === "enter" || phase === "over") { applyDropActive(true); return; }
      if (phase === "drop") { applyDropActive(false); importDroppedPaths(paths); }
    };
  }
})(typeof window !== "undefined" ? window : null);
