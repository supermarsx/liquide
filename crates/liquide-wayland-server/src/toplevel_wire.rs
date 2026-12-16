//! Experimental single-toplevel Wayland protocol adapter.
//! Not installed by the desktop launcher; the nested host must own the socket
//! and explicitly acknowledge frames after presenting them.

use std::{
    fs::File,
    io,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use wayland_protocols::xdg::shell::server::{
    xdg_popup, xdg_positioner, xdg_surface, xdg_toplevel, xdg_wm_base,
};
use wayland_server::{
    Client, DataInit, Dispatch, DisplayHandle, GlobalDispatch, New, Resource, WEnum,
    backend::{ClientId, ObjectId},
    protocol::{wl_buffer, wl_callback, wl_compositor, wl_region, wl_shm, wl_shm_pool, wl_surface},
};

use crate::{
    client_pixels::{CpuSurfacePixels, ShmBufferLayout, ShmPixelFormat},
    toplevel_mapping::{Attachment, Commit, ToplevelMapping},
    wire::WaylandTransport,
};

const MAX_CALLBACKS: usize = 32;
const MAX_SHM_POOLS: usize = 16;
const MAX_POOL_BYTES: u64 = 128 * 1024 * 1024;

#[derive(Default)]
pub struct ToplevelWire {
    surface: Option<Surface>,
    serial: u32,
    revision: u64,
    pools: Vec<std::sync::Weak<Pool>>,
}

#[derive(Default)]
struct Surface {
    id: Option<ObjectId>,
    xdg: Option<xdg_surface::XdgSurface>,
    role_taken: bool,
    toplevel: Option<xdg_toplevel::XdgToplevel>,
    mapping: ToplevelMapping,
    attach: Option<Option<(wl_buffer::WlBuffer, Buffer)>>,
    pixels: Option<CpuSurfacePixels>,
    pending: Vec<wl_callback::WlCallback>,
    committed: Vec<wl_callback::WlCallback>,
}

struct Pool {
    file: File,
    len: AtomicU64,
}

#[derive(Clone)]
struct Buffer {
    pool: Arc<Pool>,
    layout: ShmBufferLayout,
}

impl ToplevelWire {
    pub fn bind(path: &Path) -> io::Result<WaylandTransport<Self>> {
        let wire = WaylandTransport::<Self>::bind(path)?;
        let h = wire.handle();
        h.create_global::<Self, wl_compositor::WlCompositor, _>(1, ());
        h.create_global::<Self, wl_shm::WlShm, _>(1, ());
        h.create_global::<Self, xdg_wm_base::XdgWmBase, _>(1, ());
        Ok(wire)
    }

    /// The revision also changes on unmap or destruction so the host can clear
    /// its own window content. The host must not cache a shared-memory fd.
    pub fn frame(&self) -> (u64, Option<&CpuSurfacePixels>) {
        (
            self.revision,
            self.surface.as_ref().and_then(|s| s.pixels.as_ref()),
        )
    }

    /// Complete only callbacks for the current committed revision after the
    /// consumer has presented it. A stale completion is not an acknowledgment.
    pub fn presented(&mut self, revision: u64, monotonic_ms: u32) {
        if revision != self.revision {
            return;
        }
        if let Some(surface) = self.surface.as_mut().filter(|s| s.pixels.is_some()) {
            for callback in surface.committed.drain(..) {
                callback.done(monotonic_ms);
            }
        }
    }

    /// Deliver the shell's close request to the owning client.
    pub fn request_close(&self) {
        if let Some(top) = self
            .surface
            .as_ref()
            .and_then(|surface| surface.toplevel.as_ref())
        {
            top.close();
        }
    }

    fn remove_role(&mut self, id: &ObjectId) {
        let Some(s) = self.surface.as_mut().filter(|s| s.id.as_ref() == Some(id)) else {
            return;
        };
        s.mapping = ToplevelMapping::default();
        s.toplevel = None;
        s.attach = None;
        if s.pixels.take().is_some() {
            self.revision = self.revision.wrapping_add(1);
        }
    }
}

macro_rules! global {
    ($ty:ty, $init:expr) => {
        impl GlobalDispatch<$ty, ()> for ToplevelWire {
            fn bind(
                _: &mut Self,
                _: &DisplayHandle,
                _: &Client,
                resource: New<$ty>,
                _: &(),
                data: &mut DataInit<'_, Self>,
            ) {
                let resource = data.init(resource, ());
                ($init)(resource);
            }
        }
    };
}
global!(wl_compositor::WlCompositor, |_| {});
global!(xdg_wm_base::XdgWmBase, |_| {});
global!(wl_shm::WlShm, |shm: wl_shm::WlShm| {
    shm.format(wl_shm::Format::Argb8888);
    shm.format(wl_shm::Format::Xrgb8888);
});

macro_rules! requests {
    ($ty:ty, $ut:ty, |$state:ident, $obj:ident, $req:ident, $data:ident, $init:ident| $body:block) => {
        impl Dispatch<$ty, $ut> for ToplevelWire {
            #[allow(unused_variables)]
            fn request($state: &mut Self, _: &Client, $obj: &$ty, $req: <$ty as Resource>::Request, $data: &$ut, _: &DisplayHandle, $init: &mut DataInit<'_, Self>) $body
        }
    };
}

requests!(
    wl_compositor::WlCompositor,
    (),
    |state, obj, req, data, init| {
        match req {
            wl_compositor::Request::CreateSurface { id } => {
                if state.surface.is_some() {
                    init.post_error(id, 0u32, "experimental adapter accepts one surface");
                    return;
                }
                let surface = init.init(id, ());
                state.surface = Some(Surface {
                    id: Some(surface.id()),
                    ..Surface::default()
                });
            }
            wl_compositor::Request::CreateRegion { id } => {
                init.init(id, ());
            }
            _ => {}
        }
    }
);
requests!(wl_region::WlRegion, (), |state, obj, req, data, init| {});
requests!(
    wl_callback::WlCallback,
    (),
    |state, obj, req, data, init| {}
);
requests!(
    wl_buffer::WlBuffer,
    Buffer,
    |state, obj, req, data, init| {}
);
requests!(
    xdg_positioner::XdgPositioner,
    (),
    |state, obj, req, data, init| {}
);
requests!(xdg_popup::XdgPopup, (), |state, obj, req, data, init| {});

requests!(wl_shm::WlShm, (), |state, obj, req, data, init| {
    if let wl_shm::Request::CreatePool { id, fd, size } = req {
        state.pools.retain(|p| p.strong_count() != 0);
        let file = File::from(fd);
        let len = size.max(0) as u64;
        if len == 0
            || len > MAX_POOL_BYTES
            || state.pools.len() >= MAX_SHM_POOLS
            || !file.metadata().is_ok_and(|m| m.is_file() && m.len() >= len)
        {
            init.post_error(id, wl_shm::Error::InvalidFd, "unusable shared-memory pool");
            return;
        }
        let pool = Arc::new(Pool {
            file,
            len: AtomicU64::new(len),
        });
        state.pools.push(Arc::downgrade(&pool));
        init.init(id, pool);
    }
});
requests!(
    wl_shm_pool::WlShmPool,
    Arc<Pool>,
    |state, obj, req, data, init| {
        match req {
            wl_shm_pool::Request::CreateBuffer {
                id,
                offset,
                width,
                height,
                stride,
                format,
            } => {
                let format = match format {
                    WEnum::Value(wl_shm::Format::Argb8888) => ShmPixelFormat::Argb8888,
                    WEnum::Value(wl_shm::Format::Xrgb8888) => ShmPixelFormat::Xrgb8888,
                    _ => {
                        init.post_error(
                            id,
                            wl_shm::Error::InvalidFormat,
                            "unsupported shared-memory format",
                        );
                        return;
                    }
                };
                let layout = ShmBufferLayout {
                    offset,
                    width,
                    height,
                    stride,
                    format,
                };
                init.init(
                    id,
                    Buffer {
                        pool: Arc::clone(data),
                        layout,
                    },
                );
            }
            wl_shm_pool::Request::Resize { size } => {
                let len = size.max(0) as u64;
                if len < data.len.load(Ordering::Relaxed)
                    || len > MAX_POOL_BYTES
                    || !data.file.metadata().is_ok_and(|m| m.len() >= len)
                {
                    obj.post_error(
                        wl_shm::Error::InvalidFd,
                        "unusable new shared-memory pool extent",
                    );
                } else {
                    data.len.store(len, Ordering::Relaxed);
                }
            }
            _ => {}
        }
    }
);

requests!(xdg_wm_base::XdgWmBase, (), |state, obj, req, data, init| {
    match req {
        xdg_wm_base::Request::CreatePositioner { id } => {
            init.init(id, ());
        }
        xdg_wm_base::Request::GetXdgSurface { id, surface } => {
            let Some(s) = state.surface.as_mut().filter(|s| {
                s.id.as_ref() == Some(&surface.id()) && s.xdg.is_none() && !s.role_taken
            }) else {
                init.post_error(
                    id,
                    xdg_wm_base::Error::Role,
                    "surface already has a role or is not managed",
                );
                return;
            };
            s.role_taken = true;
            s.xdg = Some(init.init(id, surface.id()));
        }
        _ => {}
    }
});

requests!(
    xdg_toplevel::XdgToplevel,
    ObjectId,
    |state, obj, req, data, init| {
        if let xdg_toplevel::Request::Destroy = req {
            state.remove_role(data);
        }
    }
);

requests!(
    xdg_surface::XdgSurface,
    ObjectId,
    |state, obj, req, data, init| {
        let Some(s) = state
            .surface
            .as_mut()
            .filter(|s| s.id.as_ref() == Some(data))
        else {
            obj.post_error(xdg_surface::Error::NotConstructed, "missing wl_surface");
            return;
        };
        match req {
            xdg_surface::Request::GetToplevel { id } => {
                if s.toplevel.is_some() {
                    init.post_error(
                        id,
                        xdg_surface::Error::AlreadyConstructed,
                        "duplicate toplevel",
                    );
                    return;
                }
                s.toplevel = Some(init.init(id, data.clone()));
            }
            xdg_surface::Request::GetPopup { id, .. } => {
                init.post_error(
                    id,
                    xdg_wm_base::Error::InvalidPopupParent,
                    "popups are not implemented in the nested probe",
                );
            }
            xdg_surface::Request::AckConfigure { serial } => {
                if s.mapping.ack(serial).is_err() {
                    obj.post_error(
                        xdg_surface::Error::InvalidSerial,
                        "unknown configure serial",
                    );
                }
            }
            xdg_surface::Request::Destroy => {
                if s.toplevel.is_some() {
                    obj.post_error(
                        xdg_surface::Error::DefunctRoleObject,
                        "destroy role before xdg_surface",
                    );
                } else {
                    s.xdg = None;
                }
            }
            _ => {}
        }
    }
);

impl Dispatch<wl_surface::WlSurface, ()> for ToplevelWire {
    fn request(
        state: &mut Self,
        _: &Client,
        obj: &wl_surface::WlSurface,
        req: wl_surface::Request,
        _: &(),
        _: &DisplayHandle,
        init: &mut DataInit<'_, Self>,
    ) {
        let Some(s) = state
            .surface
            .as_mut()
            .filter(|s| s.id.as_ref() == Some(&obj.id()))
        else {
            return;
        };
        match req {
            wl_surface::Request::Attach { buffer, x, y } => {
                if x != 0 || y != 0 {
                    obj.post_error(
                        wl_surface::Error::InvalidOffset,
                        "nonzero offsets are not supported",
                    );
                    return;
                }
                s.attach = match buffer {
                    Some(buffer) => {
                        let Some(data) = buffer.data::<Buffer>().cloned() else {
                            obj.post_error(
                                wl_surface::Error::InvalidSize,
                                "unsupported buffer source",
                            );
                            return;
                        };
                        Some(Some((buffer, data)))
                    }
                    None => Some(None),
                };
            }
            wl_surface::Request::Frame { callback } => {
                if s.pending.len() + s.committed.len() >= MAX_CALLBACKS {
                    init.post_error(callback, 0u32, "too many outstanding frame callbacks");
                } else {
                    s.pending.push(init.init(callback, ()));
                }
            }
            wl_surface::Request::Commit => {
                let Some((xdg, top)) = s.xdg.as_ref().zip(s.toplevel.as_ref()) else {
                    if let Some(xdg) = &s.xdg {
                        xdg.post_error(
                            xdg_surface::Error::NotConstructed,
                            "create a toplevel before committing",
                        );
                    }
                    return;
                };
                let attach = s.attach.take();
                let kind = match &attach {
                    None => Attachment::Unchanged,
                    Some(None) => Attachment::Null,
                    Some(Some(_)) => Attachment::Buffer,
                };
                let Ok(plan) = s.mapping.plan(kind, || {
                    state.serial = state.serial.wrapping_add(1);
                    state.serial
                }) else {
                    xdg.post_error(
                        xdg_surface::Error::UnconfiguredBuffer,
                        "ack configure before attaching pixels",
                    );
                    return;
                };
                match (plan, attach) {
                    (Commit::Configure(serial), _) => {
                        top.configure(0, 0, Vec::new());
                        xdg.configure(serial);
                    }
                    (Commit::Import, Some(Some((resource, b)))) => {
                        match b
                            .layout
                            .snapshot(&b.pool.file, b.pool.len.load(Ordering::Relaxed))
                        {
                            Ok(pixels) => s.pixels = Some(pixels),
                            Err(_) => {
                                obj.post_error(
                                    wl_surface::Error::InvalidSize,
                                    "invalid shared-memory pixel extent",
                                );
                                return;
                            }
                        }
                        if resource.is_alive() {
                            resource.release();
                        }
                    }
                    (Commit::Unmap, _) => s.pixels = None,
                    _ => {}
                }
                s.mapping.apply(plan);
                s.committed.append(&mut s.pending);
                // Even a damage-free commit may add a new frame callback.
                if s.pixels.is_some() || plan == Commit::Unmap {
                    state.revision = state.revision.wrapping_add(1);
                }
            }
            _ => {}
        }
    }

    fn destroyed(state: &mut Self, _: ClientId, obj: &wl_surface::WlSurface, _: &()) {
        if state.surface.as_ref().and_then(|s| s.id.as_ref()) == Some(&obj.id()) {
            state.surface = None;
            state.revision = state.revision.wrapping_add(1);
        }
    }
}
