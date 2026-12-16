//! Standalone compositor binary for the LiquiDE desktop environment.
//!
//! Launches the full desktop environment directly from a TTY with
//! DRM/KMS output, raw evdev input, and Wayland protocol support for
//! client applications.
//!
//! Usage: liquid-standalone [OPTIONS]
//!
//! This binary is the TTY entry point. The existing `liquid-session`
//! binary continues to work for the remote desktop path.

use anyhow::{Context, Result};
use clap::Parser;
use tracing::{info, warn};

#[cfg(target_os = "linux")]
mod virtual_desktop;

/// Standalone LiquiDE compositor - launches from TTY.
///
/// Provides DRM/KMS display output, raw evdev input, and Wayland
/// protocol support. This is the local compositor path — the remote
/// desktop path uses `liquid-session` + `liquidclient` instead.
#[derive(Parser, Debug)]
#[command(name = "liquid-standalone", version, about)]
struct Cli {
    /// Enable developer mode with additional diagnostics.
    #[arg(long)]
    dev_mode: bool,

    /// On Windows, present the CPU-rendered host window through GDI without DXGI.
    #[arg(long, requires = "dev_mode")]
    cpu_only: bool,

    /// VT number to use (0 = auto-allocate).
    #[arg(long, default_value = "0")]
    vt: u32,

    /// DRM device path (empty = auto-detect).
    #[arg(long, default_value = "")]
    drm_device: String,

    /// Maximum frames per second (0 = VSYNC-limited).
    #[arg(long, default_value = "0")]
    fps_cap: u32,

    /// Wayland socket name (default: wayland-0).
    #[arg(long, default_value = "wayland-0")]
    wayland_socket: String,

    /// Linux dev mode only: absolute socket path in a private runtime directory.
    #[arg(long, requires = "dev_mode", conflicts_with = "no_wayland")]
    dev_wayland_socket: Option<std::path::PathBuf>,

    /// Experimental direct output on an explicit, idle Linux VKMS card only.
    #[arg(long, conflicts_with_all = ["dev_mode", "drm_device", "vt", "width", "height"])]
    virtual_kms_card: Option<std::path::PathBuf>,

    /// Optional private Wayland socket for a single client on the virtual card.
    #[arg(long, requires = "virtual_kms_card", conflicts_with = "no_wayland")]
    virtual_wayland_socket: Option<std::path::PathBuf>,

    /// Enable XWayland for X11 application support.
    #[arg(long, default_value = "true")]
    xwayland: bool,

    /// Disable the Wayland server (shell-only mode for testing).
    #[arg(long)]
    no_wayland: bool,

    /// Window width in pixels (windowed/dev mode). Unset = derive from output.
    #[arg(long)]
    width: Option<u32>,

    /// Window height in pixels (windowed/dev mode). Unset = derive from output.
    #[arg(long)]
    height: Option<u32>,

    /// Log to file instead of stderr.
    #[arg(long)]
    log_file: Option<String>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    info!("LiquiDE Standalone Compositor starting");

    if cli.dev_mode {
        warn!("Developer mode enabled");
    }

    run(cli).await
}

async fn run(cli: Cli) -> Result<()> {
    use liquide_standalone::config::StandaloneConfig;
    use liquide_standalone::launcher::StandaloneLauncher;

    if cli.cpu_only && !cfg!(target_os = "windows") {
        anyhow::bail!("--cpu-only is only available on Windows");
    }

    if cli.dev_wayland_socket.is_some() && !cfg!(target_os = "linux") {
        anyhow::bail!("--dev-wayland-socket is only available on Linux");
    }

    if let Some(card) = cli.virtual_kms_card.as_deref() {
        #[cfg(target_os = "linux")]
        return virtual_desktop::run(card, cli.virtual_wayland_socket.as_deref(), cli.fps_cap)
            .await;
        #[cfg(not(target_os = "linux"))]
        {
            let _ = card;
            anyhow::bail!("--virtual-kms-card is only available on Linux");
        }
    }

    let config = StandaloneConfig {
        dev_mode: cli.dev_mode,
        cpu_only: cli.cpu_only,
        vt_number: if cli.vt == 0 { None } else { Some(cli.vt) },
        drm_device: if cli.drm_device.is_empty() {
            None
        } else {
            Some(cli.drm_device)
        },
        fps_cap: cli.fps_cap,
        wayland_socket: cli.wayland_socket,
        dev_wayland_socket: cli.dev_wayland_socket,
        enable_xwayland: cli.xwayland,
        enable_wayland: !cli.no_wayland,
        width: cli.width,
        height: cli.height,
    };

    let mut launcher = StandaloneLauncher::new(config.clone());

    // Phase 1: Session & VT setup
    info!("Phase 1: Session setup");
    launcher
        .setup_session()
        .context("Failed to set up session/VT")?;

    // Phases 2 & 3 (DRM/KMS display + evdev input) belong to the production
    // DRM path. In dev/windowed mode they are skipped entirely: the host-window
    // backend (Win32 / X11 / Wayland / Cocoa) provides window, input, and
    // present, and requesting a DRM device on a host OS would fail (e.g.
    // "no suitable DRM device found" on Windows).
    if config.dev_mode {
        info!("Dev mode: skipping DRM/KMS and evdev setup (host-window backend)");
    } else {
        // Phase 2: DRM/KMS initialization
        info!("Phase 2: DRM/KMS setup");
        launcher
            .setup_display()
            .context("Failed to set up DRM/KMS display")?;

        // Phase 3: Input device enumeration
        info!("Phase 3: Input setup");
        launcher
            .setup_input()
            .context("Failed to set up input devices")?;
    }

    // Phases 4 & 5 (Wayland server + XWayland) also belong to the production
    // DRM path: they serve external Wayland/X11 clients against the compositor
    // and are unsupported on a host OS (e.g. "Failed to set up Wayland server:
    // not supported on this platform" on Windows). In dev/windowed mode they
    // are skipped — the dev window hosts the desktop shell for inspection, not
    // a client-serving session.
    if config.dev_mode {
        info!("Dev mode: skipping Wayland/XWayland server setup (host-window backend)");
    } else {
        // Phase 4: Wayland server (if enabled)
        if config.enable_wayland {
            info!("Phase 4: Wayland server setup");
            launcher
                .setup_wayland()
                .context("Failed to set up Wayland server")?;
        }

        // Phase 5: XWayland (if enabled)
        if config.enable_xwayland && config.enable_wayland {
            info!("Phase 5: XWayland setup");
            launcher
                .setup_xwayland()
                .context("Failed to set up XWayland")?;
        }
    }

    // Phase 6: Run the compositor event loop
    info!("Phase 6: Entering compositor event loop");
    launcher.run().context("Compositor event loop failed")?;

    info!("LiquiDE Standalone Compositor shut down cleanly");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn virtual_desktop_requires_a_card_and_disallows_host_window_and_vt() {
        let exe = "liquid-standalone";
        let card = "/dev/dri/probe-card";
        let socket = "/tmp/private/runtime.sock";
        assert!(Cli::try_parse_from([exe, "--virtual-wayland-socket", socket]).is_err());
        assert!(Cli::try_parse_from([exe, "--virtual-kms-card", card, "--dev-mode"]).is_err());
        assert!(Cli::try_parse_from([exe, "--virtual-kms-card", card, "--vt", "2"]).is_err());
        assert!(
            Cli::try_parse_from([
                exe,
                "--virtual-kms-card",
                card,
                "--no-wayland",
                "--virtual-wayland-socket",
                socket
            ])
            .is_err()
        );
        let allowed = Cli::try_parse_from([
            exe,
            "--virtual-kms-card",
            card,
            "--virtual-wayland-socket",
            socket,
        ])
        .unwrap();
        assert_eq!(
            allowed.virtual_kms_card.as_deref(),
            Some(std::path::Path::new(card))
        );
    }

    #[test]
    fn cpu_only_requires_the_host_window() {
        assert!(Cli::try_parse_from(["liquid-standalone", "--cpu-only"]).is_err());
        assert!(
            Cli::try_parse_from(["liquid-standalone", "--dev-mode", "--cpu-only"])
                .unwrap()
                .cpu_only
        );
    }
}
