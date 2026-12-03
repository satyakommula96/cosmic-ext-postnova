// SPDX-License-Identifier: GPL-3.0-only

//! Message tabs above the reader.

use super::*;

impl App {
    /// Takes a message out of the list at once (the server catches up in
    /// the background) and opens the one after it.
    /// Records `id` in the tab bar: it replaces the tab that showed
    /// `previous`, or is added; its subject is filled in.
    pub(super) fn note_tab(&mut self, previous: Option<MessageId>, id: MessageId) {
        let subject = self.tab_subject(id);
        if let Some(tab) = self.tabs.iter_mut().find(|t| t.0 == id) {
            tab.1 = subject;
        } else if let Some(tab) = previous.and_then(|p| self.tabs.iter_mut().find(|t| t.0 == p)) {
            *tab = (id, subject);
        } else {
            self.tabs.push((id, subject));
        }
    }

    pub(super) fn tab_subject(&self, id: MessageId) -> String {
        self.conversation
            .first()
            .filter(|_| self.selected == Some(id))
            .or_else(|| self.messages.iter().find(|m| m.id == id))
            .map(|m| m.subject.clone())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| fl!("no-subject"))
    }

    /// Closes a tab; closing the active one shows its neighbour.
    pub(super) fn close_tab(&mut self, id: MessageId) -> Task<Message> {
        let Some(index) = self.tabs.iter().position(|t| t.0 == id) else {
            return Task::none();
        };
        self.tabs.remove(index);
        if self.tabs.is_empty() {
            self.tabs_shown = false;
        }
        if self.selected != Some(id) {
            return Task::none();
        }
        self.selected = None;
        self.clear_reader();
        let next = self
            .tabs
            .get(index)
            .or_else(|| index.checked_sub(1).and_then(|i| self.tabs.get(i)))
            .map(|t| t.0);
        match next {
            Some(next) => cosmic::Application::update(self, Message::Open(next)),
            None => Task::none(),
        }
    }

    /// Tabs for open messages, shown when there is more than one.
    pub(super) fn tab_bar(&self) -> Option<Element<'_, Message>> {
        // One message needs no tabs, unless tabs were opened and one is left.
        if self.tabs.len() < 2 && !(self.tabs_shown && self.tabs.len() == 1) {
            return None;
        }
        let spacing = cosmic::theme::spacing();
        let tabs = self.tabs.iter().map(|(id, subject)| {
            let active = self.selected == Some(*id);
            let mut title: String = subject.chars().take(28).collect();
            if subject.chars().count() > 28 {
                title.push('…');
            }
            let label = if active {
                widget::text::heading(title)
            } else {
                widget::text::body(title)
            }
            .wrapping(cosmic::iced::widget::text::Wrapping::None);
            // The close button keeps clear of the tab's rounded edge, so its
            // highlight does not run into the tab's outline.
            let content = widget::row::with_capacity(2)
                .spacing(spacing.space_xs)
                .align_y(Alignment::Center)
                .push(label)
                .push(
                    widget::button::icon(icon::from_name("window-close-symbolic").size(12))
                        .padding(spacing.space_xxxs)
                        .on_press(Message::CloseTab(*id)),
                );
            widget::button::custom(content)
                .class(cosmic::theme::Button::Text)
                .selected(active)
                .padding([
                    spacing.space_xxxs,
                    spacing.space_xxs,
                    spacing.space_xxxs,
                    spacing.space_s,
                ])
                .on_press(Message::Open(*id))
                .into()
        });
        Some(
            widget::scrollable::horizontal(
                widget::row::with_children(tabs)
                    .spacing(spacing.space_xxs)
                    .padding([spacing.space_xxs, spacing.space_s]),
            )
            .into(),
        )
    }
}
