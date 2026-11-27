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
use crate::pages::html_view::{self, PageState};

/// Rendering state of HTML messages, passed through to each message.
#[derive(Clone, Copy)]
pub struct Html<'a> {
    pub pages: &'a HashMap<MessageId, PageState>,
    pub remote_allowed: &'a HashSet<MessageId>,
    pub simple: &'a HashSet<MessageId>,
}
use mail_core::compose::ReplyKind;

pub fn view<'a>(
    selected: Option<&'a MessageSummary>,
    role: Option<FolderRole>,
    conversation: &'a [MessageSummary],
    bodies: &'a HashMap<MessageId, BodyState>,
    expanded: &'a HashSet<MessageId>,
    html: Html<'a>,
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
            html,
        ));
    }
    if conversation.is_empty() {
        page = page.push(message_panel(head, true, true, bodies.get(&head.id), html));
    }

    widget::scrollable(page).height(Length::Fill).into()
}

fn actions<'a>(head: &'a MessageSummary, role: Option<FolderRole>) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let id = head.id;
    let tool = |name: &'static str, tip: String, msg: Message| {
        widget::button::icon(icon::from_name(name))
            .tooltip(tip)
            .on_press(msg)
    };

    let mut row = widget::row::with_capacity(14)
        .spacing(spacing.space_xxs)
        .align_y(Alignment::Center)
        .push(tool(
            "window-close-symbolic",
            fl!("close"),
            Message::CloseReader,
        ))
        .push(tool(
            "go-previous-symbolic",
            fl!("previous"),
            Message::Step(-1),
        ))
        .push(tool("go-next-symbolic", fl!("next"), Message::Step(1)))
        .push(widget::space::horizontal().width(Length::Fixed(12.0)))
        .push(
            widget::button::standard(fl!("reply"))
                .leading_icon(icon::from_name("mail-reply-sender-symbolic"))
                .on_press(Message::Compose(ComposeKind::Reply(id, ReplyKind::Sender))),
        )
        .push(tool(
            "mail-reply-all-symbolic",
            fl!("reply-all"),
            Message::Compose(ComposeKind::Reply(id, ReplyKind::All)),
        ))
        .push(tool(
            "mail-forward-symbolic",
            fl!("forward"),
            Message::Compose(ComposeKind::Forward(id)),
        ))
        .push(widget::space::horizontal());

    if role == Some(FolderRole::Trash) || role == Some(FolderRole::Junk) {
        row = row.push(tool(
            "mail-folder-inbox-symbolic",
            if role == Some(FolderRole::Junk) {
                fl!("not-junk")
            } else {
                fl!("move-to-inbox")
            },
            Message::Move(id, Destination::Inbox),
        ));
    }
    if role != Some(FolderRole::Archive) {
        row = row.push(tool(
            "mail-archive-symbolic",
            fl!("archive"),
            Message::Move(id, Destination::Archive),
        ));
    }
    if role != Some(FolderRole::Junk) {
        row = row.push(tool(
            "mail-mark-junk-symbolic",
            fl!("junk"),
            Message::Move(id, Destination::Junk),
        ));
    }
    let delete_tip = if role == Some(FolderRole::Trash) {
        fl!("delete-forever")
    } else {
        fl!("delete")
    };
    row = row.push(tool("user-trash-symbolic", delete_tip, Message::Delete(id)));
    row = row.push(if head.unread {
        tool(
            "mail-read-symbolic",
            fl!("mark-read"),
            Message::SetUnread(id, false),
        )
    } else {
        tool(
            "mail-unread-symbolic",
            fl!("mark-unread"),
            Message::SetUnread(id, true),
        )
    });
    row = row.push(tool(
        if head.flagged {
            "starred-symbolic"
        } else {
            "non-starred-symbolic"
        },
        if head.flagged {
            fl!("unflag")
        } else {
            fl!("flag")
        },
        Message::SetFlagged(id, !head.flagged),
    ));
    row.into()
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
        .push(widget::text::title4(subject).width(Length::Fill));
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
    html: Html<'a>,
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
        column = column.push(body_view(m.id, body, html));
    } else {
        let preview = match body {
            Some(BodyState::Loaded(body, _)) => mail_core::parse::preview(&body.text),
            _ => m.preview.clone(),
        };
        column = column.push(header);
        if !preview.is_empty() {
            column = column.push(widget::text::caption(preview));
        }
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

fn body_view<'a>(
    id: MessageId,
    body: Option<&'a BodyState>,
    html: Html<'a>,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    match body {
        None | Some(BodyState::Loading) => widget::text::body(fl!("loading")).into(),
        Some(BodyState::Failed(e)) => widget::warning(e.as_str()).into(),
        Some(BodyState::Loaded(body, blocks)) => {
            let rendered = match (&body.html, html.simple.contains(&id), html.pages.get(&id)) {
                (Some(_), false, Some(PageState::Failed(e))) => Some(
                    widget::column::with_capacity(2)
                        .spacing(spacing.space_s)
                        .push(widget::warning(fl!("render-failed", error = e.as_str())))
                        .push(super::document_view::view(blocks))
                        .into(),
                ),
                (Some(_), false, Some(state)) => Some(html_view::view(
                    id,
                    state,
                    html.remote_allowed.contains(&id),
                )),
                (Some(_), false, None) => Some(widget::text::body(fl!("rendering")).into()),
                _ => None,
            };
            let content: Element<'a, Message> = match rendered {
                Some(element) => element,
                None => {
                    let mut simple = widget::column::with_capacity(2).spacing(spacing.space_s);
                    if body.html.is_some() {
                        simple = simple.push(
                            widget::row::with_capacity(2)
                                .push(widget::space::horizontal())
                                .push(
                                    widget::button::text(fl!("original-view"))
                                        .on_press(Message::ToggleSimpleView(id)),
                                ),
                        );
                    }
                    simple.push(super::document_view::view(blocks)).into()
                }
            };
            let mut col = widget::column::with_capacity(3)
                .spacing(spacing.space_m)
                .push(content);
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
