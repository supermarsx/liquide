//! An explicit experimental desktop route for dedicated VKMS only.
//! Deliberately never allocates a VT or touches the host session environment.

use std::{
    path::Path,
    sync::{Arc, Mutex, MutexGuard},
};

use anyhow::{Context, Result};
use liquide_drm::{CrtcId, DrmError, virtual_kms::VirtualKmsSession};
use liquide_platform::{
    event_loop::PlatformEvent,
    standalone::{
        StandaloneConfig, StandaloneFlipToken, StandalonePlatform, StandalonePresentMode,
        StandalonePresentSubmitter, StandaloneScanoutFrame,
    },
};
use liquide_session::desktop::DesktopCompositor;
use tokio::signal::unix::{SignalKind, signal};

struct VirtualSubmitter(Arc<Mutex<VirtualKmsSession>>);

fn session_lock(session: &Mutex<VirtualKmsSession>) -> MutexGuard<'_, VirtualKmsSession> {
    session
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl StandalonePresentSubmitter for VirtualSubmitter {
    fn submit_present(
        &mut self,
        frame: StandaloneScanoutFrame<'_>,
    ) -> Result<StandaloneFlipToken, DrmError> {
        if frame.format != liquide_compositor::PixelFormat::Bgra8 {
            return Err(DrmError::PageFlip(
                "virtual desktop requires Bgra8 CPU pixels".into(),
            ));
        }
        let (crtc, cookie) = session_lock(&self.0).queue_desktop_frame(
            frame.width,
            frame.height,
            frame.stride,
            frame.pixels,
        )?;
        Ok(StandaloneFlipToken {
            crtc_id: crtc.0,
            cookie,
        })
    }

    fn complete_present(&mut self, token: StandaloneFlipToken) {
        session_lock(&self.0).complete_desktop_flip(CrtcId(token.crtc_id), token.cookie);
    }
}

pub(super) async fn run(card: &Path, guest_socket: Option<&Path>, fps_cap: u32) -> Result<()> {
    // Register orderly exit before taking ownership of the (virtual) pipeline.
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let session = Arc::new(Mutex::new(
        VirtualKmsSession::open(card)
            .context("could not start a dedicated, idle virtual KMS output")?,
    ));
    let (width, height, event_fd) = {
        let active = session_lock(&session);
        let (w, h) = active.dimensions();
        (w, h, active.event_fd())
    };

    let mut desktop = DesktopCompositor::new(width, height);
    desktop.set_remote_tile_output_enabled(false);
    desktop.set_fps_cap(fps_cap);
    if let Some(socket) = guest_socket {
        desktop
            .bind_queued_wayland(socket)
            .context("could not bind the private virtual Wayland socket")?;
    }
    // This probe/dev route never forwards shell shutdown/reboot to the host.
    desktop.set_real_runtime(false);
    let mut platform = StandalonePlatform::new(
        StandaloneConfig {
            width,
            height,
            hardware_cursor: false,
            present_mode: StandalonePresentMode::Queued,
            drm_event_fd: Some(event_fd),
            ..StandaloneConfig::default()
        }
        .with_present_submitter(Box::new(VirtualSubmitter(Arc::clone(&session)))),
    )?;
    let control = platform.script_handle();
    let exit_handler = tokio::spawn(async move {
        tokio::select! {
            _ = interrupt.recv() => {},
            _ = terminate.recv() => {},
        }
        control.push_event(PlatformEvent::Quit);
    });

    desktop.run(&mut platform);

    exit_handler.abort();
    let output_error = platform.output_error().map(ToString::to_string);
    drop(platform);
    let session = Arc::try_unwrap(session)
        .map_err(|_| anyhow::anyhow!("virtual output still has a live owner"))?
        .into_inner()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let restore = session
        .shutdown()
        .context("could not restore the idle virtual KMS output");
    match (output_error, restore) {
        (None, result) => result,
        (Some(error), Ok(())) => anyhow::bail!("virtual KMS event source failed: {error}"),
        (Some(error), Err(restore)) => {
            Err(restore.context(format!("virtual KMS event source failed: {error}")))
        }
    }
}
