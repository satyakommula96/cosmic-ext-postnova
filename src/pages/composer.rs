// SPDX-License-Identifier: GPL-3.0-only

//! Writing a message: new, reply, reply all or forward. Plain text for now;
//! the rich-text editor comes later.

use cosmic::iced::widget::text_editor;
use cosmic::iced::{Alignment, Length};
use cosmic::prelude::*;
use cosmic::widget::{self, icon};
use mail_core::compose::{self, Draft};
use mail_core::models::{Account, AccountId, Outgoing};

use crate::fl;

#[derive(Debug, Clone)]
pub enum Msg {
    Account(usize),
    To(String),
    Cc(String),
    Bcc(String),
    ShowCc,
    Subject(String),
    Edit(text_editor::Action),
    Send,
    Discard,
    SaveDraft,
}

/// One header line of the composer: label, borderless input, extras.
fn field_row<'a>(name: String, input: Element<'a, Msg>) -> widget::Row<'a, Msg, cosmic::Theme> {
    let spacing = cosmic::theme::spacing();
    widget::row::with_capacity(3)
        .spacing(spacing.space_s)
        .align_y(Alignment::Center)
        .padding([spacing.space_xxs, spacing.space_m])
        .push(widget::text::body(name).width(Length::Fixed(64.0)))
        .push(input)
}

fn input<'a>(placeholder: String, value: &'a str, msg: fn(String) -> Msg) -> Element<'a, Msg> {
    widget::text_input(placeholder, value)
        .on_input(msg)
        .style(cosmic::theme::TextInput::Inline)
        .width(Length::Fill)
        .into()
}

/// The editor without a frame; the card around it is the frame.
fn editor_style(theme: &cosmic::Theme, _status: text_editor::Status) -> text_editor::Style {
    let cosmic = theme.cosmic();
    let on: cosmic::iced::Color = cosmic.background(theme.transparent).component.on.into();
    text_editor::Style {
        background: cosmic::iced::Color::TRANSPARENT.into(),
        border: cosmic::iced::Border::default(),
        placeholder: cosmic::iced::Color { a: 0.55, ..on },
        value: on,
        selection: cosmic.accent.base.into(),
    }
}

pub struct Composer {
    title: String,
    account_ids: Vec<AccountId>,
    account_labels: Vec<String>,
    account: usize,
    to: String,
    cc: String,
    bcc: String,
    show_cc: bool,
    subject: String,
    body: text_editor::Content,
    in_reply_to: Option<String>,
    references: Vec<String>,
    pub sending: bool,
    pub error: Option<String>,
    /// Message-ID of this message's draft; stable so saving replaces it.
    pub draft_id: String,
    /// When the draft was last saved to the server.
    pub saved_at: Option<chrono::DateTime<chrono::Local>>,
    /// Edited since the last save.
    pub dirty: bool,
    pub saving: bool,
}

impl Composer {
    /// A composer for `draft`, sending from `from` (or the first account).
    pub fn new(title: String, accounts: &[Account], from: Option<AccountId>, draft: Draft) -> Self {
        let account = from
            .and_then(|id| accounts.iter().position(|a| a.id == id))
            .unwrap_or(0);
        Self {
            title,
            account_ids: accounts.iter().map(|a| a.id).collect(),
            account_labels: accounts
                .iter()
                .map(|a| format!("{} <{}>", a.config.name, a.config.email))
                .collect(),
            account,
            show_cc: !draft.cc.is_empty(),
            to: compose::format_addresses(&draft.to),
            cc: compose::format_addresses(&draft.cc),
            bcc: String::new(),
            subject: draft.subject,
            body: text_editor::Content::with_text(&draft.body),
            in_reply_to: draft.in_reply_to,
            references: draft.references,
            sending: false,
            error: None,
            draft_id: new_draft_id(
                accounts
                    .get(account)
                    .map(|a| a.config.email.as_str())
                    .unwrap_or("localhost"),
            ),
            saved_at: None,
            dirty: false,
            saving: false,
        }
    }

    /// Reopens a saved draft: saving again replaces it.
    pub fn from_saved(
        accounts: &[Account],
        from: AccountId,
        draft: Draft,
        draft_id: String,
    ) -> Self {
        let mut composer = Self::new(fl!("edit-draft"), accounts, Some(from), draft);
        composer.draft_id = draft_id;
        composer.saved_at = Some(chrono::Local::now());
        composer
    }

    /// The draft as it stands, for saving (recipients may be missing).
    pub fn draft(&self) -> Result<(AccountId, Outgoing), String> {
        let field = |label: String, value: &str| {
            compose::parse_addresses(value)
                .map_err(|bad| fl!("error-address", field = label, value = bad))
        };
        let account = *self
            .account_ids
            .get(self.account)
            .ok_or_else(|| fl!("error-no-account"))?;
        Ok((
            account,
            Outgoing {
                to: field(fl!("to"), &self.to)?,
                cc: field(fl!("cc"), &self.cc)?,
                bcc: field(fl!("bcc"), &self.bcc)?,
                subject: self.subject.trim().to_owned(),
                text: self.body.text(),
                in_reply_to: self.in_reply_to.clone(),
                references: self.references.clone(),
                draft_id: None,
            },
        ))
    }

    /// The account the message goes out from.
    pub fn account_id(&self) -> Option<AccountId> {
        self.account_ids.get(self.account).copied()
    }

    pub fn update(&mut self, msg: Msg) {
        self.error = None;
        let edits = match &msg {
            Msg::Edit(action) => action.is_edit(),
            Msg::Account(_) | Msg::To(_) | Msg::Cc(_) | Msg::Bcc(_) | Msg::Subject(_) => true,
            _ => false,
        };
        if edits {
            self.dirty = true;
        }
        match msg {
            Msg::Account(i) => self.account = i,
            Msg::To(v) => self.to = v,
            Msg::Cc(v) => self.cc = v,
            Msg::Bcc(v) => self.bcc = v,
            Msg::ShowCc => self.show_cc = true,
            Msg::Subject(v) => self.subject = v,
            Msg::Edit(action) => self.body.perform(action),
            // Handled by the app.
            Msg::Send | Msg::Discard | Msg::SaveDraft => {}
        }
    }

    /// Whether discarding would lose anything typed.
    pub fn is_blank(&self) -> bool {
        self.to.trim().is_empty()
            && self.subject.trim().is_empty()
            && self.body.text().trim().is_empty()
    }

    /// The account to send from and the message, or what is wrong.
    pub fn outgoing(&self) -> Result<(AccountId, Outgoing), String> {
        let field = |label: String, value: &str| {
            compose::parse_addresses(value)
                .map_err(|bad| fl!("error-address", field = label, value = bad))
        };
        let to = field(fl!("to"), &self.to)?;
        let cc = field(fl!("cc"), &self.cc)?;
        let bcc = field(fl!("bcc"), &self.bcc)?;
        if to.is_empty() && cc.is_empty() && bcc.is_empty() {
            return Err(fl!("error-no-recipients"));
        }
        let account = *self
            .account_ids
            .get(self.account)
            .ok_or_else(|| fl!("error-no-account"))?;
        Ok((
            account,
            Outgoing {
                to,
                cc,
                bcc,
                subject: self.subject.trim().to_owned(),
                text: self.body.text(),
                in_reply_to: self.in_reply_to.clone(),
                references: self.references.clone(),
                draft_id: self.saved_at.is_some().then(|| self.draft_id.clone()),
            },
        ))
    }

    pub fn view(&self) -> Element<'_, Msg> {
        let spacing = cosmic::theme::spacing();
        let divider = || widget::divider::horizontal::light();

        let header = widget::row::with_capacity(2)
            .align_y(Alignment::Center)
            .padding([
                spacing.space_s,
                spacing.space_s,
                spacing.space_s,
                spacing.space_m,
            ])
            .push(widget::text::heading(self.title.clone()).width(Length::Fill))
            .push(
                widget::button::icon(icon::from_name("window-close-symbolic"))
                    .tooltip(fl!("discard"))
                    .on_press(Msg::Discard),
            );

        let mut card = widget::column::with_capacity(12)
            .push(header)
            .push(divider());
        if self.account_labels.len() > 1 {
            card = card
                .push(field_row(
                    fl!("from"),
                    widget::dropdown(&self.account_labels, Some(self.account), Msg::Account).into(),
                ))
                .push(divider());
        }
        let mut to_row = field_row(fl!("to"), input(fl!("recipients"), &self.to, Msg::To));
        if !self.show_cc {
            to_row = to_row.push(widget::button::text(fl!("cc-bcc")).on_press(Msg::ShowCc));
        }
        card = card.push(to_row).push(divider());
        if self.show_cc {
            card = card
                .push(field_row(
                    fl!("cc"),
                    input(String::new(), &self.cc, Msg::Cc),
                ))
                .push(divider())
                .push(field_row(
                    fl!("bcc"),
                    input(String::new(), &self.bcc, Msg::Bcc),
                ))
                .push(divider());
        }
        card = card
            .push(field_row(
                fl!("subject"),
                input(String::new(), &self.subject, Msg::Subject),
            ))
            .push(divider())
            .push(
                text_editor(&self.body)
                    .on_action(Msg::Edit)
                    .placeholder(fl!("write-message"))
                    .padding(spacing.space_m)
                    .class(cosmic::theme::iced::TextEditor::Custom(Box::new(
                        editor_style,
                    )))
                    .height(Length::Fill),
            );
        if let Some(error) = &self.error {
            card = card.push(
                widget::container(widget::warning(error.as_str())).padding([0, spacing.space_m]),
            );
        }

        let send = if self.sending {
            widget::button::suggested(fl!("sending"))
        } else {
            widget::button::suggested(fl!("send"))
                .leading_icon(icon::from_name("mail-send-symbolic"))
                .on_press(Msg::Send)
        };
        let footer = widget::row::with_capacity(3)
            .spacing(spacing.space_xs)
            .align_y(Alignment::Center)
            .padding([spacing.space_s, spacing.space_m])
            .push(send)
            .push(
                widget::button::standard(if self.saving {
                    fl!("saving")
                } else {
                    fl!("save-draft")
                })
                .leading_icon(icon::from_name("document-save-symbolic"))
                .on_press_maybe((!self.saving).then_some(Msg::SaveDraft)),
            )
            .push(widget::text::caption(match (self.saved_at, self.dirty) {
                (Some(at), false) => fl!("draft-saved-at", time = at.format("%H:%M").to_string()),
                (Some(_), true) => fl!("draft-unsaved"),
                _ => String::new(),
            }))
            .push(widget::space::horizontal())
            .push(
                widget::button::icon(icon::from_name("user-trash-symbolic"))
                    .tooltip(fl!("discard"))
                    .on_press(Msg::Discard),
            );
        card = card.push(divider()).push(footer);

        widget::container(
            widget::container(card.height(Length::Fill))
                .class(cosmic::theme::Container::Card)
                .height(Length::Fill)
                .width(Length::Fill),
        )
        .padding(spacing.space_m)
        .height(Length::Fill)
        .into()
    }
}

/// A Message-ID for a new draft, on the sender's domain.
fn new_draft_id(email: &str) -> String {
    let domain = email
        .rsplit_once('@')
        .map(|(_, d)| d)
        .unwrap_or("localhost");
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!("{nanos:x}.{:x}.draft@{domain}", std::process::id())
}
