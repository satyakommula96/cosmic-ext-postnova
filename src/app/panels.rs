// SPDX-License-Identifier: GPL-3.0-only

//! Panes and panels beside the reader: the list heading, the bulk-selection view and the outbox.

use super::*;

impl App {
    /// The list's title: the folder (or search) and its unread count.
    pub(super) fn list_heading(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let name = if !self.search.trim().is_empty() {
            fl!("search-results")
        } else {
            match self.active {
                Mailbox::Combined(role) => sidebar::role_label(role),
                Mailbox::Folder(id) => self
                    .folders
                    .values()
                    .flatten()
                    .find(|f| f.id == id)
                    .map(sidebar::folder_label)
                    .unwrap_or_default(),
                Mailbox::Starred => fl!("starred"),
            }
        };
        let unread = self.messages.iter().filter(|m| m.unread).count();
        let full_count = fl!("unread-count", count = unread);
        // Measured against the width it gets: when space is short the
        // count shrinks to just the number first, then the name ends in
        // "…" (rather than being cut off mid-letter).
        cosmic::iced::widget::responsive(move |size| {
            // Rough widths of a title3 and a caption_heading letter.
            const TITLE_LETTER: f32 = 12.5;
            const CAPTION_LETTER: f32 = 7.5;
            let gap = f32::from(spacing.space_xs);
            let pill = |text: &str| -> f32 {
                if unread == 0 {
                    0.0
                } else {
                    text.chars().count() as f32 * CAPTION_LETTER + 2.0 * gap + gap
                }
            };
            let name_width = name.chars().count() as f32 * TITLE_LETTER;
            let count = if name_width + pill(&full_count) <= size.width {
                full_count.clone()
            } else {
                unread.to_string()
            };
            let room = (size.width - pill(&count)).max(TITLE_LETTER);
            let shown = sidebar::ellipsize(&name, (room / TITLE_LETTER) as usize);
            let mut row = widget::row::with_capacity(2)
                .spacing(spacing.space_xs)
                .align_y(Alignment::Center)
                .width(Length::Fill)
                .push(
                    widget::container(
                        widget::text::title3(shown)
                            .wrapping(cosmic::iced::widget::text::Wrapping::None),
                    )
                    .width(Length::Fill)
                    .clip(true),
                );
            if unread > 0 {
                row = row.push(
                    widget::container(
                        widget::text::caption_heading(count)
                            .wrapping(cosmic::iced::widget::text::Wrapping::None),
                    )
                    .padding([2, spacing.space_xs])
                    .class(cosmic::theme::Container::custom(|theme| {
                        let accent: cosmic::iced::Color = theme.cosmic().accent.base.into();
                        cosmic::iced::widget::container::Style {
                            background: Some(accent.scale_alpha(0.18).into()),
                            text_color: Some(accent),
                            border: cosmic::iced::Border {
                                radius: 10.0.into(),
                                ..Default::default()
                            },
                            ..Default::default()
                        }
                    })),
                );
            }
            row.into()
        })
        .height(Length::Shrink)
        .into()
    }

    pub(super) fn reload_outbox(&mut self) {
        if let Ok(service) = &self.service {
            self.queued = service.outbox().unwrap_or_default();
        }
        if self.queued.is_empty() && self.outbox_open {
            self.outbox_open = false;
            self.core.window.show_context = false;
        }
    }

    /// The outbox panel: each waiting message with when it goes out (or
    /// why it has not), and Send now / Edit / Cancel.
    pub(super) fn outbox_view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        if self.queued.is_empty() {
            return widget::text::body(fl!("outbox-empty")).into();
        }
        let now = chrono::Utc::now();
        let mut list = widget::column::with_capacity(self.queued.len()).spacing(spacing.space_s);
        for item in &self.queued {
            let m = &item.message;
            let subject = if m.subject.trim().is_empty() {
                fl!("outbox-no-subject")
            } else {
                m.subject.clone()
            };
            let who =
                m.to.iter()
                    .chain(&m.cc)
                    .map(|a| a.display().to_owned())
                    .collect::<Vec<_>>()
                    .join(", ");
            let status = match &item.last_error {
                Some(error) if item.send_at <= now => fl!("outbox-waiting", error = error.clone()),
                _ => fl!(
                    "outbox-sends-at",
                    when = item
                        .send_at
                        .with_timezone(&chrono::Local)
                        .format("%a %b %-d, %H:%M")
                        .to_string()
                ),
            };
            let id = item.id;
            list = list.push(
                widget::container(
                    widget::column::with_capacity(4)
                        .spacing(spacing.space_xxs)
                        .push(widget::text::heading(subject))
                        .push(widget::text::caption(fl!("outbox-to", who = who)))
                        .push(widget::text::body(status))
                        .push(
                            widget::flex_row(vec![
                                widget::button::suggested(fl!("send-now"))
                                    .on_press(Message::OutboxSendNow(id))
                                    .into(),
                                widget::button::standard(fl!("edit"))
                                    .on_press(Message::OutboxEdit(id))
                                    .into(),
                                widget::button::destructive(fl!("cancel"))
                                    .on_press(Message::OutboxCancel(id))
                                    .into(),
                            ])
                            .row_spacing(spacing.space_xxs)
                            .column_spacing(spacing.space_xs),
                        ),
                )
                .padding(spacing.space_s)
                .width(Length::Fill)
                .class(cosmic::theme::Container::Card),
            );
        }
        list.into()
    }

    /// Actions for several picked conversations.
    pub(super) fn bulk_view(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let action = |icon_name: &'static str, label: String, message: Message| {
            widget::button::standard(label)
                .leading_icon(icon::from_name(icon_name))
                .on_press(message)
        };
        let buttons = widget::flex_row(vec![
            action(
                "mail-archive-symbolic",
                fl!("archive"),
                Message::BulkMove(Some(Destination::Archive)),
            )
            .into(),
            action(
                "mail-mark-junk-symbolic",
                fl!("junk"),
                Message::BulkMove(Some(Destination::Junk)),
            )
            .into(),
            action(
                "user-trash-symbolic",
                fl!("delete"),
                Message::BulkMove(None),
            )
            .into(),
            action(
                "mail-read-symbolic",
                fl!("mark-read"),
                Message::BulkRead(false),
            )
            .into(),
            action(
                "mail-unread-symbolic",
                fl!("mark-unread"),
                Message::BulkRead(true),
            )
            .into(),
        ])
        .row_spacing(spacing.space_xs)
        .column_spacing(spacing.space_xs);
        let column = widget::column::with_capacity(4)
            .spacing(spacing.space_m)
            .align_x(Alignment::Center)
            .push(widget::text::title3(fl!(
                "picked-count",
                count = self.picked.len()
            )))
            .push(buttons)
            .push(
                widget::row::with_capacity(2)
                    .spacing(spacing.space_xs)
                    .push(widget::button::text(fl!("select-all")).on_press(Message::PickAll))
                    .push(
                        widget::button::text(fl!("clear-selection")).on_press(Message::ClearPicked),
                    ),
            );
        widget::container(column)
            .center(Length::Fill)
            .padding(spacing.space_l)
            .into()
    }

    /// Shown while the mail server cannot be reached: calm, with what
    /// happens next and Retry now.
    pub(super) fn offline_bar(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let mut text = widget::column::with_capacity(2)
            .spacing(spacing.space_xxxs)
            .width(Length::Fill)
            .push(widget::text::body(fl!("offline-title")))
            .push(widget::text::caption(fl!("offline-retrying")));
        if !self.queued.is_empty() {
            text = text.push(widget::text::caption(fl!(
                "offline-outbox",
                count = self.queued.len()
            )));
        }
        widget::container(
            widget::container(
                widget::row::with_capacity(3)
                    .spacing(spacing.space_s)
                    .align_y(Alignment::Center)
                    .push(icon::from_name("network-offline-symbolic").size(20))
                    .push(text)
                    .push(
                        // Always pressable: a sync under way may be stuck
                        // on a dead connection, and Retry starts afresh.
                        widget::button::standard(fl!("retry-now")).on_press(Message::RetryNow),
                    ),
            )
            .padding(spacing.space_s)
            .width(Length::Fill)
            .class(cosmic::theme::Container::Secondary),
        )
        .padding([spacing.space_xxs, spacing.space_s])
        .into()
    }
}
