// SPDX-License-Identifier: GPL-3.0-only

use cosmic::app::{Core, Task};
use cosmic::iced::Length;
use cosmic::prelude::*;
use cosmic::widget::{self, icon, nav_bar};
use mail_core::demo::DemoStore;
use mail_core::models::{FolderId, FolderRole, MessageId, MessageSummary};

use crate::fl;
use crate::pages::{message_list, reader};

pub const APP_ID: &str = "io.github.satyakommula96.CosmicMail";

/// What a sidebar entry opens.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mailbox {
    Unified,
    Folder(FolderId),
}

#[derive(Debug, Clone)]
pub enum Message {
    SelectMessage(MessageId),
    SetUnread(MessageId, bool),
}

pub struct App {
    core: Core,
    nav: nav_bar::Model,
    store: DemoStore,
    messages: Vec<MessageSummary>,
    selected: Option<MessageId>,
}

impl cosmic::Application for App {
    type Executor = cosmic::executor::Default;
    type Flags = ();
    type Message = Message;
    const APP_ID: &'static str = APP_ID;

    fn core(&self) -> &Core {
        &self.core
    }

    fn core_mut(&mut self) -> &mut Core {
        &mut self.core
    }

    fn init(core: Core, _flags: ()) -> (Self, Task<Message>) {
        let mut app = App {
            core,
            nav: nav_bar::Model::default(),
            store: DemoStore::new(),
            messages: Vec::new(),
            selected: None,
        };
        app.rebuild_nav();
        app.reload_messages();
        let title = match app.core.main_window_id() {
            Some(id) => app.set_window_title(fl!("app-title"), id),
            None => Task::none(),
        };
        (app, title)
    }

    fn nav_model(&self) -> Option<&nav_bar::Model> {
        Some(&self.nav)
    }

    fn on_nav_select(&mut self, id: nav_bar::Id) -> Task<Message> {
        self.nav.activate(id);
        self.selected = None;
        self.reload_messages();
        Task::none()
    }

    fn update(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::SelectMessage(id) => {
                self.selected = Some(id);
                self.set_unread(id, false);
            }
            Message::SetUnread(id, unread) => self.set_unread(id, unread),
        }
        Task::none()
    }

    fn view(&self) -> Element<'_, Message> {
        let accounts = self.store.accounts();
        let show_account = matches!(self.active_mailbox(), Some(Mailbox::Unified));
        let list = message_list::view(&self.messages, self.selected, accounts, show_account);

        let selected = self.selected.and_then(|id| {
            let summary = self.messages.iter().find(|m| m.id == id)?;
            Some((summary, self.store.body(id)?))
        });
        let reader = reader::view(selected);

        // On narrow windows show one pane at a time.
        if self.core.is_condensed() {
            return if self.selected.is_some() {
                reader
            } else {
                list
            };
        }

        widget::row::with_capacity(4)
            .push(
                widget::container(list)
                    .width(Length::Fixed(380.0))
                    .height(Length::Fill),
            )
            .push(widget::divider::vertical::default())
            .push(
                widget::container(reader)
                    .width(Length::Fill)
                    .height(Length::Fill),
            )
            .into()
    }

    fn on_escape(&mut self) -> Task<Message> {
        self.selected = None;
        Task::none()
    }
}

impl App {
    fn active_mailbox(&self) -> Option<Mailbox> {
        self.nav.active_data::<Mailbox>().copied()
    }

    fn rebuild_nav(&mut self) {
        let active = self.active_mailbox();
        self.nav.clear();
        self.nav
            .insert()
            .text(fl!("all-inboxes"))
            .icon(icon::from_name("mail-inbox-symbolic"))
            .data(Mailbox::Unified);

        for account in self.store.accounts() {
            let folders = self.store.folders(account.id);
            let mut first = true;
            for folder in folders {
                let label = match folder.unread {
                    0 => folder_label(folder.role, &folder.name),
                    n => format!("{}  ({n})", folder_label(folder.role, &folder.name)),
                };
                let entry = self
                    .nav
                    .insert()
                    .text(label)
                    .icon(icon::from_name(folder_icon(folder.role)))
                    .indent(if first { 0 } else { 1 })
                    .divider_above(first)
                    .data(Mailbox::Folder(folder.id));
                if first {
                    // The account's inbox doubles as its header in Phase 0.
                    entry.text(format!(
                        "{} — {}",
                        account.name,
                        folder_label(folder.role, &folder.name)
                    ));
                }
                first = false;
            }
        }

        let target = active.unwrap_or(Mailbox::Unified);
        let id = self
            .nav
            .iter()
            .find(|id| self.nav.data::<Mailbox>(*id) == Some(&target));
        if let Some(id) = id {
            self.nav.activate(id);
        }
    }

    fn reload_messages(&mut self) {
        self.messages = match self.active_mailbox() {
            Some(Mailbox::Folder(id)) => self.store.messages(id),
            _ => self.store.unified_inbox(),
        };
    }

    fn set_unread(&mut self, id: MessageId, unread: bool) {
        self.store.set_unread(id, unread);
        if let Some(m) = self.messages.iter_mut().find(|m| m.id == id) {
            m.unread = unread;
        }
        self.rebuild_nav();
    }
}

fn folder_label(role: Option<FolderRole>, name: &str) -> String {
    match role {
        Some(FolderRole::Inbox) => fl!("folder-inbox"),
        Some(FolderRole::Drafts) => fl!("folder-drafts"),
        Some(FolderRole::Sent) => fl!("folder-sent"),
        Some(FolderRole::Archive) => fl!("folder-archive"),
        Some(FolderRole::Junk) => fl!("folder-junk"),
        Some(FolderRole::Trash) => fl!("folder-trash"),
        None => name.to_owned(),
    }
}

fn folder_icon(role: Option<FolderRole>) -> &'static str {
    match role {
        Some(FolderRole::Inbox) => "mail-inbox-symbolic",
        Some(FolderRole::Drafts) => "document-edit-symbolic",
        Some(FolderRole::Sent) => "mail-send-symbolic",
        Some(FolderRole::Archive) => "mail-archive-symbolic",
        Some(FolderRole::Junk) => "mail-mark-junk-symbolic",
        Some(FolderRole::Trash) => "user-trash-symbolic",
        None => "folder-symbolic",
    }
}
