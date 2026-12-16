//! Own the experimental Wayland guest as a window inside the Linux dev desktop.

use std::{io, os::unix::fs::MetadataExt, path::Path, sync::Arc, time::Instant};

use liquide_compositor::{
    geometry::Rect,
    pixel::PixelFormat,
    scene::{SceneNode, SceneNodeKind, SurfaceBuffer},
};
use liquide_shell::WindowId;
use liquide_wayland_server::{toplevel_wire::ToplevelWire, wire::WaylandTransport};

use super::DesktopCompositor;

pub(super) struct NestedWayland {
    transport: WaylandTransport<ToplevelWire>,
    wire: ToplevelWire,
    window: Option<WindowId>,
    revision: u64,
    presented: Option<u64>,
    suppress_until_unmap: bool,
    epoch: Instant,
}

impl DesktopCompositor {
    /// Opt in to one experimental Wayland client on a private socket.
    pub fn bind_nested_wayland(&mut self, socket: &Path) -> io::Result<()> {
        let parent = socket.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                "expected private socket directory",
            )
        })?;
        let info = parent.symlink_metadata()?;
        // SAFETY: geteuid has no arguments and returns a scalar.
        let uid = unsafe { libc::geteuid() };
        if !socket.is_absolute() || !info.is_dir() || info.uid() != uid || info.mode() & 0o077 != 0
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "Wayland socket requires an absolute path in a private directory owned by this user",
            ));
        }
        let transport = ToplevelWire::bind(socket)?;
        self.nested_wayland = Some(NestedWayland {
            transport,
            wire: ToplevelWire::default(),
            window: None,
            revision: 0,
            presented: None,
            suppress_until_unmap: false,
            epoch: Instant::now(),
        });
        Ok(())
    }

    pub(super) fn poll_nested_wayland(&mut self) {
        let Some(nested) = &mut self.nested_wayland else {
            return;
        };
        if let Err(error) = nested.transport.dispatch(&mut nested.wire) {
            tracing::warn!(%error, "stopping experimental Wayland adapter after transport error");
            if let Some(wid) = nested.window {
                let _ = self.shell.close_window(wid);
            }
            self.nested_wayland = None;
            self.mark_full_dirty();
            return;
        }
        if nested
            .window
            .is_some_and(|wid| self.shell.window(wid).is_err())
        {
            nested.window = None;
            nested.suppress_until_unmap = true;
            nested.wire.request_close();
        }
        let (revision, pixels) = nested.wire.frame();
        if revision == nested.revision {
            return;
        }
        nested.revision = revision;
        match pixels {
            None => {
                if let Some(wid) = nested.window.take() {
                    let _ = self.shell.close_window(wid);
                }
                nested.suppress_until_unmap = false;
            }
            Some(_) if nested.suppress_until_unmap => return,
            Some(pixels) => {
                let wid = *nested.window.get_or_insert_with(|| {
                    self.shell.open_window(
                        "Nested Wayland",
                        Rect::new(
                            72.0,
                            76.0,
                            pixels.width.max(160) as f32,
                            pixels.height as f32 + 42.0,
                        ),
                    )
                });
                let mut bgra = pixels.bgra.clone();
                // The ordinary window-surface blitter fast-paths opaque BGRA.
                // Flatten premultiplied guest pixels onto this probe's solid
                // content backing once per commit; don't blend them twice or
                // change alpha treatment for other shell surfaces.
                for pixel in bgra.chunks_exact_mut(4) {
                    let remaining = 255 - u16::from(pixel[3]);
                    let backing = ((32 * remaining + 127) / 255) as u8;
                    for channel in &mut pixel[..3] {
                        *channel = channel.saturating_add(backing);
                    }
                    pixel[3] = 255;
                }
                self.shell.set_external_surface_buffer(
                    wid,
                    SurfaceBuffer {
                        pixels: Arc::new(bgra),
                        width: pixels.width,
                        height: pixels.height,
                        stride: pixels.width * 4,
                        format: PixelFormat::Bgra8,
                    },
                );
            }
        }
        self.mark_full_dirty();
    }

    pub(super) fn nested_scene_revision(&self, scene: &SceneNode, dragging: bool) -> Option<u64> {
        fn includes(node: &SceneNode, wid: WindowId) -> bool {
            node.properties.visible
                && node.properties.opacity > 0.0
                && (matches!(&node.kind, SceneNodeKind::Surface { surface_id, buffer: Some(_) } if *surface_id == wid.0)
                    || node.children.iter().any(|child| includes(child, wid)))
        }
        let nested = self.nested_wayland.as_ref()?;
        let wid = nested.window?;
        if dragging || nested.presented == Some(nested.revision) || !includes(scene, wid) {
            return None;
        }
        Some(nested.revision)
    }

    pub(super) fn nested_needs_present(&self, revision: Option<u64>) -> bool {
        self.nested_wayland
            .as_ref()
            .is_some_and(|nested| revision == Some(nested.revision) && revision != nested.presented)
    }

    pub(super) fn note_nested_present(&mut self, revision: Option<u64>) {
        if !self.nested_needs_present(revision) {
            return;
        }
        if let (Some(nested), Some(revision)) = (&mut self.nested_wayland, revision) {
            nested
                .wire
                .presented(revision, nested.epoch.elapsed().as_millis() as u32);
            nested.presented = Some(revision);
        }
    }
}
