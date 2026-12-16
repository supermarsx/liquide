//! Configuration for standalone compositor mode.

/// Configuration for the standalone compositor.
#[derive(Debug, Clone)]
pub struct StandaloneConfig {
    /// Enable developer mode.
    pub dev_mode: bool,
    /// Force GDI presentation in the Windows host window.
    pub cpu_only: bool,
    /// VT number to use (None = auto-allocate).
    pub vt_number: Option<u32>,
    /// DRM device path (None = auto-detect).
    pub drm_device: Option<String>,
    /// FPS cap (0 = VSYNC-limited).
    pub fps_cap: u32,
    /// Wayland socket name.
    pub wayland_socket: String,
    /// Optional experimental Wayland client socket for the Linux dev window.
    pub dev_wayland_socket: Option<std::path::PathBuf>,
    /// Enable XWayland for X11 apps.
    pub enable_xwayland: bool,
    /// Enable Wayland server.
    pub enable_wayland: bool,
    /// Initial surface width override in pixels (None = derive from output /
    /// fallback). Primarily sets the windowed/dev-mode host window size, but
    /// also overrides the fullscreen surface size when set.
    pub width: Option<u32>,
    /// Initial surface height override in pixels (None = derive from output /
    /// fallback). See [`StandaloneConfig::width`].
    pub height: Option<u32>,
}

impl Default for StandaloneConfig {
    fn default() -> Self {
        Self {
            dev_mode: false,
            cpu_only: false,
            vt_number: None,
            drm_device: None,
            fps_cap: 0,
            wayland_socket: "wayland-0".to_string(),
            dev_wayland_socket: None,
            enable_xwayland: true,
            enable_wayland: true,
            width: None,
            height: None,
        }
    }
}
