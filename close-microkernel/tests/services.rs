//! Integration tests for the Cordis-style service composition layer:
//! registration, replacement, reversible effects, typed events, plugin
//! dependency order, failure rollback and status snapshots.

use close_microkernel::contracts::{McpServerStatus, McpService, PROVIDER_SERVICE, ProviderService};
use close_microkernel::*;
use parking_lot::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

trait Greeter: Send + Sync {
    fn greet(&self) -> String;
}
static GREETER: ServiceKey<dyn Greeter> = ServiceKey::new("greeter");
static COUNTER: ServiceKey<u32> = ServiceKey::new("counter");

struct StaticGreeter(&'static str);
impl Greeter for StaticGreeter {
    fn greet(&self) -> String {
        self.0.to_string()
    }
}

struct RecordingProvider;
impl ProviderService for RecordingProvider {
    fn provider_ids(&self) -> Vec<String> {
        vec!["mock".into()]
    }
    fn has_provider(&self, id: &str) -> bool {
        id == "mock"
    }
    fn provider_count(&self) -> usize {
        1
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Ping(u32);
static PING: EventKey<Ping> = EventKey::new("test/ping");

#[test]
fn provider_service_trait_object_is_replaceable_and_readable() {
    let host = ServiceHost::new();
    host.put_service(
        PROVIDER_SERVICE,
        Arc::new(RecordingProvider) as Arc<dyn ProviderService>,
        "test",
    )
    .unwrap();
    let svc = host.service(PROVIDER_SERVICE).expect("provider service");
    assert!(svc.has_provider("mock"));
    assert_eq!(svc.provider_count(), 1);

    struct Empty;
    impl ProviderService for Empty {
        fn provider_ids(&self) -> Vec<String> {
            vec![]
        }
        fn has_provider(&self, _: &str) -> bool {
            false
        }
        fn provider_count(&self) -> usize {
            0
        }
    }
    let change = host
        .put_service(
            PROVIDER_SERVICE,
            Arc::new(Empty) as Arc<dyn ProviderService>,
            "replacement",
        )
        .unwrap();
    assert!(change.replaced);
    assert_eq!(host.service(PROVIDER_SERVICE).unwrap().provider_count(), 0);
    let snap = host.snapshot();
    assert_eq!(snap.services.len(), 1);
    assert_eq!(snap.services[0].provider, "replacement");
    assert_eq!(snap.services[0].replace_count, 1);
}

#[test]
fn plugin_dependency_order_and_pending_activation() {
    let host = ServiceHost::new();
    let order = Arc::new(Mutex::new(Vec::<String>::new()));

    let consumer = PluginDefinition::new(
        PluginSpec::new("consumer", "consumer").with_requires(["greeter"]).with_provides(["consumer-ready"]),
        {
            let order = Arc::clone(&order);
            move |ctx| {
                order.lock().push(format!("consumer:{}", ctx.get(GREETER).unwrap().greet()));
                ctx.provide(COUNTER, Arc::new(1u32)).map(|_| ()).map_err(|e| e.to_string())
            }
        },
    );
    let provider = PluginDefinition::new(
        PluginSpec::new("provider", "provider").with_provides(["greeter"]),
        {
            let order = Arc::clone(&order);
            move |ctx| {
                order.lock().push("provider".into());
                ctx.provide(GREETER, Arc::new(StaticGreeter("hello")) as Arc<dyn Greeter>)
                    .map(|_| ())
                    .map_err(|e| e.to_string())
            }
        },
    );

    // Deliberately pass the consumer FIRST; mount_all topologically reorders.
    let report = host.mount_all(vec![consumer, provider]).unwrap();
    assert_eq!(report.mounted, vec!["provider", "consumer"]);
    assert_eq!(*order.lock(), vec!["provider", "consumer:hello"]);
    assert_eq!(*host.service(COUNTER).unwrap(), 1);
    let snap = host.snapshot();
    assert_eq!(snap.mount_order, vec!["provider", "consumer"]);
    assert!(snap.plugins.iter().all(|p| p.state == "active"));
    let consumer_info = snap.plugins.iter().find(|p| p.id == "consumer").unwrap();
    assert_eq!(consumer_info.active_services, vec!["counter"]);

    // Mounting a lone plugin whose requirement is missing keeps it Pending and
    // it activates when the service appears later.
    static LATE: ServiceKey<String> = ServiceKey::new("late");
    let waiter_runs = Arc::new(AtomicUsize::new(0));
    let waiter_runs2 = Arc::clone(&waiter_runs);
    let waiter = PluginDefinition::new(
        PluginSpec::new("waiter", "waiter").with_requires(["late"]),
        move |ctx| {
            assert!(ctx.has_service("late"));
            waiter_runs2.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    let info = host.mount(waiter).unwrap();
    assert_eq!(info.state, "pending");
    assert_eq!(waiter_runs.load(Ordering::SeqCst), 0);
    // Typed events deliver payloads to listeners.
    host.events()
        .on_emit(PING, Some("test"), |p| {
            assert_eq!(p.0, 7);
        })
        .unwrap();
    host.events().emit(PING, &Ping(7)).unwrap();
    // Provide the missing service externally -> waiter activates.
    host.put_service(LATE, Arc::new("go".to_string()), "ext").unwrap();
    assert_eq!(host.plugin_info("waiter").unwrap().state, "active");
    assert_eq!(waiter_runs.load(Ordering::SeqCst), 1);
    // Replacing the service reloads every active consumer.
    host.put_service(LATE, Arc::new("go2".to_string()), "ext2").unwrap();
    assert_eq!(host.plugin_info("waiter").unwrap().state, "active");
    assert_eq!(waiter_runs.load(Ordering::SeqCst), 2);
    // Replacing greeter reloads the consumer mounted by mount_all.
    let before: Vec<String> = order.lock().clone();
    host.put_service(GREETER, Arc::new(StaticGreeter("hey")) as Arc<dyn Greeter>, "ext3")
        .unwrap();
    let after: Vec<String> = order.lock().clone();
    assert!(after.len() > before.len(), "consumer must reload when greeter is replaced");
    assert_eq!(after.last().unwrap(), "consumer:hey");
}

#[test]
fn effects_run_lifo_and_listeners_unsubscribe_on_unload() {
    let host = ServiceHost::new();
    let log = Arc::new(Mutex::new(Vec::<&'static str>::new()));
    let received = Arc::new(AtomicUsize::new(0));
    let log2 = Arc::clone(&log);
    let received2 = Arc::clone(&received);
    let plugin = PluginDefinition::new(PluginSpec::new("fx", "fx"), move |ctx| {
        let l = Arc::clone(&log2);
        ctx.effect("first", Box::new(move || l.lock().push("first"))).unwrap();
        let l = Arc::clone(&log2);
        ctx.effect("second", Box::new(move || l.lock().push("second"))).unwrap();
        let r = Arc::clone(&received2);
        ctx.on_emit(PING, move |_| {
            r.fetch_add(1, Ordering::SeqCst);
        })
        .map_err(|e| e.to_string())?;
        Ok(())
    });
    host.mount(plugin).unwrap();
    let effects = host.snapshot().plugins[0].effects.clone();
    assert!(effects.contains(&"first".to_string()), "effects: {effects:?}");
    assert!(effects.contains(&"second".to_string()), "effects: {effects:?}");
    assert!(effects.iter().any(|e| e.starts_with("on(test/ping")), "listener effect visible: {effects:?}");
    host.events().emit(PING, &Ping(1)).unwrap();
    assert_eq!(received.load(Ordering::SeqCst), 1);
    assert_eq!(host.events().listener_count("test/ping"), 1);

    let report = host.unmount("fx").unwrap();
    assert_eq!(report.unmounted, vec!["fx"]);
    assert_eq!(*log.lock(), vec!["second", "first"]);
    assert_eq!(host.events().listener_count("test/ping"), 0);
    host.events().emit(PING, &Ping(2)).unwrap();
    assert_eq!(received.load(Ordering::SeqCst), 1, "listener must be removed on unload");
}

#[test]
fn failure_rolls_back_effects_services_and_mount_all_rolls_back_prior_plugins() {
    let host = ServiceHost::new();
    let rolled_back = Arc::new(AtomicUsize::new(0));
    let rb = Arc::clone(&rolled_back);
    let bad = PluginDefinition::new(
        PluginSpec::new("bad", "bad").with_provides(["greeter"]),
        move |ctx| {
            ctx.provide(GREETER, Arc::new(StaticGreeter("partial")) as Arc<dyn Greeter>)
                .map_err(|e| e.to_string())?;
            let rb = Arc::clone(&rb);
            ctx.effect("cleanup", Box::new(move || {
                rb.fetch_add(1, Ordering::SeqCst);
            }))
            .map_err(|e| e.to_string())?;
            Err("setup boom".to_string())
        },
    );
    let err = host.mount(bad).unwrap_err();
    assert!(matches!(err, ServiceError::PluginFailed(_, _)), "{err}");
    assert!(!host.registry().contains("greeter"), "service provided before failure must be withdrawn");
    assert_eq!(rolled_back.load(Ordering::SeqCst), 1);
    let info = host.plugin_info("bad").unwrap();
    assert_eq!(info.state, "failed");
    assert_eq!(info.error.as_deref(), Some("setup boom"));

    // A failed plugin does not provide its service; reload retries.
    let host2 = ServiceHost::new();
    let ok_plugin = PluginDefinition::new(
        PluginSpec::new("good", "good").with_provides(["counter"]),
        |ctx| {
            ctx.provide(COUNTER, Arc::new(5u32)).map(|_| ()).map_err(|e| e.to_string())
        },
    );
    let bad2 = PluginDefinition::new(PluginSpec::new("bad2", "bad2"), |_| Err("nope".into()));
    let err = host2.mount_all(vec![ok_plugin, bad2]).unwrap_err();
    assert!(matches!(err, ServiceError::PluginFailed(_, _)));
    assert!(!host2.registry().contains("counter"), "mount_all must roll back earlier plugins");
    assert_eq!(host2.plugin_ids(), vec!["bad2"], "earlier plugins are removed; the failed one stays recorded");
    assert_eq!(host2.plugin_info("bad2").unwrap().state, "failed");
}

#[test]
fn unmount_deactivates_dependents_to_pending_and_remount_resumes_them() {
    let host = ServiceHost::new();
    let consumer_starts = Arc::new(AtomicUsize::new(0));
    let starts = Arc::clone(&consumer_starts);
    let consumer = PluginDefinition::new(
        PluginSpec::new("consumer", "consumer").with_requires(["greeter"]),
        move |ctx| {
            assert!(ctx.has_service("greeter"));
            starts.fetch_add(1, Ordering::SeqCst);
            Ok(())
        },
    );
    let provider = PluginDefinition::new(
        PluginSpec::new("provider", "provider").with_provides(["greeter"]),
        |ctx| {
            ctx.provide(GREETER, Arc::new(StaticGreeter("hi")) as Arc<dyn Greeter>)
                .map(|_| ())
                .map_err(|e| e.to_string())
        },
    );
    host.mount_all(vec![provider.clone(), consumer]).unwrap();
    assert_eq!(host.plugin_info("consumer").unwrap().state, "active");
    assert_eq!(consumer_starts.load(Ordering::SeqCst), 1);

    let report = host.unmount("provider").unwrap();
    assert_eq!(report.unmounted, vec!["consumer", "provider"]);
    assert!(!host.registry().contains("greeter"));
    assert!(host.plugin_info("provider").is_none());
    assert_eq!(host.plugin_info("consumer").unwrap().state, "pending");

    host.mount(provider).unwrap();
    assert_eq!(host.plugin_info("consumer").unwrap().state, "active");
    assert_eq!(consumer_starts.load(Ordering::SeqCst), 2);
}

#[test]
fn dependency_cycle_is_rejected_before_anything_mounts() {
    let host = ServiceHost::new();
    let a = PluginDefinition::new(
        PluginSpec::new("a", "a").with_requires(["y"]).with_provides(["x"]),
        |_| Ok(()),
    );
    let b = PluginDefinition::new(
        PluginSpec::new("b", "b").with_requires(["x"]).with_provides(["y"]),
        |_| Ok(()),
    );
    let err = host.mount_all(vec![a, b]).unwrap_err();
    assert!(matches!(err, ServiceError::DependencyCycle(_)), "{err}");
    assert!(host.plugin_ids().is_empty());
    assert!(host.registry().is_empty());
}

#[test]
fn typed_events_report_service_registration_and_plugin_transitions() {
    let host = ServiceHost::new();
    let transitions = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let t = Arc::clone(&transitions);
    host.events()
        .on_emit(PLUGIN_STATE_EVENT, Some("test"), move |ev| {
            t.lock().push((ev.plugin_id.clone(), ev.state.clone()));
        })
        .unwrap();
    let services = Arc::new(Mutex::new(Vec::<String>::new()));
    let s = Arc::clone(&services);
    host.events()
        .on_emit(SERVICE_REGISTERED_EVENT, Some("test"), move |ev| {
            s.lock().push(format!("{}@{}", ev.name, ev.provider));
        })
        .unwrap();
    let plugin = PluginDefinition::new(
        PluginSpec::new("p", "p").with_provides(["counter"]),
        |ctx| {
            ctx.provide(COUNTER, Arc::new(3u32)).map(|_| ()).map_err(|e| e.to_string())
        },
    );
    host.mount(plugin).unwrap();
    let list = transitions.lock().clone();
    assert!(list.contains(&("p".into(), "pending".into())), "{list:?}");
    assert!(list.contains(&("p".into(), "loading".into())), "{list:?}");
    assert!(list.contains(&("p".into(), "active".into())), "{list:?}");
    assert_eq!(*services.lock(), vec!["counter@p"]);
}

#[test]
fn custom_mcp_service_is_replaceable_and_snapshot_lists_it() {
    let host = ServiceHost::new();
    struct FakeMcp(Mutex<Vec<McpServerStatus>>);
    impl McpService for FakeMcp {
        fn server_statuses(&self) -> Vec<McpServerStatus> {
            self.0.lock().clone()
        }
        fn tool_count(&self) -> usize {
            self.0.lock().iter().map(|s| s.tools).sum()
        }
        fn reload(&self) -> Vec<McpServerStatus> {
            self.0.lock().clone()
        }
        fn config_path(&self) -> String {
            "memory:mcp.json".into()
        }
    }
    host.put_service(
        MCP_SERVICE,
        Arc::new(FakeMcp(Mutex::new(vec![McpServerStatus {
            name: "fs".into(),
            ok: true,
            tools: 2,
            error: None,
        }]))) as Arc<dyn McpService>,
        "test",
    )
    .unwrap();
    assert_eq!(host.service(MCP_SERVICE).unwrap().tool_count(), 2);
    let names: Vec<String> = host.snapshot().services.into_iter().map(|s| s.name).collect();
    assert_eq!(names, vec!["mcp"]);
}

#[test]
fn kernel_owns_a_service_host() {
    let kernel = Kernel::new(KernelConfig::default()).unwrap();
    assert!(kernel.services().snapshot().plugins.is_empty());
    kernel
        .services()
        .put_service(COUNTER, Arc::new(9u32), "kernel-test")
        .unwrap();
    assert_eq!(*kernel.services().service(COUNTER).unwrap(), 9);
}
