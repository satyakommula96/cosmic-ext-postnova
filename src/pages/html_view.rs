// SPDX-License-Identifier: GPL-3.0-only

//! Shows an email rendered by `mail-render` as a "sheet of paper", with a
//! banner for blocked remote images and a switch to the simple view.

use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, icon};
use mail_core::models::MessageId;

use crate::app::Message;
use crate::fl;

/// GPUs limit texture size; tall pages are shown as a stack of tiles.
const TILE_HEIGHT: u32 = 4096;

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
        let scale = page.options.scale.max(0.5);
        let row = (page.width * 4) as usize;
        let mut tiles = Vec::new();
        let mut y = 0;
        while y < page.height {
            let h = TILE_HEIGHT.min(page.height - y);
            let start = y as usize * row;
            let bytes = page.pixels[start..start + h as usize * row].to_vec();
            tiles.push((
                widget::image::Handle::from_rgba(page.width, h, bytes),
                h as f32 / scale,
            ));
            y += h;
        }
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
    /// Width the page is shown at: its own width, or narrower to fit.
    pub fn display_width(&self, available: f32) -> f32 {
        self.width.min(available.max(200.0))
    }
}

pub fn view<'a>(
    id: MessageId,
    state: &'a PageState,
    remote_allowed: bool,
    available: f32,
    sender: &'a str,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    match state {
        PageState::Rendering(_) => widget::text::body(fl!("rendering")).into(),
        PageState::Failed(e) => widget::warning(fl!("render-failed", error = e.as_str())).into(),
        PageState::Ready(page) => {
            let mut column = widget::column::with_capacity(4).spacing(spacing.space_xs);
            let mut bar = widget::row::with_capacity(4)
                .spacing(spacing.space_xs)
                .align_y(Alignment::Center);
            if page.blocked > 0 && !remote_allowed {
                let sender = sender.trim().to_lowercase();
                let domain = sender
                    .rsplit_once('@')
                    .map(|(_, d)| d.to_owned())
                    .unwrap_or_default();
                let mut choices = widget::row::with_capacity(3)
                    .spacing(spacing.space_xxs)
                    .push(
                        widget::button::standard(fl!("load-images"))
                            .on_press(Message::LoadImages(id)),
                    );
                if !sender.is_empty() {
                    choices = choices.push(
                        widget::button::text(fl!("always-from", who = sender.clone()))
                            .on_press(Message::TrustImages(sender.clone(), false)),
                    );
                }
                if !domain.is_empty() {
                    choices = choices.push(
                        widget::button::text(fl!("always-from", who = domain.clone()))
                            .on_press(Message::TrustImages(domain, true)),
                    );
                }
                let banner = widget::column::with_capacity(2)
                    .spacing(spacing.space_xxs)
                    .push(
                        widget::row::with_capacity(2)
                            .spacing(spacing.space_xs)
                            .align_y(Alignment::Center)
                            .push(icon::from_name("security-high-symbolic").size(16))
                            .push(widget::text::caption(fl!(
                                "remote-blocked",
                                count = page.blocked
                            ))),
                    )
                    .push(choices)
                    .width(Length::Fill);
                bar = bar.push(banner);
            } else {
                bar = bar.push(widget::space::horizontal());
            }
            bar = bar.push(
                widget::button::text(fl!("simple-view")).on_press(Message::ToggleSimpleView(id)),
            );
            column = column.push(bar);

            // Never wider than the pane: wide layouts are scaled down.
            let shown = page.display_width(available);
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
            column = column.push(
                widget::container(clickable)
                    .class(cosmic::theme::Container::custom(|_| {
                        cosmic::iced::widget::container::Style {
                            background: Some(cosmic::iced::Color::WHITE.into()),
                            border: cosmic::iced::Border {
                                radius: 8.0.into(),
                                ..Default::default()
                            },
                            ..Default::default()
                        }
                    }))
                    .padding(0),
            );
            if page.truncated {
                column = column.push(widget::text::caption(fl!("page-truncated")));
            }
            column.into()
        }
    }
}
