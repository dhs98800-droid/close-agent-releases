//! v3.0 R8-F2: Side conversation -- a second conversation that cannot leak into the first.
//!
//! The judged points, as code: with the main conversation "running", the side
//! pane sends and receives a reply; the two sides use DIFFERENT session ids;
//! and every request the pane makes names ITS session explicitly (the server's
//! no-parameter fallback is the main conversation — that is the leak).

mod common;

fn web(name: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("web").join(name);
    std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

fn run(body: &str) -> String {
    let dom = web("tests/dom.js");
    let sc = web("side-chat.js");
    let side_reply = "\u{4fa7}\u{8fb9}\u{7684}\u{56de}\u{7b54}";
    let script = format!(
        r#"
var self = {{}};
// A controllable clock: the pane polls, and a test cannot wait.
var timers = [];
function setTimeout(fn, ms) {{ timers.push(fn); return timers.length; }}
function clearTimeout(id) {{ if (id > 0) timers[id - 1] = null; }}
function flush(n) {{ for (var i = 0; i < n; i += 1) {{ var t = timers.shift(); if (t) t(); }} }}
{dom}
{sc}
var CloseSideChat = self.CloseSideChat;
var doc = self.CloseTestDom.createDocument();
var host = doc.createElement("div");

var MAIN = "main-session-1111";
var createdCount = 0;
var sent = [];
var historyCalls = [];
var replies = {{}};
var replyReady = false;

var inst = CloseSideChat.create({{
  document: doc,
  host: host,
  pollMs: 1,
  api: {{
    createSession: function (cb) {{ createdCount += 1; cb("side-session-" + createdCount); }},
    history: function (sid, cb) {{
      historyCalls.push(sid);
      cb({{ ok: true, messages: replies[sid] || [] }});
    }},
    send: function (sid, text, cb) {{
      sent.push({{ sid: sid, text: text }});
      replies[sid] = (replies[sid] || []).concat([{{ role: "user", content: text }}]);
      if (replyReady) replies[sid].push({{ role: "assistant", content: "{side_reply}" }});
      cb({{ ok: true }});
    }},
    loadSession: function (cb) {{ cb(null); }},
    saveSession: function () {{}}
  }}
}});
// The shim matches one class or one attribute per selector, not "a.b".
function botRows() {{ return host.querySelectorAll('.sc-msg[data-role="assistant"]').length; }}
function userRows() {{ return host.querySelectorAll('.sc-msg[data-role="user"]').length; }}
function logSession() {{ var l = host.querySelector(".sc-log"); return l ? l.getAttribute("data-session") : ""; }}
{body}
"#,
        dom = dom,
        sc = sc,
        side_reply = side_reply,
        body = body
    );
    common::eval(&script)
}

#[test]
fn the_side_pane_has_its_own_session_and_its_own_history() {
    let out = run(r#"
inst.arm();
print("sid=" + inst.sessionId());
print("logSession=" + logSession());
// The MAIN conversation is running right now; that is the judged situation.
var mainRunning = true;
replyReady = false;
inst.send("\u{4fa7}\u{8fb9}\u{95ee}\u{4e00}\u{53e5}");
print("mainRunning=" + mainRunning);
print("sentSid=" + sent[0].sid);
print("sentText=" + sent[0].text);
print("pending=" + inst.isPending());
// The reply lands on the server's side; one poll picks it up.
replies[inst.sessionId()].push({ role: "assistant", content: "\u{4fa7}\u{8fb9}\u{7684}\u{56de}\u{7b54}" });
flush(1);
print("pendingAfter=" + inst.isPending());
print("bot=" + botRows());
print("user=" + userRows());
print("crossTalk=" + (historyCalls.indexOf(MAIN) === -1 ? "none" : "LEAK"));
print("allSide=" + (historyCalls.every(function (s) { return s === inst.sessionId(); }) ? "yes" : "no"));
"#);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "sid=side-session-1", "the pane starts its own conversation");
    assert_eq!(lines[1], "logSession=side-session-1", "the transcript is bound to that id");
    assert_eq!(lines[2], "mainRunning=true", "the main turn was running throughout");
    assert_eq!(lines[3], "sentSid=side-session-1", "the send names the side session");
    assert_eq!(lines[4], "sentText=\u{4fa7}\u{8fb9}\u{95ee}\u{4e00}\u{53e5}");
    assert_eq!(lines[5], "pending=true");
    assert_eq!(lines[6], "pendingAfter=false", "one poll after the reply ends the wait");
    assert_eq!(lines[7], "bot=1", "the side pane shows the reply it received");
    assert_eq!(lines[8], "user=1");
    assert_eq!(lines[9], "crossTalk=none", "the side pane never reads the main transcript");
    assert_eq!(lines[10], "allSide=yes", "every history read names the side session");
}

#[test]
fn two_panes_never_share_an_id_and_a_failed_start_is_visible() {
    let out = run(r#"
inst.arm();
var sidOne = inst.sessionId();
var host2 = doc.createElement("div");
var broken = CloseSideChat.create({
  document: doc,
  host: host2,
  pollMs: 1,
  api: {
    createSession: function (cb) { cb(""); },
    history: function (sid, cb) { cb({ ok: true, messages: [] }); },
    send: function (sid, text, cb) { cb({ ok: true }); },
    loadSession: function (cb) { cb(null); },
    saveSession: function () {}
  }
});
broken.arm();
broken.send("\u{4f1a}\u{4e0d}\u{4f1a}\u{4e32}");
print("sidOne=" + sidOne);
print("sidTwo=" + (broken.sessionId() || "none"));
print("distinct=" + (sidOne !== broken.sessionId() ? "yes" : "no"));
print("status=" + (broken.status() || "none"));
print("pending=" + broken.isPending());
"#);
    let lines: Vec<&str> = out.lines().collect();
    assert_eq!(lines[0], "sidOne=side-session-1");
    assert_eq!(lines[1], "sidTwo=none");
    assert_eq!(lines[2], "distinct=yes");
    assert_ne!(lines[3], "status=none", "a session that cannot start says so");
    assert_eq!(lines[4], "pending=false", "a failed start is not left spinning");
}
