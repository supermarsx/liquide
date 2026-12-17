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
    let width: u32 = std::env::var("LIQUIDE_BENCH_WIDTH").unwrap().parse().unwrap();
    let height: u32 = std::env::var("LIQUIDE_BENCH_HEIGHT").unwrap().parse().unwrap();
    assert!(matches!((width, height), (3840, 2160) | (7680, 4320)));
    {
        use liquide_compositor::pixel::Color;
        use liquide_renderer_cpu::effects::{BoxShadow, ShadowParams};
        for (case, rect, spread, blur, offset, radius, clip) in [
            ("resize", Rect::new(430.25, 260.125, 1907.75, 1216.625), 2.0, 12, 4.0, 12.625, None),
            ("partial", Rect::new(430.375, 260.5, 1907.25, 1216.75), 0.0, 1, 0.0, 12.25,
             Some(Rect::new(685.25, 205.5, 751.0, 1165.0))),
            ("edge", Rect::new(-95.0, -117.0, 640.0, 400.0), 2.0, 2, 0.0, 6.0, None),
        ] {
            let previous = liquide_renderer_cpu::rasterizer::set_write_scissor(clip);
            let mask = BoxShadow::generate_shadow_mask(width, height, &ShadowParams {
                surface_rect: rect, corner_radius: radius, spread, blur_radius: blur,
                offset_x: offset, offset_y: offset, shadow_color: Color::new(9, 47, 239, 177),
            }).expect("diagnostic shadow fixture");
            liquide_renderer_cpu::rasterizer::set_write_scissor(previous);
            let hash = mask.pixels.iter().fold(0xcbf29ce484222325_u64, |hash, &byte| {
                (hash ^ u64::from(byte)).wrapping_mul(0x100000001b3)
            });
            println!("BENCH_SHADOW_HASH case={case} x={} y={} w={} h={} hash={hash:016x}",
                mask.x0, mask.y0, mask.width, mask.height);
        }
    }
    let scale = width as f32 / 1920.0;
    let scaled = |x, y, w, h| Rect::new(x * scale, y * scale, w * scale, h * scale);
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
            geometry: Rect::new(0.0, 0.0, width as f32, height as f32),
            window_type: "desktop".into(),
            parent: None,
            app_id: "com.liquide.test.latency".into(),
        })
        .expect("native benchmark window");
    while platform.poll_event().is_some() {}

    let mut desktop = DesktopCompositor::new(width, height);
    // Same renderer in both variants; compare tile encoder enabled versus local-only.
    let remote_tiles = std::env::var_os("LIQUIDE_BENCH_CARDINAL_REFERENCE").is_some();
    desktop.set_remote_tile_output_enabled(remote_tiles);
    println!("BENCH_TILE_MODE enabled={remote_tiles}");
    desktop.set_fps_cap(0);
    desktop.set_debug_perf(false);
    desktop.window_handle = Some(handle);
    desktop.loading = false;
    desktop.cursor.use_hardware = platform.set_cursor_shape(handle, "default");
    desktop.shell.open_window("Behind left", scaled(100.0, 190.0, 550.0, 440.0));
    desktop.shell.open_window("Behind right", scaled(830.0, 390.0, 650.0, 490.0));
    let target = desktop.shell.open_window("Interactive", scaled(430.0, 260.0, 680.0, 510.0));
    println!("BENCH_SETTINGS theme={} alpha={} dimensions={}x{}",
        std::env::var("LIQUIDE_THEME").unwrap_or_default(),
        desktop.shell.theme().window_content_background.a, width, height);
    desktop.tick();
    let startup = Instant::now();
    desktop.render_frame_sync(&mut platform);
    assert!(desktop.wait_for_present_ready(&mut platform, "benchmark warm up"));
    println!("BENCH_STARTUP dimensions={width}x{height} sync_present_ms={:.4}", milliseconds(startup.elapsed()));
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
        for index in 0..32 {
            let zigzag = ((index * 5) % 12) as f32 * 8.0;
            let (x, y) = (grab.x + 8.0 + zigzag, grab.y + 5.0 + zigzag);
            if index == 8 {
                counters_before = fast_path_engagement();
            }
            println!("BENCH_BEGIN case={name} sample={index} keep={}", index >= 8);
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
            let deadline = Instant::now() + Duration::from_secs(20);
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

    desktop.render_tx.as_ref().unwrap().send(RenderMsg::Shutdown).unwrap();
    desktop.render_thread.take().unwrap().join().unwrap();
    platform.window_host().destroy_window(handle).unwrap();
}
