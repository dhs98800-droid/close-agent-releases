//! Reversible effects: the disposal unit behind every registration.
//!
//! Mirrors `vendor/cordis/src/fiber.ts` (`Fiber.effect`, `DisposableList`):
//! every registration a plugin makes (a service provision, an event listener,
//! a spawned resource) is an effect owned by that plugin's scope. Disposers run
//! in reverse registration order when the scope unloads, and a single effect
//! can be released early. Disposal is idempotent: the same effect never runs
//! twice even when an explicit `dispose()` races an unload.

use parking_lot::Mutex;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;

/// A cleanup closure stored by an effect scope. Boxed so any resource a plugin
/// registers can be released without naming its type.
pub type Disposer = Box<dyn FnOnce() + Send + 'static>;

/// Why an effect could not be registered.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EffectError {
    #[error("effect scope is no longer active")]
    Inactive,
}

/// Result of disposing a whole scope. Disposal never stops early: one failing
/// disposer is recorded and the remaining effects still run, in reverse order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DisposeReport {
    /// Number of disposers that actually ran (or panicked after running).
    pub disposed: usize,
    /// One message per disposer that panicked (stringified).
    pub errors: Vec<String>,
}

impl DisposeReport {
    pub fn is_clean(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Diagnostic view of one live effect.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EffectInfo {
    pub id: u64,
    pub label: String,
}

struct EffectEntry {
    id: u64,
    label: String,
    disposer: Option<Disposer>,
}

struct ScopeInner {
    next_id: u64,
    active: bool,
    entries: Vec<EffectEntry>,
}

fn run_disposer(disposer: Disposer) -> Option<String> {
    match catch_unwind(AssertUnwindSafe(disposer)) {
        Ok(()) => None,
        Err(payload) => {
            let msg = if let Some(s) = payload.downcast_ref::<&str>() {
                (*s).to_string()
            } else if let Some(s) = payload.downcast_ref::<String>() {
                s.clone()
            } else {
                "effect disposer panicked".to_string()
            };
            Some(msg)
        }
    }
}

/// An owner-scoped collection of reversible effects (one per plugin fiber).
///
/// Effect order is LIFO: unload runs the most recently registered effect first,
/// which is what lets a dependent service be withdrawn before its provider.
pub struct EffectScope {
    inner: Mutex<ScopeInner>,
}

impl std::fmt::Debug for EffectScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EffectScope")
            .field("live_effects", &self.len())
            .field("active", &self.is_active())
            .finish()
    }
}

impl Default for EffectScope {
    fn default() -> Self {
        Self::new()
    }
}

impl EffectScope {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(ScopeInner {
                next_id: 1,
                active: true,
                entries: Vec::new(),
            }),
        }
    }

    /// True until the scope is disposed. A disposed scope refuses new effects
    /// (Cordis `INACTIVE_EFFECT`).
    pub fn is_active(&self) -> bool {
        self.inner.lock().active
    }

    /// Number of live (not yet disposed) effects.
    pub fn len(&self) -> usize {
        self.inner
            .lock()
            .entries
            .iter()
            .filter(|entry| entry.disposer.is_some())
            .count()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Register a disposer. The returned handle releases just this effect when
    /// `dispose()` is called; dropping the handle leaves the effect owned by
    /// the scope (the Cordis behaviour where `ctx.provide` returns nothing and
    /// only fiber unload runs the disposer).
    pub fn push(
        self: &Arc<Self>,
        label: impl Into<String>,
        disposer: Disposer,
    ) -> Result<EffectHandle, EffectError> {
        let mut inner = self.inner.lock();
        if !inner.active {
            return Err(EffectError::Inactive);
        }
        let id = inner.next_id;
        inner.next_id += 1;
        inner.entries.push(EffectEntry {
            id,
            label: label.into(),
            disposer: Some(disposer),
        });
        Ok(EffectHandle {
            scope: Arc::clone(self),
            id,
        })
    }

    /// Release one effect now. Returns true when this call ran the disposer;
    /// false when it had already been disposed or never existed.
    pub fn dispose_one(&self, id: u64) -> bool {
        let taken = {
            let mut inner = self.inner.lock();
            let Some(entry) = inner.entries.iter_mut().find(|e| e.id == id) else {
                return false;
            };
            entry.disposer.take()
        };
        match taken {
            Some(disposer) => {
                let _ = run_disposer(disposer);
                true
            }
            None => false,
        }
    }

    /// Dispose every live effect in LIFO order and deactivate the scope.
    ///
    /// Idempotent: a second call returns an empty report. Disposers run
    /// without the internal lock held, so one disposer may register/read
    /// unrelated effects or lock other subsystems without deadlocking.
    pub fn dispose_all(&self) -> DisposeReport {
        let drained: Vec<EffectEntry> = {
            let mut inner = self.inner.lock();
            inner.active = false;
            let mut live: Vec<EffectEntry> = inner.entries.drain(..).collect();
            live.reverse();
            live
        };
        let mut report = DisposeReport::default();
        for mut entry in drained {
            let Some(disposer) = entry.disposer.take() else {
                continue;
            };
            report.disposed += 1;
            if let Some(err) = run_disposer(disposer) {
                report.errors.push(format!("{}: {err}", entry.label));
            }
        }
        report
    }

    /// Labels of live effects, in registration order.
    pub fn labels(&self) -> Vec<String> {
        self.inner
            .lock()
            .entries
            .iter()
            .filter(|e| e.disposer.is_some())
            .map(|e| e.label.clone())
            .collect()
    }

    /// Full diagnostic snapshot of live effects.
    pub fn effects(&self) -> Vec<EffectInfo> {
        self.inner
            .lock()
            .entries
            .iter()
            .filter(|e| e.disposer.is_some())
            .map(|e| EffectInfo {
                id: e.id,
                label: e.label.clone(),
            })
            .collect()
    }
}

/// Handle to one effect registered on a scope.
#[derive(Debug)]
pub struct EffectHandle {
    scope: Arc<EffectScope>,
    id: u64,
}

impl EffectHandle {
    pub fn id(&self) -> u64 {
        self.id
    }

    /// Release the effect now. Idempotent with scope disposal: returns true
    /// only for the call that actually ran the disposer.
    pub fn dispose(self) -> bool {
        self.scope.dispose_one(self.id)
    }

    /// Whether the underlying scope still owns a live effect with this id.
    pub fn is_live(&self) -> bool {
        self.scope
            .inner
            .lock()
            .entries
            .iter()
            .any(|e| e.id == self.id && e.disposer.is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn effects_dispose_in_reverse_registration_order() {
        let scope = Arc::new(EffectScope::new());
        let order = Arc::new(Mutex::new(Vec::<&'static str>::new()));
        for label in ["first", "second", "third"] {
            let log = Arc::clone(&order);
            scope
                .push(label, Box::new(move || log.lock().push(label)))
                .unwrap();
        }
        assert_eq!(scope.len(), 3);
        let report = scope.dispose_all();
        assert_eq!(report.disposed, 3);
        assert!(report.is_clean());
        assert_eq!(*order.lock(), vec!["third", "second", "first"]);
    }

    #[test]
    fn single_effect_dispose_is_idempotent_with_scope_unload() {
        let scope = Arc::new(EffectScope::new());
        let runs = Arc::new(AtomicUsize::new(0));
        let r = Arc::clone(&runs);
        let handle = scope
            .push("one", Box::new(move || {
                r.fetch_add(1, Ordering::SeqCst);
            }))
            .unwrap();
        assert!(handle.dispose());
        let report = scope.dispose_all();
        assert_eq!(report.disposed, 0);
        assert_eq!(runs.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn a_failing_disposer_does_not_stop_the_rest() {
        let scope = Arc::new(EffectScope::new());
        let ran = Arc::new(AtomicUsize::new(0));
        let r1 = Arc::clone(&ran);
        scope.push("ok-1", Box::new(move || {
            r1.fetch_add(1, Ordering::SeqCst);
        })).unwrap();
        scope.push("boom", Box::new(|| panic!("boom"))).unwrap();
        let r2 = Arc::clone(&ran);
        scope.push("ok-2", Box::new(move || {
            r2.fetch_add(1, Ordering::SeqCst);
        })).unwrap();
        let report = scope.dispose_all();
        assert_eq!(report.disposed, 3);
        assert_eq!(report.errors.len(), 1);
        assert!(report.errors[0].contains("boom"));
        assert_eq!(ran.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn disposed_scope_refuses_new_effects() {
        let scope = Arc::new(EffectScope::new());
        scope.dispose_all();
        assert!(!scope.is_active());
        let err = scope.push("late", Box::new(|| {})).unwrap_err();
        assert_eq!(err, EffectError::Inactive);
    }
}
