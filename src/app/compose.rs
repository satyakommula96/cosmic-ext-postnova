// SPDX-License-Identifier: GPL-3.0-only

//! Opening composers: new, replies, mailto links, drafts and signatures.

use super::*;

impl App {
    /// Saves the composer's draft to the server.
    pub(super) fn save_draft(&mut self, manual: bool) -> Task<Message> {
        let (Some(composer), Ok(service)) = (&mut self.composer, self.service.clone()) else {
            return Task::none();
        };
        // A draft would put the text on the server unencrypted.
        if composer.encrypt {
            if manual {
                composer.error = Some(fl!("draft-not-saved-encrypted"));
            }
            return Task::none();
        }
        let (account, outgoing) = match composer.draft() {
            Ok(draft) => draft,
            Err(e) => {
                if manual {
                    composer.error = Some(e);
                }
                return Task::none();
            }
        };
        composer.saving = true;
        composer.dirty = false;
        let id = composer.draft_id.clone();
        cosmic::task::future(async move {
            let result = service
                .save_draft(account, &outgoing, &id)
                .await
                .map_err(|e| e.to_string());
            Message::DraftSaved(id, result, manual)
        })
    }

    /// Opens the composer, prefilled for a reply or forward.
    pub(super) fn open_composer(&mut self, kind: ComposeKind) {
        let original = |id: MessageId| -> Option<(MessageSummary, String, Option<String>)> {
            let m = self
                .conversation
                .iter()
                .chain(&self.messages)
                .find(|m| m.id == id)?
                .clone();
            let (text, html) = match self.bodies.get(&id) {
                Some(BodyState::Loaded(body, ..)) => (body.text.clone(), body.html.clone()),
                _ => self
                    .service
                    .as_ref()
                    .ok()
                    .and_then(|s| s.cached_body(id).ok().flatten())
                    .map(|b| (b.text, b.html))
                    .unwrap_or_else(|| (m.preview.clone(), None)),
            };
            Some((m, text, html))
        };
        // Reply to the newest message of the open conversation.
        let latest = |id: MessageId| {
            if self.selected == Some(id) {
                self.conversation.last().map_or(id, |m| m.id)
            } else {
                id
            }
        };
        let current_account = match self.active {
            Mailbox::Folder(f) => self.account_of_folder(f),
            _ => None,
        };
        let (title, from, draft) = match kind {
            ComposeKind::New => (
                fl!("new-message"),
                current_account,
                mail_core::compose::Draft::default(),
            ),
            ComposeKind::Reply(id, how) => {
                let Some((m, text, html)) = original(latest(id)) else {
                    return;
                };
                let me = self
                    .accounts
                    .iter()
                    .find(|a| a.id == m.account_id)
                    .map(|a| a.config.email.clone())
                    .unwrap_or_default();
                let title = if how == ReplyKind::All {
                    fl!("reply-all")
                } else {
                    fl!("replying")
                };
                (
                    title,
                    Some(m.account_id),
                    mail_core::compose::reply(&m, &text, html.as_deref(), &me, how),
                )
            }
            ComposeKind::Forward(id) => {
                let Some((m, text, html)) = original(latest(id)) else {
                    return;
                };
                (
                    fl!("forwarding"),
                    Some(m.account_id),
                    mail_core::compose::forward(&m, &text, html.as_deref()),
                )
            }
        };
        let mut composer = Composer::new(title, &self.accounts, from, draft);
        // Answering an encrypted message: the answer is encrypted too.
        if let ComposeKind::Reply(id, _) | ComposeKind::Forward(id) = kind {
            let id = latest(id);
            if matches!(
                self.secure.get(&id),
                Some(Secure::Opened {
                    encrypted: true,
                    ..
                })
            ) {
                composer.encrypt = true;
            }
        }
        self.composer = Some(composer);
    }

    pub(super) fn load_signature_editor(&mut self) {
        let text = self
            .accounts
            .get(self.signature_account)
            .map(|a| a.config.signature.clone())
            .unwrap_or_default();
        self.signature_editor = cosmic::iced::widget::text_editor::Content::with_text(&text);
    }

    /// Saves the open composer's draft before it is replaced, unless there
    /// is nothing in it worth keeping (see [`Composer::worth_keeping`]).
    pub(super) fn save_replaced_composer(&mut self) -> Task<Message> {
        if self.composer.as_ref().is_some_and(Composer::worth_keeping) {
            self.save_draft(false)
        } else {
            Task::none()
        }
    }

    /// A new, empty message, showing the window.
    pub(super) fn compose_new(&mut self) -> Task<Message> {
        let show = self.show_window();
        let compose = cosmic::Application::update(self, Message::Compose(ComposeKind::New));
        Task::batch([show, compose])
    }

    /// Shows message `id` (from the panel applet), in the folder it is in.
    pub(super) fn open_from_outside(&mut self, id: MessageId) -> Task<Message> {
        let summary = self
            .service
            .as_ref()
            .ok()
            .and_then(|s| s.conversation(id).ok())
            .and_then(|c| c.into_iter().find(|m| m.id == id));
        match summary {
            Some(m) => cosmic::Application::update(
                self,
                Message::NotificationClicked(m.account_id, m.folder_id, Some(id)),
            ),
            None => self.show_window(),
        }
    }

    /// Opens the composer for a `mailto:` link, showing the window.
    pub(super) fn compose_mailto(&mut self, url: &str) -> Task<Message> {
        let Some(draft) = mail_core::compose::from_mailto(url) else {
            tracing::warn!("not a mailto link");
            return self.show_window();
        };
        tracing::info!("composing from a mailto link");
        // A message being written is kept: its draft is saved first.
        let save = self.save_replaced_composer();
        self.composer = Some(Composer::new(
            fl!("new-message"),
            &self.accounts,
            None,
            draft,
        ));
        Task::batch([save, self.show_window()])
    }
}
