// Close Agent — real-browser acceptance harness (v1.0.107).
//
// Node.js is not installed on this machine, so the shipped
// `close-gui/web/tests/*.js` runners cannot execute here. This harness gives
// the *same* WebKit engine the desktop app uses (WKWebView) and drives the real
// page: it loads the live server, waits for the shell to boot, runs a JSON list
// of JS steps (async allowed), and writes a PNG snapshot after each step.
//
// Usage:
//   wkcheck --url "http://127.0.0.1:PORT/#token=TOKEN" \
//           --steps /tmp/steps.json --shots /tmp/shots --out /tmp/report.json \
//           [--width 1440] [--height 900]
//
// steps.json: [{"name":"open-panel","js":"await CloseWorkspace.open()","wait":600,"shot":"01"}]

import Cocoa
import WebKit

struct Step: Decodable {
    let name: String
    let js: String
    let wait: Int?
    let shot: String?
}

func fail(_ msg: String) -> Never {
    FileHandle.standardError.write((msg + "\n").data(using: .utf8)!)
    exit(2)
}

// ---------------------------------------------------------------- arguments
var urlString = "http://127.0.0.1:8787/"
var stepsPath = ""
var shotsDir = "/tmp/wkshots"
var outPath = "/tmp/wkreport.json"
var winW = 1440.0
var winH = 900.0

var args = Array(CommandLine.arguments.dropFirst())
while let flag = args.first {
    args.removeFirst()
    func value() -> String {
        guard let v = args.first else { fail("missing value for \(flag)") }
        args.removeFirst()
        return v
    }
    switch flag {
    case "--url": urlString = value()
    case "--steps": stepsPath = value()
    case "--shots": shotsDir = value()
    case "--out": outPath = value()
    case "--width": winW = Double(value()) ?? winW
    case "--height": winH = Double(value()) ?? winH
    default: fail("unknown flag \(flag)")
    }
}
if stepsPath.isEmpty { fail("--steps is required") }
try? FileManager.default.createDirectory(atPath: shotsDir, withIntermediateDirectories: true)

guard let stepsData = FileManager.default.contents(atPath: stepsPath),
      let steps = try? JSONDecoder().decode([Step].self, from: stepsData) else {
    fail("cannot read steps file \(stepsPath)")
}

// ---------------------------------------------------------------- app setup
let app = NSApplication.shared
app.setActivationPolicy(.accessory)

let window = NSWindow(
    contentRect: NSRect(x: 0, y: 0, width: winW, height: winH),
    styleMask: [.titled, .closable, .resizable],
    backing: .buffered,
    defer: false
)
window.title = "Close Agent acceptance"

let config = WKWebViewConfiguration()
config.preferences.setValue(true, forKey: "developerExtrasEnabled")
// Capture every console message + uncaught error into window.__logs so a silent
// JS failure is visible in the report instead of being swallowed.
let logScript = """
(function () {
  window.__logs = [];
  function push(level, args) {
    try {
      var parts = [];
      for (var i = 0; i < args.length; i++) {
        var a = args[i];
        parts.push(typeof a === 'object' ? JSON.stringify(a) : String(a));
      }
      window.__logs.push({ level: level, text: parts.join(' ') });
      if (window.__logs.length > 400) window.__logs.shift();
    } catch (e) {}
  }
  ['log', 'warn', 'error'].forEach(function (lvl) {
    var orig = console[lvl];
    console[lvl] = function () { push(lvl, arguments); return orig.apply(console, arguments); };
  });
  window.addEventListener('error', function (e) { push('uncaught', [e.message]); });
  window.addEventListener('unhandledrejection', function (e) { push('rejection', [String(e.reason)]); });
})();
"""
config.userContentController.addUserScript(
    WKUserScript(source: logScript, injectionTime: .atDocumentStart, forMainFrameOnly: true)
)

let webView = WKWebView(frame: NSRect(x: 0, y: 0, width: winW, height: winH), configuration: config)
window.contentView = webView
window.makeKeyAndOrderFront(nil)

var loadDone = false
final class Nav: NSObject, WKNavigationDelegate {
    var onFinish: (() -> Void)?
    func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) { onFinish?() }
    func webView(_ w: WKWebView, didFail n: WKNavigation!, withError e: Error) {
        FileHandle.standardError.write("nav failed: \(e)\n".data(using: .utf8)!)
    }
}
let nav = Nav()
webView.navigationDelegate = nav
nav.onFinish = { loadDone = true }
guard let url = URL(string: urlString) else { fail("bad url") }
webView.load(URLRequest(url: url))

// ---------------------------------------------------------------- driving
var report: [[String: Any]] = []
var finalLogs: [Any] = []

func evalAsync(_ js: String, _ done: @escaping (Any?, String?) -> Void) {
    webView.callAsyncJavaScript(js, arguments: [:], in: nil, in: .page) { result in
        switch result {
        case .success(let value):
            done(value, nil)
        case .failure(let error):
            done(nil, "\(error)")
        }
    }
}

func snapshot(_ name: String, _ done: @escaping () -> Void) {
    let cfg = WKSnapshotConfiguration()
    cfg.rect = webView.bounds
    webView.takeSnapshot(with: cfg) { image, error in
        if let image = image, let tiff = image.tiffRepresentation,
           let rep = NSBitmapImageRep(data: tiff),
           let png = rep.representation(using: .png, properties: [:]) {
            let path = (shotsDir as NSString).appendingPathComponent("\(name).png")
            try? png.write(to: URL(fileURLWithPath: path))
        } else if let error = error {
            FileHandle.standardError.write("snapshot \(name) failed: \(error)\n".data(using: .utf8)!)
        }
        done()
    }
}

func runStep(_ index: Int) {
    if index >= steps.count {
        // Collect the console log for the report, then write everything out.
        webView.evaluateJavaScript("JSON.stringify(window.__logs || [])") { value, _ in
            if let s = value as? String, let d = s.data(using: .utf8),
               let arr = try? JSONSerialization.jsonObject(with: d) as? [Any] {
                finalLogs = arr
            }
            let payload: [String: Any] = ["steps": report, "logs": finalLogs]
            if let data = try? JSONSerialization.data(withJSONObject: payload, options: [.prettyPrinted]) {
                try? data.write(to: URL(fileURLWithPath: outPath))
            }
            print("REPORT \(outPath)")
            // Print the log tail so the caller sees errors without opening the file.
            for entry in finalLogs.suffix(12) {
                FileHandle.standardError.write("LOG \(entry)\n".data(using: .utf8)!)
            }
            exit(0)
        }
        return
    }
    let step = steps[index]
    evalAsync(step.js) { value, error in
        var row: [String: Any] = ["name": step.name, "js": step.js]
        if let error = error { row["error"] = error }
        if let value = value { row["result"] = value }
        else { row["result"] = NSNull() }
        report.append(row)
        let wait = step.wait ?? 200
        DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(max(0, step.wait == nil ? 200 : wait))) {
            if let shot = step.shot {
                snapshot(shot) { runStep(index + 1) }
            } else {
                runStep(index + 1)
            }
        }
    }
}

// Wait for the shell to boot (window.__wsBooted / DOMContentLoaded completion).
var waited = 0
func boot() {
    if loadDone {
        webView.evaluateJavaScript("document.readyState") { value, _ in
            if let state = value as? String, state == "complete" {
                // Give app.js + workspace.js their init turn.
                DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(700)) { runStep(0) }
                return
            }
            nextBoot()
        }
        return
    }
    nextBoot()
}
func nextBoot() {
    waited += 100
    if waited > 25000 { fail("page never finished loading") }
    DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(100)) { boot() }
}

DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(300)) { boot() }
app.run()
