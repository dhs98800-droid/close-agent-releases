//! Plugin lifecycle over the service registry (Cordis `Fiber` semantics).
//!
//! A plugin declares the services it `requires` and the services it `provides`,
//! and its `setup` receives a `PluginContext` through which every registration
//! is a reversible effect on that plugin's `EffectScope`:
//!
//! * **mount**: a plugin becomes `Active` once every required service is
//!   present; otherwise it stays `Pending` and activates automatically when the
//!   service appears.
//! * **dependency order**: `mount_all` sorts definitions so providers start
//!   before consumers; cycles are rejected before any plugin starts.
//! * **replace**: replacing a service binding marks every active consumer stale;
//!   they unload (LIFO effects) and reload against the new binding.
//! * **unmount**: transitive dependents deactivate first (to `Pending`, so they
//!   resume if the provider returns), then the target's effects unwind in
//!   reverse order and its services are withdrawn.
//! * **failure rollback**: a setup error or panic disposes every effect the
//!   failing plugin registered, removes any service it had already provided,
//!   records the failure and leaves the host consistent. `mount_all` rolls back
//!   previously mounted plugins in reverse order.
//!
//! The registry, event bus, state transitions and history are inspectable so
//! the CLI and GUI can render live service/plugin status.

use crate::effect::{EffectHandle, EffectScope};
use crate::events::{
    BailKey, EventBus, EventError, EventKey, EventSubscription, WaterfallKey,
};
use crate::service::{ServiceChange, ServiceError, ServiceInfo, ServiceKey, ServiceRegistry};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

thread_local! {
    static OP_DEPTH: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

struct OpGuard<'a> {
    _guard: parking_lot::MutexGuard<'a, ()>,
}
impl Drop for OpGuard<'_> {
    fn drop(&mut self) {
        OP_DEPTH.with(|d| d.set(d.get().saturating_sub(1)));
    }
}
fn in_op() -> bool {
    OP_DEPTH.with(|d| d.get() > 0)
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn panic_text(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "plugin panicked".to_string()
    }
}

/// Lifecycle state of one mounted plugin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginState {
    /// Waiting for one or more required services.
    Pending,
    /// Setup is currently running.
    Loading,
    /// Setup finished; effects are live.
    Active,
    /// Setup failed; its effects were rolled back. Reload retries.
    Failed(String),
    /// Effects are being disposed.
    Unmounting,
}

impl PluginState {
    pub fn as_str(&self) -> &'static str {
        match self {
            PluginState::Pending => "pending",
            PluginState::Loading => "loading",
            PluginState::Active => "active",
            PluginState::Failed(_) => "failed",
            PluginState::Unmounting => "unmounting",
        }
    }
    pub fn error(&self) -> Option<&str> {
        match self {
            PluginState::Failed(msg) => Some(msg.as_str()),
            _ => None,
        }
    }
    pub fn is_active(&self) -> bool {
        matches!(self, PluginState::Active)
    }
}

/// Static description of one service plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginSpec {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    /// Service names this plugin needs before it can activate.
    #[serde(default)]
    pub requires: Vec<String>,
    /// Service names this plugin intends to provide (diagnostics + ordering).
    #[serde(default)]
    pub provides: Vec<String>,
}

impl PluginSpec {
    pub fn new(id: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            version: "0.1.0".to_string(),
            description: String::new(),
            requires: Vec::new(),
            provides: Vec::new(),
        }
    }
    pub fn with_version(mut self, version: impl Into<String>) -> Self {
        self.version = version.into();
        self
    }
    pub fn with_description(mut self, description: impl Into<String>) -> Self {
        self.description = description.into();
        self
    }
    pub fn with_requires<I, S>(mut self, requires: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.requires = requires.into_iter().map(Into::into).collect();
        self
    }
    pub fn with_provides<I, S>(mut self, provides: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.provides = provides.into_iter().map(Into::into).collect();
        self
    }
}

/// Plugin body: receives the context, returns Err to fail (and roll back).
pub type PluginSetup = Arc<dyn Fn(&PluginContext) -> Result<(), String> + Send + Sync>;

/// A plugin's spec paired with its setup closure.
#[derive(Clone)]
pub struct PluginDefinition {
    pub spec: PluginSpec,
    pub setup: PluginSetup,
}

impl PluginDefinition {
    pub fn new<F>(spec: PluginSpec, setup: F) -> Self
    where
        F: Fn(&PluginContext) -> Result<(), String> + Send + Sync + 'static,
    {
        Self {
            spec,
            setup: Arc::new(setup),
        }
    }
}

/// Diagnostic snapshot of one plugin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginInfo {
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub state: String,
    pub error: Option<String>,
    pub requires: Vec<String>,
    pub provides: Vec<String>,
    /// Services actually bound to this plugin right now.
    pub active_services: Vec<String>,
    /// Labels of live reversible effects owned by this plugin (Cordis
    /// `getEffects()` diagnostics): service provisions, listeners, resources.
    pub effects: Vec<String>,
    pub mount_order: u64,
    pub activated_at_ms: Option<u64>,
}

/// One state transition / service registration record for the status panel.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostEvent {
    pub seq: u64,
    pub kind: String,
    pub target: String,
    pub detail: String,
    pub at_ms: u64,
}

/// Typed event payloads emitted by the host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginStateEvent {
    pub plugin_id: String,
    pub state: String,
    pub error: Option<String>,
    pub previous: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceChangeEvent {
    pub name: String,
    pub provider: String,
    pub generation: u64,
    pub replaced: bool,
    pub old_provider: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceRemovedEvent {
    pub name: String,
    pub provider: Option<String>,
    pub generation: Option<u64>,
}

pub static PLUGIN_STATE_EVENT: EventKey<PluginStateEvent> = EventKey::new("plugin/state");
pub static SERVICE_REGISTERED_EVENT: EventKey<ServiceChangeEvent> =
    EventKey::new("service/registered");
pub static SERVICE_REMOVED_EVENT: EventKey<ServiceRemovedEvent> =
    EventKey::new("service/removed");

/// Result of unmounting one plugin. `unmounted` lists deactivated dependents
/// first and the removed target last.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct UnmountReport {
    pub unmounted: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountAllReport {
    pub mounted: Vec<String>,
}

/// Full status snapshot for CLI/GUI panels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostSnapshot {
    pub services: Vec<ServiceInfo>,
    pub plugins: Vec<PluginInfo>,
    pub mount_order: Vec<String>,
    pub events: Vec<HostEvent>,
    pub event_names: Vec<String>,
}

struct PluginRecord {
    spec: PluginSpec,
    setup: PluginSetup,
    state: PluginState,
    scope: Option<Arc<EffectScope>>,
    provided: Vec<String>,
    mount_order: u64,
    activated_at_ms: Option<u64>,
}

impl PluginRecord {
    fn info(&self) -> PluginInfo {
        PluginInfo {
            id: self.spec.id.clone(),
            name: self.spec.name.clone(),
            version: self.spec.version.clone(),
            description: self.spec.description.clone(),
            state: self.state.as_str().to_string(),
            error: self.state.error().map(str::to_string),
            requires: self.spec.requires.clone(),
            provides: self.spec.provides.clone(),
            active_services: self.provided.clone(),
            effects: self
                .scope
                .as_ref()
                .map(|s| s.labels())
                .unwrap_or_default(),
            mount_order: self.mount_order,
            activated_at_ms: self.activated_at_ms,
        }
    }
}

struct HostState {
    plugins: BTreeMap<String, PluginRecord>,
    next_order: u64,
    stale: HashSet<String>,
    event_seq: u64,
    history: Vec<HostEvent>,
}

const HISTORY_CAP: usize = 512;

impl HostState {
    fn push(&mut self, kind: &str, target: &str, detail: impl Into<String>) -> HostEvent {
        self.event_seq += 1;
        let ev = HostEvent {
            seq: self.event_seq,
            kind: kind.to_string(),
            target: target.to_string(),
            detail: detail.into(),
            at_ms: now_ms(),
        };
        if self.history.len() >= HISTORY_CAP {
            self.history.remove(0);
        }
        self.history.push(ev.clone());
        ev
    }
}

/// Plugin context handed to a plugin's setup closure. Every registration goes
/// through the plugin's effect scope, so unload undoes it automatically.
pub struct PluginContext {
    host: Arc<ServiceHost>,
    owner: String,
    scope: Arc<EffectScope>,
}

impl PluginContext {
    pub fn plugin_id(&self) -> &str {
        &self.owner
    }

    pub fn host(&self) -> Arc<ServiceHost> {
        Arc::clone(&self.host)
    }

    pub fn registry(&self) -> Arc<ServiceRegistry> {
        self.host.registry()
    }

    pub fn events(&self) -> Arc<EventBus> {
        self.host.events()
    }

    pub fn effect(
        &self,
        label: impl Into<String>,
        disposer: crate::effect::Disposer,
    ) -> Result<EffectHandle, crate::effect::EffectError> {
        self.scope.push(label, disposer)
    }

    /// Publish a service owned by this plugin. On unload (or an early
    /// `ServiceHandle::dispose`) the binding is withdrawn automatically.
    pub fn provide<T: ?Sized + Send + Sync + 'static>(
        &self,
        key: ServiceKey<T>,
        value: Arc<T>,
    ) -> Result<ServiceHandle, ServiceError> {
        if !self.scope.is_active() {
            return Err(ServiceError::Inactive(self.owner.clone()));
        }
        let name = key.name().to_string();
        let change = self.host.install_service(&self.owner, key, value)?;
        let generation = change.generation;
        let host = Arc::clone(&self.host);
        let owner = self.owner.clone();
        let effect_name = name.clone();
        let disposer: crate::effect::Disposer = Box::new(move || {
            host.remove_service_if(&effect_name, &owner, generation);
        });
        if self.scope.push(format!("provide({name})"), disposer).is_err() {
            self.host.remove_service_if(&name, &self.owner, generation);
            return Err(ServiceError::Inactive(self.owner.clone()));
        }
        Ok(ServiceHandle {
            host: Arc::clone(&self.host),
            name,
            owner: self.owner.clone(),
            generation,
        })
    }

    pub fn get<T: ?Sized + Send + Sync + 'static>(&self, key: ServiceKey<T>) -> Option<Arc<T>> {
        self.host.registry.get(key)
    }

    pub fn has_service(&self, name: &str) -> bool {
        self.host.registry.contains(name)
    }

    pub fn service_names(&self) -> Vec<String> {
        self.host.registry.names()
    }

    fn register_listener(
        &self,
        label: String,
        listener: Option<u64>,
        bus: Arc<EventBus>,
    ) -> Result<EventSubscription, EventError> {
        let Some(id) = listener else {
            return Err(EventError::Inactive);
        };
        let bus_for_dispose = Arc::clone(&bus);
        let disposer: crate::effect::Disposer = Box::new(move || {
            bus_for_dispose.off(id);
        });
        if self.scope.push(label, disposer).is_err() {
            bus.off(id);
            return Err(EventError::Inactive);
        }
        Ok(EventSubscription::from_parts(bus, id))
    }

    /// Subscribe to a typed event; the listener is removed on plugin unload.
    pub fn on_emit<T: Send + Sync + 'static>(
        &self,
        key: EventKey<T>,
        callback: impl Fn(&T) + Send + Sync + 'static,
    ) -> Result<EventSubscription, EventError> {
        if !self.scope.is_active() {
            return Err(EventError::Inactive);
        }
        let bus = self.host.events();
        let id = bus.on_emit(key, Some(&self.owner), callback)?;
        self.register_listener(format!("on({})", key.name()), Some(id), bus)
    }

    pub fn on_bail<T: Send + Sync + 'static, R: Send + Sync + 'static>(
        &self,
        key: BailKey<T, R>,
        callback: impl Fn(&T) -> Option<R> + Send + Sync + 'static,
    ) -> Result<EventSubscription, EventError> {
        if !self.scope.is_active() {
            return Err(EventError::Inactive);
        }
        let bus = self.host.events();
        let id = bus.on_bail(key, Some(&self.owner), callback)?;
        self.register_listener(format!("on_bail({})", key.name()), Some(id), bus)
    }

    pub fn on_waterfall<T: Send + Sync + 'static>(
        &self,
        key: WaterfallKey<T>,
        callback: impl Fn(T, &mut dyn FnMut(T) -> T) -> T + Send + Sync + 'static,
    ) -> Result<EventSubscription, EventError> {
        if !self.scope.is_active() {
            return Err(EventError::Inactive);
        }
        let bus = self.host.events();
        let id = bus.on_waterfall(key, Some(&self.owner), callback)?;
        self.register_listener(format!("on_waterfall({})", key.name()), Some(id), bus)
    }

    pub fn emit<T: Send + Sync + 'static>(
        &self,
        key: EventKey<T>,
        value: &T,
    ) -> Result<(), EventError> {
        self.host.events.emit(key, value)
    }
}

/// Handle to a service provided by a plugin. Dropping it keeps the binding
/// alive until the plugin unloads; `dispose()` withdraws it immediately.
pub struct ServiceHandle {
    host: Arc<ServiceHost>,
    name: String,
    owner: String,
    generation: u64,
}

impl ServiceHandle {
    pub fn name(&self) -> &str {
        &self.name
    }
    pub fn generation(&self) -> u64 {
        self.generation
    }
    pub fn dispose(self) -> bool {
        self.host
            .remove_service_if(&self.name, &self.owner, self.generation)
    }
}

/// Owns the service registry, typed event bus and plugin lifecycle.
pub struct ServiceHost {
    registry: Arc<ServiceRegistry>,
    events: Arc<EventBus>,
    state: Mutex<HostState>,
    op: Mutex<()>,
}

impl ServiceHost {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            registry: Arc::new(ServiceRegistry::new()),
            events: Arc::new(EventBus::new()),
            state: Mutex::new(HostState {
                plugins: BTreeMap::new(),
                next_order: 1,
                stale: HashSet::new(),
                event_seq: 0,
                history: Vec::new(),
            }),
            op: Mutex::new(()),
        })
    }

    pub fn registry(&self) -> Arc<ServiceRegistry> {
        Arc::clone(&self.registry)
    }

    pub fn events(&self) -> Arc<EventBus> {
        Arc::clone(&self.events)
    }

    fn lock_op(&self) -> OpGuard<'_> {
        // Serialize top-level lifecycle operations. The guard is held across
        // setup/dispose, but the host state lock is never held while running
        // user code.
        let guard = self.op.lock();
        OP_DEPTH.with(|d| d.set(d.get() + 1));
        OpGuard { _guard: guard }
    }

    fn emit_plugin_state(
        &self,
        plugin_id: &str,
        state: &str,
        error: Option<&str>,
        previous: Option<&str>,
    ) {
        let ev = PluginStateEvent {
            plugin_id: plugin_id.to_string(),
            state: state.to_string(),
            error: error.map(str::to_string),
            previous: previous.map(str::to_string),
        };
        let _ = self.events.emit(PLUGIN_STATE_EVENT, &ev);
    }

    fn emit_service_registered(&self, change: &ServiceChange) {
        let ev = ServiceChangeEvent {
            name: change.name.clone(),
            provider: change.provider.clone(),
            generation: change.generation,
            replaced: change.replaced,
            old_provider: change.old_provider.clone(),
        };
        let _ = self.events.emit(SERVICE_REGISTERED_EVENT, &ev);
    }

    fn emit_service_removed(&self, name: &str, provider: Option<&str>, generation: Option<u64>) {
        let ev = ServiceRemovedEvent {
            name: name.to_string(),
            provider: provider.map(str::to_string),
            generation,
        };
        let _ = self.events.emit(SERVICE_REMOVED_EVENT, &ev);
    }

    fn mark_dependents_stale(&self, state: &mut HostState, service_name: &str, provider: &str) {
        for (id, rec) in state.plugins.iter() {
            if id == provider {
                continue;
            }
            if rec.spec.requires.iter().any(|r| r == service_name)
                && matches!(rec.state, PluginState::Active | PluginState::Loading)
            {
                state.stale.insert(id.clone());
            }
        }
    }

    /// Install/replace a service binding under `owner`. Marks active consumers
    /// stale and schedules reconciliation when called outside an operation.
    fn install_service<T: ?Sized + Send + Sync + 'static>(
        self: &Arc<Self>,
        owner: &str,
        key: ServiceKey<T>,
        value: Arc<T>,
    ) -> Result<ServiceChange, ServiceError> {
        let change = self.registry.put(key, value, owner)?;
        {
            let mut state = self.state.lock();
            if let Some(rec) = state.plugins.get_mut(owner) {
                if !rec.provided.contains(&change.name) {
                    rec.provided.push(change.name.clone());
                    rec.provided.sort();
                }
            }
            state.push(
                "service.registered",
                &change.name,
                format!(
                    "provider={} generation={} replaced={}",
                    change.provider, change.generation, change.replaced
                ),
            );
            self.mark_dependents_stale(&mut state, &change.name, owner);
        }
        self.emit_service_registered(&change);
        if !in_op() {
            self.reconcile_all();
        }
        Ok(change)
    }

    fn remove_service_if(self: &Arc<Self>, name: &str, owner: &str, generation: u64) -> bool {
        let before = self
            .registry
            .get_erased(name)
            .and_then(|_| self.registry.generation_of(name));
        let removed = self.registry.remove_if(name, owner, generation);
        if removed {
            self.after_service_removed(name, Some(owner), before);
            if !in_op() {
                self.reconcile_all();
            }
        }
        removed
    }

    fn after_service_removed(&self, name: &str, provider: Option<&str>, generation: Option<u64>) {
        {
            let mut state = self.state.lock();
            if let Some(p) = provider {
                if let Some(rec) = state.plugins.get_mut(p) {
                    rec.provided.retain(|s| s != name);
                }
            }
            state.push(
                "service.removed",
                name,
                format!("provider={}", provider.unwrap_or("<external>")),
            );
            if let Some(p) = provider {
                let newly_stale: Vec<String> = state
                    .plugins
                    .iter()
                    .filter(|(id, rec)| {
                        id.as_str() != p
                            && rec.spec.requires.iter().any(|r| r == name)
                            && matches!(rec.state, PluginState::Active | PluginState::Loading)
                    })
                    .map(|(id, _)| id.clone())
                    .collect();
                state.stale.extend(newly_stale);
            }
        }
        self.emit_service_removed(name, provider, generation);
    }

    /// Remove every binding still owned by a plugin (cleanup after disposal).
    fn cleanup_owned_services(&self, owner: &str) {
        let owned: Vec<String> = self
            .registry
            .snapshot()
            .into_iter()
            .filter(|s| s.provider == owner)
            .map(|s| s.name)
            .collect();
        for name in owned {
            let generation = self.registry.generation_of(&name);
            if self.registry.remove_owned_by(&name, owner).is_some() {
                self.after_service_removed(&name, Some(owner), generation);
            }
        }
    }

    fn reconcile_all(self: &Arc<Self>) {
        let _op = self.lock_op();
        let _ = self.reconcile_locked();
    }

    /// The core reconcile loop. Caller must hold the operation lock.
    fn reconcile_locked(self: &Arc<Self>) -> Result<(), ServiceError> {
        loop {
            // 1. Deactivate stale active plugins (later-mounted first, which is
            //    normally dependent-first: LIFO lifecycle order).
            let stale_now: Vec<String> = {
                let state = self.state.lock();
                let mut v: Vec<(u64, String)> = state
                    .plugins
                    .iter()
                    .filter(|(id, rec)| {
                        state.stale.contains(*id) && rec.state.is_active()
                    })
                    .map(|(id, rec)| (rec.mount_order, id.clone()))
                    .collect();
                v.sort_by(|a, b| b.0.cmp(&a.0));
                v.into_iter().map(|(_, id)| id).collect()
            };
            if !stale_now.is_empty() {
                for id in stale_now {
                    self.deactivate_to_pending_locked(&id);
                }
                continue;
            }
            // 2. Activate the first eligible pending plugin (mount order).
            let candidates: Vec<(u64, String)> = {
                let state = self.state.lock();
                state
                    .plugins
                    .iter()
                    .filter(|(_, rec)| rec.state == PluginState::Pending)
                    .map(|(id, rec)| (rec.mount_order, id.clone()))
                    .collect()
            };
            let mut activated_any = false;
            for (_, id) in candidates {
                let ready = {
                    let state = self.state.lock();
                    match state.plugins.get(&id) {
                        Some(rec) => rec
                            .spec
                            .requires
                            .iter()
                            .all(|name| self.registry.contains(name)),
                        None => false,
                    }
                };
                if ready {
                    self.activate_locked(&id);
                    activated_any = true;
                    break;
                }
            }
            if !activated_any {
                break;
            }
        }
        Ok(())
    }

    fn activate_locked(self: &Arc<Self>, id: &str) {
        let (setup, scope, old_state) = {
            let mut state = self.state.lock();
            let Some(rec) = state.plugins.get_mut(id) else {
                return;
            };
            if rec.state != PluginState::Pending {
                return;
            }
            let old = rec.state.as_str();
            rec.state = PluginState::Loading;
            rec.activated_at_ms = None;
            let scope = Arc::new(EffectScope::new());
            rec.scope = Some(Arc::clone(&scope));
            let setup = Arc::clone(&rec.setup);
            state.push("plugin.loading", id, "setup started");
            (setup, scope, old)
        };
        self.emit_plugin_state(id, "loading", None, Some(old_state));

        let ctx = PluginContext {
            host: Arc::clone(self),
            owner: id.to_string(),
            scope: Arc::clone(&scope),
        };
        let outcome = match catch_unwind(AssertUnwindSafe(|| setup(&ctx))) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(msg)) => Err(msg),
            Err(payload) => Err(format!("plugin panicked: {}", panic_text(payload))),
        };

        match outcome {
            Ok(()) => {
                let still_loading = {
                    let mut state = self.state.lock();
                    let provided_now = match state.plugins.get_mut(id) {
                        Some(rec) if rec.state == PluginState::Loading => {
                            rec.state = PluginState::Active;
                            rec.activated_at_ms = Some(now_ms());
                            Some(rec.provided.clone())
                        }
                        _ => None,
                    };
                    if let Some(provided_now) = provided_now {
                        state.push("plugin.active", id, format!("provides={provided_now:?}"));
                        true
                    } else {
                        false
                    }
                };
                if still_loading {
                    self.emit_plugin_state(id, "active", None, Some("loading"));
                }
            }
            Err(msg) => {
                // Failure rollback: dispose every effect registered before the
                // error, in reverse order, then withdraw any leftover services.
                let report = scope.dispose_all();
                self.cleanup_owned_services(id);
                let detail = if report.errors.is_empty() {
                    msg.clone()
                } else {
                    format!("{msg}; rollback errors: {}", report.errors.join("; "))
                };
                {
                    let mut state = self.state.lock();
                    if let Some(rec) = state.plugins.get_mut(id) {
                        rec.state = PluginState::Failed(detail.clone());
                        rec.scope = None;
                        rec.provided.clear();
                        rec.activated_at_ms = None;
                    }
                    state.push("plugin.failed", id, detail.clone());
                }
                self.emit_plugin_state(id, "failed", Some(&detail), Some("loading"));
            }
        }
    }

    /// Dispose a plugin's effects, withdraw its services, keep the record as
    /// Pending (for reload/dependency reactivation).
    fn deactivate_to_pending_locked(self: &Arc<Self>, id: &str) {
        let (scope, old_state) = {
            let mut state = self.state.lock();
            let Some(rec) = state.plugins.get_mut(id) else {
                return;
            };
            if rec.state == PluginState::Pending {
                state.stale.remove(id);
                return;
            }
            let old = rec.state.as_str();
            let scope = rec.scope.take();
            rec.state = PluginState::Pending;
            rec.activated_at_ms = None;
            state.stale.remove(id);
            state.push("plugin.pending", id, "deactivated; effects unwinding");
            (scope, old)
        };
        if let Some(scope) = scope {
            let _ = scope.dispose_all();
        }
        self.cleanup_owned_services(id);
        self.emit_plugin_state(id, "pending", None, Some(old_state));
    }

    fn insert_pending_locked(
        &self,
        def: PluginDefinition,
    ) -> Result<(), ServiceError> {
        let mut state = self.state.lock();
        let id = def.spec.id.clone();
        if state.plugins.contains_key(&id) {
            return Err(ServiceError::DuplicatePlugin(id));
        }
        let mount_order = state.next_order;
        state.next_order += 1;
        let name = def.spec.name.clone();
        state.plugins.insert(
            id.clone(),
            PluginRecord {
                spec: def.spec,
                setup: def.setup,
                state: PluginState::Pending,
                scope: None,
                provided: Vec::new(),
                mount_order,
                activated_at_ms: None,
            },
        );
        state.push("plugin.mounted", &id, format!("name={name}"));
        Ok(())
    }

    fn mount_locked(self: &Arc<Self>, def: PluginDefinition) -> Result<PluginInfo, ServiceError> {
        let id = def.spec.id.clone();
        self.insert_pending_locked(def)?;
        self.emit_plugin_state(&id, "pending", None, None);
        self.reconcile_locked()?;
        let info = self
            .plugin_info(&id)
            .ok_or_else(|| ServiceError::PluginNotFound(id.clone()))?;
        if let Some(err) = info.error.clone() {
            if info.state == "failed" {
                return Err(ServiceError::PluginFailed(id, err));
            }
        }
        Ok(info)
    }

    /// Mount one plugin. If its setup fails, all its effects are rolled back,
    /// the plugin is recorded as `failed`, and this returns
    /// `ServiceError::PluginFailed`.
    pub fn mount(self: &Arc<Self>, def: PluginDefinition) -> Result<PluginInfo, ServiceError> {
        let _op = self.lock_op();
        self.mount_locked(def)
    }

    /// Mount a batch in dependency order. Any failure rolls back every plugin
    /// mounted earlier in the batch (reverse order) and returns the error.
    pub fn mount_all(
        self: &Arc<Self>,
        defs: Vec<PluginDefinition>,
    ) -> Result<MountAllReport, ServiceError> {
        let _op = self.lock_op();
        let ordered = topo_sort(&defs)?;
        let mut mounted: Vec<String> = Vec::new();
        for def in ordered {
            let id = def.spec.id.clone();
            match self.mount_locked(def) {
                Ok(_) => mounted.push(id),
                Err(err) => {
                    for prev in mounted.into_iter().rev() {
                        let _ = self.remove_plugin_locked(&prev);
                    }
                    let _ = self.reconcile_locked();
                    return Err(err);
                }
            }
        }
        Ok(MountAllReport { mounted })
    }

    fn dependents_of_order(&self, target: &str) -> Vec<String> {
        let services = self.registry.snapshot();
        let mut owned: HashMap<String, Vec<String>> = HashMap::new();
        for svc in &services {
            owned.entry(svc.provider.clone()).or_default().push(svc.name.clone());
        }
        let plugins: Vec<(String, Vec<String>, u64)> = {
            let state = self.state.lock();
            state
                .plugins
                .iter()
                .filter(|(id, _)| id.as_str() != target)
                .map(|(id, rec)| (id.clone(), rec.spec.requires.clone(), rec.mount_order))
                .collect()
        };
        let mut provided: HashSet<String> = owned
            .get(target)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .collect();
        let mut found: HashMap<String, u64> = HashMap::new();
        loop {
            let mut changed = false;
            for (id, requires, order) in &plugins {
                if found.contains_key(id) {
                    continue;
                }
                if requires.iter().any(|r| provided.contains(r)) {
                    found.insert(id.clone(), *order);
                    if let Some(names) = owned.get(id) {
                        for n in names {
                            provided.insert(n.clone());
                        }
                    }
                    changed = true;
                }
            }
            if !changed {
                break;
            }
        }
        let mut v: Vec<(u64, String)> = found.into_iter().map(|(id, order)| (order, id)).collect();
        v.sort_by(|a, b| b.0.cmp(&a.0));
        v.into_iter().map(|(_, id)| id).collect()
    }

    fn remove_plugin_locked(self: &Arc<Self>, id: &str) -> Result<usize, ServiceError> {
        let (scope, old_state, exists) = {
            let mut state = self.state.lock();
            match state.plugins.get_mut(id) {
                Some(rec) => {
                    let old = rec.state.as_str();
                    let scope = rec.scope.take();
                    rec.state = PluginState::Unmounting;
                    state.stale.remove(id);
                    state.push("plugin.unmounting", id, "effects unwinding");
                    (scope, old, true)
                }
                None => (None, "", false),
            }
        };
        if !exists {
            return Err(ServiceError::PluginNotFound(id.to_string()));
        }
        self.emit_plugin_state(id, "unmounting", None, Some(old_state));
        let mut disposed = 0usize;
        if let Some(scope) = scope {
            disposed = scope.dispose_all().disposed;
        }
        self.cleanup_owned_services(id);
        {
            let mut state = self.state.lock();
            state.plugins.remove(id);
            state.push("plugin.unmounted", id, format!("disposed_effects={disposed}"));
        }
        self.emit_plugin_state(id, "unmounted", None, Some("unmounting"));
        Ok(disposed)
    }

    /// Unmount a plugin: transitive dependents deactivate first (to Pending),
    /// then the target's effects unwind LIFO and its record is removed.
    pub fn unmount(self: &Arc<Self>, id: &str) -> Result<UnmountReport, ServiceError> {
        let _op = self.lock_op();
        let exists = self.state.lock().plugins.contains_key(id);
        if !exists {
            return Err(ServiceError::PluginNotFound(id.to_string()));
        }
        let dependents = self.dependents_of_order(id);
        let mut report = UnmountReport::default();
        for dep in dependents {
            let was_active = {
                let state = self.state.lock();
                state
                    .plugins
                    .get(&dep)
                    .map(|r| r.state != PluginState::Pending)
                    .unwrap_or(false)
            };
            if was_active {
                self.deactivate_to_pending_locked(&dep);
                report.unmounted.push(dep);
            }
        }
        self.remove_plugin_locked(id)?;
        report.unmounted.push(id.to_string());
        let _ = self.reconcile_locked();
        Ok(report)
    }

    /// Dispose and re-run one plugin's setup (keeping its record). Failing
    /// plugins can be retried with this after the cause is fixed.
    pub fn reload(self: &Arc<Self>, id: &str) -> Result<PluginInfo, ServiceError> {
        let _op = self.lock_op();
        let exists = self.state.lock().plugins.contains_key(id);
        if !exists {
            return Err(ServiceError::PluginNotFound(id.to_string()));
        }
        self.deactivate_to_pending_locked(id);
        let _ = self.reconcile_locked();
        let info = self
            .plugin_info(id)
            .ok_or_else(|| ServiceError::PluginNotFound(id.to_string()))?;
        if info.state == "failed" {
            return Err(ServiceError::PluginFailed(
                id.to_string(),
                info.error.unwrap_or_default(),
            ));
        }
        Ok(info)
    }

    /// Replace or register a service from outside any plugin (a front end or
    /// adapter). Active consumers reload against the new binding.
    pub fn put_service<T: ?Sized + Send + Sync + 'static>(
        self: &Arc<Self>,
        key: ServiceKey<T>,
        value: Arc<T>,
        provider: impl Into<String>,
    ) -> Result<ServiceChange, ServiceError> {
        let _op = self.lock_op();
        let provider: String = provider.into();
        let change = self.install_service(&provider, key, value)?;
        let _ = self.reconcile_locked();
        Ok(change)
    }

    /// Remove a service by name (external withdrawal). Active consumers
    /// deactivate and stay Pending.
    pub fn remove_service(self: &Arc<Self>, name: &str) -> Option<ServiceInfo> {
        let _op = self.lock_op();
        let generation = self.registry.generation_of(name);
        let provider = self.registry.provider_of(name);
        let removed = self.registry.remove(name);
        if removed.is_some() {
            self.after_service_removed(name, provider.as_deref(), generation);
            let _ = self.reconcile_locked();
        }
        removed
    }

    pub fn service<T: ?Sized + Send + Sync + 'static>(&self, key: ServiceKey<T>) -> Option<Arc<T>> {
        self.registry.get(key)
    }

    pub fn has_plugin(&self, id: &str) -> bool {
        self.state.lock().plugins.contains_key(id)
    }

    pub fn plugin_info(&self, id: &str) -> Option<PluginInfo> {
        self.state.lock().plugins.get(id).map(PluginRecord::info)
    }

    pub fn plugin_ids(&self) -> Vec<String> {
        self.state.lock().plugins.keys().cloned().collect()
    }

    pub fn remove_failed(&self, id: &str) -> Result<(), ServiceError> {
        let mut state = self.state.lock();
        let failed = match state.plugins.get(id) {
            Some(rec) => matches!(rec.state, PluginState::Failed(_)),
            None => return Err(ServiceError::PluginNotFound(id.to_string())),
        };
        if !failed {
            return Err(ServiceError::InvalidState {
                plugin: id.to_string(),
                state: "not failed".into(),
            });
        }
        state.plugins.remove(id);
        Ok(())
    }

    pub fn snapshot(&self) -> HostSnapshot {
        let (plugins, order, events) = {
            let state = self.state.lock();
            let mut plugins: Vec<(u64, PluginInfo)> = state
                .plugins
                .values()
                .map(|rec| (rec.mount_order, rec.info()))
                .collect();
            plugins.sort_by_key(|(order, _)| *order);
            let order: Vec<String> = plugins
                .iter()
                .filter(|(_, info)| info.state == "active")
                .map(|(_, info)| info.id.clone())
                .collect();
            let infos = plugins.into_iter().map(|(_, info)| info).collect();
            (infos, order, state.history.clone())
        };
        HostSnapshot {
            services: self.registry.snapshot(),
            plugins,
            mount_order: order,
            events,
            event_names: self
                .events
                .event_names()
                .into_iter()
                .map(str::to_string)
                .collect(),
        }
    }

    pub fn history(&self) -> Vec<HostEvent> {
        self.state.lock().history.clone()
    }
}

/// Topological sort of plugin definitions using declared provides/requires.
fn topo_sort(defs: &[PluginDefinition]) -> Result<Vec<PluginDefinition>, ServiceError> {
    let ids: Vec<&str> = defs.iter().map(|d| d.spec.id.as_str()).collect();
    let mut seen = HashSet::new();
    for id in &ids {
        if !seen.insert(*id) {
            return Err(ServiceError::DuplicatePlugin((*id).to_string()));
        }
    }
    let mut provider_of: HashMap<&str, &str> = HashMap::new();
    for def in defs {
        for svc in &def.spec.provides {
            provider_of.entry(svc.as_str()).or_insert(def.spec.id.as_str());
        }
    }
    let n = defs.len();
    // deps[i] = indices that must mount before i.
    let mut deps: Vec<HashSet<usize>> = vec![HashSet::new(); n];
    let index_of: HashMap<&str, usize> = ids
        .iter()
        .enumerate()
        .map(|(i, id)| (*id, i))
        .collect();
    for (i, def) in defs.iter().enumerate() {
        for req in &def.spec.requires {
            if let Some(provider) = provider_of.get(req.as_str()) {
                if let Some(&pi) = index_of.get(provider) {
                    if pi != i {
                        deps[i].insert(pi);
                    }
                }
            }
        }
    }
    let mut ordered_idx: Vec<usize> = Vec::with_capacity(n);
    let mut done: HashSet<usize> = HashSet::new();
    while ordered_idx.len() < n {
        let mut progressed = false;
        for i in 0..n {
            if done.contains(&i) {
                continue;
            }
            if deps[i].iter().all(|d| done.contains(d)) {
                ordered_idx.push(i);
                done.insert(i);
                progressed = true;
                break;
            }
        }
        if !progressed {
            let cycle: Vec<String> = (0..n)
                .filter(|i| !done.contains(i))
                .map(|i| ids[i].to_string())
                .collect();
            return Err(ServiceError::DependencyCycle(cycle.join(" -> ")));
        }
    }
    Ok(ordered_idx
        .into_iter()
        .map(|i| defs[i].clone())
        .collect())
}
