//! Capability-based security model

use super::*;
use parking_lot::RwLock;
use std::collections::HashMap;
use std::sync::Arc;

/// Capability rights bitmask
#[derive(Copy, Clone, Eq, PartialEq, Debug, Default)]
pub struct CapRights(pub u64);

impl CapRights {
    pub const READ: Self = Self(1 << 0);
    pub const WRITE: Self = Self(1 << 1);
    pub const EXEC: Self = Self(1 << 2);
    pub const NET: Self = Self(1 << 3);
    pub const FS: Self = Self(1 << 4);
    pub const SPAWN: Self = Self(1 << 5);
    pub const ADMIN: Self = Self(1 << 63);

    pub fn contains(self, other: Self) -> bool {
        (self.0 & other.0) == other.0
    }

    pub fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    pub fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

/// Capability slot identifier
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug, Default)]
pub struct CapSlot(pub u32);

/// Capability - unforgeable reference to an object with rights
#[derive(Clone, Debug)]
pub struct Capability {
    pub target: ObjId,
    pub rights: CapRights,
    pub tag: u64, // User-defined tag for interface identification
}

impl Capability {
    pub fn new(target: ObjId, rights: CapRights, tag: u64) -> Self {
        Self { target, rights, tag }
    }

    /// Downgrade rights (can only reduce, never increase)
    pub fn downgrade(&self, rights: CapRights) -> anyhow::Result<Self> {
        if self.rights.contains(rights) {
            Ok(Self {
                target: self.target,
                rights,
                tag: self.tag,
            })
        } else {
            anyhow::bail!("Cannot escalate rights")
        }
    }

    /// Check if capability has required rights
    pub fn has_rights(&self, rights: CapRights) -> bool {
        self.rights.contains(rights)
    }
}

/// Capability table - per-task capability store
#[derive(Default)]
pub struct CapTable {
    inner: Arc<RwLock<HashMap<CapSlot, Capability>>>,
    next_slot: Arc<std::sync::atomic::AtomicU32>,
}

impl Clone for CapTable {
    fn clone(&self) -> Self {
        Self {
            inner: self.inner.clone(),
            next_slot: self.next_slot.clone(),
        }
    }
}

impl CapTable {
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert a capability, return allocated slot
    pub fn insert(&self, cap: Capability) -> CapSlot {
        let mut g = self.inner.write();
        let slot = self.next_slot.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let slot = CapSlot(slot);
        g.insert(slot, cap);
        slot
    }

    /// Get capability by slot
    pub fn get(&self, slot: CapSlot) -> Option<Capability> {
        self.inner.read().get(&slot).cloned()
    }

    /// Remove capability
    pub fn remove(&self, slot: CapSlot) -> Option<Capability> {
        self.inner.write().remove(&slot)
    }

    /// Delegate capability to another table with reduced rights
    pub fn delegate(&self, slot: CapSlot, target: &CapTable, rights: CapRights) -> anyhow::Result<CapSlot> {
        let cap = self.get(slot)
            .ok_or_else(|| anyhow::anyhow!("Capability not found"))?;
        let new_cap = cap.downgrade(rights)?;
        Ok(target.insert(new_cap))
    }

    /// Get all capabilities (for debugging)
    pub fn all(&self) -> Vec<(CapSlot, Capability)> {
        self.inner.read().iter().map(|(k, v)| (*k, v.clone())).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_cap(rights: CapRights, tag: u64) -> Capability {
        Capability::new(ObjId::new(), rights, tag)
    }

    #[test]
    fn insert_and_get() {
        let table = CapTable::new();
        let cap = make_cap(CapRights::READ, cap_tags::FS_READ);
        let slot = table.insert(cap.clone());
        let got = table.get(slot).unwrap();
        assert_eq!(got.target, cap.target);
        assert!(got.has_rights(CapRights::READ));
    }

    #[test]
    fn remove_drops_cap() {
        let table = CapTable::new();
        let slot = table.insert(make_cap(CapRights::READ, cap_tags::FS_READ));
        table.remove(slot).unwrap();
        assert!(table.get(slot).is_none());
    }

    #[test]
    fn rights_union_and_intersect() {
        let full = CapRights::READ.union(CapRights::WRITE);
        assert!(full.contains(CapRights::READ));
        assert!(full.contains(CapRights::WRITE));
        let only_read = full.intersect(CapRights::READ);
        assert!(only_read.contains(CapRights::READ));
        assert!(!only_read.contains(CapRights::WRITE));
    }

    #[test]
    fn downgrade_reduces_rights() {
        let cap = make_cap(CapRights::READ.union(CapRights::WRITE), cap_tags::FS_WRITE);
        let read_only = cap.downgrade(CapRights::READ).unwrap();
        assert!(read_only.has_rights(CapRights::READ));
        assert!(!read_only.has_rights(CapRights::WRITE));
    }

    #[test]
    fn downgrade_cannot_escalate() {
        let cap = make_cap(CapRights::READ, cap_tags::FS_READ);
        let result = cap.downgrade(CapRights::READ.union(CapRights::WRITE));
        assert!(result.is_err());
    }

    #[test]
    fn delegate_transfers_with_reduced_rights() {
        let source = CapTable::new();
        let target = CapTable::new();
        let slot = source.insert(make_cap(CapRights::READ.union(CapRights::WRITE), cap_tags::FS_WRITE));

        let delegated = source.delegate(slot, &target, CapRights::READ).unwrap();
        let cap = target.get(delegated).unwrap();
        assert!(cap.has_rights(CapRights::READ));
        assert!(!cap.has_rights(CapRights::WRITE));
    }
}

/// Standard capability tags for common interfaces
pub mod cap_tags {
    pub const FS_READ: u64 = 0x1000_0000;
    pub const FS_WRITE: u64 = 0x1000_0001;
    pub const FS_EXEC: u64 = 0x1000_0002;
    pub const NET_TCP: u64 = 0x2000_0000;
    pub const NET_UDP: u64 = 0x2000_0001;
    pub const NET_DNS: u64 = 0x2000_0002;
    pub const PROC_SPAWN: u64 = 0x3000_0000;
    pub const PROC_KILL: u64 = 0x3000_0001;
    pub const PLUGIN_LOAD: u64 = 0x4000_0000;
    pub const PLUGIN_UNLOAD: u64 = 0x4000_0001;
    pub const MODEL_INVOKE: u64 = 0x5000_0000;
    pub const MEMORY_READ: u64 = 0x6000_0000;
    pub const MEMORY_WRITE: u64 = 0x6000_0001;
    pub const COMPILE: u64 = 0x7000_0000;
    pub const ADMIN: u64 = 0xFFFF_FFFF;
}