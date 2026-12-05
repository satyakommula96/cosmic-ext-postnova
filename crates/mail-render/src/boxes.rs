// SPDX-License-Identifier: GPL-3.0-only

//! Fix-ups for boxes other than tables: scroll areas, right-to-left lists and one-sided borders.

use super::*;

/// Makes `overflow: auto/scroll` elements grow to their content. Returns how
/// many were changed. `hidden` and `clip` are left alone: emails use them
/// on purpose (e.g. to hide preheader text).
pub(crate) fn expand_scroll_areas(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use style::values::computed::Overflow;
    let scrolls = |o: Overflow| matches!(o, Overflow::Scroll | Overflow::Auto);
    let targets: Vec<(blitz_traits::node_id::NodeId, bool, bool, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            let element = node.element_data()?;
            let styles = node.primary_styles()?;
            let (x, y) = (
                scrolls(styles.clone_overflow_x()),
                scrolls(styles.clone_overflow_y()),
            );
            let tag = AsRef::<str>::as_ref(&element.name.local).to_owned();
            // The root and body scroll the page itself.
            if !(x || y) || tag == "html" || tag == "body" {
                return None;
            }
            Some((
                id,
                x,
                y,
                element
                    .attr(blitz_dom::local_name!("style"))
                    .unwrap_or("")
                    .to_owned(),
            ))
        })
        .collect();
    if targets.is_empty() {
        return 0;
    }
    // Boxes around a widened scroll area that clip their content (a card
    // with `overflow: hidden` for its rounded corners) would cut off what
    // the scroll area now shows: they let it show too.
    let mut unclip: Vec<(blitz_traits::node_id::NodeId, String)> = Vec::new();
    for (id, x, _, _) in &targets {
        if !x {
            continue;
        }
        let mut parent = doc.get_node(*id).and_then(|n| n.parent);
        while let Some(p) = parent {
            let Some(node) = doc.get_node(p) else { break };
            let clips = node
                .primary_styles()
                .is_some_and(|s| matches!(s.clone_overflow_x(), Overflow::Hidden | Overflow::Clip));
            let tag = node
                .element_data()
                .map(|el| AsRef::<str>::as_ref(&el.name.local).to_owned());
            if clips
                && !matches!(tag.as_deref(), Some("html" | "body"))
                && !unclip.iter().any(|(u, _)| *u == p)
                && !targets.iter().any(|(t, ..)| *t == p)
            {
                let style = node
                    .element_data()
                    .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';')
                    .to_owned();
                unclip.push((p, format!("{style};overflow:visible !important")));
            }
            parent = node.parent;
        }
    }
    let mut mutator = doc.mutate();
    for (id, css) in &unclip {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    for (id, x, y, style) in &targets {
        let mut css = style.trim().trim_end_matches(';').to_owned();
        if *x {
            css.push_str(";overflow-x:visible !important;max-width:none !important");
        }
        if *y {
            css.push_str(
                ";overflow-y:visible !important;max-height:none !important;height:auto !important",
            );
        }
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, &css);
    }
    drop(mutator);
    tracing::debug!(count = targets.len(), "expanded scroll areas");
    targets.len()
}

/// Blitz always draws `list-style-position: outside` markers to the left
/// of the item, so in a right-to-left list they land off the page or
/// under the text. Such items get `inside` markers, which are part of the
/// first line and follow its direction to the right-hand side, as in a
/// browser (only lines after the first wrap under the marker rather than
/// beside it). Returns how many changed.
pub(crate) fn rtl_list_markers_inside(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use style::computed_values::direction::T as Direction;
    use style::computed_values::list_style_position::T as Position;
    let targets: Vec<(blitz_traits::node_id::NodeId, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            let el = node.element_data()?;
            let styles = node.primary_styles()?;
            let rtl_outside = styles.get_box().display.is_list_item()
                && styles.clone_direction() == Direction::Rtl
                && styles.clone_list_style_position() == Position::Outside;
            rtl_outside.then(|| {
                let style = el
                    .attr(blitz_dom::local_name!("style"))
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';')
                    .to_owned();
                (id, format!("{style};list-style-position:inside !important"))
            })
        })
        .collect();
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    targets.len()
}

/// Blitz paints no border on a rounded box whose sides differ, such as
/// `border-left: 4px solid; border-radius: 6px` (an accent bar on a
/// heading). Those boxes lose their rounding instead, which keeps the bar.
/// Returns how many changed.
pub(crate) fn square_one_sided_borders(doc: &mut BaseDocument) -> usize {
    use style::values::specified::BorderStyle;
    let targets: Vec<(blitz_traits::node_id::NodeId, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            let el = node.element_data()?;
            let styles = node.primary_styles()?;
            let b = styles.get_border();
            let width = |w: style::values::computed::Au, s: BorderStyle| {
                if matches!(s, BorderStyle::None | BorderStyle::Hidden) {
                    0.0
                } else {
                    w.to_f32_px()
                }
            };
            let w = [
                width(b.border_top_width.0, b.border_top_style),
                width(b.border_right_width.0, b.border_right_style),
                width(b.border_bottom_width.0, b.border_bottom_style),
                width(b.border_left_width.0, b.border_left_style),
            ];
            let one_sided =
                w.iter().any(|&x| x > 0.0) && w.iter().any(|&x| (x - w[0]).abs() > 0.01);
            let zero = <style::values::computed::BorderCornerRadius as style::Zero>::zero();
            let rounded = [
                &b.border_top_left_radius,
                &b.border_top_right_radius,
                &b.border_bottom_right_radius,
                &b.border_bottom_left_radius,
            ]
            .iter()
            .any(|r| **r != zero);
            (one_sided && rounded).then(|| {
                let style = el
                    .attr(blitz_dom::local_name!("style"))
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';')
                    .to_owned();
                (id, format!("{style};border-radius:0 !important"))
            })
        })
        .collect();
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    targets.len()
}

/// Blitz sizes an `inline-flex` or `inline-grid` box to its content on one
/// line, however wide that is; a browser stops it at the width its
/// container has, and the text inside wraps. Jira notifications set their
/// issue title link `display: inline-flex`, so a long title ran off the
/// page on one line and made the whole email scroll sideways. Such boxes
/// wider than their container get `max-width: 100%`. Returns how many
/// changed.
pub(crate) fn fit_inline_boxes(doc: &mut BaseDocument) -> usize {
    use blitz_traits::node_id::NodeId;
    use style::values::specified::box_::{Display, DisplayOutside};
    let display = |doc: &BaseDocument, id: NodeId| -> Option<Display> {
        Some(doc.get_node(id)?.primary_styles()?.get_box().display)
    };
    let targets: Vec<(NodeId, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            let shown = display(doc, id)?;
            if shown != Display::InlineFlex && shown != Display::InlineGrid {
                return None;
            }
            // The block it sits in, past any inline elements around it.
            let mut up = node.parent;
            let container = loop {
                let p = up?;
                if display(doc, p)?.outside() != DisplayOutside::Inline {
                    break doc.get_node(p)?;
                }
                up = doc.get_node(p)?.parent;
            };
            let outer = container.final_layout();
            let room = outer.size.width
                - outer.padding.left
                - outer.padding.right
                - outer.border.left
                - outer.border.right;
            (room > 0.0 && node.final_layout().size.width > room + 1.0).then(|| {
                let style = node
                    .element_data()?
                    .attr(blitz_dom::local_name!("style"))
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';')
                    .to_owned();
                Some((id, format!("{style};max-width:100% !important")))
            })?
        })
        .collect();
    let mut mutator = doc.mutate();
    for (id, css) in &targets {
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        mutator.set_attribute(*id, name, css);
    }
    drop(mutator);
    targets.len()
}

/// Blitz clips `text-overflow: ellipsis` text where its box ends, often
/// mid-letter, without the "…" (a long file name in a Gmail Drive chip, a
/// heading in a narrow column). Text that overflows such a box, a single
/// line of left-to-right text with nothing but text inside, is cut at the
/// last letter that leaves room for "…", which follows it. Returns how
/// many changed.
pub(crate) fn ellipsize_overflowing_text(doc: &mut BaseDocument) -> usize {
    use blitz_traits::node_id::NodeId;
    use parley::layout::PositionedLayoutItem;
    use style::computed_values::direction::T as Direction;
    use style::values::computed::Overflow;
    use style::values::specified::text::TextOverflowSide;
    let scale = doc.viewport().scale();
    let targets: Vec<(NodeId, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            let styles = node.primary_styles()?;
            let overflow = &styles.get_text().text_overflow;
            let ellipsis = matches!(overflow.second, TextOverflowSide::Ellipsis)
                || (overflow.sides_are_logical
                    && matches!(overflow.first, TextOverflowSide::Ellipsis));
            if !ellipsis
                || styles.get_box().overflow_x == Overflow::Visible
                || styles.get_inherited_box().direction == Direction::Rtl
            {
                return None;
            }
            // Only text inside, so the cut text can replace it.
            let text_only = !node.children.is_empty()
                && node
                    .children
                    .iter()
                    .all(|&c| doc.get_node(c).is_some_and(|n| n.text_data().is_some()));
            if !text_only {
                return None;
            }
            let inline = node.element_data()?.inline_layout_data.as_ref()?;
            let layout = &inline.layout;
            let line = layout.lines().next()?;
            if layout.lines().nth(1).is_some() {
                return None;
            }
            let outer = node.final_layout();
            let room = outer.size.width
                - outer.padding.left
                - outer.padding.right
                - outer.border.left
                - outer.border.right;
            if room <= 0.0 || layout.width() / scale <= room + 0.5 {
                return None;
            }
            // Room for the text before "…", about an em wide.
            let em = styles.get_font().font_size.computed_size().px();
            let limit = (room - em) * scale;
            let mut cut = None;
            'runs: for item in line.items() {
                let PositionedLayoutItem::GlyphRun(run) = item else {
                    continue;
                };
                let mut x = run.offset();
                for cluster in run.run().clusters() {
                    x += cluster.advance();
                    if x > limit {
                        cut = Some(cluster.text_range().start);
                        break 'runs;
                    }
                }
            }
            let text = inline.text.get(..cut?)?.trim();
            Some((id, format!("{text}…")))
        })
        .collect();
    let mut mutator = doc.mutate();
    for (id, text) in &targets {
        // The first text child gets the cut text, the others none.
        let children = mutator.child_ids(*id);
        for (i, child) in children.into_iter().enumerate() {
            mutator.set_node_text(child, if i == 0 { text } else { "" });
        }
    }
    drop(mutator);
    targets.len()
}
