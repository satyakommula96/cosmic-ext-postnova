// SPDX-License-Identifier: GPL-3.0-only

//! Text selection and links under the pointer.

use super::*;

/// Sets the text selection (see [`Renderer::select`]) and repaints the
/// rows of painted strips where it was or now is.
pub(crate) fn select(
    doc: &mut BaseDocument,
    painting: &mut Painting,
    span: Option<((f32, f32), (f32, f32))>,
) -> Selection {
    let anchor = span.and_then(|((x, y), _)| text_position_near(doc, x, y));
    match (span, anchor) {
        (Some((_, (x, y))), Some((node, offset))) => {
            doc.set_text_selection(node, offset, node, offset);
            if let Some((node, offset)) = text_position_near(doc, x, y) {
                doc.update_selection_focus(node, offset);
            }
        }
        _ => doc.clear_text_selection(),
    }
    let rows = selected_rows(doc, painting.scale, painting.height);
    let changed = match (painting.selected_rows, rows) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
        (a, b) => a.or(b),
    };
    painting.selected_rows = rows;
    let mut patches = Vec::new();
    if let Some((from, to)) = changed {
        for (index, &(top, height, width)) in painting.strips.iter().enumerate() {
            let (start, end) = (from.max(top), to.min(top + height));
            if start >= end {
                continue;
            }
            doc.set_viewport_scroll(blitz_dom::Point {
                x: 0.0,
                y: f64::from(start) / f64::from(painting.scale),
            });
            let h = end - start;
            let mut pixels = anyrender::render_to_buffer::<VelloCpuImageRenderer, _>(
                |scene| blitz_paint::paint_scene(scene, doc, painting.scale as f64, width, h, 0, 0),
                width,
                h,
            );
            if painting.options.dark {
                darken(&mut pixels, width, start, h, &painting.pictures);
            }
            patches.push(Patch {
                strip: index,
                top: start - top,
                width,
                height: h,
                pixels,
            });
        }
        doc.set_viewport_scroll(blitz_dom::Point { x: 0.0, y: 0.0 });
    }
    Selection {
        // Without the places to break added to identifiers (see
        // `with_break_points`), which would come along when pasted.
        text: doc
            .get_selected_text()
            .map(|t| t.replace(crate::tables::BREAK, ""))
            .filter(|t| !t.trim().is_empty()),
        patches,
    }
}

/// The text position at CSS (x, y), or, past the end of a line, the
/// nearest one to its left (as a drag past the text selects to the end).
pub(crate) fn text_position_near(
    doc: &BaseDocument,
    x: f32,
    y: f32,
) -> Option<(blitz_traits::node_id::NodeId, usize)> {
    const STEP: f32 = 8.0;
    let mut x = x;
    loop {
        if let Some(found) = doc.find_text_position(x, y) {
            return Some(found);
        }
        if x <= 0.0 {
            return None;
        }
        x = (x - STEP).max(0.0);
    }
}

/// Physical rows covered by the boxes of selected text.
pub(crate) fn selected_rows(doc: &BaseDocument, scale: f32, height: u32) -> Option<(u32, u32)> {
    let mut rows: Option<(f32, f32)> = None;
    for (id, _, _) in doc.get_text_selection_ranges() {
        let Some(node) = doc.get_node(id) else {
            continue;
        };
        let top = node.absolute_position(0.0, 0.0).y;
        let bottom = top + node.final_layout().size.height;
        if !(top.is_finite() && bottom.is_finite()) {
            continue;
        }
        rows = Some(rows.map_or((top, bottom), |(a, b)| (a.min(top), b.max(bottom))));
    }
    let (top, bottom) = rows?;
    // A pixel of room for anti-aliased edges.
    let top = (((top * scale).floor() - 1.0).max(0.0) as u32).min(height);
    let bottom = (((bottom * scale).ceil() + 1.0).max(0.0) as u32).min(height);
    (bottom > top).then_some((top, bottom))
}

/// The `href` of the link at CSS position (x, y), if any.
pub(crate) fn link_at(doc: &BaseDocument, x: f32, y: f32) -> Option<String> {
    let hit = doc.hit(x, y)?;
    let mut node = doc.get_node(hit.node_id);
    while let Some(n) = node {
        if let Some(el) = n.element_data()
            && AsRef::<str>::as_ref(&el.name.local) == "a"
            && let Some(href) = el.attr(blitz_dom::local_name!("href"))
        {
            let href = href.trim();
            let lower = href.to_ascii_lowercase();
            if lower.starts_with("https://")
                || lower.starts_with("http://")
                || lower.starts_with("mailto:")
            {
                return Some(href.to_owned());
            }
            return None;
        }
        node = n.parent.and_then(|p| doc.get_node(p));
    }
    None
}
