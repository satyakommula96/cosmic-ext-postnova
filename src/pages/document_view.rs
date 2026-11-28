// SPDX-License-Identifier: GPL-3.0-only

//! Draws [`mail_core::document`] blocks with native, themed widgets.

use cosmic::iced::font::{Style as FontStyle, Weight};
use cosmic::iced::widget::{rich_text, span};
use cosmic::iced::{Alignment, Color, Length};
use cosmic::prelude::*;
use cosmic::widget;
use mail_core::document::{Block, BlockKind, Span};

pub fn view<'a>(blocks: &'a [Block]) -> Element<'a, crate::app::Message> {
    view_with(blocks, crate::app::Message::OpenLink)
}

/// Like [`view`], with `on_link` producing the message for a clicked link.
pub fn view_with<'a, M: Clone + 'static>(
    blocks: &'a [Block],
    on_link: fn(String) -> M,
) -> Element<'a, M> {
    let spacing = cosmic::theme::spacing();
    let theme = cosmic::theme::active();
    let link_color: Color = theme.cosmic().accent_text_color().into();
    let muted: Color = {
        let mut c: Color = theme.cosmic().background(theme.transparent).on.into();
        c.a = 0.65;
        c
    };

    let mut column = widget::column::with_capacity(blocks.len()).spacing(spacing.space_s);
    for block in blocks {
        let (element, quote): (Element<'a, M>, u8) = match block {
            Block::Text { kind, quote, spans } => {
                (text_block(kind, spans, link_color, on_link), *quote)
            }
            Block::Rule => (widget::divider::horizontal::default().into(), 0),
            Block::Image { alt, quote } => (
                widget::text::caption(format!("🖼  {alt}"))
                    .class(cosmic::theme::Text::Color(muted))
                    .into(),
                *quote,
            ),
        };
        column = column.push(quoted(element, quote, muted));
    }
    column.width(Length::Fill).into()
}

fn text_block<'a, M: Clone + 'static>(
    kind: &BlockKind,
    spans: &'a [Span],
    link_color: Color,
    on_link: fn(String) -> M,
) -> Element<'a, M> {
    let size: f32 = match kind {
        BlockKind::Heading(1) => 24.0,
        BlockKind::Heading(2) => 20.0,
        BlockKind::Heading(3) => 17.0,
        BlockKind::Heading(_) => 15.0,
        _ => 14.0,
    };
    let heading = matches!(kind, BlockKind::Heading(_));
    let pre = matches!(kind, BlockKind::Preformatted);

    let spans: Vec<_> = spans
        .iter()
        .map(|s| {
            let mut font = if s.mono || pre {
                cosmic::font::mono()
            } else {
                cosmic::font::default()
            };
            if s.bold || heading {
                font.weight = Weight::Bold;
            }
            if s.italic {
                font.style = FontStyle::Italic;
            }
            let mut out = span(s.text.as_str())
                .font(font)
                .underline(s.underline)
                .strikethrough(s.strike);
            if let Some(link) = &s.link {
                out = out.link(link.clone()).color(link_color).underline(true);
            }
            out
        })
        .collect();
    let text = rich_text(spans)
        .size(size)
        .on_link_click(on_link)
        .width(Length::Fill);

    match kind {
        BlockKind::ListItem { depth, marker } => widget::row::with_capacity(2)
            .spacing(cosmic::theme::spacing().space_xxs)
            .align_y(Alignment::Start)
            .padding([0, 0, 0, (u16::from(*depth).saturating_sub(1) * 18)])
            .push(widget::text::body(marker.clone()).width(Length::Fixed(22.0)))
            .push(text)
            .into(),
        BlockKind::Preformatted => widget::container(text)
            .padding(cosmic::theme::spacing().space_xs)
            .class(cosmic::theme::Container::Card)
            .width(Length::Fill)
            .into(),
        _ => text.into(),
    }
}

/// Adds one bar per quote level on the left.
fn quoted<'a, M: 'a>(element: Element<'a, M>, depth: u8, color: Color) -> Element<'a, M> {
    if depth == 0 {
        return element;
    }
    let mut row =
        widget::row::with_capacity(depth as usize + 1).spacing(cosmic::theme::spacing().space_xs);
    for _ in 0..depth.min(4) {
        row = row.push(
            widget::container(widget::Space::new().width(3.0).height(Length::Fill)).class(
                cosmic::theme::Container::custom(move |_| cosmic::iced::widget::container::Style {
                    background: Some(Color { a: 0.35, ..color }.into()),
                    border: cosmic::iced::Border {
                        radius: 2.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
            ),
        );
    }
    row.push(element).height(Length::Shrink).into()
}
