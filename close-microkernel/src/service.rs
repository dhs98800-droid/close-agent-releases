//! Typed, replaceable service registry.
//!
//! Mirrors Cordis' `ctx.provide` / `ctx.get` seam (`vendor/cordis/src/reflect.ts`
//! and `service.ts`): a service is a named, shared object (`Arc<T>`) registered
//! by a provider and read by consumers through a typed `ServiceKey<T>`. A later
//! provider may replace the binding; the registry reports the previous owner and
//! increments the service generation so dependents can reload.

use parking_lot::RwLock;
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::marker::PhantomData;
use std::sync::Arc;

/// Wrapper that lets a trait object (`Arc<dyn ProviderService>`) be stored in
/// an `Any` cell while keeping the inner handle cloneable.
#[derive(Clone)]
pub struct ServiceRef<T: ?Sized + Send + Sync + 'static> {
    pub value: Arc<T>,
}

/// Typed key naming one service. The name is the stable identity shared by
/// providers and consumers; the type parameter prevents reading it as the
/// wrong type.
pub struct ServiceKey<T: ?Sized + Send + Sync + 'static> {
    name: &'static str,
    _marker: PhantomData<fn() -> T>,
}

impl<T: ?Sized + Send + Sync + 'static> ServiceKey<T> {
    pub const fn new(name: &'static str) -> Self {
        Self {
            name,
            _marker: PhantomData,
        }
    }

    pub fn name(&self) -> &'static str {
        self.name
    }
}

impl<T: ?Sized + Send + Sync + 'static> Clone for ServiceKey<T> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<T: ?Sized + Send + Sync + 'static> Copy for ServiceKey<T> {}
impl<T: ?Sized + Send + Sync + 'static> std::fmt::Debug for ServiceKey<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ServiceKey({})", self.name)
    }
}

/// Errors a registry operation can report.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ServiceError {
    #[error("service '{name}' is registered with a different type (existing {existing}, new {incoming})")]
    TypeMismatch {
        name: String,
        existing: &'static str,
        incoming: &'static str,
    },
    #[error("service '{0}' is not registered")]
    NotFound(String),
    #[error("plugin '{0}' is not active")]
    Inactive(String),
    #[error("plugin '{0}' is already mounted")]
    DuplicatePlugin(String),
    #[error("plugin '{0}' is not mounted")]
    PluginNotFound(String),
    #[error("plugin '{0}' failed: {1}")]
    PluginFailed(String, String),
    #[error("dependency cycle among plugins: {0}")]
    DependencyCycle(String),
    #[error("plugin '{plugin}' is in invalid state: {state}")]
    InvalidState { plugin: String, state: String },
}

/// What a `put` changed. `replaced` is true when an older binding was
/// overwritten (possibly by the same provider reloading).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServiceChange {
    pub name: String,
    pub type_name: &'static str,
    pub provider: String,
    pub generation: u64,
    pub replaced: bool,
    pub old_provider: Option<String>,
}

/// One stored service binding.
struct Entry {
    name: String,
    type_id: TypeId,
    type_name: &'static str,
    value: Arc<dyn Any + Send + Sync>,
    provider: String,
    generation: u64,
}

impl Clone for Entry {
    fn clone(&self) -> Self {
        Self {
            name: self.name.clone(),
            type_id: self.type_id,
            type_name: self.type_name,
            value: Arc::clone(&self.value),
            provider: self.provider.clone(),
            generation: self.generation,
        }
    }
}

/// Diagnostic view of a service binding for CLI/GUI status panels.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ServiceInfo {
    pub name: String,
    pub type_name: String,
    pub provider: String,
    pub generation: u64,
    pub replace_count: u64,
}

/// Thread-safe map of service name → binding.
#[derive(Default)]
pub struct ServiceRegistry {
    entries: RwLock<HashMap<String, Entry>>,
    replace_counts: RwLock<HashMap<String, u64>>,
    next_generation: std::sync::atomic::AtomicU64,
}

impl ServiceRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    fn next_generation(&self) -> u64 {
        self.next_generation
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst)
            + 1
    }

    /// Publish `value` under `key.name()`. A different type under the same
    /// name is refused; replacing the same type is allowed and reported.
    pub fn put<T: ?Sized + Send + Sync + 'static>(
        &self,
        key: ServiceKey<T>,
        value: Arc<T>,
        provider: impl Into<String>,
    ) -> Result<ServiceChange, ServiceError> {
        let type_id = TypeId::of::<ServiceRef<T>>();
        let type_name = std::any::type_name::<T>();
        let mut entries = self.entries.write();
        let name = key.name().to_string();
        let old_provider = if let Some(existing) = entries.get(&name) {
            if existing.type_id != type_id {
                return Err(ServiceError::TypeMismatch {
                    name,
                    existing: existing.type_name,
                    incoming: type_name,
                });
            }
            Some(existing.provider.clone())
        } else {
            None
        };
        let generation = self.next_generation();
        let provider = provider.into();
        let replaced = old_provider.is_some();
        entries.insert(
            name.clone(),
            Entry {
                name: name.clone(),
                type_id,
                type_name,
                value: Arc::new(ServiceRef { value }),
                provider: provider.clone(),
                generation,
            },
        );
        drop(entries);
        if replaced {
            let mut counts = self.replace_counts.write();
            *counts.entry(name.clone()).or_insert(0) += 1;
        }
        Ok(ServiceChange {
            name,
            type_name,
            provider,
            generation,
            replaced,
            old_provider,
        })
    }

    /// Read a service by typed key. Returns `None` when absent or when the
    /// binding has a different type (which `put` prevents).
    pub fn get<T: ?Sized + Send + Sync + 'static>(&self, key: ServiceKey<T>) -> Option<Arc<T>> {
        let entry = self.entries.read().get(key.name()).cloned()?;
        let wrapped = entry.value.downcast_ref::<ServiceRef<T>>()?;
        Some(Arc::clone(&wrapped.value))
    }

    /// Read by type-erased name, for diagnostics only.
    pub fn get_erased(&self, name: &str) -> Option<Arc<dyn Any + Send + Sync>> {
        self.entries.read().get(name).map(|e| Arc::clone(&e.value))
    }

    pub fn contains(&self, name: &str) -> bool {
        self.entries.read().contains_key(name)
    }

    pub fn provider_of(&self, name: &str) -> Option<String> {
        self.entries.read().get(name).map(|e| e.provider.clone())
    }

    pub fn generation_of(&self, name: &str) -> Option<u64> {
        self.entries.read().get(name).map(|e| e.generation)
    }

    /// Remove a binding unconditionally. Returns the removed info.
    pub fn remove(&self, name: &str) -> Option<ServiceInfo> {
        let mut entries = self.entries.write();
        let entry = entries.remove(name)?;
        let replacements = self.replace_counts.read().get(name).copied().unwrap_or(0);
        Some(ServiceInfo {
            name: entry.name,
            type_name: entry.type_name.to_string(),
            provider: entry.provider,
            generation: entry.generation,
            replace_count: replacements,
        })
    }

    /// Remove only when the current binding still matches `provider` and
    /// `generation`. Used by effect disposers so a superseded provider's
    /// unload cannot delete its replacement's binding (Cordis `Impl` identity).
    pub fn remove_if(&self, name: &str, provider: &str, generation: u64) -> bool {
        let mut entries = self.entries.write();
        let matches = entries
            .get(name)
            .map(|e| e.provider == provider && e.generation == generation)
            .unwrap_or(false);
        if matches {
            entries.remove(name);
            true
        } else {
            false
        }
    }

    /// Remove only when the current binding is owned by `provider`, regardless
    /// of generation. Used by plugin unload to withdraw everything the plugin
    /// currently provides.
    pub fn remove_owned_by(&self, name: &str, provider: &str) -> Option<ServiceInfo> {
        let mut entries = self.entries.write();
        let matches = entries
            .get(name)
            .map(|e| e.provider == provider)
            .unwrap_or(false);
        if !matches {
            return None;
        }
        let entry = entries.remove(name)?;
        let replacements = self.replace_counts.read().get(name).copied().unwrap_or(0);
        Some(ServiceInfo {
            name: entry.name,
            type_name: entry.type_name.to_string(),
            provider: entry.provider,
            generation: entry.generation,
            replace_count: replacements,
        })
    }

    /// Sorted names currently registered.
    pub fn names(&self) -> Vec<String> {
        let mut v: Vec<String> = self.entries.read().keys().cloned().collect();
        v.sort();
        v
    }

    pub fn len(&self) -> usize {
        self.entries.read().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Sorted diagnostic snapshot.
    pub fn snapshot(&self) -> Vec<ServiceInfo> {
        let entries = self.entries.read();
        let counts = self.replace_counts.read();
        let mut out: Vec<ServiceInfo> = entries
            .values()
            .map(|e| ServiceInfo {
                name: e.name.clone(),
                type_name: e.type_name.to_string(),
                provider: e.provider.clone(),
                generation: e.generation,
                replace_count: counts.get(&e.name).copied().unwrap_or(0),
            })
            .collect();
        out.sort_by(|a, b| a.name.cmp(&b.name));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    trait Greeter: Send + Sync {
        fn greet(&self) -> String;
    }
    static GREETER: ServiceKey<dyn Greeter> = ServiceKey::new("greeter");

    struct Hello;
    impl Greeter for Hello {
        fn greet(&self) -> String {
            "hello".into()
        }
    }
    struct Hi;
    impl Greeter for Hi {
        fn greet(&self) -> String {
            "hi".into()
        }
    }

    #[test]
    fn put_get_replace_and_remove() {
        let reg = ServiceRegistry::new();
        let first = reg
            .put(GREETER, Arc::new(Hello) as Arc<dyn Greeter>, "plugin-a")
            .unwrap();
        assert!(!first.replaced);
        assert_eq!(reg.get(GREETER).unwrap().greet(), "hello");

        let second = reg
            .put(GREETER, Arc::new(Hi) as Arc<dyn Greeter>, "plugin-b")
            .unwrap();
        assert!(second.replaced);
        assert_eq!(second.old_provider.as_deref(), Some("plugin-a"));
        assert_ne!(first.generation, second.generation);
        assert_eq!(reg.get(GREETER).unwrap().greet(), "hi");
        assert_eq!(reg.snapshot()[0].replace_count, 1);

        // The old provider's disposer must not delete the replacement.
        assert!(!reg.remove_if("greeter", "plugin-a", first.generation));
        assert!(reg.contains("greeter"));
        assert!(reg.remove_if("greeter", "plugin-b", second.generation));
        assert!(!reg.contains("greeter"));
    }

    #[test]
    fn a_type_mismatch_is_refused_and_keeps_the_old_binding() {
        let reg = ServiceRegistry::new();
        reg.put(GREETER, Arc::new(Hello) as Arc<dyn Greeter>, "a").unwrap();
        static OTHER: ServiceKey<u32> = ServiceKey::new("greeter");
        let err = reg.put(OTHER, Arc::new(7u32), "b").unwrap_err();
        assert!(matches!(err, ServiceError::TypeMismatch { .. }));
        assert_eq!(reg.get(GREETER).unwrap().greet(), "hello");
    }
}
