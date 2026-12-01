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
    /// Logical (CSS) size.
    pub width: f32,
    pub tiles: Vec<(widget::image::Handle, f32)>,
    pub blocked: usize,
    pub truncated: bool,
}

impl ReadyPage {
    pub fn new(page: mail_render::Page) -> Self {
        let scale = page.scale.max(0.5);
        let tiles = page
            .tiles
            .iter()
            .map(|(pixels, h)| {
                (
                    widget::image::Handle::from_rgba(page.width, *h, pixels.as_ref().clone()),
                    *h as f32 / scale,
                )
            })
            .collect();
        Self {
            options: page.options,
            width: page.width as f32 / scale,
            tiles,
            blocked: page.blocked,
            truncated: page.truncated,
        }
    }
}

impl ReadyPage {
    /// Width the page is shown at: its own width (100%), or narrower when
    /// fitted to the pane.
    pub fn display_width(&self, available: f32, fit_width: bool) -> f32 {
        if fit_width {
            self.width.min(available.max(200.0))
        } else {
            self.width
        }
    }

    /// Wider than the pane, so fit/actual size matters.
    pub fn is_wide(&self, available: f32) -> bool {
        self.width > available.max(200.0) + 1.0
    }
}

pub fn view<'a>(
    id: MessageId,
    state: &'a PageState,
    remote_allowed: bool,
    available: f32,
    sender: &'a str,
    fit_width: bool,
    extra_tools: Vec<Element<'a, Message>>,
) -> Element<'a, Message> {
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

            // Never wider than the pane: wide layouts are scaled down.
            let shown = page.display_width(available, fit_width);
            let factor = shown / page.width;
            let mut sheet =
                widget::column::with_capacity(page.tiles.len()).width(Length::Fixed(shown));
            for (handle, height) in &page.tiles {
                sheet = sheet.push(
                    widget::image(handle.clone())
                        .width(Length::Fixed(shown))
                        .height(Length::Fixed(height * factor))
                        .content_fit(cosmic::iced::ContentFit::Fill),
                );
            }
            let clickable = cosmic::iced::widget::mouse_area(sheet)
                .on_move(move |p| Message::PageHover(id, p))
                .on_press(Message::PageClick(id));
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
            // At actual size a wide email scrolls sideways; the vertical
            // wheel still scrolls the page.
            // 100% (the default): a wide email scrolls sideways too.
            column = if !fit_width && page.is_wide(available) {
                column.push(widget::scrollable::horizontal(paper).width(Length::Fill))
            } else {
                column.push(paper)
            };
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
