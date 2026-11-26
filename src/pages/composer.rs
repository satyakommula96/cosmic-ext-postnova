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
}

fn field_row<'a>(name: String, input: Element<'a, Msg>) -> widget::Row<'a, Msg, cosmic::Theme> {
    widget::row::with_capacity(3)
        .spacing(cosmic::theme::spacing().space_s)
        .align_y(Alignment::Center)
        .push(widget::text::body(name).width(Length::Fixed(64.0)))
        .push(input)
}

fn input<'a>(placeholder: String, value: &'a str, msg: fn(String) -> Msg) -> Element<'a, Msg> {
    widget::text_input(placeholder, value)
        .on_input(msg)
        .width(Length::Fill)
        .into()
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
        }
    }

    pub fn update(&mut self, msg: Msg) {
        self.error = None;
        match msg {
            Msg::Account(i) => self.account = i,
            Msg::To(v) => self.to = v,
            Msg::Cc(v) => self.cc = v,
            Msg::Bcc(v) => self.bcc = v,
            Msg::ShowCc => self.show_cc = true,
            Msg::Subject(v) => self.subject = v,
            Msg::Edit(action) => self.body.perform(action),
            // Handled by the app.
            Msg::Send | Msg::Discard => {}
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
            },
        ))
    }

    pub fn view(&self) -> Element<'_, Msg> {
        let spacing = cosmic::theme::spacing();
        let send = if self.sending {
            widget::button::suggested(fl!("sending"))
        } else {
            widget::button::suggested(fl!("send"))
                .leading_icon(icon::from_name("mail-send-symbolic"))
                .on_press(Msg::Send)
        };
        let toolbar = widget::row::with_capacity(3)
            .spacing(spacing.space_xs)
            .align_y(Alignment::Center)
            .push(widget::text::title4(self.title.clone()).width(Length::Fill))
            .push(widget::button::standard(fl!("discard")).on_press(Msg::Discard))
            .push(send);

        let mut fields = widget::column::with_capacity(6).spacing(spacing.space_xs);
        if self.account_labels.len() > 1 {
            fields = fields.push(field_row(
                fl!("from"),
                widget::dropdown(&self.account_labels, Some(self.account), Msg::Account).into(),
            ));
        }
        let mut to_row = field_row(fl!("to"), input(fl!("recipients"), &self.to, Msg::To));
        if !self.show_cc {
            to_row = to_row.push(widget::button::text(fl!("cc-bcc")).on_press(Msg::ShowCc));
        }
        fields = fields.push(to_row);
        if self.show_cc {
            fields = fields
                .push(field_row(
                    fl!("cc"),
                    input(String::new(), &self.cc, Msg::Cc),
                ))
                .push(field_row(
                    fl!("bcc"),
                    input(String::new(), &self.bcc, Msg::Bcc),
                ));
        }
        fields = fields.push(field_row(
            fl!("subject"),
            input(String::new(), &self.subject, Msg::Subject),
        ));

        let editor = text_editor(&self.body)
            .on_action(Msg::Edit)
            .placeholder(fl!("write-message"))
            .padding(spacing.space_s)
            .height(Length::Fill);

        let mut page = widget::column::with_capacity(5)
            .spacing(spacing.space_s)
            .padding(spacing.space_l)
            .push(toolbar)
            .push(fields)
            .push(widget::divider::horizontal::default());
        if let Some(error) = &self.error {
            page = page.push(widget::warning(error.as_str()));
        }
        page.push(editor).height(Length::Fill).into()
    }
}
