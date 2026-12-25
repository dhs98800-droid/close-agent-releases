//! Typed events with disposable listeners.
//!
//! Mirrors `vendor/cordis/src/events.ts`: three dispatch shapes —
//! * `EventKey<T>`: `emit` notifies every listener synchronously; one
//!   listener's panic is collected and the remaining listeners still run.
//! * `BailKey<T, R>`: `bail`/`serial` stop at the first listener returning
//!   `Some(value)` (Cordis' "bailed" result).
//! * `WaterfallKey<T>`: listeners wrap the rest of the chain around a final
//!   `next`; a listener that does not call `next` vetoes the inner chain
//!   (Cordis' waterfall dispatch used by `internal/update` and config hooks).
//!
//! Every listener is registered with an owner label and a listener id so the
//! plugin runtime can unregister it as an effect when the plugin unloads.

use parking_lot::Mutex;
use std::any::{Any, TypeId};
use std::collections::HashMap;
use std::marker::PhantomData;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

/// Synchronous notification key. `T` is the payload type.
pub struct EventKey<T: Send + Sync + 'static> {
    name: &'static str,
    _marker: PhantomData<fn(&T)>,
}

impl<T: Send + Sync + 'static> EventKey<T> {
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
impl<T: Send + Sync + 'static> Clone for EventKey<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T: Send + Sync + 'static> Copy for EventKey<T> {}
impl<T: Send + Sync + 'static> std::fmt::Debug for EventKey<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "EventKey({})", self.name)
    }
}

/// Bail dispatch key: listeners return `Option<R>`; the first `Some` wins.
pub struct BailKey<T: Send + Sync + 'static, R: Send + Sync + 'static> {
    name: &'static str,
    _marker: PhantomData<fn(&T) -> R>,
}

impl<T: Send + Sync + 'static, R: Send + Sync + 'static> BailKey<T, R> {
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
impl<T: Send + Sync + 'static, R: Send + Sync + 'static> Clone for BailKey<T, R> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T: Send + Sync + 'static, R: Send + Sync + 'static> Copy for BailKey<T, R> {}

/// Waterfall dispatch key: listeners receive `(value, next)` and compose
/// around the innermost `next` which returns the value unchanged.
pub struct WaterfallKey<T: Send + Sync + 'static> {
    name: &'static str,
    _marker: PhantomData<fn(T) -> T>,
}

impl<T: Send + Sync + 'static> WaterfallKey<T> {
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
impl<T: Send + Sync + 'static> Clone for WaterfallKey<T> {
    fn clone(&self) -> Self {
        *self
    }
}
impl<T: Send + Sync + 'static> Copy for WaterfallKey<T> {}

type EmitCb<T> = Arc<dyn Fn(&T) + Send + Sync>;
type BailCb<T, R> = Arc<dyn Fn(&T) -> Option<R> + Send + Sync>;
type WaterfallCb<T> = Arc<dyn Fn(T, &mut dyn FnMut(T) -> T) -> T + Send + Sync>;

/// Errors from a dispatch. Listener panics never abort sibling listeners.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EventError {
    #[error("event '{name}' is registered with a different signature")]
    TypeMismatch { name: &'static str },
    #[error("event '{0}' listeners failed: {}", .1.join("; "))]
    ListenerFailed(String, Vec<String>),
    #[error("owner effect scope is not active")]
    Inactive,
}

enum Stored {
    Emit(Box<dyn Any + Send + Sync>),
    Bail(Box<dyn Any + Send + Sync>),
    Waterfall(Box<dyn Any + Send + Sync>),
}

struct Listener {
    id: u64,
    owner: Option<String>,
    alive: Arc<AtomicBool>,
    kind: Stored,
}

struct Bucket {
    kind: u8,
    t1: TypeId,
    t2: Option<TypeId>,
    listeners: Vec<Listener>,
}

struct Inner {
    next_id: u64,
    buckets: HashMap<&'static str, Bucket>,
}

fn panic_message(payload: Box<dyn Any + Send>) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "listener panicked".to_string()
    }
}

/// Thread-safe typed event bus.
pub struct EventBus {
    inner: Mutex<Inner>,
}

impl Default for EventBus {
    fn default() -> Self {
        Self::new()
    }
}

impl EventBus {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(Inner {
                next_id: 1,
                buckets: HashMap::new(),
            }),
        }
    }

    fn add_listener(
        &self,
        name: &'static str,
        kind: u8,
        t1: TypeId,
        t2: Option<TypeId>,
        owner: Option<String>,
        stored: Stored,
    ) -> Result<u64, EventError> {
        let mut inner = self.inner.lock();
        let id = inner.next_id;
        inner.next_id += 1;
        let bucket = inner.buckets.entry(name).or_insert_with(|| Bucket {
            kind,
            t1,
            t2,
            listeners: Vec::new(),
        });
        if bucket.kind != kind || bucket.t1 != t1 || bucket.t2 != t2 {
            return Err(EventError::TypeMismatch { name });
        }
        bucket.listeners.push(Listener {
            id,
            owner,
            alive: Arc::new(AtomicBool::new(true)),
            kind: stored,
        });
        Ok(id)
    }

    /// Register a synchronous `emit` listener. Returns the listener id, which
    /// `off(id)` releases (the plugin runtime stores it as an effect).
    pub fn on_emit<T: Send + Sync + 'static>(
        &self,
        key: EventKey<T>,
        owner: Option<&str>,
        callback: impl Fn(&T) + Send + Sync + 'static,
    ) -> Result<u64, EventError> {
        let cb: EmitCb<T> = Arc::new(callback);
        self.add_listener(
            key.name,
            0,
            TypeId::of::<T>(),
            None,
            owner.map(str::to_string),
            Stored::Emit(Box::new(cb)),
        )
    }

    /// Register a listener and return an explicit subscription handle.
    pub fn subscribe_emit<T: Send + Sync + 'static>(
        self: &Arc<Self>,
        key: EventKey<T>,
        owner: Option<&str>,
        callback: impl Fn(&T) + Send + Sync + 'static,
    ) -> Result<EventSubscription, EventError> {
        let id = self.on_emit(key, owner, callback)?;
        Ok(EventSubscription {
            bus: Arc::clone(self),
            id,
        })
    }

    /// Register a bail listener (`Option<R>` result stops the dispatch).
    pub fn on_bail<T: Send + Sync + 'static, R: Send + Sync + 'static>(
        &self,
        key: BailKey<T, R>,
        owner: Option<&str>,
        callback: impl Fn(&T) -> Option<R> + Send + Sync + 'static,
    ) -> Result<u64, EventError> {
        let cb: BailCb<T, R> = Arc::new(callback);
        self.add_listener(
            key.name,
            1,
            TypeId::of::<T>(),
            Some(TypeId::of::<R>()),
            owner.map(str::to_string),
            Stored::Bail(Box::new(cb)),
        )
    }

    /// Register a waterfall listener.
    pub fn on_waterfall<T: Send + Sync + 'static>(
        &self,
        key: WaterfallKey<T>,
        owner: Option<&str>,
        callback: impl Fn(T, &mut dyn FnMut(T) -> T) -> T + Send + Sync + 'static,
    ) -> Result<u64, EventError> {
        let cb: WaterfallCb<T> = Arc::new(callback);
        self.add_listener(
            key.name,
            2,
            TypeId::of::<T>(),
            None,
            owner.map(str::to_string),
            Stored::Waterfall(Box::new(cb)),
        )
    }

    /// Remove one listener by id. Returns true when it was alive.
    pub fn off(&self, id: u64) -> bool {
        let mut inner = self.inner.lock();
        for bucket in inner.buckets.values_mut() {
            if let Some(pos) = bucket.listeners.iter().position(|l| l.id == id) {
                let listener = bucket.listeners.remove(pos);
                let was_alive = listener.alive.swap(false, Ordering::SeqCst);
                return was_alive;
            }
        }
        false
    }

    /// Dispatch `EventKey<T>` to every live listener in registration order.
    ///
    /// A snapshot is taken first so listeners may subscribe/unsubscribe during
    /// dispatch; a listener removed before its turn is skipped.
    pub fn emit<T: Send + Sync + 'static>(
        &self,
        key: EventKey<T>,
        value: &T,
    ) -> Result<(), EventError> {
        let snapshot: Vec<(EmitCb<T>, Arc<AtomicBool>)> = {
            let inner = self.inner.lock();
            let Some(bucket) = inner.buckets.get(key.name) else {
                return Ok(());
            };
            if bucket.kind != 0 || bucket.t1 != TypeId::of::<T>() {
                return Err(EventError::TypeMismatch { name: key.name });
            }
            bucket
                .listeners
                .iter()
                .filter_map(|l| match &l.kind {
                    Stored::Emit(b) => b
                        .downcast_ref::<EmitCb<T>>()
                        .map(|cb| (Arc::clone(cb), Arc::clone(&l.alive))),
                    _ => None,
                })
                .collect()
        };
        let mut errors = Vec::new();
        for (cb, alive) in snapshot {
            if !alive.load(Ordering::SeqCst) {
                continue;
            }
            if let Err(payload) = catch_unwind(AssertUnwindSafe(|| cb(value))) {
                errors.push(panic_message(payload));
            }
        }
        if errors.is_empty() {
            Ok(())
        } else {
            Err(EventError::ListenerFailed(key.name.to_string(), errors))
        }
    }

    /// Dispatch `BailKey<T, R>` until the first listener returns `Some`.
    pub fn bail<T: Send + Sync + 'static, R: Send + Sync + 'static>(
        &self,
        key: BailKey<T, R>,
        value: &T,
    ) -> Result<Option<R>, EventError> {
        let snapshot: Vec<(BailCb<T, R>, Arc<AtomicBool>)> = {
            let inner = self.inner.lock();
            let Some(bucket) = inner.buckets.get(key.name) else {
                return Ok(None);
            };
            if bucket.kind != 1
                || bucket.t1 != TypeId::of::<T>()
                || bucket.t2 != Some(TypeId::of::<R>())
            {
                return Err(EventError::TypeMismatch { name: key.name });
            }
            bucket
                .listeners
                .iter()
                .filter_map(|l| match &l.kind {
                    Stored::Bail(b) => b
                        .downcast_ref::<BailCb<T, R>>()
                        .map(|cb| (Arc::clone(cb), Arc::clone(&l.alive))),
                    _ => None,
                })
                .collect()
        };
        for (cb, alive) in snapshot {
            if !alive.load(Ordering::SeqCst) {
                continue;
            }
            match catch_unwind(AssertUnwindSafe(|| cb(value))) {
                Ok(Some(result)) => return Ok(Some(result)),
                Ok(None) => {}
                Err(payload) => {
                    return Err(EventError::ListenerFailed(
                        key.name.to_string(),
                        vec![panic_message(payload)],
                    ))
                }
            }
        }
        Ok(None)
    }

    /// Alias for `bail` matching Cordis' async-serial name (this bus is sync).
    pub fn serial<T: Send + Sync + 'static, R: Send + Sync + 'static>(
        &self,
        key: BailKey<T, R>,
        value: &T,
    ) -> Result<Option<R>, EventError> {
        self.bail(key, value)
    }

    fn waterfall_chain<T: Send + Sync + 'static>(
        cbs: &[WaterfallCb<T>],
        index: usize,
        value: T,
    ) -> T {
        if index >= cbs.len() {
            return value;
        }
        let cb = Arc::clone(&cbs[index]);
        let mut next = |v: T| Self::waterfall_chain(cbs, index + 1, v);
        cb(value, &mut next)
    }

    /// Compose `WaterfallKey<T>` listeners around the identity `next`.
    pub fn waterfall<T: Send + Sync + 'static>(
        &self,
        key: WaterfallKey<T>,
        value: T,
    ) -> Result<T, EventError> {
        let cbs: Vec<WaterfallCb<T>> = {
            let inner = self.inner.lock();
            let Some(bucket) = inner.buckets.get(key.name) else {
                return Ok(value);
            };
            if bucket.kind != 2 || bucket.t1 != TypeId::of::<T>() {
                return Err(EventError::TypeMismatch { name: key.name });
            }
            bucket
                .listeners
                .iter()
                .filter_map(|l| match &l.kind {
                    Stored::Waterfall(b) => b.downcast_ref::<WaterfallCb<T>>().map(Arc::clone),
                    _ => None,
                })
                .collect()
        };
        match catch_unwind(AssertUnwindSafe(|| Self::waterfall_chain(&cbs, 0, value))) {
            Ok(v) => Ok(v),
            Err(payload) => Err(EventError::ListenerFailed(
                key.name.to_string(),
                vec![panic_message(payload)],
            )),
        }
    }

    /// Number of live listeners on an event name.
    pub fn listener_count(&self, name: &str) -> usize {
        self.inner
            .lock()
            .buckets
            .get(name)
            .map(|b| b.listeners.iter().filter(|l| l.alive.load(Ordering::SeqCst)).count())
            .unwrap_or(0)
    }

    /// Names of events that currently have at least one live listener.
    pub fn event_names(&self) -> Vec<&'static str> {
        let inner = self.inner.lock();
        let mut names: Vec<&'static str> = inner
            .buckets
            .iter()
            .filter(|(_, b)| b.listeners.iter().any(|l| l.alive.load(Ordering::SeqCst)))
            .map(|(name, _)| *name)
            .collect();
        names.sort_unstable();
        names
    }

    /// Owner labels of live listeners on one event, for diagnostics.
    pub fn listener_owners(&self, name: &str) -> Vec<String> {
        self.inner
            .lock()
            .buckets
            .get(name)
            .map(|b| {
                b.listeners
                    .iter()
                    .filter(|l| l.alive.load(Ordering::SeqCst))
                    .map(|l| l.owner.clone().unwrap_or_else(|| "<anonymous>".into()))
                    .collect()
            })
            .unwrap_or_default()
    }
}

/// Handle returned by `subscribe_emit`; `dispose()` removes the listener.
pub struct EventSubscription {
    bus: Arc<EventBus>,
    id: u64,
}

impl EventSubscription {
    pub(crate) fn from_parts(bus: Arc<EventBus>, id: u64) -> Self {
        Self { bus, id }
    }

    pub fn id(&self) -> u64 {
        self.id
    }

    pub fn dispose(self) -> bool {
        self.bus.off(self.id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct Tick(u32);
    static TICK: EventKey<Tick> = EventKey::new("test/tick");
    static PICK: BailKey<Tick, &'static str> = BailKey::new("test/pick");
    static FLOW: WaterfallKey<u32> = WaterfallKey::new("test/flow");

    #[test]
    fn emit_reaches_every_listener_and_off_removes_one() {
        let bus = Arc::new(EventBus::new());
        let seen = Arc::new(Mutex::new(Vec::<u32>::new()));
        let s1 = Arc::clone(&seen);
        let sub1 = bus
            .subscribe_emit(TICK, Some("a"), move |t| s1.lock().push(t.0))
            .unwrap();
        let s2 = Arc::clone(&seen);
        bus.subscribe_emit(TICK, Some("b"), move |t| s2.lock().push(t.0 * 10))
            .unwrap();
        assert_eq!(bus.listener_count("test/tick"), 2);
        bus.emit(TICK, &Tick(2)).unwrap();
        assert_eq!(*seen.lock(), vec![2, 20]);
        assert!(sub1.dispose());
        assert_eq!(bus.listener_count("test/tick"), 1);
        bus.emit(TICK, &Tick(3)).unwrap();
        assert_eq!(*seen.lock(), vec![2, 20, 30]);
    }

    #[test]
    fn a_panicking_listener_does_not_skip_its_siblings() {
        let bus = Arc::new(EventBus::new());
        let seen = Arc::new(Mutex::new(0u32));
        bus.subscribe_emit(TICK, None, |_| panic!("bad listener")).unwrap();
        let s = Arc::clone(&seen);
        bus.subscribe_emit(TICK, None, move |t| *s.lock() += t.0).unwrap();
        let err = bus.emit(TICK, &Tick(5)).unwrap_err();
        assert!(matches!(err, EventError::ListenerFailed(_, _)));
        assert_eq!(*seen.lock(), 5);
    }

    #[test]
    fn bail_stops_at_the_first_some_and_skips_later_listeners() {
        let bus = Arc::new(EventBus::new());
        bus.on_bail(PICK, None, |_| None).unwrap();
        bus.on_bail(PICK, None, |t| {
            if t.0 > 1 {
                Some("big")
            } else if t.0 == 1 {
                Some("small")
            } else {
                None
            }
        })
        .unwrap();
        let later = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&later);
        bus.on_bail(PICK, None, move |_| {
            flag.store(true, Ordering::SeqCst);
            None
        })
        .unwrap();
        assert_eq!(bus.bail(PICK, &Tick(2)).unwrap(), Some("big"));
        assert!(!later.load(Ordering::SeqCst));
        assert_eq!(bus.serial(PICK, &Tick(1)).unwrap(), Some("small"));
        assert!(!later.load(Ordering::SeqCst), "the bailing listener stops later listeners");
        assert_eq!(bus.serial(PICK, &Tick(0)).unwrap(), None);
        assert!(later.load(Ordering::SeqCst), "no listener bailed, so the last one ran");
    }

    #[test]
    fn waterfall_wraps_the_chain_and_a_veto_stops_it() {
        let bus = Arc::new(EventBus::new());
        bus.on_waterfall(FLOW, None, |v, next| next(v + 1)).unwrap();
        bus.on_waterfall(FLOW, None, |v, next| next(v * 2)).unwrap();
        assert_eq!(bus.waterfall(FLOW, 3).unwrap(), 8);
        bus.on_waterfall(FLOW, None, |_v, _next| 999).unwrap();
        assert_eq!(bus.waterfall(FLOW, 3).unwrap(), 999);
    }

    #[test]
    fn wrong_signature_is_refused() {
        let bus = EventBus::new();
        bus.on_emit(TICK, None, |_| {}).unwrap();
        static TICK2: EventKey<String> = EventKey::new("test/tick");
        let err = bus.on_emit(TICK2, None, |_| {}).unwrap_err();
        assert!(matches!(err, EventError::TypeMismatch { .. }));
    }
}
