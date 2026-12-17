//! Flex layout — CSS Flexbox Level 1 with multi-line wrap support.
//!
//! Implements the core flexbox algorithm:
//! 1. Collect flex items (skip display:none and absolutely positioned)
//! 2. Sort by order
//! 3. Determine main/cross axis
//! 4. Break into flex lines (wrap support)
//! 5. Per-line: grow/shrink, justify, min/max clamp
//! 6. Cross axis: align-items, align-content for multi-line
//! 7. Position items absolutely

use liquide_dom::{Document, NodeId};
use liquide_style_engine::StyleMap;
use liquide_style_engine::computed::{
    AlignContent, AlignItems, AspectRatio, BoxSizing, Display, FlexDirection, FlexWrap,
    JustifyContent, Position, Visibility,
};
use liquide_style_engine::dimension::Dimension;

/// Check if a Dimension is `auto`.
fn is_auto(dim: &Dimension) -> bool {
    matches!(dim, Dimension::Auto)
}

use crate::geometry::Rect;
use crate::tree::{BoxType, LayoutBoxId, LayoutTree};
use crate::{ImageMeasurer, TextMeasurer};

/// Perform flexbox layout with full multi-line wrapping.
pub fn layout_flex<TM: TextMeasurer + ?Sized, IM: ImageMeasurer + ?Sized>(
    doc: &Document,
    node_id: NodeId,
    styles: &StyleMap,
    tree: &mut LayoutTree,
    text_measurer: &TM,
    image_measurer: &IM,
    container_width: f32,
    container_height: f32,
    offset_x: f32,
    offset_y: f32,
    viewport_w: f32,
    viewport_h: f32,
    base_font_size: f32,
) -> LayoutBoxId {
    let style = styles.get(node_id).cloned().unwrap_or_default();
    let box_id = tree.alloc(node_id, BoxType::Flex);

    let font_size = style.font_size;
    let explicit_width = style.width.resolve_px(
        container_width,
        base_font_size,
        font_size,
        viewport_w,
        viewport_h,
    );
    let width = explicit_width.unwrap_or(container_width);

    let pad_top = rdim(
        &style.padding.top,
        width,
        base_font_size,
        font_size,
        viewport_w,
        viewport_h,
    );
    let pad_right = rdim(
        &style.padding.right,
        width,
        base_font_size,
        font_size,
        viewport_w,
        viewport_h,
    );
    let pad_bottom = rdim(
        &style.padding.bottom,
        width,
        base_font_size,
        font_size,
        viewport_w,
        viewport_h,
    );
    let pad_left = rdim(
        &style.padding.left,
        width,
        base_font_size,
        font_size,
        viewport_w,
        viewport_h,
    );

    let mar_top = rdim(
        &style.margin.top,
        container_width,
        base_font_size,
        font_size,
        viewport_w,
        viewport_h,
    );
    let mar_right = rdim(
        &style.margin.right,
        container_width,
        base_font_size,
        font_size,
        viewport_w,
        viewport_h,
    );
    let mar_bottom = rdim(
        &style.margin.bottom,
        container_width,
        base_font_size,
        font_size,
        viewport_w,
        viewport_h,
    );
    let mar_left = rdim(
        &style.margin.left,
        container_width,
        base_font_size,
        font_size,
        viewport_w,
        viewport_h,
    );

    let border_top = style.border_width.top;
    let border_right = style.border_width.right;
    let border_bottom = style.border_width.bottom;
    let border_left = style.border_width.left;

    // box-sizing: content-box (default) — `width` is the content width
    // box-sizing: border-box — `width` includes padding + border
    // width: auto — fills container, subtract padding + border regardless
    let content_width = match (explicit_width, style.box_sizing) {
        (Some(w), BoxSizing::ContentBox) => w,
        (Some(w), BoxSizing::BorderBox) => {
            (w - pad_left - pad_right - border_left - border_right).max(0.0)
        }
        (None, _) => (width - pad_left - pad_right - border_left - border_right).max(0.0),
    };
    let content_x = offset_x + mar_left + border_left + pad_left;
    let content_y = offset_y + mar_top + border_top + pad_top;

    let direction = style.flex_direction;
    let is_row = matches!(direction, FlexDirection::Row | FlexDirection::RowReverse);
    let is_reverse = matches!(
        direction,
        FlexDirection::RowReverse | FlexDirection::ColumnReverse
    );
    let wrap = style.flex_wrap;
    let should_wrap = wrap != FlexWrap::NoWrap;

    let gap_dim = if is_row {
        &style.gap.width
    } else {
        &style.gap.height
    };
    let gap = gap_dim
        .resolve_px(
            content_width,
            base_font_size,
            font_size,
            viewport_w,
            viewport_h,
        )
        .unwrap_or(0.0);
    let cross_gap_dim = if is_row {
        &style.gap.height
    } else {
        &style.gap.width
    };
    let cross_gap = cross_gap_dim
        .resolve_px(
            content_width,
            base_font_size,
            font_size,
            viewport_w,
            viewport_h,
        )
        .unwrap_or(0.0);

    // ── Step 1: Collect flex items ──
    let children = doc.children(node_id).to_vec();
    let mut items: Vec<FlexItem> = Vec::new();

    // Collect effective children, flattening display:contents nodes
    let mut effective_children: Vec<NodeId> = Vec::new();
    fn collect_flex_children(
        doc: &Document,
        children: &[NodeId],
        styles: &StyleMap,
        out: &mut Vec<NodeId>,
    ) {
        for &child_id in children {
            let child_style = styles.get(child_id).cloned().unwrap_or_default();
            if child_style.display == Display::None {
                continue;
            }
            if matches!(child_style.display, Display::Contents) {
                // Promote grandchildren as flex items
                let grandchildren = doc.children(child_id).to_vec();
                collect_flex_children(doc, &grandchildren, styles, out);
                continue;
            }
            out.push(child_id);
        }
    }
    collect_flex_children(doc, &children, styles, &mut effective_children);

    for &child_id in &effective_children {
        let child_style = styles.get(child_id).cloned().unwrap_or_default();
        if matches!(child_style.position, Position::Absolute | Position::Fixed) {
            continue;
        }

        // Handle text node children — measure them directly instead of
        // delegating to layout_block (which would create a 0×0 box because
        // text nodes have no DOM children of their own).
        if let Some(child_node) = doc.get(child_id) {
            if child_node.is_text() {
                if let Some(text) = child_node.text_content() {
                    let text_props = crate::TextProperties::from_style(&child_style);
                    let max_w = if is_row { None } else { Some(content_width) };
                    let metrics = text_measurer.measure(
                        text,
                        child_style.font_size,
                        &child_style.font_family,
                        child_style.font_weight,
                        max_w,
                        &text_props,
                    );
                    let text_box = tree.alloc(
                        child_id,
                        BoxType::Text {
                            line_boxes: Vec::new(),
                        },
                    );
                    if let Some(tb) = tree.get_mut(text_box) {
                        tb.content_rect = Rect::new(0.0, 0.0, metrics.width, metrics.height);
                        tb.padding_rect = tb.content_rect;
                        tb.border_rect = tb.content_rect;
                        tb.margin_rect = tb.content_rect;
                        tb.baseline = Some(metrics.baseline);
                    }
                    tree.add_child(box_id, text_box);

                    let intrinsic = Rect::new(0.0, 0.0, metrics.width, metrics.height);
                    let main_size = if is_row {
                        intrinsic.width
                    } else {
                        intrinsic.height
                    };
                    items.push(FlexItem {
                        node_id: child_id,
                        box_id: text_box,
                        main_size,
                        base_main_size: main_size,
                        cross_size: if is_row {
                            intrinsic.height
                        } else {
                            intrinsic.width
                        },
                        flex_grow: 0.0,
                        flex_shrink: 0.0,
                        min_main: 0.0,
                        max_main: f32::INFINITY,
                        order: child_style.order,
                        baseline: metrics.baseline,
                        collapsed: child_style.visibility == Visibility::Collapse,
                        main_start_auto_margin: false,
                        main_end_auto_margin: false,
                        cross_start_auto_margin: false,
                        cross_end_auto_margin: false,
                        main_start_margin: 0.0,
                        main_end_margin: 0.0,
                    });
                    continue;
                }
            }
        }

        let child_box = if child_style.is_flex_container() {
            crate::flex::layout_flex(
                doc,
                child_id,
                styles,
                tree,
                text_measurer,
                image_measurer,
                content_width,
                container_height,
                0.0,
                0.0,
                viewport_w,
                viewport_h,
                base_font_size,
            )
        } else if child_style.is_grid_container() {
            crate::grid::layout_grid(
                doc,
                child_id,
                styles,
                tree,
                text_measurer,
                image_measurer,
                content_width,
                container_height,
                0.0,
                0.0,
                viewport_w,
                viewport_h,
                base_font_size,
            )
        } else {
            crate::block::layout_block(
                doc,
                child_id,
                styles,
                tree,
                text_measurer,
                image_measurer,
                content_width,
                container_height,
                0.0,
                0.0,
                viewport_w,
                viewport_h,
                base_font_size,
            )
        };

        let intrinsic = tree
            .get(child_box)
            .map(|b| b.margin_rect)
            .unwrap_or(Rect::zero());

        let flex_basis = child_style.flex_basis.resolve_px(
            content_width,
            base_font_size,
            child_style.font_size,
            viewport_w,
            viewport_h,
        );

        // CSS Flexbox §9.2 step 3: Determine the flex base size.
        // When flex-basis is `auto`, use the item's main-axis size property.
        // When that is also `auto` (i.e. `content` sizing), use the item's
        // max-content size as the flex base size.
        let main_size = if let Some(basis_px) = flex_basis {
            basis_px
        } else if is_row {
            // flex-basis resolved to None (auto) — check if width is also auto
            let explicit_w = child_style.width.resolve_px(
                content_width,
                base_font_size,
                child_style.font_size,
                viewport_w,
                viewport_h,
            );
            explicit_w.unwrap_or_else(|| {
                // Both flex-basis and width are auto → use max-content width.
                // Also consider the block-layout intrinsic width, but only when
                // it's smaller than the available width — a block element with
                // no explicit width stretches to fill content_width, which is
                // NOT a content-based size.
                let mcw = crate::intrinsic::max_content_width(doc, child_id, styles, text_measurer);
                if intrinsic.width < content_width - 0.5 {
                    mcw.max(intrinsic.width)
                } else {
                    mcw
                }
            })
        } else {
            // Column direction: check height
            let explicit_h = child_style.height.resolve_px(
                container_height,
                base_font_size,
                child_style.font_size,
                viewport_w,
                viewport_h,
            );
            explicit_h.unwrap_or(intrinsic.height)
        };

        // CSS Flexbox §4.5: min-width: auto on flex items resolves to
        // min(content size, specified size) — not 0. When min-width/height
        // is explicitly set (resolves to Some), use that value. When auto
        // (resolves to None), use the item's intrinsic content size clamped
        // by the specified main size (flex-basis or width/height).
        let min_main = if is_row {
            child_style
                .min_width
                .resolve_px(
                    content_width,
                    base_font_size,
                    child_style.font_size,
                    viewport_w,
                    viewport_h,
                )
                .unwrap_or_else(|| {
                    // auto: use content min size, capped by specified size
                    let content_min =
                        crate::intrinsic::min_content_width(doc, child_id, styles, text_measurer);
                    content_min.min(main_size)
                })
        } else {
            child_style
                .min_height
                .resolve_px(
                    container_height,
                    base_font_size,
                    child_style.font_size,
                    viewport_w,
                    viewport_h,
                )
                .unwrap_or(0.0) // min-height: auto is 0 for block axis
        };

        let max_main = if is_row {
            child_style
                .max_width
                .resolve_px(
                    content_width,
                    base_font_size,
                    child_style.font_size,
                    viewport_w,
                    viewport_h,
                )
                .unwrap_or(f32::INFINITY)
        } else {
            child_style
                .max_height
                .resolve_px(
                    container_height,
                    base_font_size,
                    child_style.font_size,
                    viewport_w,
                    viewport_h,
                )
                .unwrap_or(f32::INFINITY)
        };

        // Calculate baseline for this item
        // For text items, use the baseline stored in the layout box
        // For other items, default to the bottom of the content box
        let item_baseline = tree
            .get(child_box)
            .and_then(|b| b.baseline)
            .unwrap_or_else(|| {
                // Default baseline: use content height for row layout, width for column
                if is_row {
                    intrinsic.height
                } else {
                    intrinsic.width
                }
            });

        let is_collapsed = child_style.visibility == Visibility::Collapse;

        // CSS Flexbox §8.1/§8.3: detect auto margins for main/cross axis
        let (ms_auto, me_auto, cs_auto, ce_auto) = if is_row {
            (
                is_auto(&child_style.margin.left),
                is_auto(&child_style.margin.right),
                is_auto(&child_style.margin.top),
                is_auto(&child_style.margin.bottom),
            )
        } else {
            (
                is_auto(&child_style.margin.top),
                is_auto(&child_style.margin.bottom),
                is_auto(&child_style.margin.left),
                is_auto(&child_style.margin.right),
            )
        };

        // Resolve the non-auto main-axis margins to px so they reserve space
        // along the main axis (CSS Flexbox §9.5 — margins are part of the item's
        // outer/main size). Auto margins resolve to 0 here; they are absorbed
        // from free space later in Step 5. Percentages resolve against the
        // container's content width (the flex container's inline size).
        let (start_margin_dim, end_margin_dim) = if is_row {
            (&child_style.margin.left, &child_style.margin.right)
        } else {
            (&child_style.margin.top, &child_style.margin.bottom)
        };
        let main_start_margin = if ms_auto {
            0.0
        } else {
            rdim(
                start_margin_dim,
                content_width,
                base_font_size,
                child_style.font_size,
                viewport_w,
                viewport_h,
            )
        };
        let main_end_margin = if me_auto {
            0.0
        } else {
            rdim(
                end_margin_dim,
                content_width,
                base_font_size,
                child_style.font_size,
                viewport_w,
                viewport_h,
            )
        };

        items.push(FlexItem {
            box_id: child_box,
            node_id: child_id,
            flex_grow: child_style.flex_grow,
            flex_shrink: child_style.flex_shrink,
            base_main_size: main_size,
            main_size,
            collapsed: is_collapsed,
            main_start_auto_margin: ms_auto,
            main_end_auto_margin: me_auto,
            cross_start_auto_margin: cs_auto,
            cross_end_auto_margin: ce_auto,
            main_start_margin,
            main_end_margin,
            cross_size: {
                let intrinsic_cross = if is_row {
                    intrinsic.height
                } else {
                    intrinsic.width
                };
                // CSS Flexbox: apply aspect-ratio when the cross-axis
                // dimension is auto (not explicitly set).  If the child has
                // an explicit cross size, honour it; otherwise derive the
                // cross size from main_size via the ratio.
                let explicit_cross = if is_row {
                    child_style.height.resolve_px(
                        container_height,
                        base_font_size,
                        child_style.font_size,
                        viewport_w,
                        viewport_h,
                    )
                } else {
                    child_style.width.resolve_px(
                        content_width,
                        base_font_size,
                        child_style.font_size,
                        viewport_w,
                        viewport_h,
                    )
                };
                match (explicit_cross, &child_style.aspect_ratio) {
                    // Explicit cross dimension set — use the intrinsic
                    // (already-resolved) cross size.
                    (Some(_), _) => intrinsic_cross,
                    // Cross is auto and aspect-ratio is defined — compute
                    // cross from main_size.
                    (None, AspectRatio::Ratio(w, h)) if *w > 0.0 => {
                        if is_row {
                            main_size * (*h / *w)
                        } else {
                            main_size * (*w / *h)
                        }
                    }
                    // No explicit cross, no (valid) aspect-ratio — fall
                    // back to intrinsic cross size.
                    _ => intrinsic_cross,
                }
            },
            min_main,
            max_main,
            order: child_style.order,
            baseline: item_baseline,
        });

        tree.add_child(box_id, child_box);
    }

    // ── Step 2: Sort by order ──
    items.sort_by_key(|i| i.order);
    if is_reverse {
        items.reverse();
    }

    // ── Step 3: Break into flex lines ──
    let available_main = if is_row {
        content_width
    } else {
        style
            .height
            .resolve_px(
                container_height,
                base_font_size,
                font_size,
                viewport_w,
                viewport_h,
            )
            .unwrap_or(container_height)
    };

    let lines = if should_wrap && !items.is_empty() {
        let mut lines: Vec<FlexLine> = Vec::new();
        let mut line_start = 0;
        let mut line_main = 0.0f32;

        for i in 0..items.len() {
            // Wrap on the item's OUTER main size (border-box base size plus its
            // non-auto main-axis margins), since margins occupy main-axis space.
            // CSS Flexbox §4.4: a `visibility: collapse` item is treated as
            // having a zero main size (it is collapsed to a strut later in
            // Step 4a), so it must NOT influence the wrap decision (t60
            // finding #9) — otherwise lines wrap at positions computed from
            // space the collapsed item never actually occupies.
            let item_main = if items[i].collapsed {
                0.0
            } else {
                items[i].base_main_size + items[i].main_start_margin + items[i].main_end_margin
            };
            let gap_before = if i > line_start { gap } else { 0.0 };

            if i > line_start && line_main + gap_before + item_main > available_main {
                lines.push(FlexLine {
                    start: line_start,
                    end: i,
                });
                line_start = i;
                line_main = item_main;
            } else {
                line_main += gap_before + item_main;
            }
        }
        lines.push(FlexLine {
            start: line_start,
            end: items.len(),
        });

        if wrap == FlexWrap::WrapReverse {
            lines.reverse();
        }
        lines
    } else {
        vec![FlexLine {
            start: 0,
            end: items.len(),
        }]
    };

    // ── Step 4: Per-line grow/shrink ──
    for line in &lines {
        let line_items = &mut items[line.start..line.end];
        let count = line_items.len();
        let total_gaps = if count > 1 {
            (count - 1) as f32 * gap
        } else {
            0.0
        };
        // Non-auto main-axis margins are part of each item's outer main size,
        // so they consume free space before grow/shrink is distributed.
        let total_margins: f32 = line_items
            .iter()
            .map(|i| i.main_start_margin + i.main_end_margin)
            .sum();
        let total_main: f32 =
            line_items.iter().map(|i| i.main_size).sum::<f32>() + total_gaps + total_margins;
        let free_space = available_main - total_main;

        if free_space > 0.0 {
            // CSS Flexbox §9.7: multi-pass grow with min/max clamping.
            // Freeze items that hit their constraints, then redistribute
            // the excess among unfrozen items.
            let mut frozen = vec![false; count];
            for _pass in 0..10 {
                let total_grow: f32 = line_items
                    .iter()
                    .enumerate()
                    .filter(|(idx, i)| !i.collapsed && !frozen[*idx])
                    .map(|(_, i)| i.flex_grow)
                    .sum();
                if total_grow <= 0.0 {
                    break;
                }
                let remaining: f32 = available_main
                    - line_items.iter().map(|i| i.main_size).sum::<f32>()
                    - total_gaps
                    - total_margins;
                if remaining <= 0.0 {
                    break;
                }
                let mut any_clamped = false;
                for (idx, item) in line_items.iter_mut().enumerate() {
                    if item.collapsed || frozen[idx] {
                        continue;
                    }
                    let grow = remaining * (item.flex_grow / total_grow);
                    let desired = item.main_size + grow;
                    let clamped = desired.min(item.max_main).max(item.min_main);
                    item.main_size = clamped;
                    if (clamped - desired).abs() > 0.001 {
                        frozen[idx] = true;
                        any_clamped = true;
                    }
                }
                if !any_clamped {
                    break;
                }
            }
        } else if free_space < 0.0 {
            // CSS Flexbox §9.7: multi-pass shrink with min/max clamping.
            let mut frozen = vec![false; count];
            for _pass in 0..10 {
                let total_shrink: f32 = line_items
                    .iter()
                    .enumerate()
                    .filter(|(idx, i)| !i.collapsed && !frozen[*idx])
                    .map(|(_, i)| i.flex_shrink * i.base_main_size)
                    .sum();
                if total_shrink <= 0.0 {
                    break;
                }
                let remaining: f32 = available_main
                    - line_items.iter().map(|i| i.main_size).sum::<f32>()
                    - total_gaps
                    - total_margins;
                if remaining >= 0.0 {
                    break;
                }
                let mut any_clamped = false;
                for (idx, item) in line_items.iter_mut().enumerate() {
                    if item.collapsed || frozen[idx] {
                        continue;
                    }
                    let factor = (item.flex_shrink * item.base_main_size) / total_shrink;
                    let desired = item.main_size + remaining * factor;
                    let clamped = desired.min(item.max_main).max(item.min_main);
                    item.main_size = clamped;
                    if (clamped - desired).abs() > 0.001 {
                        frozen[idx] = true;
                        any_clamped = true;
                    }
                }
                if !any_clamped {
                    break;
                }
            }
        }
    }

    // ── Step 4a: visibility: collapse (CSS Flexbox §4.4) ──
    // Collapsed flex items are laid out normally (their cross size contributes
    // to the line's cross size) but their main-axis size is treated as zero
    // so they don't consume space along the main axis.
    for item in &mut items {
        if item.collapsed {
            item.main_size = 0.0;
            // Keep cross_size intact — it still determines the line's cross extent.
        }
    }

    // ── Step 4b: Re-layout items whose resolved size differs from initial ──
    // Children were initially laid out at content_width. After grow/shrink the
    // actual main size may be smaller (shrink) or larger (grow). Re-layout each
    // child at its resolved size so that text wrapping, nested flex, etc. use
    // the correct available width.
    for item in &mut items {
        let resolved_main = item.main_size;

        // Compare resolved size against the actual box dimension from
        // the initial layout, not against base_main_size.  The initial
        // layout_block uses the full parent width for block children
        // with no explicit width, which can be much larger than the
        // flex base size (e.g. flex-basis: auto on an empty element).
        let initial_box_main = tree
            .get(item.box_id)
            .map(|b| {
                if is_row {
                    b.border_rect.width
                } else {
                    b.border_rect.height
                }
            })
            .unwrap_or(0.0);

        // Tolerance: skip re-layout when the difference is negligible
        if (resolved_main - initial_box_main).abs() < 0.5 {
            continue;
        }

        let child_style = styles.get(item.node_id).cloned().unwrap_or_default();

        // Remove old child from tree (detach children list), we'll re-add
        tree.remove_child(box_id, item.box_id);

        let (child_w, child_h) = if is_row {
            (resolved_main, container_height)
        } else {
            (content_width, resolved_main)
        };

        let new_box = if child_style.is_flex_container() {
            crate::flex::layout_flex(
                doc,
                item.node_id,
                styles,
                tree,
                text_measurer,
                image_measurer,
                child_w,
                child_h,
                0.0,
                0.0,
                viewport_w,
                viewport_h,
                base_font_size,
            )
        } else if child_style.is_grid_container() {
            crate::grid::layout_grid(
                doc,
                item.node_id,
                styles,
                tree,
                text_measurer,
                image_measurer,
                child_w,
                child_h,
                0.0,
                0.0,
                viewport_w,
                viewport_h,
                base_font_size,
            )
        } else {
            crate::block::layout_block(
                doc,
                item.node_id,
                styles,
                tree,
                text_measurer,
                image_measurer,
                child_w,
                child_h,
                0.0,
                0.0,
                viewport_w,
                viewport_h,
                base_font_size,
            )
        };

        item.box_id = new_box;
        tree.add_child(box_id, new_box);

        // Update cross size from re-layout
        let new_intrinsic = tree
            .get(new_box)
            .map(|b| b.margin_rect)
            .unwrap_or(Rect::zero());
        item.cross_size = if is_row {
            new_intrinsic.height
        } else {
            new_intrinsic.width
        };
    }

    // ── Step 4c: Enforce the resolved flex main size on each item's box ──
    // CSS Flexbox §9.9: the USED main size of a flex item is the resolved flex
    // length (`item.main_size`), not its content/intrinsic size. Re-laying out a
    // block item at `child_h = resolved_main` (Step 4b) only seeds it as a
    // *containing-block* height; a block with `height:auto` still computes its
    // own height from content and ignores that seed. So a COLUMN flex-grow item
    // with no intrinsic content keeps a 0 border-box height even though it was
    // assigned a non-zero main size — the documented "vertical flex-grow → 0"
    // gap. Stretch the box's main-axis extent to the resolved main size here
    // (mirrors the cross-axis Stretch handling below). Skip collapsed items
    // (their main size is forced to 0) and no-op when the box already matches
    // (e.g. ROW items, whose block width already fills the assigned main size).
    for item in &items {
        if item.collapsed {
            continue;
        }
        if let Some(b) = tree.get_mut(item.box_id) {
            let current_main = if is_row {
                b.border_rect.width
            } else {
                b.border_rect.height
            };
            let delta = item.main_size - current_main;
            if delta.abs() > 0.5 {
                let dw = if is_row { delta } else { 0.0 };
                let dh = if is_row { 0.0 } else { delta };
                b.content_rect.width += dw;
                b.content_rect.height += dh;
                b.padding_rect.width += dw;
                b.padding_rect.height += dh;
                b.border_rect.width += dw;
                b.border_rect.height += dh;
                b.margin_rect.width += dw;
                b.margin_rect.height += dh;
            }
        }
    }

    // ── Step 5: Position items per line ──
    let mut cross_offset = 0.0f32;
    let mut line_cross_sizes: Vec<f32> = Vec::new();

    for line in &lines {
        let line_items = &items[line.start..line.end];
        let count = line_items.len();
        let total_gaps = if count > 1 {
            (count - 1) as f32 * gap
        } else {
            0.0
        };
        // The outer main size of each item includes its (non-auto) main-axis
        // margins, which reserve space along the main axis (CSS Flexbox §9.5).
        let total_margins: f32 = line_items
            .iter()
            .map(|i| i.main_start_margin + i.main_end_margin)
            .sum();
        let used_main: f32 =
            line_items.iter().map(|i| i.main_size).sum::<f32>() + total_gaps + total_margins;
        let remaining = available_main - used_main;

        // CSS Flexbox §8.1: Auto margins on the main axis absorb remaining
        // space *before* justify-content is applied.
        let auto_margin_count: usize = line_items
            .iter()
            .map(|i| {
                (if i.main_start_auto_margin { 1 } else { 0 })
                    + (if i.main_end_auto_margin { 1 } else { 0 })
            })
            .sum();

        let has_auto_margins = auto_margin_count > 0 && remaining > 0.0;
        let auto_margin_size = if has_auto_margins {
            remaining / auto_margin_count as f32
        } else {
            0.0
        };

        // When auto margins absorb space, justify-content has no effect
        let (mut main_pos, extra_gap) = if has_auto_margins {
            (0.0, 0.0)
        } else {
            justify(style.justify_content, remaining, count)
        };

        let line_cross: f32 = line_items
            .iter()
            .map(|i| i.cross_size)
            .fold(0.0f32, |a, b| a.max(b));

        for (i, idx) in (line.start..line.end).enumerate() {
            let item = &mut items[idx];

            // Apply main-axis auto margins
            if has_auto_margins && item.main_start_auto_margin {
                main_pos += auto_margin_size;
            }

            // (x, y) is the desired LOCAL margin-edge position within the
            // flex container's content area (offsets from 0,0). Snapping the
            // item's margin_rect to this position places its whole margin box —
            // the (non-auto) leading margin is already part of that box, so the
            // item's content lands after the leading margin automatically.
            let (x, y) = if is_row {
                (main_pos, cross_offset)
            } else {
                (cross_offset, main_pos)
            };

            if let Some(b) = tree.get_mut(item.box_id) {
                let dx = x - b.margin_rect.x;
                let dy = y - b.margin_rect.y;
                shift_box(b, dx, dy);
            }

            // Advance past the item's full outer main size: leading margin +
            // border-box main size + trailing margin. This reserves the
            // trailing margin (and the leading margin) so the following item
            // starts clear of them (CSS Flexbox §9.5).
            main_pos += item.main_start_margin + item.main_size + item.main_end_margin;
            if has_auto_margins && item.main_end_auto_margin {
                main_pos += auto_margin_size;
            }
            main_pos += gap + if i < count - 1 { extra_gap } else { 0.0 };
        }

        line_cross_sizes.push(line_cross);
        cross_offset += line_cross + cross_gap;
    }

    // ── Step 6: Align items on cross axis ──
    let total_cross = cross_offset
        - if !line_cross_sizes.is_empty() {
            cross_gap
        } else {
            0.0
        };
    // Whether the flex container has a DEFINITE cross size. For a row
    // container the cross axis is the block (height) axis, which is definite
    // only when `height` resolves to a length/percentage; for a column
    // container the cross axis is the inline (width) axis, which is always
    // definite (content_width).
    let definite_cross = if is_row {
        style.height.resolve_px(
            container_height,
            base_font_size,
            font_size,
            viewport_w,
            viewport_h,
        )
    } else {
        Some(content_width)
    };
    let container_cross = definite_cross.unwrap_or(total_cross);

    // CSS Flexbox §9.4 (Cross Sizing → "Determine the used cross size of
    // each flex line"): a SINGLE-LINE flex container's line cross-size is
    // clamped to the container's definite inner cross size. Without this, the
    // line keeps only its intrinsic (max item) cross size, so `align-items`
    // (center / flex-end / etc.) has no free space to distribute and items
    // stay pinned to the cross-start edge — e.g. a `position:fixed; inset:0;
    // display:flex; align-items:center` overlay would render its child
    // top-anchored instead of vertically centred (t67-dialog).
    //
    // Multi-line containers distribute cross free space via align-content
    // (handled below), so this expansion applies only to the single-line case.
    if !should_wrap && line_cross_sizes.len() == 1 {
        if let Some(def_cross) = definite_cross {
            if def_cross > line_cross_sizes[0] {
                line_cross_sizes[0] = def_cross;
            }
        }
    }

    // Align-content (distributes space between lines).
    // CSS Flexbox §8.4: align-content has no effect on single-line flex
    // containers (flex-wrap: nowrap). On multi-line containers it applies even
    // when there is only a single line of items.
    if should_wrap {
        let free_cross = container_cross - total_cross;
        let (mut cross_start, cross_extra) =
            align_content(style.align_content, free_cross, lines.len());

        for (li, line) in lines.iter().enumerate() {
            let delta = cross_start;
            for idx in line.start..line.end {
                let bid = items[idx].box_id;
                let (dx, dy) = if is_row { (0.0, delta) } else { (delta, 0.0) };
                if let Some(b) = tree.get_mut(bid) {
                    shift_box(b, dx, dy);
                }
            }
            cross_start += line_cross_sizes[li] + cross_gap + cross_extra;
        }
    }

    // Align-items per item within each line
    let mut _line_cross_y = 0.0f32;
    for (li, line) in lines.iter().enumerate() {
        let line_cross = line_cross_sizes[li];

        // Calculate the maximum baseline among all baseline-aligned items in this line
        let mut max_baseline = 0.0f32;
        for idx in line.start..line.end {
            let item = &items[idx];
            let child_style = styles.get(item.node_id).cloned().unwrap_or_default();
            let uses_baseline = match child_style.align_self {
                liquide_style_engine::computed::AlignSelf::Baseline => true,
                liquide_style_engine::computed::AlignSelf::Auto => {
                    matches!(style.align_items, AlignItems::Baseline)
                }
                _ => false,
            };
            if uses_baseline {
                max_baseline = max_baseline.max(item.baseline);
            }
        }

        for idx in line.start..line.end {
            let item = &items[idx];
            let child_style = styles.get(item.node_id).cloned().unwrap_or_default();

            // CSS Flexbox §8.3: auto margins on the cross axis override align-self.
            // If both cross margins are auto, center the item. If only one is auto,
            // push the item to the opposite edge.
            let has_cross_auto = item.cross_start_auto_margin || item.cross_end_auto_margin;

            let align = if has_cross_auto {
                // Auto margins override align — we handle this in the offset calc below
                AlignItems::FlexStart // placeholder, overridden
            } else {
                match child_style.align_self {
                    liquide_style_engine::computed::AlignSelf::Auto => style.align_items,
                    liquide_style_engine::computed::AlignSelf::FlexStart => AlignItems::FlexStart,
                    liquide_style_engine::computed::AlignSelf::FlexEnd => AlignItems::FlexEnd,
                    liquide_style_engine::computed::AlignSelf::Center => AlignItems::Center,
                    liquide_style_engine::computed::AlignSelf::Baseline => AlignItems::Baseline,
                    liquide_style_engine::computed::AlignSelf::Stretch => AlignItems::Stretch,
                }
            };

            if let Some(b) = tree.get_mut(item.box_id) {
                // Use margin_rect for cross size since line_cross is margin-box based
                let item_cross = if is_row {
                    b.margin_rect.height
                } else {
                    b.margin_rect.width
                };

                // Handle cross-axis auto margins first
                let cross_offset_val = if has_cross_auto {
                    let free_cross = (line_cross - item_cross).max(0.0);
                    if item.cross_start_auto_margin && item.cross_end_auto_margin {
                        free_cross / 2.0 // center
                    } else if item.cross_start_auto_margin {
                        free_cross // push to end
                    } else {
                        0.0 // push to start
                    }
                } else {
                    match align {
                        AlignItems::FlexStart => 0.0,
                        AlignItems::FlexEnd => line_cross - item_cross,
                        AlignItems::Center => (line_cross - item_cross) / 2.0,
                        AlignItems::Stretch => {
                            // Stretch content to fill line: delta = line_cross - current_margin_box
                            let stretch = (line_cross - item_cross).max(0.0);
                            let dw = if !is_row { stretch } else { 0.0 };
                            let dh = if is_row { stretch } else { 0.0 };
                            b.content_rect.width += dw;
                            b.content_rect.height += dh;
                            b.padding_rect.width += dw;
                            b.padding_rect.height += dh;
                            b.border_rect.width += dw;
                            b.border_rect.height += dh;
                            b.margin_rect.width += dw;
                            b.margin_rect.height += dh;
                            0.0
                        }
                        AlignItems::Baseline => {
                            // Align items so their baselines match
                            // Move item down by (max_baseline - item_baseline)
                            max_baseline - item.baseline
                        }
                    }
                }; // close the if has_cross_auto / else

                let (dx, dy) = if is_row {
                    (0.0, cross_offset_val)
                } else {
                    (cross_offset_val, 0.0)
                };
                shift_box(b, dx, dy);
            }
        }
        _line_cross_y += line_cross_sizes[li] + cross_gap;
    }

    // ── Step 7: Set container geometry ──
    let content_height = if is_row {
        style
            .height
            .resolve_px(
                container_height,
                base_font_size,
                font_size,
                viewport_w,
                viewport_h,
            )
            .unwrap_or(total_cross.max(0.0))
    } else {
        // Column direction: height = max per-line main size (not sum of all items).
        // Each line is a physical column; the container height fits the tallest column.
        let mut max_line_main = 0.0f32;
        for line in &lines {
            let line_items = &items[line.start..line.end];
            let line_main: f32 = line_items.iter().map(|i| i.main_size).sum::<f32>()
                + if line_items.len() > 1 {
                    (line_items.len() - 1) as f32 * gap
                } else {
                    0.0
                };
            max_line_main = max_line_main.max(line_main);
        }
        max_line_main
    };

    if let Some(b) = tree.get_mut(box_id) {
        b.content_rect = Rect::new(content_x, content_y, content_width, content_height);
        b.padding_rect = Rect::new(
            content_x - pad_left,
            content_y - pad_top,
            content_width + pad_left + pad_right,
            content_height + pad_top + pad_bottom,
        );
        b.border_rect = Rect::new(
            b.padding_rect.x - border_left,
            b.padding_rect.y - border_top,
            b.padding_rect.width + border_left + border_right,
            b.padding_rect.height + border_top + border_bottom,
        );
        b.margin_rect = Rect::new(
            b.border_rect.x - mar_left,
            b.border_rect.y - mar_top,
            b.border_rect.width + mar_left + mar_right,
            b.border_rect.height + mar_top + mar_bottom,
        );
    }

    box_id
}

// ── Internal types ──

struct FlexItem {
    box_id: LayoutBoxId,
    node_id: NodeId,
    flex_grow: f32,
    flex_shrink: f32,
    base_main_size: f32,
    main_size: f32,
    cross_size: f32,
    min_main: f32,
    max_main: f32,
    order: i32,
    /// Baseline offset from the cross-start edge (for baseline alignment).
    baseline: f32,
    /// CSS Flexbox §4.4: `visibility: collapse`.
    collapsed: bool,
    /// CSS Flexbox §8.1: auto margins on the main axis absorb free space.
    main_start_auto_margin: bool,
    main_end_auto_margin: bool,
    /// CSS Flexbox §8.3: auto margins on the cross axis center/push the item.
    cross_start_auto_margin: bool,
    cross_end_auto_margin: bool,
    /// Resolved (non-auto) main-axis margins in px. These reserve space along
    /// the main axis: the leading margin shifts the item's content start past
    /// the previous item, and the trailing margin pushes following items along.
    /// Auto main-axis margins are tracked separately via the `*_auto_margin`
    /// flags and resolved later from free space, so they are 0 here.
    main_start_margin: f32,
    main_end_margin: f32,
}

struct FlexLine {
    start: usize,
    end: usize,
}

// ── Helpers ──

/// Reposition a layout box: move content_rect to (x, y) with size (w, h),
/// and propagate position/size deltas to padding/border/margin rects.
/// Shift all rects of a layout box by a position delta.
fn shift_box(b: &mut crate::tree::LayoutBox, dx: f32, dy: f32) {
    b.content_rect.x += dx;
    b.content_rect.y += dy;
    b.padding_rect.x += dx;
    b.padding_rect.y += dy;
    b.border_rect.x += dx;
    b.border_rect.y += dy;
    b.margin_rect.x += dx;
    b.margin_rect.y += dy;
}

fn rdim(
    dim: &Dimension,
    parent_px: f32,
    base_font_size: f32,
    font_size: f32,
    vw: f32,
    vh: f32,
) -> f32 {
    dim.resolve_px(parent_px, base_font_size, font_size, vw, vh)
        .unwrap_or(0.0)
}

/// Compute justify-content start offset and inter-item extra gap.
fn justify(jc: JustifyContent, remaining: f32, count: usize) -> (f32, f32) {
    if count == 0 {
        return (0.0, 0.0);
    }
    match jc {
        JustifyContent::FlexStart => (0.0, 0.0),
        JustifyContent::FlexEnd => (remaining.max(0.0), 0.0),
        JustifyContent::Center => (remaining.max(0.0) / 2.0, 0.0),
        JustifyContent::SpaceBetween => {
            if count > 1 {
                (0.0, (remaining.max(0.0)) / (count - 1) as f32)
            } else {
                (0.0, 0.0)
            }
        }
        JustifyContent::SpaceAround => {
            let s = remaining.max(0.0) / count as f32;
            (s / 2.0, s)
        }
        JustifyContent::SpaceEvenly => {
            let s = remaining.max(0.0) / (count + 1) as f32;
            (s, s)
        }
    }
}

/// Compute align-content start offset and inter-line extra gap.
fn align_content(ac: AlignContent, free: f32, line_count: usize) -> (f32, f32) {
    if line_count == 0 || free <= 0.0 {
        return (0.0, 0.0);
    }
    match ac {
        AlignContent::FlexStart => (0.0, 0.0),
        AlignContent::FlexEnd => (free, 0.0),
        AlignContent::Center => (free / 2.0, 0.0),
        AlignContent::SpaceBetween => {
            if line_count > 1 {
                (0.0, free / (line_count - 1) as f32)
            } else {
                (0.0, 0.0)
            }
        }
        AlignContent::SpaceAround => {
            let s = free / line_count as f32;
            (s / 2.0, s)
        }
        AlignContent::Stretch => (0.0, free / line_count as f32),
        AlignContent::SpaceEvenly => {
            let gap = free / (line_count + 1) as f32;
            (gap, gap)
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::engine::LayoutEngine;
    use crate::geometry::Size;
    use crate::{DefaultImageMeasurer, DefaultTextMeasurer};
    use liquide_dom::Document;
    use liquide_style_engine::StyleMap;
    use liquide_style_engine::computed::{ComputedStyle, Display, FlexDirection};
    use liquide_style_engine::dimension::Dimension;

    /// Regression (t59-flex): a fixed-width FIRST flex child with a
    /// `margin-right` (the menu-item-icon scenario) must reserve both the
    /// container's `padding-left` (content-box origin) AND its own trailing
    /// main-axis margin, so the following `flex-grow` child (the label) starts
    /// after padding-left + icon width + icon margin-right.
    ///
    /// Built programmatically from `ComputedStyle` so it exercises the layout
    /// engine directly, independent of CSS parsing.
    #[test]
    fn fixed_width_first_child_honours_padding_and_margin() {
        let mut doc = Document::new();
        let root = doc.root();
        let item = doc.create_element("menu-item");
        let icon = doc.create_element("menu-item-icon");
        let label = doc.create_element("menu-item-label");
        doc.append_child(root, item);
        doc.append_child(item, icon);
        doc.append_child(item, label);

        let mut sm = StyleMap::new();
        let mut item_s = ComputedStyle::default();
        item_s.display = Display::Flex;
        item_s.flex_direction = FlexDirection::Row;
        item_s.width = Dimension::Px(200.0);
        item_s.height = Dimension::Px(28.0);
        item_s.padding.left = Dimension::Px(12.0);
        item_s.padding.right = Dimension::Px(12.0);
        sm.insert(item, item_s);

        let mut icon_s = ComputedStyle::default();
        icon_s.width = Dimension::Px(16.0);
        icon_s.height = Dimension::Px(16.0);
        icon_s.margin.right = Dimension::Px(8.0);
        sm.insert(icon, icon_s);

        let mut label_s = ComputedStyle::default();
        label_s.flex_grow = 1.0;
        label_s.height = Dimension::Px(16.0);
        sm.insert(label, label_s);

        let mut layout = LayoutEngine::new(Size::new(1280.0, 720.0), 16.0);
        let tree = layout.layout(&doc, &sm, &DefaultTextMeasurer, &DefaultImageMeasurer);

        let icon_abs = tree.absolute_content_rect(tree.find_box_id_by_node(icon).unwrap());
        let label_abs = tree.absolute_content_rect(tree.find_box_id_by_node(label).unwrap());

        // Icon content starts at the container's content-box origin (padding-left).
        assert!(
            (icon_abs.x - 12.0).abs() < 0.5,
            "icon content x = {}, expected ~12 (padding-left honoured)",
            icon_abs.x
        );
        assert!(
            (icon_abs.width - 16.0).abs() < 0.5,
            "icon width = {}, expected 16",
            icon_abs.width
        );
        // Label starts after padding-left(12) + icon width(16) + icon margin-right(8).
        assert!(
            label_abs.x >= 36.0 - 0.5,
            "label content x = {}, expected >= 36 (icon margin-right reserved)",
            label_abs.x
        );
    }

    /// Multiple fixed-width children each with main-axis margins accumulate
    /// correctly along the main axis (no overlap, margins not dropped).
    #[test]
    fn sequential_main_axis_margins_accumulate() {
        let mut doc = Document::new();
        let root = doc.root();
        let row = doc.create_element("row");
        let a = doc.create_element("a");
        let b = doc.create_element("b");
        doc.append_child(root, row);
        doc.append_child(row, a);
        doc.append_child(row, b);

        let mut sm = StyleMap::new();
        let mut row_s = ComputedStyle::default();
        row_s.display = Display::Flex;
        row_s.flex_direction = FlexDirection::Row;
        row_s.width = Dimension::Px(300.0);
        row_s.height = Dimension::Px(40.0);
        sm.insert(row, row_s);

        let mut a_s = ComputedStyle::default();
        a_s.width = Dimension::Px(20.0);
        a_s.height = Dimension::Px(20.0);
        a_s.margin.left = Dimension::Px(10.0);
        a_s.margin.right = Dimension::Px(6.0);
        sm.insert(a, a_s);

        let mut b_s = ComputedStyle::default();
        b_s.width = Dimension::Px(30.0);
        b_s.height = Dimension::Px(20.0);
        b_s.margin.left = Dimension::Px(4.0);
        sm.insert(b, b_s);

        let mut layout = LayoutEngine::new(Size::new(1280.0, 720.0), 16.0);
        let tree = layout.layout(&doc, &sm, &DefaultTextMeasurer, &DefaultImageMeasurer);

        let a_abs = tree.absolute_content_rect(tree.find_box_id_by_node(a).unwrap());
        let b_abs = tree.absolute_content_rect(tree.find_box_id_by_node(b).unwrap());

        // a: margin-left 10 -> content at 10, width 20.
        assert!(
            (a_abs.x - 10.0).abs() < 0.5,
            "a x = {}, expected 10",
            a_abs.x
        );
        // b: 10 + 20 + 6(a margin-right) + 4(b margin-left) = 40.
        assert!(
            (b_abs.x - 40.0).abs() < 0.5,
            "b x = {}, expected 40",
            b_abs.x
        );
    }

    /// Regression (t60 finding #9): a `visibility: collapse` flex item is
    /// treated as zero main size and must NOT trigger a wrap. With a 100px-wide
    /// wrapping row holding a 60px collapsed item followed by two 60px items,
    /// the two visible items (120px > 100px) wrap onto two lines, while the
    /// collapsed item adds no width — i.e. the collapsed item does not push the
    /// first visible item onto its own extra line.
    #[test]
    fn collapsed_item_does_not_affect_wrap() {
        use liquide_style_engine::computed::{FlexWrap, Visibility};

        let mut doc = Document::new();
        let root = doc.root();
        let row = doc.create_element("row");
        let c = doc.create_element("c"); // collapsed
        let a = doc.create_element("a");
        let b = doc.create_element("b");
        doc.append_child(root, row);
        doc.append_child(row, c);
        doc.append_child(row, a);
        doc.append_child(row, b);

        let mut sm = StyleMap::new();
        let mut row_s = ComputedStyle::default();
        row_s.display = Display::Flex;
        row_s.flex_direction = FlexDirection::Row;
        row_s.flex_wrap = FlexWrap::Wrap;
        row_s.width = Dimension::Px(100.0);
        row_s.height = Dimension::Px(200.0);
        sm.insert(row, row_s);

        let mk = |w: f32, collapse: bool| {
            let mut s = ComputedStyle::default();
            s.width = Dimension::Px(w);
            s.height = Dimension::Px(20.0);
            s.flex_shrink = 0.0;
            if collapse {
                s.visibility = Visibility::Collapse;
            }
            s
        };
        sm.insert(c, mk(60.0, true));
        sm.insert(a, mk(60.0, false));
        sm.insert(b, mk(60.0, false));

        let mut layout = LayoutEngine::new(Size::new(1280.0, 720.0), 16.0);
        let tree = layout.layout(&doc, &sm, &DefaultTextMeasurer, &DefaultImageMeasurer);

        let a_abs = tree.absolute_content_rect(tree.find_box_id_by_node(a).unwrap());
        let b_abs = tree.absolute_content_rect(tree.find_box_id_by_node(b).unwrap());

        // a and b each 60px wide; 60+60=120 > 100 so they occupy two lines.
        // The collapsed `c` (zero main size) must not add a third line nor shift
        // a's line: a is the first item on the first line at x≈0.
        assert!(
            (a_abs.x - 0.0).abs() < 0.5,
            "a x = {} (expected 0)",
            a_abs.x
        );
        // b wrapped to the next line, so it also starts at x≈0 but lower.
        assert!(
            (b_abs.x - 0.0).abs() < 0.5,
            "b x = {} (expected 0)",
            b_abs.x
        );
        assert!(
            b_abs.y > a_abs.y + 0.5,
            "b should wrap below a (a.y={}, b.y={})",
            a_abs.y,
            b_abs.y
        );
    }

    /// Regression (t67-dialog): a full-screen `position:fixed; inset:0;
    /// display:flex; align-items:center; justify-content:center` overlay must
    /// vertically AND horizontally centre its single child. Previously the
    /// single (nowrap) flex line kept only its intrinsic cross size, so
    /// `align-items:center` had no free space and the child rendered
    /// top-anchored (the dialog/launcher overlay bug). With the single-line
    /// cross-size clamp to the container's definite height, the child centres.
    #[test]
    fn fixed_fullscreen_flex_centers_child_both_axes() {
        use liquide_style_engine::computed::{AlignItems, JustifyContent, Position};

        let vw = 1000.0f32;
        let vh = 800.0f32;

        let mut doc = Document::new();
        let root = doc.root();
        let overlay = doc.create_element("overlay");
        let child = doc.create_element("child");
        doc.append_child(root, overlay);
        doc.append_child(overlay, child);

        let mut sm = StyleMap::new();

        let mut overlay_s = ComputedStyle::default();
        overlay_s.display = Display::Flex;
        overlay_s.flex_direction = FlexDirection::Row;
        overlay_s.position = Position::Fixed;
        overlay_s.top = Dimension::Px(0.0);
        overlay_s.left = Dimension::Px(0.0);
        overlay_s.width = Dimension::Percent(100.0);
        overlay_s.height = Dimension::Percent(100.0);
        overlay_s.align_items = AlignItems::Center;
        overlay_s.justify_content = JustifyContent::Center;
        sm.insert(overlay, overlay_s);

        let mut child_s = ComputedStyle::default();
        child_s.width = Dimension::Px(400.0);
        child_s.height = Dimension::Px(200.0);
        child_s.flex_grow = 0.0;
        child_s.flex_shrink = 0.0;
        sm.insert(child, child_s);

        let mut layout = LayoutEngine::new(Size::new(vw, vh), 16.0);
        let tree = layout.layout(&doc, &sm, &DefaultTextMeasurer, &DefaultImageMeasurer);

        let child_abs = tree.absolute_content_rect(tree.find_box_id_by_node(child).unwrap());

        // Horizontal centre: (1000 - 400) / 2 = 300.
        assert!(
            (child_abs.x - 300.0).abs() < 1.0,
            "child x = {} (expected 300, horizontally centred)",
            child_abs.x
        );
        // Vertical centre: (800 - 200) / 2 = 300. The whole point of the fix —
        // pre-fix this was ~0 (top-anchored).
        assert!(
            (child_abs.y - 300.0).abs() < 1.0,
            "child y = {} (expected 300, vertically centred — overlay v-centering)",
            child_abs.y
        );
    }

    /// Companion: `align-items: flex-end` on a definite-height single-line row
    /// container pushes the child to the cross-end (bottom) edge — proves the
    /// single-line cross clamp distributes free space generally, not just for
    /// `center`.
    #[test]
    fn fixed_fullscreen_flex_align_end_bottom_anchors_child() {
        use liquide_style_engine::computed::{AlignItems, Position};

        let vw = 1000.0f32;
        let vh = 800.0f32;

        let mut doc = Document::new();
        let root = doc.root();
        let overlay = doc.create_element("overlay");
        let child = doc.create_element("child");
        doc.append_child(root, overlay);
        doc.append_child(overlay, child);

        let mut sm = StyleMap::new();

        let mut overlay_s = ComputedStyle::default();
        overlay_s.display = Display::Flex;
        overlay_s.flex_direction = FlexDirection::Row;
        overlay_s.position = Position::Fixed;
        overlay_s.top = Dimension::Px(0.0);
        overlay_s.left = Dimension::Px(0.0);
        overlay_s.width = Dimension::Percent(100.0);
        overlay_s.height = Dimension::Percent(100.0);
        overlay_s.align_items = AlignItems::FlexEnd;
        sm.insert(overlay, overlay_s);

        let mut child_s = ComputedStyle::default();
        child_s.width = Dimension::Px(400.0);
        child_s.height = Dimension::Px(200.0);
        child_s.flex_grow = 0.0;
        child_s.flex_shrink = 0.0;
        sm.insert(child, child_s);

        let mut layout = LayoutEngine::new(Size::new(vw, vh), 16.0);
        let tree = layout.layout(&doc, &sm, &DefaultTextMeasurer, &DefaultImageMeasurer);

        let child_abs = tree.absolute_content_rect(tree.find_box_id_by_node(child).unwrap());

        // flex-end: child bottom flush with container bottom → y = 800 - 200 = 600.
        assert!(
            (child_abs.y - 600.0).abs() < 1.0,
            "child y = {} (expected 600, bottom-anchored via align-items:flex-end)",
            child_abs.y
        );
    }

    // ── t148: definite containing-block HEIGHT propagation (engine gap #3) ──
    //
    // ROOT CAUSE (t146): a block with a DEFINITE resolved height forwarded the
    // INCOMING container_height to its children instead of its OWN height, so a
    // child column flex container (height:auto) had no definite containing-block
    // height to distribute, and `flex-grow` children collapsed to 0.

    /// (a) A definite-height block whose child is an `height:auto` COLUMN flex
    /// container with two `flex-grow` children: the children must split the
    /// block's definite height proportionally (non-zero). RED before the fix:
    /// the column had no definite main size → free space 0 → both children 0px.
    #[test]
    fn column_flex_grow_distributes_definite_ancestor_height() {
        let mut doc = Document::new();
        let root = doc.root();
        // Definite-height outer block (NOT a flex container itself).
        let outer = doc.create_element("outer");
        // Auto-height column flex container.
        let col = doc.create_element("col");
        let top = doc.create_element("top");
        let bot = doc.create_element("bot");
        doc.append_child(root, outer);
        doc.append_child(outer, col);
        doc.append_child(col, top);
        doc.append_child(col, bot);

        let mut sm = StyleMap::new();

        let mut outer_s = ComputedStyle::default();
        outer_s.display = Display::Block;
        outer_s.width = Dimension::Px(300.0);
        outer_s.height = Dimension::Px(400.0); // DEFINITE
        sm.insert(outer, outer_s);

        let mut col_s = ComputedStyle::default();
        col_s.display = Display::Flex;
        col_s.flex_direction = FlexDirection::Column;
        col_s.width = Dimension::Px(300.0);
        // height: AUTO — must inherit the outer block's 400px as its definite CB.
        sm.insert(col, col_s);

        let mut top_s = ComputedStyle::default();
        top_s.flex_grow = 1.0;
        top_s.flex_basis = Dimension::Px(0.0);
        sm.insert(top, top_s);

        let mut bot_s = ComputedStyle::default();
        bot_s.flex_grow = 3.0;
        bot_s.flex_basis = Dimension::Px(0.0);
        sm.insert(bot, bot_s);

        let mut layout = LayoutEngine::new(Size::new(1280.0, 720.0), 16.0);
        let tree = layout.layout(&doc, &sm, &DefaultTextMeasurer, &DefaultImageMeasurer);

        let top_abs = tree.absolute_content_rect(tree.find_box_id_by_node(top).unwrap());
        let bot_abs = tree.absolute_content_rect(tree.find_box_id_by_node(bot).unwrap());

        // grow 1 : 3 over 400px → 100px / 300px (non-zero is the whole point).
        assert!(
            top_abs.height > 1.0 && bot_abs.height > 1.0,
            "flex-grow children collapsed to 0 (top={}, bot={}) — definite \
             ancestor height NOT propagated",
            top_abs.height,
            bot_abs.height
        );
        assert!(
            (top_abs.height - 100.0).abs() < 1.0,
            "top height = {} (expected ~100 = 1/4 of 400)",
            top_abs.height
        );
        assert!(
            (bot_abs.height - 300.0).abs() < 1.0,
            "bot height = {} (expected ~300 = 3/4 of 400)",
            bot_abs.height
        );
    }

    /// (a') A definite border-box height: the propagated child CB height must be
    /// the CONTENT box (minus padding+border), so flex-grow fills only the inner
    /// region — proving the propagation respects box-sizing, not a raw forward.
    #[test]
    fn column_flex_grow_uses_inner_content_height_under_border_box() {
        use liquide_style_engine::computed::BoxSizing;

        let mut doc = Document::new();
        let root = doc.root();
        let outer = doc.create_element("outer");
        let col = doc.create_element("col");
        let child = doc.create_element("child");
        doc.append_child(root, outer);
        doc.append_child(outer, col);
        doc.append_child(col, child);

        let mut sm = StyleMap::new();

        let mut outer_s = ComputedStyle::default();
        outer_s.display = Display::Block;
        outer_s.box_sizing = BoxSizing::BorderBox;
        outer_s.width = Dimension::Px(300.0);
        outer_s.height = Dimension::Px(400.0); // border-box: includes padding
        outer_s.padding.top = Dimension::Px(30.0);
        outer_s.padding.bottom = Dimension::Px(20.0);
        sm.insert(outer, outer_s);

        let mut col_s = ComputedStyle::default();
        col_s.display = Display::Flex;
        col_s.flex_direction = FlexDirection::Column;
        sm.insert(col, col_s);

        let mut child_s = ComputedStyle::default();
        child_s.flex_grow = 1.0;
        child_s.flex_basis = Dimension::Px(0.0);
        sm.insert(child, child_s);

        let mut layout = LayoutEngine::new(Size::new(1280.0, 720.0), 16.0);
        let tree = layout.layout(&doc, &sm, &DefaultTextMeasurer, &DefaultImageMeasurer);

        let child_abs = tree.absolute_content_rect(tree.find_box_id_by_node(child).unwrap());

        // inner content height = 400 - 30 - 20 = 350.
        assert!(
            (child_abs.height - 350.0).abs() < 1.0,
            "child height = {} (expected ~350 = 400 border-box minus 30+20 padding)",
            child_abs.height
        );
    }

    /// (c) The DEFINITE-height fix must change the containing block ONLY for a
    /// definite ancestor — it must NOT alter the AUTO-height path. With an
    /// AUTO-height ancestor, block.rs forwards the INCOMING `container_height`
    /// unchanged (the existing behaviour: the viewport height flows down through
    /// auto blocks), so a `height:50%` child resolves against that forwarded
    /// value (720 viewport → 360), NOT against any fabricated definite height.
    /// With a DEFINITE ancestor, the SAME child resolves against the ancestor's
    /// OWN height (400 → 200). The two values differing is the whole point: the
    /// fix substitutes the definite height ONLY where one exists.
    #[test]
    fn percent_height_child_uses_own_definite_height_not_forwarded() {
        // ── auto-height ancestor: 50% resolves against the FORWARDED height ──
        // (unchanged by the fix — proves we don't disturb the auto path).
        let mut doc = Document::new();
        let root = doc.root();
        let outer = doc.create_element("outer"); // AUTO height
        let inner = doc.create_element("inner"); // height: 50%
        doc.append_child(root, outer);
        doc.append_child(outer, inner);

        let mut sm = StyleMap::new();
        let mut outer_s = ComputedStyle::default();
        outer_s.display = Display::Block;
        outer_s.width = Dimension::Px(300.0);
        // height: AUTO
        sm.insert(outer, outer_s);

        let mut inner_s = ComputedStyle::default();
        inner_s.display = Display::Block;
        inner_s.width = Dimension::Px(300.0);
        inner_s.height = Dimension::Percent(50.0);
        sm.insert(inner, inner_s);

        let mut layout = LayoutEngine::new(Size::new(1280.0, 720.0), 16.0);
        let tree = layout.layout(&doc, &sm, &DefaultTextMeasurer, &DefaultImageMeasurer);
        let inner_abs = tree.absolute_content_rect(tree.find_box_id_by_node(inner).unwrap());
        // Auto ancestor forwards the viewport height (720) unchanged → 50% = 360.
        // The fix did NOT fabricate a different definite CB here.
        assert!(
            (inner_abs.height - 360.0).abs() < 1.0,
            "inner height = {} (expected ~360 = 50% of forwarded 720 viewport; \
             auto-height path must be unchanged)",
            inner_abs.height
        );

        // ── definite-height ancestor: same 50% child uses the ANCESTOR'S OWN
        // 400px (→200), NOT the forwarded 720 (→360). This is the fix.
        let mut doc2 = Document::new();
        let root2 = doc2.root();
        let outer2 = doc2.create_element("outer");
        let inner2 = doc2.create_element("inner");
        doc2.append_child(root2, outer2);
        doc2.append_child(outer2, inner2);

        let mut sm2 = StyleMap::new();
        let mut outer2_s = ComputedStyle::default();
        outer2_s.display = Display::Block;
        outer2_s.width = Dimension::Px(300.0);
        outer2_s.height = Dimension::Px(400.0); // DEFINITE
        sm2.insert(outer2, outer2_s);

        let mut inner2_s = ComputedStyle::default();
        inner2_s.display = Display::Block;
        inner2_s.width = Dimension::Px(300.0);
        inner2_s.height = Dimension::Percent(50.0);
        sm2.insert(inner2, inner2_s);

        let mut layout2 = LayoutEngine::new(Size::new(1280.0, 720.0), 16.0);
        let tree2 = layout2.layout(&doc2, &sm2, &DefaultTextMeasurer, &DefaultImageMeasurer);
        let inner2_abs = tree2.absolute_content_rect(tree2.find_box_id_by_node(inner2).unwrap());
        // 50% of the definite 400px ancestor = 200px.
        assert!(
            (inner2_abs.height - 200.0).abs() < 1.0,
            "inner height = {} (expected ~200 = 50% of definite 400 ancestor)",
            inner2_abs.height
        );
    }

    /// (d) HORIZONTAL (row) flex must be unaffected by the height-propagation
    /// fix: a definite-height block with a row flex child whose items flex-grow
    /// still splits the WIDTH, and the height fix changes nothing on the main
    /// (horizontal) axis.
    #[test]
    fn row_flex_grow_unaffected_by_height_propagation() {
        let mut doc = Document::new();
        let root = doc.root();
        let outer = doc.create_element("outer");
        let row = doc.create_element("row");
        let a = doc.create_element("a");
        let b = doc.create_element("b");
        doc.append_child(root, outer);
        doc.append_child(outer, row);
        doc.append_child(row, a);
        doc.append_child(row, b);

        let mut sm = StyleMap::new();

        let mut outer_s = ComputedStyle::default();
        outer_s.display = Display::Block;
        outer_s.width = Dimension::Px(400.0);
        outer_s.height = Dimension::Px(200.0); // DEFINITE (exercises propagation)
        sm.insert(outer, outer_s);

        let mut row_s = ComputedStyle::default();
        row_s.display = Display::Flex;
        row_s.flex_direction = FlexDirection::Row;
        row_s.width = Dimension::Px(400.0);
        row_s.height = Dimension::Px(50.0);
        sm.insert(row, row_s);

        let mut a_s = ComputedStyle::default();
        a_s.flex_grow = 1.0;
        a_s.flex_basis = Dimension::Px(0.0);
        a_s.height = Dimension::Px(50.0);
        sm.insert(a, a_s);

        let mut b_s = ComputedStyle::default();
        b_s.flex_grow = 1.0;
        b_s.flex_basis = Dimension::Px(0.0);
        b_s.height = Dimension::Px(50.0);
        sm.insert(b, b_s);

        let mut layout = LayoutEngine::new(Size::new(1280.0, 720.0), 16.0);
        let tree = layout.layout(&doc, &sm, &DefaultTextMeasurer, &DefaultImageMeasurer);

        let a_abs = tree.absolute_content_rect(tree.find_box_id_by_node(a).unwrap());
        let b_abs = tree.absolute_content_rect(tree.find_box_id_by_node(b).unwrap());

        // Equal grow over 400px → 200 each (horizontal split intact).
        assert!(
            (a_abs.width - 200.0).abs() < 1.0,
            "a width = {} (expected ~200; row flex-grow broke)",
            a_abs.width
        );
        assert!(
            (b_abs.width - 200.0).abs() < 1.0,
            "b width = {} (expected ~200; row flex-grow broke)",
            b_abs.width
        );
    }
}
