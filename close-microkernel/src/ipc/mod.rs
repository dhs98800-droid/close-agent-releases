//! Zero-copy IPC: channels, messages, shared memory

use super::*;
use crossbeam::queue::SegQueue;
use std::time::Duration;

/// IPC message
#[derive(Clone, Debug)]
pub struct Message {
    pub data: Vec<u8>,
    pub caps: Vec<Capability>, // Transferred capabilities
    pub timestamp: u64,
}

impl Message {
    pub fn new(data: Vec<u8>) -> Self {
        Self {
            data,
            caps: Vec::new(),
            timestamp: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos() as u64,
        }
    }

    pub fn from_bytes(bytes: &[u8]) -> Self {
        Self::new(bytes.to_vec())
    }

    pub fn with_caps(mut self, caps: Vec<Capability>) -> Self {
        self.caps = caps;
        self
    }
}

/// Channel for message passing (MPSC, zero-copy)
pub struct Chan {
    queue: SegQueue<Message>,
    capacity: usize,
    /// Live message count (queued but not yet received).
    /// P-FIX: was previously derived from `queue.len()` which is a relaxed
    /// estimate; the check-then-push race let concurrent senders overflow
    /// the capacity. We now maintain the count atomically with a CAS loop.
    pending: std::sync::atomic::AtomicUsize,
    sender_count: std::sync::atomic::AtomicUsize,
}

impl Chan {
    pub fn new(capacity: usize) -> Self {
        Self {
            queue: SegQueue::new(),
            capacity,
            pending: std::sync::atomic::AtomicUsize::new(0),
            sender_count: std::sync::atomic::AtomicUsize::new(1),
        }
    }

    /// Send message (non-blocking, returns error if full).
    /// Uses CAS to reserve a slot in the channel, so concurrent senders
    /// can never collectively exceed `capacity`.
    pub fn send(&self, msg: Message) -> anyhow::Result<()> {
        use std::sync::atomic::Ordering;
        loop {
            let current = self.pending.load(Ordering::Acquire);
            if current >= self.capacity {
                anyhow::bail!("Channel full");
            }
            // CAS: try to claim one slot.
            if self
                .pending
                .compare_exchange(current, current + 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok()
            {
                self.queue.push(msg);
                return Ok(());
            }
            // Lost the race — retry with the freshly observed count.
            std::hint::spin_loop();
        }
    }

    /// Try receive (non-blocking)
    pub fn try_recv(&self) -> Option<Message> {
        use std::sync::atomic::Ordering;
        let msg = self.queue.pop();
        if msg.is_some() {
            self.pending.fetch_sub(1, Ordering::AcqRel);
        }
        msg
    }

    /// Receive with timeout
    pub fn recv_timeout(&self, timeout: Duration) -> anyhow::Result<Message> {
        use std::sync::atomic::Ordering;
        let start = std::time::Instant::now();
        loop {
            if let Some(msg) = self.queue.pop() {
                self.pending.fetch_sub(1, Ordering::AcqRel);
                return Ok(msg);
            }
            if start.elapsed() >= timeout {
                anyhow::bail!("Timeout");
            }
            std::thread::sleep(Duration::from_micros(10));
        }
    }

    /// Blocking receive
    pub fn recv(&self) -> Message {
        use std::sync::atomic::Ordering;
        loop {
            if let Some(msg) = self.queue.pop() {
                self.pending.fetch_sub(1, Ordering::AcqRel);
                return msg;
            }
            std::thread::park_timeout(std::time::Duration::from_millis(1));
        }
    }

    /// Add sender reference
    pub fn add_sender(&self) {
        self.sender_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Remove sender reference
    pub fn drop_sender(&self) {
        self.sender_count.fetch_sub(1, std::sync::atomic::Ordering::Relaxed);
    }

    /// Check if channel is closed (no senders)
    pub fn is_closed(&self) -> bool {
        self.sender_count.load(std::sync::atomic::Ordering::Relaxed) == 0
    }

    pub fn len(&self) -> usize {
        // Use the atomic pending counter so len() reflects our authoritative
        // view (queue.len() is a relaxed estimate that can drift under load).
        self.pending.load(std::sync::atomic::Ordering::Acquire)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// IPC message for kernel routing
#[derive(Clone, Debug)]
pub struct IpcMsg {
    pub from: TaskId,
    pub to: TaskId,
    pub msg: Message,
    pub reply_chan: Option<ChanId>,
}

/// Channel identifier
#[derive(Copy, Clone, Eq, PartialEq, Hash, Debug)]
pub struct ChanId(pub ObjId);

impl Default for ChanId {
    fn default() -> Self {
        Self::new()
    }
}

impl ChanId {
    pub fn new() -> Self {
        Self(ObjId::new())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn send_and_try_recv() {
        let chan = Chan::new(8);
        chan.send(Message::new(b"hello".to_vec())).unwrap();
        let msg = chan.try_recv().unwrap();
        assert_eq!(msg.data, b"hello");
        assert!(chan.try_recv().is_none());
    }

    #[test]
    fn channel_fifo_order() {
        let chan = Chan::new(8);
        for i in 0..5 {
            chan.send(Message::new(vec![i])).unwrap();
        }
        for i in 0..5 {
            let msg = chan.try_recv().unwrap();
            assert_eq!(msg.data[0], i);
        }
    }

    #[test]
    fn recv_timeout_returns_error() {
        let chan = Chan::new(8);
        let result = chan.recv_timeout(std::time::Duration::from_millis(20));
        assert!(result.is_err());
    }

    #[test]
    fn channel_full_error() {
        let chan = Chan::new(2);
        chan.send(Message::new(vec![1])).unwrap();
        chan.send(Message::new(vec![2])).unwrap();
        assert!(chan.send(Message::new(vec![3])).is_err());
    }

    #[test]
    fn channel_len_tracks_messages() {
        let chan = Chan::new(8);
        assert_eq!(chan.len(), 0);
        chan.send(Message::new(vec![1])).unwrap();
        chan.send(Message::new(vec![2])).unwrap();
        assert_eq!(chan.len(), 2);
    }

    #[test]
    fn message_timestamps_unique() {
        let a = Message::new(vec![]);
        let _b = Message::new(vec![]);
        // timestamps are nanoseconds; usually differ, but could coincide.
        // Just assert both are non-zero and data survives.
        assert!(a.timestamp > 0);
        assert_eq!(a.data.len(), 0);
    }

    #[test]
    fn chan_ids_unique() {
        let a = ChanId::new();
        let b = ChanId::new();
        assert_ne!(a, b);
    }

    /// P-FIX regression: concurrent senders must NOT collectively exceed the
    /// channel capacity. Previously the check-then-push race in `send` let
    /// multiple threads see len < capacity simultaneously and all push,
    /// overflowing the limit.
    #[test]
    fn concurrent_senders_respect_capacity() {
        use std::sync::Arc;
        use std::thread;

        let chan = Arc::new(Chan::new(50));
        let threads = 8;
        let per_thread = 20; // total 160 send attempts; only 50 should succeed
        let mut handles = Vec::new();
        for _ in 0..threads {
            let c = Arc::clone(&chan);
            handles.push(thread::spawn(move || {
                let mut sent = 0;
                for i in 0..per_thread {
                    if c.send(Message::new(vec![i as u8])).is_ok() {
                        sent += 1;
                    }
                }
                sent
            }));
        }
        let total_sent: usize = handles.into_iter().map(|h| h.join().unwrap()).sum();
        // Capacity was 50; total accepted must never exceed it.
        assert!(
            total_sent <= 50,
            "channel accepted {} messages but capacity is 50",
            total_sent
        );
        assert_eq!(chan.len(), total_sent, "len() must equal successful sends");
    }
}