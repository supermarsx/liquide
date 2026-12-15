# Local Windows input-to-photon target

**Target: p95 ≤ 10 ms from physical input to the first changed pixels at the measurement point.** Measure the CPU-only renderer separately from GPU-assisted modes. Initial reference workload: 1920×1080 at 240 Hz on a local Windows display (not RDP). Record the machine, mouse polling rate, display mode, refresh rate, and sensor position. At 60 Hz one refresh period already takes 16.67 ms; a render time or FPS number is not a display-latency measurement.

## Measure on actual hardware

1. Build the optimized `liquid-session` binary. Open a local Windows session and run with the CPU-only backend, including the uncapped comparison below. Repeat with the usual settings to quantify pacing overhead. Do not mix refresh rates between runs.
2. Use an input trigger and a luminance sensor at a fixed screen location ([measurement example](https://developer.nvidia.com/nvidia-latency-display-analysis-tool)). For clicks, measure button closure to a visible response such as menu opening, not cursor motion. For drag/resize, start with the button held and measure a repeatable physical mouse movement to the first visible motion of the affected window edge, not the mouse pointer. Use opaque and normal glass windows as separate cases.
3. Warm up each case, then record at least 200 samples per case with varied timing relative to scanout. Report p50, p95, and worst observed, plus the number of unobserved responses/timeouts. Do not silently drop missed responses or combine different interactions into one percentile. A test passes only if each tested case meets the target with no missed responses. Run the final optical measurement with per-frame debug logging off.

## Attribute the gap

Run the same cases separately with diagnostics enabled:

```powershell
cargo build --locked --release -p liquide-session
$env:RUST_LOG = "debug"
.\target\release\liquid-session.exe --cpu-only --width 1920 --height 1080 --fps-cap 0 --debug-perf
```

The `frame presented (threaded)` diagnostic exposes:

- `submit_to_dequeue_ms`: render job enqueue to completed frame observed by the main thread. Includes render work and waiting for dequeue; it excludes input dispatch and scene preparation before enqueue.
- `tile_encode_ms`: tile encoding and any sink forwarding before local presentation.
- `present_ms`: platform present path and immediate feedback poll, not display scanout.
- `submit_to_present_return_ms`: software pipeline from enqueue until the present path returns. Only use records with `has_window=true` to investigate local presentation. This is not click-to-photon.

If drag still spends most of its time drawing, compare how often the retained window move path engages for opaque versus glass windows. If tile preparation or platform queueing is expensive, profile that separately before trading away visual effects. The previous [1080p reconstruction A/B](https://github.com/supermarsx/liquide/actions/runs/49645480524) isolates renderer work and does not qualify as an optical baseline or a live-drag test.
