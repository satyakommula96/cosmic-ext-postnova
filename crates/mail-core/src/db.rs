// SPDX-License-Identifier: GPL-3.0-only

//! Local SQLite cache of accounts, folders, message headers and bodies.

use std::path::Path;

use chrono::{DateTime, TimeZone, Utc};
use rusqlite::{Connection, OptionalExtension, Row, params};

use crate::config::AccountConfig;
use crate::error::{Error, Result};
use crate::models::*;

const MIGRATIONS: &[&str] = &[
    r#"
CREATE TABLE accounts (
    id      INTEGER PRIMARY KEY,
    config  TEXT NOT NULL,
    color   INTEGER NOT NULL
);
CREATE TABLE folders (
    id           INTEGER PRIMARY KEY,
    account_id   INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    path         TEXT NOT NULL,
    name         TEXT NOT NULL,
    role         TEXT,
    uid_validity INTEGER,
    UNIQUE (account_id, path)
);
CREATE TABLE messages (
    id          INTEGER PRIMARY KEY,
    folder_id   INTEGER NOT NULL REFERENCES folders(id) ON DELETE CASCADE,
    uid         INTEGER NOT NULL,
    message_id  TEXT,
    subject     TEXT NOT NULL,
    from_addr   TEXT NOT NULL,
    to_addr     TEXT NOT NULL,
    cc_addr     TEXT NOT NULL,
    date        INTEGER NOT NULL,
    unread      INTEGER NOT NULL,
    flagged     INTEGER NOT NULL,
    preview     TEXT NOT NULL DEFAULT '',
    UNIQUE (folder_id, uid)
);
CREATE INDEX messages_by_date ON messages (folder_id, date DESC);
CREATE TABLE bodies (
    message_id INTEGER PRIMARY KEY REFERENCES messages(id) ON DELETE CASCADE,
    raw        BLOB NOT NULL
);
"#,
    r#"
-- What the server reported at the last complete sync, to skip unchanged folders.
ALTER TABLE folders ADD COLUMN uid_next INTEGER;
ALTER TABLE folders ADD COLUMN modseq INTEGER;
ALTER TABLE folders ADD COLUMN message_count INTEGER;
"#,
    r#"
-- Conversations. Cached headers lack the threading fields, so the cache is
-- emptied once and refilled by the next sync.
ALTER TABLE messages ADD COLUMN thread_key TEXT;
CREATE INDEX messages_by_thread ON messages (thread_key);
DELETE FROM messages;
UPDATE folders SET uid_validity = NULL, uid_next = NULL, modseq = NULL, message_count = NULL;
"#,
    r#"
-- Every Message-ID a message references, so conversations can be joined
-- whichever order their messages arrive in. Cache refilled once more.
CREATE TABLE refs (
    message_id INTEGER NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    ref        TEXT NOT NULL
);
CREATE INDEX refs_by_ref ON refs (ref);
CREATE INDEX messages_by_lower_id ON messages (lower(message_id));
DELETE FROM messages;
UPDATE folders SET uid_validity = NULL, uid_next = NULL, modseq = NULL, message_count = NULL;
"#,
    r#"
-- People seen in mail, for address autocomplete. Filled as mail arrives;
-- existing mail is backfilled once by Db::open.
CREATE TABLE contacts (
    email     TEXT PRIMARY KEY,
    name      TEXT,
    score     INTEGER NOT NULL DEFAULT 0,
    last_seen INTEGER NOT NULL DEFAULT 0
);
"#,
    r#"
-- Full-text index of message bodies (rowid = messages.id), for search.
CREATE VIRTUAL TABLE message_text USING fts5(body, tokenize = 'unicode61 remove_diacritics 2');
CREATE TRIGGER message_text_cleanup AFTER DELETE ON messages BEGIN
    DELETE FROM message_text WHERE rowid = old.id;
END;
"#,
    r#"
-- Replied-to (\Answered) and has-attachments markers for the message list.
-- Clearing modseq makes the next sync read every message's flags again.
ALTER TABLE messages ADD COLUMN answered INTEGER NOT NULL DEFAULT 0;
ALTER TABLE messages ADD COLUMN has_attachments INTEGER NOT NULL DEFAULT 0;
UPDATE folders SET modseq = NULL;
"#,
    r#"
-- Gmail labels (JSON list) shown as chips; read again on the next sync.
ALTER TABLE messages ADD COLUMN labels TEXT NOT NULL DEFAULT '[]';
UPDATE folders SET modseq = NULL;
"#,
    r#"
-- Messages waiting to be sent: scheduled, or kept while offline.
CREATE TABLE outbox (
    id         INTEGER PRIMARY KEY,
    account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
    send_at    INTEGER NOT NULL,
    next_try   INTEGER NOT NULL,
    attempts   INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    message    TEXT NOT NULL
);
"#,
];

/// A message in the outbox.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Queued {
    pub id: i64,
    pub account: AccountId,
    /// When it is to be sent (scheduled, or when it was first tried).
    pub send_at: DateTime<Utc>,
    /// The next attempt, after a failure.
    pub next_try: DateTime<Utc>,
    pub attempts: u32,
    pub last_error: Option<String>,
    pub message: crate::models::Outgoing,
}

/// Colours offered for accounts; new ones take the next in turn.
pub const ACCOUNT_COLORS: &[[u8; 3]] = &[
    [0x4c, 0x9a, 0xff],
    [0xf5, 0x8a, 0x3c],
    [0x3c, 0xb3, 0x71],
    [0xc0, 0x6c, 0xd8],
    [0xe0, 0x5a, 0x6b],
    [0x2a, 0xb3, 0xc0],
];

/// Header data for a message as it arrives from the server.
#[derive(Debug, Clone)]
pub struct NewMessage {
    pub uid: u32,
    pub message_id: Option<String>,
    /// Message-ID of the conversation's first message (see `parse::headers`).
    pub thread_key: Option<String>,
    /// Normalized Message-IDs from References and In-Reply-To.
    pub references: Vec<String>,
    pub subject: String,
    pub from: Address,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub date: DateTime<Utc>,
    pub unread: bool,
    pub flagged: bool,
    /// Replied to (`\Answered`).
    pub answered: bool,
    /// Likely has attachments (a `multipart/mixed` message); corrected
    /// when the body is downloaded.
    pub has_attachments: bool,
    /// Gmail labels (user labels only).
    pub labels: Vec<String>,
}

/// A message's IMAP flags as the cache keeps them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Flags {
    pub unread: bool,
    pub flagged: bool,
    pub answered: bool,
    /// Gmail labels; `None` on other servers (left unchanged).
    pub labels: Option<Vec<String>>,
}

/// A folder's server state, as reported by STATUS.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FolderState {
    pub uid_next: Option<u32>,
    pub modseq: Option<u64>,
    pub messages: Option<u32>,
}

pub struct Db {
    conn: Connection,
}

impl Db {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
            // Cached mail is private: only the owner may read the folder.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
            }
        }
        Self::init(Connection::open(path)?)
    }

    pub fn in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;")?;
        let version: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        // Migration 7 added has_attachments; fill it from cached bodies.
        let fill_attachments = version > 0 && version < 7;
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
            conn.execute_batch(&format!(
                "BEGIN; {sql}; PRAGMA user_version = {}; COMMIT;",
                i + 1
            ))?;
        }
        let db = Self { conn };
        db.backfill_contacts()?;
        db.backfill_text_index()?;
        if fill_attachments {
            db.backfill_attachments()?;
        }
        Ok(db)
    }

    /// Fills the contacts table from cached mail the first time it is empty.
    fn backfill_contacts(&self) -> Result<()> {
        let empty: bool =
            self.conn
                .query_row("SELECT NOT EXISTS (SELECT 1 FROM contacts)", [], |r| {
                    r.get(0)
                })?;
        let has_mail: bool =
            self.conn
                .query_row("SELECT EXISTS (SELECT 1 FROM messages)", [], |r| r.get(0))?;
        if !empty || !has_mail {
            return Ok(());
        }
        let rows: Vec<(String, String, String, i64, bool)> = self
            .conn
            .prepare(
                "SELECT m.from_addr, m.to_addr, m.cc_addr, m.date, COALESCE(f.role, '') = 'sent'
                 FROM messages m JOIN folders f ON f.id = m.folder_id",
            )?
            .query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<rusqlite::Result<_>>()?;
        for (from, to, cc, date, sent) in rows {
            let from: Address = serde_json::from_str(&from).unwrap_or(Address {
                name: None,
                email: String::new(),
            });
            let to: Vec<Address> = serde_json::from_str(&to).unwrap_or_default();
            let cc: Vec<Address> = serde_json::from_str(&cc).unwrap_or_default();
            note_contacts(&self.conn, &from, &to, &cc, date, sent)?;
        }
        Ok(())
    }

    /// Marks cached messages whose downloaded bodies have attachments.
    fn backfill_attachments(&self) -> Result<()> {
        let rows: Vec<(i64, Vec<u8>)> = self
            .conn
            .prepare("SELECT message_id, raw FROM bodies")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, raw) in rows {
            let has = !crate::parse::body(id, &raw).attachments.is_empty();
            self.set_has_attachments(id, has)?;
        }
        Ok(())
    }

    /// Indexes the text of already downloaded bodies, once.
    fn backfill_text_index(&self) -> Result<()> {
        let missing: Vec<(i64, Vec<u8>)> = self
            .conn
            .prepare("SELECT message_id, raw FROM bodies WHERE message_id NOT IN (SELECT rowid FROM message_text)")?
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        for (id, raw) in missing {
            let text = crate::parse::body(id, &raw).text;
            self.conn.execute(
                "INSERT OR REPLACE INTO message_text (rowid, body) VALUES (?1, ?2)",
                params![id, text],
            )?;
        }
        Ok(())
    }

    /// Address suggestions for `query`: prefix matches first, then people
    /// you write to most, then the most recent.
    pub fn contacts(&self, query: &str, limit: usize) -> Result<Vec<Address>> {
        let q = query.trim().to_lowercase();
        if q.len() < 2 {
            return Ok(vec![]);
        }
        let escaped = q
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        let mut stmt = self.conn.prepare(
            "SELECT name, email FROM contacts
             WHERE lower(email) LIKE ?1 ESCAPE '\\' OR lower(COALESCE(name, '')) LIKE ?1 ESCAPE '\\'
             ORDER BY (lower(email) LIKE ?2 ESCAPE '\\' OR lower(COALESCE(name, '')) LIKE ?2 ESCAPE '\\') DESC,
                      score DESC, last_seen DESC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![format!("%{escaped}%"), format!("{escaped}%"), limit as i64],
            |r| {
                Ok(Address {
                    name: r.get(0)?,
                    email: r.get(1)?,
                })
            },
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    // ---- accounts -------------------------------------------------------

    pub fn insert_account(&self, config: &AccountConfig) -> Result<Account> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM accounts", [], |r| r.get(0))?;
        let color = ACCOUNT_COLORS[count as usize % ACCOUNT_COLORS.len()];
        self.conn.execute(
            "INSERT INTO accounts (config, color) VALUES (?1, ?2)",
            params![to_json(config), pack_color(color)],
        )?;
        Ok(Account {
            id: self.conn.last_insert_rowid(),
            config: config.clone(),
            color,
        })
    }

    pub fn set_account_color(&self, id: AccountId, color: [u8; 3]) -> Result<()> {
        self.conn.execute(
            "UPDATE accounts SET color = ?2 WHERE id = ?1",
            params![id, pack_color(color)],
        )?;
        Ok(())
    }

    pub fn update_account_config(&self, id: AccountId, config: &AccountConfig) -> Result<()> {
        self.conn.execute(
            "UPDATE accounts SET config = ?2 WHERE id = ?1",
            params![id, to_json(config)],
        )?;
        Ok(())
    }

    pub fn delete_account(&self, id: AccountId) -> Result<()> {
        self.conn
            .execute("DELETE FROM accounts WHERE id = ?1", [id])?;
        Ok(())
    }

    pub fn accounts(&self) -> Result<Vec<Account>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, config, color FROM accounts ORDER BY id")?;
        let rows = stmt.query_map([], |r| {
            let config: String = r.get(1)?;
            Ok((r.get::<_, i64>(0)?, config, r.get::<_, i64>(2)?))
        })?;
        rows.map(|row| {
            let (id, config, color) = row?;
            Ok(Account {
                id,
                config: from_json(&config)?,
                color: unpack_color(color),
            })
        })
        .collect()
    }

    pub fn account(&self, id: AccountId) -> Result<Account> {
        self.accounts()?
            .into_iter()
            .find(|a| a.id == id)
            .ok_or(Error::NotFound("account"))
    }

    // ---- folders --------------------------------------------------------

    /// Makes the account's folder list match `remote` (path, name, role),
    /// keeping ids of folders that still exist.
    pub fn replace_folders(
        &mut self,
        account_id: AccountId,
        remote: &[(String, String, Option<FolderRole>)],
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut upsert = tx.prepare(
                "INSERT INTO folders (account_id, path, name, role) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (account_id, path) DO UPDATE SET name = excluded.name, role = excluded.role",
            )?;
            for (path, name, role) in remote {
                upsert.execute(params![
                    account_id,
                    path,
                    name,
                    role.map(FolderRole::as_str)
                ])?;
            }
            let existing: Vec<(i64, String)> = tx
                .prepare("SELECT id, path FROM folders WHERE account_id = ?1")?
                .query_map([account_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            for (id, path) in existing {
                if !remote.iter().any(|(p, _, _)| *p == path) {
                    tx.execute("DELETE FROM folders WHERE id = ?1", [id])?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn folders(&self, account_id: AccountId) -> Result<Vec<Folder>> {
        let mut stmt = self.conn.prepare(
            "SELECT f.id, f.account_id, f.path, f.name, f.role,
                    (SELECT COUNT(*) FROM messages m WHERE m.folder_id = f.id AND m.unread)
             FROM folders f WHERE f.account_id = ?1",
        )?;
        let mut folders: Vec<Folder> = stmt
            .query_map([account_id], folder_from_row)?
            .collect::<rusqlite::Result<_>>()?;
        folders.sort_by(|a, b| {
            FolderRole::rank(a.role)
                .cmp(&FolderRole::rank(b.role))
                .then_with(|| a.path.to_lowercase().cmp(&b.path.to_lowercase()))
        });
        Ok(folders)
    }

    pub fn folder(&self, id: FolderId) -> Result<Folder> {
        self.conn
            .query_row(
                "SELECT f.id, f.account_id, f.path, f.name, f.role,
                        (SELECT COUNT(*) FROM messages m WHERE m.folder_id = f.id AND m.unread)
                 FROM folders f WHERE f.id = ?1",
                [id],
                folder_from_row,
            )
            .optional()?
            .ok_or(Error::NotFound("folder"))
    }

    pub fn folder_by_role(
        &self,
        account_id: AccountId,
        role: FolderRole,
    ) -> Result<Option<Folder>> {
        Ok(self
            .folders(account_id)?
            .into_iter()
            .find(|f| f.role == Some(role)))
    }

    pub fn uid_validity(&self, folder_id: FolderId) -> Result<Option<u32>> {
        Ok(self
            .conn
            .query_row(
                "SELECT uid_validity FROM folders WHERE id = ?1",
                [folder_id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    /// Records the folder's UIDVALIDITY. If it changed, the cached messages
    /// are no longer valid and are dropped.
    pub fn set_uid_validity(&self, folder_id: FolderId, validity: u32) -> Result<()> {
        if let Some(old) = self.uid_validity(folder_id)?
            && old != validity
        {
            self.conn
                .execute("DELETE FROM messages WHERE folder_id = ?1", [folder_id])?;
        }
        self.conn.execute(
            "UPDATE folders SET uid_validity = ?2 WHERE id = ?1",
            params![folder_id, validity],
        )?;
        Ok(())
    }

    /// (UIDNEXT, HIGHESTMODSEQ, message count) from the last complete sync.
    pub fn folder_state(&self, id: FolderId) -> Result<FolderState> {
        Ok(self.conn.query_row(
            "SELECT uid_next, modseq, message_count FROM folders WHERE id = ?1",
            [id],
            |r| {
                Ok(FolderState {
                    uid_next: r.get(0)?,
                    modseq: r.get::<_, Option<i64>>(1)?.map(|m| m as u64),
                    messages: r.get(2)?,
                })
            },
        )?)
    }

    pub fn set_folder_state(&self, id: FolderId, state: FolderState) -> Result<()> {
        self.conn.execute(
            "UPDATE folders SET uid_next = ?2, modseq = ?3, message_count = ?4 WHERE id = ?1",
            params![
                id,
                state.uid_next,
                state.modseq.map(|m| m as i64),
                state.messages
            ],
        )?;
        Ok(())
    }

    // ---- messages -------------------------------------------------------

    pub fn max_uid(&self, folder_id: FolderId) -> Result<Option<u32>> {
        Ok(self.conn.query_row(
            "SELECT MAX(uid) FROM messages WHERE folder_id = ?1",
            [folder_id],
            |r| r.get(0),
        )?)
    }

    pub fn uids(&self, folder_id: FolderId) -> Result<Vec<u32>> {
        let mut stmt = self
            .conn
            .prepare("SELECT uid FROM messages WHERE folder_id = ?1")?;
        Ok(stmt
            .query_map([folder_id], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Adds new messages (existing ones only get their flags updated) and
    /// files each into a conversation.
    pub fn insert_messages(&mut self, folder_id: FolderId, messages: &[NewMessage]) -> Result<()> {
        let account_id: AccountId = self.conn.query_row(
            "SELECT account_id FROM folders WHERE id = ?1",
            [folder_id],
            |r| r.get(0),
        )?;
        let tx = self.conn.transaction()?;
        for m in messages {
            let existing: Option<i64> = tx
                .query_row(
                    "SELECT id FROM messages WHERE folder_id = ?1 AND uid = ?2",
                    params![folder_id, m.uid],
                    |r| r.get(0),
                )
                .optional()?;
            if let Some(id) = existing {
                tx.execute(
                    "UPDATE messages SET unread = ?2, flagged = ?3, answered = ?4, labels = ?5 WHERE id = ?1",
                    params![id, m.unread, m.flagged, m.answered, to_json(&m.labels)],
                )?;
                continue;
            }
            let thread_key = resolve_thread(&tx, account_id, m)?;
            tx.execute(
                "INSERT INTO messages
                   (folder_id, uid, message_id, subject, from_addr, to_addr, cc_addr, date, unread, flagged, thread_key,
                    answered, has_attachments, labels)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
                params![
                    folder_id,
                    m.uid,
                    m.message_id,
                    m.subject,
                    to_json(&m.from),
                    to_json(&m.to),
                    to_json(&m.cc),
                    m.date.timestamp(),
                    m.unread,
                    m.flagged,
                    thread_key,
                    m.answered,
                    m.has_attachments,
                    to_json(&m.labels),
                ],
            )?;
            let row = tx.last_insert_rowid();
            let sent: bool = tx.query_row(
                "SELECT COALESCE(role, '') = 'sent' FROM folders WHERE id = ?1",
                [folder_id],
                |r| r.get(0),
            )?;
            note_contacts(&tx, &m.from, &m.to, &m.cc, m.date.timestamp(), sent)?;
            for r in &m.references {
                tx.execute(
                    "INSERT INTO refs (message_id, ref) VALUES (?1, ?2)",
                    params![row, r],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Applies server flags to cached messages, by UID. Only messages whose
    /// flags changed are written: a sync sends every message's flags, and
    /// one statement per message held the database (and the window waiting
    /// on it) for tens of milliseconds on a large folder.
    pub fn update_flags(&mut self, folder_id: FolderId, flags: &[(u32, Flags)]) -> Result<()> {
        type Cached = (bool, bool, bool, Option<String>);
        let cached: std::collections::HashMap<u32, Cached> = self
            .conn
            .prepare(
                "SELECT uid, unread, flagged, answered, labels FROM messages WHERE folder_id = ?1",
            )?
            .query_map([folder_id], |r| {
                Ok((r.get(0)?, (r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)))
            })?
            .collect::<rusqlite::Result<_>>()?;
        let changed: Vec<(u32, &Flags, Option<String>)> = flags
            .iter()
            .filter_map(|(uid, f)| {
                let labels = f.labels.as_ref().map(to_json);
                let (unread, flagged, answered, old_labels) = cached.get(uid)?;
                let same = *unread == f.unread
                    && *flagged == f.flagged
                    && *answered == f.answered
                    && (labels.is_none() || labels == *old_labels);
                (!same).then_some((*uid, f, labels))
            })
            .collect();
        if changed.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "UPDATE messages SET unread = ?3, flagged = ?4, answered = ?5,
                        labels = COALESCE(?6, labels)
                 WHERE folder_id = ?1 AND uid = ?2",
            )?;
            for (uid, f, labels) in changed {
                stmt.execute(params![
                    folder_id, uid, f.unread, f.flagged, f.answered, labels
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Drops cached messages whose UIDs are not in `keep`.
    pub fn retain_uids(
        &mut self,
        folder_id: FolderId,
        keep: &std::collections::HashSet<u32>,
    ) -> Result<usize> {
        let gone: Vec<u32> = self
            .uids(folder_id)?
            .into_iter()
            .filter(|u| !keep.contains(u))
            .collect();
        let tx = self.conn.transaction()?;
        for uid in &gone {
            tx.execute(
                "DELETE FROM messages WHERE folder_id = ?1 AND uid = ?2",
                params![folder_id, uid],
            )?;
        }
        tx.commit()?;
        Ok(gone.len())
    }

    pub fn messages(&self, folder_id: FolderId, limit: usize) -> Result<Vec<MessageSummary>> {
        self.query_messages("WHERE m.folder_id = ?1", folder_id, limit)
    }

    /// Inbox messages from every account, newest first.
    pub fn unified_inbox(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        self.query_messages("WHERE f.role = 'inbox' AND ?1 = ?1", 0, limit)
    }

    pub fn message(&self, id: MessageId) -> Result<MessageSummary> {
        self.query_messages("WHERE m.id = ?1", id, 1)?
            .pop()
            .ok_or(Error::NotFound("message"))
    }

    fn query_messages(&self, filter: &str, arg: i64, limit: usize) -> Result<Vec<MessageSummary>> {
        let sql = format!(
            "SELECT {SUMMARY_COLUMNS}, 1, m.unread
             FROM messages m JOIN folders f ON f.id = m.folder_id
             {filter} ORDER BY m.date DESC LIMIT ?2"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![arg, limit as i64], summary_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// One entry per conversation in a folder: its newest message there,
    /// how many messages the conversation has across the account (sent
    /// replies included, Trash and Junk not), and unread if any is.
    pub fn threads(&self, folder_id: FolderId, limit: usize) -> Result<Vec<MessageSummary>> {
        self.query_threads("m.folder_id = ?1", folder_id, limit)
    }

    /// Conversations in every inbox.
    pub fn unified_threads(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        self.role_threads(FolderRole::Inbox, limit)
    }

    /// Conversations in the folders with `role`, across all accounts.
    pub fn role_threads(&self, role: FolderRole, limit: usize) -> Result<Vec<MessageSummary>> {
        let filter = format!("f.role = '{}' AND ?1 = ?1", role.as_str());
        self.query_threads(&filter, 0, limit)
    }

    /// Flagged conversations across all accounts (not in Trash or Junk).
    pub fn starred_threads(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        self.query_threads(
            "m.flagged AND COALESCE(f.role, '') NOT IN ('trash', 'junk') AND ?1 = ?1",
            0,
            limit,
        )
    }

    /// How many distinct flagged messages there are (not in Trash or Junk).
    pub fn starred_count(&self) -> Result<u32> {
        Ok(self.conn.query_row(
            "SELECT COUNT(DISTINCT f.account_id || ':' || COALESCE(lower(m.message_id), m.id))
             FROM messages m JOIN folders f ON f.id = m.folder_id
             WHERE m.flagged AND COALESCE(f.role, '') NOT IN ('trash', 'junk')",
            [],
            |r| r.get(0),
        )?)
    }

    fn query_threads(&self, filter: &str, arg: i64, limit: usize) -> Result<Vec<MessageSummary>> {
        let sql = format!(
            "WITH scoped AS (
                 SELECT m.id, f.account_id, m.date, m.unread,
                        COALESCE(m.thread_key, 'id:' || m.id) AS tk
                 FROM messages m JOIN folders f ON f.id = m.folder_id
                 WHERE {filter}
             ),
             heads AS (
                 SELECT id, tk,
                        ROW_NUMBER() OVER (PARTITION BY account_id, tk ORDER BY date DESC) AS rn,
                        MAX(unread) OVER (PARTITION BY account_id, tk) AS any_unread
                 FROM scoped
             )
             SELECT {SUMMARY_COLUMNS},
                    MAX(1, (SELECT COUNT(DISTINCT COALESCE(m2.message_id, m2.id))
                            FROM messages m2 JOIN folders f2 ON f2.id = m2.folder_id
                            WHERE f2.account_id = f.account_id AND m2.thread_key = m.thread_key
                              AND COALESCE(f2.role, '') NOT IN ('trash', 'junk'))),
                    h.any_unread
             FROM heads h JOIN messages m ON m.id = h.id JOIN folders f ON f.id = m.folder_id
             WHERE h.rn = 1
             ORDER BY m.date DESC LIMIT ?2"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![arg, limit as i64], summary_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Messages matching every word of `query`, newest first, one copy
    /// each. Words match sender, recipients, subject or preview; `from:`,
    /// `to:` and `subject:` narrow a word to one field.
    /// Keeps `out` to send from `account` at `send_at`.
    pub fn queue(
        &self,
        account: AccountId,
        out: &crate::models::Outgoing,
        send_at: DateTime<Utc>,
    ) -> Result<i64> {
        let message =
            serde_json::to_string(out).map_err(|e| crate::error::Error::Message(e.to_string()))?;
        self.conn.execute(
            "INSERT INTO outbox (account_id, send_at, next_try, message) VALUES (?1, ?2, ?2, ?3)",
            params![account, send_at.timestamp(), message],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    /// Everything waiting to be sent, soonest first.
    pub fn outbox(&self) -> Result<Vec<Queued>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, account_id, send_at, next_try, attempts, last_error, message
             FROM outbox ORDER BY send_at, id",
        )?;
        let rows = stmt.query_map([], |r| {
            let message: String = r.get(6)?;
            Ok(Queued {
                id: r.get(0)?,
                account: r.get(1)?,
                send_at: DateTime::from_timestamp(r.get(2)?, 0).unwrap_or_default(),
                next_try: DateTime::from_timestamp(r.get(3)?, 0).unwrap_or_default(),
                attempts: r.get(4)?,
                last_error: r.get(5)?,
                message: serde_json::from_str(&message).unwrap_or_default(),
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn unqueue(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM outbox WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Notes a failed attempt; the next one is at `next_try`.
    pub fn queue_failed(&self, id: i64, error: &str, next_try: DateTime<Utc>) -> Result<()> {
        self.conn.execute(
            "UPDATE outbox SET attempts = attempts + 1, last_error = ?2, next_try = ?3 WHERE id = ?1",
            params![id, error, next_try.timestamp()],
        )?;
        Ok(())
    }

    /// Sends a queued message at the next chance.
    pub fn queue_now(&self, id: i64) -> Result<()> {
        let now = Utc::now().timestamp();
        self.conn.execute(
            "UPDATE outbox SET send_at = MIN(send_at, ?2), next_try = ?2 WHERE id = ?1",
            params![id, now],
        )?;
        Ok(())
    }

    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<MessageSummary>> {
        let q = crate::search::Query::parse(query);
        let mut conditions: Vec<String> = Vec::new();
        let mut args: Vec<rusqlite::types::Value> = Vec::new();
        let arg = |args: &mut Vec<rusqlite::types::Value>, v: rusqlite::types::Value| {
            args.push(v);
            args.len()
        };
        let like = |t: &str| {
            rusqlite::types::Value::Text(format!(
                "%{}%",
                t.replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_")
            ))
        };
        // A term in any of `columns`; plain words also match message
        // text, as a word prefix.
        let matches =
            |args: &mut Vec<rusqlite::types::Value>, columns: &[&str], term: &str, text: bool| {
                let n = arg(args, like(term));
                let mut any: Vec<String> = columns
                    .iter()
                    .map(|c| format!("{c} LIKE ?{n} ESCAPE '\\'"))
                    .collect();
                if text {
                    let n = arg(
                        args,
                        rusqlite::types::Value::Text(format!("\"{}\"*", term.replace('"', "\"\""))),
                    );
                    any.push(format!(
                        "m.id IN (SELECT rowid FROM message_text WHERE message_text MATCH ?{n})"
                    ));
                }
                format!("({})", any.join(" OR "))
            };
        const ANYWHERE: &[&str] = &[
            "m.subject",
            "m.from_addr",
            "m.to_addr",
            "m.cc_addr",
            "m.preview",
        ];
        for w in &q.words {
            conditions.push(matches(&mut args, ANYWHERE, w, true));
        }
        for w in &q.without {
            let c = matches(&mut args, ANYWHERE, w, true);
            conditions.push(format!("NOT {c}"));
        }
        for v in &q.from {
            conditions.push(matches(&mut args, &["m.from_addr"], v, false));
        }
        for v in &q.to {
            conditions.push(matches(&mut args, &["m.to_addr", "m.cc_addr"], v, false));
        }
        for v in &q.cc {
            conditions.push(matches(&mut args, &["m.cc_addr"], v, false));
        }
        for v in &q.subject {
            conditions.push(matches(&mut args, &["m.subject"], v, false));
        }
        if q.has_attachment {
            conditions.push("m.has_attachments".into());
        }
        match q.unread {
            Some(true) => conditions.push("m.unread".into()),
            Some(false) => conditions.push("NOT m.unread".into()),
            None => {}
        }
        if q.starred {
            conditions.push("m.flagged".into());
        }
        if let Some(ts) = q.before_ts() {
            let n = arg(&mut args, ts.into());
            conditions.push(format!("m.date < ?{n}"));
        }
        if let Some(ts) = q.after_ts() {
            let n = arg(&mut args, ts.into());
            conditions.push(format!("m.date >= ?{n}"));
        }
        if let Some(folder) = &q.folder {
            // A role (`in:sent`) or a folder name or path (`in:jira`).
            let n = arg(&mut args, folder.clone().into());
            conditions.push(format!(
                "(f.role = ?{n} OR lower(f.name) = ?{n} OR lower(f.path) = ?{n})"
            ));
        }
        if conditions.is_empty() {
            return Ok(vec![]);
        }
        let sql = format!(
            "WITH hits AS (
                 SELECT m.id,
                        ROW_NUMBER() OVER (
                            PARTITION BY f.account_id, COALESCE(m.message_id, 'id:' || m.id)
                            ORDER BY (f.role = 'inbox') DESC, m.id
                        ) AS rn
                 FROM messages m JOIN folders f ON f.id = m.folder_id
                 WHERE {}
             )
             SELECT {SUMMARY_COLUMNS}, 1, m.unread
             FROM hits h JOIN messages m ON m.id = h.id JOIN folders f ON f.id = m.folder_id
             WHERE h.rn = 1
             ORDER BY m.date DESC LIMIT {}",
            conditions.join(" AND "),
            limit
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(rusqlite::params_from_iter(args.iter()), summary_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    /// Every message of the conversation `id` belongs to, oldest first, one
    /// copy each (Gmail shows a message in several folders). Trash and Junk
    /// are left out unless the message itself is there.
    pub fn conversation(&self, id: MessageId) -> Result<Vec<MessageSummary>> {
        let head = self.message(id)?;
        let Some(key) = head.thread_key.clone() else {
            return Ok(vec![head]);
        };
        let sql = format!(
            "SELECT {SUMMARY_COLUMNS}, 1, m.unread
             FROM messages m JOIN folders f ON f.id = m.folder_id
             WHERE m.thread_key = ?1 AND f.account_id = ?2
               AND (COALESCE(f.role, '') NOT IN ('trash', 'junk') OR m.folder_id = ?3)
             ORDER BY m.date ASC"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let all: Vec<MessageSummary> = stmt
            .query_map(
                params![key, head.account_id, head.folder_id],
                summary_from_row,
            )?
            .collect::<rusqlite::Result<_>>()?;
        // Keep one copy per Message-ID, preferring the one in the head's folder.
        let mut out: Vec<MessageSummary> = Vec::with_capacity(all.len());
        for m in all {
            let dup = out
                .iter()
                .position(|o| o.message_id.is_some() && o.message_id == m.message_id);
            match dup {
                Some(i) if m.folder_id == head.folder_id => out[i] = m,
                Some(_) => {}
                None => out.push(m),
            }
        }
        Ok(out)
    }

    pub fn delete_messages(&mut self, ids: &[MessageId]) -> Result<()> {
        let tx = self.conn.transaction()?;
        for id in ids {
            tx.execute("DELETE FROM messages WHERE id = ?1", [id])?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn set_unread(&self, id: MessageId, unread: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET unread = ?2 WHERE id = ?1",
            params![id, unread],
        )?;
        Ok(())
    }

    pub fn set_answered(&self, id: MessageId, answered: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET answered = ?2 WHERE id = ?1",
            params![id, answered],
        )?;
        Ok(())
    }

    pub fn set_has_attachments(&self, id: MessageId, has: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET has_attachments = ?2 WHERE id = ?1",
            params![id, has],
        )?;
        Ok(())
    }

    /// Cached copies of the message with this Message-ID in an account.
    pub fn ids_by_message_id(
        &self,
        account: AccountId,
        message_id: &str,
    ) -> Result<Vec<MessageId>> {
        let id = crate::parse::normalize_id(message_id);
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.message_id FROM messages m JOIN folders f ON f.id = m.folder_id
             WHERE f.account_id = ?1 AND m.message_id IS NOT NULL",
        )?;
        let rows = stmt.query_map(params![account], |r| {
            Ok((r.get::<_, MessageId>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (mid, value) = row?;
            if crate::parse::normalize_id(&value) == id {
                out.push(mid);
            }
        }
        Ok(out)
    }

    pub fn set_flagged(&self, id: MessageId, flagged: bool) -> Result<()> {
        self.conn.execute(
            "UPDATE messages SET flagged = ?2 WHERE id = ?1",
            params![id, flagged],
        )?;
        Ok(())
    }

    /// Messages without a cached body, newest first.
    pub fn missing_bodies(
        &self,
        folder_id: FolderId,
        limit: usize,
    ) -> Result<Vec<(MessageId, u32)>> {
        let mut stmt = self.conn.prepare(
            "SELECT m.id, m.uid FROM messages m LEFT JOIN bodies b ON b.message_id = m.id
             WHERE m.folder_id = ?1 AND b.message_id IS NULL ORDER BY m.date DESC LIMIT ?2",
        )?;
        let rows = stmt.query_map(params![folder_id, limit as i64], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn store_body(&self, id: MessageId, raw: &[u8], preview: &str, text: &str) -> Result<()> {
        self.conn.execute(
            "INSERT OR REPLACE INTO message_text (rowid, body) VALUES (?1, ?2)",
            params![id, text],
        )?;
        self.conn.execute(
            "INSERT OR REPLACE INTO bodies (message_id, raw) VALUES (?1, ?2)",
            params![id, raw],
        )?;
        self.conn.execute(
            "UPDATE messages SET preview = ?2 WHERE id = ?1",
            params![id, preview],
        )?;
        Ok(())
    }

    pub fn raw_body(&self, id: MessageId) -> Result<Option<Vec<u8>>> {
        Ok(self
            .conn
            .query_row("SELECT raw FROM bodies WHERE message_id = ?1", [id], |r| {
                r.get(0)
            })
            .optional()?)
    }
}

fn folder_from_row(r: &Row<'_>) -> rusqlite::Result<Folder> {
    let role: Option<String> = r.get(4)?;
    Ok(Folder {
        id: r.get(0)?,
        account_id: r.get(1)?,
        path: r.get(2)?,
        name: r.get(3)?,
        role: role.as_deref().and_then(FolderRole::parse),
        unread: r.get(5)?,
    })
}

/// Records the people on a message. Recipients of mail you sent count
/// most; automated senders are never suggested.
fn note_contacts(
    conn: &rusqlite::Connection,
    from: &Address,
    to: &[Address],
    cc: &[Address],
    date: i64,
    sent: bool,
) -> Result<()> {
    let mut upsert = conn.prepare_cached(
        "INSERT INTO contacts (email, name, score, last_seen) VALUES (?1, ?2, ?3, ?4)
         ON CONFLICT (email) DO UPDATE SET
           score = score + excluded.score,
           last_seen = max(last_seen, excluded.last_seen),
           name = COALESCE(excluded.name, name)",
    )?;
    let people: Vec<(&Address, i64)> = if sent {
        to.iter().chain(cc).map(|a| (a, 3)).collect()
    } else {
        std::iter::once((from, 1))
            .chain(cc.iter().map(|a| (a, 1)))
            .collect()
    };
    for (a, weight) in people {
        let email = a.email.trim().to_lowercase();
        if email.is_empty() || !email.contains('@') || is_automated(&email) {
            continue;
        }
        let name = a
            .name
            .as_deref()
            .map(str::trim)
            .filter(|n| !n.is_empty() && !n.contains('@'));
        upsert.execute(params![email, name, weight, date])?;
    }
    Ok(())
}

fn is_automated(email: &str) -> bool {
    let local = email.split('@').next().unwrap_or("");
    [
        "noreply",
        "no-reply",
        "no_reply",
        "donotreply",
        "do-not-reply",
        "notification",
        "notifications",
        "mailer-daemon",
        "bounce",
        "postmaster",
    ]
    .iter()
    .any(|p| local.contains(p))
}

/// Picks the conversation for a new message: any conversation it references,
/// that references it, or that shares a reference with it. When it links
/// several, they are merged into one.
fn resolve_thread(
    tx: &rusqlite::Transaction<'_>,
    account: AccountId,
    m: &NewMessage,
) -> Result<Option<String>> {
    let own = m
        .message_id
        .as_deref()
        .map(crate::parse::normalize_id)
        .filter(|id| !id.is_empty());
    let mut ids: Vec<String> = m.references.clone();
    ids.extend(own.clone());
    if ids.is_empty() {
        return Ok(m.thread_key.clone());
    }
    let list = vec!["?"; ids.len()].join(",");
    let sql = format!(
        "SELECT DISTINCT m.thread_key FROM messages m JOIN folders f ON f.id = m.folder_id
         WHERE f.account_id = ? AND m.thread_key IS NOT NULL AND (
               lower(m.message_id) IN ({list})
            OR m.thread_key IN ({list})
            OR m.id IN (SELECT message_id FROM refs WHERE ref IN ({list})))"
    );
    let mut args: Vec<&dyn rusqlite::ToSql> = vec![&account];
    for _ in 0..3 {
        args.extend(ids.iter().map(|i| i as &dyn rusqlite::ToSql));
    }
    let mut keys: Vec<String> = tx
        .prepare(&sql)?
        .query_map(args.as_slice(), |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    keys.sort();
    let Some(chosen) = keys.first().cloned() else {
        return Ok(m.thread_key.clone());
    };
    for other in &keys[1..] {
        tx.execute(
            "UPDATE messages SET thread_key = ?1 WHERE thread_key = ?2
               AND folder_id IN (SELECT id FROM folders WHERE account_id = ?3)",
            params![chosen, other, account],
        )?;
    }
    Ok(Some(chosen))
}

const SUMMARY_COLUMNS: &str =
    "m.id, f.account_id, m.folder_id, m.uid, m.from_addr, m.to_addr, m.cc_addr,
     m.subject, m.preview, m.date, m.unread, m.flagged, m.message_id, m.thread_key,
     m.answered, m.has_attachments, m.labels";

/// Reads [`SUMMARY_COLUMNS`] followed by thread size and "any unread".
fn summary_from_row(r: &Row<'_>) -> rusqlite::Result<MessageSummary> {
    let json = |i: usize| -> rusqlite::Result<String> { r.get(i) };
    let date: i64 = r.get(9)?;
    Ok(MessageSummary {
        id: r.get(0)?,
        account_id: r.get(1)?,
        folder_id: r.get(2)?,
        uid: r.get(3)?,
        from: serde_json::from_str(&json(4)?).unwrap_or(Address {
            name: None,
            email: String::new(),
        }),
        to: serde_json::from_str(&json(5)?).unwrap_or_default(),
        cc: serde_json::from_str(&json(6)?).unwrap_or_default(),
        subject: r.get(7)?,
        preview: r.get(8)?,
        date: Utc.timestamp_opt(date, 0).single().unwrap_or_default(),
        unread: r.get::<_, bool>(10)? || r.get::<_, bool>(18)?,
        flagged: r.get(11)?,
        message_id: r.get(12)?,
        thread_key: r.get(13)?,
        answered: r.get(14)?,
        has_attachments: r.get(15)?,
        labels: serde_json::from_str(&json(16)?).unwrap_or_default(),
        thread_count: r.get(17)?,
    })
}

fn to_json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("model types always serialize")
}

fn from_json<T: serde::de::DeserializeOwned>(s: &str) -> Result<T> {
    serde_json::from_str(s)
        .map_err(|e| Error::Db(rusqlite::Error::ToSqlConversionFailure(e.into())))
}

fn pack_color([r, g, b]: [u8; 3]) -> i64 {
    (i64::from(r) << 16) | (i64::from(g) << 8) | i64::from(b)
}

fn unpack_color(c: i64) -> [u8; 3] {
    [(c >> 16) as u8, (c >> 8) as u8, c as u8]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::guess_config;

    fn msg(uid: u32, hours_ago: i64, unread: bool) -> NewMessage {
        NewMessage {
            uid,
            message_id: Some(format!("{uid}@test")),
            thread_key: Some(format!("{uid}@test")),
            references: vec![],
            subject: format!("Message {uid}"),
            from: Address {
                name: Some("Ada".into()),
                email: "ada@example.org".into(),
            },
            to: vec![],
            cc: vec![],
            date: Utc::now() - chrono::Duration::hours(hours_ago),
            unread,
            flagged: false,
            answered: false,
            has_attachments: false,
            labels: vec![],
        }
    }

    #[test]
    fn account_label_and_colour_are_saved() {
        let (db, account, _) = setup();
        assert_eq!(account.title(), "Me");
        let mut config = account.config.clone();
        config.label = "Work".into();
        db.update_account_config(account.id, &config).unwrap();
        db.set_account_color(account.id, ACCOUNT_COLORS[3]).unwrap();
        let saved = db.account(account.id).unwrap();
        assert_eq!(saved.title(), "Work");
        assert_eq!(saved.color, ACCOUNT_COLORS[3]);
    }

    fn setup() -> (Db, Account, FolderId) {
        let mut db = Db::in_memory().unwrap();
        let account = db
            .insert_account(&guess_config("Me", "me@example.org"))
            .unwrap();
        db.replace_folders(
            account.id,
            &[
                ("INBOX".into(), "INBOX".into(), Some(FolderRole::Inbox)),
                ("Sent".into(), "Sent".into(), Some(FolderRole::Sent)),
                ("Projects".into(), "Projects".into(), None),
            ],
        )
        .unwrap();
        let inbox = db
            .folder_by_role(account.id, FolderRole::Inbox)
            .unwrap()
            .unwrap()
            .id;
        (db, account, inbox)
    }

    #[test]
    fn accounts_round_trip() {
        let (db, account, _) = setup();
        assert_eq!(db.accounts().unwrap(), vec![account.clone()]);
        assert_eq!(
            db.account(account.id).unwrap().config.email,
            "me@example.org"
        );
    }

    #[test]
    fn folders_sorted_by_role_and_pruned() {
        let (mut db, account, inbox) = setup();
        let names: Vec<_> = db
            .folders(account.id)
            .unwrap()
            .into_iter()
            .map(|f| f.path)
            .collect();
        assert_eq!(names, ["INBOX", "Sent", "Projects"]);

        db.replace_folders(
            account.id,
            &[("INBOX".into(), "INBOX".into(), Some(FolderRole::Inbox))],
        )
        .unwrap();
        let folders = db.folders(account.id).unwrap();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].id, inbox, "existing folder keeps its id");
    }

    #[test]
    fn messages_newest_first_with_unread_count() {
        let (mut db, _, inbox) = setup();
        db.insert_messages(inbox, &[msg(1, 5, true), msg(2, 1, true), msg(3, 3, false)])
            .unwrap();
        let uids: Vec<_> = db
            .messages(inbox, 10)
            .unwrap()
            .into_iter()
            .map(|m| m.uid)
            .collect();
        assert_eq!(uids, [2, 3, 1]);
        assert_eq!(db.folder(inbox).unwrap().unread, 2);
        assert_eq!(db.max_uid(inbox).unwrap(), Some(3));
        assert_eq!(db.unified_inbox(10).unwrap().len(), 3);
    }

    #[test]
    fn uid_validity_change_drops_cache() {
        let (mut db, _, inbox) = setup();
        db.set_uid_validity(inbox, 1).unwrap();
        db.insert_messages(inbox, &[msg(1, 1, true)]).unwrap();
        db.set_uid_validity(inbox, 1).unwrap();
        assert_eq!(db.messages(inbox, 10).unwrap().len(), 1);
        db.set_uid_validity(inbox, 2).unwrap();
        assert!(db.messages(inbox, 10).unwrap().is_empty());
    }

    #[test]
    fn retain_and_flags() {
        let (mut db, _, inbox) = setup();
        db.insert_messages(inbox, &[msg(1, 1, true), msg(2, 2, true)])
            .unwrap();
        db.update_flags(
            inbox,
            &[(
                1,
                Flags {
                    unread: false,
                    flagged: true,
                    answered: true,
                    labels: Some(vec!["Work".into()]),
                },
            )],
        )
        .unwrap();
        let removed = db.retain_uids(inbox, &[1].into_iter().collect()).unwrap();
        assert_eq!(removed, 1);
        let left = db.messages(inbox, 10).unwrap();
        assert_eq!(left.len(), 1);
        assert!(!left[0].unread && left[0].flagged);
        assert!(left[0].answered);
        assert_eq!(left[0].labels, ["Work"]);
    }

    #[test]
    fn replied_and_attachment_markers() {
        let (mut db, account, inbox) = setup();
        let mut with_files = msg(1, 1, true);
        with_files.has_attachments = true;
        db.insert_messages(inbox, &[with_files, msg(2, 2, true)])
            .unwrap();
        let ids = db.ids_by_message_id(account.id, "<2@test>").unwrap();
        assert_eq!(ids.len(), 1);
        db.set_answered(ids[0], true).unwrap();
        let list = db.messages(inbox, 10).unwrap();
        let by_uid = |uid| list.iter().find(|m| m.uid == uid).unwrap();
        assert!(by_uid(1).has_attachments && !by_uid(1).answered);
        assert!(by_uid(2).answered && !by_uid(2).has_attachments);
        // A downloaded body without attachments corrects the guess.
        db.set_has_attachments(by_uid(1).id, false).unwrap();
        assert!(
            !db.messages(inbox, 10)
                .unwrap()
                .iter()
                .any(|m| m.has_attachments)
        );
    }

    #[test]
    fn bodies_and_preview() {
        let (mut db, _, inbox) = setup();
        db.insert_messages(inbox, &[msg(1, 1, true)]).unwrap();
        let (id, uid) = db.missing_bodies(inbox, 10).unwrap()[0];
        assert_eq!(uid, 1);
        db.store_body(id, b"raw", "Hello", "Hello world").unwrap();
        assert!(db.missing_bodies(inbox, 10).unwrap().is_empty());
        assert_eq!(db.raw_body(id).unwrap().as_deref(), Some(&b"raw"[..]));
        assert_eq!(db.message(id).unwrap().preview, "Hello");
    }

    #[test]
    fn conversations_group_across_folders() {
        let (mut db, account, inbox) = setup();
        let sent = db
            .folder_by_role(account.id, FolderRole::Sent)
            .unwrap()
            .unwrap()
            .id;
        let in_thread = |uid, hours, key: &str, unread| NewMessage {
            thread_key: Some(key.into()),
            ..msg(uid, hours, unread)
        };
        db.insert_messages(
            inbox,
            &[
                in_thread(1, 5, "t1", false),
                in_thread(3, 1, "t1", true),
                msg(4, 2, false),
            ],
        )
        .unwrap();
        db.insert_messages(sent, &[in_thread(2, 3, "t1", false)])
            .unwrap();

        let threads = db.threads(inbox, 10).unwrap();
        assert_eq!(threads.len(), 2, "two conversations in the inbox");
        assert_eq!(threads[0].uid, 3, "newest message heads the conversation");
        assert_eq!(threads[0].thread_count, 3, "sent reply counts");
        assert!(threads[0].unread);
        assert_eq!(threads[1].thread_count, 1);

        let convo = db.conversation(threads[0].id).unwrap();
        let uids: Vec<u32> = convo.iter().map(|m| m.uid).collect();
        assert_eq!(uids, [1, 2, 3], "oldest first, sent reply included");
        assert_eq!(db.unified_threads(10).unwrap().len(), 2);
    }

    #[test]
    fn threads_join_by_references_in_any_order() {
        let (mut db, account, inbox) = setup();
        let sent = db
            .folder_by_role(account.id, FolderRole::Sent)
            .unwrap()
            .unwrap()
            .id;
        let m = |uid, id: &str, refs: &[&str]| NewMessage {
            message_id: Some(id.into()),
            // What parse::headers would guess: first reference, else self.
            thread_key: Some(refs.first().copied().unwrap_or(id).into()),
            references: refs.iter().map(|r| r.to_string()).collect(),
            ..msg(uid, 10 - uid as i64, false)
        };
        // A reply that only has In-Reply-To (parent "b"), arriving before
        // anything else: its guessed key is "b".
        db.insert_messages(inbox, &[m(3, "c", &["b"])]).unwrap();
        // The original, with no references, is unrelated so far.
        db.insert_messages(inbox, &[m(1, "a", &[])]).unwrap();
        assert_eq!(db.threads(inbox, 10).unwrap().len(), 2);
        // The middle message references "a" and is "b": it bridges both.
        db.insert_messages(sent, &[m(2, "b", &["a"])]).unwrap();
        let threads = db.threads(inbox, 10).unwrap();
        assert_eq!(threads.len(), 1, "merged into one conversation");
        assert_eq!(threads[0].thread_count, 3);
        let ids: Vec<_> = db
            .conversation(threads[0].id)
            .unwrap()
            .into_iter()
            .map(|x| x.uid)
            .collect();
        assert_eq!(ids, [1, 2, 3]);
    }

    #[test]
    fn search_matches_all_words_and_fields() {
        let (mut db, account, inbox) = setup();
        let sent = db
            .folder_by_role(account.id, FolderRole::Sent)
            .unwrap()
            .unwrap()
            .id;
        let with = |uid, subject: &str| NewMessage {
            subject: subject.into(),
            ..msg(uid, uid as i64, false)
        };
        db.insert_messages(
            inbox,
            &[
                with(1, "Quarterly report"),
                with(2, "Lunch plans"),
                with(3, "100% off_sale"),
            ],
        )
        .unwrap();
        // The same message in another folder appears once.
        db.insert_messages(sent, &[with(1, "Quarterly report")])
            .unwrap();

        let subjects = |q: &str| -> Vec<String> {
            db.search(q, 10)
                .unwrap()
                .into_iter()
                .map(|m| m.subject)
                .collect()
        };
        assert_eq!(subjects("quarterly"), ["Quarterly report"]);
        assert_eq!(
            subjects("report ada"),
            ["Quarterly report"],
            "sender matches too"
        );
        assert!(subjects("report nobody").is_empty(), "all words must match");
        assert_eq!(subjects("from:ada").len(), 3);
        assert_eq!(subjects("subject:lunch"), ["Lunch plans"]);
        assert_eq!(subjects("100%"), ["100% off_sale"]);
        assert!(subjects("off%sale").is_empty(), "wildcards are literal");
        assert!(subjects("   ").is_empty());
    }

    #[test]
    fn contacts_rank_people_you_write_to() {
        let (mut db, account, inbox) = setup();
        let sent = db
            .folder_by_role(account.id, FolderRole::Sent)
            .unwrap()
            .unwrap()
            .id;
        let person = |name: &str, email: &str| Address {
            name: Some(name.into()),
            email: email.into(),
        };
        let received = |uid, from: Address| NewMessage {
            from,
            ..msg(uid, 1, false)
        };
        db.insert_messages(
            inbox,
            &[
                received(1, person("Adam Smith", "adam@x.org")),
                received(2, person("Ada Lovelace", "ada@x.org")),
                received(3, person("Alerts", "noreply@x.org")),
            ],
        )
        .unwrap();
        db.insert_messages(
            sent,
            &[NewMessage {
                to: vec![person("Ada Lovelace", "ada@x.org")],
                ..msg(4, 1, false)
            }],
        )
        .unwrap();

        let emails = |q: &str| -> Vec<String> {
            db.contacts(q, 5)
                .unwrap()
                .into_iter()
                .map(|a| a.email)
                .collect()
        };
        assert_eq!(
            emails("ad"),
            ["ada@x.org", "adam@x.org"],
            "people you write to first"
        );
        assert_eq!(emails("lovel"), ["ada@x.org"], "matches names too");
        assert!(
            emails("noreply").is_empty(),
            "automated senders never suggested"
        );
        assert!(emails("a").is_empty(), "needs two characters");
    }

    #[test]
    fn search_finds_words_in_message_text() {
        let (mut db, _, inbox) = setup();
        db.insert_messages(inbox, &[msg(1, 1, false), msg(2, 2, false)])
            .unwrap();
        let ids: Vec<_> = db
            .messages(inbox, 10)
            .unwrap()
            .into_iter()
            .map(|m| (m.uid, m.id))
            .collect();
        let id_of = |uid| ids.iter().find(|(u, _)| *u == uid).unwrap().1;
        db.store_body(
            id_of(1),
            b"raw",
            "",
            "Debian12 tests are also passing from the cluster",
        )
        .unwrap();
        db.store_body(id_of(2), b"raw", "", "Lunch on Friday?")
            .unwrap();
        let uids = |q: &str| -> Vec<u32> {
            db.search(q, 10)
                .unwrap()
                .into_iter()
                .map(|m| m.uid)
                .collect()
        };
        assert_eq!(uids("cluster"), [1]);
        assert_eq!(uids("deb"), [1], "word prefixes match");
        assert_eq!(uids("lunch friday"), [2]);
        assert!(
            uids("subject:cluster").is_empty(),
            "field searches skip the body"
        );
        assert!(
            uids("\"quoted").len() <= 2,
            "odd input does not break the query"
        );
        db.delete_messages(&[id_of(1)]).unwrap();
        let left: Vec<u32> = db
            .search("cluster", 10)
            .unwrap()
            .into_iter()
            .map(|m| m.uid)
            .collect();
        assert!(left.is_empty(), "index follows deletions");
    }

    #[test]
    fn search_operators() {
        let (mut db, account, inbox) = setup();
        let projects = db
            .folders(account.id)
            .unwrap()
            .into_iter()
            .find(|f| f.name == "Projects")
            .unwrap()
            .id;
        let mut old = msg(1, 24 * 400, false);
        old.subject = "Quarterly report".into();
        old.has_attachments = true;
        let mut starred = msg(2, 2, true);
        starred.flagged = true;
        starred.from = Address {
            name: Some("Bob Builder".into()),
            email: "bob@example.org".into(),
        };
        starred.to = vec![Address {
            name: None,
            email: "team@example.org".into(),
        }];
        db.insert_messages(inbox, &[old, starred]).unwrap();
        db.insert_messages(projects, &[msg(3, 1, false)]).unwrap();
        let uids = |q: &str| -> Vec<u32> {
            let mut u: Vec<u32> = db
                .search(q, 10)
                .unwrap()
                .into_iter()
                .map(|m| m.uid)
                .collect();
            u.sort_unstable();
            u
        };
        assert_eq!(uids("from:bob"), [2]);
        assert_eq!(uids(r#"from:"Bob Builder""#), [2]);
        assert_eq!(uids("to:team"), [2]);
        assert_eq!(uids("subject:quarterly has:attachment"), [1]);
        assert_eq!(uids("is:unread"), [2]);
        assert_eq!(uids("is:read"), [1, 3]);
        assert_eq!(uids("is:read message"), [3]);
        assert_eq!(uids("is:starred"), [2]);
        assert_eq!(uids("in:projects"), [3]);
        assert_eq!(uids("in:inbox -quarterly"), [2]);
        let year_ago = (Utc::now() - chrono::Duration::days(365)).format("%Y-%m-%d");
        assert_eq!(uids(&format!("before:{year_ago}")), [1]);
        assert_eq!(uids(&format!("after:{year_ago}")), [2, 3]);
        assert!(uids("").is_empty());
    }

    #[test]
    fn outbox_keeps_messages_until_sent() {
        let (db, account, _) = setup();
        let out = crate::models::Outgoing {
            to: vec![Address {
                name: None,
                email: "ada@example.org".into(),
            }],
            subject: "Later".into(),
            text: "Hello".into(),
            attachments: vec![crate::models::OutgoingAttachment {
                name: "a.bin".into(),
                mime_type: "application/octet-stream".into(),
                data: std::sync::Arc::new(vec![0, 1, 2, 255]),
            }],
            ..Default::default()
        };
        let at = Utc::now() + chrono::Duration::hours(1);
        let id = db.queue(account.id, &out, at).unwrap();
        let queued = db.outbox().unwrap();
        assert_eq!(queued.len(), 1);
        assert_eq!(queued[0].message, out, "the message comes back whole");
        assert_eq!(queued[0].send_at.timestamp(), at.timestamp());
        db.queue_failed(id, "no network", at + chrono::Duration::minutes(1))
            .unwrap();
        let failed = &db.outbox().unwrap()[0];
        assert_eq!(
            (failed.attempts, failed.last_error.as_deref()),
            (1, Some("no network"))
        );
        db.queue_now(id).unwrap();
        let now = &db.outbox().unwrap()[0];
        assert!(now.send_at <= Utc::now() && now.next_try <= Utc::now());
        db.unqueue(id).unwrap();
        assert!(db.outbox().unwrap().is_empty());
    }

    #[test]
    fn deleting_account_cascades() {
        let (mut db, account, inbox) = setup();
        db.insert_messages(inbox, &[msg(1, 1, true)]).unwrap();
        db.delete_account(account.id).unwrap();
        assert!(db.accounts().unwrap().is_empty());
        assert!(db.unified_inbox(10).unwrap().is_empty());
    }
}
