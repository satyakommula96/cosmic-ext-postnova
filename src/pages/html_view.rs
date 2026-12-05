// SPDX-License-Identifier: GPL-3.0-only

//! Shows an email rendered by `mail-render` as a "sheet of paper", with a
//! banner for blocked remote images and a switch to the simple view.

use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, icon};
use mail_core::models::MessageId;

use crate::app::Message;
use crate::fl;

pub enum PageState {
    Rendering(mail_render::Options),
    Ready(ReadyPage),
    Failed(String),
}

pub struct ReadyPage {
    pub options: mail_render::Options,
    /// Layout width in CSS pixels, for finding links under the pointer.
    pub css_width: f32,
    /// The render this page came from, for painting its remaining strips.
    pub generation: u64,
    /// Logical (CSS) size of the whole page.
    pub width: f32,
    pub height: f32,
    /// Painted strips from the top.
    pub tiles: Vec<Tile>,
    /// Logical width of strips without wide content (the pane's width when
    /// rendered).
    pub narrow_width: f32,
    /// Strips below `tiles` are still to be painted.
    pub more: bool,
    /// A request for more strips is on its way.
    pub painting: bool,
    pub blocked: usize,
    pub truncated: bool,
    /// Scale the strips were painted at.
    scale: f32,
}

/// Images at or over this size reach the GPU in the background, and are
/// not drawn until then (iced's `MAX_SYNC_SIZE` is 2 MiB): a strip shown
/// as one image would vanish for a frame each time the selection repaints
/// it. Strips are shown in pieces below it instead.
const PIECE_BYTES: usize = 3 * 512 * 1024;

/// Rows of a painted strip shown as one image.
pub struct Piece {
    pub handle: widget::image::Handle,
    /// First row in the strip, and how many (physical pixels).
    pub top: u32,
    pub rows: u32,
}

/// A painted strip, in logical pixels.
pub struct Tile {
    pub pieces: Vec<Piece>,
    /// Physical width of the strip's pixels.
    pub pixel_width: u32,
    pub width: f32,
    pub height: f32,
    /// Holds content wider than the pane: it scrolls sideways on its own.
    pub wide: bool,
}

impl ReadyPage {
    pub fn new(page: mail_render::Page) -> Self {
        // Shown at the screen's scale, one painted pixel per screen pixel: a
        // very tall page painted at a lower scale (to save memory) shows a
        // little smaller but sharp, rather than stretched and blurred.
        let scale = page.options.scale.max(0.5);
        let mut ready = Self {
            css_width: page.width as f32 / page.scale.max(0.5),
            options: page.options,
            generation: page.generation,
            width: page.width as f32 / scale,
            height: page.height as f32 / scale,
            tiles: Vec::with_capacity(page.tiles.len()),
            narrow_width: page
                .tiles
                .iter()
                .find(|t| !t.wide)
                .map_or(page.width, |t| t.width) as f32
                / scale,
            more: page.more,
            painting: false,
            blocked: page.blocked,
            truncated: page.truncated,
            scale,
        };
        ready.push_tiles(page.tiles);
        ready
    }

    pub fn add_strips(&mut self, strips: mail_render::Strips) {
        self.push_tiles(strips.tiles);
        self.more = strips.more;
    }

    fn push_tiles(&mut self, tiles: Vec<mail_render::Strip>) {
        for strip in tiles {
            // The renderer keeps no copy, so the pixels move without one.
            let pixels = std::sync::Arc::try_unwrap(strip.pixels).unwrap_or_else(|p| (*p).clone());
            self.tiles.push(Tile {
                pieces: pieces(strip.width, strip.height, pixels),
                pixel_width: strip.width,
                width: strip.width as f32 / self.scale,
                height: strip.height as f32 / self.scale,
                wide: strip.wide,
            });
            if !strip.wide {
                self.narrow_width = strip.width as f32 / self.scale;
            }
        }
    }

    /// Puts repainted rows (the text selection changed) into the strips.
    /// Only the pieces those rows touch become new images.
    pub fn apply_patches(&mut self, patches: Vec<mail_render::Patch>) {
        for patch in patches {
            let Some(tile) = self.tiles.get_mut(patch.strip) else {
                continue;
            };
            let width = tile.pixel_width;
            let row_bytes = width as usize * 4;
            let height: u32 = tile.pieces.iter().map(|p| p.rows).sum();
            if width != patch.width
                || patch.top + patch.height > height
                || patch.pixels.len() != patch.height as usize * row_bytes
            {
                continue;
            }
            let (start, end) = (patch.top, patch.top + patch.height);
            for piece in &mut tile.pieces {
                let (top, bottom) = (piece.top, piece.top + piece.rows);
                if bottom <= start || top >= end {
                    continue;
                }
                let widget::image::Handle::Rgba { pixels, .. } = &piece.handle else {
                    continue;
                };
                let mut copy = pixels.to_vec();
                let (from, to) = (start.max(top), end.min(bottom));
                let dst = (from - top) as usize * row_bytes;
                let src = (from - start) as usize * row_bytes;
                let len = (to - from) as usize * row_bytes;
                copy[dst..dst + len].copy_from_slice(&patch.pixels[src..src + len]);
                piece.handle = widget::image::Handle::from_rgba(width, piece.rows, copy);
            }
        }
    }

    /// Logical height not painted yet.
    fn unpainted(&self) -> f32 {
        let painted: f32 = self.tiles.iter().map(|t| t.height).sum();
        (self.height - painted).max(0.0)
    }
}

/// A strip's pixels (`width` × `height` RGBA) as images small enough to
/// reach the GPU at once.
fn pieces(width: u32, height: u32, pixels: Vec<u8>) -> Vec<Piece> {
    let row_bytes = (width as usize * 4).max(1);
    let rows_per_piece = (PIECE_BYTES / row_bytes).max(1) as u32;
    if height <= rows_per_piece {
        return vec![Piece {
            handle: widget::image::Handle::from_rgba(width, height, pixels),
            top: 0,
            rows: height,
        }];
    }
    let mut out = Vec::with_capacity(height.div_ceil(rows_per_piece) as usize);
    let mut top = 0;
    while top < height {
        let rows = rows_per_piece.min(height - top);
        let start = top as usize * row_bytes;
        let bytes = pixels[start..start + rows as usize * row_bytes].to_vec();
        out.push(Piece {
            handle: widget::image::Handle::from_rgba(width, rows, bytes),
            top,
            rows,
        });
        top += rows;
    }
    out
}

impl ReadyPage {
    /// Width the whole page (its widest strip) is shown at: its own width
    /// (100%, wide stretches scrolling sideways), or narrower when fitted
    /// to the pane.
    pub fn display_width(&self, available: f32, fit_width: bool) -> f32 {
        if fit_width {
            self.width.min(available.max(200.0))
        } else {
            self.width
        }
    }

    /// Width of the sheet in the reader: at 100% only wide stretches go
    /// past the pane's width, and they scroll inside it.
    fn sheet_width(&self, available: f32, fit_width: bool) -> f32 {
        if fit_width {
            self.display_width(available, true)
        } else {
            self.narrow_width
                .min(self.width)
                .max(self.width.min(available.max(200.0)))
        }
    }

    /// Wider than the pane, so fit/actual size matters.
    pub fn is_wide(&self, available: f32) -> bool {
        self.width > available.max(200.0) + 1.0
    }
}

/// How a rendered message is shown.
#[derive(Clone, Copy)]
pub struct Shown {
    /// Fitted to the pane width instead of at 100%.
    pub fit_width: bool,
    /// The pointer is on one of its links.
    pub on_link: bool,
}

pub fn view<'a>(
    id: MessageId,
    state: &'a PageState,
    remote_allowed: bool,
    available: f32,
    sender: &'a str,
    shown: Shown,
    extra_tools: Vec<Element<'a, Message>>,
) -> Element<'a, Message> {
    let Shown { fit_width, on_link } = shown;
    let spacing = cosmic::theme::spacing();
    match state {
        PageState::Rendering(_) => widget::text::body(fl!("rendering")).into(),
        PageState::Failed(e) => widget::warning(fl!("render-failed", error = e.as_str())).into(),
        PageState::Ready(page) => {
            let mut column = widget::column::with_capacity(4).spacing(spacing.space_xs);
            // Privacy banner: choices wrap onto new lines instead of squashing.
            if page.blocked > 0 && !remote_allowed {
                let sender = sender.trim().to_lowercase();
                let domain = sender
                    .rsplit_once('@')
                    .map(|(_, d)| d.to_owned())
                    .unwrap_or_default();
                let choice = |label: String, msg: Message| -> Element<'a, Message> {
                    widget::button::custom(
                        widget::text::body(label)
                            .wrapping(cosmic::iced::widget::text::Wrapping::None),
                    )
                    .class(cosmic::theme::Button::Text)
                    .padding([spacing.space_xxs, spacing.space_xs])
                    .on_press(msg)
                    .into()
                };
                let mut choices: Vec<Element<'a, Message>> = vec![
                    widget::button::standard(fl!("load-images"))
                        .on_press(Message::LoadImages(id))
                        .into(),
                ];
                if !sender.is_empty() {
                    choices.push(choice(
                        fl!("always-from", who = sender.clone()),
                        Message::TrustImages(sender.clone(), false),
                    ));
                }
                if !domain.is_empty() {
                    choices.push(choice(
                        fl!("always-from", who = format!("@{domain}")),
                        Message::TrustImages(domain, true),
                    ));
                }
                let banner = widget::column::with_capacity(2)
                    .spacing(spacing.space_xs)
                    .push(
                        widget::row::with_capacity(2)
                            .spacing(spacing.space_xs)
                            .align_y(Alignment::Center)
                            .push(icon::from_name("security-high-symbolic").size(16))
                            .push(widget::text::body(fl!(
                                "remote-blocked",
                                count = page.blocked
                            ))),
                    )
                    .push(
                        widget::flex_row(choices)
                            .row_spacing(spacing.space_xxs)
                            .column_spacing(spacing.space_xs),
                    );
                column = column.push(
                    widget::container(banner)
                        .padding(spacing.space_s)
                        .width(Length::Fill)
                        .class(cosmic::theme::Container::Secondary),
                );
            }
            let mut tools: Vec<Element<'a, Message>> = Vec::with_capacity(4);
            if page.is_wide(available) {
                tools.push(if fit_width {
                    tool(
                        "zoom-original-symbolic",
                        fl!("actual-size"),
                        Message::ToggleActualSize(id),
                    )
                } else {
                    tool(
                        "zoom-fit-best-symbolic",
                        fl!("fit-width"),
                        Message::ToggleActualSize(id),
                    )
                });
            }
            tools.push(tool(
                "text-x-generic-symbolic",
                fl!("simple-view"),
                Message::ToggleSimpleView(id),
            ));
            tools.extend(extra_tools);
            column = column.push(toolbar(tools));

            // 100%: the page as painted; stretches wider than the pane
            // (wide tables) scroll sideways on their own. Fitted: the whole
            // page is scaled down to the pane.
            let fitted = fit_width && page.is_wide(available);
            let factor = if fitted {
                page.display_width(available, true) / page.width
            } else {
                1.0
            };
            let sheet_width = page.sheet_width(available, fitted);
            // At 100%, pixels are drawn as painted: smoothing would blur the
            // whole page when the sheet sits at a fractional position.
            // Scaled down to fit (or painted below the screen's scale), it
            // is smoothed.
            let filter = if (factor - 1.0).abs() < 0.001 {
                cosmic::iced::widget::image::FilterMethod::Nearest
            } else {
                cosmic::iced::widget::image::FilterMethod::Linear
            };
            // Runs of strips that scroll together (or not at all). Each
            // reports the pointer from the page's top-left, scrolled
            // sideways or not, for finding links and selecting.
            let mut sheet = widget::column::with_capacity(page.tiles.len() + 1)
                .width(Length::Fixed(sheet_width));
            let mut top = 0.0;
            let mut tiles = page.tiles.iter().peekable();
            while let Some(first) = tiles.next() {
                let wide = first.wide && !fitted;
                let mut run = vec![first];
                while let Some(next) = tiles.next_if(|t| t.wide == first.wide) {
                    run.push(next);
                }
                let mut strips = widget::column::with_capacity(run.len());
                let mut height = 0.0;
                for tile in run {
                    for piece in &tile.pieces {
                        strips = strips.push(
                            widget::image(piece.handle.clone())
                                .width(Length::Fixed(tile.width * factor))
                                .height(Length::Fixed(piece.rows as f32 / page.scale * factor))
                                .content_fit(cosmic::iced::ContentFit::Fill)
                                .filter_method(filter),
                        );
                    }
                    height += tile.height * factor;
                }
                let offset = top;
                // Clicks are handled here, not around the whole sheet: a
                // mouse area takes every left press and release over it,
                // so an outer one would never see them.
                let tracked = cosmic::iced::widget::mouse_area(strips)
                    .on_move(move |p| {
                        Message::PageHover(id, cosmic::iced::Point::new(p.x, p.y + offset))
                    })
                    .on_press(Message::PageClick(id))
                    .on_release(Message::PageRelease(id))
                    .on_right_press(Message::PageRightClick(id));
                sheet = sheet.push(if wide {
                    Element::from(widget::scrollable::horizontal(tracked).width(Length::Fill))
                } else {
                    Element::from(tracked)
                });
                top += height;
            }
            // The rest of a long page is still being painted: hold its
            // place so the scrollbar and the layout below do not jump.
            if page.more {
                sheet = sheet.push(
                    widget::Space::new()
                        .width(Length::Fixed(sheet_width))
                        .height(Length::Fixed(page.unpainted() * factor)),
                );
            }
            // Leaving the whole sheet (not just one stretch of it) ends a
            // press or drag.
            let clickable = cosmic::iced::widget::mouse_area(sheet)
                .on_exit(Message::PageLeave(id))
                // A hand over links, as in a browser; text elsewhere.
                .interaction(if on_link {
                    cosmic::iced::mouse::Interaction::Pointer
                } else {
                    cosmic::iced::mouse::Interaction::Text
                });
            let paper_color = if page.options.dark {
                cosmic::iced::Color::from_rgb8(30, 30, 30)
            } else {
                cosmic::iced::Color::WHITE
            };
            let paper = widget::container(clickable)
                .class(cosmic::theme::Container::custom(move |_| {
                    cosmic::iced::widget::container::Style {
                        background: Some(paper_color.into()),
                        border: cosmic::iced::Border {
                            radius: 8.0.into(),
                            ..Default::default()
                        },
                        ..Default::default()
                    }
                }))
                .padding(0);
            column = column.push(paper);
            if page.truncated {
                column = column.push(widget::text::caption(fl!("page-truncated")));
            }
            column.into()
        }
    }
}

/// A small icon button with a tooltip, for the row above a message body.
pub fn tool<'a>(icon_name: &'static str, label: String, message: Message) -> Element<'a, Message> {
    widget::tooltip(
        widget::button::icon(icon::from_name(icon_name))
            .extra_small()
            .on_press(message),
        widget::text::caption(label),
        widget::tooltip::Position::Bottom,
    )
    .into()
}

/// The right-aligned row of [`tool`] buttons above a message body.
pub fn toolbar<'a>(tools: Vec<Element<'a, Message>>) -> Element<'a, Message> {
    let mut row = widget::row::with_capacity(tools.len() + 1)
        .spacing(cosmic::theme::spacing().space_xxxs)
        .align_y(Alignment::Center)
        .push(widget::space::horizontal());
    for t in tools {
        row = row.push(t);
    }
    row.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A page of one `width` × `height` strip, each row filled with its
    /// row number.
    fn page(width: u32, height: u32) -> ReadyPage {
        let pixels: Vec<u8> = (0..height)
            .flat_map(|y| std::iter::repeat_n((y % 251) as u8, width as usize * 4))
            .collect();
        ReadyPage::new(mail_render::Page {
            key: 1,
            generation: 1,
            options: mail_render::Options {
                width,
                scale: 1.0,
                allow_remote: false,
                dark: false,
            },
            width,
            height,
            scale: 1.0,
            tiles: vec![mail_render::Strip {
                pixels: std::sync::Arc::new(pixels),
                width,
                height,
                wide: false,
            }],
            more: false,
            blocked: 0,
            truncated: false,
        })
    }

    fn row(page: &ReadyPage, y: u32) -> u8 {
        let piece = page.tiles[0]
            .pieces
            .iter()
            .find(|p| p.top <= y && y < p.top + p.rows)
            .unwrap();
        let widget::image::Handle::Rgba { pixels, width, .. } = &piece.handle else {
            panic!("not pixels");
        };
        pixels[((y - piece.top) * width * 4) as usize]
    }

    #[test]
    fn strips_are_shown_in_pieces_small_enough_to_draw_at_once() {
        let page = page(1400, 4096);
        let pieces = &page.tiles[0].pieces;
        assert!(pieces.len() > 1);
        assert!(
            pieces
                .iter()
                .all(|p| p.rows as usize * 1400 * 4 <= PIECE_BYTES)
        );
        assert_eq!(pieces.iter().map(|p| p.rows).sum::<u32>(), 4096);
        assert_eq!(
            (row(&page, 0), row(&page, 300), row(&page, 4095)),
            (0, 49, 79)
        );
    }

    #[test]
    fn a_selection_patch_across_pieces_lands_in_both() {
        let mut page = page(1400, 4096);
        let boundary = page.tiles[0].pieces[1].top;
        let untouched = page.tiles[0].pieces[3].handle.id();
        let (top, height) = (boundary - 2, 4);
        page.apply_patches(vec![mail_render::Patch {
            strip: 0,
            top,
            width: 1400,
            height,
            pixels: vec![250; (height * 1400 * 4) as usize],
        }]);
        for y in top..top + height {
            assert_eq!(row(&page, y), 250, "row {y}");
        }
        assert_eq!(row(&page, top - 1), ((top - 1) % 251) as u8);
        assert_eq!(row(&page, top + height), ((top + height) % 251) as u8);
        assert_eq!(
            page.tiles[0].pieces[3].handle.id(),
            untouched,
            "others kept"
        );
    }
}
