// SPDX-License-Identifier: GPL-3.0-only

//! Fix-ups for email tables where Blitz's table layout differs from a browser's.

use super::*;

/// Responsive emails stack their columns on narrow screens by making table
/// cells blocks (`@media (max-width:660px) { .stack .column {
/// display:block } }`). A browser wraps such cells in an anonymous cell,
/// so they stack; Blitz lays them out at no height, and the email, its
/// sections all in such cells, comes out empty. The tables holding them
/// become blocks throughout (row groups, rows and their other visible
/// cells too), so the columns stack as they would on a phone. Returns how
/// many elements changed.
pub(crate) fn stack_block_cells(doc: &mut BaseDocument) -> usize {
    use blitz_traits::node_id::NodeId;
    use style::values::specified::box_::Display;
    let tag = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    let display = |doc: &BaseDocument, id: NodeId| -> Option<Display> {
        Some(doc.get_node(id)?.primary_styles()?.get_box().display)
    };
    let table_of = |doc: &BaseDocument, row: NodeId| -> Option<NodeId> {
        let mut up = doc.get_node(row).and_then(|n| n.parent);
        while let Some(p) = up {
            if tag(doc, p).as_deref() == Some("table") {
                return Some(p);
            }
            up = doc.get_node(p).and_then(|n| n.parent);
        }
        None
    };
    // A browser wraps a row's cells that are no longer cells, each run of
    // them, in one anonymous cell. A row of such cells only (two or more)
    // so stacks them, and its table becomes blocks; a lone one, or one
    // beside real cells, keeps to its column and becomes a cell again.
    let mut tables: Vec<NodeId> = Vec::new();
    let mut cells_again: Vec<(NodeId, NodeId)> = Vec::new();
    for (id, node) in doc.tree().iter() {
        if !matches!(tag(doc, id).as_deref(), Some("td" | "th")) {
            continue;
        }
        let Some(shown) = display(doc, id) else {
            continue;
        };
        if shown == Display::TableCell || shown == Display::None {
            continue;
        }
        let Some(row) = node
            .parent
            .filter(|&p| tag(doc, p).as_deref() == Some("tr"))
        else {
            continue;
        };
        let Some(table) = table_of(doc, row) else {
            continue;
        };
        let siblings: Vec<Display> = doc
            .get_node(row)
            .map(|r| {
                r.children
                    .iter()
                    .filter(|&&c| matches!(tag(doc, c).as_deref(), Some("td" | "th")))
                    .filter_map(|&c| display(doc, c))
                    .filter(|&d| d != Display::None)
                    .collect()
            })
            .unwrap_or_default();
        if siblings.len() >= 2 && !siblings.contains(&Display::TableCell) {
            if !tables.contains(&table) {
                tables.push(table);
            }
        } else {
            cells_again.push((id, table));
        }
    }
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    for table in tables.iter().copied() {
        // The table and its own row groups, rows and cells (not those of
        // tables inside it), unless hidden.
        let mut stack = vec![table];
        while let Some(id) = stack.pop() {
            let Some(t) = tag(doc, id) else { continue };
            let own = id == table
                || matches!(t.as_str(), "thead" | "tbody" | "tfoot" | "tr" | "td" | "th");
            if !own || display(doc, id) == Some(Display::None) {
                continue;
            }
            let style = doc
                .get_node(id)
                .and_then(|n| n.element_data())
                .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                .unwrap_or("")
                .trim()
                .trim_end_matches(';')
                .to_owned();
            // In a table a row's or cell's height is only its least
            // height; a block would keep it and let what is taller spill
            // over what follows (mobile rules like `tr { height: 14px }`).
            let least = (id != table)
                .then(|| doc.get_node(id)?.primary_styles())
                .flatten()
                .and_then(|s| match s.get_position().height.clone() {
                    style::values::computed::Size::LengthPercentage(lp) => {
                        lp.0.to_length().map(|l| l.px())
                    }
                    _ => None,
                })
                .map(|px| format!(";height:auto !important;min-height:{px}px !important"))
                .unwrap_or_default();
            targets.push((id, format!("{style};display:block !important{least}")));
            if !matches!(t.as_str(), "td" | "th")
                && let Some(n) = doc.get_node(id)
            {
                stack.extend(n.children.iter().copied());
            }
        }
    }
    // Cells of a stacked table are blocks like the rest of it.
    for (id, table) in cells_again {
        if tables.contains(&table) {
            continue;
        }
        let style = doc
            .get_node(id)
            .and_then(|n| n.element_data())
            .and_then(|el| el.attr(blitz_dom::local_name!("style")))
            .unwrap_or("")
            .trim()
            .trim_end_matches(';')
            .to_owned();
        targets.push((id, format!("{style};display:table-cell !important")));
    }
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
    tracing::debug!(count = targets.len(), "stacked tables with block cells");
    targets.len()
}

/// Blitz keeps the table data (column grid, collapsed borders) of an
/// element laid out as a table once, even after it becomes a block, and
/// paints its collapsed borders from it: with `border-collapse: collapse`,
/// every row of a stacked table got the first cell's lines. Elements that
/// are no longer table roots lose that data. Returns how many did.
pub(crate) fn forget_former_tables(doc: &mut BaseDocument) -> usize {
    use blitz_dom::node::SpecialElementData;
    let stale: Vec<blitz_traits::node_id::NodeId> = doc
        .tree()
        .iter()
        .filter(|(_, node)| {
            !node.flags.is_table_root()
                && node
                    .element_data()
                    .is_some_and(|el| matches!(el.special_data, SpecialElementData::TableRoot(_)))
        })
        .map(|(id, _)| id)
        .collect();
    for &id in &stale {
        if let Some(el) = doc.get_node_mut(id).and_then(|n| n.element_data_mut()) {
            el.special_data = SpecialElementData::None;
        }
    }
    stale.len()
}

/// A table's own cells (not those of tables inside it), each with its
/// row, and how far they reach past the table's box: Blitz lets columns
/// that need more room run past it without counting them in its scroll
/// width.
pub(crate) fn table_cells(
    doc: &BaseDocument,
    table: blitz_traits::node_id::NodeId,
) -> (
    Vec<(blitz_traits::node_id::NodeId, blitz_traits::node_id::NodeId)>,
    f32,
) {
    use blitz_traits::node_id::NodeId;
    let Some(node) = doc.get_node(table) else {
        return (Vec::new(), 0.0);
    };
    let tag = |id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    let mut cells = Vec::new();
    let mut right = f32::MIN;
    let mut stack: Vec<(NodeId, Option<NodeId>)> =
        node.children.iter().map(|&c| (c, None)).collect();
    while let Some((id, row)) = stack.pop() {
        match tag(id).as_deref() {
            Some("table") | None => {}
            Some("td" | "th") => {
                if let Some(n) = doc.get_node(id) {
                    right =
                        right.max(n.absolute_position(0.0, 0.0).x + n.final_layout().size.width);
                }
                if let Some(row) = row {
                    cells.push((row, id));
                }
            }
            Some(t) => {
                let row = if t == "tr" { Some(id) } else { row };
                if let Some(n) = doc.get_node(id) {
                    stack.extend(n.children.iter().map(|&c| (c, row)));
                }
            }
        }
    }
    let edge = node.absolute_position(0.0, 0.0).x + node.final_layout().size.width;
    let over = if cells.is_empty() { 0.0 } else { right - edge };
    (cells, over)
}

/// Tables still wider than their box once asked column widths gave way:
/// their content needs more room than there is (seven columns of words
/// that cannot break). A browser would let them run past their card or
/// scroll them; here the cells' side padding shrinks, all by the same
/// share and not below [`MIN_CELL_PADDING`], just enough to fit. Tables
/// that would not fit even then are left as they are (they scroll
/// sideways): cramped and still too wide is the worst of both. Returns how
/// many cells changed.
pub(crate) fn squeeze_cell_padding(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use blitz_traits::node_id::NodeId;
    let tables: Vec<NodeId> = doc
        .tree()
        .iter()
        .filter(|(_, n)| {
            n.element_data()
                .is_some_and(|el| AsRef::<str>::as_ref(&el.name.local) == "table")
                && !n.primary_styles().is_some_and(|s| {
                    s.clone_table_layout() == style::computed_values::table_layout::T::Fixed
                })
        })
        .map(|(id, _)| id)
        .collect();
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    for table in tables {
        let (cells, over) = table_cells(doc, table);
        if over <= 1.0 {
            continue;
        }
        let padding = |id: NodeId| {
            doc.get_node(id).map_or((0.0, 0.0), |n| {
                let p = n.final_layout().padding;
                (p.left, p.right)
            })
        };
        // The row with the most padding that can give way sets the share.
        let spare = |row: NodeId| -> f32 {
            cells
                .iter()
                .filter(|c| c.0 == row)
                .map(|&(_, id)| {
                    let (l, r) = padding(id);
                    (l - MIN_CELL_PADDING).max(0.0) + (r - MIN_CELL_PADDING).max(0.0)
                })
                .sum()
        };
        let most = cells
            .iter()
            .map(|&(row, _)| spare(row))
            .fold(0.0f32, f32::max);
        if most < over + 1.0 {
            continue;
        }
        let keep = ((most - over - 1.0) / most).clamp(0.0, 1.0);
        for &(_, id) in &cells {
            let (l, r) = padding(id);
            let shrink = |p: f32| {
                if p <= MIN_CELL_PADDING {
                    p
                } else {
                    (MIN_CELL_PADDING + (p - MIN_CELL_PADDING) * keep).floor()
                }
            };
            let (nl, nr) = (shrink(l), shrink(r));
            if nl >= l - 0.5 && nr >= r - 0.5 {
                continue;
            }
            let style = doc
                .get_node(id)
                .and_then(|n| n.element_data())
                .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                .unwrap_or("")
                .trim()
                .trim_end_matches(';')
                .to_owned();
            targets.push((
                id,
                format!("{style};padding-left:{nl}px !important;padding-right:{nr}px !important"),
            ));
        }
    }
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
    tracing::debug!(
        count = targets.len(),
        "squeezed padding of overflowing tables"
    );
    targets.len()
}

/// Tables wider than the box holding them, where cells ask for fixed
/// widths (`<th style="width:80px">`). A browser keeps those widths and
/// scrolls the table inside its `overflow-x: auto` wrapper, or lets it run
/// past its card; a painted page can do neither well, so the widest of
/// those widths shrink, down to a common width, until the table fits. Tables
/// that set their own fixed width, or `table-layout: fixed`, are left
/// alone. Returns how many cells changed.
pub(crate) fn relax_overflowing_columns(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use blitz_traits::node_id::NodeId;
    let tag = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    // The width an element asks for in its style or `width` attribute.
    let asked_width = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        let style = el.attr(blitz_dom::local_name!("style")).unwrap_or("");
        style
            .split(';')
            .filter_map(|decl| {
                let (prop, value) = decl.split_once(':')?;
                prop.trim().eq_ignore_ascii_case("width").then(|| {
                    value
                        .trim()
                        .trim_end_matches("!important")
                        .trim()
                        .to_owned()
                })
            })
            .next_back()
            .or_else(|| {
                el.attr(blitz_dom::local_name!("width"))
                    .map(|v| v.trim().to_owned())
            })
    };
    let is_fixed = |v: &str| {
        let v = v.to_ascii_lowercase();
        let number = v.strip_suffix("px").unwrap_or(&v).trim();
        number.parse::<f32>().is_ok_and(|n| n > 0.0)
    };

    let tables: Vec<NodeId> = doc
        .tree()
        .iter()
        .filter(|(id, _)| tag(doc, *id).as_deref() == Some("table"))
        .map(|(id, _)| id)
        .collect();
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    for table in tables {
        let Some(node) = doc.get_node(table) else {
            continue;
        };
        if asked_width(doc, table).is_some_and(|w| is_fixed(&w))
            || node.primary_styles().is_some_and(|s| {
                s.clone_table_layout() == style::computed_values::table_layout::T::Fixed
            })
        {
            continue;
        }
        // This table's own cells that ask for a fixed width, by row.
        let (own, over) = table_cells(doc, table);
        let cells: Vec<(NodeId, NodeId, f32)> = own
            .into_iter()
            .filter_map(|(row, id)| {
                let w = asked_width(doc, id).filter(|w| is_fixed(w))?;
                let w = w.to_ascii_lowercase();
                let px = w
                    .strip_suffix("px")
                    .unwrap_or(&w)
                    .trim()
                    .parse::<f32>()
                    .ok()?;
                Some((row, id, px))
            })
            .collect();
        // The row asking for the most sets the columns. The widest asks
        // give way first, down to a common width, until the overflow is
        // gone: narrow columns (a count, a date) keep theirs.
        let mut widths: Vec<f32> = Vec::new();
        for &(row, ..) in &cells {
            let w: Vec<f32> = cells.iter().filter(|c| c.0 == row).map(|c| c.2).collect();
            if w.iter().sum::<f32>() > widths.iter().sum::<f32>() {
                widths = w;
            }
        }
        if widths.is_empty() || over <= 1.0 {
            continue;
        }
        let cut = |level: f32| widths.iter().map(|w| (w - level).max(0.0)).sum::<f32>();
        let (mut low, mut high) = (0.0f32, widths.iter().copied().fold(0.0, f32::max));
        for _ in 0..24 {
            let mid = (low + high) / 2.0;
            if cut(mid) > over + 1.0 {
                low = mid;
            } else {
                high = mid;
            }
        }
        let level = low.floor();
        for (_, id, px) in cells {
            if px <= level {
                continue;
            }
            let style = doc
                .get_node(id)
                .and_then(|n| n.element_data())
                .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                .unwrap_or("")
                .trim()
                .trim_end_matches(';')
                .to_owned();
            let css = if level >= 1.0 {
                format!("{style};width:{level}px !important")
            } else {
                format!("{style};width:auto !important")
            };
            targets.push((id, css));
        }
    }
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
    tracing::debug!(
        count = targets.len(),
        "relaxed column widths of overflowing tables"
    );
    targets.len()
}

/// Browsers treat a table cell's percentage width as including its padding
/// (`width: 25%` columns add up to the table width); Blitz adds the padding
/// on top, so a row of percentage columns overflows its table. Such cells
/// get `box-sizing: border-box`. Returns how many changed.
pub(crate) fn percent_cells_border_box(doc: &mut BaseDocument) -> usize {
    let is_percent = |v: &str| {
        let v = v.trim().trim_end_matches("!important").trim();
        v.ends_with('%') && v[..v.len() - 1].trim().parse::<f32>().is_ok()
    };
    let targets: Vec<(blitz_traits::node_id::NodeId, String)> = doc
        .tree()
        .iter()
        .filter_map(|(id, node)| {
            let el = node.element_data()?;
            let tag: &str = el.name.local.as_ref();
            if tag != "td" && tag != "th" {
                return None;
            }
            let style = el.attr(blitz_dom::local_name!("style")).unwrap_or("");
            let width_in_style = style.split(';').find_map(|decl| {
                let (prop, value) = decl.split_once(':')?;
                (prop.trim().eq_ignore_ascii_case("width")).then_some(value)
            });
            let percent = match width_in_style {
                Some(value) => is_percent(value),
                None => el
                    .attr(blitz_dom::local_name!("width"))
                    .is_some_and(is_percent),
            };
            percent.then(|| {
                let style = style.trim().trim_end_matches(';');
                (id, format!("{style};box-sizing:border-box"))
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

/// A zero-width space: a place a line may break, drawing nothing.
pub(crate) const BREAK: char = '\u{200B}';

/// `text` with places to break after the `_`, `.` and `/` of its words
/// of at least `min` characters (`release_functional_gke`, a path, a
/// dotted name), as a browser lets URLs and code wrap; `None` when none
/// were added. Not inside numbers, and after a run (`__`) only once.
pub(crate) fn with_break_points(text: &str, min: usize) -> Option<String> {
    let mut out = String::with_capacity(text.len() + 16);
    let mut changed = false;
    for word in text.split_inclusive(char::is_whitespace) {
        if word.trim_end().chars().count() < min {
            out.push_str(word);
            continue;
        }
        let chars: Vec<char> = word.chars().collect();
        for (j, &c) in chars.iter().enumerate() {
            out.push(c);
            let next = chars.get(j + 1).copied();
            let Some(next) = next.filter(|n| !n.is_whitespace() && *n != BREAK) else {
                continue;
            };
            // Not inside a number (`6.6155E9`, `19.548`).
            let in_number =
                c == '.' && next.is_ascii_digit() && j > 0 && chars[j - 1].is_ascii_digit();
            if matches!(c, '_' | '/' | '.') && next != c && !in_number {
                out.push(BREAK);
                changed = true;
            }
        }
    }
    changed.then_some(out)
}

/// The text nodes under `id` that are shown (not those of `<style>` or
/// `<script>`).
fn shown_text_nodes(
    doc: &BaseDocument,
    id: blitz_traits::node_id::NodeId,
) -> Vec<blitz_traits::node_id::NodeId> {
    let mut found = Vec::new();
    let mut stack = vec![id];
    while let Some(id) = stack.pop() {
        let Some(node) = doc.get_node(id) else {
            continue;
        };
        if node.text_data().is_some() {
            found.push(id);
        } else if !node.element_data().is_some_and(|el| {
            matches!(
                AsRef::<str>::as_ref(&el.name.local),
                "style" | "script" | "title"
            )
        }) {
            stack.extend(node.children.iter().copied());
        }
    }
    found
}

/// Gives the text nodes under `id` places to break in their words of at
/// least `min` characters. Returns how many changed.
fn add_break_points(
    doc: &mut BaseDocument,
    id: blitz_traits::node_id::NodeId,
    min: usize,
) -> usize {
    let changes: Vec<_> = shown_text_nodes(doc, id)
        .into_iter()
        .filter_map(|t| {
            let text = &doc.get_node(t)?.text_data()?.content;
            Some((t, with_break_points(text, min)?))
        })
        .collect();
    let mut mutator = doc.mutate();
    for (t, text) in &changes {
        mutator.set_node_text(*t, text);
    }
    drop(mutator);
    changes.len()
}

/// Whether a node holds a table, at any depth.
fn holds_table(doc: &BaseDocument, id: blitz_traits::node_id::NodeId) -> bool {
    doc.get_node(id).is_some_and(|n| {
        n.children.iter().any(|&c| {
            doc.get_node(c)
                .and_then(|n| n.element_data())
                .is_some_and(|el| AsRef::<str>::as_ref(&el.name.local) == "table")
                || holds_table(doc, c)
        })
    })
}

/// Table cells holding a very long word (a path, a hash). Its `_`, `.` and
/// `/` become places to break; if a piece is still too long, the cell lets
/// words break anywhere. In a browser such a table would scroll sideways
/// inside its box; a painted page cannot scroll there, so the word wraps
/// instead. Only those cells: letting every cell break anywhere makes
/// Blitz squeeze some columns down to a letter. Returns how many cells
/// changed.
pub(crate) fn break_long_words_in_cells(doc: &mut BaseDocument) -> usize {
    use blitz_traits::node_id::NodeId;
    let too_long = |text: &str| {
        text.split(|c: char| c.is_whitespace() || c == '-' || c == BREAK)
            .any(|word| word.chars().count() > LONG_WORD)
    };
    // Innermost cells only: the style is inherited, and a layout cell
    // holding a whole nested table would pass it on to it.
    let cells: Vec<NodeId> = doc
        .tree()
        .iter()
        .filter(|(id, node)| {
            node.element_data()
                .is_some_and(|el| matches!(AsRef::<str>::as_ref(&el.name.local), "td" | "th"))
                && !holds_table(doc, *id)
                && too_long(&node.text_content())
        })
        .map(|(id, _)| id)
        .collect();
    let mut changed = 0;
    for id in cells {
        add_break_points(doc, id, LONG_WORD + 1);
        changed += 1;
        let Some(node) = doc.get_node(id) else {
            continue;
        };
        if !too_long(&node.text_content()) {
            continue;
        }
        let style = node
            .element_data()
            .and_then(|el| el.attr(blitz_dom::local_name!("style")))
            .unwrap_or("")
            .trim()
            .trim_end_matches(';')
            .to_owned();
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        doc.mutate()
            .set_attribute(id, name, &format!("{style};overflow-wrap:anywhere"));
    }
    changed
}

/// The shortest word given places to break in a table that still does not
/// fit (see [`break_identifiers_in_overflowing_tables`]).
const IDENTIFIER: usize = 12;

/// Tables still wider than their box once columns and padding gave way:
/// the `_`, `.` and `/` of their cells' longer words (identifiers, paths,
/// dotted names) become places to break, so those wrap there rather than
/// run past the card, and cells with a word that still cannot break (a
/// commit hash) let it break anywhere. Returns how many text nodes and
/// cells changed.
pub(crate) fn break_identifiers_in_overflowing_tables(doc: &mut BaseDocument) -> usize {
    use blitz_traits::node_id::NodeId;
    let tables: Vec<NodeId> = doc
        .tree()
        .iter()
        .filter(|(_, node)| {
            node.element_data()
                .is_some_and(|el| AsRef::<str>::as_ref(&el.name.local) == "table")
        })
        .map(|(id, _)| id)
        .collect();
    let mut cells: Vec<NodeId> = Vec::new();
    for table in tables {
        let (own, over) = table_cells(doc, table);
        if over > 1.0 {
            cells.extend(
                own.into_iter()
                    .map(|(_, cell)| cell)
                    .filter(|&cell| !holds_table(doc, cell)),
            );
        }
    }
    let mut changed = 0;
    for cell in cells {
        changed += add_break_points(doc, cell, IDENTIFIER);
        // What still cannot break (a commit hash) may break anywhere.
        let Some(node) = doc.get_node(cell) else {
            continue;
        };
        let unbroken = node
            .text_content()
            .split(|c: char| c.is_whitespace() || c == '-' || c == BREAK)
            .any(|piece| piece.chars().count() >= 2 * IDENTIFIER);
        if !unbroken {
            continue;
        }
        let style = node
            .element_data()
            .and_then(|el| el.attr(blitz_dom::local_name!("style")))
            .unwrap_or("")
            .trim()
            .trim_end_matches(';')
            .to_owned();
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        doc.mutate()
            .set_attribute(cell, name, &format!("{style};overflow-wrap:anywhere"));
        changed += 1;
    }
    if changed > 0 {
        tracing::debug!(count = changed, "let words in overflowing tables break");
    }
    changed
}

/// Table cells whose content overflows them, e.g. `white-space: nowrap`
/// text in a column given `width: 250px`. Browsers widen such columns to
/// fit (a column is never narrower than its content); Blitz keeps the
/// width set on the first row as a fixed track, so the text runs under the
/// next cell. The first-row cell that sets the column gets `width: auto`,
/// which lets the column grow to its content. Returns how many changed.
pub(crate) fn widen_squeezed_columns(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use blitz_traits::node_id::NodeId;
    let tag = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    let is_cell = |t: &Option<String>| matches!(t.as_deref(), Some("td" | "th"));
    // (table, left edge) of each cell whose content does not fit.
    let mut squeezed: Vec<(NodeId, f32)> = Vec::new();
    for (id, node) in doc.tree().iter() {
        if !is_cell(&tag(doc, id)) || node.final_layout().scroll_width() <= 1.0 {
            continue;
        }
        let mut parent = node.parent;
        while let Some(p) = parent {
            if tag(doc, p).as_deref() == Some("table") {
                squeezed.push((p, node.absolute_position(0.0, 0.0).x));
                break;
            }
            parent = doc.get_node(p).and_then(|n| n.parent);
        }
    }
    if squeezed.is_empty() {
        return 0;
    }
    squeezed.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
    squeezed.dedup_by(|a, b| a.0 == b.0 && (a.1 - b.1).abs() < 1.0);

    // The first row of each table (inside thead/tbody, or directly).
    fn first_row(
        doc: &BaseDocument,
        id: NodeId,
        tag: &dyn Fn(&BaseDocument, NodeId) -> Option<String>,
    ) -> Option<NodeId> {
        for &child in &doc.get_node(id)?.children {
            match tag(doc, child).as_deref() {
                Some("tr") => return Some(child),
                Some("thead" | "tbody" | "tfoot") => {
                    if let Some(row) = first_row(doc, child, tag) {
                        return Some(row);
                    }
                }
                _ => {}
            }
        }
        None
    }
    let mut targets: Vec<(NodeId, String)> = Vec::new();
    let tables: Vec<NodeId> = {
        let mut t: Vec<NodeId> = squeezed.iter().map(|s| s.0).collect();
        t.dedup();
        t
    };
    for table in tables {
        // `table-layout: fixed` keeps its column widths in browsers too.
        let fixed = doc
            .get_node(table)
            .and_then(|n| n.primary_styles())
            .is_some_and(|s| {
                s.clone_table_layout() == style::computed_values::table_layout::T::Fixed
            });
        if fixed {
            continue;
        }
        let Some(row) = first_row(doc, table, &tag) else {
            continue;
        };
        let Some(row_node) = doc.get_node(row) else {
            continue;
        };
        for &cell in &row_node.children {
            if !is_cell(&tag(doc, cell)) {
                continue;
            }
            let Some(node) = doc.get_node(cell) else {
                continue;
            };
            let left = node.absolute_position(0.0, 0.0).x;
            if squeezed
                .iter()
                .any(|&(t, x)| t == table && (x - left).abs() < 1.0)
            {
                let style = node
                    .element_data()
                    .and_then(|el| el.attr(blitz_dom::local_name!("style")))
                    .unwrap_or("")
                    .trim()
                    .trim_end_matches(';')
                    .to_owned();
                targets.push((cell, format!("{style};width:auto !important")));
            }
        }
    }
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
    tracing::debug!(count = targets.len(), "widened squeezed table columns");
    if std::env::var_os("MAIL_RENDER_DEBUG_WIDTH").is_some() {
        eprintln!("squeezed {squeezed:?} widened {}", targets.len());
    }
    targets.len()
}

/// Blitz draws `border-collapse: collapse` as a uniform grid using the
/// first cell's border, so tables with lines only under rows (or on the
/// rows themselves) lose them. Such tables are drawn with separate borders
/// and no spacing instead, which Blitz paints per cell; row borders move
/// onto the row's cells. Uniform grids are left alone. Returns how many
/// tables changed.
pub(crate) fn separate_collapsed_borders(doc: &mut BaseDocument) -> usize {
    use blitz_dom::CopyStyleGetters;
    use blitz_traits::node_id::NodeId;
    use style::computed_values::border_collapse::T as Collapse;
    use style::values::specified::BorderStyle;
    type Au = style::values::computed::Au;

    let tag = |doc: &BaseDocument, id: NodeId| -> Option<String> {
        let el = doc.get_node(id)?.element_data()?;
        Some(AsRef::<str>::as_ref(&el.name.local).to_owned())
    };
    // Widths (px) of the top, right, bottom and left borders, and the
    // bottom border as CSS, of an element.
    let sides = |doc: &BaseDocument, id: NodeId| -> Option<([f32; 4], String, String)> {
        let styles = doc.get_node(id)?.primary_styles()?;
        let b = styles.get_border();
        let width = |w: Au, s: BorderStyle| {
            if matches!(s, BorderStyle::None | BorderStyle::Hidden) {
                0.0
            } else {
                w.to_f32_px()
            }
        };
        let css = |w: Au, s: BorderStyle, c: &style::values::computed::Color| {
            let c = styles.resolve_color(c);
            let srgb = c.to_color_space(style::color::ColorSpace::Srgb);
            let [r, g, bl, a] = *srgb.raw_components();
            format!(
                "{}px {} rgba({},{},{},{})",
                w.to_f32_px(),
                match s {
                    BorderStyle::Dashed => "dashed",
                    BorderStyle::Dotted => "dotted",
                    BorderStyle::Double => "double",
                    _ => "solid",
                },
                (r * 255.0).round(),
                (g * 255.0).round(),
                (bl * 255.0).round(),
                a
            )
        };
        Some((
            [
                width(b.border_top_width.0, b.border_top_style),
                width(b.border_right_width.0, b.border_right_style),
                width(b.border_bottom_width.0, b.border_bottom_style),
                width(b.border_left_width.0, b.border_left_style),
            ],
            css(
                b.border_top_width.0,
                b.border_top_style,
                &b.border_top_color,
            ),
            css(
                b.border_bottom_width.0,
                b.border_bottom_style,
                &b.border_bottom_color,
            ),
        ))
    };
    let collapsed_tables: Vec<NodeId> = doc
        .tree()
        .iter()
        .filter(|(id, node)| {
            tag(doc, *id).as_deref() == Some("table")
                && node
                    .primary_styles()
                    .is_some_and(|s| s.clone_border_collapse() == Collapse::Collapse)
        })
        .map(|(id, _)| id)
        .collect();

    let mut changes: Vec<(NodeId, String)> = Vec::new();
    let mut tables = 0;
    for table in collapsed_tables {
        // This table's rows and cells (not those of tables inside it).
        let mut rows: Vec<NodeId> = Vec::new();
        let mut stack: Vec<NodeId> = doc
            .get_node(table)
            .map(|n| n.children.iter().copied().collect())
            .unwrap_or_default();
        while let Some(id) = stack.pop() {
            match tag(doc, id).as_deref() {
                Some("tr") => rows.push(id),
                Some("thead" | "tbody" | "tfoot") => {
                    if let Some(n) = doc.get_node(id) {
                        stack.extend(n.children.iter().copied());
                    }
                }
                _ => {}
            }
        }
        let cells = |row: NodeId| -> Vec<NodeId> {
            doc.get_node(row)
                .map(|n| {
                    n.children
                        .iter()
                        .copied()
                        .filter(|&c| matches!(tag(doc, c).as_deref(), Some("td" | "th")))
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut first: Option<[f32; 4]> = None;
        let mut uniform = true;
        let mut row_lines: Vec<(NodeId, [f32; 4], String, String)> = Vec::new();
        for &row in &rows {
            if let Some((w, top, bottom)) = sides(doc, row)
                && w.iter().any(|&x| x > 0.0)
            {
                uniform = false;
                row_lines.push((row, w, top, bottom));
            }
            for cell in cells(row) {
                let Some((w, ..)) = sides(doc, cell) else {
                    continue;
                };
                let all_same = w.iter().all(|&x| (x - w[0]).abs() < 0.01);
                if !all_same || first.is_some_and(|f| (f[0] - w[0]).abs() > 0.01) {
                    uniform = false;
                }
                first.get_or_insert(w);
            }
        }
        if uniform {
            continue;
        }
        tables += 1;
        changes.push((
            table,
            "border-collapse:separate !important;border-spacing:0 !important".into(),
        ));
        for (row, w, top, bottom) in row_lines {
            for cell in cells(row) {
                let mut css = String::new();
                if w[0] > 0.0 {
                    css.push_str(&format!("border-top:{top} !important;"));
                }
                if w[2] > 0.0 {
                    css.push_str(&format!("border-bottom:{bottom} !important;"));
                }
                if !css.is_empty() {
                    changes.push((cell, css));
                }
            }
        }
    }
    for (id, css) in changes {
        let current = doc
            .get_node(id)
            .and_then(|n| n.element_data())
            .and_then(|el| el.attr(blitz_dom::local_name!("style")))
            .unwrap_or("")
            .trim()
            .trim_end_matches(';')
            .to_owned();
        let name = blitz_dom::QualName::new(
            None,
            blitz_dom::Namespace::from(""),
            blitz_dom::local_name!("style"),
        );
        doc.mutate()
            .set_attribute(id, name, &format!("{current};{css}"));
    }
    tables
}
