// SPDX-License-Identifier: GPL-3.0-only

//! The main and composer windows, quitting, and the unread count on the title and icon.

use super::*;

impl App {
    /// Hands an outbox message to the server.
    pub(super) fn send_outgoing(&mut self, generation: u64) -> Task<Message> {
        let Ok(service) = self.service.clone() else {
            return Task::none();
        };
        let Some(outgoing) = self
            .outbox
            .iter_mut()
            .find(|o| o.generation == generation && !o.sending)
        else {
            return Task::none();
        };
        let (account, message) = match outgoing.composer.outgoing() {
            Ok(m) => m,
            Err(e) => {
                return cosmic::task::future(async move { Message::Sent(generation, Err(e)) });
            }
        };
        outgoing.sending = true;
        outgoing.composer.sending = true;
        cosmic::task::future(async move {
            // No connection: kept in the outbox and sent when back online.
            let result = service
                .send_or_queue(account, message)
                .await
                .map(|queued| (account, queued));
            Message::Sent(generation, result.map_err(|e| e.to_string()))
        })
    }

    /// Quits, first sending messages still in their undo window.
    pub(super) fn quit(&mut self) -> Task<Message> {
        // Asked again while sending: quit anyway.
        if self.outbox.is_empty() || self.quit_when_sent {
            return cosmic::iced::exit();
        }
        tracing::info!(waiting = self.outbox.len(), "sending before quitting");
        self.quit_when_sent = true;
        let waiting: Vec<u64> = self
            .outbox
            .iter()
            .filter(|o| !o.sending)
            .map(|o| o.generation)
            .collect();
        Task::batch(waiting.into_iter().map(|g| self.send_outgoing(g)))
    }

    /// Runs on without a window: frees what only the window needed and,
    /// the first time, says that mail is still being checked.
    pub(super) fn hide_window(&mut self) -> Task<Message> {
        tracing::info!("window closed; running in the background");
        self.forget_window();
        if self.settings.background_hint_shown {
            return Task::none();
        }
        self.settings.background_hint_shown = true;
        self.settings.save();
        cosmic::task::future(async {
            let shown = tokio::task::spawn_blocking(|| {
                let handle = notify_rust::Notification::new()
                    .appname(&fl!("app-title"))
                    .icon(APP_ID)
                    .summary(&fl!("background-hint-title"))
                    .body(&fl!("background-hint-body"))
                    .hint(notify_rust::Hint::DesktopEntry(APP_ID.into()))
                    .action("quit", &fl!("quit"))
                    .show()?;
                let mut quit = false;
                handle.wait_for_action(|action| quit = action == "quit");
                Ok::<_, notify_rust::error::Error>(quit)
            })
            .await;
            match shown {
                Ok(Ok(true)) => return Message::Quit,
                Ok(Err(e)) => tracing::warn!("could not show notification: {e}"),
                _ => {}
            }
            Message::Done(Ok(()))
        })
    }

    /// The main window has closed: drops it and what only it needed.
    pub(super) fn forget_window(&mut self) {
        self.core.set_main_window_id(None);
        self.resizing = None;
        self.pages.clear();
        self.renderer.retain([]);
        self.reader_measured.set(0.0);
    }

    /// Opens the main window again after it was closed, or raises it.
    pub(super) fn show_window(&mut self) -> Task<Message> {
        if let Some(id) = self.core.main_window_id() {
            return cosmic::iced::window::gain_focus(id);
        }
        tracing::info!("opening the window");
        let (id, opened) = cosmic::iced::window::open(crate::background::window_settings());
        self.core.set_main_window_id(Some(id));
        let title = self.set_window_title(self.window_title(), id);
        Task::batch([opened.discard(), title])
    }

    /// Opens or closes the composer's own window to match: open while a
    /// message is being written in a window (by setting, or popped out),
    /// unless it was put back in the main window; closed with the message.
    pub(super) fn sync_composer_window(&mut self) -> Task<Message> {
        if self.composer.is_none() {
            self.composer_docked = false;
            self.composer_popped = false;
            return match self.composer_window.take() {
                Some(id) => cosmic::iced::window::close(id),
                None => Task::none(),
            };
        }
        let wanted = (self.settings.composer_window || self.composer_popped)
            && !self.composer_docked
            && self.core.main_window_id().is_some();
        if !wanted || self.composer_window.is_some() {
            return Task::none();
        }
        tracing::info!("opening the composer in its own window");
        let (id, opened) =
            cosmic::iced::window::open(crate::background::composer_window_settings());
        self.composer_window = Some(id);
        if let Some(composer) = &mut self.composer {
            composer.windowed = true;
        }
        let title = self.set_window_title(fl!("new-message"), id);
        Task::batch([opened.discard(), title])
    }

    /// Inbox unread count, on the window title and the app icon, when it
    /// changes.
    pub(super) fn update_badge(&mut self) -> Task<Message> {
        let count = self.inbox_unread();
        if self.badge == Some(count) {
            return Task::none();
        }
        self.badge = Some(count);
        let title = match self.core.main_window_id() {
            Some(id) => self.set_window_title(self.window_title(), id),
            None => Task::none(),
        };
        let Some(connection) = self.dbus.clone() else {
            return title;
        };
        let badge = cosmic::task::future(async move {
            crate::badge::set_count(connection, count).await;
            Message::Done(Ok(()))
        });
        Task::batch([title, badge])
    }

    pub(super) fn inbox_unread(&self) -> u32 {
        self.folders
            .values()
            .flatten()
            .filter(|f| f.role == Some(FolderRole::Inbox))
            .map(|f| f.unread)
            .sum()
    }

    /// "COSMIC Mail", or "COSMIC Mail (3)" with unread mail in the inboxes
    /// (COSMIC's dock shows no badges yet, so the title carries the count).
    pub(super) fn window_title(&self) -> String {
        match self.inbox_unread() {
            0 => fl!("app-title"),
            count => fl!("app-title-unread", count = count),
        }
    }
}
