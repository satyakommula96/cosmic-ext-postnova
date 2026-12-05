// SPDX-License-Identifier: GPL-3.0-only

use crate::models::{AccountId, MessageSummary};

/// Things the UI should react to. Sent on a broadcast channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    SyncStarted(AccountId),
    SyncFinished(AccountId),
    SyncFailed(AccountId, String),
    /// A sync could not reach the server (no network): the app shows it is
    /// offline and tries again.
    SyncOffline(AccountId),
    /// A sync was stopped to make way for a new one
    /// ([`crate::MailService::restart_syncs`]): it reports nothing else.
    SyncStopped(AccountId),
    /// Folders or messages of this account changed in the local cache.
    MailboxChanged(AccountId),
    /// New unread messages arrived in an inbox or one of the user's own
    /// folders (Gmail labels), all from one folder. Not sent for the first
    /// sync of a folder, so adding an account does not flood notifications.
    NewMail(AccountId, Vec<MessageSummary>),
    /// Older mail is being downloaded: account, folder name, messages
    /// cached and in the folder ("Download all older mail").
    Backfill(AccountId, String, u32, u32),
    /// The outbox gained, lost or retried a message.
    OutboxChanged,
    /// A message from the outbox was sent (its subject).
    OutboxSent(AccountId, String),
}
