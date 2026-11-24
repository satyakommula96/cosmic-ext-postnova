// SPDX-License-Identifier: GPL-3.0-only

use chrono::{Local, Utc};
use cosmic::iced::{Alignment, Color, Length};
use cosmic::prelude::*;
use cosmic::widget;
use mail_core::models::{Account, MessageId, MessageSummary};

use crate::app::Message;
use crate::fl;

pub fn view<'a>(
    messages: &'a [MessageSummary],
    selected: Option<MessageId>,
    accounts: &'a [Account],
    show_account: bool,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();

    if messages.is_empty() {
        return widget::container(widget::text::body(fl!("no-messages")))
            .center(Length::Fill)
            .into();
    }

    let rows = messages.iter().map(|m| {
        let sender = if m.unread {
            widget::text::heading(m.from.display())
        } else {
            widget::text::body(m.from.display())
        };
        let mut top = widget::row::with_capacity(4)
            .spacing(spacing.space_xxs)
            .align_y(Alignment::Center);
        if show_account {
            if let Some(a) = accounts.iter().find(|a| a.id == m.account_id) {
                top = top.push(account_dot(a.color));
            }
        }
        top = top
            .push(sender.width(Length::Fill))
            .push(widget::text::caption(short_date(m.date)));

        let subject = if m.unread {
            widget::text::heading(&m.subject)
        } else {
            widget::text::body(&m.subject)
        };

        let content = widget::column::with_capacity(4)
            .spacing(spacing.space_xxxs)
            .push(top)
            .push(subject)
            .push(widget::text::caption(&m.preview));

        widget::button::custom(content)
            .on_press(Message::SelectMessage(m.id))
            .selected(selected == Some(m.id))
            .class(cosmic::theme::Button::ListItem([8.0; 4]))
            .padding(spacing.space_xs)
            .width(Length::Fill)
            .into()
    });

    widget::scrollable(
        widget::column::with_children(rows)
            .spacing(spacing.space_xxxs)
            .padding(spacing.space_xs),
    )
    .height(Length::Fill)
    .into()
}

fn account_dot<'a>(rgb: [u8; 3]) -> Element<'a, Message> {
    let color = Color::from_rgb8(rgb[0], rgb[1], rgb[2]);
    widget::container(widget::Space::new().width(8.0).height(8.0))
        .class(cosmic::theme::Container::custom(move |_| {
            cosmic::iced::widget::container::Style {
                background: Some(color.into()),
                border: cosmic::iced::Border {
                    radius: 4.0.into(),
                    ..Default::default()
                },
                ..Default::default()
            }
        }))
        .into()
}

fn short_date(date: chrono::DateTime<Utc>) -> String {
    let local = date.with_timezone(&Local);
    if local.date_naive() == Local::now().date_naive() {
        local.format("%H:%M").to_string()
    } else {
        local.format("%b %-d").to_string()
    }
}
