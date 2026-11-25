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
];

const ACCOUNT_COLORS: &[[u8; 3]] = &[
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
    pub subject: String,
    pub from: Address,
    pub to: Vec<Address>,
    pub cc: Vec<Address>,
    pub date: DateTime<Utc>,
    pub unread: bool,
    pub flagged: bool,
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
        for (i, sql) in MIGRATIONS.iter().enumerate().skip(version as usize) {
            conn.execute_batch(&format!(
                "BEGIN; {sql}; PRAGMA user_version = {}; COMMIT;",
                i + 1
            ))?;
        }
        Ok(Self { conn })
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

    pub fn insert_messages(&mut self, folder_id: FolderId, messages: &[NewMessage]) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO messages
                   (folder_id, uid, message_id, subject, from_addr, to_addr, cc_addr, date, unread, flagged)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
                 ON CONFLICT (folder_id, uid) DO UPDATE SET
                   unread = excluded.unread, flagged = excluded.flagged",
            )?;
            for m in messages {
                stmt.execute(params![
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
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    /// Applies server flags (uid, unread, flagged) to cached messages.
    pub fn update_flags(&mut self, folder_id: FolderId, flags: &[(u32, bool, bool)]) -> Result<()> {
        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "UPDATE messages SET unread = ?3, flagged = ?4 WHERE folder_id = ?1 AND uid = ?2",
            )?;
            for (uid, unread, flagged) in flags {
                stmt.execute(params![folder_id, uid, unread, flagged])?;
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
            "SELECT m.id, f.account_id, m.folder_id, m.uid, m.from_addr, m.to_addr, m.cc_addr,
                    m.subject, m.preview, m.date, m.unread, m.flagged
             FROM messages m JOIN folders f ON f.id = m.folder_id
             {filter} ORDER BY m.date DESC LIMIT ?2"
        );
        let mut stmt = self.conn.prepare(&sql)?;
        let rows = stmt.query_map(params![arg, limit as i64], summary_from_row)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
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

    pub fn store_body(&self, id: MessageId, raw: &[u8], preview: &str) -> Result<()> {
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
        unread: r.get(10)?,
        flagged: r.get(11)?,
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
            message_id: Some(format!("<{uid}@test>")),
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
        }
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
        db.update_flags(inbox, &[(1, false, true)]).unwrap();
        let removed = db.retain_uids(inbox, &[1].into_iter().collect()).unwrap();
        assert_eq!(removed, 1);
        let left = db.messages(inbox, 10).unwrap();
        assert_eq!(left.len(), 1);
        assert!(!left[0].unread && left[0].flagged);
    }

    #[test]
    fn bodies_and_preview() {
        let (mut db, _, inbox) = setup();
        db.insert_messages(inbox, &[msg(1, 1, true)]).unwrap();
        let (id, uid) = db.missing_bodies(inbox, 10).unwrap()[0];
        assert_eq!(uid, 1);
        db.store_body(id, b"raw", "Hello").unwrap();
        assert!(db.missing_bodies(inbox, 10).unwrap().is_empty());
        assert_eq!(db.raw_body(id).unwrap().as_deref(), Some(&b"raw"[..]));
        assert_eq!(db.message(id).unwrap().preview, "Hello");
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
