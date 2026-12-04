// SPDX-License-Identifier: GPL-3.0-only

//! The settings drawer, in tabs: General, Notifications, Mail & privacy and
//! Accounts, so each fits without a long scroll.

use super::*;

/// The settings drawer's tabs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTab {
    #[default]
    General,
    Notifications,
    Privacy,
    Accounts,
    Shortcuts,
    About,
}

impl SettingsTab {
    const ALL: [Self; 6] = [
        Self::General,
        Self::Notifications,
        Self::Privacy,
        Self::Accounts,
        Self::Shortcuts,
        Self::About,
    ];

    fn label(self) -> String {
        match self {
            Self::General => fl!("settings-general"),
            Self::Notifications => fl!("notifications"),
            Self::Privacy => fl!("settings-privacy"),
            Self::Accounts => fl!("accounts"),
            Self::Shortcuts => fl!("keyboard-shortcuts"),
            Self::About => fl!("about"),
        }
    }
}

impl App {
    pub(super) fn settings_view(&self) -> Element<'_, Message> {
        let tab = self.settings_tab;
        let page: Element<'_, Message> = match tab {
            SettingsTab::General => self.general_settings(),
            SettingsTab::Notifications => self.notification_settings(),
            SettingsTab::Privacy => self.privacy_settings(),
            SettingsTab::Accounts => self.account_settings(),
            SettingsTab::Shortcuts => shortcuts_list(),
            SettingsTab::About => {
                widget::about(&self.about, |url| Message::OpenLink(url.to_owned()))
            }
        };
        widget::column::with_capacity(2)
            .spacing(cosmic::theme::spacing().space_m)
            .push(
                // Buttons sized to their labels (a segmented control squeezes
                // them to equal widths and cuts long names), wrapping when
                // space is short. They stay put; the page below scrolls.
                widget::flex_row(
                    SettingsTab::ALL
                        .into_iter()
                        .map(|t| {
                            let button = if t == tab {
                                widget::button::suggested(t.label())
                            } else {
                                widget::button::text(t.label())
                            };
                            button.on_press(Message::SettingsTab(t)).into()
                        })
                        .collect(),
                )
                .row_spacing(cosmic::theme::spacing().space_xxs)
                .column_spacing(cosmic::theme::spacing().space_xxs),
            )
            .push(widget::scrollable(page).height(Length::Fixed(460.0)))
            .into()
    }

    fn general_settings(&self) -> Element<'_, Message> {
        widget::settings::section()
            .title(fl!("appearance"))
            .add(widget::settings::item(
                fl!("compact-list"),
                widget::toggler(self.settings.compact_list).on_toggle(Message::SetCompactList),
            ))
            .add(widget::settings::item(
                fl!("chat-view"),
                widget::toggler(self.settings.chat_view).on_toggle(Message::SetChatView),
            ))
            .add(widget::settings::item(
                fl!("composer-window"),
                widget::toggler(self.settings.composer_window)
                    .on_toggle(Message::SetComposerWindow),
            ))
            .add(widget::settings::item(
                fl!("email-theme"),
                widget::dropdown(
                    &self.email_theme_labels,
                    crate::settings::EmailTheme::ALL
                        .iter()
                        .position(|t| *t == self.settings.email_theme),
                    Message::SetEmailTheme,
                ),
            ))
            .into()
    }

    fn notification_settings(&self) -> Element<'_, Message> {
        let mut section = widget::settings::section()
            .add(widget::settings::item(
                fl!("show-notifications"),
                widget::toggler(self.settings.notifications).on_toggle(Message::SetNotifications),
            ))
            .add(widget::settings::item(
                fl!("notification-sound"),
                widget::toggler(self.settings.notification_sound)
                    .on_toggle(Message::SetNotificationSound),
            ));
        // The user's own folders (Gmail labels), folded into one row; the
        // inboxes always notify.
        let several = self.accounts.len() > 1;
        let folders: Vec<(&Account, &Folder)> = self
            .accounts
            .iter()
            .flat_map(|a| {
                self.folders
                    .get(&a.id)
                    .into_iter()
                    .flatten()
                    .filter(|f| f.role.is_none())
                    .map(move |f| (a, f))
            })
            .collect();
        if !folders.is_empty() {
            let on = folders
                .iter()
                .filter(|(_, f)| self.settings.notify_folders.contains(&f.id))
                .count();
            section = section.add(
                widget::settings::item::builder(fl!("notify-folders"))
                    .description(fl!("notify-folders-count", on = on, all = folders.len()))
                    .control(
                        widget::button::icon(icon::from_name(if self.notify_folders_open {
                            "go-up-symbolic"
                        } else {
                            "go-down-symbolic"
                        }))
                        .on_press(Message::ToggleNotifyFolders),
                    ),
            );
            if self.notify_folders_open {
                for (account, folder) in folders {
                    let label = sidebar::folder_label(folder);
                    let label = if several {
                        fl!(
                            "notify-folder-in-account",
                            folder = label,
                            account = account.config.email.clone()
                        )
                    } else {
                        label
                    };
                    let id = folder.id;
                    section = section.add(widget::settings::item(
                        label,
                        widget::toggler(self.settings.notify_folders.contains(&id))
                            .on_toggle_maybe(
                                self.settings
                                    .notifications
                                    .then_some(move |on| Message::SetNotifyFolder(id, on)),
                            ),
                    ));
                }
            }
        }
        section.into()
    }

    fn privacy_settings(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let trusted =
            self.settings.trusted_image_senders.len() + self.settings.trusted_image_domains.len();
        widget::column::with_capacity(3)
            .spacing(spacing.space_m)
            .push(
                widget::settings::section()
                    .title(fl!("background"))
                    .add(widget::settings::item(
                        fl!("run-in-background"),
                        widget::toggler(self.settings.run_in_background)
                            .on_toggle(Message::SetRunInBackground),
                    ))
                    .add(widget::settings::item(
                        fl!("start-at-login"),
                        // Starting hidden only makes sense when the app runs on.
                        widget::toggler(crate::background::starts_at_login()).on_toggle_maybe(
                            self.settings
                                .run_in_background
                                .then_some(Message::SetStartAtLogin),
                        ),
                    ))
                    .add(
                        widget::settings::item::builder(fl!("full-history"))
                            .description(fl!("full-history-hint"))
                            .toggler(self.settings.full_history, Message::SetFullHistory),
                    ),
            )
            .push(
                widget::settings::section()
                    .title(fl!("privacy"))
                    .add(
                        widget::settings::item::builder(fl!("sender-logos"))
                            .description(fl!("sender-logos-hint"))
                            .toggler(self.settings.sender_logos, Message::SetSenderLogos),
                    )
                    .add(widget::settings::flex_item(
                        fl!("trusted-senders", count = trusted),
                        widget::button::standard(fl!("forget-all"))
                            .on_press_maybe((trusted > 0).then_some(Message::ForgetTrustedImages)),
                    )),
            )
            .push(
                widget::settings::section()
                    .title(fl!("encryption-keys"))
                    .add(
                        widget::settings::item::builder(fl!("import-key-title"))
                            .description(fl!("encryption-keys-hint"))
                            .control(
                                widget::button::standard(fl!("import-key"))
                                    .on_press(Message::ImportKey),
                            ),
                    ),
            )
            .into()
    }

    fn account_settings(&self) -> Element<'_, Message> {
        let spacing = cosmic::theme::spacing();
        let accounts = self.accounts.iter().fold(
            widget::settings::section().title(fl!("accounts")),
            |section, account| {
                section.add(widget::settings::flex_item(
                    format!("{} — {}", account.title(), account.config.email),
                    widget::button::standard(fl!("edit"))
                        .on_press(Message::EditAccount(account.id)),
                ))
            },
        );
        let mut signature = widget::settings::section().title(fl!("signature"));
        if self.accounts.len() > 1 {
            signature = signature.add(widget::settings::item(
                fl!("account"),
                widget::dropdown(
                    &self.account_labels,
                    Some(self.signature_account),
                    Message::SignatureAccount,
                ),
            ));
        }
        let signature = signature
            .add(
                cosmic::iced::widget::text_editor(&self.signature_editor)
                    .on_action(Message::SignatureEdit)
                    .placeholder(fl!("signature-placeholder"))
                    .padding(cosmic::theme::spacing().space_xs)
                    .height(Length::Fixed(110.0))
                    .class(cosmic::theme::iced::TextEditor::Custom(Box::new(
                        field_style,
                    ))),
            )
            .add(widget::settings::item_row(vec![
                widget::space::horizontal().into(),
                widget::button::standard(fl!("save"))
                    .on_press(Message::SaveSignature)
                    .into(),
            ]));
        widget::column::with_capacity(2)
            .spacing(spacing.space_m)
            .push(accounts)
            .push(signature)
            .into()
    }
}

/// A text box in COSMIC's style: rounded, a thin border that takes the
/// accent colour while typing.
fn field_style(
    theme: &cosmic::Theme,
    status: cosmic::iced::widget::text_editor::Status,
) -> cosmic::iced::widget::text_editor::Style {
    use cosmic::iced::widget::text_editor::Status;
    let cosmic = theme.cosmic();
    let container = cosmic.background(theme.transparent);
    let on: cosmic::iced::Color = container.component.on.into();
    let border = match status {
        Status::Focused { .. } => cosmic::iced::Color::from(cosmic.accent.base),
        Status::Hovered => cosmic::iced::Color { a: 0.6, ..on },
        _ => cosmic::iced::Color::from(container.divider),
    };
    cosmic::iced::widget::text_editor::Style {
        background: cosmic::iced::Color::from(container.base).into(),
        border: cosmic::iced::Border {
            radius: cosmic.corner_radii.radius_s.into(),
            width: 1.0,
            color: border,
        },
        placeholder: cosmic::iced::Color { a: 0.55, ..on },
        value: on,
        selection: cosmic.accent.base.into(),
    }
}

impl App {
    /// Settings as a centred dialog, or the account form (adding or editing
    /// an account) in its place; Settings is back once the form closes.
    pub(super) fn settings_dialog(&self) -> Option<Element<'_, Message>> {
        if let Some(form) = &self.form {
            return Some(account_form_dialog(form));
        }
        if !self.settings_open {
            return None;
        }
        Some(
            widget::dialog()
                .title(fl!("settings"))
                .control(self.settings_view())
                .primary_action(
                    widget::button::suggested(fl!("close")).on_press(Message::CloseSettings),
                )
                .into(),
        )
    }
}

/// Keyboard shortcuts, for the Settings tab: a table per group, each row
/// an action and its keys.
fn shortcuts_list<'a>() -> Element<'a, Message> {
    let (mut mail, composer) = crate::shortcuts::help_rows();
    mail.extend([
        ("Ctrl/Shift+click".to_owned(), fl!("select-all")),
        ("Esc".to_owned(), fl!("close")),
    ]);
    let table = |title: String, rows: Vec<(String, String)>| {
        let mut section = widget::settings::section().title(title);
        for (keys, what) in rows {
            // "J, ↓": one key cap each.
            let mut cell = widget::row::with_capacity(2)
                .spacing(cosmic::theme::spacing().space_xxs)
                .align_y(Alignment::Center);
            for cap in keys.split(", ") {
                cell = cell.push(key_cap(cap.to_owned()));
            }
            section = section.add(widget::settings::item(what, cell));
        }
        section
    };
    widget::column::with_capacity(2)
        .spacing(cosmic::theme::spacing().space_m)
        .push(table(fl!("shortcuts-mail"), mail))
        .push(table(fl!("shortcut-while-writing"), composer))
        .into()
}

/// A key drawn as a small key cap.
fn key_cap<'a>(text: String) -> Element<'a, Message> {
    widget::container(widget::text::caption(text).font(cosmic::font::mono()))
        .padding([2, 6])
        .class(cosmic::theme::Container::custom(|theme| {
            let cosmic = theme.cosmic();
            cosmic::iced::widget::container::Style {
                background: Some(cosmic::iced::Color::from(cosmic.bg_component_color()).into()),
                border: cosmic::iced::Border {
                    radius: 4.0.into(),
                    width: 1.0,
                    color: cosmic.bg_divider().into(),
                },
                ..Default::default()
            }
        }))
        .into()
}

/// Adding or editing an account, as a centred dialog.
fn account_form_dialog(form: &Form) -> Element<'_, Message> {
    let connect = if form.busy && form.uses_browser() {
        widget::button::suggested(fl!("waiting-for-browser"))
    } else if form.busy {
        widget::button::suggested(fl!("connecting"))
    } else if form.lookup == add_account::Lookup::Searching {
        widget::button::suggested(form.connect_label())
    } else {
        widget::button::suggested(form.connect_label()).on_press(Message::SubmitAccount)
    };
    widget::dialog()
        .title(if form.editing.is_some() {
            fl!("edit-account")
        } else {
            fl!("add-account")
        })
        .control(widget::scrollable(form.view().map(Message::Form)).height(Length::Fixed(460.0)))
        .primary_action(connect)
        .secondary_action(
            widget::button::standard(fl!("cancel")).on_press(Message::CloseAccountForm),
        )
        .into()
}
