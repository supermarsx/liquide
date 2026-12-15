//! CSS filter and backdrop-filter conversion to paint-layer FilterOp.

use liquide_compositor::property_tree::FilterOp;
use liquide_compositor::scene::{BackdropFilterSpec, FilterSpec};
use liquide_dom::{Document, NodeData, NodeId};

/// Convert a CSS `filter` spec to a paint-layer `FilterOp`.
pub(crate) fn filter_spec_to_op(
    spec: &FilterSpec,
    doc: &Document,
    source: NodeId,
) -> Option<FilterOp> {
    Some(match spec {
        FilterSpec::Blur { radius } => FilterOp::Blur(*radius),
        FilterSpec::Brightness(v) => FilterOp::Brightness(*v),
        FilterSpec::Contrast(v) => FilterOp::Contrast(*v),
        FilterSpec::Saturate(v) => FilterOp::Saturate(*v),
        FilterSpec::HueRotate(v) => FilterOp::HueRotate(*v),
        FilterSpec::Grayscale(v) => FilterOp::Grayscale(*v),
        FilterSpec::Sepia(v) => FilterOp::Sepia(*v),
        FilterSpec::Invert(v) => FilterOp::Invert(*v),
        FilterSpec::Opacity(v) => FilterOp::Opacity(*v),
        FilterSpec::DropShadow {
            offset_x,
            offset_y,
            blur,
            color,
        } => FilterOp::DropShadow {
            offset_x: *offset_x,
            offset_y: *offset_y,
            blur_radius: *blur,
            color: *color,
        },
        FilterSpec::Url(url) => {
            match local_svg_color_filter(doc, source, url) {
                Some(op) => op,
                None => {
                    static WARNED: std::sync::Once = std::sync::Once::new();
                    WARNED.call_once(|| tracing::warn!(
                    "Unsupported or unresolved SVG filter reference; keeping source graphics"
                ));
                    return None;
                }
            }
        }
    })
}

/// Deliberately small, resource-free SVG subset: a same-tree fragment into an
/// inline SVG filter with one feColorMatrix(saturate|hueRotate) primitive.
/// SVG defaults to linearRGB; require an explicit sRGB declaration rather
/// than silently produce a different color. No external documents, scripts,
/// filter graphs, custom region/units, or style interpolation are evaluated.
fn local_svg_color_filter(doc: &Document, source: NodeId, reference: &str) -> Option<FilterOp> {
    let name = reference.strip_prefix('#')?;
    if name.is_empty()
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        return None;
    }
    let id = doc.get_element_by_id(name)?;
    let filter = doc.get(id)?;
    if !filter.tag_name().eq_ignore_ascii_case("filter")
        || filter
            .attrs
            .iter()
            .any(|(key, _)| !matches!(key, "id" | "color-interpolation-filters"))
        || tree_scope(doc, source)? != tree_scope(doc, id)?
    {
        return None;
    }
    let mut parent = filter.parent;
    let mut in_svg = false;
    while let Some(ancestor) = parent {
        let node = doc.get(ancestor)?;
        if node.tag_name().eq_ignore_ascii_case("svg") {
            in_svg = true;
            break;
        }
        if matches!(node.data, NodeData::ShadowRoot) {
            break;
        }
        parent = node.parent;
    }
    if !in_svg {
        return None;
    }

    let mut elements = filter.children.iter().filter_map(|&node| {
        let node = doc.get(node)?;
        match node.data {
            NodeData::Comment(_) => None,
            NodeData::Text(ref s) if s.trim().is_empty() => None,
            _ => Some(node),
        }
    });
    let primitive = elements.next()?;
    if elements.next().is_some()
        || !primitive.tag_name().eq_ignore_ascii_case("fecolormatrix")
        || !primitive.children.is_empty()
        || primitive.attrs.iter().any(|(key, _)| {
            !matches!(
                key,
                "type" | "values" | "in" | "color-interpolation-filters"
            )
        })
        || primitive
            .get_attribute("in")
            .is_some_and(|s| s != "SourceGraphic")
        || primitive
            .get_attribute("color-interpolation-filters")
            .or_else(|| filter.get_attribute("color-interpolation-filters"))
            != Some("sRGB")
    {
        return None;
    }
    let value = primitive
        .get_attribute("values")?
        .trim()
        .parse::<f32>()
        .ok()?;
    if !value.is_finite() {
        return None;
    }
    match primitive.get_attribute("type")? {
        "saturate" if (0.0..=1.0).contains(&value) => Some(FilterOp::Saturate(value)),
        "hueRotate" => Some(FilterOp::HueRotate(value.rem_euclid(360.0))),
        _ => None,
    }
}

fn tree_scope(doc: &Document, mut id: NodeId) -> Option<NodeId> {
    loop {
        let node = doc.get(id)?;
        if matches!(node.data, NodeData::ShadowRoot) {
            return Some(id);
        }
        match node.parent {
            Some(parent) => id = parent,
            None => return Some(id),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_only_inline_source_graphic_filters() {
        let mut doc = Document::new();
        let svg = doc.create_element("svg");
        let filter = doc.create_element("filter");
        let matrix = doc.create_element("feColorMatrix");
        let target = doc.create_element("div");
        let root = doc.root();
        doc.append_child(root, target);
        doc.append_child(root, svg);
        doc.append_child(svg, filter);
        doc.append_child(filter, matrix);
        doc.set_id(filter, "muted");
        doc.set_attribute(filter, "color-interpolation-filters", "sRGB");
        doc.set_attribute(matrix, "type", "saturate");
        doc.set_attribute(matrix, "values", "0.25");
        assert!(matches!(
            local_svg_color_filter(&doc, target, "#muted"),
            Some(FilterOp::Saturate(0.25))
        ));
        let mut engine = liquide_style_engine::StyleEngine::default();
        engine.add_stylesheet(
            "div { display: block; width: 30px; height: 30px; background: red; filter: url(#muted); }",
        );
        let styles = engine.restyle_all(&doc);
        let mut layout =
            liquide_layout::LayoutEngine::new(liquide_layout::Size::new(100.0, 100.0), 16.0);
        let tree = layout.layout(
            &doc,
            &styles,
            &liquide_layout::DefaultTextMeasurer,
            &liquide_layout::DefaultImageMeasurer,
        );
        let list = crate::Painter::new().paint(&doc, &tree, &styles);
        assert!(list.items.iter().any(|item| matches!(
            item,
            crate::DisplayItem::PushFilter { filters }
                if matches!(filters.as_slice(), [FilterOp::Saturate(0.25)])
        )));

        assert!(local_svg_color_filter(&doc, target, "effects.svg#muted").is_none());
        assert!(local_svg_color_filter(&doc, target, "#missing").is_none());
        doc.set_attribute(matrix, "in", "BackgroundImage");
        assert!(local_svg_color_filter(&doc, target, "#muted").is_none());
        doc.remove_attribute(matrix, "in");
        doc.set_attribute(matrix, "values", "NaN");
        assert!(local_svg_color_filter(&doc, target, "#muted").is_none());
        doc.set_attribute(matrix, "values", "0.25");
        doc.remove_attribute(filter, "color-interpolation-filters");
        assert!(local_svg_color_filter(&doc, target, "#muted").is_none());
    }
}

/// Convert a CSS `backdrop-filter` spec to a paint-layer `FilterOp`.
pub(crate) fn backdrop_spec_to_op(spec: &BackdropFilterSpec) -> Option<FilterOp> {
    Some(match spec {
        BackdropFilterSpec::Blur { radius } => FilterOp::Blur(*radius),
        BackdropFilterSpec::Brightness(v) => FilterOp::Brightness(*v),
        BackdropFilterSpec::Contrast(v) => FilterOp::Contrast(*v),
        BackdropFilterSpec::Saturate(v) => FilterOp::Saturate(*v),
        BackdropFilterSpec::HueRotate(v) => FilterOp::HueRotate(*v),
        BackdropFilterSpec::Grayscale(v) => FilterOp::Grayscale(*v),
        BackdropFilterSpec::Sepia(v) => FilterOp::Sepia(*v),
        BackdropFilterSpec::Invert(v) => FilterOp::Invert(*v),
        BackdropFilterSpec::Opacity(v) => FilterOp::Opacity(*v),
    })
}
