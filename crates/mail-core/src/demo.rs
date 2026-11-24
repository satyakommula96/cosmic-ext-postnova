// SPDX-License-Identifier: GPL-3.0-only

//! In-memory sample mailbox used until real sync exists.

use chrono::{Duration, Utc};

use crate::error::{Error, Result};
use crate::models::*;

#[derive(Debug, Clone)]
pub struct DemoStore {
    accounts: Vec<Account>,
    folders: Vec<Folder>,
    messages: Vec<(MessageSummary, MessageBody)>,
}

impl Default for DemoStore {
    fn default() -> Self {
        Self::new()
    }
}

impl DemoStore {
    pub fn new() -> Self {
        let accounts = vec![
            Account {
                id: 1,
                name: "Personal".into(),
                email: "me@example.com".into(),
                color: [0x4c, 0x9a, 0xff],
            },
            Account {
                id: 2,
                name: "Work".into(),
                email: "me@work.example".into(),
                color: [0xf5, 0x8a, 0x3c],
            },
        ];
        let mut folders = Vec::new();
        let mut next = 1;
        for account in &accounts {
            for (name, role) in [
                ("Inbox", Some(FolderRole::Inbox)),
                ("Drafts", Some(FolderRole::Drafts)),
                ("Sent", Some(FolderRole::Sent)),
                ("Archive", Some(FolderRole::Archive)),
                ("Junk", Some(FolderRole::Junk)),
                ("Trash", Some(FolderRole::Trash)),
            ] {
                folders.push(Folder {
                    id: next,
                    account_id: account.id,
                    name: name.into(),
                    role,
                    unread: 0,
                });
                next += 1;
            }
        }

        let samples = [
            (
                1,
                "Ada Lovelace",
                "ada@example.org",
                "Notes on the analytical engine",
                "I've attached my notes on the engine. Let me know what you think about the section on loops.",
            ),
            (
                1,
                "COSMIC Team",
                "news@example.net",
                "What's new this month",
                "A roundup of new applets, settings and fixes.",
            ),
            (
                2,
                "Grace Hopper",
                "grace@work.example",
                "Compiler review tomorrow",
                "Can we move the review to 10am? I'd like to walk through the new linker first.",
            ),
            (
                2,
                "Build Bot",
                "ci@work.example",
                "Nightly build passed",
                "All 412 tests passed on main.",
            ),
            (
                1,
                "Alan Turing",
                "alan@example.org",
                "Re: Lunch on Friday",
                "Friday works for me. The usual place?",
            ),
        ];
        let now = Utc::now();
        let messages = samples
            .iter()
            .enumerate()
            .map(|(i, (account_id, name, email, subject, text))| {
                let inbox = folders
                    .iter()
                    .find(|f| f.account_id == *account_id && f.role == Some(FolderRole::Inbox))
                    .map(|f| f.id)
                    .unwrap_or_default();
                let id = i as MessageId + 1;
                (
                    MessageSummary {
                        id,
                        account_id: *account_id,
                        folder_id: inbox,
                        from: Address {
                            name: Some((*name).into()),
                            email: (*email).into(),
                        },
                        subject: (*subject).into(),
                        preview: text.chars().take(80).collect(),
                        date: now - Duration::hours(i as i64 * 7),
                        unread: i % 2 == 0,
                        flagged: i == 2,
                    },
                    MessageBody {
                        id,
                        to: vec![],
                        cc: vec![],
                        text: (*text).into(),
                        html: None,
                    },
                )
            })
            .collect::<Vec<_>>();

        for (summary, _) in &messages {
            if summary.unread {
                if let Some(f) = folders.iter_mut().find(|f| f.id == summary.folder_id) {
                    f.unread += 1;
                }
            }
        }
        Self {
            accounts,
            folders,
            messages,
        }
    }

    pub fn accounts(&self) -> &[Account] {
        &self.accounts
    }

    pub fn folders(&self, account_id: AccountId) -> Vec<&Folder> {
        self.folders
            .iter()
            .filter(|f| f.account_id == account_id)
            .collect()
    }

    pub fn folder(&self, id: FolderId) -> Result<&Folder> {
        self.folders
            .iter()
            .find(|f| f.id == id)
            .ok_or(Error::FolderNotFound(id))
    }

    /// Messages in one folder, newest first.
    pub fn messages(&self, folder_id: FolderId) -> Vec<MessageSummary> {
        self.sorted(|m| m.folder_id == folder_id)
    }

    /// Inbox messages from every account, newest first.
    pub fn unified_inbox(&self) -> Vec<MessageSummary> {
        let inboxes: Vec<FolderId> = self
            .folders
            .iter()
            .filter(|f| f.role == Some(FolderRole::Inbox))
            .map(|f| f.id)
            .collect();
        self.sorted(|m| inboxes.contains(&m.folder_id))
    }

    pub fn body(&self, id: MessageId) -> Option<&MessageBody> {
        self.messages
            .iter()
            .find(|(s, _)| s.id == id)
            .map(|(_, b)| b)
    }

    pub fn set_unread(&mut self, id: MessageId, unread: bool) {
        let Some((summary, _)) = self.messages.iter_mut().find(|(s, _)| s.id == id) else {
            return;
        };
        if summary.unread == unread {
            return;
        }
        summary.unread = unread;
        if let Some(f) = self.folders.iter_mut().find(|f| f.id == summary.folder_id) {
            f.unread = if unread {
                f.unread + 1
            } else {
                f.unread.saturating_sub(1)
            };
        }
    }

    fn sorted(&self, keep: impl Fn(&MessageSummary) -> bool) -> Vec<MessageSummary> {
        let mut list: Vec<_> = self
            .messages
            .iter()
            .map(|(s, _)| s)
            .filter(|s| keep(s))
            .cloned()
            .collect();
        list.sort_by_key(|m| std::cmp::Reverse(m.date));
        list
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unified_inbox_spans_accounts_newest_first() {
        let store = DemoStore::new();
        let list = store.unified_inbox();
        assert_eq!(list.len(), 5);
        assert!(list.windows(2).all(|w| w[0].date >= w[1].date));
        assert!(list.iter().any(|m| m.account_id == 1) && list.iter().any(|m| m.account_id == 2));
    }

    #[test]
    fn marking_read_updates_folder_count() {
        let mut store = DemoStore::new();
        let msg = store
            .unified_inbox()
            .into_iter()
            .find(|m| m.unread)
            .unwrap();
        let before = store.folder(msg.folder_id).unwrap().unread;
        store.set_unread(msg.id, false);
        assert_eq!(store.folder(msg.folder_id).unwrap().unread, before - 1);
    }
}
