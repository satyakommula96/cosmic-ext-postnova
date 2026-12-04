// SPDX-License-Identifier: GPL-3.0-only

//! The message list: one card per message.

use chrono::{Local, Utc};
use cosmic::iced::{Alignment, Color, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, icon};
use mail_core::models::{Account, MessageId, MessageSummary};

use crate::app::Message;
use crate::fl;

const AVATAR: f32 = 36.0;
/// How the list is drawn.
#[derive(Debug, Clone, Copy)]
pub struct ListStyle<'a> {
    /// One line per message, full width.
    pub compact: bool,
    /// Width of the list column, to fit text on one line.
    pub width: f32,
    /// Selection mode: checkboxes instead of avatars; clicks pick.
    pub selecting: bool,
    /// A mailbox is being read: an empty list is not "No messages" yet.
    pub loading: bool,
    /// The open folder's path; its Gmail label is not shown on cards.
    pub folder_label: Option<&'a str>,
    /// Sender logos by domain, when turned on.
    pub logos: Option<&'a Logos>,
    /// The window the list is in, for right-click menus.
    pub window: Option<cosmic::iced::window::Id>,
}

/// Downloaded sender logos, by organisation domain.
pub type Logos = std::collections::HashMap<String, widget::image::Handle>;

/// Approximate width of one character of body and caption text, used to
/// cut the subject and preview to a single line.
const BODY_CHAR_PX: f32 = 7.4;
const CAPTION_CHAR_PX: f32 = 6.2;
/// Gmail labels shown on a card; more would crowd out the preview.
const MAX_LABELS: usize = 2;

pub fn view<'a>(
    messages: &'a [MessageSummary],
    selected: Option<MessageId>,
    picked: &std::collections::HashSet<MessageId>,
    accounts: &'a [Account],
    show_account: bool,
    searching: bool,
    style: ListStyle<'a>,
) -> Element<'a, Message> {
    let ListStyle {
        compact,
        width,
        selecting,
        loading,
        folder_label,
        logos,
        window,
    } = style;
    let spacing = cosmic::theme::spacing();

    if messages.is_empty() {
        // Blank while a mailbox is read, not "No messages" for a moment.
        if loading {
            return widget::space::vertical().height(Length::Fill).into();
        }
        return widget::container(widget::text::body(if searching {
            fl!("no-results")
        } else {
            fl!("no-messages")
        }))
        .center(Length::Fill)
        .into();
    }

    let cards = messages.iter().map(|m| {
        let account = show_account
            .then(|| accounts.iter().find(|a| a.id == m.account_id))
            .flatten()
            .map(Account::title);
        let highlighted = selected == Some(m.id) || picked.contains(&m.id);
        let check = selecting.then(|| picked.contains(&m.id));
        let labels: Vec<&str> = m
            .labels
            .iter()
            .map(String::as_str)
            .filter(|l| Some(*l) != folder_label)
            .take(MAX_LABELS)
            .collect();
        let face = match check {
            Some(checked) => picker(m.id, checked, if compact { 24.0 } else { AVATAR }),
            None if compact => small_avatar(logos, m.from.display(), &m.from.email),
            None => sender_avatar(logos, m.from.display(), &m.from.email),
        };
        let item = if compact {
            compact_row(m, highlighted, account, face, labels)
        } else {
            card(m, highlighted, account, width, face, labels)
        };
        // Middle-click opens the message in a new tab; right-click shows
        // what can be done with it.
        let item = cosmic::iced::widget::mouse_area(item).on_middle_press(Message::OpenInTab(m.id));
        widget::context_menu(item, Some(row_menu(m)))
            .window_id(window.unwrap_or(cosmic::iced::window::Id::NONE))
            .on_surface_action(Message::Surface)
            .into()
    });

    widget::scrollable(
        widget::column::with_children(cards)
            .spacing(spacing.space_xxs)
            .padding([spacing.space_xs, spacing.space_s]),
    )
    .height(Length::Fill)
    .into()
}

/// The right-click menu of a message in the list.
fn row_menu(m: &MessageSummary) -> Vec<widget::menu::Tree<Message>> {
    use crate::app::ComposeKind;
    use mail_core::compose::ReplyKind;
    use mail_core::service::Destination;
    let item = |label: String, message: Message| {
        widget::menu::Tree::new(Element::from(
            widget::menu::menu_button(vec![widget::text::body(label).into()]).on_press(message),
        ))
    };
    let divider = || widget::menu::Tree::new(Element::from(widget::divider::horizontal::light()));
    let mut items = vec![
        item(fl!("menu-open"), Message::Open(m.id)),
        item(fl!("menu-open-in-tab"), Message::OpenInTab(m.id)),
        divider(),
        item(
            fl!("reply"),
            Message::Compose(ComposeKind::Reply(m.id, ReplyKind::Sender)),
        ),
        item(
            fl!("reply-all"),
            Message::Compose(ComposeKind::Reply(m.id, ReplyKind::All)),
        ),
        item(fl!("forward"), Message::Compose(ComposeKind::Forward(m.id))),
    ];
    if !m.from.email.is_empty() {
        items.extend([
            item(
                fl!("menu-copy-address"),
                Message::CopyAddress(m.from.email.clone()),
            ),
            item(
                fl!("menu-write-to"),
                Message::ComposeTo(m.from.email.clone()),
            ),
        ]);
    }
    items.extend([
        divider(),
        item(
            if m.unread {
                fl!("mark-read")
            } else {
                fl!("mark-unread")
            },
            Message::SetUnread(m.id, !m.unread),
        ),
        item(
            if m.flagged {
                fl!("menu-unstar")
            } else {
                fl!("menu-star")
            },
            Message::SetFlagged(m.id, !m.flagged),
        ),
        divider(),
        item(fl!("archive"), Message::Move(m.id, Destination::Archive)),
        item(fl!("junk"), Message::Move(m.id, Destination::Junk)),
        item(fl!("delete"), Message::Delete(m.id)),
    ]);
    items
}

/// The star on a starred message: clicking it removes the star. (No
/// tooltip: inside the scrolling list it was drawn far from the star.)
fn star<'a>(m: &MessageSummary) -> Element<'a, Message> {
    widget::button::icon(icon::from_name("starred-symbolic").size(14))
        .extra_small()
        .padding(0)
        .on_press(Message::SetFlagged(m.id, false))
        .into()
}

fn card<'a>(
    m: &'a MessageSummary,
    selected: bool,
    account: Option<&'a str>,
    width: f32,
    face: Element<'a, Message>,
    labels: Vec<&str>,
) -> Element<'a, Message> {
    // Text room beside the avatar, minus card and list padding.
    let room = (width - AVATAR - 64.0).max(80.0);
    let subject_chars = (room / BODY_CHAR_PX) as usize;
    let preview_chars =
        ((room - if account.is_some() { 70.0 } else { 0.0 }) / CAPTION_CHAR_PX) as usize;
    let spacing = cosmic::theme::spacing();

    // Unread mail stands out: sender and subject in the accent colour.
    let sender = if m.unread {
        widget::text::heading(m.from.display()).class(cosmic::theme::Text::Accent)
    } else {
        widget::text::body(m.from.display())
    };
    let mut top = widget::row::with_capacity(6)
        .spacing(spacing.space_xxs)
        .align_y(Alignment::Center)
        .push(sender);
    if m.unread {
        top = top.push(dot(None, 7.0));
    }
    top = top.push(widget::space::horizontal());
    top = top.push_maybe(markers(m));
    if m.flagged {
        top = top.push(star(m));
    }
    if m.thread_count > 1 {
        top = top.push(
            widget::container(widget::text::caption(m.thread_count.to_string()))
                .padding([0, 6])
                .class(cosmic::theme::Container::Secondary),
        );
    }
    top = top.push(widget::text::caption(short_date(m.date)));

    let subject = if m.subject.is_empty() {
        fl!("no-subject")
    } else {
        truncate(&m.subject, subject_chars)
    };
    let subject = if m.unread {
        widget::text::heading(subject).class(cosmic::theme::Text::Accent)
    } else {
        widget::text::body(subject)
    }
    .wrapping(cosmic::iced::widget::text::Wrapping::None);

    let mut bottom = widget::row::with_capacity(2)
        .spacing(spacing.space_xs)
        .align_y(Alignment::Center);
    if let Some(chip) = code_chip(m) {
        bottom = bottom.push(chip);
    }
    for label in labels {
        bottom = bottom.push(label_chip(label));
    }
    bottom = bottom.push(
        widget::text::caption(truncate(&m.preview, preview_chars))
            .wrapping(cosmic::iced::widget::text::Wrapping::None)
            .width(Length::Fill),
    );
    if let Some(name) = account {
        bottom = bottom.push(widget::text::caption(name));
    }

    let text = widget::column::with_capacity(3)
        .spacing(spacing.space_xxxs)
        .width(Length::Fill)
        .push(top)
        .push(subject)
        .push(bottom);

    let content = widget::row::with_capacity(2)
        .spacing(spacing.space_s)
        .align_y(Alignment::Start)
        .push(face)
        .push(text);

    widget::button::custom(content)
        .on_press(Message::ListClick(m.id))
        .class(card_class(selected, m.unread))
        .padding([spacing.space_xs, spacing.space_s])
        .width(Length::Fill)
        .into()
}

/// A single-line row for the compact, full-width list.
fn compact_row<'a>(
    m: &'a MessageSummary,
    selected: bool,
    account: Option<&'a str>,
    face: Element<'a, Message>,
    labels: Vec<&str>,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let strong = |t: String| {
        if m.unread {
            widget::text::heading(t)
        } else {
            widget::text::body(t)
        }
    };

    let mut sender = widget::row::with_capacity(2)
        .spacing(spacing.space_xxs)
        .align_y(Alignment::Center)
        .push(strong(truncate(m.from.display(), 26)));
    if m.unread {
        sender = sender.push(dot(None, 7.0));
    }
    let subject = if m.subject.is_empty() {
        fl!("no-subject")
    } else {
        truncate(&m.subject, 70)
    };

    let mut row = widget::row::with_capacity(9)
        .spacing(spacing.space_s)
        .align_y(Alignment::Center)
        .push(face)
        .push(widget::container(sender).width(Length::Fixed(200.0)))
        .push(widget::container(strong(subject)).width(Length::FillPortion(2)));
    if let Some(chip) = code_chip(m) {
        row = row.push(chip);
    }
    for label in labels {
        row = row.push(label_chip(label));
    }
    row = row.push(
        widget::container(widget::text::caption(truncate(&m.preview, 90)))
            .width(Length::FillPortion(3)),
    );
    if m.thread_count > 1 {
        row = row.push(
            widget::container(widget::text::caption(m.thread_count.to_string()))
                .padding([0, 6])
                .class(cosmic::theme::Container::Secondary),
        );
    }
    row = row.push_maybe(markers(m));
    if m.flagged {
        row = row.push(star(m));
    }
    if let Some(name) = account {
        row = row.push(widget::text::caption(name));
    }
    row = row.push(
        widget::container(widget::text::caption(short_date(m.date)))
            .width(Length::Fixed(56.0))
            .align_x(Alignment::End),
    );

    widget::button::custom(row)
        .on_press(Message::ListClick(m.id))
        .class(row_class(selected))
        .padding([spacing.space_xs, spacing.space_s])
        .width(Length::Fill)
        .into()
}

/// A verification code found in the message, shown as a chip that copies it.
fn code_chip<'a>(m: &MessageSummary) -> Option<Element<'a, Message>> {
    let code = mail_core::parse::verification_code(&m.subject, &m.preview)?;
    Some(
        widget::button::custom(
            widget::row::with_capacity(2)
                .spacing(4)
                .align_y(Alignment::Center)
                .push(icon::from_name("dialog-password-symbolic").size(14))
                .push(widget::text::caption_heading(code.clone())),
        )
        .class(cosmic::theme::Button::Standard)
        .padding([2, 8])
        .on_press(Message::CopyCode(code))
        .into(),
    )
}

fn small_avatar<'a>(logos: Option<&Logos>, name: &str, email: &str) -> Element<'a, Message> {
    widget::container(sender_avatar(logos, name, email))
        .width(Length::Fixed(AVATAR))
        .height(Length::Fixed(AVATAR))
        .into()
}

/// Card background, with an accent outline when selected and a faint
/// accent wash when unread.
fn card_class(selected: bool, unread: bool) -> cosmic::theme::Button {
    card_style(selected, true, unread)
}

/// Compact rows stay flat; cards get a surface, border and accent outline.
fn row_class(selected: bool) -> cosmic::theme::Button {
    card_style(selected, false, false)
}

fn card_style(selected: bool, card: bool, unread: bool) -> cosmic::theme::Button {
    let style = move |hovered: bool, theme: &cosmic::Theme| {
        let cosmic = theme.cosmic();
        let component = &cosmic.background(theme.transparent).component;
        let mut s = cosmic::widget::button::Style::new();
        s.border_radius = cosmic.corner_radii.radius_m.into();
        s.text_color = Some(component.on.into());
        s.icon_color = Some(component.on.into());
        let surface: Color = if hovered {
            component.hover.into()
        } else {
            component.base.into()
        };
        let accent: Color = cosmic.accent.base.into();
        match (selected, card) {
            (true, _) => {
                // Accent-tinted surface with an accent outline.
                let tint = Color { a: 0.16, ..accent };
                let mix = |a: f32, b: f32| a * (1.0 - tint.a) + b * tint.a;
                s.background = Some(
                    Color::from_rgb(
                        mix(surface.r, tint.r),
                        mix(surface.g, tint.g),
                        mix(surface.b, tint.b),
                    )
                    .into(),
                );
                s.border_width = if card { 1.5 } else { 0.0 };
                s.border_color = accent;
            }
            (false, true) => {
                let wash = if unread { 0.07 } else { 0.0 };
                let mix = |a: f32, b: f32| a * (1.0 - wash) + b * wash;
                s.background = Some(
                    Color::from_rgb(
                        mix(surface.r, accent.r),
                        mix(surface.g, accent.g),
                        mix(surface.b, accent.b),
                    )
                    .into(),
                );
                s.border_width = 1.0;
                s.border_color = if unread {
                    Color { a: 0.45, ..accent }
                } else {
                    Color::from(cosmic.background(theme.transparent).divider)
                };
            }
            (false, false) => {
                s.background = hovered.then(|| surface.into());
            }
        }
        s
    };
    cosmic::theme::Button::Custom {
        active: Box::new(move |_, t| style(false, t)),
        disabled: Box::new(move |t| style(false, t)),
        hovered: Box::new(move |_, t| style(true, t)),
        pressed: Box::new(move |_, t| style(true, t)),
    }
}

/// A Gmail label as a small tinted pill, coloured by its name.
fn label_chip<'a>(label: &str) -> Element<'a, Message> {
    let hue = label
        .bytes()
        .fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(u32::from(b)));
    let [r, g, b] = LABEL_COLORS[hue as usize % LABEL_COLORS.len()];
    let color = Color::from_rgb8(r, g, b);
    // Nested labels ("Clients/Acme") show their last part.
    let name = label.rsplit('/').next().unwrap_or(label);
    widget::container(
        widget::text::caption(truncate(name, 16))
            .class(cosmic::theme::Text::Color(color))
            .wrapping(cosmic::iced::widget::text::Wrapping::None),
    )
    .padding([0, 6])
    .class(cosmic::theme::Container::custom(move |_| {
        cosmic::iced::widget::container::Style {
            background: Some(Color { a: 0.14, ..color }.into()),
            border: cosmic::iced::Border {
                radius: 8.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }))
    .into()
}

const LABEL_COLORS: [[u8; 3]; 6] = [
    [0x1a, 0x73, 0xe8],
    [0x18, 0x80, 0x38],
    [0xc5, 0x22, 0x1f],
    [0x8e, 0x24, 0xaa],
    [0xe3, 0x74, 0x00],
    [0x00, 0x7b, 0x83],
];

/// Replied and attachment icons, when either applies.
fn markers<'a>(m: &MessageSummary) -> Option<Element<'a, Message>> {
    if !m.answered && !m.has_attachments {
        return None;
    }
    let mut row = widget::row::with_capacity(2).spacing(2);
    if m.answered {
        row = row.push(widget::tooltip(
            icon::from_name("mail-replied-symbolic").size(14),
            widget::text::caption(fl!("replied")),
            widget::tooltip::Position::Bottom,
        ));
    }
    if m.has_attachments {
        row = row.push(widget::tooltip(
            icon::from_name("mail-attachment-symbolic").size(14),
            widget::text::caption(fl!("has-attachments")),
            widget::tooltip::Position::Bottom,
        ));
    }
    Some(row.into())
}

/// The selection-mode checkbox shown in place of the avatar.
fn picker<'a>(id: MessageId, checked: bool, size: f32) -> Element<'a, Message> {
    widget::container(widget::checkbox(checked).on_toggle(move |_| Message::ListClick(id)))
        .center(Length::Fixed(size))
        .into()
}

/// A coloured circle with the sender's initials.
/// The sender's logo when one was downloaded, otherwise [`avatar`].
pub(crate) fn sender_avatar<'a>(
    logos: Option<&Logos>,
    name: &str,
    email: &str,
) -> Element<'a, Message> {
    let logo = logos.and_then(|l| crate::logos::domain_for(email).and_then(|d| l.get(&d)));
    let Some(handle) = logo else {
        return avatar(name, email);
    };
    // On a white disc so dark and transparent icons stay visible.
    widget::container(
        widget::image(handle.clone())
            .width(Length::Fixed(AVATAR * 0.7))
            .height(Length::Fixed(AVATAR * 0.7)),
    )
    .center(Length::Fixed(AVATAR))
    .class(cosmic::theme::Container::custom(|theme| {
        cosmic::iced::widget::container::Style {
            background: Some(Color::WHITE.into()),
            border: cosmic::iced::Border {
                radius: (AVATAR / 2.0).into(),
                width: 1.0,
                color: theme.cosmic().bg_divider().into(),
            },
            ..Default::default()
        }
    }))
    .into()
}

pub(crate) fn avatar<'a>(name: &str, email: &str) -> Element<'a, Message> {
    const PALETTE: [[u8; 3]; 8] = [
        [0x3d, 0x7e, 0xd9],
        [0x2a, 0x9d, 0x8f],
        [0xe7, 0x6f, 0x51],
        [0x8e, 0x5c, 0xc4],
        [0xd6, 0x4f, 0x7a],
        [0x4c, 0x9a, 0x3f],
        [0xc2, 0x8a, 0x1e],
        [0x5a, 0x6b, 0x7d],
    ];
    let hash = email
        .to_lowercase()
        .bytes()
        .fold(0u32, |h, b| h.wrapping_mul(31).wrapping_add(b as u32));
    let [r, g, b] = PALETTE[hash as usize % PALETTE.len()];
    let color = Color::from_rgb8(r, g, b);
    widget::container(
        widget::text::heading(initials(name)).class(cosmic::theme::Text::Color(Color::WHITE)),
    )
    .center(Length::Fixed(AVATAR))
    .class(cosmic::theme::Container::custom(move |_| {
        cosmic::iced::widget::container::Style {
            background: Some(color.into()),
            border: cosmic::iced::Border {
                radius: (AVATAR / 2.0).into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }))
    .into()
}

fn initials(name: &str) -> String {
    let words: Vec<&str> = name
        .split(|c: char| c.is_whitespace() || c == '@' || c == '.')
        .filter(|w| w.chars().next().is_some_and(char::is_alphanumeric))
        .collect();
    let letters: String = match words.as_slice() {
        [] => "?".into(),
        [one] => one.chars().take(1).collect(),
        [first, .., last] => first.chars().take(1).chain(last.chars().take(1)).collect(),
    };
    letters.to_uppercase()
}

/// A small filled circle; accent coloured when `rgb` is `None`.
fn dot<'a>(rgb: Option<[u8; 3]>, size: f32) -> Element<'a, Message> {
    widget::container(widget::Space::new().width(size).height(size))
        .class(cosmic::theme::Container::custom(
            move |theme: &cosmic::Theme| {
                let color = match rgb {
                    Some([r, g, b]) => Color::from_rgb8(r, g, b),
                    None => theme.cosmic().accent.base.into(),
                };
                cosmic::iced::widget::container::Style {
                    background: Some(color.into()),
                    border: cosmic::iced::Border {
                        radius: (size / 2.0).into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }
            },
        ))
        .into()
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_owned();
    }
    let mut out: String = s.chars().take(max).collect();
    out.truncate(out.trim_end().len());
    out.push('…');
    out
}

fn short_date(date: chrono::DateTime<Utc>) -> String {
    let local = date.with_timezone(&Local);
    let now = Local::now();
    if local.date_naive() == now.date_naive() {
        local.format("%H:%M").to_string()
    } else if (now.date_naive() - local.date_naive()).num_days() < 7 {
        local.format("%a").to_string()
    } else {
        local.format("%b %-d").to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initials_from_names_and_addresses() {
        assert_eq!(initials("Ada Lovelace"), "AL");
        assert_eq!(initials("WeWork"), "W");
        assert_eq!(initials("noreply@wework.com"), "NC");
        assert_eq!(initials("John Q. Public"), "JP");
        assert_eq!(initials(""), "?");
    }

    #[test]
    fn truncates_on_char_boundary() {
        assert_eq!(truncate("héllo wörld", 6), "héllo…");
        assert_eq!(truncate("short", 10), "short");
    }
}
