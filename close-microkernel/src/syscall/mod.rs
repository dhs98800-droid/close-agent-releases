//! System calls - only 12 entry points into the kernel

use super::*;

/// System call numbers (only 12)
#[repr(u32)]
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum Syscall {
    CapCreate = 0,
    CapDestroy = 1,
    CapDelegate = 2,
    ChanCreate = 3,
    ChanSend = 4,
    ChanRecv = 5,
    TaskSpawn = 6,
    TaskExit = 7,
    MemMap = 8,
    MemUnmap = 9,
    TimeNow = 10,
    LogWrite = 11,
}

/// System call result
pub type SyscallResult = Result<u64, SyscallError>;

/// System call errors
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum SyscallError {
    InvalidSyscall = 1,
    InvalidArg = 2,
    CapNotFound = 3,
    CapRights = 4,
    ChanFull = 5,
    ChanEmpty = 6,
    TaskNotFound = 7,
    OutOfMemory = 8,
    AlreadyExists = 9,
    NotFound = 10,
    Timeout = 11,
    PermissionDenied = 12,
}

/// Largest buffer a syscall will dereference on behalf of a caller.
///
/// KRN-013: syscalls must validate `(ptr, len)` before turning it into a slice.
/// Without a bound, a caller-controlled length becomes an out-of-bounds read.
const MAX_SYSCALL_BUF: usize = 16 * 1024 * 1024;

/// Validate a caller-supplied `(ptr, len)` pair and hand the bytes to `f`.
///
/// Returns `InvalidArg` instead of forming a slice when the length is
/// implausible (would read out of bounds) or the pointer is null, so a bogus
/// syscall argument is an error code instead of undefined behaviour.
fn with_user_buf<R>(
    ptr: usize,
    len: usize,
    f: impl FnOnce(&[u8]) -> R,
) -> Result<R, SyscallError> {
    if len > MAX_SYSCALL_BUF {
        return Err(SyscallError::InvalidArg);
    }
    if len == 0 {
        return Ok(f(&[]));
    }
    if ptr == 0 {
        return Err(SyscallError::InvalidArg);
    }
    // SAFETY: `ptr` is non-null and `len` is bounded by MAX_SYSCALL_BUF; the
    // syscall contract says the caller owns that many readable bytes.
    let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) };
    Ok(f(bytes))
}

/// Kernel-facing system call implementation
pub struct SyscallHandler;

impl SyscallHandler {
    /// Handle a system call
    pub fn handle(
        kernel: &Kernel,
        syscall: Syscall,
        args: [usize; 6],
    ) -> SyscallResult {
        match syscall {
            Syscall::CapCreate => Self::cap_create(kernel, args),
            Syscall::CapDestroy => Self::cap_destroy(kernel, args),
            Syscall::CapDelegate => Self::cap_delegate(kernel, args),
            Syscall::ChanCreate => Self::chan_create(kernel, args),
            Syscall::ChanSend => Self::chan_send(kernel, args),
            Syscall::ChanRecv => Self::chan_recv(kernel, args),
            Syscall::TaskSpawn => Self::task_spawn(kernel, args),
            Syscall::TaskExit => Self::task_exit(kernel, args),
            Syscall::MemMap => Self::mem_map(kernel, args),
            Syscall::MemUnmap => Self::mem_unmap(kernel, args),
            Syscall::TimeNow => Self::time_now(kernel, args),
            Syscall::LogWrite => Self::log_write(kernel, args),
        }
    }

    fn cap_create(kernel: &Kernel, args: [usize; 6]) -> SyscallResult {
        let target = ObjId(args[0] as u64);
        let rights = CapRights(args[1] as u64);
        let tag = args[2] as u64;

        let current = Kernel::current_task()
            .ok_or(SyscallError::TaskNotFound)?;

        let task = kernel.get_task(current)
            .ok_or(SyscallError::TaskNotFound)?;

        let task = task.lock();
        // KRN-014: no privilege escalation. A task may only mint a capability
        // whose rights are a subset of the rights it already holds. The old
        // code trusted `args[1]` outright, so any task could grant itself
        // ADMIN.
        let held = task
            .caps
            .all()
            .into_iter()
            .fold(CapRights::default(), |acc, (_, cap)| acc.union(cap.rights));
        if !held.contains(rights) {
            return Err(SyscallError::CapRights);
        }

        let slot = task.caps.insert(Capability::new(target, rights, tag));
        Ok(slot.0 as u64)
    }

    fn cap_destroy(kernel: &Kernel, args: [usize; 6]) -> SyscallResult {
        let slot = CapSlot(args[0] as u32);

        let current = Kernel::current_task()
            .ok_or(SyscallError::TaskNotFound)?;

        let task = kernel.get_task(current)
            .ok_or(SyscallError::TaskNotFound)?;

        task.lock().caps.remove(slot)
            .ok_or(SyscallError::CapNotFound)?;

        Ok(0)
    }

    fn cap_delegate(kernel: &Kernel, args: [usize; 6]) -> SyscallResult {
        let slot = CapSlot(args[0] as u32);
        let target_id = TaskId(ObjId(args[1] as u64));
        let rights = CapRights(args[2] as u64);

        let current = Kernel::current_task()
            .ok_or(SyscallError::TaskNotFound)?;

        let task = kernel.get_task(current)
            .ok_or(SyscallError::TaskNotFound)?;

        let target = kernel.get_task(target_id)
            .ok_or(SyscallError::TaskNotFound)?;

        let target_caps = target.lock().caps.clone();
        let task_guard = task.lock();
        task_guard.caps.delegate(slot, &target_caps, rights)
            .map(|s| s.0 as u64)
            .map_err(|_| SyscallError::CapRights)
    }

    fn chan_create(kernel: &Kernel, args: [usize; 6]) -> SyscallResult {
        let capacity = args[0];

        let (id, _chan) = kernel.ipc_router().create_channel(capacity);
        Ok(id.0 .0)
    }

    fn chan_send(kernel: &Kernel, args: [usize; 6]) -> SyscallResult {
        let data_ptr = args[1];
        let data_len = args[2];

        let chan = kernel.ipc_router().get_channel(ChanId(ObjId(args[0] as u64)))
            .ok_or(SyscallError::NotFound)?;

        // KRN-013: the pointer is validated, not trusted.
        let msg = with_user_buf(data_ptr, data_len, Message::from_bytes)?;

        chan.send(msg).map_err(|_| SyscallError::ChanFull)?;
        Ok(0)
    }

    fn chan_recv(kernel: &Kernel, args: [usize; 6]) -> SyscallResult {
        let timeout_ms = args[1] as u64;

        let chan = kernel.ipc_router().get_channel(ChanId(ObjId(args[0] as u64)))
            .ok_or(SyscallError::NotFound)?;

        let timeout = if timeout_ms == 0 {
            std::time::Duration::from_secs(u64::MAX / 2)
        } else {
            std::time::Duration::from_millis(timeout_ms)
        };

        chan.recv_timeout(timeout)
            .map(|_msg| 0)
            .map_err(|_| SyscallError::Timeout)
    }

    fn task_spawn(kernel: &Kernel, args: [usize; 6]) -> SyscallResult {
        // args layout (matches what Kernel::spawn expects):
        //   args[0] = name pointer (UTF-8 bytes)
        //   args[1] = name length (bytes)
        //   args[2] = entry-point function pointer (raw fn ptr)
        //   args[3] = reserved (must be 0)
        let name_ptr = args[0];
        let name_len = args[1];
        let entry = args[2] as *const ();
        if entry.is_null() {
            return Err(SyscallError::InvalidArg);
        }
        // KRN-013: the name buffer gets the same bounds check as any other
        // caller-supplied pointer.
        let name = with_user_buf(name_ptr, name_len, |bytes| {
            std::str::from_utf8(bytes)
                .map(str::to_string)
                .map_err(|_| SyscallError::InvalidArg)
        })??;
        let entry_fn: fn() = unsafe { std::mem::transmute(entry) };
        let id = kernel
            .spawn(name, entry_fn)
            .map_err(|_| SyscallError::OutOfMemory)?;
        Ok(id.0 .0 as u64)
    }

    fn task_exit(kernel: &Kernel, _args: [usize; 6]) -> SyscallResult {
        let current = Kernel::current_task()
            .ok_or(SyscallError::TaskNotFound)?;

        kernel.kill(current).ok();
        Ok(0)
    }

    /// Record a mapping for the calling task.
    ///
    /// KRN-015: this used to be an empty body returning `Ok(0)` — it reported
    /// success for work that never happened, so `mem_unmap` of a region that
    /// was never mapped also "succeeded". Mappings are now tracked per task and
    /// bounded by its `mem_limit`.
    fn mem_map(kernel: &Kernel, args: [usize; 6]) -> SyscallResult {
        let addr = args[0];
        let len = args[1];
        if addr == 0 || len == 0 {
            return Err(SyscallError::InvalidArg);
        }

        let current = Kernel::current_task()
            .ok_or(SyscallError::TaskNotFound)?;
        let task = kernel.get_task(current)
            .ok_or(SyscallError::TaskNotFound)?;

        let mut task = task.lock();
        if task.mappings.contains_key(&addr) {
            return Err(SyscallError::AlreadyExists);
        }
        let mapped: usize = task.mappings.values().copied().sum();
        if mapped.saturating_add(len) > task.mem_limit {
            return Err(SyscallError::OutOfMemory);
        }
        task.mappings.insert(addr, len);
        Ok(addr as u64)
    }

    /// Drop a mapping for the calling task.
    ///
    /// KRN-015: unmapping something that is not mapped is an error, not a
    /// silent success.
    fn mem_unmap(kernel: &Kernel, args: [usize; 6]) -> SyscallResult {
        let addr = args[0];
        let len = args[1];

        let current = Kernel::current_task()
            .ok_or(SyscallError::TaskNotFound)?;
        let task = kernel.get_task(current)
            .ok_or(SyscallError::TaskNotFound)?;

        let mut task = task.lock();
        match task.mappings.remove(&addr) {
            Some(mapped_len) => {
                // An explicit length has to match what was mapped.
                if len != 0 && len != mapped_len {
                    task.mappings.insert(addr, mapped_len);
                    return Err(SyscallError::InvalidArg);
                }
                Ok(0)
            }
            None => Err(SyscallError::NotFound),
        }
    }

    fn time_now(_kernel: &Kernel, _args: [usize; 6]) -> SyscallResult {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos() as u64;
        Ok(now)
    }

    fn log_write(_kernel: &Kernel, args: [usize; 6]) -> SyscallResult {
        let msg = with_user_buf(args[0], args[1], |bytes| {
            String::from_utf8_lossy(bytes).into_owned()
        })?;
        tracing::info!(target: "kernel", "{}", msg);
        Ok(0)
    }
}

/// Public system call entry point
pub fn syscall(
    kernel: &Kernel,
    syscall: Syscall,
    args: [usize; 6],
) -> SyscallResult {
    SyscallHandler::handle(kernel, syscall, args)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn kernel_with_caller(name: &str) -> (Kernel, TaskId) {
        let kernel = Kernel::new(KernelConfig::default()).unwrap();
        let id = kernel.spawn(name.to_string(), || {}).unwrap();
        Kernel::set_current_task(id);
        (kernel, id)
    }

    /// KRN-013 regression: `chan_send` fed caller-supplied `(ptr, len)`
    /// straight into `slice::from_raw_parts`. A bogus length became an
    /// out-of-bounds read (UB / SIGSEGV) instead of an `InvalidArg`.
    #[test]
    fn chan_send_rejects_out_of_range_buffer() {
        let kernel = Kernel::new(KernelConfig::default()).unwrap();
        let (chan_id, chan) = kernel.ipc_router().create_channel(4);
        let ch = chan_id.0 .0 as usize;

        // 16 MiB + 1: beyond the syscall buffer cap, must not be dereferenced.
        // (Matches `MAX_SYSCALL_BUF` in this module.)
        let r = syscall(
            &kernel,
            Syscall::ChanSend,
            [ch, 0x1000, 16 * 1024 * 1024 + 1, 0, 0, 0],
        );
        assert_eq!(r, Err(SyscallError::InvalidArg), "oversized len must be rejected");

        // An absurd length must be refused before any allocation or copy.
        let r = syscall(&kernel, Syscall::ChanSend, [ch, 0x1000, usize::MAX / 2, 0, 0, 0]);
        assert_eq!(r, Err(SyscallError::InvalidArg), "absurd len must be rejected");

        // Null pointer with a non-zero length.
        let r = syscall(&kernel, Syscall::ChanSend, [ch, 0, 8, 0, 0, 0]);
        assert_eq!(r, Err(SyscallError::InvalidArg), "null ptr must be rejected");

        // None of the rejected calls may have leaked into the channel.
        assert_eq!(chan.len(), 0);

        // The valid path still works end to end.
        let payload = b"hello-kernel";
        let r = syscall(
            &kernel,
            Syscall::ChanSend,
            [ch, payload.as_ptr() as usize, payload.len(), 0, 0, 0],
        );
        assert_eq!(r, Ok(0));
        assert_eq!(chan.len(), 1);
        let msg = chan.try_recv().unwrap();
        assert_eq!(msg.data, payload);
    }

    /// KRN-014 regression: `cap_create` minted whatever rights the caller
    /// asked for, so any task could hand itself `ADMIN`.
    #[test]
    fn cap_create_cannot_escalate_rights() {
        let (kernel, id) = kernel_with_caller("caller");
        let task = kernel.get_task(id).unwrap();
        // The caller's only privilege is READ on some object.
        task.lock().caps.insert(Capability::new(
            ObjId::new(),
            CapRights::READ,
            cap_tags::FS_READ,
        ));

        // Self-granting ADMIN must be refused.
        let r = syscall(
            &kernel,
            Syscall::CapCreate,
            [42, CapRights::ADMIN.0 as usize, 0, 0, 0, 0],
        );
        assert_eq!(
            r,
            Err(SyscallError::CapRights),
            "a task must not be able to grant itself rights it does not hold"
        );

        // Minting a right the caller already holds must keep working.
        let r = syscall(
            &kernel,
            Syscall::CapCreate,
            [43, CapRights::READ.0 as usize, 0, 0, 0, 0],
        );
        assert!(r.is_ok(), "minting an already-held right must succeed: {r:?}");
    }

    /// KRN-015 regression: `mem_map`/`mem_unmap` were empty bodies returning
    /// `Ok(0)` — they reported success for work that never happened.
    #[test]
    fn mem_map_is_tracked_and_unmap_is_validated() {
        let (kernel, _id) = kernel_with_caller("memuser");

        // Mapping reports the region it recorded.
        let r = syscall(&kernel, Syscall::MemMap, [0x1000, 4096, 0, 0, 0, 0]);
        assert_eq!(r, Ok(0x1000), "mem_map must report the mapped address");

        // Mapping the same region twice is an error, not a silent overwrite.
        let r = syscall(&kernel, Syscall::MemMap, [0x1000, 4096, 0, 0, 0, 0]);
        assert_eq!(r, Err(SyscallError::AlreadyExists));

        // Unmapping a region that was mapped succeeds.
        let r = syscall(&kernel, Syscall::MemUnmap, [0x1000, 4096, 0, 0, 0, 0]);
        assert_eq!(r, Ok(0));

        // Unmapping it again must fail instead of pretending success.
        let r = syscall(&kernel, Syscall::MemUnmap, [0x1000, 4096, 0, 0, 0, 0]);
        assert_eq!(
            r,
            Err(SyscallError::NotFound),
            "unmapping an unknown region must not report success"
        );

        // A zero-length mapping is invalid.
        let r = syscall(&kernel, Syscall::MemMap, [0x2000, 0, 0, 0, 0, 0]);
        assert_eq!(r, Err(SyscallError::InvalidArg));

        // A mapping larger than the task's memory limit is refused.
        let r = syscall(
            &kernel,
            Syscall::MemMap,
            [0x3000, 64 * 1024 * 1024 + 1, 0, 0, 0, 0],
        );
        assert_eq!(r, Err(SyscallError::OutOfMemory));
    }
}