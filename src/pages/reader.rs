// SPDX-License-Identifier: GPL-3.0-only

use chrono::Local;
use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget;
use mail_core::models::{MessageBody, MessageSummary};

use crate::app::Message;
use crate::fl;

pub fn view<'a>(selected: Option<(&'a MessageSummary, &'a MessageBody)>) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();

    let Some((summary, body)) = selected else {
        return widget::container(widget::text::body(fl!("select-message")))
            .center(Length::Fill)
            .into();
    };

    let toggle_read = if summary.unread {
        widget::button::standard(fl!("mark-read")).on_press(Message::SetUnread(summary.id, false))
    } else {
        widget::button::standard(fl!("mark-unread")).on_press(Message::SetUnread(summary.id, true))
    };

    let actions = widget::row::with_capacity(4)
        .spacing(spacing.space_xs)
        // Reply is wired up with the composer in Phase 4.
        .push(widget::button::standard(fl!("reply")))
        .push(toggle_read);

    let from = format!("{} <{}>", summary.from.display(), summary.from.email);
    let header = widget::column::with_capacity(4)
        .spacing(spacing.space_xxs)
        .push(widget::text::title3(&summary.subject))
        .push(
            widget::row::with_capacity(4)
                .align_y(Alignment::Center)
                .push(widget::text::body(format!("{}: {from}", fl!("from"))).width(Length::Fill))
                .push(widget::text::caption(
                    summary
                        .date
                        .with_timezone(&Local)
                        .format("%a %b %-d %Y, %H:%M")
                        .to_string(),
                )),
        );

    let content = widget::column::with_capacity(4)
        .spacing(spacing.space_m)
        .padding(spacing.space_l)
        .push(actions)
        .push(header)
        .push(widget::divider::horizontal::default())
        .push(widget::text::body(&body.text));

    widget::scrollable(content).height(Length::Fill).into()
}
