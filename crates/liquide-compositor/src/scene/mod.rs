//! Scene graph node types for the compositor.
//!
//! The scene graph is a hierarchical tree of nodes, each representing a visual
//! element on the desktop. The compositor walks the tree, flattens it into a
//! z-sorted list of visible leaf nodes, and hands that list to the renderer.

mod background;
mod cursor;
mod decoration;
mod effects;
mod text;

// Re-export everything so external crates see no change.
pub use background::*;
pub use cursor::*;
pub use decoration::*;
pub use effects::*;
pub use text::*;

use std::sync::{Arc, OnceLock};

use crate::geometry::{Affine2D, Rect};
use crate::pixel::{Color, PixelFormat};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Default)]
struct SceneClip {
    bounds: Option<Rect>,
    radius: (f32, f32, f32, f32),
}

/// Unique identifier for a scene graph node.
pub type NodeId = u64;

/// Properties carried by every scene graph node.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NodeProperties {
    /// Bounding rectangle in parent-relative coordinates.
    pub bounds: Rect,
    /// Opacity (0.0 = fully transparent, 1.0 = fully opaque).
    pub opacity: f32,
    /// Local transform applied before rendering.
    pub transform: Affine2D,
    /// Optional clip rectangle (in parent coordinates).
    pub clip: Option<Rect>,
    /// Whether the node is visible.
    pub visible: bool,
    /// Z-order within the parent (higher = on top).
    pub z_order: u32,
    /// Per-corner border radius (top-left, top-right, bottom-right, bottom-left).
    /// Used for rounded backgrounds, gradient fills, images, and clip paths.
    #[serde(default)]
    pub corner_radius: (f32, f32, f32, f32),
    /// Per-corner clip radius for rounded overflow clipping (top-left, top-right, bottom-right, bottom-left).
    /// When set with a clip rect, creates a rounded clip mask.
    #[serde(default)]
    pub clip_radius: (f32, f32, f32, f32),
}

impl NodeProperties {
    /// Create default properties for the given bounds.
    #[must_use]
    pub fn new(bounds: Rect) -> Self {
        Self {
            bounds,
            opacity: 1.0,
            transform: Affine2D::identity(),
            clip: None,
            visible: true,
            z_order: 0,
            corner_radius: (0.0, 0.0, 0.0, 0.0),
            clip_radius: (0.0, 0.0, 0.0, 0.0),
        }
    }

    /// Set the opacity.
    #[must_use]
    pub fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity;
        self
    }

    /// Set the local transform.
    #[must_use]
    pub fn with_transform(mut self, transform: Affine2D) -> Self {
        self.transform = transform;
        self
    }

    /// Set the clip rectangle.
    #[must_use]
    pub fn with_clip(mut self, clip: Rect) -> Self {
        self.clip = Some(clip);
        self
    }

    /// Set the z-order.
    #[must_use]
    pub fn with_z_order(mut self, z: u32) -> Self {
        self.z_order = z;
        self
    }

    /// Set visibility.
    #[must_use]
    pub fn with_visible(mut self, visible: bool) -> Self {
        self.visible = visible;
        self
    }

    /// Set corner radii (top-left, top-right, bottom-right, bottom-left).
    #[must_use]
    pub fn with_corner_radius(mut self, radius: (f32, f32, f32, f32)) -> Self {
        self.corner_radius = radius;
        self
    }

    /// Returns `true` if any corner radius is non-zero.
    #[must_use]
    pub fn has_border_radius(&self) -> bool {
        let (tl, tr, br, bl) = self.corner_radius;
        tl > 0.5 || tr > 0.5 || br > 0.5 || bl > 0.5
    }
}

/// Image fit mode for `SceneNodeKind::Image`.
///
/// `Eq`/`Hash` are intentionally not derived because the `Sized` variant
/// carries `f32` dimensions. Use `PartialEq` (`==`) for comparisons.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum ImageFit {
    /// Scale to fill bounds, preserving aspect ratio (may crop).
    Cover,
    /// Scale to fit within bounds, preserving aspect ratio (may letterbox).
    Contain,
    /// Stretch to exactly fill bounds (may distort).
    Fill,
    /// No scaling — display at natural size.
    None,
    /// Explicit size in logical pixels (CSS `background-size: <w> <h>`).
    ///
    /// The image is scaled to exactly `width` x `height` and positioned at the
    /// node's top-left (callers position via the node bounds). Unlike `Fill`,
    /// the size is decoupled from the node bounds, so it can tile or be smaller
    /// than the box.
    Sized { width: f32, height: f32 },
}

/// A reference to pixel data from a Wayland client surface.
#[derive(Debug, Clone)]
pub struct SurfaceBuffer {
    /// Raw pixel data (shared via `Arc` to avoid cloning megabytes during
    /// scene flattening — cloning an `Arc` is just an atomic increment).
    pub pixels: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    /// Bytes per row (may include padding).
    pub stride: u32,
    pub format: PixelFormat,
}

impl SurfaceBuffer {
    /// Produce a tightly-packed copy of this buffer bilinearly scaled to
    /// `dst_w` x `dst_h` (t93-e6 cheap window thumbnails / gap #1).
    ///
    /// Used to fit a captured window region into an overview tile. The result
    /// has `stride == dst_w * bpp` (no padding) so it can be blitted directly.
    /// The sampler is a deterministic bilinear filter (clamped edges) — the same
    /// math the renderer-cpu image path uses when scaling — so the capture /
    /// golden path stays byte-stable for a given input. A request for a 1:1 size
    /// returns an exact tight copy (no resampling).
    ///
    /// A zero-size request, an empty source, or a non-`Bgra8`/`Rgba8` format
    /// (the only 4-byte interleaved formats this samples) yields a `1x1`
    /// transparent buffer so callers always get a paintable surface.
    #[must_use]
    pub fn scaled_to(&self, dst_w: u32, dst_h: u32) -> SurfaceBuffer {
        let bpp = self.format.bytes_per_pixel();

        let transparent = || SurfaceBuffer {
            pixels: Arc::new(vec![0u8; bpp as usize]),
            width: 1,
            height: 1,
            stride: bpp,
            format: self.format,
        };

        if dst_w == 0 || dst_h == 0 || self.width == 0 || self.height == 0 {
            return transparent();
        }
        // This sampler reads 4 interleaved bytes per texel.
        if bpp != 4 {
            return transparent();
        }

        let src = self.pixels.as_slice();
        let out_stride = (dst_w * 4) as usize;
        let mut out = vec![0u8; out_stride * dst_h as usize];

        let sw = self.width;
        let sh = self.height;
        let src_stride = self.stride as usize;

        let texel = |x: u32, y: u32| -> [f32; 4] {
            let i = y as usize * src_stride + x as usize * 4;
            if i + 3 < src.len() {
                [
                    src[i] as f32,
                    src[i + 1] as f32,
                    src[i + 2] as f32,
                    src[i + 3] as f32,
                ]
            } else {
                [0.0; 4]
            }
        };

        // 1:1 — exact tight copy, no resampling (deterministic identity path).
        if dst_w == sw && dst_h == sh {
            for y in 0..sh {
                for x in 0..sw {
                    let t = texel(x, y);
                    let o = y as usize * out_stride + x as usize * 4;
                    out[o] = t[0] as u8;
                    out[o + 1] = t[1] as u8;
                    out[o + 2] = t[2] as u8;
                    out[o + 3] = t[3] as u8;
                }
            }
            return SurfaceBuffer {
                pixels: Arc::new(out),
                width: dst_w,
                height: dst_h,
                stride: dst_w * 4,
                format: self.format,
            };
        }

        let dw = dst_w as f32;
        let dh = dst_h as f32;
        let fsw = sw as f32;
        let fsh = sh as f32;
        let clamp_x = |v: f32| -> u32 { (v as i32).clamp(0, sw as i32 - 1) as u32 };
        let clamp_y = |v: f32| -> u32 { (v as i32).clamp(0, sh as i32 - 1) as u32 };

        for dst_y in 0..dst_h {
            let rel_y = (dst_y as f32 + 0.5) / dh;
            let fy = rel_y * fsh - 0.5;
            let y0 = fy.floor();
            let ty = fy - y0;
            let ya = clamp_y(y0);
            let yb = clamp_y(y0 + 1.0);
            for dst_x in 0..dst_w {
                let rel_x = (dst_x as f32 + 0.5) / dw;
                let fx = rel_x * fsw - 0.5;
                let x0 = fx.floor();
                let tx = fx - x0;
                let xa = clamp_x(x0);
                let xb = clamp_x(x0 + 1.0);

                let c00 = texel(xa, ya);
                let c10 = texel(xb, ya);
                let c01 = texel(xa, yb);
                let c11 = texel(xb, yb);

                let o = dst_y as usize * out_stride + dst_x as usize * 4;
                for k in 0..4 {
                    let top = c00[k] + (c10[k] - c00[k]) * tx;
                    let bot = c01[k] + (c11[k] - c01[k]) * tx;
                    out[o + k] = (top + (bot - top) * ty + 0.5) as u8;
                }
            }
        }

        SurfaceBuffer {
            pixels: Arc::new(out),
            width: dst_w,
            height: dst_h,
            stride: dst_w * 4,
            format: self.format,
        }
    }
}

/// The type-specific payload of a scene graph node.
#[derive(Debug, Clone)]
pub enum SceneNodeKind {
    /// Root of the scene tree.
    Root,
    /// Desktop wallpaper / solid background.
    Background { color: Color },
    /// Pre-blurred wallpaper cache.
    BlurCache,
    /// A workspace container (only the active workspace is visible).
    Workspace { index: u32 },
    /// A toplevel Wayland client surface.
    Surface {
        surface_id: u64,
        buffer: Option<SurfaceBuffer>,
    },
    /// Drop shadow behind a surface.
    Shadow {
        spread: f32,
        blur_radius: f32,
        color: Color,
        corner_radius: f32,
    },
    /// Server-side window decoration (title bar, borders).
    Decoration {
        title: Option<String>,
        title_color: Color,
        background: Color,
        border_color: Color,
        border_width: f32,
        corner_radius: f32,
        button_state: DecorationButtons,
        button_colors: DecorationColors,
        button_layout: DecorationLayout,
    },
    /// Child surface (subsurface, popup).
    ChildSurface {
        surface_id: u64,
        buffer: Option<SurfaceBuffer>,
    },
    /// Transient overlay (tooltip, menu, drag-and-drop feedback).
    Overlay,
    /// Glass panel (dock, status bar, notification).
    Glass(GlassParams),
    /// Blurred backdrop region behind glass.
    BlurBackdrop,
    /// Color tint overlay for glass.
    Tint { color: Color },
    /// Content rendered on a glass surface (text, icons, widgets).
    Content,
    /// Shell layer (layer-shell surfaces).
    ShellLayer,
    /// Software cursor with context-sensitive shape.
    Cursor { shape: CursorShape },
    /// Text label rendered with the font system.
    Text {
        text: String,
        color: Color,
        /// Legacy scale factor (1 = 16px base). Used when font_family is empty.
        scale: u32,
        /// Font family name (e.g. "Manrope", "Inter"). Empty = bitmap fallback.
        font_family: String,
        /// Font size in logical pixels (e.g. 14.0). 0 = use scale-based sizing.
        font_size: f32,
        /// Font weight (100–900, 400 = Regular, 700 = Bold).
        font_weight: u16,
        /// Whether the text is italic.
        font_style_italic: bool,
        /// Letter-spacing adjustment in pixels.
        letter_spacing: f32,
        /// Word-spacing adjustment in pixels.
        word_spacing: f32,
        /// Line-height in pixels.
        line_height: f32,
        /// Text alignment: 0=start/left, 1=center, 2=right/end, 3=justify.
        text_align: u8,
        /// Text transform: 0=none, 1=capitalize, 2=uppercase, 3=lowercase.
        text_transform: u8,
        /// Text overflow: 0=clip, 1=ellipsis.
        text_overflow: u8,
        /// White-space handling: 0=normal, 1=nowrap, 2=pre, 3=pre-wrap, 4=pre-line, 5=break-spaces.
        white_space: u8,
        /// CSS `word-break`: where soft line breaks may occur inside the run.
        word_break: WordBreak,
        /// Text indent in pixels (first line).
        text_indent: f32,
        /// Optional text decoration (underline/strikethrough etc.).
        text_decoration: Option<TextDecoration>,
        /// Optional text shadows.
        text_shadows: Vec<TextShadow>,
        /// Optional CSS `text-emphasis` marks drawn over/under each character.
        text_emphasis: Option<TextEmphasis>,
    },
    /// Built-in vector icon rendered at the node bounds.
    Icon { icon_id: u32, color: Color },
    /// Isolated render layer with custom blend mode (for compositing groups).
    RenderLayer {
        blend_mode: crate::pixel::BlendMode,
        isolate: bool,
    },
    /// Arbitrary clip path (circle, rounded rect, or polygon).
    ClipPath { clip_kind: ClipPathKind },
    /// Post-processing filter chain applied to children.
    Filter { filters: Vec<FilterSpec> },
    /// Brackets a CSS filter group in the flat paint order. The opening
    /// marker is `None`; the closing marker carries the filter chain.
    /// Both markers have the same bounds, including the filter halo.
    FilterGroup { filters: Option<Vec<FilterSpec>> },
    /// Backdrop filter chain (blur/brightness/etc. behind element).
    BackdropFilter { filters: Vec<BackdropFilterSpec> },
    /// Decoded image content (PNG, BMP, etc.).
    Image {
        image_id: u64,
        width: u32,
        height: u32,
        fit: ImageFit,
    },
    /// Gradient fill across the node bounds.
    GradientFill { gradient: GradientSpec },
    /// SVG path element with fill and stroke.
    SvgPath {
        /// SVG `d` path data string.
        d: String,
        /// Fill color (None = no fill).
        fill: Option<Color>,
        /// Stroke color.
        stroke: Color,
        /// Stroke width in pixels.
        stroke_width: f32,
    },
    /// Full background specification (color + image + gradients).
    BackgroundFill { background: BackgroundSpec },
    /// Outline (rendered outside the border box).
    Outline { outline: OutlineSpec },
    /// Multiple box shadows (CSS box-shadow, supports inset).
    BoxShadows { shadows: Vec<BoxShadowSpec> },
    /// Mask applied to children (CSS mask / mask-image).
    Mask { mask: MaskSpec },
    /// Border with per-side styling.
    Border {
        sides: BorderSides,
        radius: (f32, f32, f32, f32), // top-left, top-right, bottom-right, bottom-left
    },
    /// Border image (CSS border-image).
    BorderImage { spec: BorderImageSpec },
    /// Text input caret — a blinking vertical insertion cursor.
    ///
    /// The node bounds define the position and height of the caret.
    /// The `width` field controls the caret thickness (typically 1–2 px).
    /// Callers control blink state by including or excluding this node
    /// from the scene on each frame.
    TextCaret {
        /// Caret color.
        color: Color,
        /// Caret width in logical pixels (typically 1.0–2.0).
        width: f32,
    },
    /// Highlight overlay for element inspection / selection feedback.
    ///
    /// Draws a semi-transparent filled rectangle with an optional border,
    /// typically used to highlight hovered or selected elements in the
    /// viewport during devtools inspection.
    SelectionOverlay {
        /// Fill color (semi-transparent).
        fill: Color,
        /// Border color.
        border_color: Color,
        /// Border width.
        border_width: f32,
    },
    /// Lock screen overlay.
    LockScreen,
    /// Emergency crash overlay.
    CrashScreen,
}

impl SceneNodeKind {
    /// Extract the `white_space` value from a `Text` variant, if applicable.
    /// Returns `None` for non-text node kinds.
    pub fn text_white_space(&self) -> Option<u8> {
        match self {
            SceneNodeKind::Text { white_space, .. } => Some(*white_space),
            _ => None,
        }
    }
}

/// Guard against pathologically deep scene trees (stack overflow prevention).
const MAX_SCENE_DEPTH: u32 = 512;

/// Tracks whether the scene-depth-cap warning has already been emitted, so a
/// pathological scene that re-truncates every frame logs ONCE instead of
/// flooding (t84 / t83-R5: the cap is a graceful guard, but truncating it
/// silently turns dropped content into an unexplained "hole"). Reset is not
/// needed — a single signal that the cap was reached is enough to investigate.
static SCENE_DEPTH_CAP_WARNED: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Emit a one-shot warning that [`MAX_SCENE_DEPTH`] was hit and a subtree was
/// dropped. Rate-limited to a single message for the process lifetime.
#[cold]
fn warn_scene_depth_cap_once() {
    if !SCENE_DEPTH_CAP_WARNED.swap(true, std::sync::atomic::Ordering::Relaxed) {
        tracing::warn!(
            max_depth = MAX_SCENE_DEPTH,
            "scene tree exceeded MAX_SCENE_DEPTH during flatten; deepest subtree dropped (content may be missing). This warning is emitted once."
        );
    }
}

/// A node in the compositor's scene graph.
#[derive(Debug)]
pub struct SceneNode {
    /// Unique node identifier.
    pub id: NodeId,
    /// The type-specific payload.
    pub kind: SceneNodeKind,
    /// Shared handle reused by flattening so repeated frames avoid deep-cloning
    /// heavy payloads like text strings and filter vectors.
    kind_shared: OnceLock<Arc<SceneNodeKind>>,
    /// Common visual properties.
    pub properties: NodeProperties,
    /// Child nodes (rendered in z-order).
    pub children: Vec<SceneNode>,
}

impl Clone for SceneNode {
    fn clone(&self) -> Self {
        let kind_shared = OnceLock::new();
        if let Some(kind) = self.kind_shared.get() {
            let _ = kind_shared.set(Arc::clone(kind));
        }
        Self {
            id: self.id,
            kind: self.kind.clone(),
            kind_shared,
            properties: self.properties.clone(),
            children: self.children.clone(),
        }
    }
}

impl SceneNode {
    /// Create a new scene node with no children.
    #[must_use]
    pub fn new(id: NodeId, kind: SceneNodeKind, properties: NodeProperties) -> Self {
        Self {
            id,
            kind,
            kind_shared: OnceLock::new(),
            properties,
            children: Vec::new(),
        }
    }

    /// Replace the node kind and invalidate the shared flatten cache.
    pub fn set_kind(&mut self, kind: SceneNodeKind) {
        self.kind = kind;
        self.kind_shared = OnceLock::new();
    }

    fn kind_handle(&self) -> Arc<SceneNodeKind> {
        Arc::clone(self.kind_shared.get_or_init(|| Arc::new(self.kind.clone())))
    }

    /// Append a child node.
    pub fn add_child(&mut self, child: SceneNode) {
        self.children.push(child);
    }

    /// Walk the tree depth-first in z-order, calling the visitor on each node
    /// with the accumulated absolute transform and effective opacity.
    pub fn walk<F: FnMut(&SceneNode, &Affine2D, f32)>(&self, visitor: &mut F) {
        self.walk_inner(&Affine2D::identity(), 1.0, visitor, 0);
    }

    fn walk_inner<F: FnMut(&SceneNode, &Affine2D, f32)>(
        &self,
        parent_transform: &Affine2D,
        parent_opacity: f32,
        visitor: &mut F,
        depth: u32,
    ) {
        if depth >= MAX_SCENE_DEPTH {
            return;
        }

        if !self.properties.visible {
            return;
        }

        let effective_opacity = parent_opacity * self.properties.opacity;

        // Compose: translation from bounds origin + local transform
        let local = Affine2D::translation(self.properties.bounds.x, self.properties.bounds.y)
            .then(&self.properties.transform);
        let absolute = local.then(parent_transform);

        visitor(self, &absolute, effective_opacity);

        // Sort children by z-order before walking.
        // Use a stack-allocated array for small child counts to avoid
        // heap allocation on every node traversal.
        let n = self.children.len();
        if n <= 1 {
            // 0 or 1 children — no sorting needed
            for child in &self.children {
                child.walk_inner(&absolute, effective_opacity, visitor, depth + 1);
            }
        } else if n <= 16 {
            // Small child count — use stack array
            let mut indices = [0u16; 16];
            for (i, index) in indices[..n].iter_mut().enumerate() {
                *index = i as u16;
            }
            indices[..n].sort_by(|&a, &b| {
                self.children[a as usize]
                    .properties
                    .z_order
                    .cmp(&self.children[b as usize].properties.z_order)
                    .then_with(|| {
                        self.children[a as usize]
                            .id
                            .cmp(&self.children[b as usize].id)
                    })
            });
            for &i in &indices[..n] {
                self.children[i as usize].walk_inner(
                    &absolute,
                    effective_opacity,
                    visitor,
                    depth + 1,
                );
            }
        } else {
            // Fallback to heap-allocated sort for large child counts
            let mut sorted_indices: Vec<usize> = (0..n).collect();
            sorted_indices.sort_by(|&a, &b| {
                self.children[a]
                    .properties
                    .z_order
                    .cmp(&self.children[b].properties.z_order)
                    .then_with(|| self.children[a].id.cmp(&self.children[b].id))
            });
            for &i in &sorted_indices {
                self.children[i].walk_inner(&absolute, effective_opacity, visitor, depth + 1);
            }
        }
    }

    /// Find a node by ID using depth-first search.
    #[must_use]
    pub fn find(&self, id: NodeId) -> Option<&SceneNode> {
        self.find_inner(id, 0)
    }

    fn find_inner(&self, id: NodeId, depth: u32) -> Option<&SceneNode> {
        if depth >= MAX_SCENE_DEPTH {
            return None;
        }
        if self.id == id {
            return Some(self);
        }
        for child in &self.children {
            if let Some(found) = child.find_inner(id, depth + 1) {
                return Some(found);
            }
        }
        None
    }

    /// Find a node by ID (mutable) using depth-first search.
    pub fn find_mut(&mut self, id: NodeId) -> Option<&mut SceneNode> {
        self.find_mut_inner(id, 0)
    }

    fn find_mut_inner(&mut self, id: NodeId, depth: u32) -> Option<&mut SceneNode> {
        if depth >= MAX_SCENE_DEPTH {
            return None;
        }
        if self.id == id {
            return Some(self);
        }
        for child in &mut self.children {
            if let Some(found) = child.find_mut_inner(id, depth + 1) {
                return Some(found);
            }
        }
        None
    }

    /// Remove a direct or nested child by ID, returning it if found.
    pub fn remove_child(&mut self, id: NodeId) -> Option<SceneNode> {
        // Check direct children first
        if let Some(pos) = self.children.iter().position(|c| c.id == id) {
            return Some(self.children.remove(pos));
        }
        // Recurse into children
        for child in &mut self.children {
            if let Some(removed) = child.remove_child(id) {
                return Some(removed);
            }
        }
        None
    }

    /// Replace a node by ID with a new node, returning the old node if found.
    pub fn replace_child(&mut self, id: NodeId, new: SceneNode) -> Option<SceneNode> {
        // Check direct children
        for child in &mut self.children {
            if child.id == id {
                let old = std::mem::replace(child, new);
                return Some(old);
            }
        }
        // Recurse
        for child in &mut self.children {
            if let Some(old) = child.replace_child(id, new.clone()) {
                return Some(old);
            }
        }
        None
    }

    /// Move a child node to new bounds.
    pub fn move_child(&mut self, id: NodeId, new_bounds: Rect) {
        if let Some(node) = self.find_mut(id) {
            node.properties.bounds = new_bounds;
        }
    }

    /// Set the opacity of a node by ID.
    pub fn set_opacity(&mut self, id: NodeId, opacity: f32) {
        if let Some(node) = self.find_mut(id) {
            node.properties.opacity = opacity;
        }
    }

    /// List all descendant node IDs (depth-first order, excludes self).
    #[must_use]
    pub fn descendants(&self) -> Vec<NodeId> {
        let mut result = Vec::new();
        self.descendants_inner(&mut result, 0);
        result
    }

    fn descendants_inner(&self, result: &mut Vec<NodeId>, depth: u32) {
        if depth >= MAX_SCENE_DEPTH {
            return;
        }
        for child in &self.children {
            result.push(child.id);
            child.descendants_inner(result, depth + 1);
        }
    }

    /// Compute the depth of the subtree (0 for a leaf, 1+ for internal nodes).
    #[must_use]
    pub fn depth(&self) -> u32 {
        self.depth_inner(0)
    }

    fn depth_inner(&self, depth: u32) -> u32 {
        if depth >= MAX_SCENE_DEPTH {
            return depth;
        }
        if self.children.is_empty() {
            return 0;
        }
        self.children
            .iter()
            .map(|c| c.depth_inner(depth + 1) + 1)
            .max()
            .unwrap_or(0)
    }

    /// Total number of descendants (recursive child count, excludes self).
    #[must_use]
    pub fn child_count(&self) -> usize {
        self.child_count_inner(0)
    }

    fn child_count_inner(&self, depth: u32) -> usize {
        if depth >= MAX_SCENE_DEPTH {
            return 0;
        }
        let mut count = self.children.len();
        for child in &self.children {
            count += child.child_count_inner(depth + 1);
        }
        count
    }

    /// Walk the tree depth-first in z-order with mutable access,
    /// calling the visitor on each visible node.
    pub fn walk_mut<F: FnMut(&mut SceneNode)>(&mut self, visitor: &mut F) {
        self.walk_mut_inner(visitor, 0);
    }

    fn walk_mut_inner<F: FnMut(&mut SceneNode)>(&mut self, visitor: &mut F, depth: u32) {
        if depth >= MAX_SCENE_DEPTH {
            return;
        }

        if !self.properties.visible {
            return;
        }
        visitor(self);
        // Sort children indices by z-order before walking.
        let n = self.children.len();
        if n <= 1 {
            for child in &mut self.children {
                child.walk_mut_inner(visitor, depth + 1);
            }
        } else if n <= 16 {
            let mut indices = [0u16; 16];
            for (i, index) in indices[..n].iter_mut().enumerate() {
                *index = i as u16;
            }
            indices[..n].sort_by(|&a, &b| {
                self.children[a as usize]
                    .properties
                    .z_order
                    .cmp(&self.children[b as usize].properties.z_order)
                    .then_with(|| {
                        self.children[a as usize]
                            .id
                            .cmp(&self.children[b as usize].id)
                    })
            });
            for &i in &indices[..n] {
                self.children[i as usize].walk_mut_inner(visitor, depth + 1);
            }
        } else {
            let mut sorted_indices: Vec<usize> = (0..n).collect();
            sorted_indices.sort_by(|&a, &b| {
                self.children[a]
                    .properties
                    .z_order
                    .cmp(&self.children[b].properties.z_order)
                    .then_with(|| self.children[a].id.cmp(&self.children[b].id))
            });
            for &i in &sorted_indices {
                self.children[i].walk_mut_inner(visitor, depth + 1);
            }
        }
    }

    /// Flatten the tree into a z-sorted list of visible leaf nodes with
    /// computed absolute bounds and transforms.
    #[must_use]
    pub fn flatten(&self) -> Vec<FlatNode> {
        let mut result = Vec::new();
        self.flatten_into(&mut result);
        result
    }

    /// Flatten the tree into `output`, reusing its allocation.
    ///
    /// Equivalent to [`flatten()`](Self::flatten) but clears and fills the
    /// caller-provided `Vec` instead of allocating a new one each frame.
    pub fn flatten_into(&self, output: &mut Vec<FlatNode>) {
        output.clear();
        let mut sorted_indices_scratch = Vec::new();
        self.flatten_walk(
            &Affine2D::identity(),
            1.0,
            SceneClip::default(),
            output,
            0,
            &mut sorted_indices_scratch,
        );
    }

    /// Recursive helper for [`flatten_into`](Self::flatten_into) that
    /// accumulates transforms, opacity, clip rectangles and clip radii.
    fn flatten_walk(
        &self,
        parent_transform: &Affine2D,
        parent_opacity: f32,
        parent_clip: SceneClip,
        output: &mut Vec<FlatNode>,
        depth: u32,
        sorted_indices_scratch: &mut Vec<usize>,
    ) {
        if depth >= MAX_SCENE_DEPTH {
            // The flatten path is the one that produces visible FlatNodes — a cap
            // hit here SILENTLY drops a subtree from the rendered output. Signal
            // it once (t84 / t83-R5) instead of failing silent.
            warn_scene_depth_cap_once();
            return;
        }

        if !self.properties.visible {
            return;
        }

        let effective_opacity = parent_opacity * self.properties.opacity;

        // Fully transparent nodes (and their subtrees, since opacity is
        // multiplicative down the tree) contribute no visible pixels. Emitting
        // them risks z-order anomalies and wasted work in renderers that do not
        // themselves skip opacity==0 (HIGH-001). Prune them here.
        if effective_opacity < 1e-5 {
            return;
        }

        let local = Affine2D::translation(self.properties.bounds.x, self.properties.bounds.y)
            .then(&self.properties.transform);
        let abs_transform = local.then(parent_transform);

        // Accumulate clip: intersect the parent's absolute clip with this
        // node's own clip (transformed to absolute coordinates).
        //
        // `clip` is documented as being in PARENT coordinates, so it must be
        // mapped to absolute space by the PARENT transform only. Using
        // `abs_transform` here would double-apply this node's own bounds
        // translation + local transform, shifting every non-origin clip.
        let node_abs_clip = self
            .properties
            .clip
            .map(|c| parent_transform.transform_rect(c));
        // When two clips are present but do not overlap, the intersection is
        // empty: this node and its whole subtree are fully clipped out and can
        // never paint a visible pixel. Earlier code substituted a zero-area
        // `Rect::new(0,0,0,0)` clip and still emitted the node, which made it
        // (and its descendants) silently invisible — a visual "hole" in
        // non-overlapping clip hierarchies. Detect the empty intersection and
        // prune the subtree instead (CRITICAL-002).
        let effective_clip = match (parent_clip.bounds, node_abs_clip) {
            (Some(pc), Some(nc)) => match pc.intersection(&nc) {
                Some(clip) => Some(clip),
                // Empty intersection: nothing here (or below) is visible.
                None => return,
            },
            (Some(pc), None) => Some(pc),
            (None, Some(nc)) => Some(nc),
            (None, None) => None,
        };
        // A clip that is itself zero-area (e.g. a node clipping to an empty
        // rect, or a parent clip already collapsed to nothing) is equally
        // unpaintable; prune it too rather than emit an invisible node.
        if effective_clip.is_some_and(|clip| clip.width <= 0.0 || clip.height <= 0.0) {
            return;
        }

        // Accumulate clip radius: if the child has its own clip with a
        // radius, use the child's; otherwise inherit the parent's radius
        // when the parent's clip is still in effect.
        let effective_clip_radius = if self.properties.clip.is_some() {
            self.properties.clip_radius
        } else if parent_clip.bounds.is_some() {
            parent_clip.radius
        } else {
            (0.0, 0.0, 0.0, 0.0)
        };

        // Emit a FlatNode for visual nodes only.
        let is_visual = !matches!(
            self.kind,
            SceneNodeKind::Root | SceneNodeKind::Workspace { .. }
        );

        if is_visual {
            let abs_bounds = abs_transform.transform_rect(Rect::new(
                0.0,
                0.0,
                self.properties.bounds.width,
                self.properties.bounds.height,
            ));

            output.push(FlatNode {
                id: self.id,
                kind: self.kind_handle(),
                absolute_bounds: abs_bounds,
                absolute_transform: abs_transform,
                clip: effective_clip,
                opacity: effective_opacity,
                z_order: self.properties.z_order,
                corner_radius: self.properties.corner_radius,
                clip_radius: effective_clip_radius,
            });
        }

        // Recurse into children sorted by z-order (same logic as walk_inner).
        let n = self.children.len();
        if n <= 1 {
            for child in &self.children {
                child.flatten_walk(
                    &abs_transform,
                    effective_opacity,
                    SceneClip {
                        bounds: effective_clip,
                        radius: effective_clip_radius,
                    },
                    output,
                    depth + 1,
                    sorted_indices_scratch,
                );
            }
        } else if n <= 16 {
            let mut indices = [0u16; 16];
            for (i, index) in indices[..n].iter_mut().enumerate() {
                *index = i as u16;
            }
            indices[..n].sort_by(|&a, &b| {
                self.children[a as usize]
                    .properties
                    .z_order
                    .cmp(&self.children[b as usize].properties.z_order)
                    .then_with(|| {
                        self.children[a as usize]
                            .id
                            .cmp(&self.children[b as usize].id)
                    })
            });
            for &i in &indices[..n] {
                self.children[i as usize].flatten_walk(
                    &abs_transform,
                    effective_opacity,
                    SceneClip {
                        bounds: effective_clip,
                        radius: effective_clip_radius,
                    },
                    output,
                    depth + 1,
                    sorted_indices_scratch,
                );
            }
        } else {
            let mut sorted_indices = std::mem::take(sorted_indices_scratch);
            sorted_indices.clear();
            sorted_indices.extend(0..n);
            sorted_indices.sort_by(|&a, &b| {
                self.children[a]
                    .properties
                    .z_order
                    .cmp(&self.children[b].properties.z_order)
                    .then_with(|| self.children[a].id.cmp(&self.children[b].id))
            });
            for &i in &sorted_indices {
                self.children[i].flatten_walk(
                    &abs_transform,
                    effective_opacity,
                    SceneClip {
                        bounds: effective_clip,
                        radius: effective_clip_radius,
                    },
                    output,
                    depth + 1,
                    sorted_indices_scratch,
                );
            }
            *sorted_indices_scratch = sorted_indices;
        }
    }
}

/// A flattened scene node after tree walking, ready for rendering.
#[derive(Debug, Clone)]
pub struct FlatNode {
    /// The node's unique identifier.
    pub id: NodeId,
    /// The type-specific payload.
    pub kind: Arc<SceneNodeKind>,
    /// Bounding rectangle in absolute (screen) coordinates.
    pub absolute_bounds: Rect,
    /// Accumulated absolute transform.
    pub absolute_transform: Affine2D,
    /// Clip rectangle in absolute coordinates (if any).
    pub clip: Option<Rect>,
    /// Effective opacity (accumulated from ancestors).
    pub opacity: f32,
    /// Z-order within parent.
    pub z_order: u32,
    /// Per-corner border radius (top-left, top-right, bottom-right, bottom-left).
    pub corner_radius: (f32, f32, f32, f32),
    /// Per-corner clip radius for rounded overflow clipping.
    pub clip_radius: (f32, f32, f32, f32),
}

impl FlatNode {
    /// Borrow the flattened node kind.
    #[must_use]
    pub fn kind_ref(&self) -> &SceneNodeKind {
        self.kind.as_ref()
    }
}

#[cfg(test)]
mod flatten_clip_tests {
    use super::*;
    use crate::pixel::Color;

    // Regression for t49-e1-F3: a node's `clip` is in PARENT coordinates, so
    // flattening must map it to absolute space by the PARENT transform only.
    // The previous code used `abs_transform`, which already folds in the
    // node's OWN bounds translation + local transform, shifting every
    // non-origin clip by the node's bounds origin.
    #[test]
    fn non_origin_clip_under_translated_node_stays_put() {
        // Root (identity) -> child positioned at bounds origin (50, 60).
        let mut root = SceneNode::new(
            0,
            SceneNodeKind::Root,
            NodeProperties::new(Rect::new(0.0, 0.0, 1000.0, 1000.0)),
        );

        // The child carries a clip expressed in its PARENT (= root) coords.
        let clip = Rect::new(10.0, 20.0, 30.0, 40.0);
        let child = SceneNode::new(
            1,
            SceneNodeKind::Background {
                color: Color::BLACK,
            },
            NodeProperties::new(Rect::new(50.0, 60.0, 100.0, 100.0)).with_clip(clip),
        );
        root.add_child(child);

        let flat = root.flatten();
        let child_flat = flat
            .iter()
            .find(|n| n.id == 1)
            .expect("child should be flattened");

        // Parent transform is identity, so the absolute clip must equal the
        // parent-space clip exactly — NOT shifted by the child's (50, 60)
        // bounds origin.
        let c = child_flat.clip.expect("clip should be present");
        assert!(
            (c.x - 10.0).abs() < 1e-4
                && (c.y - 20.0).abs() < 1e-4
                && (c.width - 30.0).abs() < 1e-4
                && (c.height - 40.0).abs() < 1e-4,
            "clip mapped to ({}, {}, {}, {}), expected (10, 20, 30, 40) — \
             node's own bounds translation must NOT be applied to a \
             parent-space clip",
            c.x,
            c.y,
            c.width,
            c.height
        );
    }
}
