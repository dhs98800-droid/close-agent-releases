//! Close-Code microkernel benchmarks
//! Run with: cargo bench -p close-microkernel

use criterion::{criterion_group, criterion_main, BatchSize, Criterion};
use close_microkernel::{
    cap_tags,
    ipc::{Chan, Message},
    kernel::{Kernel, KernelConfig},
    CapRights, CapTable, Capability, ObjId,
};
use std::sync::atomic::{AtomicUsize, Ordering};

/// Receive everything that is currently queued.
fn drain(chan: &Chan) {
    while chan.try_recv().is_some() {}
}

fn bench_channel_throughput(c: &mut Criterion) {
    const SENDS: usize = 100_000;
    // Sized to hold a whole measured iteration, so no send can be rejected.
    let chan = Chan::new(SENDS);
    let ok = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);

    c.bench_function("ipc/chan_send_100k", |b| {
        b.iter_batched(
            // KRN-026: setup is *not* timed. Starting every measured iteration
            // with an empty channel keeps all 100k sends on the success path.
            // The old bench pushed 100k messages into a 10k channel without
            // ever receiving, so ~90% of the measured work was the "channel
            // full" error path (measured: success=10000 failure=26290000).
            // BatchSize::PerIteration (not SmallInput): criterion runs all the
            // setups of a batch *before* the timed routines, so a shared
            // resource has to be reset immediately before each iteration.
            || drain(&chan),
            |_| {
                for _ in 0..SENDS {
                    if chan.send(Message::new(vec![0u8; 64])).is_ok() {
                        ok.fetch_add(1, Ordering::Relaxed);
                    } else {
                        failed.fetch_add(1, Ordering::Relaxed);
                    }
                }
            },
            BatchSize::PerIteration,
        )
    });

    let (ok, failed) = (ok.load(Ordering::Relaxed), failed.load(Ordering::Relaxed));
    eprintln!("[ipc/chan_send_100k] success={ok} failure={failed}");
    assert_eq!(
        failed, 0,
        "ipc bench is measuring the failure path again ({failed} rejected sends)"
    );
}

fn bench_cap_table_lookup(c: &mut Criterion) {
    let table = CapTable::new();
    let mut slots = Vec::new();
    for _ in 0..100 {
        slots.push(table.insert(Capability::new(
            ObjId::new(),
            CapRights::READ,
            cap_tags::FS_READ,
        )));
    }
    c.bench_function("capability/lookup_100", |b| {
        b.iter(|| {
            for slot in &slots {
                let _ = table.get(*slot);
            }
        })
    });
}

fn bench_kernel_spawn(c: &mut Criterion) {
    let ok = AtomicUsize::new(0);
    let failed = AtomicUsize::new(0);

    c.bench_function("kernel/spawn_1000", |b| {
        b.iter_batched(
            // KRN-027: setup is *not* timed. A fresh kernel with exactly 1000
            // task slots per batch means no iteration can run out of tasks and
            // start measuring rejections. The old bench reused a single kernel
            // whose limit was hit after ten iterations (measured:
            // success=10000 failure=2013000).
            || {
                Kernel::new(KernelConfig {
                    max_tasks: 1000,
                    ..KernelConfig::default()
                })
                .unwrap()
            },
            |kernel| {
                for _ in 0..1000 {
                    if kernel.spawn("bench".to_string(), || {}).is_ok() {
                        ok.fetch_add(1, Ordering::Relaxed);
                    } else {
                        failed.fetch_add(1, Ordering::Relaxed);
                    }
                }
            },
            BatchSize::PerIteration,
        )
    });

    let (ok, failed) = (ok.load(Ordering::Relaxed), failed.load(Ordering::Relaxed));
    eprintln!("[kernel/spawn_1000] success={ok} failure={failed}");
    assert_eq!(
        failed, 0,
        "spawn bench is measuring the failure path again ({failed} rejected spawns)"
    );
}

criterion_group!(
    benches,
    bench_channel_throughput,
    bench_cap_table_lookup,
    bench_kernel_spawn,
);
criterion_main!(benches);
