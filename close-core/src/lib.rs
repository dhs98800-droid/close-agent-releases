//! Close-Code core services layer
//!
//! Hosts: event bus, configuration, tool registry, model providers,
//! agent ReAct loop, compiler supervisor, and skill store.

/// Core version
pub const CORE_VERSION: &str = "5.3.1";

/// Test-only helpers.
#[cfg(test)]
pub(crate) mod test_support {
    /// Serialises tests that mutate PROCESS-GLOBAL state.
    ///
    /// `CLOSE_CODE_TOOLS_DIR` is read by `tools::self_evolve::tools_dir()` on
    /// every call, so two tests that point it at different temp dirs race when
    /// the harness runs them in parallel threads of the same process: the last
    /// writer wins and the other test looks for its tool in the wrong
    /// directory. That made
    /// `agent::tests::self_evolved_tool_is_callable_in_later_turn_of_same_session`
    /// fail deterministically in the full run while passing in isolation.
    ///
    /// Any test that sets that env var must hold this lock for its whole body.
    pub(crate) static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Acquire [`ENV_LOCK`], tolerating a poisoned mutex (a previous test that
    /// held it may have panicked; the env var is reset by the next holder
    /// anyway, so carrying on is safe and keeps one failure from cascading).
    ///
    /// v1.1.6 (review test-isolation): the guard now RESTORES the two isolation
    /// env vars on drop. Tests used to `remove_var(CLOSE_CODE_DATA_DIR)` at the
    /// end of their body, which cleared the value the whole run was started
    /// with — a parallel test that then read `paths::data_root()` fell back to
    /// the REAL `~/.local/share/close` and wrote there (observed: reports/,
    /// screenshots/, task_sessions.json). Restoring closes that window for the
    /// two variables this lock exists to serialise.
    pub(crate) struct EnvGuard {
        _lock: std::sync::MutexGuard<'static, ()>,
        saved: Vec<(&'static str, Option<std::ffi::OsString>)>,
    }

    impl Drop for EnvGuard {
        fn drop(&mut self) {
            for (key, value) in self.saved.drain(..) {
                match value {
                    Some(v) => std::env::set_var(key, v),
                    None => std::env::remove_var(key),
                }
            }
        }
    }

    pub(crate) fn lock_env() -> EnvGuard {
        // Lock first: reading the values before the lock would race another
        // holder that is about to swap them.
        let lock = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved = ["CLOSE_CODE_DATA_DIR", "CLOSE_CODE_TOOLS_DIR"]
            .iter()
            .map(|k| (*k, std::env::var_os(k)))
            .collect();
        EnvGuard { _lock: lock, saved }
    }
}

/// The bridge that translates close-core events into `close-app-server`
/// protocol messages (and client commands back into core commands).
pub mod app_server_bridge;
/// v3.2 (agent loop parity): durable loop event log + checkpoint seam.
pub mod loop_log;
/// v3.2 (agent loop parity): turn/step state machine + lifecycle waterfalls.
pub mod loop_state;
/// v3.2 (agent loop parity): followup / steer / inject inbox queues.
pub mod inbox;
/// v3.2 (agent loop parity): provider retry policy + request-error recovery.
pub mod llm_retry;
/// v3.2 (agent loop parity): rolling parallel tool pool + exclusive barriers.
pub mod tool_scheduler;
pub mod event;
pub mod config;
/// Layered profile / bundle / patch configuration and hot reload (HMR).
pub mod profile;
/// Service tree: replaceable provider / tools / sandbox / storage / approval
/// services and plugin lifecycle status.
pub mod services;
/// v3.0 R13-B: the OS keychain (provider keys out of config.toml).
pub mod secrets;
/// v3.2: unified credentials seam — env / keyring / file references plus the
/// durable credential records store (also re-exported as v3.1.2 parity).
pub mod credentials;
pub mod tool;
/// v3.2 guarded tool execution pipeline (allow/deny/ask + concurrency safety).
pub mod tool_pipeline;
pub mod tool_guidance;
/// v3.2 per-tool-call execution context (owner/session/workspace/nested bridge).
pub mod tool_ctx;
/// v3.2 declared deliverables (present tool).
pub mod deliverables;
/// v3.2 persistent terminal sessions (terminal_* tools).
pub mod terminal;
/// v3.2 core background-job registry (job_* tools, terminal background sends).
pub mod jobs;
/// v3.2 document kit (Office read/create/convert/render/recalculate).
pub mod document_kit;
/// v3.2 session-history query contract (session_* tools).
pub mod session_query;
pub mod provider;
pub mod agent;
/// v5.3.1: Cruise Mode - runtime-level auto-continuation guard + decision.
pub mod cruise;
/// v5.0.0: model-authored narration side notes: inline tag parser, sanitisation,
/// per-turn anti-spam guard and the unmapped-event hint.
pub mod narration;
/// v3.0.6: the per-turn dead-end ledger that makes failure change the next
/// attempt instead of repeating it (see the module docs for the papers).
pub mod strategy;
/// v1.3.4: the second-model reviewer (advisor) and its per-turn policy.
pub mod advisor;
/// v5.3.1: the user-replaceable language dictionary (schema v1). The built-in
/// language is English; a third party imports a dictionary of their own
/// language with the same schema and every key it omits falls back to English.
/// See docs/i18n.md.
pub mod i18n;
/// v1.3.4: user-authored hooks (pre/post tool, session, prompt).
pub mod hooks;
/// Ordered, budgeted lifecycle hook runtime (ordering, block, fail, rewrite).
pub mod hooks_runtime;
/// Settings-JSON and hooks-JSON compatible hook bridges.
pub mod hooks_compat;
/// External sub-agent providers (stream-json, app-server, acp, agent-sdk) and catalog.
pub mod external_agent;
/// IM and Webhook integrations.
pub mod integrations;
/// Office document creation, conversion, rendering and recalculation.
pub mod office;
/// Ecosystem tools registered on the shared surface.
pub mod ecosystem;
/// v1.3.5: self-update — verified download plus a detached swap/rollback helper.
pub mod update;
/// v1.3.4: one installable unit that can bundle skills, MCP servers and hooks.
pub mod plugin_manifest;
pub mod prompts;
/// v1.1.0 (P0-1): the per-wire system-prompt contract (prompts/*.md).
pub mod prompt_pack;
pub mod compact_policy;
/// v3.1.2: replay-aware token metering (reference token-meter parity).
pub mod token_meter;
/// v3.1.2: compaction engine, image offload and deterministic tool-result pruning.
pub mod compaction_engine;
pub mod context_budget;
/// Per-segment prompt token accounting (where the window actually went).
pub mod context_manager;
pub mod output_truncate;
pub mod verdict;
pub mod turn_outcome;
pub mod compiler;
pub mod skill;
/// v1.3.4: third-party SKILL.md packs (a directory of procedures).
pub mod skill_pack;
/// v4.1.0: automatic skill routing (smart matching + prompt injection).
pub mod skill_route;
/// v1.3.4: the cross-conversation task ledger.
pub mod task_ledger;
/// v3.0.6: the per-session loop ledger (repeated call + identical observation).
pub mod loop_guard;
/// v3.0.6: the per-task PLAN ledger — an evidenced checklist, a computed
/// progress rate, a reasoned change log, and a block re-injected per request so
/// compaction cannot drop it.
pub mod plan_ledger;
/// v3.1.2: durable schedule / goal / team DAG / workflow + ralph / webhook orchestration.
pub mod automation;
pub mod dynamic_tool;
pub mod openai_provider;
pub mod providers;
pub mod thinking;
pub mod vendors;
pub mod vendor_presets;
// v1.0.122: generic endpoint probing (replaces the removed `local` module).
pub mod net;
pub mod endpoint;
pub mod connect_test;
pub mod hardware;
pub mod process_registry;
/// v3.0 R9-H3-4: the global ceiling on tools running at once.
pub mod tool_gate;
pub mod tool_timeout;
/// v5.3.1: the LOCAL archive of oversized tool outputs. The full text stays
/// on disk under the data directory; the conversation keeps a summary and a
/// reference the agent can read back.
pub mod tool_output_archive;
/// v3.0.3 F2/F5.2: the turn wall clock — deadline → real cancellation, plus the
/// 10-minute `turn_heartbeat`. Lives outside the step loop on purpose.
pub mod turn_clock;
pub mod safety;

// v3.0.6: the deterministic table that answers for the approval gate when the
// judge model does not answer in time. It owns no state and calls no model.
pub mod fallback;
/// v1.0.126: the intercept policy (block / smart / off); smart parks the call.
pub mod intercept;
/// v1.0.126: quantified previews for the approval card (the token is gone).
pub mod confirm;
/// v1.0.126: in-place approval — the tool thread waits for the card click.
pub mod approval;
/// v5.3.1: remembered approval decisions ("always allow this command / tool").
pub mod approval_memory;
/// v5.3.1: the secret mask — credentials are hidden on screen, never sent.
pub mod secret_mask;
/// v5.3.1: a cross-session reference — a bounded, untrusted snapshot of
/// another local conversation, attached with an "@session:<id>" mention.
pub mod session_reference;
pub mod sandbox;
/// v3.2: structured audit events (approval/asked, approval/decided,
/// sandbox/mode, approval/policy, permission/preset, project/trust).
pub mod audit;
/// v3.2: process-sandbox provider seam (platform chain selection, probes,
/// wrapped argv, enforcement reporting, runner-failure/denial attribution).
/// Gated to unix/windows targets (the desktop platforms this workspace ships
/// on); the module contains the macOS runner identity names, so declaring it
/// as a whole keeps the source-neutrality gate's module rule exact while the
/// actual OS mechanisms inside stay behind cfg(target_os) branches.
#[cfg(any(unix, windows))]
pub mod sandbox_provider;
/// v5.3.1 (B-08): targets that are neither Unix nor Windows (wasm32, bare
/// unknown-unknown) get the same public sandbox_provider API as a fail-closed
/// portable stub, so shared code that references the seam compiles everywhere
/// instead of failing on an unresolved module.
#[cfg(not(any(unix, windows)))]
mod sandbox_provider_portable;
#[cfg(not(any(unix, windows)))]
pub use sandbox_provider_portable as sandbox_provider;
/// v3.2: Linux Landlock ruleset plan + in-process pre_exec application.
pub mod sandbox_landlock;
/// v3.2: Windows ACL / restricted-token runner contract + Win32 runner.
pub mod sandbox_windows;
/// v3.2: per-call sandbox policy resolution (session overrides, grants,
/// remote policy derivation).
pub mod sandbox_policy;
/// v3.2: sandbox escalation vocabulary + approval choreography.
pub mod sandbox_escalation;
/// v3.2: remote / SSH sandbox provider (strict JSON facts protocol).
pub mod sandbox_ssh;
/// v3.2: permission presets, per-session approval policy, approval audit.
pub mod permissions;
/// v3.2: project trust store + permission-preset matrix.
pub mod project_trust;
/// v3.2: one honest sandbox status snapshot for CLI, GUI and status APIs.
pub mod sandbox_status;
pub mod verify;
pub mod repair;
pub mod paths;
pub mod permission_rules;
pub mod exec_policy;
/// macOS seatbelt kernel profile generation (plain text, self-validating). v3.2:
/// the default build compiles and enables it on macOS
/// ([crate::sandbox::Policy::profile_for] / provider subprocess wrapping); other
/// platforms do not reference this module (cfg(target_os = "macos")), keeping
/// the tree compilable on all three platforms.
#[cfg(target_os = "macos")]
pub mod sandbox_seatbelt;
/// Non-macOS sibling so gate1 sees a paired platform branch; the module is
/// pure text generation and compiles everywhere, other targets simply never
/// hand out an SBPL profile (their kernel confinement is wrapped argv /
/// Landlock / ACL at command construction).
#[cfg(not(target_os = "macos"))]
pub mod sandbox_seatbelt;
pub mod history_reduction;
pub mod probe;
// v3.0.6: what THIS endpoint can actually do (tools / parallel calls / window),
// measured once and cached, plus the strategy it selects.
pub mod capability;
// v3.0.6: provider failures in three classes with the next step each one needs.
pub mod provider_error;
pub mod path_policy;
/// v1.1.4: the runtime capability contract (what this platform can do).
pub mod platform;
/// v1.1.10: the `close` PATH launcher and its install/uninstall rules
/// (docs/CLI-LAUNCH-PLAN.md §6/§7).
pub mod launcher;
pub mod runtime_locator;
pub mod journal;
pub mod session_kernel;
/// Pure-function session-list paging, sorting, search and folder grouping.
pub mod tools;
/// Bounded sub-agent scheduling: concurrency cap, queue, aggregation, isolation.
pub mod subagent_pool;
pub mod subagent_registry;
pub mod ast_scan;
pub mod repo_map;
pub mod document;
pub mod sounds;
pub mod media;
pub mod manual;
pub mod tool_docs;
/// v4.3.0: run-surface gating (GUI-only visualization tools are hidden in the CLI).
pub mod tool_surface;
/// v3.0 R6-C: the one table a tool row is rendered from, shared by GUI and CLI.
pub mod tool_text;
/// Natural-language tool retrieval (aligned with the reference implementation's
/// tool_search: find tools by capability rather than memorizing names).
pub mod tool_search;
pub mod tokenizer;
pub mod util;
pub mod categorize;
pub mod workspace;
pub mod worktree;
pub mod session_worktree;
pub mod unified_exec;
/// Durable project/session memory plus its prompt digest.
pub mod memory_store;
/// v3.1.2: memory_write/memory_search/memory_list/memory_delete tools shared by
/// every front end (GUI, CLI, TUI).
pub mod memory_tools;
/// v5.0.0: Atelier (local Super Agent paradigm) P0 deterministic kernel.
pub mod atelier;
pub mod atelier_prompts;

#[cfg(test)]
mod version_tests {
    /// BUG-19: keep the reported `CORE_VERSION` in lock-step with the crate
    /// version so the GUI's "Close Agent vX.Y.Z" can never drift from the build.
    #[test]
    fn core_version_matches_crate_version() {
        assert_eq!(
            super::CORE_VERSION,
            env!("CARGO_PKG_VERSION"),
            "CORE_VERSION must track the workspace version"
        );
    }

    /// v1.0.95 (audit BUG-10): the architecture document used to claim v1.0.7
    /// while the crates were on 1.0.94 — a reader could not tell whether the
    /// document described the code in front of them. The header is now checked.
    #[test]
    fn architecture_doc_states_the_current_version() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../docs/ARCHITECTURE.md");
        let body = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("cannot read {}: {e}", path.display()));
        let marker = "> **Version**: v";
        let line = body
            .lines()
            .find(|l| l.contains(marker))
            .unwrap_or_else(|| panic!("{} no longer states a version", path.display()));
        let stated = line
            .split(marker)
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .unwrap_or("");
        assert_eq!(
            stated,
            env!("CARGO_PKG_VERSION"),
            "docs/ARCHITECTURE.md says v{stated} but the crates are on v{}",
            env!("CARGO_PKG_VERSION")
        );
    }

    /// v1.0.71: the release version is stamped in FOUR places that ship to
    /// users — the workspace manifest, `CORE_VERSION`, the Tauri bundle config
    /// and the two self-built runtime entries. They used to be bumped by hand,
    /// which is exactly how 1.0.70 was published with a stale DMG version.
    /// This test fails the build the moment one of them lags behind.
    #[test]
    fn every_user_visible_version_source_agrees() {
        let v = env!("CARGO_PKG_VERSION");
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("close-core must live inside the workspace")
            .to_path_buf();

        let tauri = std::fs::read_to_string(root.join("close-app/tauri.conf.json"))
            .expect("close-app/tauri.conf.json must be readable");
        let needle = format!("\"version\": \"{v}\"");
        assert!(
            tauri.contains(&needle),
            "close-app/tauri.conf.json must declare {needle} so the bundle version matches CORE_VERSION"
        );

        let manifest = std::fs::read_to_string(root.join("build/runtime-manifest.toml"))
            .expect("build/runtime-manifest.toml must be readable");
        let mut hits = 0usize;
        let mut current = String::new();
        for line in manifest.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("name = ") {
                current = rest.trim_matches('"').to_string();
            }
            if let Some(rest) = line.strip_prefix("version = ") {
                if current == "close-cli" || current == "close-mcp" {
                    hits += 1;
                    assert_eq!(
                        rest.trim_matches('"'),
                        v,
                        "{current} in build/runtime-manifest.toml must be versioned with the app"
                    );
                }
            }
        }
        assert!(hits >= 2, "expected close-cli and close-mcp runtime entries, found {hits}");

        // v3.0.6: README's bump list also names build/runtime-lock/*.json, and
        // nothing checked them — so "miss one and the build goes red" was only
        // true for the four places above. Each per-target lock carries the
        // release it was resolved for plus the two self-built binaries' own
        // versions; all three must follow the release version.
        let lock_dir = root.join("build/runtime-lock");
        let mut locks = 0usize;
        for entry in std::fs::read_dir(&lock_dir).expect("build/runtime-lock must be readable") {
            let path = entry.expect("lock dir entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let body = std::fs::read_to_string(&path).expect("lock file must be readable");
            let json: serde_json::Value =
                serde_json::from_str(&body).expect("lock file must be JSON");
            locks += 1;
            assert_eq!(
                json.get("release").and_then(|r| r.as_str()),
                Some(v),
                "{}: \"release\" must be {v} so a lock cannot outlive the release it was resolved for",
                path.display()
            );
            let mut seen = 0usize;
            for res in json
                .get("resources")
                .and_then(|r| r.as_array())
                .expect("resources array")
            {
                let name = res.get("name").and_then(|n| n.as_str()).unwrap_or("");
                if name == "close-cli" || name == "close-mcp" {
                    seen += 1;
                    assert_eq!(
                        res.get("version").and_then(|x| x.as_str()),
                        Some(v),
                        "{}: {name} must be versioned with the app",
                        path.display()
                    );
                }
            }
            assert!(
                seen >= 2,
                "{}: expected close-cli and close-mcp entries, found {seen}",
                path.display()
            );
        }
        assert!(
            locks >= 7,
            "expected a lock per supported target under build/runtime-lock/, found {locks}"
        );
    }

    /// v1.0.85 — every crate that ships in the workspace must carry the same
    /// version. Five of them (`close-abi`, `close-dist`, `close-microkernel`,
    /// `close-runtime`, `tools/sfx`) silently stayed on 1.0.81 through several
    /// releases because the bump script only rewrote files that already said
    /// the previous number, and nothing checked the rest. `version.workspace =
    /// true` crates are skipped: they inherit the workspace value by
    /// definition.
    #[test]
    fn no_sibling_crate_is_left_on_an_old_version() {
        let v = env!("CARGO_PKG_VERSION");
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("close-core must live inside the workspace")
            .to_path_buf();

        let mut checked = 0usize;
        let mut stale: Vec<String> = Vec::new();
        // v1.0.94: this used to scan only the root's immediate children plus
        // `tools/sfx`, so `examples/hello_plugin` sat on 1.0.81 for thirteen
        // releases without the test noticing. Walk every nested Cargo.toml
        // under the repo root instead (skipping `target/` and `.git/`).
        fn collect(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
            let Ok(rd) = std::fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                let p = e.path();
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if !p.is_dir() || name == "target" || name == ".git" || name.starts_with('.') {
                    continue;
                }
                if p.join("Cargo.toml").is_file() {
                    out.push(p.clone());
                }
                collect(&p, out);
            }
        }
        let mut dirs: Vec<std::path::PathBuf> = Vec::new();
        // the workspace root itself
        dirs.push(root.clone());
        collect(&root, &mut dirs);
        for dir in dirs {
            let man = dir.join("Cargo.toml");
            if !man.is_file() {
                continue;
            }
            // v1.0.117 (M6): `evals/fixtures/*` are throwaway crates for the
            // eval suite, pinned at 0.1.0 on purpose. They are NOT workspace
            // members and must not be bumped with the release version.
            if man.components().any(|c| c.as_os_str() == "evals") {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&man) else { continue };
            // Only look at the [package] section's own `version = "…"` line.
            let mut in_package = false;
            let mut found = None;
            for line in text.lines() {
                let t = line.trim();
                if t.starts_with('[') {
                    in_package = t == "[package]";
                    continue;
                }
                if in_package && t.starts_with("version") {
                    found = Some(t.to_string());
                    break;
                }
            }
            let Some(line) = found else { continue };
            if line.contains("workspace = true") {
                continue;
            }
            checked += 1;
            if !line.contains(&format!("\"{v}\"")) {
                stale.push(format!("{}: {line}", man.display()));
            }
        }
        assert!(checked >= 8, "expected to inspect the workspace crates, saw {checked}");
        assert!(
            stale.is_empty(),
            "these crate manifests disagree with the release version {v}:\n  {}",
            stale.join("\n  ")
        );
    }

    /// v1.0.71: the changelog series must have no holes. 1.0.67 was skipped
    /// entirely, so a reader walking the history found nothing between 66 and
    /// 68 and could not tell whether the release had been withdrawn.
    ///
    /// v1.1.11: the historical series moved into `archive/changelog/` (the repo
    /// root held 135 release docs). The invariant is unchanged — it now scans
    /// both places, so a file left behind in one and edited in the other is a
    /// duplicate, and a file deleted from both is still a hole.
    #[test]
    fn changelog_series_has_no_silent_gaps() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("workspace root");

        // v3.0.6: read what git TRACKS, not what this disk happens to hold.
        //
        // The old version scanned the filesystem. Since v1.1.11 the 1.0.x series
        // lives in `archive/changelog/`, and `archive/` is in .gitignore — so on
        // a clean checkout there is no series at all and the scan panicked ("at
        // least one changelog must exist"), while a machine that happened to keep
        // 80 untracked files in `archive/` passed. The verdict was a property of
        // the MACHINE, not of the repository: the green in the main working tree
        // was an artifact, and every linked worktree was red for no code reason.
        //
        // Tracking-derived input makes both environments agree. When the series
        // is not tracked at all (the documented layout), there is nothing here to
        // have a hole — the test says so instead of asserting about absent data.
        let tracked: Option<Vec<String>> = std::process::Command::new("git")
            .arg("-C")
            .arg(root)
            .args(["ls-files", "-z"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .split('\0')
                    .filter(|p| !p.is_empty())
                    .map(|p| p.to_string())
                    .collect()
            });

        let number_of = |path: &str| -> Option<u32> {
            let name = path.rsplit('/').next()?;
            let rest = name.strip_prefix("CHANGELOG-1.0.")?;
            rest.strip_suffix(".md")?.parse::<u32>().ok()
        };

        let (at_root, archived, from_git) = match tracked {
            Some(paths) => {
                let mut root_set = Vec::new();
                let mut arch_set = Vec::new();
                for p in &paths {
                    let Some(n) = number_of(p) else { continue };
                    if p.contains('/') {
                        arch_set.push(n);
                    } else {
                        root_set.push(n);
                    }
                }
                (root_set, arch_set, true)
            }
            None => {
                // No git (a source package): fall back to the filesystem, the
                // only source there is. Same rules below either way.
                let scan = |dir: &std::path::Path| -> Vec<u32> {
                    let Ok(entries) = std::fs::read_dir(dir) else {
                        return Vec::new();
                    };
                    entries
                        .flatten()
                        .filter_map(|e| number_of(&e.file_name().to_string_lossy()))
                        .collect()
                };
                (
                    scan(root),
                    scan(&root.join("archive").join("changelog")),
                    false,
                )
            }
        };

        let mut both = at_root.clone();
        both.retain(|n| archived.contains(n));
        both.sort_unstable();
        both.dedup();
        assert!(
            both.is_empty(),
            "these changelogs exist in BOTH the root and archive/changelog/ — \
             one copy would silently hide a hole: {both:?}"
        );

        let mut have = at_root;
        have.extend(archived);
        have.sort_unstable();

        let Some(max) = have.last().copied() else {
            // Not in this checkout (or not in git at all). Nothing to be
            // contiguous; printing the reason keeps the silence explainable.
            println!(
                "changelog series: no CHANGELOG-1.0.*.md in {} (tracked input: {}); \
                 the historical series lives outside version control, so there is no series here to check",
                root.display(),
                if from_git { "git ls-files" } else { "filesystem" }
            );
            return;
        };
        for n in 66..=max {
            assert!(
                have.contains(&n),
                "CHANGELOG-1.0.{n}.md is missing: the series 1.0.66..1.0.{max} must be contiguous"
            );
        }
    }
}
