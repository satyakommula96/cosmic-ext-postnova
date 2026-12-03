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
}

impl SettingsTab {
    const ALL: [Self; 4] = [
        Self::General,
        Self::Notifications,
        Self::Privacy,
        Self::Accounts,
    ];

    fn label(self) -> String {
        match self {
            Self::General => fl!("settings-general"),
            Self::Notifications => fl!("notifications"),
            Self::Privacy => fl!("settings-privacy"),
            Self::Accounts => fl!("accounts"),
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
        };
        widget::column::with_capacity(2)
            .spacing(cosmic::theme::spacing().space_m)
            .push(
                // Buttons sized to their labels (a segmented control squeezes
                // them to equal widths and cuts long names), wrapping when
                // the drawer is narrow.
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
            .push(page)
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
