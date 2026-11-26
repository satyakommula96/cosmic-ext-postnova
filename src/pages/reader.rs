// SPDX-License-Identifier: GPL-3.0-only

//! The reading pane: a whole conversation, oldest message first. Older
//! messages are collapsed to one line; the newest and unread ones are open.

use std::collections::{HashMap, HashSet};

use chrono::Local;
use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, icon};
use mail_core::models::{Address, FolderRole, MessageId, MessageSummary};
use mail_core::service::Destination;

use crate::app::{BodyState, ComposeKind, Message};
use crate::fl;
use mail_core::compose::ReplyKind;

pub fn view<'a>(
    selected: Option<&'a MessageSummary>,
    role: Option<FolderRole>,
    conversation: &'a [MessageSummary],
    bodies: &'a HashMap<MessageId, BodyState>,
    expanded: &'a HashSet<MessageId>,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();

    let Some(head) = selected else {
        return widget::container(widget::text::body(fl!("select-message")))
            .center(Length::Fill)
            .into();
    };

    let mut page = widget::column::with_capacity(conversation.len() + 2)
        .spacing(spacing.space_s)
        .padding(spacing.space_l)
        .push(actions(head, role))
        .push(subject_line(head, conversation.len()));

    let latest = conversation.last().map(|m| m.id);
    for message in conversation {
        let open = expanded.contains(&message.id);
        page = page.push(message_panel(
            message,
            open,
            Some(message.id) == latest,
            bodies.get(&message.id),
        ));
    }
    if conversation.is_empty() {
        page = page.push(message_panel(head, true, true, bodies.get(&head.id)));
    }

    widget::scrollable(page).height(Length::Fill).into()
}

fn actions<'a>(head: &'a MessageSummary, role: Option<FolderRole>) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let id = head.id;

    let toggle_read = if head.unread {
        widget::button::standard(fl!("mark-read")).on_press(Message::SetUnread(id, false))
    } else {
        widget::button::standard(fl!("mark-unread")).on_press(Message::SetUnread(id, true))
    };
    let flag = widget::button::icon(icon::from_name(if head.flagged {
        "starred-symbolic"
    } else {
        "non-starred-symbolic"
    }))
    .tooltip(if head.flagged {
        fl!("unflag")
    } else {
        fl!("flag")
    })
    .on_press(Message::SetFlagged(id, !head.flagged));
    let junk = if role == Some(FolderRole::Junk) {
        widget::button::standard(fl!("not-junk")).on_press(Message::Move(id, Destination::Inbox))
    } else {
        widget::button::standard(fl!("junk")).on_press(Message::Move(id, Destination::Junk))
    };
    let delete_label = if role == Some(FolderRole::Trash) {
        fl!("delete-forever")
    } else {
        fl!("delete")
    };

    let mut row = widget::row::with_capacity(9)
        .spacing(spacing.space_xs)
        .align_y(Alignment::Center)
        .push(
            widget::button::standard(fl!("reply"))
                .on_press(Message::Compose(ComposeKind::Reply(id, ReplyKind::Sender))),
        )
        .push(
            widget::button::standard(fl!("reply-all"))
                .on_press(Message::Compose(ComposeKind::Reply(id, ReplyKind::All))),
        )
        .push(
            widget::button::standard(fl!("forward"))
                .on_press(Message::Compose(ComposeKind::Forward(id))),
        );
    if role != Some(FolderRole::Archive) {
        row = row.push(
            widget::button::standard(fl!("archive"))
                .on_press(Message::Move(id, Destination::Archive)),
        );
    }
    if role == Some(FolderRole::Trash) {
        row = row.push(
            widget::button::standard(fl!("move-to-inbox"))
                .on_press(Message::Move(id, Destination::Inbox)),
        );
    }
    row.push(junk)
        .push(widget::button::destructive(delete_label).on_press(Message::Delete(id)))
        .push(toggle_read)
        .push(flag)
        .into()
}

fn subject_line<'a>(head: &'a MessageSummary, count: usize) -> Element<'a, Message> {
    let subject = if head.subject.is_empty() {
        fl!("no-subject")
    } else {
        head.subject.clone()
    };
    let mut row = widget::row::with_capacity(2)
        .spacing(cosmic::theme::spacing().space_xs)
        .align_y(Alignment::Center)
        .push(widget::text::title3(subject).width(Length::Fill));
    if count > 1 {
        row = row.push(widget::text::caption(fl!(
            "conversation-count",
            count = count
        )));
    }
    row.into()
}

fn message_panel<'a>(
    m: &'a MessageSummary,
    open: bool,
    latest: bool,
    body: Option<&'a BodyState>,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let date = m
        .date
        .with_timezone(&Local)
        .format("%a %b %-d %Y, %H:%M")
        .to_string();

    let sender = if m.unread {
        widget::text::heading(m.from.display())
    } else {
        widget::text::body(m.from.display())
    };
    let header = widget::row::with_capacity(3)
        .spacing(spacing.space_xs)
        .align_y(Alignment::Center)
        .push(sender.width(Length::Fill))
        .push(widget::text::caption(date));

    let mut column = widget::column::with_capacity(4).spacing(spacing.space_xs);
    if open {
        column = column.push(header);
        let mut who = format!("{} <{}>", m.from.display(), m.from.email);
        if !m.to.is_empty() {
            who.push_str(&format!("  →  {}", join(&m.to)));
        }
        column = column
            .push(widget::text::caption(who))
            .push(widget::divider::horizontal::default());
        column = column.push(body_view(body));
    } else {
        let preview = if m.preview.is_empty() {
            String::new()
        } else {
            m.preview.clone()
        };
        column = column.push(header).push(widget::text::caption(preview));
    }

    let panel = widget::container(column)
        .padding(spacing.space_s)
        .width(Length::Fill)
        .class(cosmic::theme::Container::Card);

    // The newest message stays open; others toggle on click.
    if latest && open {
        panel.into()
    } else {
        widget::button::custom(panel)
            .on_press(Message::ToggleExpand(m.id))
            .class(cosmic::theme::Button::Transparent)
            .padding(0)
            .width(Length::Fill)
            .into()
    }
}

fn body_view<'a>(body: Option<&'a BodyState>) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    match body {
        None | Some(BodyState::Loading) => widget::text::body(fl!("loading")).into(),
        Some(BodyState::Failed(e)) => widget::warning(e.as_str()).into(),
        Some(BodyState::Loaded(body, blocks)) => {
            let mut col = widget::column::with_capacity(3)
                .spacing(spacing.space_m)
                .push(super::document_view::view(blocks));
            if !body.attachments.is_empty() {
                col = col.push(widget::text::heading(fl!("attachments")));
                for a in &body.attachments {
                    col = col.push(widget::text::caption(format!(
                        "📎 {} ({})",
                        a.name,
                        human_size(a.size)
                    )));
                }
            }
            col.into()
        }
    }
}

fn join(addresses: &[Address]) -> String {
    addresses
        .iter()
        .map(Address::display)
        .collect::<Vec<_>>()
        .join(", ")
}

fn human_size(bytes: usize) -> String {
    match bytes {
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.0} KB", b as f64 / 1024.0),
        b => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
    }
}
