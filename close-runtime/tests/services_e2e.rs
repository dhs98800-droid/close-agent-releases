//! v3.2 end-to-end service-tree tests: six replaceable services, plugin
//! lifecycle on the real runtime, and profile/HMR reconciliation of mounted
//! service plugins.

use std::sync::{Arc, Mutex};

use close_core::provider::{MockProvider, ProviderRegistry};
use close_core::services::{FileStorageService, ServiceRuntime};
use close_core::tool::ToolRegistry;
use close_microkernel::contracts::{
    ApprovalService, McpServerStatus, McpService, SandboxService, APPROVAL_SERVICE, MCP_SERVICE,
    SANDBOX_SERVICE, STORAGE_SERVICE, TOOLS_SERVICE,
};
use close_microkernel::{Kernel, KernelConfig, PROVIDER_SERVICE};
use parking_lot::RwLock;

static ENV_LOCK: Mutex<()> = Mutex::new(());

fn set_temp_env(tag: &str) -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("config");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(&data).unwrap();
    std::env::set_var("CLOSE_CODE_HOME", &home);
    std::env::set_var("CLOSE_CODE_DATA_DIR", &data);
    let _ = tag;
    dir
}

fn write_file(path: &std::path::Path, body: &str) {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, body).unwrap();
}

#[test]
fn runtime_boots_six_replaceable_services_and_plugins() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let _dir = set_temp_env("runtime-services");
    let kernel = Kernel::new(KernelConfig::default()).unwrap();
    let plugins_dir = std::env::temp_dir().join(format!("close-plugins-empty-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&plugins_dir);
    let runtime = close_runtime::Runtime::new(kernel, plugins_dir).unwrap();
    let rt = runtime.services();
    let host = rt.host();

    let snap = rt.snapshot_json();
    let names: Vec<String> = snap["services"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["name"].as_str().unwrap_or("").to_string())
        .collect();
    for required in ["provider", "tools", "sandbox", "storage", "approval", "mcp", "plugins"] {
        assert!(names.contains(&required.to_string()), "missing service {required}: {names:?}");
    }
    for pid in [
        "service-provider",
        "service-tools",
        "service-sandbox",
        "service-storage",
        "service-approval",
        "service-mcp",
        "service-plugins",
    ] {
        let info = host.plugin_info(pid).unwrap_or_else(|| panic!("missing plugin {pid}"));
        assert_eq!(info.state, "active", "plugin {pid} not active: {info:?}");
    }
    assert!(host.service(TOOLS_SERVICE).unwrap().tool_count() >= 47);

    // --- provider replacement -------------------------------------------
    let gen_p0 = host.registry().generation_of("provider").unwrap();
    let new_providers = Arc::new(ProviderRegistry::new());
    new_providers.register(MockProvider::new("svc-provider", "m", "hi"));
    rt.install_providers(new_providers).unwrap().expect("provider change");
    let gen_p1 = host.registry().generation_of("provider").unwrap();
    assert!(gen_p1 > gen_p0);
    let psvc = host.service(PROVIDER_SERVICE).unwrap();
    assert_eq!(psvc.provider_ids(), vec!["svc-provider".to_string()]);
    assert!(psvc.has_provider("svc-provider"));

    // --- tool registry replacement (reloads the MCP dependent) ----------
    let gen_t0 = host.registry().generation_of("tools").unwrap();
    let new_tools = Arc::new(RwLock::new(ToolRegistry::new()));
    close_core::tools::register_builtins(&new_tools.read());
    new_tools.read().register(close_core::tool::FnTool::new(
        close_core::tool::ToolSpec {
            name: "svc_probe".into(),
            description: "service tree probe tool".into(),
            parameters: close_core::tool::object_schema(vec![], serde_json::json!({})),
        },
        |_| Ok("ok".into()),
    ));
    rt.install_tools(Arc::clone(&new_tools)).unwrap().expect("tools change");
    let gen_t1 = host.registry().generation_of("tools").unwrap();
    assert!(gen_t1 > gen_t0);
    assert!(host.service(TOOLS_SERVICE).unwrap().has_tool("svc_probe"));
    // The MCP plugin requires tools: it must have been deactivated and
    // reactivated against the replacement binding.
    let mcp_reloads = host
        .history()
        .iter()
        .filter(|e| e.target == "service-mcp" && e.kind == "plugin.active")
        .count();
    assert!(mcp_reloads >= 2, "service-mcp should reload when tools is replaced, history={:?}", host.history());

    // --- sandbox replacement --------------------------------------------
    struct FakeSandbox;
    impl SandboxService for FakeSandbox {
        fn mode(&self) -> String {
            "custom-tier".into()
        }
        fn workspace(&self) -> String {
            "/custom/ws".into()
        }
        fn describe(&self) -> String {
            "fake sandbox".into()
        }
        fn check_write(&self, _: &std::path::Path) -> Result<(), String> {
            Err("denied by fake sandbox".into())
        }
        fn check_read(&self, _: &std::path::Path) -> Result<(), String> {
            Ok(())
        }
        fn kernel_backend_available(&self) -> bool {
            true
        }
    }
    let gen_s0 = host.registry().generation_of("sandbox").unwrap();
    rt.install_sandbox(Arc::new(FakeSandbox)).unwrap();
    assert!(host.registry().generation_of("sandbox").unwrap() > gen_s0);
    let ssvc = host.service(SANDBOX_SERVICE).unwrap();
    assert_eq!(ssvc.mode(), "custom-tier");
    assert!(ssvc.check_write(std::path::Path::new("/x")).is_err());

    // --- storage replacement --------------------------------------------
    let gen_st0 = host.registry().generation_of("storage").unwrap();
    rt.install_storage(Arc::new(FileStorageService::in_memory())).unwrap();
    assert!(host.registry().generation_of("storage").unwrap() > gen_st0);
    let stsvc = host.service(STORAGE_SERVICE).unwrap();
    stsvc.set("probe", "1").unwrap();
    assert_eq!(stsvc.get("probe").unwrap().as_deref(), Some("1"));
    assert_eq!(stsvc.backend(), "memory");

    // --- approval replacement -------------------------------------------
    struct FakeApproval;
    impl ApprovalService for FakeApproval {
        fn pending_count(&self) -> usize {
            42
        }
        fn pending_ids(&self) -> Vec<String> {
            vec!["a1".into()]
        }
        fn resolve(&self, _: &str, _: bool) -> Result<(), String> {
            Ok(())
        }
        fn resolve_all_for_session(&self, _: &str, _: bool) -> usize {
            0
        }
        fn timeout_secs(&self, _: u32) -> u64 {
            7
        }
    }
    let gen_a0 = host.registry().generation_of("approval").unwrap();
    rt.install_approval(Arc::new(FakeApproval)).unwrap();
    assert!(host.registry().generation_of("approval").unwrap() > gen_a0);
    assert_eq!(host.service(APPROVAL_SERVICE).unwrap().pending_count(), 42);

    // --- MCP replacement -------------------------------------------------
    struct FakeMcp;
    impl McpService for FakeMcp {
        fn server_statuses(&self) -> Vec<McpServerStatus> {
            vec![McpServerStatus { name: "fake".into(), ok: true, tools: 7, error: None }]
        }
        fn tool_count(&self) -> usize {
            7
        }
        fn reload(&self) -> Vec<McpServerStatus> {
            self.server_statuses()
        }
        fn config_path(&self) -> String {
            "memory:mcp.json".into()
        }
    }
    let gen_m0 = host.registry().generation_of("mcp").unwrap();
    rt.install_mcp(Arc::new(FakeMcp)).unwrap();
    assert!(host.registry().generation_of("mcp").unwrap() > gen_m0);
    assert_eq!(host.service(MCP_SERVICE).unwrap().tool_count(), 7);
    let snap = rt.snapshot_json();
    let mcp_entry = snap["services"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["name"] == "mcp")
        .unwrap();
    assert_eq!(mcp_entry["detail"]["tool_count"], 7);
    assert_eq!(mcp_entry["detail"]["servers"][0]["name"], "fake");
    assert_eq!(mcp_entry["replace_count"], 1);
}

#[test]
fn profile_rows_disable_and_enable_service_plugins_and_hmr_reconciles() {
    let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let dir = set_temp_env("hmr-services");
    let home = dir.path().join("config");
    write_file(
        &home.join("profiles/default/profile.toml"),
        r#"[profile]
name = "default"
bundles = ["@close/base"]
"#,
    );
    let patch_path = home.join("profiles/default/close.patch.toml");
    write_file(
        &patch_path,
        r#"[[patch]]
id = "service-mcp"
name = "@close/mcp"
disabled = true
"#,
    );
    let rt = close_core::services::ensure_global();
    close_plugins::services::ensure_services(rt);
    let host = rt.host();
    assert_eq!(
        host.plugin_info("service-provider").map(|p| p.state),
        Some("active".to_string())
    );
    assert!(
        host.plugin_info("service-mcp").is_none(),
        "profile row disabled service-mcp; it must not be mounted"
    );
    assert!(host.service(MCP_SERVICE).is_none());

    // HMR reload: enable service-mcp via patch -> plugin mounts.
    write_file(
        &patch_path,
        r#"[[patch]]
id = "service-mcp"
name = "@close/mcp"
disabled = false
"#,
    );
    let ev = close_core::profile::global_hmr().reload_now().unwrap();
    assert!(ev.ok);
    let info = host.plugin_info("service-mcp").expect("service-mcp mounted after reload");
    assert_eq!(info.state, "active");
    assert!(host.service(MCP_SERVICE).is_some());

    // Disable provider through the patch -> plugin unmounts, service gone.
    write_file(
        &patch_path,
        r#"[[patch]]
id = "service-provider"
name = "@close/provider"
disabled = true
"#,
    );
    let ev = close_core::profile::global_hmr().reload_now().unwrap();
    assert!(ev.ok);
    assert!(host.plugin_info("service-provider").is_none());
    assert!(host.service(PROVIDER_SERVICE).is_none());

    // A malformed patch fails the reload and keeps the previous composition.
    write_file(&patch_path, "[[patch]]\nid = 9\n");
    assert!(close_core::profile::global_hmr().reload_now().is_err());
    assert!(host.service(PROVIDER_SERVICE).is_none(), "failed reload must not change services");
    assert!(host.plugin_info("service-mcp").is_some(), "last good composition stays mounted");
    let _ = std::fs::remove_dir_all(&home);
}
