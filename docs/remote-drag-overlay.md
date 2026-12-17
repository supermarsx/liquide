# Client-rendered drag feedback (prototype)

The first slice draws a one-pixel window drag outline on the viewer. It does not replace the app pixels or grant the viewer authority over window position, focus or z-order. The existing pixel stream stays the default. The current patch only implements the client overlay geometry/state; it does not change transport, server rendering or native presentation.

## Integration gates

1. Negotiate support before emitting updates. Use the existing authenticated session and a bounded reliable stream for absolute set/clear state. Bind state to a fresh view generation on connection, resize, or coordinate-space change; reject stale updates and clear the overlay on disconnect/capability loss. Do not have the receiver wait for a missing sequence.
2. In the viewer, composite the clipped strips above decoded pixels without writing into the stream buffer. Invalidate the previous and current strips. Attach the outline to the matching output transform. If adding immediate input prediction later, anchor it to the latest authoritative update and never predict authority or a final drop.
3. For equipped viewers, omit the outline from their pixel base only after verifying that the remote stream can exclude that layer independently of local presentation and legacy viewers. The current tile encoder consumes a rendered framebuffer, so dropping tiles indiscriminately could lose app pixels. If separate presentation isn't available, retain the pixel fallback.
4. Benchmark same 8K drag replay with and without that path: total wire bytes (including pixel handoff and recovery), server encoding time, viewer CPU, and input-to-visible latency. Include resize, viewport scaling, dropped/late tail, disconnect/reconnect, and a legacy peer. End-to-end reductions are not established by the geometry tests.

For the next phase, cached window surfaces can move by placement updates rather than resending app pixels whenever the position changes. That requires explicit surface identity/content generations and invalidation on resize, not just extending the outline message.
