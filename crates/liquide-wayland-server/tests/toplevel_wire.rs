#![cfg(target_os = "linux")]

use std::{
    io::Write,
    os::{fd::AsFd, unix::net::UnixStream},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use liquide_wayland_server::toplevel_wire::ToplevelWire;
use wayland_client::{
    Connection, Dispatch, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{
        wl_buffer, wl_callback, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
    },
};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

#[derive(Default)]
struct Guest {
    configured: bool,
    released: bool,
    presented_at: Option<u32>,
}

wayland_client::delegate_noop!(Guest: ignore wl_compositor::WlCompositor);
wayland_client::delegate_noop!(Guest: ignore wl_shm::WlShm);
wayland_client::delegate_noop!(Guest: ignore wl_shm_pool::WlShmPool);
wayland_client::delegate_noop!(Guest: ignore wl_surface::WlSurface);
wayland_client::delegate_noop!(Guest: ignore xdg_toplevel::XdgToplevel);

impl Dispatch<wl_registry::WlRegistry, GlobalListContents> for Guest {
    fn event(
        _: &mut Self,
        _: &wl_registry::WlRegistry,
        _: wl_registry::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Guest {
    fn event(
        _: &mut Self,
        proxy: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            proxy.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Guest {
    fn event(
        state: &mut Self,
        proxy: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            proxy.ack_configure(serial);
            state.configured = true;
        }
    }
}

impl Dispatch<wl_buffer::WlBuffer, ()> for Guest {
    fn event(
        state: &mut Self,
        _: &wl_buffer::WlBuffer,
        event: wl_buffer::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_buffer::Event::Release = event {
            state.released = true;
        }
    }
}

impl Dispatch<wl_callback::WlCallback, ()> for Guest {
    fn event(
        state: &mut Self,
        _: &wl_callback::WlCallback,
        event: wl_callback::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { callback_data } = event {
            state.presented_at = Some(callback_data);
        }
    }
}

#[test]
fn accepts_configured_client_pixels_and_waits_for_current_frame_ack() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("liquide-client");
    let mut transport = ToplevelWire::bind(&socket).unwrap();
    let (committed, inspect) = mpsc::channel();
    let (ack_result, ack) = mpsc::channel();
    let guest = thread::spawn(move || {
        let connection = Connection::from_socket(UnixStream::connect(socket).unwrap()).unwrap();
        let (globals, mut queue) = registry_queue_init::<Guest>(&connection).unwrap();
        let q = queue.handle();
        let mut state = Guest::default();
        let compositor: wl_compositor::WlCompositor = globals.bind(&q, 1..=1, ()).unwrap();
        let shm: wl_shm::WlShm = globals.bind(&q, 1..=1, ()).unwrap();
        let shell: xdg_wm_base::XdgWmBase = globals.bind(&q, 1..=1, ()).unwrap();
        let surface = compositor.create_surface(&q, ());
        let xdg = shell.get_xdg_surface(&surface, &q, ());
        let top = xdg.get_toplevel(&q, ());
        surface.commit();
        queue.roundtrip(&mut state).unwrap();
        assert!(state.configured);

        let mut file = tempfile::tempfile().unwrap();
        file.write_all(&0x8010_2030u32.to_ne_bytes()).unwrap();
        let pool = shm.create_pool(file.as_fd(), 4, &q, ());
        let buffer = pool.create_buffer(0, 1, 1, 4, wl_shm::Format::Argb8888, &q, ());
        // Buffer owns a reference to the pool even after the protocol pool is gone.
        pool.destroy();
        surface.attach(Some(&buffer), 0, 0);
        surface.frame(&q, ());
        surface.damage(0, 0, 1, 1);
        surface.commit();
        queue.roundtrip(&mut state).unwrap();
        assert!(state.released);
        assert!(state.presented_at.is_none());
        committed.send(()).unwrap();

        // A stale presenter must not complete this callback.
        assert_eq!(ack.recv_timeout(Duration::from_secs(5)).unwrap(), 1);
        queue.roundtrip(&mut state).unwrap();
        assert!(state.presented_at.is_none());
        committed.send(()).unwrap();

        assert_eq!(ack.recv_timeout(Duration::from_secs(5)).unwrap(), 2);
        queue.roundtrip(&mut state).unwrap();
        assert_eq!(state.presented_at, Some(99));
        surface.attach(None, 0, 0);
        surface.commit();
        queue.roundtrip(&mut state).unwrap();
        committed.send(()).unwrap();
        assert_eq!(ack.recv_timeout(Duration::from_secs(5)).unwrap(), 3);
        buffer.destroy();
        top.destroy();
        xdg.destroy();
        surface.destroy();
        queue.roundtrip(&mut state).unwrap();
    });

    let mut wire = ToplevelWire::default();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut stage = 0;
    while !guest.is_finished() && Instant::now() < deadline {
        transport.dispatch(&mut wire).unwrap();
        if inspect.try_recv().is_ok() {
            stage += 1;
            let (revision, pixels) = wire.frame();
            match stage {
                1 => {
                    let p = pixels.unwrap();
                    assert_eq!(
                        (p.width, p.height, p.bgra.as_slice()),
                        (1, 1, [0x30, 0x20, 0x10, 0x80].as_slice())
                    );
                    wire.presented(revision.wrapping_sub(1), 65);
                }
                2 => wire.presented(revision, 99),
                3 => assert!(pixels.is_none()),
                _ => panic!("unexpected client progress"),
            }
            ack_result.send(stage).unwrap();
        }
        thread::sleep(Duration::from_millis(1));
    }
    drop(transport);
    guest.join().unwrap();
    assert_eq!(stage, 3);
}
