// SPDX-License-Identifier: GPL-3.0-only

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::config::AccountConfig;

pub type AccountId = i64;
pub type FolderId = i64;
pub type MessageId = i64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Account {
    pub id: AccountId,
    pub config: AccountConfig,
    /// Colour used to tell accounts apart in the unified inbox (RGB).
    pub color: [u8; 3],
}

/// The special-use role of a folder (RFC 6154), or `None` for user folders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FolderRole {
    Inbox,
    Drafts,
    Sent,
    Archive,
    Junk,
    Trash,
}

impl FolderRole {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inbox => "inbox",
            Self::Drafts => "drafts",
            Self::Sent => "sent",
            Self::Archive => "archive",
            Self::Junk => "junk",
            Self::Trash => "trash",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "inbox" => Self::Inbox,
            "drafts" => Self::Drafts,
            "sent" => Self::Sent,
            "archive" => Self::Archive,
            "junk" => Self::Junk,
            "trash" => Self::Trash,
            _ => return None,
        })
    }

    /// Sort order in the sidebar.
    pub fn rank(role: Option<Self>) -> u8 {
        match role {
            Some(Self::Inbox) => 0,
            Some(Self::Drafts) => 1,
            Some(Self::Sent) => 2,
            Some(Self::Archive) => 3,
            Some(Self::Junk) => 4,
            Some(Self::Trash) => 5,
            None => 6,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Folder {
    pub id: FolderId,
    pub account_id: AccountId,
    /// Full IMAP mailbox name, e.g. `INBOX` or `[Gmail]/Sent Mail`.
    pub path: String,
    /// Last path segment, for display.
    pub name: String,
    pub role: Option<FolderRole>,
    pub unread: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Address {
    pub name: Option<String>,
    pub email: String,
}

impl Address {
    pub fn display(&self) -> &str {
        self.name
            .as_deref()
            .filter(|n| !n.is_empty())
            .unwrap_or(&self.email)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageSummary {
    pub id: MessageId,
    pub account_id: AccountId,
    pub folder_id: FolderId,
    pub uid: u32,
    pub from: Address,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub subject: String,
    pub preview: String,
    pub date: DateTime<Utc>,
    pub unread: bool,
    pub flagged: bool,
    pub message_id: Option<String>,
    pub thread_key: Option<String>,
    /// Messages in this message's conversation (1 when not threaded).
    pub thread_count: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attachment {
    pub name: String,
    pub mime_type: String,
    pub size: usize,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MessageBody {
    pub id: MessageId,
    pub text: String,
    pub html: Option<String>,
    pub attachments: Vec<Attachment>,
    /// Images referenced from the HTML as `cid:` (content id, MIME type, bytes).
    #[serde(default)]
    pub inline_images: Vec<(String, String, Vec<u8>)>,
}

/// A message to send.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outgoing {
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub bcc: Vec<Address>,
    pub subject: String,
    pub text: String,
    /// Message-ID being replied to (angle brackets optional).
    pub in_reply_to: Option<String>,
    /// Earlier Message-IDs of the conversation, oldest first.
    pub references: Vec<String>,
    /// Message-ID of a saved draft of this message, removed once it is sent.
    pub draft_id: Option<String>,
    /// HTML version of `text`, sent alongside it when present.
    pub html: Option<String>,
}
