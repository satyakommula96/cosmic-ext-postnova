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

impl Account {
    /// What the app calls the account: its label, or the display name.
    pub fn title(&self) -> &str {
        if self.config.label.trim().is_empty() {
            &self.config.name
        } else {
            self.config.label.trim()
        }
    }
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
    /// Replied to (`\Answered`).
    pub answered: bool,
    pub has_attachments: bool,
    /// Gmail labels (user labels only).
    pub labels: Vec<String>,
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
    /// How to unsubscribe, from the List-Unsubscribe headers.
    #[serde(default)]
    pub unsubscribe: Option<Unsubscribe>,
    /// A meeting invitation (a `text/calendar` part), or a cancellation or
    /// answer to one.
    #[serde(default)]
    pub invite: Option<Box<crate::calendar::Invite>>,
    /// Signed or encrypted: opened with [`crate::crypto::unlock`].
    #[serde(default)]
    pub protection: Option<crate::crypto::Protection>,
}

/// A mailing list's unsubscribe method, safest first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Unsubscribe {
    /// RFC 8058: one POST, no page to open.
    OneClick(String),
    /// Send a message to this address.
    Mail(String),
    /// Only a web page.
    Web(String),
}

impl Unsubscribe {
    /// Reads `List-Unsubscribe` (`<mailto:…>, <https://…>`) and
    /// `List-Unsubscribe-Post`.
    pub fn from_headers(list: &str, post: Option<&str>) -> Option<Self> {
        let links: Vec<&str> = list
            .split(',')
            .filter_map(|p| {
                let p = p.trim();
                p.strip_prefix('<')
                    .and_then(|p| p.strip_suffix('>'))
                    .or(Some(p).filter(|p| !p.is_empty()))
            })
            .map(str::trim)
            .collect();
        let web = links
            .iter()
            .find(|l| l.to_ascii_lowercase().starts_with("https://"));
        let mail = links
            .iter()
            .find(|l| l.to_ascii_lowercase().starts_with("mailto:"));
        let one_click = post.is_some_and(|p| {
            p.to_ascii_lowercase()
                .replace(' ', "")
                .contains("list-unsubscribe=one-click")
        });
        match (web, mail) {
            (Some(url), _) if one_click => Some(Self::OneClick((*url).to_owned())),
            (_, Some(to)) => Some(Self::Mail(
                to[7..].split('?').next().unwrap_or("").trim().to_owned(),
            ))
            .filter(|u| matches!(u, Self::Mail(a) if a.contains('@'))),
            (Some(url), None) => Some(Self::Web((*url).to_owned())),
            _ => None,
        }
        .or_else(|| web.map(|u| Self::Web((*u).to_owned())))
    }
}

/// A message to send.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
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
    pub attachments: Vec<OutgoingAttachment>,
    /// An iCalendar answer to an invitation (`METHOD:REPLY`), sent as a
    /// `text/calendar` alternative to `text`.
    pub calendar: Option<String>,
    /// Sign the message (with the sender's key).
    pub sign: bool,
    /// Encrypt it for every recipient and the sender.
    pub encrypt: bool,
    /// OpenPGP or S/MIME, for `sign` and `encrypt`.
    pub scheme: crate::crypto::Scheme,
}

/// A file attached to a message being sent.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OutgoingAttachment {
    pub name: String,
    pub mime_type: String,
    #[serde(with = "base64_bytes")]
    pub data: std::sync::Arc<Vec<u8>>,
}

impl std::fmt::Debug for OutgoingAttachment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OutgoingAttachment")
            .field("name", &self.name)
            .field("mime_type", &self.mime_type)
            .field("bytes", &self.data.len())
            .finish()
    }
}

/// A MIME type from a file name's extension.
pub fn guess_mime(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "pdf" => "application/pdf",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "svg" => "image/svg+xml",
        "txt" | "log" | "md" => "text/plain",
        "csv" => "text/csv",
        "html" | "htm" => "text/html",
        "ics" => "text/calendar",
        "json" => "application/json",
        "zip" => "application/zip",
        "gz" | "tgz" => "application/gzip",
        "doc" => "application/msword",
        "docx" => "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        "xls" => "application/vnd.ms-excel",
        "xlsx" => "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        "ppt" => "application/vnd.ms-powerpoint",
        "pptx" => "application/vnd.openxmlformats-officedocument.presentationml.presentation",
        "odt" => "application/vnd.oasis.opendocument.text",
        "ods" => "application/vnd.oasis.opendocument.spreadsheet",
        "mp3" => "audio/mpeg",
        "mp4" => "video/mp4",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::Unsubscribe;

    #[test]
    fn unsubscribe_prefers_one_click_then_mail_then_web() {
        let list = "<mailto:leave@list.example?subject=unsub>, <https://list.example/u/123>";
        assert_eq!(
            Unsubscribe::from_headers(list, Some("List-Unsubscribe=One-Click")),
            Some(Unsubscribe::OneClick("https://list.example/u/123".into()))
        );
        assert_eq!(
            Unsubscribe::from_headers(list, None),
            Some(Unsubscribe::Mail("leave@list.example".into()))
        );
        assert_eq!(
            Unsubscribe::from_headers("<https://list.example/u/1>", None),
            Some(Unsubscribe::Web("https://list.example/u/1".into()))
        );
        assert_eq!(
            Unsubscribe::from_headers("<http://insecure.example/u>", None),
            None,
            "plain http is ignored"
        );
    }
}

/// Attachment bytes as base64 in stored (JSON) messages.
mod base64_bytes {
    use base64::Engine;
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<S: Serializer>(
        data: &std::sync::Arc<Vec<u8>>,
        s: S,
    ) -> Result<S::Ok, S::Error> {
        s.serialize_str(&base64::engine::general_purpose::STANDARD.encode(data.as_slice()))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        d: D,
    ) -> Result<std::sync::Arc<Vec<u8>>, D::Error> {
        let text = String::deserialize(d)?;
        base64::engine::general_purpose::STANDARD
            .decode(text)
            .map(std::sync::Arc::new)
            .map_err(serde::de::Error::custom)
    }
}
