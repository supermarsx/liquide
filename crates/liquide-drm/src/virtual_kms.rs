//! Guarded scanout on a dedicated Linux VKMS card. The entry point refuses
//! physical drivers and already-active CRTCs. This module is not installed
//! in the desktop launcher; it is a disposable virtual-device proof path.

use std::{
    io,
    mem::MaybeUninit,
    path::Path,
    sync::Arc,
    time::{Duration, Instant},
};

use crate::{
    ConnectorId, ConnectorType, CrtcId, DrmDevice, DrmError, DrmEvent, FramebufferId, Result,
    connector::virtual_mode,
    cpu_scanout::CpuScanoutBuffers,
    crtc::DrmModeCrtc,
    drain_pending_events, enumerate_connectors, enumerate_crtcs, enumerate_encoders,
    ioctl::{drm_ioctl, drm_iowr},
    mode::RawDrmModeInfo,
    select_crtc_for_connector,
};

const GET_CRTC: libc::c_ulong = drm_iowr(0xA1, std::mem::size_of::<DrmModeCrtc>());
const SET_CRTC: libc::c_ulong = drm_iowr(0xA2, std::mem::size_of::<DrmModeCrtc>());

fn error(connector: ConnectorId, reason: impl Into<String>) -> DrmError {
    DrmError::ModeSetting {
        connector: connector.0,
        reason: reason.into(),
    }
}

fn check_vkms_driver(device: &DrmDevice) -> Result<()> {
    let mut stat = MaybeUninit::<libc::stat>::uninit();
    // SAFETY: the live fd is valid and stat has space for the kernel result.
    let rc = unsafe { libc::fstat(device.fd(), stat.as_mut_ptr()) };
    if rc != 0 {
        return Err(error(
            ConnectorId(0),
            io::Error::last_os_error().to_string(),
        ));
    }
    // SAFETY: successful fstat initialized stat.
    let stat = unsafe { stat.assume_init() };
    if stat.st_mode & libc::S_IFMT != libc::S_IFCHR {
        return Err(error(ConnectorId(0), "expected a DRM character device"));
    }
    let driver = std::fs::read_link(format!(
        "/sys/dev/char/{}:{}/device/driver",
        libc::major(stat.st_rdev),
        libc::minor(stat.st_rdev),
    ))
    .map_err(|e| error(ConnectorId(0), format!("cannot verify VKMS driver: {e}")))?;
    if driver.file_name().and_then(|n| n.to_str()) != Some("vkms") {
        return Err(error(
            ConnectorId(0),
            "only a dedicated VKMS device is supported",
        ));
    }
    Ok(())
}

fn read_crtc(fd: i32, id: CrtcId) -> Result<DrmModeCrtc> {
    let mut request = DrmModeCrtc {
        crtc_id: id.0,
        ..Default::default()
    };
    drm_ioctl(fd, GET_CRTC, "MODE_GETCRTC", &mut request)?;
    Ok(request)
}

fn set_crtc(
    fd: i32,
    id: CrtcId,
    target: Option<(ConnectorId, FramebufferId, RawDrmModeInfo)>,
) -> Result<()> {
    let mut request = DrmModeCrtc {
        crtc_id: id.0,
        ..Default::default()
    };
    let connector_id;
    if let Some((connector, framebuffer, mode)) = target {
        connector_id = connector.0;
        request.set_connectors_ptr = (&connector_id as *const u32) as u64;
        request.count_connectors = 1;
        request.fb_id = framebuffer.0;
        request.mode = mode;
        request.mode_valid = 1;
    }
    drm_ioctl(fd, SET_CRTC, "MODE_SETCRTC", &mut request)
}

struct InactiveCrtcGuard {
    device: Arc<DrmDevice>,
    crtc: CrtcId,
    armed: bool,
}

impl InactiveCrtcGuard {
    fn restore(&mut self) -> Result<()> {
        if self.armed {
            set_crtc(self.device.fd(), self.crtc, None)?;
            self.armed = false;
        }
        Ok(())
    }
}

impl Drop for InactiveCrtcGuard {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            tracing::warn!(%error, crtc = self.crtc.0, "could not disable virtual CRTC on drop");
        }
    }
}

/// A controlled VKMS proof session. Its initially disabled CRTC is restored
/// before its two mapped framebuffers are dropped. No real hardware allowed.
pub struct VirtualKmsSession {
    restore: InactiveCrtcGuard,
    buffers: CpuScanoutBuffers,
    width: u32,
    height: u32,
}

impl VirtualKmsSession {
    /// Open an explicitly selected VKMS card with exactly one connected virtual
    /// output and a compatible, currently disabled CRTC.
    pub fn open(path: &Path) -> Result<Self> {
        let path = path
            .to_str()
            .filter(|p| p.starts_with("/dev/dri/"))
            .ok_or_else(|| error(ConnectorId(0), "expected an explicit /dev/dri/ card path"))?;
        let mut device = DrmDevice::open(path)?;
        check_vkms_driver(&device)?;
        device.set_master()?;
        let device = Arc::new(device);
        let mut connected = enumerate_connectors(&device)?
            .into_iter()
            .filter(|c| c.is_connected());
        let connector = connected.next().ok_or(DrmError::NoConnectedOutput)?;
        if connected.next().is_some() || connector.connector_type != ConnectorType::Virtual {
            return Err(error(
                connector.id,
                "expected exactly one connected virtual output",
            ));
        }
        let (mode, encoders) = virtual_mode(&device, connector.id)?;
        let encoders: Vec<_> = enumerate_encoders(&device)?
            .into_iter()
            .filter(|encoder| encoders.contains(&encoder.id.0))
            .collect();
        let crtcs = enumerate_crtcs(&device)?;
        let crtc = select_crtc_for_connector(&connector, &encoders, &crtcs)
            .ok_or_else(|| error(connector.id, "no compatible virtual CRTC"))?;
        let prior = read_crtc(device.fd(), crtc)?;
        if prior.mode_valid != 0 || prior.fb_id != 0 {
            return Err(error(connector.id, "refusing to change an active CRTC"));
        }

        let (width, height) = (u32::from(mode.hdisplay), u32::from(mode.vdisplay));
        let buffers = CpuScanoutBuffers::new(Arc::clone(&device), crtc, width, height)?;
        let mut restore = InactiveCrtcGuard {
            device,
            crtc,
            armed: false,
        };
        set_crtc(
            restore.device.fd(),
            crtc,
            Some((connector.id, buffers.initial_framebuffer(), mode)),
        )?;
        restore.armed = true;
        Ok(Self {
            restore,
            buffers,
            width,
            height,
        })
    }

    pub const fn dimensions(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// Event descriptor stays owned by this session until its buffers are restored.
    pub fn event_fd(&self) -> i32 {
        self.restore.device.fd()
    }

    /// Queue a frame for an event loop that owns draining this session's DRM fd.
    pub fn queue_desktop_frame(
        &mut self,
        width: u32,
        height: u32,
        stride: u32,
        pixels: &[u8],
    ) -> Result<(CrtcId, u64)> {
        let cookie = self
            .buffers
            .queue_bgra(width, height, stride as usize, pixels)?;
        Ok((self.restore.crtc, cookie))
    }

    /// Retire the buffer only after the caller received the actual matching flip.
    pub fn complete_desktop_flip(&mut self, crtc: CrtcId, cookie: u64) {
        self.buffers.complete_token(crtc, cookie);
    }

    /// Synchronously await a matching flip from the dedicated card for an
    /// explicit diagnostic run; do not use this wait loop on the desktop UI.
    pub fn submit_probe_frame(&mut self, pixels: &[u8], stride: usize) -> Result<PageFlipProof> {
        let cookie = self
            .buffers
            .queue_bgra(self.width, self.height, stride, pixels)?;
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            for event in drain_pending_events(&self.restore.device)? {
                if let DrmEvent::PageFlip(flip) = event {
                    if self.buffers.complete(flip) {
                        let observed = read_crtc(self.restore.device.fd(), self.restore.crtc)?;
                        if observed.fb_id != self.buffers.front_framebuffer().0
                            || observed.mode_valid == 0
                        {
                            return Err(DrmError::PageFlip(
                                "KMS did not report the expected framebuffer".into(),
                            ));
                        }
                        return Ok(PageFlipProof {
                            cookie,
                            kernel_sequence: flip.sequence,
                            framebuffer_id: FramebufferId(observed.fb_id),
                        });
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Err(DrmError::PageFlip(
            "timed out waiting for the matching VKMS flip".into(),
        ))
    }

    fn settle_pending(&mut self, timeout: Duration) {
        let deadline = Instant::now() + timeout;
        while self.buffers.has_pending_flip() && Instant::now() < deadline {
            let Ok(events) = drain_pending_events(&self.restore.device) else {
                return;
            };
            for event in events {
                if let DrmEvent::PageFlip(flip) = event {
                    self.buffers.complete(flip);
                }
            }
            if self.buffers.has_pending_flip() {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
    }

    /// Check that the proof restored the initially inactive CRTC.
    pub fn shutdown(mut self) -> Result<()> {
        self.settle_pending(Duration::from_millis(250));
        self.restore.restore()?;
        let current = read_crtc(self.restore.device.fd(), self.restore.crtc)?;
        if current.mode_valid != 0 || current.fb_id != 0 {
            return Err(DrmError::PageFlip(
                "virtual CRTC remained active after restore".into(),
            ));
        }
        Ok(())
    }
}

impl Drop for VirtualKmsSession {
    fn drop(&mut self) {
        if self.restore.armed {
            self.settle_pending(Duration::from_millis(250));
            // The owned guard restores before the framebuffer fields are dropped.
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PageFlipProof {
    pub cookie: u64,
    pub kernel_sequence: u32,
    pub framebuffer_id: FramebufferId,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_uapi_uses_exact_mode_and_restores_an_inactive_crtc() {
        let mut call_count = 0;
        let _guard = crate::ioctl::mock::install_scoped(move |call| {
            assert_eq!(call.name, "MODE_SETCRTC");
            assert_eq!(call.request, SET_CRTC);
            // SAFETY: set_crtc keeps the typed argument and connector id alive until the ioctl returns.
            let req = unsafe { &*call.arg.cast::<DrmModeCrtc>() };
            assert_eq!(req.crtc_id, 4);
            call_count += 1;
            if call_count == 1 {
                assert_eq!(
                    (req.count_connectors, req.mode_valid, req.fb_id),
                    (1, 1, 31)
                );
                let connector = unsafe { *(req.set_connectors_ptr as *const u32) };
                assert_eq!(connector, 19);
                assert_eq!(
                    (req.mode.hdisplay, req.mode.htotal, req.mode.clock),
                    (1920, 2200, 148_500)
                );
            } else {
                assert_eq!(
                    (
                        req.set_connectors_ptr,
                        req.count_connectors,
                        req.mode_valid,
                        req.fb_id
                    ),
                    (0, 0, 0, 0)
                );
            }
            Ok(())
        });
        let mode = RawDrmModeInfo {
            hdisplay: 1920,
            htotal: 2200,
            clock: 148_500,
            ..Default::default()
        };
        set_crtc(
            42,
            CrtcId(4),
            Some((ConnectorId(19), FramebufferId(31), mode)),
        )
        .unwrap();
        set_crtc(42, CrtcId(4), None).unwrap();
    }
}
