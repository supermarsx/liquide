//! CPU-mapped DRM dumb framebuffers. This module does not modeset, acquire
//! master, or select a connector. The session that installs the initial
//! framebuffer must also disable or restore the CRTC before dropping it.

use std::{
    ptr::NonNull,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use crate::{
    CrtcId, DrmDevice, DrmError, DrmFramebuffer, FramebufferId, PageFlipEvent, PageFlipFlags,
    Result,
    ioctl::{drm_ioctl, drm_iowr},
    request_page_flip,
};

const MAX_FRAME_BYTES: usize = 128 * 1024 * 1024;
static NEXT_COOKIE: AtomicU64 = AtomicU64::new(1);

#[repr(C)]
#[derive(Default)]
struct MapDumb {
    handle: u32,
    pad: u32,
    offset: u64,
}

const DRM_IOCTL_MODE_MAP_DUMB: libc::c_ulong = drm_iowr(0xB3, std::mem::size_of::<MapDumb>());

struct Mapping {
    address: NonNull<u8>,
    len: usize,
}

// SAFETY: this object exclusively owns the mapping; it exposes no borrowed
// views, and writes require mutable access on whichever thread owns it.
unsafe impl Send for Mapping {}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: address and length are the exact pair returned by mmap; no
        // slice or other owner of this mapping can outlive this object.
        unsafe { libc::munmap(self.address.as_ptr().cast(), self.len) };
    }
}

struct Buffer {
    // Drop order matters: unmap before removing the FB and its GEM handle.
    mapping: Mapping,
    framebuffer: DrmFramebuffer,
}

fn bounds_error() -> DrmError {
    DrmError::BufferAlloc("invalid or oversized CPU scanout layout".into())
}

fn row_layout(width: u32, height: u32, pitch: usize, len: usize) -> Result<(usize, usize)> {
    let row = (width as usize).checked_mul(4).ok_or_else(bounds_error)?;
    let required = pitch
        .checked_mul(height as usize)
        .ok_or_else(bounds_error)?;
    if width == 0 || height == 0 || pitch < row || required > len || required > MAX_FRAME_BYTES {
        return Err(bounds_error());
    }
    Ok((row, required))
}

fn copy_rows(
    width: u32,
    height: u32,
    dst: &mut [u8],
    dst_pitch: usize,
    src: &[u8],
    src_pitch: usize,
) -> Result<()> {
    let (active, dst_len) = row_layout(width, height, dst_pitch, dst.len())?;
    let (_, src_len) = row_layout(width, height, src_pitch, src.len())?;
    for (out, input) in dst[..dst_len]
        .chunks_exact_mut(dst_pitch)
        .zip(src[..src_len].chunks_exact(src_pitch))
    {
        // XRGB8888 uses the same B,G,R byte ordering; the display ignores alpha.
        out[..active].copy_from_slice(&input[..active]);
    }
    Ok(())
}

fn map_dumb_offset(fd: i32, handle: u32) -> Result<libc::off_t> {
    let mut args = MapDumb {
        handle,
        ..Default::default()
    };
    drm_ioctl(fd, DRM_IOCTL_MODE_MAP_DUMB, "MODE_MAP_DUMB", &mut args)?;
    libc::off_t::try_from(args.offset).map_err(|_| bounds_error())
}

impl Buffer {
    fn new(device: &DrmDevice, width: u32, height: u32) -> Result<Self> {
        let minimum_pitch = (width as usize).checked_mul(4).ok_or_else(bounds_error)?;
        row_layout(width, height, minimum_pitch, MAX_FRAME_BYTES)?;
        let framebuffer = DrmFramebuffer::create(device, width, height, 32, 24)?;
        let len = usize::try_from(framebuffer.dumb.size).map_err(|_| bounds_error())?;
        if len > MAX_FRAME_BYTES {
            return Err(bounds_error());
        }
        row_layout(width, height, framebuffer.dumb.pitch as usize, len)?;
        let offset = map_dumb_offset(device.fd(), framebuffer.dumb.handle)?;
        // SAFETY: DRM supplied an opaque mmap offset for this FB handle, the
        // live device FD owns it, and the length is its kernel allocation size.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                device.fd(),
                offset,
            )
        };
        if ptr == libc::MAP_FAILED {
            return Err(DrmError::BufferAlloc(format!(
                "map dumb buffer: {}",
                std::io::Error::last_os_error()
            )));
        }
        let Some(address) = NonNull::new(ptr.cast::<u8>()) else {
            // SAFETY: a successful mapping at address zero cannot back a Rust slice.
            unsafe { libc::munmap(ptr, len) };
            return Err(DrmError::BufferAlloc("null dumb buffer mapping".into()));
        };
        // SAFETY: newly allocated, writable, not yet exported to any scanout.
        unsafe { address.as_ptr().write_bytes(0, len) };
        Ok(Self {
            mapping: Mapping { address, len },
            framebuffer,
        })
    }

    fn write_bgra(&mut self, src: &[u8], src_pitch: usize) -> Result<()> {
        // SAFETY: exclusive writable view for this call. The caller selected
        // an idle back buffer, never the active or pending plane FB.
        let dst = unsafe {
            std::slice::from_raw_parts_mut(self.mapping.address.as_ptr(), self.mapping.len)
        };
        copy_rows(
            self.framebuffer.width,
            self.framebuffer.height,
            dst,
            self.framebuffer.dumb.pitch as usize,
            src,
            src_pitch,
        )
    }
}

#[derive(Default)]
struct FlipSlots {
    front: usize,
    pending: Option<(usize, u64)>,
}

impl FlipSlots {
    fn free_back(&self) -> Result<usize> {
        if self.pending.is_some() {
            Err(DrmError::PageFlip(
                "previous scanout buffer is still queued".into(),
            ))
        } else {
            Ok(1 - self.front)
        }
    }

    fn complete(&mut self, cookie: u64) -> bool {
        let Some((back, expected)) = self.pending else {
            return false;
        };
        if cookie != expected {
            return false;
        }
        self.front = back;
        self.pending = None;
        true
    }
}

/// A pair of CPU-mapped XRGB8888 buffers. The caller is responsible for a
/// successful modeset to `initial_framebuffer()` before queueing frames and
/// an explicit CRTC restore before disposing of this pair. No device action
/// occurs until a caller constructs the pair with an owned DRM device.
pub struct CpuScanoutBuffers {
    slots: FlipSlots,
    buffers: [Buffer; 2],
    crtc: CrtcId,
    // FB destructors still need the same device fd.
    device: Arc<DrmDevice>,
}

impl CpuScanoutBuffers {
    pub fn new(device: Arc<DrmDevice>, crtc: CrtcId, width: u32, height: u32) -> Result<Self> {
        let buffers = [
            Buffer::new(&device, width, height)?,
            Buffer::new(&device, width, height)?,
        ];
        Ok(Self {
            slots: FlipSlots::default(),
            buffers,
            crtc,
            device,
        })
    }

    pub fn initial_framebuffer(&self) -> FramebufferId {
        self.buffers[0].framebuffer.id
    }

    /// Copy an exact-size BGRA frame into the free back buffer, then schedule
    /// an event-producing flip. No slot ownership changes on ioctl refusal.
    pub fn queue_bgra(
        &mut self,
        width: u32,
        height: u32,
        src_pitch: usize,
        pixels: &[u8],
    ) -> Result<u64> {
        let back = self.slots.free_back()?;
        let buffer = &mut self.buffers[back];
        if (width, height) != (buffer.framebuffer.width, buffer.framebuffer.height) {
            return Err(bounds_error());
        }
        buffer.write_bgra(pixels, src_pitch)?;
        let cookie = NEXT_COOKIE
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| n.checked_add(1))
            .map_err(|_| DrmError::PageFlip("scanout cookie space exhausted".into()))?;
        request_page_flip(
            &self.device,
            self.crtc,
            buffer.framebuffer.id,
            PageFlipFlags::EVENT,
            cookie,
        )?;
        self.slots.pending = Some((back, cookie));
        Ok(cookie)
    }

    pub fn front_framebuffer(&self) -> FramebufferId {
        self.buffers[self.slots.front].framebuffer.id
    }

    pub fn has_pending_flip(&self) -> bool {
        self.slots.pending.is_some()
    }

    /// Only the completion for this CRTC and exact flip cookie can free the old front buffer.
    pub fn complete(&mut self, event: PageFlipEvent) -> bool {
        self.complete_token(event.crtc_id, event.user_data)
    }

    pub(crate) fn complete_token(&mut self, crtc: CrtcId, cookie: u64) -> bool {
        crtc == self.crtc && self.slots.complete(cookie)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_map_dumb_ioctl_and_preserves_a_wide_kernel_offset() {
        let _guard = crate::ioctl::mock::install_scoped(|call| {
            assert_eq!(call.fd, 42);
            assert_eq!(call.name, "MODE_MAP_DUMB");
            assert_eq!(call.request, drm_iowr(0xB3, 16));
            // SAFETY: map_dumb_offset passes the MapDumb value as its in/out argument.
            let args = unsafe { &mut *call.arg.cast::<MapDumb>() };
            assert_eq!((args.handle, args.pad), (91, 0));
            args.offset = 0x1_0000_5000;
            Ok(())
        });
        assert_eq!(map_dumb_offset(42, 91).unwrap() as u64, 0x1_0000_5000);
    }

    #[test]
    fn padded_cpu_rows_do_not_copy_padding_or_partial_invalid_frames() {
        let mut output = [0xAA; 16];
        let input = [1, 2, 3, 4, 90, 91, 5, 6, 7, 8, 92, 93];
        copy_rows(1, 2, &mut output, 8, &input, 6).unwrap();
        assert_eq!(
            output,
            [
                1, 2, 3, 4, 0xAA, 0xAA, 0xAA, 0xAA, 5, 6, 7, 8, 0xAA, 0xAA, 0xAA, 0xAA
            ]
        );
        let before = output;
        assert!(copy_rows(1, 2, &mut output, 8, &input[..11], 6).is_err());
        assert!(copy_rows(3, 2, &mut output, 8, &input, 6).is_err());
        assert!(copy_rows(1, 2, &mut output, usize::MAX, &input, 6).is_err());
        assert_eq!(output, before);
    }

    #[test]
    fn never_reuses_front_or_pending_buffers_and_rejects_stale_completions() {
        let mut slots = FlipSlots::default();
        let back = slots.free_back().unwrap();
        assert_eq!(back, 1);
        // An unsuccessful submission performs no pending-state transition.
        assert_eq!(slots.free_back().unwrap(), back);
        slots.pending = Some((back, 51));
        assert!(slots.free_back().is_err());
        assert!(!slots.complete(50));
        assert!(slots.free_back().is_err());
        assert!(slots.complete(51));
        let next = slots.free_back().unwrap();
        assert_eq!(next, 0);
        slots.pending = Some((next, 52));
        assert!(!slots.complete(51));
        assert!(slots.complete(52));
        assert_eq!(slots.free_back().unwrap(), 1);
    }
}
