//! Opt-in Windows software-presentation microbenchmark. Not an optical test.

use super::{DesktopCompositor, Duration, Instant, NativeWindowParams, PlatformBackend, Rect, RenderMsg};
use crate::desktop::render_thread::fast_path_engagement;
use liquide_compositor::geometry::Point;
use liquide_input::mouse::{ButtonState, MouseButton, MouseEvent};
use liquide_platform::{PlatformEvent, Win32Platform};
use liquide_shell::HitZone;

fn milliseconds(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1_000.0
}

#[test]
#[ignore = "requires a native Windows desktop; run alone with --nocapture"]
fn native_windows_latency_bench() {
    let _ = tracing_subscriber::fmt()
        .with_ansi(false)
        .without_time()
        .with_env_filter("liquide_session::desktop=info,liquide_session::desktop::render_thread=debug")
        .try_init();

    let mut platform = Win32Platform::new_software_present().expect("native Windows GDI backend");
    platform.set_remote_session_override(Some(false));
    let handle = platform
        .window_host()
        .create_window(NativeWindowParams {
            title: "LiquiDE latency benchmark".into(),
            geometry: Rect::new(0.0, 0.0, 1920.0, 1080.0),
            window_type: "desktop".into(),
            parent: None,
            app_id: "com.liquide.test.latency".into(),
        })
        .expect("native benchmark window");
    while platform.poll_event().is_some() {}

    let mut desktop = DesktopCompositor::new(1920, 1080);
    let tile_output = std::env::var("LIQUIDE_BENCH_TILES").as_deref() == Ok("pull");
    desktop.set_remote_tile_output_enabled(tile_output);
    desktop.set_fps_cap(0);
    desktop.set_debug_perf(true);
    desktop.window_handle = Some(handle);
    desktop.loading = false;
    desktop.cursor.use_hardware = platform.set_cursor_shape(handle, "default");
    desktop.shell.open_window("Behind left", Rect::new(100.0, 190.0, 550.0, 440.0));
    desktop.shell.open_window("Behind right", Rect::new(830.0, 390.0, 650.0, 490.0));
    let target = desktop.shell.open_window("Interactive", Rect::new(430.0, 260.0, 680.0, 510.0));
    println!("BENCH_SETTINGS theme={} alpha={} dimensions=1920x1080 remote_tiles={tile_output}",
        std::env::var("LIQUIDE_THEME").unwrap_or_default(),
        desktop.shell.theme().window_content_background.a);
    desktop.tick();
    desktop.render_frame_sync(&mut platform);
    assert!(desktop.wait_for_present_ready(&mut platform, "benchmark warm up"));
    desktop.spawn_render_thread();

    for (name, resize) in [("move", false), ("resize", true)] {
        let initial = desktop.shell.window(target).unwrap().bounds;
        let grab = if resize {
            Point::new(initial.x + initial.width - 1.0, initial.y + initial.height - 1.0)
        } else {
            Point::new(initial.x + 120.0, initial.y + 12.0)
        };
        let started = if resize {
            desktop.shell.begin_resize_drag(target, HitZone::ResizeBottomRight, grab)
        } else {
            desktop.shell.begin_move_drag(target, grab)
        };
        assert!(started);

        let pointer = |event| PlatformEvent::MouseInput { handle, event };
        let mut counters_before = fast_path_engagement();
        for index in 0..64 {
            let zigzag = ((index * 5) % 12) as f32 * 8.0;
            let (x, y) = (grab.x + 8.0 + zigzag, grab.y + 5.0 + zigzag);
            if index == 16 {
                counters_before = fast_path_engagement();
            }
            println!("BENCH_BEGIN case={name} sample={index} keep={}", index >= 16);
            let input_at = Instant::now();
            let old_bounds = desktop.shell.window(target).unwrap().bounds;
            desktop.dispatch_platform_event(&mut platform, pointer(MouseEvent::Move { x, y }));
            let new_bounds = desktop.shell.window(target).unwrap().bounds;
            assert_ne!(old_bounds, new_bounds, "fixture did not move or resize");
            assert!(desktop.dirty, "event did not schedule a desktop render");
            let before_hash = desktop.last_presented_content_hash;
            let before_submit = Instant::now();
            desktop.submit_render();
            let after_submit = Instant::now();
            assert!(desktop.render_in_flight, "render job not sent");
            desktop.dirty = false;
            let deadline = Instant::now() + Duration::from_secs(3);
            let presented = loop {
                if desktop.try_present(&mut platform) {
                    break true;
                }
                assert!(Instant::now() < deadline, "render timed out");
                if !desktop.render_in_flight {
                    if desktop.dirty {
                        // Same glyph-fill resubmission as the desktop event loop.
                        desktop.submit_render();
                        desktop.dirty = false;
                    } else {
                        // No changed pixels reached GDI. Preserve this as a miss,
                        // even though the window's geometry actually changed.
                        break false;
                    }
                }
                std::thread::yield_now();
            };
            let returned = Instant::now();
            let changed = presented && desktop.last_presented_content_hash != before_hash;
            assert!(changed, "{name} sample {index}: moved geometry did not reach GDI");
            let snapshot = desktop.last_presented_frame.as_ref().unwrap();
            let x = (new_bounds.x + new_bounds.width / 2.0).round() as usize;
            let y = new_bounds.y.round() as usize + 1;
            assert!(x < snapshot.width as usize && y < snapshot.height as usize);
            let offset = y * snapshot.stride as usize + x * 4;
            assert_eq!(
                &snapshot.pixels[offset..offset + 4],
                &[255, 192, 77, 255],
                "{name} sample {index}: outline missing at the new top edge"
            );
            println!(
                "BENCH_END changed={changed} dispatch_ms={:.4} submit_cpu_ms={:.4} dispatch_to_return_ms={:.4}",
                milliseconds(before_submit.duration_since(input_at)),
                milliseconds(after_submit.duration_since(before_submit)),
                milliseconds(returned.duration_since(input_at)),
            );
            while platform.poll_event().is_some() {}
        }
        let after = fast_path_engagement();
        println!(
            "BENCH_PATH case={name} blit={} establish={} skeleton={} scene_diff={}",
            after.blit_move - counters_before.blit_move,
            after.blit_establish - counters_before.blit_establish,
            after.blit_skeleton - counters_before.blit_skeleton,
            after.scene_diff - counters_before.scene_diff,
        );
        desktop.dispatch_platform_event(&mut platform, pointer(MouseEvent::Button {
            button: MouseButton::Left,
            state: ButtonState::Released,
            x: grab.x + 20.0,
            y: grab.y + 17.0,
        }));
        assert!(desktop.shell.dragged_window().is_none());
    }

    assert_eq!(
        !desktop.drain_encoded_batches().is_empty(),
        tile_output,
        "the live encoding gate did not match the requested transport mode"
    );
    desktop.render_tx.as_ref().unwrap().send(RenderMsg::Shutdown).unwrap();
    desktop.render_thread.take().unwrap().join().unwrap();
    platform.window_host().destroy_window(handle).unwrap();
}
