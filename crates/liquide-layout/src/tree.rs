//! Layout tree — the output of the layout engine.

use std::collections::HashMap;
use std::ops::Range;

use liquide_dom::NodeId;

use crate::geometry::{Rect, Size};

/// ID for a layout box within the tree.
pub type LayoutBoxId = usize;

/// The type of layout box.
#[derive(Debug, Clone)]
pub enum BoxType {
    /// Block-level formatting context.
    Block,
    /// Inline element.
    Inline,
    /// Inline-block element.
    InlineBlock,
    /// Flex container.
    Flex,
    /// Flex item.
    FlexItem,
    /// Grid container.
    Grid,
    /// Grid item.
    GridItem,
    /// Text content with shaped line boxes.
    Text { line_boxes: Vec<LineBox> },
    /// Replaced element (image, surface).
    Replaced,
    /// Absolutely positioned.
    Absolute,
    /// Fixed positioned.
    Fixed,
    /// Sticky positioned.
    Sticky,
    /// List marker (bullet, number, etc.) for display: list-item.
    ListMarker { text: String },
    /// Anonymous block box created when inline and block children are mixed
    /// (CSS 2.1 §9.2.1.1).
    AnonBlock,
    /// Pseudo-element box (::before, ::after) with its generated content.
    PseudoElement {
        /// Which pseudo-element this is (before/after).
        kind: PseudoElementKind,
        /// The generated text content.
        content: String,
    },
}

/// Which pseudo-element a PseudoElement box represents.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PseudoElementKind {
    Before,
    After,
}

/// True for box types that `layout_positioned` fills with ABSOLUTE (rather than
/// parent-local) coordinates: `Absolute`, `Fixed`, and `Sticky`. Used by
/// `accumulated_offset` to avoid double-counting ancestor offsets across a
/// positioning containing-block boundary.
fn is_positioned_box(box_type: &BoxType) -> bool {
    matches!(
        box_type,
        BoxType::Absolute | BoxType::Fixed | BoxType::Sticky
    )
}

/// A line box within a text layout.
#[derive(Debug, Clone)]
pub struct LineBox {
    /// Glyph index range.
    pub range: Range<usize>,
    /// Position and size.
    pub rect: Rect,
    /// Baseline position within the line.
    pub baseline: f32,
}

/// A single layout box — represents one element's geometry.
///
/// All rects use **parent-local coordinates**: the (x, y) position is
/// relative to the parent box's content area origin, matching Blink's
/// PhysicalOffset model.  The painter and hit-tester accumulate absolute
/// offsets during tree traversal.
#[derive(Debug, Clone)]
pub struct LayoutBox {
    /// Unique ID within the tree.
    pub id: LayoutBoxId,
    /// Back-reference to the DOM node.
    pub node: NodeId,
    /// Kind of layout.
    pub box_type: BoxType,
    /// Content area (inside padding) — parent-local.
    pub content_rect: Rect,
    /// Content + padding — parent-local.
    pub padding_rect: Rect,
    /// Content + padding + border — parent-local.
    pub border_rect: Rect,
    /// Content + padding + border + margin — parent-local.
    pub margin_rect: Rect,
    /// Children.
    pub children: Vec<LayoutBoxId>,
    /// Parent box (None for root).
    pub parent: Option<LayoutBoxId>,
    /// First baseline for flex alignment.
    pub baseline: Option<f32>,
    /// Scrollable content size (if overflow creates a scroll container).
    pub scroll_size: Option<Size>,
    /// Current scroll offset (how far the user has scrolled).
    pub scroll_offset: (f32, f32),
    /// Resolved grid column track sizes (for subgrid inheritance by children).
    pub grid_col_tracks: Vec<f32>,
    /// Resolved grid row track sizes (for subgrid inheritance by children).
    pub grid_row_tracks: Vec<f32>,
    /// When true, the text content was truncated and an ellipsis ("…") should
    /// be rendered at the end of the last visible line.  Set by inline layout
    /// when `overflow: hidden` + `text-overflow: ellipsis` applies.
    pub text_overflow_ellipsis: bool,
}

impl LayoutBox {
    /// Create a new empty layout box.
    pub fn new(id: LayoutBoxId, node: NodeId, box_type: BoxType) -> Self {
        Self {
            id,
            node,
            box_type,
            content_rect: Rect::zero(),
            padding_rect: Rect::zero(),
            border_rect: Rect::zero(),
            margin_rect: Rect::zero(),
            children: Vec::new(),
            parent: None,
            baseline: None,
            scroll_size: None,
            scroll_offset: (0.0, 0.0),
            grid_col_tracks: Vec::new(),
            grid_row_tracks: Vec::new(),
            text_overflow_ellipsis: false,
        }
    }
}

/// Registry mapping CSS `anchor-name` values to their layout rects.
///
/// This implements a subset of CSS Anchor Positioning Level 1: elements
/// with `anchor-name` register their border rect here so that positioned
/// elements with `position-anchor` can look them up.
#[derive(Clone, Debug, Default)]
pub struct AnchorRegistry {
    anchors: HashMap<String, Rect>,
}

impl AnchorRegistry {
    /// Register an anchor name with its layout rect.
    pub fn register(&mut self, name: String, rect: Rect) {
        self.anchors.insert(name, rect);
    }

    /// Look up an anchor by name.
    pub fn get(&self, name: &str) -> Option<&Rect> {
        self.anchors.get(name)
    }

    /// Clear all registered anchors.
    pub fn clear(&mut self) {
        self.anchors.clear();
    }

    /// Return the number of registered anchors.
    pub fn len(&self) -> usize {
        self.anchors.len()
    }

    /// Return `true` if no anchors are registered.
    pub fn is_empty(&self) -> bool {
        self.anchors.is_empty()
    }

    /// Iterate over all registered anchor names.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.anchors.keys().map(|s| s.as_str())
    }
}

/// The laid-out tree — result of running the layout engine.
#[derive(Clone)]
pub struct LayoutTree {
    /// All boxes, indexed by LayoutBoxId.
    pub boxes: Vec<LayoutBox>,
    /// The root box.
    pub root: LayoutBoxId,
    /// Node → box index for O(1) lookup.
    node_index: HashMap<NodeId, LayoutBoxId>,
    /// Anchor positioning registry (anchor-name → rect).
    pub anchor_registry: AnchorRegistry,
}

impl LayoutTree {
    pub fn new() -> Self {
        Self {
            boxes: Vec::new(),
            root: 0,
            node_index: HashMap::new(),
            anchor_registry: AnchorRegistry::default(),
        }
    }

    /// Get a box by ID.
    pub fn get(&self, id: LayoutBoxId) -> Option<&LayoutBox> {
        self.boxes.get(id)
    }

    /// Get a mutable box by ID.
    pub fn get_mut(&mut self, id: LayoutBoxId) -> Option<&mut LayoutBox> {
        self.boxes.get_mut(id)
    }

    /// Allocate a new box.
    pub fn alloc(&mut self, node: NodeId, box_type: BoxType) -> LayoutBoxId {
        let id = self.boxes.len();
        self.boxes.push(LayoutBox::new(id, node, box_type));
        self.node_index.insert(node, id);
        id
    }

    /// Allocate a box that does NOT take over the `node → box` mapping.
    ///
    /// Generated-content boxes (`::before` / `::after` pseudo-elements) carry a
    /// back-reference to their *host* DOM node so the painter/hit-tester can find
    /// the host's computed pseudo style — but they are NOT the canonical box for
    /// that node. Registering them in `node_index` would steal the mapping from
    /// the host's own box (the pseudo box has no children), so `find_by_node`
    /// would return the wrong, empty box. Use this for any synthetic box whose
    /// `node` is shared with a real element box.
    pub fn alloc_anonymous(&mut self, node: NodeId, box_type: BoxType) -> LayoutBoxId {
        let id = self.boxes.len();
        self.boxes.push(LayoutBox::new(id, node, box_type));
        // Intentionally do NOT touch `node_index`: the real element box keeps it.
        id
    }

    /// Add a child to a parent box.
    pub fn add_child(&mut self, parent: LayoutBoxId, child: LayoutBoxId) {
        if let Some(p) = self.boxes.get_mut(parent) {
            p.children.push(child);
        }
        if let Some(c) = self.boxes.get_mut(child) {
            c.parent = Some(parent);
        }
    }

    /// Remove a child from a parent box's children list.
    pub fn remove_child(&mut self, parent: LayoutBoxId, child: LayoutBoxId) {
        if let Some(p) = self.boxes.get_mut(parent) {
            p.children.retain(|&c| c != child);
        }
    }

    /// Find the layout box for a given DOM node (O(1) via index).
    pub fn find_by_node(&self, node_id: NodeId) -> Option<&LayoutBox> {
        self.node_index
            .get(&node_id)
            .and_then(|&id| self.boxes.get(id))
    }

    /// Find the layout box ID for a given DOM node (O(1) via index).
    pub fn find_box_id_by_node(&self, node_id: NodeId) -> Option<LayoutBoxId> {
        self.node_index.get(&node_id).copied()
    }

    /// Update the node → box mapping.
    ///
    /// This is needed when a positioned element (position: absolute/fixed) has
    /// `display: flex/grid`. The flex/grid layout creates a temporary box that
    /// gets registered in node_index, but the positioned box should be canonical.
    pub fn set_node_box(&mut self, node_id: NodeId, box_id: LayoutBoxId) {
        self.node_index.insert(node_id, box_id);
    }

    /// Remove the node → box mapping only when it still points to `box_id`.
    ///
    /// This is useful for incremental relayout where stale subtree boxes are
    /// detached while unrelated mappings must remain intact.
    pub fn clear_node_box_if(&mut self, node_id: NodeId, box_id: LayoutBoxId) {
        if self.node_index.get(&node_id).copied() == Some(box_id) {
            self.node_index.remove(&node_id);
        }
    }

    /// Total number of boxes.
    pub fn box_count(&self) -> usize {
        self.boxes.len()
    }

    /// Compute the **absolute** content rect for a box by accumulating
    /// parent content-area offsets up to the root.  This implements the
    /// screen-space mapping that Blink performs inside
    /// `MapLocalToAncestor`.
    pub fn absolute_content_rect(&self, box_id: LayoutBoxId) -> Rect {
        let b = match self.get(box_id) {
            Some(b) => b,
            None => return Rect::zero(),
        };
        let (ox, oy) = self.accumulated_offset(box_id);
        Rect::new(
            b.content_rect.x + ox,
            b.content_rect.y + oy,
            b.content_rect.width,
            b.content_rect.height,
        )
    }

    /// Compute the **absolute** border rect for a box.
    pub fn absolute_border_rect(&self, box_id: LayoutBoxId) -> Rect {
        let b = match self.get(box_id) {
            Some(b) => b,
            None => return Rect::zero(),
        };
        let (ox, oy) = self.accumulated_offset(box_id);
        Rect::new(
            b.border_rect.x + ox,
            b.border_rect.y + oy,
            b.border_rect.width,
            b.border_rect.height,
        )
    }

    /// Compute the **absolute** padding rect for a box.
    pub fn absolute_padding_rect(&self, box_id: LayoutBoxId) -> Rect {
        let b = match self.get(box_id) {
            Some(b) => b,
            None => return Rect::zero(),
        };
        let (ox, oy) = self.accumulated_offset(box_id);
        Rect::new(
            b.padding_rect.x + ox,
            b.padding_rect.y + oy,
            b.padding_rect.width,
            b.padding_rect.height,
        )
    }

    /// Compute the **absolute** margin rect for a box.
    pub fn absolute_margin_rect(&self, box_id: LayoutBoxId) -> Rect {
        let b = match self.get(box_id) {
            Some(b) => b,
            None => return Rect::zero(),
        };
        let (ox, oy) = self.accumulated_offset(box_id);
        Rect::new(
            b.margin_rect.x + ox,
            b.margin_rect.y + oy,
            b.margin_rect.width,
            b.margin_rect.height,
        )
    }

    /// Walk ancestors to accumulate the paint offset for a box.
    /// Each ancestor contributes its `content_rect.(x,y)` since children
    /// are positioned relative to the parent's content area.
    ///
    /// Positioned boxes (`Absolute`/`Fixed`/`Sticky`) break the parent-local
    /// invariant: `layout_positioned` writes ABSOLUTE coordinates into their
    /// rects (computed from the containing block, e.g. `cb.x + left`). So:
    ///
    /// 1. If the box itself is positioned, its rects are already absolute —
    ///    its accumulated offset is `(0, 0)` (otherwise the offset of its DOM
    ///    parent's content box would be added on top of an already-absolute
    ///    coordinate, shifting it by the parent's padding/position).
    /// 2. When walking ancestors of an in-flow box, a positioned ancestor's
    ///    `content_rect` is itself absolute, so once it is added the walk must
    ///    STOP — continuing past it would double-count every offset above the
    ///    positioned ancestor (CSS positioning containing-block boundary).
    fn accumulated_offset(&self, box_id: LayoutBoxId) -> (f32, f32) {
        // A positioned box already carries absolute coordinates.
        if self
            .get(box_id)
            .map(|b| is_positioned_box(&b.box_type))
            .unwrap_or(false)
        {
            return (0.0, 0.0);
        }

        let mut ox = 0.0f32;
        let mut oy = 0.0f32;
        let mut current = self.get(box_id).and_then(|b| b.parent);
        while let Some(pid) = current {
            if let Some(p) = self.get(pid) {
                ox += p.content_rect.x - p.scroll_offset.0;
                oy += p.content_rect.y - p.scroll_offset.1;
                // A positioned ancestor's content_rect is absolute; everything
                // above it is already folded into that coordinate, so stop.
                if is_positioned_box(&p.box_type) {
                    break;
                }
                current = p.parent;
            } else {
                break;
            }
        }
        (ox, oy)
    }
}

impl Default for LayoutTree {
    fn default() -> Self {
        Self::new()
    }
}

impl LayoutTree {
    /// Set the scroll offset for a layout box (scroll container).
    /// Clamps to the scrollable range based on `scroll_size`.
    pub fn set_scroll_offset(&mut self, box_id: LayoutBoxId, dx: f32, dy: f32) {
        if let Some(b) = self.get_mut(box_id) {
            if let Some(ref ss) = b.scroll_size {
                let max_x = (ss.width - b.content_rect.width).max(0.0);
                let max_y = (ss.height - b.content_rect.height).max(0.0);
                b.scroll_offset.0 = (b.scroll_offset.0 + dx).clamp(0.0, max_x);
                b.scroll_offset.1 = (b.scroll_offset.1 + dy).clamp(0.0, max_y);
            }
        }
    }

    /// Get the current scroll offset for a layout box.
    pub fn scroll_offset(&self, box_id: LayoutBoxId) -> (f32, f32) {
        self.get(box_id)
            .map(|b| b.scroll_offset)
            .unwrap_or((0.0, 0.0))
    }

    /// Find the nearest scroll container ancestor for a given box.
    pub fn find_scroll_container(&self, box_id: LayoutBoxId) -> Option<LayoutBoxId> {
        let mut current = self.get(box_id).and_then(|b| b.parent);
        while let Some(pid) = current {
            if let Some(p) = self.get(pid) {
                if p.scroll_size.is_some() {
                    return Some(pid);
                }
                current = p.parent;
            } else {
                break;
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::Rect;

    #[test]
    fn anchor_registry_register_and_get() {
        let mut reg = AnchorRegistry::default();
        assert!(reg.is_empty());

        reg.register("--my-anchor".into(), Rect::new(10.0, 20.0, 100.0, 50.0));
        assert_eq!(reg.len(), 1);
        assert!(!reg.is_empty());

        let r = reg.get("--my-anchor").unwrap();
        assert_eq!(*r, Rect::new(10.0, 20.0, 100.0, 50.0));
    }

    #[test]
    fn anchor_registry_overwrite() {
        let mut reg = AnchorRegistry::default();
        reg.register("--a".into(), Rect::new(0.0, 0.0, 10.0, 10.0));
        reg.register("--a".into(), Rect::new(5.0, 5.0, 20.0, 20.0));
        assert_eq!(reg.len(), 1);
        assert_eq!(*reg.get("--a").unwrap(), Rect::new(5.0, 5.0, 20.0, 20.0));
    }

    #[test]
    fn anchor_registry_missing() {
        let reg = AnchorRegistry::default();
        assert!(reg.get("--nonexistent").is_none());
    }

    #[test]
    fn anchor_registry_clear() {
        let mut reg = AnchorRegistry::default();
        reg.register("--x".into(), Rect::new(0.0, 0.0, 1.0, 1.0));
        reg.register("--y".into(), Rect::new(0.0, 0.0, 2.0, 2.0));
        assert_eq!(reg.len(), 2);

        reg.clear();
        assert!(reg.is_empty());
        assert!(reg.get("--x").is_none());
    }

    #[test]
    fn anchor_registry_names() {
        let mut reg = AnchorRegistry::default();
        reg.register("--b".into(), Rect::zero());
        reg.register("--a".into(), Rect::zero());

        let mut names: Vec<&str> = reg.names().collect();
        names.sort();
        assert_eq!(names, vec!["--a", "--b"]);
    }

    // ── accumulated_offset / positioned containing-block boundary (t62) ──

    /// Regression (t60 finding #8): a positioned box (`Absolute`/`Fixed`/
    /// `Sticky`) carries ABSOLUTE coordinates written by `layout_positioned`.
    /// Its accumulated paint offset must be `(0, 0)` — otherwise the offset of
    /// its in-flow DOM parent's content box (e.g. the parent's padding-left) is
    /// added on top of the already-absolute coordinate, shifting the element.
    #[test]
    fn positioned_box_has_zero_accumulated_offset() {
        let mut tree = LayoutTree::new();
        let parent = tree.alloc(1, BoxType::Block);
        if let Some(b) = tree.get_mut(parent) {
            b.content_rect = Rect::new(50.0, 50.0, 400.0, 400.0);
            b.padding_rect = b.content_rect;
            b.border_rect = b.content_rect;
            b.margin_rect = b.content_rect;
        }
        let abs = tree.alloc(2, BoxType::Absolute);
        if let Some(b) = tree.get_mut(abs) {
            b.content_rect = Rect::new(100.0, 100.0, 200.0, 200.0);
            b.border_rect = b.content_rect;
        }
        tree.add_child(parent, abs);

        // Without the boundary rule the offset would be (50, 50), making the
        // absolute rect read 150 instead of its true 100.
        let off = tree.accumulated_offset(abs);
        assert_eq!(off, (0.0, 0.0), "positioned box must have zero offset");
        let r = tree.absolute_border_rect(abs);
        assert_eq!(
            (r.x, r.y),
            (100.0, 100.0),
            "abs box stays at its absolute coords"
        );
    }

    /// Regression (t60 finding #8): an in-flow descendant of a positioned box
    /// accumulates the positioned ancestor's (absolute) content origin and then
    /// STOPS — offsets above the positioned ancestor are already folded into
    /// that absolute coordinate, so continuing would double-count them.
    #[test]
    fn descendant_of_positioned_stops_at_boundary() {
        let mut tree = LayoutTree::new();
        let gp = tree.alloc(1, BoxType::Block);
        if let Some(b) = tree.get_mut(gp) {
            b.content_rect = Rect::new(50.0, 50.0, 400.0, 400.0);
        }
        let pos = tree.alloc(2, BoxType::Absolute);
        if let Some(b) = tree.get_mut(pos) {
            b.content_rect = Rect::new(100.0, 100.0, 200.0, 200.0);
        }
        tree.add_child(gp, pos);
        let child = tree.alloc(3, BoxType::Block);
        if let Some(b) = tree.get_mut(child) {
            b.content_rect = Rect::new(10.0, 10.0, 50.0, 50.0);
            b.border_rect = b.content_rect;
        }
        tree.add_child(pos, child);

        // child absolute = pos.content (100) + child.local (10) = 110.
        // The grandparent's (50) offset must NOT be added again.
        let off = tree.accumulated_offset(child);
        assert_eq!(off, (100.0, 100.0));
        let r = tree.absolute_border_rect(child);
        assert_eq!((r.x, r.y), (110.0, 110.0));
    }
}
