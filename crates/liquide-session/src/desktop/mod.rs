//! Desktop compositor loop — wires the shell, compositor, renderer, input,
//! and platform backend into a running desktop environment.
//!
//! [`DesktopCompositor`] owns a [`Shell`], [`Compositor`],
//! [`SoftwareRenderer`], and [`InputState`].  Each frame it:
//!
//! 1. Asks the shell for the current scene graph (`shell.build_scene()`).
//! 2. Submits the scene to the compositor's double-buffered pipeline.
//! 3. Flattens + renders into the back buffer via the software renderer.
//! 4. Presents the rendered frame to the platform window.
//!
//! Platform events are routed through the shell's `handle_platform_event`
//! method, which translates them into `ShellAction`s that modify shell
//! state (focus, window management, launcher toggle, etc.).

mod app_views;
mod cursor_state;
mod debug;
mod devtools;
mod devtools_state;
mod devtools_window;
mod event_handling;
mod event_loop;
mod loading;
mod loading_pipeline;
pub mod lockfree_queue;
mod multimon;
#[cfg(target_os = "linux")]
mod nested_wayland;
mod paint_state;
mod render_thread;
#[doc(hidden)]
pub use render_thread::FrameSnapshotRecycler;
mod scene_split;
mod screenshot;
mod session_actions;
mod tile_state;
mod window_render;

use std::sync::Arc;
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use liquide_compositor::Compositor;
use liquide_compositor::Renderer;
use liquide_compositor::effects::QualityProfile;
use liquide_encoder::tile::TileBatch;
use liquide_input::InputState;
use liquide_platform::NativeWindowHandle;
use liquide_render_coordinator::metrics::MetricsCollector;
use liquide_renderer_cpu::SoftwareRenderer;
use liquide_shell::Shell;
use liquide_telemetry_viewer::metrics::MetricsRegistry;
use liquide_transport::tile_channel::TileSender;
use tracing::info;

use crate::telemetry::{TelemetryHandle, create_telemetry};

use cursor_state::CursorState;
use devtools_state::DevToolsState;
use paint_state::PaintState;
use render_thread::{RenderMsg, RenderReply};
use tile_state::TileEncoderState;

/// A single captured desktop frame returned by
/// [`DesktopCompositor::capture_once`]. Re-exported for the visual-test harness.
pub use render_thread::CapturedFrame;

/// Default submit cadence. `0` = UNCAPPED: a ready frame presents immediately
/// instead of waiting out a fixed frame interval (snappy lever #1 — 200fps is
/// impossible while a 16.67ms/60fps interval gates every interactive frame).
///
/// This does NOT make the loop busy-spin: the loop stays event-driven (drain
/// platform events, render when dirty, then sleep). With an uncapped interval
/// the idle path still sleeps (see `DesktopCompositor::idle_sleep`, which floors
/// a 0 interval to a 1ms wait when idle — a wait, not a spin) and frames are
/// only submitted when `dirty`/`cursor.dirty` is set by a real event or a tick.
const DEFAULT_TARGET_FPS: u32 = 0;

/// Telemetry/reporting fps used only for the metrics target when the submit
/// cadence is uncapped (`DEFAULT_TARGET_FPS == 0`). Reporting needs a non-zero
/// reference fps; it does NOT cap submission.
const TELEMETRY_REFERENCE_FPS: u32 = 60;

#[derive(Debug, Clone, Copy, Default)]
struct PresentPacingState {
    awaiting_ack: bool,
    last_acknowledged_present_count: u64,
}

/// The desktop compositor loop.
///
/// Holds the shell (window management, dock, status bar, launcher,
/// notifications, shortcuts), the compositor (scene graph, damage
/// tracking, double-buffering), the software renderer, input state,
/// and the native window handle.
///
/// Call [`DesktopCompositor::run`] to enter the blocking event loop.
pub struct DesktopCompositor {
    shell: Shell,
    #[cfg(target_os = "linux")]
    nested_wayland: Option<nested_wayland::NestedWayland>,
    /// Compositor moved to the render thread after loading completes.
    compositor: Option<Compositor>,
    /// Synchronous renderer used only for the loading screen.
    /// Moved to the render thread after loading completes.
    renderer: Option<Box<dyn Renderer>>,
    input_state: InputState,
    width: u32,
    height: u32,
    window_handle: Option<NativeWindowHandle>,
    frame_count: u64,
    running: bool,
    /// Set when a Quit / close event arrives. The event loop honours this only
    /// AFTER flushing any in-flight frame so the final desktop state is
    /// presented before exit (no black/stale flash on close — t60-runtime #1).
    quit_requested: bool,
    dirty: bool,
    /// Optional accumulated damage for the pending dirty frame.
    ///
    /// `None` means the next full-scene job must repaint the whole frame.
    /// `Some` means the renderer can use those tiles as a damage hint.
    dirty_damage: Option<liquide_compositor::damage::DamageSet>,
    last_render: Instant,
    /// Wall-clock instant the previous LIVE full-scene render job was submitted.
    ///
    /// Used to feed the REAL measured inter-frame elapsed time into the shell's
    /// per-frame animation/transition dt (de-choppy #2) instead of a fixed
    /// constant derived from the fps cap. `None` until the first live submit.
    /// The deterministic capture path never reads or writes this — it keeps its
    /// injected fixed dt so goldens stay byte-stable.
    last_live_frame_at: Option<Instant>,
    loading: bool,
    /// Minimum interval between frames. 0 = unlimited.
    frame_interval: Duration,
    /// Whether to emit per-frame performance timings at debug level.
    debug_perf: bool,
    /// Channel to send render jobs to the background render thread.
    render_tx: Option<mpsc::Sender<RenderMsg>>,
    /// Channel to receive completed frames from the render thread.
    frame_rx: Option<mpsc::Receiver<RenderReply>>,
    render_reply_wake: Option<liquide_platform::EventLoopWake>,
    /// Handle to the background render thread.
    render_thread: Option<thread::JoinHandle<()>>,
    /// Whether a render job is currently in flight (avoid double-submit).
    render_in_flight: bool,
    /// Correlates a worker reply with the submission that owns the pacing slot.
    render_sequence: u64,
    active_render_sequence: Option<u64>,
    recover_abandoned_render_damage: bool,
    /// When the current in-flight render job was submitted. Used by the event
    /// loop's watchdog to recover from a hung (non-panicking) render thread that
    /// would otherwise leave `render_in_flight` stuck true and spin the main
    /// loop at 100% CPU forever (t60-runtime #3). `None` when nothing is in
    /// flight.
    render_inflight_since: Option<Instant>,
    /// Tracks backend present readiness for queued standalone pacing.
    present_pacing: PresentPacingState,
    /// Counts completed render frames received from the worker, used to gate
    /// presents on dirty/damage with a periodic keepalive (so a fully static
    /// scene does not flood the present/RDP path every frame — t59-present #2).
    present_gate_counter: u64,
    /// Telemetry system for performance monitoring.
    telemetry: TelemetryHandle,
    /// Cursor position, shape, and hardware/software cursor management.
    cursor: CursorState,
    /// DevTools panel lifecycle and integration.
    dt: DevToolsState,
    /// Tile encoding for remote frame transmission.
    tiles: TileEncoderState,
    /// Paint coalescing and timer management (from liquide-message-queue).
    paint: PaintState,
    /// Render pipeline metrics (from liquide-render-coordinator).
    render_metrics: Arc<MetricsCollector>,
    /// Telemetry viewer metrics registry — counters, gauges, histograms.
    viewer_metrics: MetricsRegistry,
    /// Snapshot of the most recently PRESENTED frame, retained so a host-side
    /// screenshot request can be fulfilled from the real rendered framebuffer
    /// without re-rendering (t73-session item 3). `None` until the first frame
    /// is presented.
    last_presented_frame: Option<PresentedFrameSnapshot>,
    /// Content hash of the most recently PRESENTED frame, used by the
    /// new-surface glyph-pop-in defer (t73-session item 1) to detect when a
    /// freshly-changed surface (e.g. a just-opened menu) is about to be
    /// presented with not-yet-rasterised text.
    last_presented_content_hash: Option<u64>,
    /// How many consecutive times the current new/changed surface frame has been
    /// deferred while waiting for its glyphs to fill in. Bounds the defer so a
    /// font worker that never delivers can still get the frame on screen
    /// (t73-session item 1).
    pending_glyph_defers: u8,
    /// The native backend rejected a frame. Its next submission must be full
    /// even if the worker has already incorporated those pixels.
    retry_full_native_present: bool,
    /// When `true`, host-consumed destructive session actions (Restart /
    /// Shutdown / Suspend) are executed as REAL OS power calls. Defaults to
    /// `false` so tests and headless runs only transition state and never power
    /// off the machine (t73-session item 2). Gated on by the binary's real
    /// runtime via [`Self::set_real_runtime`].
    real_runtime: bool,
    /// The last session-lifecycle action the host consumed and dispatched.
    /// Recorded for tests/telemetry so consumption is observable without
    /// performing a real power action (t73-session item 2).
    last_session_action: Option<DispatchedSessionAction>,
    /// `image_id`s already decoded and uploaded to the renderer (t74-realimg).
    ///
    /// The CSS pipeline hashes each `background-image: url(...)` to a stable
    /// `image_id`; once we have read+decoded the file and registered the pixels
    /// with the renderer, the id is recorded here so subsequent frames skip the
    /// (expensive) disk read + decode. A failed load is also recorded so we do
    /// not retry a missing/corrupt file every frame.
    loaded_image_ids: std::collections::HashSet<u64>,
}

/// A retained copy of a presented frame's pixels for host-side screenshot
/// fulfillment (t73-session item 3).
#[derive(Clone)]
struct PresentedFrameSnapshot {
    pixels: Arc<Vec<u8>>,
    width: u32,
    height: u32,
    stride: u32,
}

/// A session-lifecycle action the host has consumed from the shell and
/// dispatched (t73-session item 2). Mirrors
/// [`liquide_shell::SessionRequest`] plus the `Lock` path, which the shell
/// drives directly rather than via a recorded request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DispatchedSessionAction {
    /// End the current session (log out): tear the desktop loop down.
    LogOut,
    /// Restart the machine.
    Restart,
    /// Shut the machine down.
    Shutdown,
}

impl DesktopCompositor {
    /// Create a new desktop compositor with the given initial resolution.
    ///
    /// Uses a 64-pixel tile size and the [`QualityProfile::Balanced`]
    /// profile.  The shell is initialized with matching screen dimensions.
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        let mut shell = Shell::new(width as f32, height as f32);

        // t70-s6: install the host app-view factory so dock-click / launcher
        // window opens construct the real built-in app's `AppView` and register
        // it against the new window. The shell then renders the app's real
        // content and forwards keyboard input into the app's model.
        shell.set_app_view_factory(Box::new(app_views::build_app_view));

        // Try loading external CSS themes from disk.
        Self::load_external_css(&mut shell);

        // Load TrueType + @font-face fonts and build the renderer's font DB.
        let font_db = Self::build_font_database(&shell);

        let tile_size = 64;
        Self {
            shell,
            #[cfg(target_os = "linux")]
            nested_wayland: None,
            compositor: Some(Compositor::new(
                width,
                height,
                tile_size,
                QualityProfile::Balanced,
            )),
            renderer: Some(Box::new(SoftwareRenderer::with_font_db(font_db))),
            input_state: InputState::new(),
            width,
            height,
            window_handle: None,
            frame_count: 0,
            running: true,
            quit_requested: false,
            dirty: true,
            dirty_damage: None,
            last_render: Instant::now(),
            last_live_frame_at: None,
            loading: true,
            frame_interval: if DEFAULT_TARGET_FPS == 0 {
                // Uncapped: present a ready frame immediately (no 16.67ms ceiling).
                Duration::ZERO
            } else {
                Duration::from_micros(1_000_000 / DEFAULT_TARGET_FPS as u64)
            },
            debug_perf: false,
            render_tx: None,
            frame_rx: None,
            render_reply_wake: None,
            render_thread: None,
            render_in_flight: false,
            render_sequence: 0,
            active_render_sequence: None,
            recover_abandoned_render_damage: false,
            render_inflight_since: None,
            present_pacing: PresentPacingState::default(),
            present_gate_counter: 0,
            telemetry: create_telemetry(if DEFAULT_TARGET_FPS == 0 {
                TELEMETRY_REFERENCE_FPS
            } else {
                DEFAULT_TARGET_FPS
            }),
            cursor: CursorState::new(width as f32 / 2.0, height as f32 / 2.0),
            dt: DevToolsState::new(),
            tiles: TileEncoderState::new(width, height, tile_size),
            paint: PaintState::new(),
            render_metrics: Arc::new(MetricsCollector::new()),
            viewer_metrics: MetricsRegistry::with_builtins(),
            last_presented_frame: None,
            last_presented_content_hash: None,
            pending_glyph_defers: 0,
            retry_full_native_present: false,
            real_runtime: false,
            last_session_action: None,
            loaded_image_ids: std::collections::HashSet::new(),
        }
    }

    /// Use read-only profile browsing for the directly launched Windows desktop.
    /// Supervisor-managed sessions keep the default in-memory Files view.
    #[cfg(windows)]
    pub fn enable_local_windows_files(&mut self, profile: std::path::PathBuf) {
        self.shell.set_app_view_factory(Box::new(move |app_id| {
            app_views::build_local_windows_app_view(app_id, &profile)
        }));
    }

    /// Enable REAL OS power actions for host-consumed session requests.
    ///
    /// Off by default so tests/headless runs only transition shell/session
    /// state. The live `liquid-session` / standalone host turns this on so a
    /// Shut Down / Restart / Suspend from the session menu performs the real
    /// platform power call (t73-session item 2).
    pub fn set_real_runtime(&mut self, enabled: bool) {
        self.real_runtime = enabled;
    }

    /// The last session-lifecycle action the host consumed and dispatched, if
    /// any (test/telemetry observability for t73-session item 2).
    #[must_use]
    pub fn last_session_action(&self) -> Option<DispatchedSessionAction> {
        self.last_session_action
    }

    /// Build the renderer's font database: load the packaged TrueType faces and
    /// any `@font-face` fonts referenced by the loaded CSS themes.
    ///
    /// Extracted from [`Self::new`] so the render-worker respawn path
    /// (`respawn_render_worker`) can rebuild a fresh, fully-populated
    /// [`SoftwareRenderer`] after a worker death moved the original renderer onto
    /// the (now-dead) worker thread. Reloading from disk is correct: the font DB
    /// is derived purely from the assets tree + the shell's CSS, both of which
    /// are still available on the main thread.
    fn build_font_database(shell: &Shell) -> liquide_font_rasterizer::FontDatabase {
        let mut font_db = liquide_font_rasterizer::FontDatabase::new();
        let asset_root = Self::resolve_asset_root();
        let font_count = font_db.load_default_fonts(&asset_root);
        if font_count == 0 {
            tracing::warn!(
                fonts_dir = ?asset_root.join("fonts"),
                "no TrueType font faces loaded from disk; text will fall back to \
                 the embedded/bitmap font (run scripts/download-fonts.ps1 or set \
                 LIQUIDE_ASSETS_DIR)"
            );
        } else {
            info!(fonts_loaded = font_count, "loaded TrueType font faces");
        }

        // Load @font-face rules from CSS stylesheets into the font database.
        let mut css_font_count = 0usize;
        for face in shell.font_faces() {
            use liquide_theme_css::value::FontSource;
            let weight = face.weight.map(|(lo, _)| lo).unwrap_or(400);
            let italic = face.style.as_deref() == Some("italic");
            for src in &face.sources {
                match src {
                    FontSource::Url { url, .. } => {
                        // Resolve relative to the resolved assets directory
                        let path = if url.starts_with('/') || url.contains("://") {
                            std::path::PathBuf::from(url)
                        } else {
                            asset_root.join(url)
                        };
                        if path.exists() {
                            if font_db
                                .load_file(&path, &face.family, weight, italic)
                                .is_ok()
                            {
                                css_font_count += 1;
                                break; // First successful source wins
                            }
                        } else {
                            tracing::warn!(
                                family = %face.family,
                                ?path,
                                "@font-face source file not found; skipping source"
                            );
                        }
                    }
                    FontSource::Local(name) => {
                        // Check if already loaded by family name
                        if font_db.resolve(name, weight, italic).is_some() {
                            break; // Already available
                        }
                    }
                }
            }
        }
        if css_font_count > 0 {
            info!(
                css_fonts = css_font_count,
                "loaded @font-face fonts from CSS"
            );
        }

        font_db
    }

    /// Build a fresh renderer + compositor pair at the current resolution.
    ///
    /// Used by the render-worker respawn path: once a worker dies, the renderer
    /// and compositor it owned are gone (moved onto the dead thread), so a
    /// respawn must construct new ones. The compositor target-fps mirrors the
    /// current `frame_interval`.
    fn build_render_engine(&self) -> (Box<dyn Renderer>, Compositor) {
        let tile_size = self.tiles.tile_size;
        let mut compositor =
            Compositor::new(self.width, self.height, tile_size, QualityProfile::Balanced);
        let fps = if self.frame_interval.is_zero() {
            0
        } else {
            (1_000_000 / self.frame_interval.as_micros().max(1)) as u32
        };
        compositor.set_target_fps(fps);

        let font_db = Self::build_font_database(&self.shell);
        let renderer: Box<dyn Renderer> = Box::new(SoftwareRenderer::with_font_db(font_db));
        (renderer, compositor)
    }

    /// Enable remote tile output for pull consumers, or disable it for a local desktop.
    ///
    /// The library compositor starts with pull output enabled for compatibility.
    /// Disabling it drops the encoder, queued batches and any attached sink.
    /// Enabling starts a new stream from the last presented frame, if available.
    pub fn set_remote_tile_output_enabled(&mut self, enabled: bool) {
        if self.tiles.set_enabled(enabled) && enabled {
            if let Some(snapshot) = self
                .last_presented_frame
                .as_ref()
                .filter(|frame| frame.width == self.width && frame.height == self.height)
            {
                self.tiles.encode_frame(
                    &snapshot.pixels,
                    snapshot.width,
                    snapshot.height,
                    snapshot.stride,
                    None,
                );
            } else {
                self.mark_full_dirty();
            }
        }
    }

    /// Attach a remote transport sink for encoded tile batches.
    ///
    /// When a session is serving a remote client, the caller wires the
    /// transport [`TileSender`] here. From then on every frame encoded by the
    /// desktop loop (in `try_present`) is forwarded to the sink, so the
    /// tile-encode buffer actually drains to the network instead of only being
    /// bounded by the drop-oldest ring (t55-E8).
    ///
    /// Every attachment starts an independent stream, even if remote output
    /// was already enabled. The receiver must start with an empty decoder;
    /// its first batch is seeded from the latest complete snapshot if present.
    /// If transport disconnects, sessions retain the bounded pull fallback.
    pub fn attach_remote_tile_sink(&mut self, sink: TileSender) {
        // Old deltas and encoder history belong to the previous receiver.
        self.tiles.set_enabled(false);
        self.set_remote_tile_output_enabled(true);
        self.tiles.attach_sink(sink);
    }

    /// Drain encoded tile batches ready for network transmission.
    ///
    /// This is the pull-style drain retained for callers that poll the encoder
    /// directly (and for tests). When a transport sink is attached via
    /// [`Self::attach_remote_tile_sink`], batches are forwarded automatically
    /// and this returns whatever (if anything) remains buffered.
    pub fn drain_encoded_batches(&mut self) -> Vec<TileBatch> {
        self.tiles.drain_batches()
    }

    /// Enable developer mode (windowed, resizable, devtools available).
    pub fn set_dev_mode(&mut self, enabled: bool) {
        self.dt
            .set_dev_mode(enabled, &mut self.shell, self.width, self.height);
    }

    /// Whether developer mode is enabled.
    pub fn is_dev_mode(&self) -> bool {
        self.dt.dev_mode
    }

    /// Set the maximum frames per second. 0 means unlimited.
    pub fn set_fps_cap(&mut self, fps: u32) {
        self.frame_interval = if fps == 0 {
            Duration::ZERO
        } else {
            Duration::from_micros(1_000_000 / fps as u64)
        };

        if let Ok(mut telemetry) = self.telemetry.write() {
            telemetry.set_target_fps(fps);
        }

        if let Some(compositor) = self.compositor.as_mut() {
            compositor.set_target_fps(fps);
        }

        self.tiles.set_target_fps(fps);
        self.shell
            .set_frame_delta_ms(if fps > 0 { 1000.0 / fps as f32 } else { 16.667 });
    }

    /// Enable or disable per-frame perf timing output.
    pub fn set_debug_perf(&mut self, enabled: bool) {
        self.debug_perf = enabled;
    }

    /// Whether the compositor is still running.
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.running
    }

    /// Total number of frames rendered so far.
    #[must_use]
    pub fn frame_count(&self) -> u64 {
        self.frame_count
    }

    /// Read-only access to the current input state.
    #[must_use]
    pub fn input_state(&self) -> &InputState {
        &self.input_state
    }

    /// Read-only access to the shell.
    #[must_use]
    pub fn shell(&self) -> &Shell {
        &self.shell
    }

    /// Mutable access to the shell.
    pub fn shell_mut(&mut self) -> &mut Shell {
        &mut self.shell
    }

    /// Snapshot of render pipeline metrics (throughput, latency percentiles).
    #[must_use]
    pub fn render_metrics(&self) -> liquide_render_coordinator::metrics::RenderMetrics {
        self.render_metrics.snapshot()
    }

    /// Resolve the directory that contains the packaged `assets/` tree.
    ///
    /// Asset loading used to be unconditionally relative to the process CWD,
    /// which silently failed whenever the binary was launched from anywhere
    /// other than the repository root (t56-H3). This resolver tries, in order:
    ///
    /// 1. `$LIQUIDE_ASSETS_DIR` — explicit operator override (used verbatim).
    /// 2. `./assets` relative to the current working directory.
    /// 3. `<exe-dir>/assets` — next to the running executable (installed/dev).
    /// 4. `<CARGO_MANIFEST_DIR>/../../assets` — the workspace-root `assets/`
    ///    tree, so the binary finds assets when run from a crate subdirectory
    ///    or via `cargo run` from anywhere in the tree.
    ///
    /// Returns the first candidate whose directory exists. If none exist it
    /// falls back to `./assets` (preserving the historical behaviour) so the
    /// caller's `exists()` checks still produce loud, path-named warnings.
    fn resolve_asset_root() -> std::path::PathBuf {
        // 1. Explicit override.
        if let Some(dir) = std::env::var_os("LIQUIDE_ASSETS_DIR") {
            let candidate = std::path::PathBuf::from(dir);
            if candidate.is_dir() {
                return candidate;
            }
            tracing::warn!(
                ?candidate,
                "LIQUIDE_ASSETS_DIR is set but does not point to a directory; ignoring"
            );
        }

        // 2. CWD-relative (the historical default).
        let cwd_relative = std::path::PathBuf::from("assets");
        if cwd_relative.is_dir() {
            return cwd_relative;
        }

        // 3. Next to the executable.
        if let Ok(exe) = std::env::current_exe() {
            if let Some(exe_dir) = exe.parent() {
                let candidate = exe_dir.join("assets");
                if candidate.is_dir() {
                    return candidate;
                }
            }
        }

        // 4. Workspace-root assets derived from this crate's manifest dir
        //    (crates/liquide-session -> ../../assets).
        let manifest_relative = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("assets");
        if manifest_relative.is_dir() {
            return manifest_relative;
        }

        // Nothing found: return the CWD-relative path so downstream
        // `exists()` checks log a clear, path-named warning.
        cwd_relative
    }

    /// Resolve the packaged theme CSS file for `theme_name`, tolerating the
    /// hyphen/underscore spelling difference between the requested theme name
    /// (`liquid-glass`) and the on-disk filename (`liquid_glass.css`) (t56-H1).
    ///
    /// Returns the first candidate that exists, or `None` if neither spelling
    /// is present so the caller can emit a loud warning naming the path tried.
    fn resolve_theme_file(
        themes_dir: &std::path::Path,
        theme_name: &str,
    ) -> Option<std::path::PathBuf> {
        // Try the requested spelling first, then both normalized spellings so
        // `liquid-glass` resolves `liquid_glass.css` and vice versa.
        let mut spellings = vec![theme_name.to_string()];
        let hyphenated = theme_name.replace('_', "-");
        let underscored = theme_name.replace('-', "_");
        if !spellings.contains(&hyphenated) {
            spellings.push(hyphenated);
        }
        if !spellings.contains(&underscored) {
            spellings.push(underscored);
        }
        for spelling in spellings {
            let candidate = themes_dir.join(format!("{}.css", spelling));
            if candidate.exists() {
                return Some(candidate);
            }
        }
        None
    }

    /// The deterministic load order of the base-layer stylesheets, loaded
    /// BEFORE the active per-theme file (and before user `custom.css`). This is
    /// the single source of truth for both the on-disk chain (`load_external_css`)
    /// and the embedded in-binary fallback ([`embedded_base_layer_css`]). The
    /// full cascade order is:
    ///   variables.css -> components.css -> widgets.css -> {theme}.css -> custom.css
    /// `widgets.css` (t98 P7 / S0, the `<lq-*>` widget toolkit base/token layer)
    /// MUST sit AFTER `components.css` and BEFORE the theme so the packaged
    /// themes restyle the toolkit via the semantic tokens.
    const BASE_LAYER_CSS_ORDER: &'static [&'static str] =
        &["variables.css", "components.css", "widgets.css"];

    /// The in-binary copy of a base-layer stylesheet, used as the EMBEDDED
    /// fallback when the on-disk asset fails to load. Mirrors the on-disk chain
    /// (`variables.css` → `components.css` → `widgets.css`) from the SAME source
    /// files via `include_str!`, so the base layers — including the widget
    /// toolkit (`widgets.css`) — still style the live DE when assets are absent.
    /// Prior work flagged that the embedded path diverged from disk; keeping the
    /// fallback single-sourced from the same files prevents that drift.
    fn embedded_base_layer_css(file_name: &str) -> Option<&'static str> {
        match file_name {
            "variables.css" => Some(include_str!("../../../../assets/themes/variables.css")),
            "components.css" => Some(include_str!("../../../../assets/themes/components.css")),
            "widgets.css" => Some(include_str!("../../../../assets/themes/widgets.css")),
            _ => None,
        }
    }

    /// Load a packaged base-layer stylesheet (`themes/{file_name}`) into the
    /// shell's style pipeline via `add_stylesheet`.
    ///
    /// Base layers (design-token variables + shared component defaults + the
    /// widget toolkit) must be loaded BEFORE the active per-theme file so theme
    /// rules can override them via normal source-order cascade. Resolves through
    /// the t56 asset resolver (`resolve_asset_root`); if the on-disk file cannot
    /// be read it falls back to the EMBEDDED in-binary copy
    /// ([`embedded_base_layer_css`]) so the same base layers still apply, and
    /// only emits a loud `warn!` when neither source is available (consistent
    /// with t56's loud-failure pattern), since a missing base layer leaves shared
    /// components — e.g. tooltips/popovers/widgets — unstyled.
    fn load_base_layer_css(shell: &mut Shell, themes_dir: &std::path::Path, file_name: &str) {
        let candidate = themes_dir.join(file_name);
        match std::fs::read_to_string(&candidate) {
            Ok(css) => {
                info!("loaded base-layer CSS from {:?}", candidate);
                shell.add_base_layer_stylesheet(&css);
            }
            Err(err) => match Self::embedded_base_layer_css(file_name) {
                Some(css) => {
                    tracing::warn!(
                        ?candidate,
                        error = %err,
                        "base-layer CSS not found on disk; using embedded in-binary fallback"
                    );
                    shell.add_base_layer_stylesheet(css);
                }
                None => {
                    tracing::warn!(
                        ?candidate,
                        error = %err,
                        "base-layer CSS not loaded; shared component styling \
                         (tooltips, popovers, etc.) may render unstyled"
                    );
                }
            },
        }
    }

    /// Load the split `themes/components/*.css` component fragments in
    /// deterministic (lexicographic) order (t67-authz-wire, TODO 16).
    ///
    /// ## Why these are loaded (TODO 16 resolution)
    ///
    /// The split fragments and the monolithic `components.css` cover *mostly
    /// disjoint* component sets: the monolithic file carries dialogs, popovers,
    /// search-bar, sidebar, tabs, tooltip, and window/titlebar decoration, while
    /// the split files carry devtools, dock, launcher, menus, notifications, and
    /// the status bar. The active packaged theme (`{theme}.css`) re-styles the
    /// *appearance* of dock/launcher/menus/notifications/statusbar, so most split
    /// rules are redundant with the theme — BUT not all. At least one rule is
    /// **unique** to a split file and runtime-needed: the status-indicator glyph
    /// pseudo-elements in `statusbar.css`
    /// (`status-indicator.connected::before { content: "●" }`, plus
    /// `degraded`/`disconnected`). The shell emits an empty
    /// `<status-indicator class="connected">` (see `dom_sync.rs`) and relies on
    /// that `::before` rule to inject the glyph; it is absent from both the
    /// monolithic file and every theme, so without loading the split set the
    /// connection-quality indicator renders glyph-less.
    ///
    /// Rather than treat the split files as dev-watcher-only (which would drop
    /// that glyph), they are loaded here in sorted order — making the
    /// devtools-watched files actually affect rendered output. They load AFTER
    /// the monolithic `components.css` and BEFORE the active theme, so the theme
    /// still wins on equal-specificity selectors. Missing directory/files are a
    /// benign no-op (the monolithic + theme set remains functional).
    fn load_split_component_css(shell: &mut Shell, themes_dir: &std::path::Path) {
        let components_dir = themes_dir.join("components");
        let entries = match std::fs::read_dir(&components_dir) {
            Ok(entries) => entries,
            Err(err) => {
                tracing::debug!(
                    ?components_dir,
                    error = %err,
                    "split component CSS directory not present; using monolithic + theme set only"
                );
                return;
            }
        };

        // Collect and sort so the load order is deterministic across platforms
        // (read_dir order is unspecified).
        let mut files: Vec<std::path::PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("css"))
            .collect();
        files.sort();

        for path in files {
            match std::fs::read_to_string(&path) {
                Ok(css) => {
                    info!("loaded split component CSS from {:?}", path);
                    shell.add_base_layer_stylesheet(&css);
                }
                Err(err) => {
                    tracing::warn!(
                        ?path,
                        error = %err,
                        "split component CSS fragment not loaded"
                    );
                }
            }
        }
    }

    /// Try loading external CSS theme files and user overrides.
    ///
    /// Load order (later stylesheets cascade over earlier ones at equal
    /// specificity):
    /// 1. `<asset-root>/themes/variables.css` — design-token `:root` defaults
    /// 2. `<asset-root>/themes/components.css` — shared component defaults
    ///    (tooltip/popover/etc.), which consume the tokens above
    /// 3. `<asset-root>/themes/widgets.css` — reusable `<lq-*>` widget toolkit
    ///    base/token layer (t98 P7 / S0); resolves into the variables above
    /// 4. `<asset-root>/themes/components/*.css` — split component fragments
    ///    (devtools/dock/launcher/menus/notifications/statusbar), loaded in
    ///    deterministic order; carry the status-indicator glyph `::before` rules
    ///    that are unique to the split set (TODO 16)
    /// 5. `<asset-root>/themes/{theme_name}.css` — the active packaged theme
    ///    (overrides the base layers)
    /// 6. `~/.config/liquide/custom.css` — user overrides (highest priority)
    ///
    /// Any CSS found is appended to the shell's stylesheet pipeline.
    fn load_external_css(shell: &mut Shell) {
        // Load exactly one packaged theme. Appending every theme makes the UI
        // a cascade mashup and forces extra style work on every scene rebuild.
        let theme_name =
            std::env::var("LIQUIDE_THEME").unwrap_or_else(|_| "macos-dark".to_string());
        let theme_name = match theme_name.as_str() {
            "macos-dark" | "liquid-glass" | "night" | "sunset" | "midday" => theme_name,
            invalid => {
                tracing::warn!(
                    theme = invalid,
                    "unknown LIQUIDE_THEME, falling back to macos-dark"
                );
                "macos-dark".to_string()
            }
        };
        let themes_dir = Self::resolve_asset_root().join("themes");

        // BASE LAYERS first (before the active theme) so theme rules win on
        // equal-specificity selectors. The order is the single source of truth in
        // `BASE_LAYER_CSS_ORDER`:
        //   variables.css -> components.css -> widgets.css -> {theme}.css -> custom.css
        // - variables.css defines the `:root` design tokens that components.css
        //   and widgets.css reference via `var(--…)`, so it must load first.
        // - components.css carries the shared component styling (notably
        //   `tooltip { position: fixed; z-index: … }` plus popover/dialog/etc.)
        //   that no per-theme file defines — if it is not loaded those components
        //   fall into normal flow at (0,0) (t57-f6b).
        // - widgets.css (t98 P7 / S0) is the reusable `<lq-*>` widget toolkit
        //   base/token layer; loaded AFTER components.css and BEFORE the theme so
        //   the four packaged themes (and user custom.css) restyle the whole
        //   toolkit for free via the semantic tokens.
        for base in Self::BASE_LAYER_CSS_ORDER {
            Self::load_base_layer_css(shell, &themes_dir, base);
        }

        // Split component fragments (TODO 16): loaded after the monolithic
        // components.css and before the theme. The monolithic file and the split
        // set cover mostly-disjoint components; the split set additionally
        // carries the status-indicator glyph `::before` rules (statusbar.css)
        // that exist nowhere else, which the shell relies on for the
        // connection-quality indicator. Loading them here also makes the
        // devtools-watched files affect rendered output.
        Self::load_split_component_css(shell, &themes_dir);

        match Self::resolve_theme_file(&themes_dir, &theme_name) {
            Some(candidate) => match std::fs::read_to_string(&candidate) {
                Ok(_) => {
                    info!(
                        theme = theme_name,
                        "loaded external CSS theme from {:?}", candidate
                    );
                    shell.load_css_theme(&candidate);
                }
                Err(err) => {
                    tracing::warn!(
                        theme = theme_name,
                        ?candidate,
                        error = %err,
                        "failed to read external CSS theme file"
                    );
                }
            },
            None => {
                tracing::warn!(
                    theme = theme_name,
                    themes_dir = ?themes_dir,
                    "external CSS theme not found (tried hyphen/underscore spellings); \
                     using embedded fallback theme"
                );
            }
        }

        // Try user custom CSS
        let home = {
            #[cfg(windows)]
            {
                std::env::var_os("USERPROFILE").map(std::path::PathBuf::from)
            }
            #[cfg(not(windows))]
            {
                std::env::var_os("HOME").map(std::path::PathBuf::from)
            }
        };
        if let Some(home_dir) = home {
            let custom_css = home_dir.join(".config").join("liquide").join("custom.css");
            if custom_css.exists() {
                if let Ok(css) = std::fs::read_to_string(&custom_css) {
                    info!("loaded user custom CSS from {:?}", custom_css);
                    shell.add_stylesheet(&css);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use liquide_shell::Shell;

    #[test]
    fn attaching_remote_tile_sink_starts_a_full_stream_without_restart() {
        let mut desktop = DesktopCompositor::new(128, 128);
        desktop.set_remote_tile_output_enabled(false);
        let mut pixels = Vec::with_capacity(128 * 128 * 4);
        for y in 0..128 {
            for x in 0..128 {
                pixels.extend_from_slice(&[(x / 64) as u8 * 50, (y / 64) as u8 * 50, 42, 255]);
            }
        }
        let pixels = Arc::new(pixels);
        desktop.tiles.encode_frame(&pixels, 128, 128, 512, None);
        assert!(desktop.drain_encoded_batches().is_empty());
        desktop.last_presented_frame = Some(PresentedFrameSnapshot {
            pixels,
            width: 128,
            height: 128,
            stride: 512,
        });

        let (sender, receiver) = liquide_transport::tile_channel::tile_channel();
        desktop.attach_remote_tile_sink(sender);
        let received: Vec<_> = receiver.try_iter().collect();
        assert_eq!(received.len(), 1);
        assert_eq!(
            received[0].tiles.len(),
            4,
            "first batch must cover the screen"
        );
        assert!(desktop.drain_encoded_batches().is_empty());
    }

    #[test]
    fn replacing_remote_tile_sink_reconstructs_latest_pixels_without_input() {
        use liquide_client_renderer::frame::FrameAssembler;
        use liquide_compositor::damage::DamageSet;
        use liquide_compositor::pixel::PixelFormat;
        use liquide_encoder::tile::TileConfig;
        use liquide_transport::tile_channel::tile_channel;

        for disconnect_first in [false, true] {
            let mut desktop = DesktopCompositor::new(128, 128);
            desktop.set_remote_tile_output_enabled(false);
            let mut pixels = Vec::with_capacity(128 * 128 * 4);
            for y in 0..128 {
                for x in 0..128 {
                    pixels.extend_from_slice(&[x as u8, y as u8, 42, 255]);
                }
            }
            let snapshot = |pixels: &[u8]| PresentedFrameSnapshot {
                pixels: Arc::new(pixels.to_vec()),
                width: 128,
                height: 128,
                stride: 512,
            };
            desktop.last_presented_frame = Some(snapshot(&pixels));

            let (sender_a, receiver_a) = tile_channel();
            desktop.attach_remote_tile_sink(sender_a);
            let mut receiver_a = Some(receiver_a);
            assert!(receiver_a.as_ref().unwrap().try_recv().is_some());
            if disconnect_first {
                drop(receiver_a.take());
            }

            // Update one tile. For a disconnected A this queues a batch
            // that depends on A's history, and must not go to B.
            let mut damage = DamageSet::new(64);
            damage.mark_tile(0, 0);
            pixels[0] = 77;
            desktop
                .tiles
                .encode_frame(&pixels, 128, 128, 512, Some(&damage));
            desktop.last_presented_frame = Some(snapshot(&pixels));
            if let Some(receiver_a) = &receiver_a {
                assert!(receiver_a.try_recv().is_some());
            }

            let (sender_b, receiver_b) = tile_channel();
            desktop.attach_remote_tile_sink(sender_b);
            let baseline = receiver_b
                .try_recv()
                .expect("B must receive a baseline while idle");
            let mut client =
                FrameAssembler::new(128, 128, PixelFormat::Bgra8, TileConfig::default());
            client
                .apply_batch(&baseline)
                .expect("B can decode without A's history");
            assert_eq!(client.surface().pixels(), pixels.as_slice());
            assert!(
                receiver_b.try_recv().is_none(),
                "must not replay A's backlog"
            );

            pixels[4] = 91;
            desktop
                .tiles
                .encode_frame(&pixels, 128, 128, 512, Some(&damage));
            let update = receiver_b
                .try_recv()
                .expect("B receives later sparse damage");
            client.apply_batch(&update).unwrap();
            assert_eq!(client.surface().pixels(), pixels.as_slice());
            if let Some(receiver_a) = &receiver_a {
                assert!(receiver_a.try_recv().is_none());
            }
        }
    }

    /// TODO 16: the split `themes/components/*.css` fragments must actually be
    /// loaded into the shell's style set (previously they were dev-watcher-only
    /// and had zero runtime effect). This proves the load chain ingests them —
    /// specifically the status-indicator glyph `::before` rule that is unique to
    /// `statusbar.css` and exists in no other loaded file.
    #[test]
    fn split_component_css_is_loaded_into_shell() {
        let dir = std::env::temp_dir().join(format!(
            "liquide-t67-split-css-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let components = dir.join("components");
        std::fs::create_dir_all(&components).unwrap();

        // The unique runtime-needed rule (the status-indicator glyph) plus a
        // second fragment to prove deterministic multi-file ingestion.
        std::fs::write(
            components.join("statusbar.css"),
            "status-indicator.connected::before { content: \"\u{25CF}\"; }\n",
        )
        .unwrap();
        std::fs::write(
            components.join("dock.css"),
            "dock-item.active { opacity: 1; }\n",
        )
        .unwrap();

        let mut shell = Shell::new(1920.0, 1080.0);
        let sheets_before = shell.stylesheet_count();
        let rules_before = shell.css_rule_count();

        DesktopCompositor::load_split_component_css(&mut shell, &dir);

        assert_eq!(
            shell.stylesheet_count(),
            sheets_before + 2,
            "both split component fragments should be loaded as stylesheets"
        );
        assert!(
            shell.css_rule_count() > rules_before,
            "split component rules (incl. the status-indicator ::before glyph) \
             must reach the loaded style set"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// t100-csswire: the widget toolkit base layer (`widgets.css`) must be wired
    /// into the runtime CSS load order at the canonical position — AFTER
    /// `components.css` and BEFORE the active `{theme}.css` — so the four packaged
    /// themes (and user `custom.css`) restyle the `<lq-*>` toolkit for free. This
    /// asserts the production order constant directly; it fails if `widgets.css`
    /// is omitted, listed before `components.css`, or otherwise mis-ordered.
    #[test]
    fn base_layer_css_order_places_widgets_after_components_before_theme() {
        let order = DesktopCompositor::BASE_LAYER_CSS_ORDER;

        let variables = order
            .iter()
            .position(|f| *f == "variables.css")
            .expect("variables.css must be in the base-layer load order");
        let components = order
            .iter()
            .position(|f| *f == "components.css")
            .expect("components.css must be in the base-layer load order");
        let widgets = order
            .iter()
            .position(|f| *f == "widgets.css")
            .expect("widgets.css must be wired into the base-layer load order");

        assert!(
            variables < components,
            "variables.css must load before components.css (tokens before consumers): {order:?}"
        );
        assert!(
            components < widgets,
            "widgets.css must load AFTER components.css so component defaults are \
             in place before the widget toolkit: {order:?}"
        );
        // The base layers are all loaded BEFORE the active theme + custom.css in
        // `load_external_css`, so widgets being last among the base layers (and
        // present at all) guarantees the canonical
        //   variables -> components -> widgets -> {theme} -> custom
        // order. Guard that it is the final base layer so a future insertion
        // after it (which would push it before the theme is still fine, but a
        // file landing AFTER widgets would change cascade priority unexpectedly).
        assert_eq!(
            order.last().copied(),
            Some("widgets.css"),
            "widgets.css must be the LAST base layer (immediately before the \
             theme) so the theme still wins on equal-specificity selectors: {order:?}"
        );
    }

    /// t100-csswire: prove `widgets.css` actually reaches the shell's loaded
    /// style set through the real loader (not merely listed). Mirrors
    /// `split_component_css_is_loaded_into_shell` for the widget base layer.
    #[test]
    fn widgets_css_is_loaded_into_shell() {
        let dir = std::env::temp_dir().join(format!(
            "liquide-t100-widgets-css-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        // A real, parseable widget rule unique to this file.
        std::fs::write(
            dir.join("widgets.css"),
            "lq-button { display: inline-flex; padding: 8; }\n",
        )
        .unwrap();

        let mut shell = Shell::new(1920.0, 1080.0);
        let sheets_before = shell.stylesheet_count();
        let rules_before = shell.css_rule_count();

        DesktopCompositor::load_base_layer_css(&mut shell, &dir, "widgets.css");

        assert_eq!(
            shell.stylesheet_count(),
            sheets_before + 1,
            "widgets.css must be loaded as a stylesheet into the shell"
        );
        assert!(
            shell.css_rule_count() > rules_before,
            "the widget toolkit rules must reach the loaded style set"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    /// t100-csswire: when the on-disk asset is absent, the EMBEDDED in-binary
    /// fallback must still carry the widget toolkit (prior work flagged the
    /// embedded path diverged from disk). Driving `load_base_layer_css` against a
    /// directory with NO `widgets.css` must still add a stylesheet with real
    /// rules from the bundled `include_str!` copy.
    #[test]
    fn embedded_base_layer_fallback_includes_widgets() {
        // A non-existent directory: forces the on-disk read to fail.
        let missing = std::env::temp_dir().join(format!(
            "liquide-t100-embedded-missing-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));

        // The embedded copy itself must be non-empty and recognizably widgets.
        let embedded = DesktopCompositor::embedded_base_layer_css("widgets.css")
            .expect("widgets.css must have an embedded in-binary fallback");
        assert!(
            embedded.contains("@layer widgets"),
            "embedded widgets fallback must be the real widget toolkit CSS"
        );

        let mut shell = Shell::new(1920.0, 1080.0);
        let sheets_before = shell.stylesheet_count();

        DesktopCompositor::load_base_layer_css(&mut shell, &missing, "widgets.css");

        assert_eq!(
            shell.stylesheet_count(),
            sheets_before + 1,
            "embedded widgets.css fallback must load even when the on-disk asset \
             is missing so widget styling works in the in-binary path"
        );
    }

    /// A missing `components/` directory is a benign no-op: the monolithic +
    /// theme set remains the loaded source of truth.
    #[test]
    fn missing_split_component_dir_is_noop() {
        let dir = std::env::temp_dir().join(format!(
            "liquide-t67-no-split-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        // Note: `dir` intentionally does not exist / has no `components/` child.

        let mut shell = Shell::new(1920.0, 1080.0);
        let sheets_before = shell.stylesheet_count();

        DesktopCompositor::load_split_component_css(&mut shell, &dir);

        assert_eq!(
            shell.stylesheet_count(),
            sheets_before,
            "missing split component directory must not change the style set"
        );
    }
}
