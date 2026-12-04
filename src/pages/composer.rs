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
    Format(Format),
    /// Paragraph style: 0 normal, 1-3 heading levels.
    Paragraph(usize),
    TogglePreview,
    ToggleEmoji,
    Emoji(&'static str),
    /// Links in the preview do nothing.
    Ignore,
    /// Open the file picker (handled by the app).
    Attach,
    /// Take the n-th address suggestion.
    Suggestion(usize),
    /// Enter in an address field takes the top suggestion.
    SubmitAddress,
    /// The × on a recipient chip: field and position.
    RemoveAddress(AddressField, usize),
    /// An address input gained or lost focus.
    AddressFocus(AddressField, bool),
    /// Show or hide the "Send later" choices.
    ToggleSendLater,
    /// The typed date and time for "Send later".
    SendLaterText(String),
    /// Send at this time (handled by the app).
    SendAt(chrono::DateTime<chrono::Local>),
    /// Move the message to a window of its own (handled by the app).
    PopOut,
    /// Show or hide the signing and encryption choices.
    ToggleSecurity,
    Sign(bool),
    Encrypt(bool),
    /// 0 OpenPGP, 1 S/MIME.
    Scheme(usize),
    /// Import a key from a file (handled by the app).
    ImportKey,
    /// Backspace was pressed (anywhere; acted on in an empty address input).
    Backspace,
    RemoveAttachment(usize),
    ToggleQuote,
    RemoveQuote,
}

/// Most providers refuse messages larger than this.
pub const MAX_ATTACHMENTS_BYTES: usize = 25 * 1024 * 1024;

/// A formatting button. The editor holds Markdown; sent mail gets HTML.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Bold,
    Italic,
    Underline,
    Strike,
    Code,
    Bullets,
    Numbers,
    Quote,
    Outdent,
    Link,
}

const EMOJI: &[&str] = &[
    "😀", "😂", "😊", "😍", "😎", "🤔", "😅", "😢", "😮", "🙏", "👍", "👎", "👏", "🙌", "💪", "🎉",
    "🔥", "✅", "❌", "⚠️", "❤️", "💡", "📌", "📎", "📅", "⏰", "🚀", "☕", "🍕", "🎂",
];

/// Splits an address field into the finished addresses (each followed by a
/// comma or semicolon) and the one still being typed. Commas inside quotes
/// (`"Doe, Jane" <jane@x.org>`) or angle brackets do not split.
fn split_addresses(text: &str) -> (Vec<String>, String) {
    let mut done = Vec::new();
    let mut current = String::new();
    let (mut quoted, mut bracket) = (false, false);
    for c in text.chars() {
        match c {
            '"' => quoted = !quoted,
            '<' if !quoted => bracket = true,
            '>' if !quoted => bracket = false,
            ',' | ';' if !quoted && !bracket => {
                let address = current.trim();
                if !address.is_empty() {
                    done.push(address.to_owned());
                }
                current.clear();
                continue;
            }
            _ => {}
        }
        current.push(c);
    }
    (done, current.trim_start().to_owned())
}

/// A field's text holding `list` as finished addresses.
fn chips(list: &[mail_core::models::Address]) -> String {
    if list.is_empty() {
        String::new()
    } else {
        format!("{}, ", compose::format_addresses(list))
    }
}

/// The field's text from finished addresses and the one being typed.
fn join_addresses(done: &[String], typing: &str) -> String {
    if done.is_empty() {
        typing.to_owned()
    } else {
        format!("{}, {typing}", done.join(", "))
    }
}

/// The offered "Send later" times: in an hour, tomorrow morning and next
/// Monday morning (8:00).
fn send_later_choices(
    now: chrono::DateTime<chrono::Local>,
) -> Vec<(String, chrono::DateTime<chrono::Local>)> {
    use chrono::{Datelike, Duration, TimeZone};
    let morning = |days: i64| {
        let day = (now + Duration::days(days)).date_naive();
        chrono::Local
            .from_local_datetime(&day.and_hms_opt(8, 0, 0).expect("valid time"))
            .earliest()
    };
    let to_monday = (7 - i64::from(now.weekday().num_days_from_monday())).max(1);
    let mut out = vec![(fl!("send-in-hour"), now + Duration::hours(1))];
    out.extend(morning(1).map(|t| (fl!("send-tomorrow"), t)));
    out.extend(morning(to_monday).map(|t| (fl!("send-monday"), t)));
    out
}

/// A typed send time: `YYYY-MM-DD HH:MM`, or `HH:MM` for today (tomorrow
/// when already past). Only future times count.
fn parse_send_time(
    text: &str,
    now: chrono::DateTime<chrono::Local>,
) -> Option<chrono::DateTime<chrono::Local>> {
    use chrono::{Duration, NaiveDateTime, NaiveTime, TimeZone};
    let text = text.trim();
    let naive = NaiveDateTime::parse_from_str(text, "%Y-%m-%d %H:%M")
        .ok()
        .or_else(|| {
            let time = NaiveTime::parse_from_str(text, "%H:%M").ok()?;
            let today = now.date_naive().and_time(time);
            Some(if today > now.naive_local() {
                today
            } else {
                today + Duration::days(1)
            })
        })?;
    let at = chrono::Local.from_local_datetime(&naive).earliest()?;
    (at > now).then_some(at)
}

/// A toolbar button with an SVG shipped in the binary, drawn in the
/// theme's text colour like the theme's own symbolic icons.
fn bundled_tool<'a>(svg: &'static [u8], tip: String, format: Format) -> Element<'a, Msg> {
    let mut handle = icon::from_svg_bytes(svg);
    handle.symbolic = true;
    widget::button::icon(handle)
        .tooltip(tip)
        .on_press(Msg::Format(format))
        .into()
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
    /// Each account's signature, by account index.
    signatures: Vec<String>,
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
    /// What the keyring says about signing and encrypting this message:
    /// (problem, text). Filled by the app after [`Composer::key_check`].
    pub key_note: Option<(bool, String)>,
    /// Message-ID of this message's draft; stable so saving replaces it.
    pub draft_id: String,
    /// When the draft was last saved to the server.
    pub saved_at: Option<chrono::DateTime<chrono::Local>>,
    /// Edited since the last save.
    pub dirty: bool,
    pub saving: bool,
    /// Formatted preview of the Markdown, while previewing.
    preview: Option<Vec<mail_core::document::Block>>,
    show_emoji: bool,
    paragraph_labels: Vec<String>,
    pub attachments: Vec<mail_core::models::OutgoingAttachment>,
    /// The address field being typed in, and suggestions for it.
    active_field: Option<AddressField>,
    /// The address input with keyboard focus.
    focused: Option<AddressField>,
    /// When an address input last changed: a Backspace that just deleted
    /// the last letter must not also remove a recipient.
    last_typed: Option<std::time::Instant>,
    pub suggestions: Vec<mail_core::models::Address>,
    /// The replied-to or forwarded message, sent below the new text with
    /// its own formatting; shown folded under the editor.
    quote: Option<compose::Quote>,
    show_quote: bool,
    /// The "Send later" choices are shown.
    send_later: bool,
    /// Shown in a window of its own.
    pub windowed: bool,
    /// Sign / encrypt when sent, with OpenPGP or S/MIME.
    pub sign: bool,
    pub encrypt: bool,
    scheme: mail_core::crypto::Scheme,
    scheme_labels: Vec<String>,
    show_security: bool,
    send_later_text: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddressField {
    To,
    Cc,
    Bcc,
}

/// What to look up in the keyring for a message about to be signed or
/// encrypted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyCheck {
    scheme: mail_core::crypto::Scheme,
    sign: bool,
    encrypt: bool,
    me: String,
    recipients: Vec<String>,
}

impl KeyCheck {
    /// Asks GnuPG (blocking: run off the UI thread). Returns (problem, text).
    pub fn run(&self) -> (bool, String) {
        use mail_core::crypto::{Gpg, Scheme};
        let gpg = Gpg::default();
        if !gpg.available(self.scheme) {
            let program = match self.scheme {
                Scheme::Pgp => "GnuPG (gpg)",
                Scheme::Smime => "GnuPG S/MIME (gpgsm)",
            };
            return (true, fl!("keys-no-gpg", program = program));
        }
        if self.sign && !gpg.has_secret_key(self.scheme, &self.me) {
            return (true, fl!("keys-no-own-secret", email = self.me.clone()));
        }
        if self.encrypt {
            if !gpg
                .missing_keys(self.scheme, std::slice::from_ref(&self.me))
                .is_empty()
            {
                return (true, fl!("keys-no-own-public", email = self.me.clone()));
            }
            let missing = gpg.missing_keys(self.scheme, &self.recipients);
            if !missing.is_empty() {
                return (true, fl!("keys-missing", emails = missing.join(", ")));
            }
        }
        (false, fl!("keys-ok"))
    }
}

impl Composer {
    /// What to check in the keyring, when signing or encrypting is chosen.
    pub fn key_check(&self, me: &str) -> Option<KeyCheck> {
        if !self.sign && !self.encrypt {
            return None;
        }
        let mut recipients: Vec<String> = [&self.to, &self.cc, &self.bcc]
            .into_iter()
            .flat_map(|field| compose::parse_addresses(field).unwrap_or_default())
            .map(|a| a.email)
            .filter(|e| !e.eq_ignore_ascii_case(me))
            .collect();
        recipients.sort_unstable_by_key(|e| e.to_lowercase());
        recipients.dedup_by_key(|e| e.to_lowercase());
        Some(KeyCheck {
            scheme: self.scheme,
            sign: self.sign,
            encrypt: self.encrypt,
            me: me.to_owned(),
            recipients,
        })
    }

    /// A composer for `draft`, sending from `from` (or the first account).
    /// A composer for `draft` with the sending account's signature added.
    pub fn new(title: String, accounts: &[Account], from: Option<AccountId>, draft: Draft) -> Self {
        Self::build(title, accounts, from, draft, true)
    }

    fn build(
        title: String,
        accounts: &[Account],
        from: Option<AccountId>,
        mut draft: Draft,
        sign: bool,
    ) -> Self {
        let account = from
            .and_then(|id| accounts.iter().position(|a| a.id == id))
            .unwrap_or(0);
        let signatures: Vec<String> = accounts
            .iter()
            .map(|a| a.config.signature.clone())
            .collect();
        if sign && let Some(signature) = signatures.get(account) {
            draft.body = compose::place_signature(&draft.body, "", signature);
        }
        Self {
            signatures,
            title,
            account_ids: accounts.iter().map(|a| a.id).collect(),
            account_labels: accounts
                .iter()
                .map(|a| format!("{} <{}>", a.config.name, a.config.email))
                .collect(),
            account,
            show_cc: !draft.cc.is_empty() || !draft.bcc.is_empty(),
            // Ending with a comma: every given address shows as a chip.
            to: chips(&draft.to),
            cc: chips(&draft.cc),
            bcc: chips(&draft.bcc),
            subject: draft.subject,
            body: text_editor::Content::with_text(&draft.body),
            in_reply_to: draft.in_reply_to,
            references: draft.references,
            sending: false,
            error: None,
            key_note: None,
            draft_id: new_draft_id(
                accounts
                    .get(account)
                    .map(|a| a.config.email.as_str())
                    .unwrap_or("localhost"),
            ),
            saved_at: None,
            dirty: false,
            saving: false,
            preview: None,
            show_emoji: false,
            attachments: Vec::new(),
            active_field: None,
            focused: None,
            last_typed: None,
            suggestions: Vec::new(),
            quote: draft.quote,
            show_quote: false,
            send_later: false,
            windowed: false,
            sign: false,
            encrypt: false,
            scheme: mail_core::crypto::Scheme::Pgp,
            scheme_labels: vec![fl!("openpgp"), fl!("smime")],
            show_security: false,
            send_later_text: String::new(),
            paragraph_labels: vec![
                fl!("paragraph-normal"),
                fl!("heading-1"),
                fl!("heading-2"),
                fl!("heading-3"),
            ],
        }
    }

    /// Reopens a saved draft: saving again replaces it.
    pub fn from_saved(
        accounts: &[Account],
        from: AccountId,
        draft: Draft,
        draft_id: String,
    ) -> Self {
        // A saved draft already has its signature.
        let mut composer = Self::build(fl!("edit-draft"), accounts, Some(from), draft, false);
        composer.draft_id = draft_id;
        composer.saved_at = Some(chrono::Local::now());
        composer
    }

    /// Reopens a message taken back from the outbox, as it was written
    /// (signature included, attachments kept).
    pub fn from_outgoing(accounts: &[Account], from: AccountId, out: Outgoing) -> Self {
        let draft = Draft {
            to: out.to,
            cc: out.cc,
            bcc: out.bcc,
            subject: out.subject,
            body: out.text,
            in_reply_to: out.in_reply_to,
            references: out.references,
            quote: None,
        };
        let mut composer = Self::build(fl!("edit-scheduled"), accounts, Some(from), draft, false);
        if let Some(id) = out.draft_id {
            // Its saved draft is replaced by the next save, and removed when sent.
            composer.draft_id = id;
            composer.saved_at = Some(chrono::Local::now());
        }
        composer.attachments = out.attachments;
        composer.sign = out.sign;
        composer.encrypt = out.encrypt;
        composer.scheme = out.scheme;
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
                text: self.parts().0,
                in_reply_to: self.in_reply_to.clone(),
                references: self.references.clone(),
                draft_id: None,
                html: self.parts().1,
                attachments: self.attachments.clone(),
                calendar: None,
                ..Default::default()
            },
        ))
    }

    /// The plain text and, for formatted text or an HTML original, the
    /// HTML to send: the new text followed by the quoted message.
    fn parts(&self) -> (String, Option<String>) {
        compose::assemble(&self.body.text(), self.quote.as_ref())
    }

    fn paste(&mut self, text: &str) {
        self.body
            .perform(text_editor::Action::Edit(text_editor::Edit::Paste(
                std::sync::Arc::new(text.to_owned()),
            )));
    }

    /// Wraps the selection in `before`/`after`, or inserts both and puts
    /// the cursor between them.
    fn wrap(&mut self, before: &str, after: &str) {
        match self.body.selection() {
            Some(selected) => self.paste(&format!("{before}{selected}{after}")),
            None => {
                self.paste(&format!("{before}{after}"));
                for _ in 0..after.chars().count() {
                    self.body
                        .perform(text_editor::Action::Move(text_editor::Motion::Left));
                }
            }
        }
    }

    /// Replaces the Markdown block marker at the start of the current line.
    fn set_line_prefix(&mut self, prefix: &str) {
        let line_no = self.body.cursor().position.line;
        let line = self
            .body
            .line(line_no)
            .map(|l| l.text.to_string())
            .unwrap_or_default();
        let trimmed = line.trim_start();
        let marker_len = ["### ", "## ", "# ", "- ", "> "]
            .iter()
            .find(|m| trimmed.starts_with(*m))
            .map(|m| m.len())
            .or_else(|| {
                let digits = trimmed.chars().take_while(char::is_ascii_digit).count();
                (digits > 0 && trimmed[digits..].starts_with(". ")).then_some(digits + 2)
            })
            .unwrap_or(0);
        self.body
            .perform(text_editor::Action::Move(text_editor::Motion::Home));
        for _ in 0..(line.len() - trimmed.len() + marker_len) {
            self.body
                .perform(text_editor::Action::Edit(text_editor::Edit::Delete));
        }
        if !prefix.is_empty() {
            self.paste(&format!("{prefix} "));
        }
        self.body
            .perform(text_editor::Action::Move(text_editor::Motion::End));
    }

    fn apply(&mut self, format: Format) {
        match format {
            Format::Bold => self.wrap("**", "**"),
            Format::Italic => self.wrap("*", "*"),
            Format::Underline => self.wrap("<u>", "</u>"),
            Format::Strike => self.wrap("~~", "~~"),
            Format::Code => self.wrap("`", "`"),
            Format::Bullets => self.set_line_prefix("-"),
            Format::Numbers => self.set_line_prefix("1."),
            Format::Quote => self.set_line_prefix(">"),
            Format::Outdent => self.set_line_prefix(""),
            Format::Link => match self.body.selection() {
                Some(text) => self.paste(&format!("[{text}](https://)")),
                None => self.paste("[link](https://)"),
            },
        }
    }

    fn field_mut(&mut self, field: AddressField) -> &mut String {
        match field {
            AddressField::To => &mut self.to,
            AddressField::Cc => &mut self.cc,
            AddressField::Bcc => &mut self.bcc,
        }
    }

    fn type_address(&mut self, field: AddressField, typed: &str) {
        let text = self.field_mut(field);
        let (done, _) = split_addresses(text);
        *text = join_addresses(&done, typed);
        self.active_field = Some(field);
        self.last_typed = Some(std::time::Instant::now());
    }

    /// Backspace in an empty address input removes its last recipient.
    fn backspace(&mut self) -> bool {
        const SETTLE: std::time::Duration = std::time::Duration::from_millis(150);
        let Some(field) = self.focused else {
            return false;
        };
        if self.last_typed.is_some_and(|t| t.elapsed() < SETTLE) {
            return false;
        }
        let text = self.field_mut(field);
        let (mut done, typing) = split_addresses(text);
        if !typing.is_empty() || done.pop().is_none() {
            return false;
        }
        *text = join_addresses(&done, "");
        true
    }

    /// Recipient chips and the input for the next address.
    fn address_field<'a>(
        &'a self,
        field: AddressField,
        placeholder: String,
        msg: fn(String) -> Msg,
    ) -> Element<'a, Msg> {
        let spacing = cosmic::theme::spacing();
        let text = match field {
            AddressField::To => &self.to,
            AddressField::Cc => &self.cc,
            AddressField::Bcc => &self.bcc,
        };
        let (done, typing) = split_addresses(text);
        let input = widget::text_input(
            if done.is_empty() {
                placeholder
            } else {
                String::new()
            },
            typing,
        )
        .on_input(msg)
        .on_submit(|_| Msg::SubmitAddress)
        .on_focus(Msg::AddressFocus(field, true))
        .on_unfocus(Msg::AddressFocus(field, false))
        .style(cosmic::theme::TextInput::Inline)
        .width(Length::Fill);
        if done.is_empty() {
            return input.into();
        }
        let chips: Vec<Element<'a, Msg>> = done
            .iter()
            .enumerate()
            .map(|(i, raw)| {
                // A name when there is one; the full address on hover.
                let parsed = compose::parse_addresses(raw).ok().and_then(|list| {
                    let a = list.into_iter().next()?;
                    let label = a
                        .name
                        .clone()
                        .filter(|n| !n.trim().is_empty())
                        .unwrap_or_else(|| a.email.clone());
                    Some((label, compose::format_address(&a)))
                });
                let (label, full) = parsed.unwrap_or_else(|| (raw.clone(), raw.clone()));
                widget::container(
                    widget::row::with_capacity(2)
                        .spacing(spacing.space_xxs)
                        .align_y(Alignment::Center)
                        .push(widget::tooltip(
                            widget::text::body(label),
                            widget::text::caption(full),
                            widget::tooltip::Position::Bottom,
                        ))
                        .push(
                            widget::button::icon(icon::from_name("window-close-symbolic"))
                                .extra_small()
                                .on_press(Msg::RemoveAddress(field, i)),
                        ),
                )
                .padding([2, spacing.space_xxs, 2, spacing.space_xs])
                .class(cosmic::theme::Container::Secondary)
                .into()
            })
            .collect();
        widget::column::with_capacity(2)
            .spacing(spacing.space_xxs)
            .push(
                widget::flex_row(chips)
                    .row_spacing(spacing.space_xxs)
                    .column_spacing(spacing.space_xxs),
            )
            .push(input)
            .into()
    }

    /// The partly typed address in the active field, to look up.
    pub fn address_query(&self) -> Option<String> {
        let text = match self.active_field? {
            AddressField::To => &self.to,
            AddressField::Cc => &self.cc,
            AddressField::Bcc => &self.bcc,
        };
        let token = text.rsplit([',', ';']).next().unwrap_or("").trim();
        (token.chars().count() >= 2).then(|| token.to_owned())
    }

    /// Everyone already in To, Cc or Bcc (lowercase), to leave out of suggestions.
    pub fn chosen_addresses(&self) -> Vec<String> {
        [&self.to, &self.cc, &self.bcc]
            .iter()
            .flat_map(|f| compose::parse_addresses(f).unwrap_or_default())
            .map(|a| a.email.to_lowercase())
            .collect()
    }

    /// Replaces the partly typed address with the chosen suggestion.
    fn take_suggestion(&mut self, index: usize) {
        let (Some(field), Some(address)) =
            (self.active_field, self.suggestions.get(index).cloned())
        else {
            return;
        };
        let text = self.field_mut(field);
        let keep = text
            .rfind([',', ';'])
            .map(|i| text[..=i].to_owned())
            .unwrap_or_default();
        let prefix = if keep.is_empty() {
            String::new()
        } else {
            format!("{} ", keep.trim_end())
        };
        *text = format!("{prefix}{}, ", compose::format_address(&address));
        self.suggestions.clear();
        self.dirty = true;
    }

    /// Suggestions shown under `field`, if it is the one being typed in.
    fn suggestion_list(&self, field: AddressField) -> Option<Element<'_, Msg>> {
        if self.active_field != Some(field) || self.suggestions.is_empty() {
            return None;
        }
        let spacing = cosmic::theme::spacing();
        let mut list = widget::column::with_capacity(self.suggestions.len()).spacing(2);
        for (i, a) in self.suggestions.iter().enumerate() {
            let label = match a.name.as_deref().filter(|n| !n.is_empty()) {
                Some(name) => format!("{name}  <{}>", a.email),
                None => a.email.clone(),
            };
            list = list.push(
                widget::button::custom(widget::text::body(label))
                    .class(cosmic::theme::Button::MenuItem)
                    .padding([spacing.space_xxs, spacing.space_s])
                    .width(Length::Fill)
                    .on_press(Msg::Suggestion(i)),
            );
        }
        Some(
            widget::container(list)
                .padding([
                    spacing.space_xxs,
                    spacing.space_m,
                    spacing.space_xxs,
                    64 + spacing.space_m + spacing.space_s,
                ])
                .into(),
        )
    }

    /// Adds files, refusing any that would push the total over the limit.
    pub fn add_attachments(&mut self, files: Vec<mail_core::models::OutgoingAttachment>) {
        let mut total: usize = self.attachments.iter().map(|a| a.data.len()).sum();
        for file in files {
            if total + file.data.len() > MAX_ATTACHMENTS_BYTES {
                self.error = Some(fl!("attachments-too-large", name = file.name.clone()));
                continue;
            }
            total += file.data.len();
            self.attachments.push(file);
            self.dirty = true;
        }
    }

    /// The account the message goes out from.
    pub fn account_id(&self) -> Option<AccountId> {
        self.account_ids.get(self.account).copied()
    }

    pub fn update(&mut self, msg: Msg) {
        // Key and focus events come without the user doing anything to the
        // message itself: they change no error or draft state on their own.
        match msg {
            Msg::Backspace => {
                if self.backspace() {
                    self.dirty = true;
                }
                return;
            }
            Msg::AddressFocus(field, focused) => {
                if focused {
                    self.focused = Some(field);
                } else if self.focused == Some(field) {
                    self.focused = None;
                }
                return;
            }
            _ => {}
        }
        self.error = None;
        let edits = match &msg {
            Msg::Edit(action) => action.is_edit(),
            Msg::Format(_) | Msg::Paragraph(_) | Msg::Emoji(_) => true,
            Msg::Account(_) | Msg::To(_) | Msg::Cc(_) | Msg::Bcc(_) | Msg::Subject(_) => true,
            Msg::RemoveAddress(..) => true,
            _ => false,
        };
        if edits {
            self.dirty = true;
        }
        match msg {
            Msg::Account(i) => {
                // Swap the signature for the new account's.
                let previous = self
                    .signatures
                    .get(self.account)
                    .cloned()
                    .unwrap_or_default();
                let next = self.signatures.get(i).cloned().unwrap_or_default();
                if previous != next {
                    let body = compose::place_signature(&self.body.text(), &previous, &next);
                    self.body = text_editor::Content::with_text(&body);
                }
                self.account = i;
            }
            // The input holds only the address being typed; the chips
            // before it are kept.
            Msg::To(v) => self.type_address(AddressField::To, &v),
            Msg::Cc(v) => self.type_address(AddressField::Cc, &v),
            Msg::Bcc(v) => self.type_address(AddressField::Bcc, &v),
            // Handled above.
            Msg::Backspace | Msg::AddressFocus(..) => {}
            Msg::ToggleSendLater => self.send_later = !self.send_later,
            Msg::SendLaterText(text) => self.send_later_text = text,
            // Handled by the app.
            Msg::SendAt(_) | Msg::PopOut => {}
            Msg::ToggleSecurity => self.show_security = !self.show_security,
            Msg::Sign(on) => self.sign = on,
            Msg::Encrypt(on) => self.encrypt = on,
            Msg::Scheme(i) => {
                self.scheme = if i == 1 {
                    mail_core::crypto::Scheme::Smime
                } else {
                    mail_core::crypto::Scheme::Pgp
                };
            }
            Msg::RemoveAddress(field, index) => {
                let text = self.field_mut(field);
                let (mut done, typing) = split_addresses(text);
                if index < done.len() {
                    done.remove(index);
                    *text = join_addresses(&done, &typing);
                }
            }
            Msg::Suggestion(i) => self.take_suggestion(i),
            Msg::SubmitAddress => self.take_suggestion(0),
            Msg::ShowCc => self.show_cc = true,
            Msg::Subject(v) => self.subject = v,
            Msg::Edit(action) => self.body.perform(action),
            // Handled by the app.
            Msg::Send | Msg::Discard | Msg::SaveDraft => {}
            Msg::Format(format) => {
                self.apply(format);
                self.dirty = true;
            }
            Msg::Paragraph(level) => {
                self.set_line_prefix(&"#".repeat(level));
                self.dirty = true;
            }
            Msg::TogglePreview => {
                self.preview = match self.preview {
                    Some(_) => None,
                    None => Some(mail_core::document::from_html(
                        &mail_core::compose::markdown_to_html(&self.body.text()),
                    )),
                };
            }
            Msg::ToggleEmoji => self.show_emoji = !self.show_emoji,
            Msg::Ignore | Msg::Attach | Msg::ImportKey => {}
            Msg::ToggleQuote => self.show_quote = !self.show_quote,
            Msg::RemoveQuote => {
                self.quote = None;
                self.dirty = true;
            }
            Msg::RemoveAttachment(i) => {
                if i < self.attachments.len() {
                    self.attachments.remove(i);
                    self.dirty = true;
                }
            }
            Msg::Emoji(e) => {
                self.paste(e);
                self.dirty = true;
            }
        }
    }

    /// Whether discarding would lose anything typed.
    /// Puts `text` at the start of the message, before the signature (the
    /// chat view's reply bar).
    pub fn begin_with(&mut self, text: &str) {
        let rest = self.body.text();
        self.body = text_editor::Content::with_text(&format!("{}{rest}", text.trim_end()));
        self.dirty = true;
    }

    pub fn is_blank(&self) -> bool {
        self.to.trim().is_empty()
            && self.subject.trim().is_empty()
            && self.body.text().trim().is_empty()
    }

    /// The account to send from and the message, or what is wrong.
    /// Worth a draft when replaced by another message: edited since the
    /// last save, or never saved and addressed, titled or with files (a
    /// blank message holding only the signature is not).
    pub fn worth_keeping(&self) -> bool {
        self.dirty
            || (self.saved_at.is_none()
                && (!self.to.trim().is_empty()
                    || !self.cc.trim().is_empty()
                    || !self.bcc.trim().is_empty()
                    || !self.subject.trim().is_empty()
                    || !self.attachments.is_empty()))
    }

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
                text: self.parts().0,
                in_reply_to: self.in_reply_to.clone(),
                references: self.references.clone(),
                draft_id: self.saved_at.is_some().then(|| self.draft_id.clone()),
                html: self.parts().1,
                attachments: self.attachments.clone(),
                calendar: None,
                sign: self.sign,
                encrypt: self.encrypt,
                scheme: self.scheme,
            },
        ))
    }

    /// "Send later" choices: common times, or a typed one.
    fn send_later_view(&self) -> Element<'_, Msg> {
        let spacing = cosmic::theme::spacing();
        let now = chrono::Local::now();
        let mut choices: Vec<Element<'_, Msg>> = send_later_choices(now)
            .into_iter()
            .map(|(label, at)| {
                widget::button::standard(format!("{label} · {}", at.format("%a %H:%M")))
                    .on_press(Msg::SendAt(at))
                    .into()
            })
            .collect();
        let typed = parse_send_time(&self.send_later_text, now);
        choices.push(
            widget::text_input(fl!("send-later-placeholder"), &self.send_later_text)
                .on_input(Msg::SendLaterText)
                .on_submit_maybe(typed.map(|at| move |_| Msg::SendAt(at)))
                .width(Length::Fixed(180.0))
                .into(),
        );
        choices.push(
            widget::button::suggested(fl!("schedule"))
                .on_press_maybe(typed.map(Msg::SendAt))
                .into(),
        );
        widget::container(
            widget::flex_row(choices)
                .row_spacing(spacing.space_xxs)
                .column_spacing(spacing.space_xs),
        )
        .padding([spacing.space_xs, spacing.space_m])
        .into()
    }

    /// The quoted original under the editor: a folded bar that shows the
    /// quote's text when opened, and a button to leave it out.
    fn quote_view<'a>(&'a self, quote: &'a compose::Quote) -> Element<'a, Msg> {
        let spacing = cosmic::theme::spacing();
        let first_line = quote
            .text
            .lines()
            .find(|l| !l.trim().is_empty())
            .unwrap_or("");
        let bar = widget::row::with_capacity(4)
            .spacing(spacing.space_xs)
            .align_y(Alignment::Center)
            .push(
                widget::button::icon(icon::from_name(if self.show_quote {
                    "pan-down-symbolic"
                } else {
                    "pan-end-symbolic"
                }))
                .extra_small()
                .on_press(Msg::ToggleQuote),
            )
            .push(
                widget::column::with_capacity(2)
                    .push(widget::text::caption_heading(if quote.html.is_some() {
                        fl!("quoted-with-formatting")
                    } else {
                        fl!("quoted-message")
                    }))
                    .push(
                        widget::text::caption(first_line)
                            .wrapping(cosmic::iced::widget::text::Wrapping::None),
                    )
                    .width(Length::Fill),
            )
            .push(widget::button::text(fl!("remove-quote")).on_press(Msg::RemoveQuote));
        let mut column = widget::column::with_capacity(2)
            .spacing(spacing.space_xs)
            .push(bar);
        if self.show_quote {
            column = column.push(
                widget::scrollable(widget::text::caption(quote.text.as_str()))
                    .height(Length::Shrink),
            );
        }
        widget::container(column)
            .padding([spacing.space_xs, spacing.space_m])
            .width(Length::Fill)
            .max_height(260.0)
            .class(cosmic::theme::Container::Secondary)
            .into()
    }

    fn toolbar(&self) -> Element<'_, Msg> {
        let spacing = cosmic::theme::spacing();
        let tool = |name: &'static str, tip: String, format: Format| {
            widget::button::icon(icon::from_name(name))
                .tooltip(tip)
                .on_press(Msg::Format(format))
        };
        let text_tool = |label: &'static str, tip: String, format: Format| {
            widget::tooltip(
                widget::button::text(label).on_press(Msg::Format(format)),
                widget::text::body(tip),
                widget::tooltip::Position::Top,
            )
        };
        // A thin line between groups of tools. (The "light" divider is
        // trimmed by 8px at each end: at this height only a dot was left.)
        let sep = || -> Element<'_, Msg> {
            widget::divider::vertical::default()
                .height(Length::Fixed(20.0))
                .into()
        };
        // In a narrow pane the tools scroll sideways instead of running
        // off its edge; Preview stays in view at the end.
        let tools: Vec<Element<'_, Msg>> = vec![
            widget::dropdown(&self.paragraph_labels, Some(0), Msg::Paragraph)
                .width(Length::Fixed(130.0))
                .into(),
            sep(),
            tool("format-text-bold-symbolic", fl!("bold"), Format::Bold).into(),
            tool("format-text-italic-symbolic", fl!("italic"), Format::Italic).into(),
            tool(
                "format-text-underline-symbolic",
                fl!("underline"),
                Format::Underline,
            )
            .into(),
            tool(
                "format-text-strikethrough-symbolic",
                fl!("strikethrough"),
                Format::Strike,
            )
            .into(),
            text_tool("</>", fl!("code"), Format::Code).into(),
            sep(),
            // Icons of our own: COSMIC's theme has no list icons, and a
            // "•" text button is too small to see.
            bundled_tool(
                include_bytes!("../../resources/icons/toolbar/list-bullet-symbolic.svg"),
                fl!("bullet-list"),
                Format::Bullets,
            ),
            bundled_tool(
                include_bytes!("../../resources/icons/toolbar/list-ordered-symbolic.svg"),
                fl!("numbered-list"),
                Format::Numbers,
            ),
            tool("format-indent-more-symbolic", fl!("quote"), Format::Quote).into(),
            tool(
                "format-indent-less-symbolic",
                fl!("outdent"),
                Format::Outdent,
            )
            .into(),
            sep(),
            tool("insert-link-symbolic", fl!("insert-link"), Format::Link).into(),
            widget::button::icon(icon::from_name("face-smile-symbolic"))
                .tooltip(fl!("emoji"))
                .selected(self.show_emoji)
                .on_press(Msg::ToggleEmoji)
                .into(),
        ];
        let preview = widget::button::text(if self.preview.is_some() {
            fl!("edit")
        } else {
            fl!("preview")
        })
        .leading_icon(icon::from_name("document-print-preview-symbolic"))
        .on_press(Msg::TogglePreview);
        // Wraps onto a second line in a narrow pane (a horizontal scroller
        // drew its scrollbar over the buttons and hid the last ones).
        let tools = widget::flex_row(tools)
            .row_spacing(2)
            .column_spacing(2)
            .align_items(Alignment::Center);
        widget::row::with_capacity(2)
            .spacing(spacing.space_xs)
            .align_y(Alignment::Center)
            .padding([spacing.space_xxs, spacing.space_s])
            .push(widget::container(tools).width(Length::Fill))
            .push(preview)
            .into()
    }

    /// Send, send later, attach, security, save draft, when the draft was
    /// saved and discard. The buttons wrap onto more lines as the pane
    /// narrows, so none is cut off. The wrapping is measured here: a
    /// wrapping row was given more width than the pane showed and pushed
    /// buttons out of sight.
    fn footer(&self) -> Element<'_, Msg> {
        #[derive(Clone, Copy)]
        enum Item {
            Send,
            SendLater,
            Attach,
            Security,
            Save,
            Discard,
        }
        // Icon buttons are a 16px icon in 8px padding (with some room).
        const ICON: f32 = 36.0;
        let sending = self.sending;
        let send_later = self.send_later;
        let encrypt = self.encrypt;
        let secure = self.sign || self.encrypt || self.show_security;
        let saving = self.saving;
        let send_label = if sending { fl!("sending") } else { fl!("send") };
        let send_width = 56.0 + send_label.chars().count() as f32 * 9.0;
        let note = match (self.saved_at, self.dirty) {
            (Some(at), false) => fl!("draft-saved-at", time = at.format("%H:%M").to_string()),
            (Some(_), true) => fl!("draft-unsaved"),
            _ => String::new(),
        };
        let gap = cosmic::theme::spacing().space_xs;
        let build = move |item: Item| -> Element<'static, Msg> {
            match item {
                Item::Send if sending => widget::button::suggested(fl!("sending")).into(),
                Item::Send => widget::button::suggested(fl!("send"))
                    .leading_icon(icon::from_name("mail-send-symbolic"))
                    .on_press(Msg::Send)
                    .into(),
                Item::SendLater => {
                    widget::button::icon(icon::from_name("appointment-new-symbolic"))
                        .tooltip(fl!("send-later"))
                        .selected(send_later)
                        .on_press_maybe((!sending).then_some(Msg::ToggleSendLater))
                        .into()
                }
                Item::Attach => widget::button::icon(icon::from_name("mail-attachment-symbolic"))
                    .tooltip(fl!("attach-files"))
                    .on_press(Msg::Attach)
                    .into(),
                Item::Security => widget::button::icon(icon::from_name(if encrypt {
                    "security-high-symbolic"
                } else {
                    "security-medium-symbolic"
                }))
                .tooltip(fl!("sign-or-encrypt"))
                .selected(secure)
                .on_press(Msg::ToggleSecurity)
                .into(),
                // An icon like its neighbours: a labelled button got
                // squeezed into two cut-off lines in a narrow window.
                Item::Save => widget::button::icon(icon::from_name("document-save-symbolic"))
                    .tooltip(if saving {
                        fl!("saving")
                    } else {
                        fl!("save-draft")
                    })
                    .on_press_maybe((!saving).then_some(Msg::SaveDraft))
                    .into(),
                Item::Discard => widget::button::icon(icon::from_name("user-trash-symbolic"))
                    .tooltip(fl!("discard"))
                    .on_press(Msg::Discard)
                    .into(),
            }
        };
        cosmic::iced::widget::responsive(move |size| {
            // Fill lines from the left; a button that does not fit starts
            // the next line.
            let mut lines: Vec<Vec<Item>> = vec![Vec::new()];
            let mut used = 0.0;
            for item in [
                Item::Send,
                Item::SendLater,
                Item::Attach,
                Item::Security,
                Item::Save,
                Item::Discard,
            ] {
                let w = match item {
                    Item::Send => send_width,
                    _ => ICON,
                };
                let line = lines.last_mut().expect("a line");
                if line.is_empty() {
                    used = w;
                    line.push(item);
                } else if used + f32::from(gap) + w > size.width {
                    used = w;
                    lines.push(vec![item]);
                } else {
                    used += f32::from(gap) + w;
                    line.push(item);
                }
            }
            let mut column = widget::column::with_capacity(lines.len())
                .spacing(gap)
                .width(Length::Fill);
            for line in lines {
                let mut row = widget::row::with_capacity(line.len() + 1)
                    .spacing(gap)
                    .align_y(Alignment::Center)
                    .width(Length::Fill);
                for item in line {
                    // When the draft was saved, before the bin: cut off
                    // first when space is short.
                    if matches!(item, Item::Discard) {
                        row = row.push(
                            widget::container(
                                widget::text::caption(note.clone())
                                    .wrapping(cosmic::iced::widget::text::Wrapping::None),
                            )
                            .width(Length::Fill)
                            .align_x(cosmic::iced::alignment::Horizontal::Right)
                            .clip(true),
                        );
                    }
                    row = row.push(build(item));
                }
                column = column.push(row);
            }
            column.into()
        })
        .height(Length::Shrink)
        .into()
    }

    pub fn view(&self) -> Element<'_, Msg> {
        let spacing = cosmic::theme::spacing();
        let divider = || widget::divider::horizontal::light();

        let header = widget::row::with_capacity(3)
            .align_y(Alignment::Center)
            .padding([
                spacing.space_s,
                spacing.space_s,
                spacing.space_s,
                spacing.space_m,
            ])
            .push(widget::text::heading(self.title.clone()).width(Length::Fill))
            .push_maybe((!self.windowed).then(|| {
                widget::button::icon(icon::from_name("window-pop-out-symbolic"))
                    .tooltip(fl!("pop-out"))
                    .on_press(Msg::PopOut)
            }))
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
        let mut to_row = field_row(
            fl!("to"),
            self.address_field(AddressField::To, fl!("recipients"), Msg::To),
        );
        if !self.show_cc {
            to_row = to_row.push(widget::button::text(fl!("cc-bcc")).on_press(Msg::ShowCc));
        }
        card = card.push(to_row);
        if let Some(list) = self.suggestion_list(AddressField::To) {
            card = card.push(list);
        }
        card = card.push(divider());
        if self.show_cc {
            card = card
                .push(field_row(
                    fl!("cc"),
                    self.address_field(AddressField::Cc, String::new(), Msg::Cc),
                ))
                .push_maybe(self.suggestion_list(AddressField::Cc))
                .push(divider())
                .push(field_row(
                    fl!("bcc"),
                    self.address_field(AddressField::Bcc, String::new(), Msg::Bcc),
                ))
                .push_maybe(self.suggestion_list(AddressField::Bcc))
                .push(divider());
        }
        card = card
            .push(field_row(
                fl!("subject"),
                input(String::new(), &self.subject, Msg::Subject),
            ))
            .push(divider())
            .push(self.toolbar())
            .push(divider());
        if self.show_emoji {
            let mut grid = widget::row::with_capacity(EMOJI.len())
                .spacing(2)
                .padding([spacing.space_xxs, spacing.space_m]);
            for e in EMOJI {
                grid = grid.push(widget::button::text(*e).on_press(Msg::Emoji(e)));
            }
            card = card
                .push(widget::scrollable::horizontal(grid))
                .push(divider());
        }
        card = match &self.preview {
            Some(blocks) => card.push(
                widget::scrollable(
                    widget::container(super::document_view::view_with(blocks, |_| Msg::Ignore))
                        .padding(spacing.space_m)
                        .width(Length::Fill),
                )
                .height(Length::Fill),
            ),
            None => card.push(
                text_editor(&self.body)
                    .on_action(Msg::Edit)
                    .placeholder(fl!("write-message"))
                    .padding(spacing.space_m)
                    .class(cosmic::theme::iced::TextEditor::Custom(Box::new(
                        editor_style,
                    )))
                    .height(Length::Fill),
            ),
        };
        if let Some(quote) = &self.quote {
            card = card.push(self.quote_view(quote));
        }
        if let Some(error) = &self.error {
            card = card.push(
                widget::container(widget::warning(error.as_str())).padding([0, spacing.space_m]),
            );
        }

        let footer = widget::container(self.footer()).padding([spacing.space_s, spacing.space_m]);
        if !self.attachments.is_empty() {
            let mut chips: Vec<Element<'_, Msg>> = Vec::new();
            for (i, file) in self.attachments.iter().enumerate() {
                chips.push(
                    widget::container(
                        widget::row::with_capacity(3)
                            .spacing(spacing.space_xxs)
                            .align_y(Alignment::Center)
                            .push(icon::from_name("mail-attachment-symbolic").size(14))
                            .push(widget::text::caption(format!(
                                "{} ({})",
                                file.name,
                                human_size(file.data.len())
                            )))
                            .push(
                                widget::button::icon(icon::from_name("window-close-symbolic"))
                                    .extra_small()
                                    .tooltip(fl!("remove"))
                                    .on_press(Msg::RemoveAttachment(i)),
                            ),
                    )
                    .padding([2, spacing.space_xs])
                    .class(cosmic::theme::Container::Secondary)
                    .into(),
                );
            }
            let chips = widget::flex_row(chips)
                .row_spacing(spacing.space_xxs)
                .column_spacing(spacing.space_xxs);
            card = card
                .push(divider())
                .push(widget::container(chips).padding([spacing.space_xs, spacing.space_m]));
        }
        if self.send_later {
            card = card.push(divider()).push(self.send_later_view());
        }
        if self.show_security {
            let selected = match self.scheme {
                mail_core::crypto::Scheme::Pgp => 0,
                mail_core::crypto::Scheme::Smime => 1,
            };
            card = card.push(divider()).push(
                widget::container(
                    widget::flex_row(vec![
                        widget::checkbox(self.sign)
                            .label(fl!("sign"))
                            .on_toggle(Msg::Sign)
                            .into(),
                        widget::checkbox(self.encrypt)
                            .label(fl!("encrypt"))
                            .on_toggle(Msg::Encrypt)
                            .into(),
                        widget::dropdown(&self.scheme_labels, Some(selected), Msg::Scheme).into(),
                        widget::button::text(fl!("import-key"))
                            .on_press(Msg::ImportKey)
                            .into(),
                    ])
                    .row_spacing(spacing.space_xxs)
                    .column_spacing(spacing.space_m)
                    // Checkboxes, the dropdown and the button on one line.
                    .align_items(Alignment::Center),
                )
                .padding([spacing.space_xs, spacing.space_m]),
            );
            if self.sign || self.encrypt {
                let note: Element<'_, Msg> = match &self.key_note {
                    Some((true, text)) => widget::warning(text.as_str()).into(),
                    Some((false, text)) => widget::text::caption(text.as_str()).into(),
                    None => widget::text::caption(fl!("keys-checking")).into(),
                };
                card = card.push(widget::container(note).padding(
                    cosmic::iced::Padding::from([0, spacing.space_m]).bottom(spacing.space_xs),
                ));
            }
        }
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

fn human_size(bytes: usize) -> String {
    match bytes {
        b if b < 1024 => format!("{b} B"),
        b if b < 1024 * 1024 => format!("{:.0} KB", b as f64 / 1024.0),
        b => format!("{:.1} MB", b as f64 / (1024.0 * 1024.0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backspace_in_an_empty_address_input_removes_the_last_recipient() {
        let address = |email: &str| mail_core::models::Address {
            name: None,
            email: email.into(),
        };
        let draft = compose::Draft {
            to: vec![address("ada@x.org"), address("bob@y.org")],
            ..Default::default()
        };
        let mut c = Composer::new(String::new(), &[], None, draft);
        // Not in an address input: nothing happens.
        c.update(Msg::Backspace);
        assert_eq!(split_addresses(&c.to).0.len(), 2);
        c.update(Msg::AddressFocus(AddressField::To, true));
        c.update(Msg::Backspace);
        assert_eq!(split_addresses(&c.to).0, ["ada@x.org"]);
        assert!(c.dirty);
        // Right after typing (the key deleted a letter): kept.
        c.update(Msg::To("b".into()));
        c.update(Msg::To(String::new()));
        c.update(Msg::Backspace);
        assert_eq!(split_addresses(&c.to).0, ["ada@x.org"]);
    }

    #[test]
    fn send_later_times() {
        use chrono::TimeZone;
        // Wednesday afternoon.
        let now = chrono::Local
            .with_ymd_and_hms(2026, 12, 2, 15, 0, 0)
            .unwrap();
        let choices = send_later_choices(now);
        let at = |i: usize| choices[i].1.format("%Y-%m-%d %H:%M").to_string();
        assert_eq!(at(0), "2026-12-02 16:00");
        assert_eq!(at(1), "2026-12-03 08:00");
        assert_eq!(at(2), "2026-12-07 08:00", "next Monday");
        let typed =
            |t: &str| parse_send_time(t, now).map(|d| d.format("%Y-%m-%d %H:%M").to_string());
        assert_eq!(
            typed("2026-12-24 09:30").as_deref(),
            Some("2026-12-24 09:30")
        );
        assert_eq!(typed("17:15").as_deref(), Some("2026-12-02 17:15"));
        assert_eq!(
            typed("09:00").as_deref(),
            Some("2026-12-03 09:00"),
            "past times are tomorrow"
        );
        assert_eq!(typed("2020-01-01 10:00"), None, "not in the past");
        assert_eq!(typed("soon"), None);
    }

    #[test]
    fn reply_bar_text_goes_before_the_signature() {
        let mut c = Composer::new(String::new(), &[], None, compose::Draft::default());
        c.body = text_editor::Content::with_text("\n\n-- \nAda");
        c.begin_with("Sounds good!  ");
        assert_eq!(c.body.text(), "Sounds good!\n\n-- \nAda");
        assert!(c.dirty);
    }

    #[test]
    fn address_fields_split_into_chips_and_typing() {
        let (done, typing) = split_addresses("ada@x.org, \"Doe, Jane\" <jane@y.org>; bo");
        assert_eq!(done, ["ada@x.org", "\"Doe, Jane\" <jane@y.org>"]);
        assert_eq!(typing, "bo");
        assert_eq!(
            join_addresses(&done, "bob@z.org"),
            "ada@x.org, \"Doe, Jane\" <jane@y.org>, bob@z.org"
        );
        assert_eq!(
            split_addresses("ada@x.org"),
            (vec![], "ada@x.org".to_owned())
        );
        assert_eq!(join_addresses(&[], ""), "");
    }
}
