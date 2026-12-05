// SPDX-License-Identifier: GPL-3.0-only

//! Dark mode: darkening the painted page around its pictures.

use super::*;

/// Rectangles (x0, y0, x1, y1, in painted pixels) of images and other
/// pictures, which dark mode leaves untouched.
pub(crate) fn picture_rects(doc: &BaseDocument, scale: f32) -> Vec<(u32, u32, u32, u32)> {
    doc.tree()
        .iter()
        .filter_map(|(_, node)| {
            let el = node.element_data()?;
            let tag: &str = el.name.local.as_ref();
            if !matches!(tag, "img" | "svg" | "video" | "canvas" | "picture") {
                return None;
            }
            // An image not loaded (remote images are blocked) shows only
            // the white page under it, which must darken with the rest.
            if tag == "img"
                && !el
                    .image_data()
                    .is_some_and(|d| !matches!(d, blitz_dom::node::ImageData::None))
            {
                return None;
            }
            let pos = node.absolute_position(0.0, 0.0);
            let size = node.final_layout().size;
            if size.width < 1.0 || size.height < 1.0 {
                return None;
            }
            let px = |v: f32| (v.max(0.0) * scale).round() as u32;
            Some((
                px(pos.x),
                px(pos.y),
                px(pos.x + size.width),
                px(pos.y + size.height),
            ))
        })
        .collect()
}

/// Inverts lightness while keeping hue and saturation, then maps it into a
/// dark range: white paper becomes a dark grey, dark text light grey, and
/// coloured links and buttons stay recognisable. `top` is the tile's first
/// row in the page; pixels inside `skip` rectangles are left alone.
pub(crate) fn darken(
    pixels: &mut [u8],
    width: u32,
    top: u32,
    height: u32,
    skip: &[(u32, u32, u32, u32)],
) {
    // Lightness inversion in HSL: c' = c + 255 - max - min.
    // Then compress into [FLOOR, FLOOR + RANGE] so the page is not pure black.
    const FLOOR: i32 = 30;
    const RANGE_NUM: i32 = 200;
    let row_skips: Vec<&(u32, u32, u32, u32)> = skip
        .iter()
        .filter(|r| r.3 > top && r.1 < top + height)
        .collect();
    for row in 0..height {
        let y = top + row;
        let spans: Vec<(u32, u32)> = row_skips
            .iter()
            .filter(|r| r.1 <= y && y < r.3)
            .map(|r| (r.0, r.2))
            .collect();
        let line = &mut pixels[(row * width * 4) as usize..((row + 1) * width * 4) as usize];
        for (x, px) in line.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let x = x as u32;
            if spans.iter().any(|&(a, b)| a <= x && x < b) {
                continue;
            }
            let (r, g, b) = (i32::from(px[0]), i32::from(px[1]), i32::from(px[2]));
            let shift = 255 - r.max(g).max(b) - r.min(g).min(b);
            for (c, v) in px[..3].iter_mut().zip([r, g, b]) {
                let inverted = v + shift;
                *c = (FLOOR + inverted * RANGE_NUM / 255).clamp(0, 255) as u8;
            }
        }
    }
}
