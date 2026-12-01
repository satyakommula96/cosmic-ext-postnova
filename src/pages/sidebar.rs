// SPDX-License-Identifier: GPL-3.0-only

//! The folder sidebar: a compose button, a folder filter, combined folders
//! across all accounts, and each account's own folders.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;

use cosmic::iced::{Alignment, Color, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, icon};
use mail_core::models::{Account, AccountId, Folder, FolderId, FolderRole};

use crate::app::{ComposeKind, Message};
use crate::fl;

/// What the message list shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Mailbox {
    /// Folders with this role, across all accounts.
    Combined(FolderRole),
    /// Flagged messages across all accounts.
    Starred,
    Folder(FolderId),
}

pub struct SidebarData<'a> {
    pub accounts: &'a [Account],
    pub folders: &'a HashMap<AccountId, Vec<Folder>>,
    pub starred: u32,
    pub active: Mailbox,
    pub collapsed: &'a HashSet<AccountId>,
    pub filter: &'a str,
    pub account_menu: Option<AccountId>,
    /// Current sidebar width, to shorten long names to fit.
    pub width: f32,
    /// Messages waiting in the outbox.
    pub queued: usize,
}

const COMBINED: [FolderRole; 6] = [
    FolderRole::Inbox,
    FolderRole::Sent,
    FolderRole::Archive,
    FolderRole::Junk,
    FolderRole::Trash,
    FolderRole::Drafts,
];

pub fn view<'a>(d: SidebarData<'a>) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let filter = d.filter.trim().to_lowercase();
    let matches = |label: &str| filter.is_empty() || label.to_lowercase().contains(&filter);

    let compose = widget::button::custom(
        widget::row::with_capacity(2)
            .spacing(spacing.space_xs)
            .align_y(Alignment::Center)
            .push(icon::from_name("mail-message-new-symbolic").size(18))
            .push(widget::text::heading(fl!("new-message"))),
    )
    .class(cosmic::theme::Button::Suggested)
    .padding([spacing.space_xs, spacing.space_s])
    .width(Length::Fill)
    .on_press(Message::Compose(ComposeKind::New));
    let mut find = widget::text_input::search_input(fl!("find-folder"), d.filter)
        .on_input(Message::FolderFilter);
    if !d.filter.is_empty() {
        find = find.on_clear(Message::FolderFilter(String::new()));
    }

    let mut list = widget::column::with_capacity(32).spacing(2);

    // Combined folders, when there is more than one account to combine.
    if d.accounts.len() > 1 {
        list = list.push(section_title(fl!("all-accounts"), None));
        for role in COMBINED {
            let label = role_label(role);
            if !matches(&label) {
                continue;
            }
            let unread = if role == FolderRole::Inbox || role == FolderRole::Junk {
                d.folders
                    .values()
                    .flatten()
                    .filter(|f| f.role == Some(role))
                    .map(|f| f.unread)
                    .sum()
            } else {
                0
            };
            let row = folder_row(
                role_icon(Some(role)),
                role_color(Some(role)),
                label,
                unread,
                d.active == Mailbox::Combined(role),
                Mailbox::Combined(role),
                0,
            );
            list = list.push(row);
            if role == FolderRole::Inbox && matches(&fl!("starred")) {
                list = list.push(starred_row(&d, 0));
            }
        }
    }

    list = list.push(section_title(
        fl!("accounts"),
        Some(
            widget::button::icon(icon::from_name("list-add-symbolic"))
                .tooltip(fl!("add-account"))
                .on_press(Message::OpenAddAccount)
                .into(),
        ),
    ));
    for account in d.accounts {
        let collapsed = d.collapsed.contains(&account.id) && filter.is_empty();
        list = list.push(account_row(
            account,
            collapsed,
            d.account_menu == Some(account.id),
            d.width,
        ));
        if d.account_menu == Some(account.id) {
            list = list
                .push(menu_row(
                    "view-refresh-symbolic",
                    fl!("refresh"),
                    Message::SyncAccount(account.id),
                ))
                .push(menu_row(
                    "pencil-symbolic",
                    fl!("edit-account"),
                    Message::EditAccount(account.id),
                ))
                .push(menu_row(
                    "user-trash-symbolic",
                    fl!("remove-account"),
                    Message::AskRemoveAccount(account.id),
                ));
        }
        if collapsed {
            continue;
        }
        let single = d.accounts.len() == 1;
        for folder in d.folders.get(&account.id).into_iter().flatten() {
            let label = folder_label(folder);
            if !matches(&label) {
                continue;
            }
            list = list.push(folder_row(
                role_icon(folder.role),
                role_color(folder.role),
                label,
                folder.unread,
                d.active == Mailbox::Folder(folder.id),
                Mailbox::Folder(folder.id),
                1,
            ));
            // With one account there is no combined section; keep Starred handy.
            if single && folder.role == Some(FolderRole::Inbox) && matches(&fl!("starred")) {
                list = list.push(starred_row(&d, 1));
            }
        }
    }

    let settings = widget::button::custom(
        widget::row::with_capacity(2)
            .spacing(spacing.space_s)
            .align_y(Alignment::Center)
            .push(icon::from_name("preferences-system-symbolic").size(16))
            .push(widget::text::body(fl!("settings"))),
    )
    .class(row_class(false))
    .padding([spacing.space_xxs, spacing.space_s])
    .width(Length::Fill)
    .on_press(Message::OpenSettings);
    // Shown while messages wait to be sent.
    let outbox = (d.queued > 0).then(|| {
        widget::button::custom(
            widget::row::with_capacity(3)
                .spacing(spacing.space_s)
                .align_y(Alignment::Center)
                .push(icon::from_name("mail-folder-outbox-symbolic").size(16))
                .push(widget::text::body(fl!("outbox")))
                .push(widget::space::horizontal())
                .push(widget::text::caption(d.queued.to_string())),
        )
        .class(row_class(false))
        .padding([spacing.space_xxs, spacing.space_s])
        .width(Length::Fill)
        .on_press(Message::OpenOutbox)
    });
    // The app keeps running when its window closes; this ends it.
    let quit = widget::button::custom(
        widget::row::with_capacity(2)
            .spacing(spacing.space_s)
            .align_y(Alignment::Center)
            .push(icon::from_name("application-exit-symbolic").size(16))
            .push(widget::text::body(fl!("quit")))
            .push(widget::space::horizontal())
            .push(widget::text::caption("Ctrl+Q")),
    )
    .class(row_class(false))
    .padding([spacing.space_xxs, spacing.space_s])
    .width(Length::Fill)
    .on_press(Message::Quit);

    widget::column::with_capacity(6)
        .spacing(spacing.space_s)
        .padding([spacing.space_s, spacing.space_s])
        .push(compose)
        .push(find)
        .push(widget::scrollable(list.padding([0, spacing.space_s, 0, 0])).height(Length::Fill))
        .push(
            widget::column::with_capacity(3)
                .spacing(spacing.space_xxxs)
                .push_maybe(outbox)
                .push(settings)
                .push(quit),
        )
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

fn starred_row<'a>(d: &SidebarData<'a>, indent: u16) -> Element<'a, Message> {
    folder_row(
        "starred-symbolic",
        Some(Color::from_rgb8(0xe5, 0xa5, 0x0a)),
        fl!("starred"),
        d.starred,
        d.active == Mailbox::Starred,
        Mailbox::Starred,
        indent,
    )
}

fn section_title<'a>(title: String, action: Option<Element<'a, Message>>) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let mut row = widget::row::with_capacity(2)
        .align_y(Alignment::Center)
        .padding([
            spacing.space_s,
            spacing.space_xs,
            spacing.space_xxs,
            spacing.space_xs,
        ])
        .push(widget::text::caption_heading(title.to_uppercase()).width(Length::Fill));
    if let Some(action) = action {
        row = row.push(action);
    }
    row.into()
}

fn account_row<'a>(
    account: &'a Account,
    collapsed: bool,
    menu_open: bool,
    width: f32,
) -> Element<'a, Message> {
    // Room left for the text beside the chevron, avatar and menu button,
    // in characters of caption text (about 6.5 px each).
    let fits = ((width - 120.0) / 6.5).max(10.0) as usize;
    let spacing = cosmic::theme::spacing();
    let [r, g, b] = account.color;
    let initials: String = account
        .title()
        .split_whitespace()
        .filter_map(|w| w.chars().next())
        .take(2)
        .collect::<String>()
        .to_uppercase();
    let avatar = widget::container(
        widget::text::caption_heading(if initials.is_empty() {
            "?".into()
        } else {
            initials
        })
        .class(cosmic::theme::Text::Color(Color::WHITE)),
    )
    .center(Length::Fixed(30.0))
    .class(cosmic::theme::Container::custom(move |_| {
        cosmic::iced::widget::container::Style {
            background: Some(Color::from_rgb8(r, g, b).into()),
            border: cosmic::iced::Border {
                radius: 15.0.into(),
                ..Default::default()
            },
            ..Default::default()
        }
    }));
    let names = widget::column::with_capacity(2)
        .push(
            widget::text::heading(ellipsize(account.title(), fits * 5 / 6))
                .wrapping(cosmic::iced::widget::text::Wrapping::None),
        )
        .push(
            // Full address; it may break after the "@" onto a second line.
            widget::text::caption(account.config.email.replacen('@', "@\u{200B}", 1))
                .wrapping(cosmic::iced::widget::text::Wrapping::Word),
        )
        .width(Length::Fill);

    let chevron = icon::from_name(if collapsed {
        "pan-end-symbolic"
    } else {
        "pan-down-symbolic"
    })
    .size(16);
    let content = widget::row::with_capacity(4)
        .spacing(spacing.space_xs)
        .align_y(Alignment::Center)
        .push(chevron)
        .push(avatar)
        .push(names)
        .push(
            widget::button::icon(icon::from_name("view-more-horizontal-symbolic"))
                .selected(menu_open)
                .on_press(Message::ToggleAccountMenu(account.id)),
        );
    widget::button::custom(content)
        .class(row_class(false))
        .padding([spacing.space_xxs, spacing.space_xxs])
        .width(Length::Fill)
        .on_press(Message::ToggleAccount(account.id))
        .into()
}

fn folder_row<'a>(
    icon_name: &'static str,
    color: Option<Color>,
    label: String,
    count: u32,
    selected: bool,
    target: Mailbox,
    indent: u16,
) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    let mut glyph = icon::from_name(icon_name).size(18).icon();
    if let Some(color) = color {
        glyph = glyph.class(cosmic::theme::Svg::Custom(Rc::new(move |_| {
            cosmic::iced::widget::svg::Style { color: Some(color) }
        })));
    }
    let mut row = widget::row::with_capacity(3)
        .spacing(spacing.space_s)
        .align_y(Alignment::Center)
        .push(glyph)
        .push(
            if selected {
                widget::text::heading(label)
            } else {
                widget::text::body(label)
            }
            .width(Length::Fill),
        );
    if count > 0 {
        row = row.push(pill(count, selected));
    }
    widget::button::custom(row)
        .class(row_class(selected))
        .padding([
            spacing.space_xxs + 2,
            spacing.space_s,
            spacing.space_xxs + 2,
            spacing.space_s + indent * 16,
        ])
        .width(Length::Fill)
        .on_press(Message::SelectMailbox(target))
        .into()
}

/// A rounded unread-count badge.
fn pill<'a>(count: u32, selected: bool) -> Element<'a, Message> {
    widget::container(widget::text::caption_heading(count.to_string()))
        .padding([0, 8])
        .class(cosmic::theme::Container::custom(
            move |theme: &cosmic::Theme| {
                let cosmic = theme.cosmic();
                let (bg, fg): (Color, Color) = if selected {
                    (cosmic.accent.base.into(), cosmic.accent.on.into())
                } else {
                    let on: Color = cosmic.background(theme.transparent).component.on.into();
                    (Color { a: 0.10, ..on }, on)
                };
                cosmic::iced::widget::container::Style {
                    background: Some(bg.into()),
                    text_color: Some(fg),
                    border: cosmic::iced::Border {
                        radius: 10.0.into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }
            },
        ))
        .into()
}

/// Sidebar row: transparent, soft accent when selected.
fn row_class(selected: bool) -> cosmic::theme::Button {
    let style = move |hovered: bool, theme: &cosmic::Theme| {
        let cosmic = theme.cosmic();
        let component = &cosmic.background(theme.transparent).component;
        let mut s = cosmic::widget::button::Style::new();
        s.border_radius = cosmic.corner_radii.radius_s.into();
        s.text_color = Some(component.on.into());
        s.icon_color = Some(component.on.into());
        if selected {
            let mut tint: Color = cosmic.accent.base.into();
            tint.a = 0.16;
            s.background = Some(tint.into());
            s.text_color = Some(cosmic.accent_text_color().into());
        } else if hovered {
            s.background = Some(Color::from(component.hover).into());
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

pub fn role_label(role: FolderRole) -> String {
    match role {
        FolderRole::Inbox => fl!("folder-inbox"),
        FolderRole::Drafts => fl!("folder-drafts"),
        FolderRole::Sent => fl!("folder-sent"),
        FolderRole::Archive => fl!("folder-archive"),
        FolderRole::Junk => fl!("folder-junk"),
        FolderRole::Trash => fl!("folder-trash"),
    }
}

pub fn folder_label(folder: &Folder) -> String {
    folder
        .role
        .map(role_label)
        .unwrap_or_else(|| folder.name.clone())
}

fn role_icon(role: Option<FolderRole>) -> &'static str {
    match role {
        Some(FolderRole::Inbox) => "mail-folder-inbox-symbolic",
        Some(FolderRole::Drafts) => "pencil-symbolic",
        Some(FolderRole::Sent) => "mail-send-symbolic",
        Some(FolderRole::Archive) => "mail-archive-symbolic",
        Some(FolderRole::Junk) => "mail-mark-junk-symbolic",
        Some(FolderRole::Trash) => "user-trash-symbolic",
        None => "folder-symbolic",
    }
}

fn role_color(role: Option<FolderRole>) -> Option<Color> {
    let rgb = |r, g, b| Some(Color::from_rgb8(r, g, b));
    match role {
        Some(FolderRole::Inbox) => rgb(0x35, 0x84, 0xe4),
        Some(FolderRole::Drafts) => rgb(0xc0, 0x61, 0xcb),
        Some(FolderRole::Sent) => rgb(0x1c, 0x9b, 0xd8),
        Some(FolderRole::Archive) => rgb(0x91, 0x41, 0xac),
        Some(FolderRole::Junk) => rgb(0xe5, 0x8e, 0x0a),
        Some(FolderRole::Trash) => rgb(0xe0, 0x1b, 0x24),
        None => None,
    }
}

/// A compact menu entry under an account.
fn menu_row<'a>(icon_name: &'static str, label: String, msg: Message) -> Element<'a, Message> {
    let spacing = cosmic::theme::spacing();
    widget::button::custom(
        widget::row::with_capacity(2)
            .spacing(spacing.space_s)
            .align_y(Alignment::Center)
            .push(icon::from_name(icon_name).size(16))
            .push(widget::text::body(label)),
    )
    .class(row_class(false))
    .padding([spacing.space_xxs, spacing.space_s, spacing.space_xxs, 44])
    .width(Length::Fill)
    .on_press(msg)
    .into()
}

/// Shortens text to `max` characters with an ellipsis.
fn ellipsize(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}
