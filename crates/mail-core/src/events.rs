// SPDX-License-Identifier: GPL-3.0-only

use crate::models::AccountId;

/// Things the UI should react to. Sent on a broadcast channel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Event {
    SyncStarted(AccountId),
    SyncFinished(AccountId),
    SyncFailed(AccountId, String),
    /// Folders or messages of this account changed in the local cache.
    MailboxChanged(AccountId),
}
