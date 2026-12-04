// SPDX-License-Identifier: GPL-3.0-only

//! Accounts, folders and messages: syncing, loading, deferred actions, notifications and opening protected mail.

use super::*;

impl App {
    pub(super) fn sync_all(&self) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        if self.accounts.is_empty() {
            return Task::none();
        }
        // Per-account failures arrive as SyncFailed events.
        cosmic::task::future(async move {
            let _ = service.sync_all().await;
            Message::Done(Ok(()))
        })
    }

    pub(super) fn remove_and_advance(&mut self, id: MessageId) -> Task<Message> {
        self.tabs.retain(|t| t.0 != id);
        let Some(index) = self.messages.iter().position(|m| m.id == id) else {
            return Task::none();
        };
        self.messages.remove(index);
        if self.selected != Some(id) {
            return Task::none();
        }
        self.selected = None;
        self.clear_reader();
        let next = self
            .messages
            .get(index)
            .or_else(|| index.checked_sub(1).and_then(|i| self.messages.get(i)))
            .map(|m| m.id);
        match next {
            Some(next) => cosmic::Application::update(self, Message::Open(next)),
            None => Task::none(),
        }
    }

    /// Shows a message as read-only, selectable text.
    pub(super) fn show_selectable(&mut self, id: MessageId) {
        if !self.select_text.contains_key(&id)
            && let Some(text) = self.message_text(id)
        {
            self.select_text.insert(
                id,
                cosmic::iced::widget::text_editor::Content::with_text(&text),
            );
        }
    }

    /// A message's plain text (what the simple view shows).
    pub(super) fn message_text(&self, id: MessageId) -> Option<String> {
        match self.bodies.get(&id) {
            Some(BodyState::Loaded(body, ..)) => Some(body.text.clone()),
            _ => None,
        }
    }

    /// The new messages to notify about: those in an inbox or a folder
    /// picked in Settings, and not announced before.
    pub(super) fn worth_announcing(
        &mut self,
        messages: Vec<MessageSummary>,
    ) -> Vec<MessageSummary> {
        const REMEMBER: usize = 1000;
        let mut fresh = Vec::with_capacity(messages.len());
        for m in messages {
            let wanted = self.roles.get(&m.folder_id) == Some(&FolderRole::Inbox)
                || self.settings.notify_folders.contains(&m.folder_id);
            if !wanted {
                continue;
            }
            if let Some(id) = &m.message_id {
                if self.notified.contains(id) {
                    continue;
                }
                self.notified.push_back(id.clone());
                if self.notified.len() > REMEMBER {
                    self.notified.pop_front();
                }
            }
            fresh.push(m);
        }
        fresh
    }

    /// Shows the inboxes' unread count on the app icon when it changes.
    /// Checks signed and opens encrypted messages that are shown expanded
    /// and not looked at yet.
    pub(super) fn unlock_missing(&mut self) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let wanted: Vec<MessageId> = self
            .expanded
            .iter()
            .copied()
            .filter(|id| !self.secure.contains_key(id))
            .filter(|id| {
                matches!(
                    self.bodies.get(id),
                    Some(BodyState::Loaded(b, ..)) if b.protection.is_some()
                )
            })
            .collect();
        Task::batch(wanted.into_iter().map(|id| {
            self.secure.insert(id, Secure::Opening);
            let service = service.clone();
            cosmic::task::future(async move {
                Message::Unlocked(id, service.unlock(id).await.map_err(|e| e.to_string()))
            })
        }))
    }

    pub(super) fn clear_reader(&mut self) {
        self.move_menu = false;
        self.pages.clear();
        self.select_text.clear();
        self.hover = None;
        self.conversation.clear();
        self.bodies.clear();
        self.expanded.clear();
    }

    /// Shows a cached body at once or starts downloading it.
    pub(super) fn load_body(&mut self, id: MessageId) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        if matches!(
            self.bodies.get(&id),
            Some(BodyState::Loaded(..) | BodyState::Loading)
        ) {
            return Task::none();
        }
        match service.cached_body(id) {
            Ok(Some(body)) => {
                self.bodies.insert(id, BodyState::loaded(body));
                Task::none()
            }
            _ => {
                self.bodies.insert(id, BodyState::Loading);
                cosmic::task::future(async move {
                    Message::BodyLoaded(id, service.body(id).await.map_err(|e| e.to_string()))
                })
            }
        }
    }

    /// Loads bodies of expanded messages that have none yet (e.g. a reply
    /// that just arrived in the open conversation).
    pub(super) fn load_missing_bodies(&mut self) -> Task<Message> {
        let missing: Vec<MessageId> = self
            .expanded
            .iter()
            .copied()
            .filter(|id| !self.bodies.contains_key(id))
            .collect();
        Task::batch(
            missing
                .into_iter()
                .map(|id| self.load_body(id))
                .collect::<Vec<_>>(),
        )
    }

    /// The messages an action on conversation head `id` applies to: those
    /// of the conversation in the same folder.
    pub(super) fn thread_ids(&self, id: MessageId) -> Vec<MessageId> {
        let Some(head) = self.messages.iter().find(|m| m.id == id) else {
            return vec![id];
        };
        let ids: Vec<MessageId> = self
            .conversation
            .iter()
            .filter(|m| m.folder_id == head.folder_id && self.selected == Some(id))
            .map(|m| m.id)
            .collect();
        if ids.is_empty() { vec![id] } else { ids }
    }

    /// Starts an undo window for an action; it reaches the server when the
    /// window closes unless Undo is pressed.
    pub(super) fn defer(
        &mut self,
        ids: Vec<MessageId>,
        kind: PendingKind,
        conversations: usize,
    ) -> Task<Message> {
        if ids.is_empty() {
            return Task::none();
        }
        self.pending_gen += 1;
        let generation = self.pending_gen;
        self.pending.push(Pending {
            generation,
            ids,
            kind,
        });
        let text = match kind {
            PendingKind::Move(Destination::Archive) => fl!("undo-archived", count = conversations),
            PendingKind::Move(Destination::Junk) => fl!("undo-junk", count = conversations),
            PendingKind::Move(_) => fl!("undo-moved", count = conversations),
            PendingKind::Delete => fl!("undo-deleted", count = conversations),
            PendingKind::MarkRead => fl!("undo-marked-read", count = conversations),
        };
        let toast = widget::toaster::Toast::new(text)
            .duration(widget::toaster::Duration::Custom(UNDO_WINDOW))
            .action(fl!("undo"), move |_| Message::Undo(generation));
        let toast = self.toasts.push(toast).map(cosmic::Action::App);
        let commit = cosmic::task::future(async move {
            tokio::time::sleep(UNDO_WINDOW).await;
            Message::CommitPending(generation)
        });
        Task::batch([toast, commit])
    }

    /// The messages of conversation `head` in the folder it is listed from.
    pub(super) fn folder_thread_ids(&self, head: MessageId) -> Vec<MessageId> {
        let Some(summary) = self.messages.iter().find(|m| m.id == head) else {
            return vec![head];
        };
        let Ok(service) = &self.service else {
            return vec![head];
        };
        let ids: Vec<MessageId> = service
            .conversation(head)
            .unwrap_or_default()
            .into_iter()
            .filter(|m| m.folder_id == summary.folder_id)
            .map(|m| m.id)
            .collect();
        if ids.is_empty() { vec![head] } else { ids }
    }

    pub(super) fn set_unread_many(&mut self, ids: Vec<MessageId>, unread: bool) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        cosmic::task::future(async move {
            Message::Done(
                service
                    .set_unread_many(&ids, unread)
                    .await
                    .map_err(|e| e.to_string()),
            )
        })
    }

    pub(super) fn set_unread(&mut self, id: MessageId, unread: bool) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        if let Some(m) = self.messages.iter_mut().find(|m| m.id == id) {
            m.unread = unread;
        }
        cosmic::task::future(async move {
            Message::Done(
                service
                    .set_unread(id, unread)
                    .await
                    .map_err(|e| e.to_string()),
            )
        })
    }

    /// Re-reads accounts, folders and messages from the cache.
    pub(super) fn reload(&mut self) {
        let Ok(service) = &self.service else { return };
        self.accounts = service.accounts().unwrap_or_default();
        self.my_addresses = self
            .accounts
            .iter()
            .map(|a| a.config.email.clone())
            .collect();
        self.rebuild_nav();
        self.account_labels = self
            .accounts
            .iter()
            .map(|a| a.config.email.clone())
            .collect();
        self.reload_messages();
    }

    pub(super) fn rebuild_nav(&mut self) {
        let Ok(service) = &self.service else { return };
        self.folders = self
            .accounts
            .iter()
            .map(|a| (a.id, service.folders(a.id).unwrap_or_default()))
            .collect();
        self.roles = self
            .folders
            .values()
            .flatten()
            .filter_map(|f| Some((f.id, f.role?)))
            .collect();
        self.starred = service.starred_count().unwrap_or(0);
        self.move_targets = self
            .folders
            .iter()
            .map(|(account, folders)| {
                // The first entry is the label shown before a choice.
                let names = std::iter::once(fl!("move-to"))
                    .chain(folders.iter().map(sidebar::folder_label))
                    .collect();
                let ids = folders.iter().map(|f| f.id).collect();
                (*account, (names, ids))
            })
            .collect();
        // Keep the current view if it still exists, else show the inbox.
        let valid = match self.active {
            Mailbox::Folder(id) => self.folders.values().flatten().any(|f| f.id == id),
            Mailbox::Combined(_) => self.accounts.len() > 1,
            Mailbox::Starred => true,
        };
        if !valid {
            self.active = match self.accounts.first().and_then(|a| self.inbox_of(a.id)) {
                Some(inbox) if self.accounts.len() == 1 => Mailbox::Folder(inbox),
                _ => Mailbox::Combined(FolderRole::Inbox),
            };
        }
    }

    pub(super) fn folder_exists(&self, folder: FolderId) -> bool {
        self.folders.values().flatten().any(|f| f.id == folder)
    }

    pub(super) fn inbox_of(&self, account: AccountId) -> Option<FolderId> {
        self.folders
            .get(&account)?
            .iter()
            .find(|f| f.role == Some(FolderRole::Inbox))
            .map(|f| f.id)
    }

    pub(super) fn account_of_folder(&self, folder: FolderId) -> Option<AccountId> {
        self.folders
            .iter()
            .find(|(_, fs)| fs.iter().any(|f| f.id == folder))
            .map(|(a, _)| *a)
    }

    /// Reads the list again, here and now (it is quick in small folders,
    /// and callers expect it updated at once).
    pub(super) fn reload_messages(&mut self) {
        let Ok(service) = &self.service else { return };
        // A list still being read elsewhere is out of date now.
        self.list_generation += 1;
        self.list_loading = false;
        let list = read_list(service, self.list_query());
        self.show_list(list);
    }

    /// Reads the list on another thread, so opening a big folder does not
    /// stall the window: the list fills in when it arrives
    /// (`Message::ListLoaded`).
    pub(super) fn load_messages(&mut self) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        self.list_generation += 1;
        self.list_loading = true;
        // Not the last folder's mail meanwhile: it could be acted on.
        self.messages.clear();
        self.picked.clear();
        let generation = self.list_generation;
        let query = self.list_query();
        cosmic::task::future(async move {
            let list = tokio::task::spawn_blocking(move || read_list(&service, query))
                .await
                .unwrap_or_default();
            Message::ListLoaded(generation, list)
        })
    }

    /// A list read by `load_messages`, unless another was asked for since.
    pub(super) fn list_loaded(&mut self, generation: u64, list: Vec<MessageSummary>) {
        if generation == self.list_generation {
            self.list_loading = false;
            self.show_list(list);
        }
    }

    /// What the list shows: the search, or else the open mailbox.
    fn list_query(&self) -> (Option<String>, Option<Mailbox>) {
        let search = Some(self.search.clone()).filter(|s| !s.trim().is_empty());
        (search, self.active_mailbox())
    }

    /// Puts a freshly read list in place, filtered, keeping the open
    /// conversation and the picked messages that are still listed.
    fn show_list(&mut self, list: Vec<MessageSummary>) {
        let Ok(service) = &self.service else { return };
        let filter = self.list_filter;
        // The open conversation stays listed even once it no longer
        // matches (e.g. it was just read under the Unread filter).
        let keep = self.selected;
        let list: Vec<_> = list
            .into_iter()
            .filter(|m| {
                Some(m.id) == keep
                    || match filter {
                        ListFilter::All => true,
                        ListFilter::Unread => m.unread,
                        ListFilter::Starred => m.flagged,
                    }
            })
            .collect();
        let selected_thread = self
            .selected
            .and_then(|id| self.messages.iter().find(|m| m.id == id))
            .map(|m| (m.thread_key.clone(), m.folder_id));
        self.messages = list;
        // Conversations waiting out their undo window stay hidden, or
        // read when being marked read.
        let ids_of = |read: bool| -> HashSet<MessageId> {
            self.pending
                .iter()
                .filter(|p| matches!(p.kind, PendingKind::MarkRead) == read)
                .flat_map(|p| p.ids.iter().copied())
                .collect()
        };
        let (hidden, read) = (ids_of(false), ids_of(true));
        self.messages.retain(|m| !hidden.contains(&m.id));
        for m in self.messages.iter_mut().filter(|m| read.contains(&m.id)) {
            m.unread = false;
        }
        self.picked
            .retain(|id| self.messages.iter().any(|m| m.id == *id));
        let Some(id) = self.selected else { return };
        // A new reply makes a different message the conversation's head.
        let head = self.messages.iter().find(|m| m.id == id).or_else(|| {
            let (key, folder) = selected_thread.as_ref()?;
            key.as_ref()?;
            self.messages
                .iter()
                .find(|m| m.thread_key == *key && m.folder_id == *folder)
        });
        match head.map(|m| m.id) {
            Some(head) => {
                self.selected = Some(head);
                if let Ok(convo) = service.conversation(head) {
                    for m in &convo {
                        if !self.conversation.iter().any(|c| c.id == m.id) {
                            self.expanded.insert(m.id);
                        }
                    }
                    self.conversation = convo;
                }
            }
            None => {
                self.selected = None;
                self.clear_reader();
            }
        }
    }
}

/// The list for `App::list_query`'s answer, from the database.
fn read_list(
    service: &MailService,
    (search, mailbox): (Option<String>, Option<Mailbox>),
) -> Vec<MessageSummary> {
    let result = match (search, mailbox) {
        (Some(search), _) => service.search(&search, SEARCH_LIMIT),
        (None, Some(Mailbox::Folder(id))) => service.threads(id, LIST_LIMIT),
        (None, Some(Mailbox::Combined(role))) => service.role_threads(role, LIST_LIMIT),
        (None, Some(Mailbox::Starred)) => service.starred_threads(LIST_LIMIT),
        (None, None) => service.unified_threads(LIST_LIMIT),
    };
    result
        .map_err(|e| tracing::warn!("could not read the message list: {e}"))
        .unwrap_or_default()
}

impl App {
    /// Schedules another sync while offline: after 15 s, then 30 s, 1, 2,
    /// and every 5 minutes.
    pub(super) fn retry_later(&mut self) -> Task<Message> {
        const FIRST: Duration = Duration::from_secs(15);
        const LONGEST: Duration = Duration::from_secs(300);
        let wait = match self.retry_after {
            Some(previous) => (previous * 2).min(LONGEST),
            None => FIRST,
        };
        self.retry_after = Some(wait);
        self.retry_gen += 1;
        let generation = self.retry_gen;
        cosmic::task::future(async move {
            tokio::time::sleep(wait).await;
            Message::RetrySync(generation)
        })
    }
}
