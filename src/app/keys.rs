// SPDX-License-Identifier: GPL-3.0-only

//! Keyboard shortcuts: what each does in the current state.

use super::*;

impl App {
    /// Starts renders for expanded HTML messages that have none for the
    /// current width, scale and image setting.
    /// Runs a keyboard shortcut against the open conversation.
    pub(super) fn run_shortcut(&mut self, shortcut: Shortcut) -> Task<Message> {
        match shortcut {
            Shortcut::Help => {
                self.show_help = true;
                Task::none()
            }
            Shortcut::Quit => self.quit(),
            Shortcut::Search => cosmic::widget::text_input::focus(search_id()),
            _ => match self.shortcut_message(shortcut) {
                Some(message) => cosmic::Application::update(self, message),
                None => Task::none(),
            },
        }
    }

    pub(super) fn shortcut_message(&self, shortcut: Shortcut) -> Option<Message> {
        let head = self.selected;
        let summary = || head.and_then(|id| self.messages.iter().find(|m| m.id == id));
        Some(match shortcut {
            Shortcut::Compose => Message::Compose(ComposeKind::New),
            Shortcut::Send => {
                self.composer.as_ref()?;
                Message::Composer(composer::Msg::Send)
            }
            Shortcut::Refresh => Message::Refresh,
            Shortcut::SelectAll => Message::PickAll,
            Shortcut::Copy => {
                self.page_select.as_ref()?.text.as_ref()?;
                Message::CopySelection
            }
            Shortcut::Next => Message::Step(1),
            Shortcut::Previous => Message::Step(-1),
            Shortcut::Settings => Message::OpenSettings,
            Shortcut::Folder(n) => {
                const ORDER: [FolderRole; 6] = [
                    FolderRole::Inbox,
                    FolderRole::Sent,
                    FolderRole::Archive,
                    FolderRole::Junk,
                    FolderRole::Trash,
                    FolderRole::Drafts,
                ];
                let role = *ORDER.get(usize::from(n).checked_sub(1)?)?;
                Message::SelectMailbox(Mailbox::Combined(role))
            }
            Shortcut::SaveDraft => {
                self.composer.as_ref()?;
                Message::Composer(composer::Msg::SaveDraft)
            }
            Shortcut::Attach => {
                self.composer.as_ref()?;
                Message::Composer(composer::Msg::Attach)
            }
            Shortcut::Discard => {
                self.composer.as_ref()?;
                Message::Composer(composer::Msg::Discard)
            }
            Shortcut::Help | Shortcut::Search | Shortcut::Quit => return None,
            // The rest act on the open conversation, not while writing.
            _ if self.composer.is_some() => return None,
            Shortcut::Reply => Message::Compose(ComposeKind::Reply(head?, ReplyKind::Sender)),
            Shortcut::ReplyAll => Message::Compose(ComposeKind::Reply(head?, ReplyKind::All)),
            Shortcut::Forward => Message::Compose(ComposeKind::Forward(head?)),
            Shortcut::Archive => Message::Move(head?, Destination::Archive),
            Shortcut::Delete => Message::Delete(head?),
            Shortcut::Junk => Message::Move(head?, Destination::Junk),
            Shortcut::MoveToInbox => Message::Move(head?, Destination::Inbox),
            Shortcut::CopySender => Message::CopyAddress(summary()?.from.email.clone()),
            Shortcut::CloseMessage => {
                let id = head?;
                if self.tabs.iter().any(|t| t.0 == id) {
                    Message::CloseTab(id)
                } else {
                    Message::CloseReader
                }
            }
            Shortcut::Star => {
                let m = summary()?;
                Message::SetFlagged(m.id, !m.flagged)
            }
            Shortcut::ToggleRead => {
                let m = summary()?;
                Message::SetUnread(m.id, !m.unread)
            }
        })
    }
}
