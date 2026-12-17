//! Narrow software benchmark: identical 4K CPU pixels with two held snapshots.
use std::hint::black_box;
use std::sync::Arc;
use std::time::Instant;

use liquide_compositor::damage::{DamageClass, DamageSet, DamageTile};
use liquide_compositor::framebuffer::FrameBuffer;
use liquide_compositor::pixel::{Color, PixelFormat};
use liquide_session::desktop::FrameSnapshotRecycler;

fn main() {
    let label = std::env::args().nth(1).expect("baseline or candidate");
    let mut samples = Vec::new();
    let mut shared = 0;
    for sample in 0..31 {
        let mut frame = FrameBuffer::new(3840, 2160, PixelFormat::Bgra8);
        let mut recycler = FrameSnapshotRecycler::default();
        frame.clear(Color::new(4, 17, 29, 255));
        let full = DamageSet::full(64, 60, 34, DamageClass::UiPrimitive);
        let held_a = recycler.snapshot(&frame, &full);
        frame.set_pixel(7, 7, Color::new(99, 34, 17, 255));
        let mut cursor = DamageSet::new(64);
        cursor.add(DamageTile {
            x: 0,
            y: 0,
            class: DamageClass::CursorOnly,
        });
        let held_b = recycler.snapshot(&frame, &cursor);
        let empty = DamageSet::new(64);
        let start = Instant::now();
        let same = black_box(recycler.snapshot(black_box(&frame), black_box(&empty)));
        let elapsed = start.elapsed().as_nanos();
        black_box(&held_a);
        assert_eq!(held_b.as_slice(), same.as_slice());
        if sample != 0 {
            samples.push(elapsed);
            shared += usize::from(Arc::ptr_eq(&held_b, &same));
        }
    }
    samples.sort_unstable();
    println!(
        "snapshot_copy label={label} samples={} shared={} p50_ns={} p95_ns={}",
        samples.len(),
        shared,
        samples[samples.len() / 2],
        samples[28],
    );
}
