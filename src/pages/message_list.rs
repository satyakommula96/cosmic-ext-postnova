// SPDX-License-Identifier: GPL-3.0-only

//! The message list: one card per message.

use chrono::{Local, Utc};
use cosmic::iced::{Alignment, Color, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, icon};
use mail_core::models::{Account, MessageId, MessageSummary};

use crate::app::Message;
use crate::fl;

const AVATAR: f32 = 32.0;
const PREVIEW_CHARS: usize = 60;
const SUBJECT_CHARS: usize = 48;

pub fn view<'a>(
    messages: &'a [MessageSummary],
    selected: Option<MessageId>,
    accounts: &'a [Account],
    show_account: bool,
    searching: bool,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();

    if messages.is_empty() {
        return widget::container(widget::text::body(if searching {
            fl!("no-results")
        } else {
            fl!("no-messages")
        }))
        .center(Length::Fill)
        .into();
    }

    let cards = messages.iter().map(|m| {
        let account_color = show_account
            .then(|| accounts.iter().find(|a| a.id == m.account_id))
            .flatten()
            .map(|a| a.color);
        card(m, selected == Some(m.id), account_color)
    });

    widget::scrollable(
        widget::column::with_children(cards)
            .spacing(spacing.space_xxs)
            .padding([spacing.space_xxs, spacing.space_xs]),
    )
    .height(Length::Fill)
    .into()
}

fn card<'a>(
    m: &'a MessageSummary,
    selected: bool,
    account_color: Option<[u8; 3]>,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();

    let sender = if m.unread {
        widget::text::heading(m.from.display())
    } else {
        widget::text::body(m.from.display())
    };
    let mut top = widget::row::with_capacity(5)
        .spacing(spacing.space_xxs)
        .align_y(Alignment::Center);
    if m.unread {
        top = top.push(dot(None, 8.0));
    }
    top = top.push(sender.width(Length::Fill));
    if m.flagged {
        top = top.push(icon::from_name("starred-symbolic").size(14));
    }
    if m.thread_count > 1 {
        top = top.push(
            widget::container(widget::text::caption(m.thread_count.to_string()))
                .padding([0, 6])
                .class(cosmic::theme::Container::Secondary),
        );
    }
    if let Some(rgb) = account_color {
        top = top.push(dot(Some(rgb), 8.0));
    }
    top = top.push(widget::text::caption(short_date(m.date)));

    let subject = if m.subject.is_empty() {
        fl!("no-subject")
    } else {
        truncate(&m.subject, SUBJECT_CHARS)
    };
    let subject = if m.unread {
        widget::text::heading(subject)
    } else {
        widget::text::body(subject)
    };

    let mut text = widget::column::with_capacity(3)
        .spacing(spacing.space_xxxs)
        .width(Length::Fill)
        .push(top)
        .push(subject);
    if !m.preview.is_empty() {
        text = text.push(widget::text::caption(truncate(&m.preview, PREVIEW_CHARS)));
    }

    let content = widget::row::with_capacity(2)
        .spacing(spacing.space_xs)
        .align_y(Alignment::Center)
        .push(avatar(m.from.display(), &m.from.email))
        .push(text);

    widget::button::custom(content)
        .on_press(Message::Open(m.id))
        .class(card_class(selected))
        .padding([spacing.space_xs, spacing.space_s])
        .width(Length::Fill)
        .into()
}

/// Card background, with an accent outline when selected.
fn card_class(selected: bool) -> cosmic::theme::Button {
    let style = move |hovered: bool, theme: &cosmic::Theme| {
        let cosmic = theme.cosmic();
        let component = &cosmic.background(theme.transparent).component;
        let mut s = cosmic::widget::button::Style::new();
        s.border_radius = cosmic.corner_radii.radius_m.into();
        s.text_color = Some(component.on.into());
        s.icon_color = Some(component.on.into());
        let base: Color = if hovered {
            component.hover.into()
        } else {
            component.base.into()
        };
        if selected {
            let mut tint: Color = cosmic.accent.base.into();
            tint.a = 0.14;
            s.background = Some(blend(base, tint).into());
            s.border_width = 1.5;
            s.border_color = cosmic.accent.base.into();
        } else {
            s.background = Some(base.into());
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

fn blend(under: Color, over: Color) -> Color {
    let a = over.a;
    Color::from_rgba(
        under.r * (1.0 - a) + over.r * a,
        under.g * (1.0 - a) + over.g * a,
        under.b * (1.0 - a) + over.b * a,
        under.a,
    )
}

/// A coloured circle with the sender's initials.
fn avatar<'a>(name: &str, email: &str) -> Element<'a, Message> {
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
