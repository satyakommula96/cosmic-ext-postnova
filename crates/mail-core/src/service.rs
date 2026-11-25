// SPDX-License-Identifier: GPL-3.0-only

//! The façade the UI talks to. Reads come from the local cache; anything
//! that touches the network is async and reports progress as [`Event`]s.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use tokio::sync::broadcast;

use crate::config::AccountConfig;
use crate::db::Db;
use crate::error::{Error, Result};
use crate::events::Event;
use crate::imap::{self, Session};
use crate::models::*;
use crate::parse;
use crate::secrets::{Keyring, SecretStore};
use crate::smtp;

/// How many bodies to download ahead of time after each inbox sync, so the
/// newest messages open instantly and get a preview line.
const PREFETCH_BODIES: usize = 30;

/// Where [`MailService::move_messages`] puts messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Destination {
    Inbox,
    Archive,
    Junk,
    Trash,
    Folder(FolderId),
}

#[derive(Clone)]
pub struct MailService {
    db: Arc<Mutex<Db>>,
    /// One sync at a time per account.
    sync_locks: Arc<Mutex<HashMap<AccountId, Arc<tokio::sync::Mutex<()>>>>>,
    secrets: Arc<dyn SecretStore>,
    events: broadcast::Sender<Event>,
}

impl MailService {
    /// Opens the cache in the user's data directory with the system keyring.
    pub fn open_default() -> Result<Self> {
        Self::open(&default_db_path(), Arc::new(Keyring))
    }

    pub fn open(path: &Path, secrets: Arc<dyn SecretStore>) -> Result<Self> {
        Ok(Self::with_db(Db::open(path)?, secrets))
    }

    pub fn with_db(db: Db, secrets: Arc<dyn SecretStore>) -> Self {
        Self {
            db: Arc::new(Mutex::new(db)),
            sync_locks: Arc::default(),
            secrets,
            events: broadcast::channel(64).0,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    fn emit(&self, event: Event) {
        let _ = self.events.send(event);
    }

    // ---- reads from the cache ------------------------------------------

    pub fn accounts(&self) -> Result<Vec<Account>> {
        self.db.lock().unwrap().accounts()
    }

    pub fn folders(&self, account: AccountId) -> Result<Vec<Folder>> {
        self.db.lock().unwrap().folders(account)
    }

    pub fn messages(&self, folder: FolderId, limit: usize) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().messages(folder, limit)
    }

    pub fn unified_inbox(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().unified_inbox(limit)
    }

    /// The parsed body if it is already cached.
    pub fn cached_body(&self, id: MessageId) -> Result<Option<MessageBody>> {
        Ok(self
            .db
            .lock()
            .unwrap()
            .raw_body(id)?
            .map(|raw| parse::body(id, &raw)))
    }

    // ---- accounts ------------------------------------------------------

    /// Checks the IMAP login, then saves the account and its password.
    pub async fn add_account(&self, config: AccountConfig, password: String) -> Result<Account> {
        let mut session = imap::connect(&config.imap, &config.username, &password).await?;
        let _ = session.logout().await;

        let account = self.db.lock().unwrap().insert_account(&config)?;
        tracing::info!(
            account = account.id,
            host = config.imap.host,
            "account added"
        );
        if let Err(e) = self.secrets.set(account.id, &password) {
            self.db.lock().unwrap().delete_account(account.id)?;
            return Err(e);
        }
        self.emit(Event::MailboxChanged(account.id));
        Ok(account)
    }

    pub fn remove_account(&self, id: AccountId) -> Result<()> {
        self.secrets.delete(id)?;
        self.db.lock().unwrap().delete_account(id)?;
        self.emit(Event::MailboxChanged(id));
        Ok(())
    }

    async fn session(&self, account: &Account) -> Result<Session> {
        let password = self.secrets.get(account.id)?;
        imap::connect(&account.config.imap, &account.config.username, &password).await
    }

    // ---- sync ----------------------------------------------------------

    pub async fn sync_all(&self) -> Result<()> {
        let mut first_error = None;
        for account in self.accounts()? {
            if let Err(e) = self.sync_account(account.id).await {
                first_error.get_or_insert(e);
            }
        }
        first_error.map_or(Ok(()), Err)
    }

    pub async fn sync_account(&self, id: AccountId) -> Result<()> {
        self.emit(Event::SyncStarted(id));
        match self.sync_account_inner(id).await {
            Ok(()) => {
                self.emit(Event::SyncFinished(id));
                Ok(())
            }
            Err(e) => {
                tracing::warn!(account = id, "sync failed: {e}");
                self.emit(Event::SyncFailed(id, e.to_string()));
                Err(e)
            }
        }
    }

    fn sync_lock(&self, id: AccountId) -> Arc<tokio::sync::Mutex<()>> {
        self.sync_locks
            .lock()
            .unwrap()
            .entry(id)
            .or_default()
            .clone()
    }

    async fn sync_account_inner(&self, id: AccountId) -> Result<()> {
        let lock = self.sync_lock(id);
        let _guard = lock.lock().await;
        let account = self.db.lock().unwrap().account(id)?;
        let started = std::time::Instant::now();
        tracing::info!(
            account = id,
            host = account.config.imap.host,
            "sync started"
        );
        let mut session = self.session(&account).await?;

        let remote = imap::list_folders(&mut session).await?;
        self.db.lock().unwrap().replace_folders(id, &remote)?;
        self.emit(Event::MailboxChanged(id));

        // Inbox first so it is usable as early as possible.
        let folders = self.folders(id)?;
        for folder in &folders {
            let is_inbox = folder.role == Some(FolderRole::Inbox);
            let first_sync = self.db.lock().unwrap().max_uid(folder.id)?.is_none();
            let new = match imap::sync_folder(&mut session, &self.db, folder).await {
                Ok(n) => n,
                Err(e) => {
                    tracing::warn!(folder = folder.path, "folder sync failed: {e}");
                    0
                }
            };
            if new > 0 {
                self.emit(Event::MailboxChanged(id));
            }
            if is_inbox {
                // Bodies first, so notifications can show a preview.
                self.prefetch(&mut session, folder).await;
                self.emit(Event::MailboxChanged(id));
                if new > 0 && !first_sync {
                    let fresh: Vec<MessageSummary> = self
                        .messages(folder.id, new)?
                        .into_iter()
                        .filter(|m| m.unread)
                        .collect();
                    if !fresh.is_empty() {
                        tracing::info!(account = id, count = fresh.len(), "new mail");
                        self.emit(Event::NewMail(id, fresh));
                    }
                }
            }
        }
        let _ = session.logout().await;
        tracing::info!(
            account = id,
            folders = folders.len(),
            ms = started.elapsed().as_millis() as u64,
            "sync finished"
        );
        Ok(())
    }

    async fn prefetch(&self, session: &mut Session, folder: &Folder) {
        let Ok(missing) = self
            .db
            .lock()
            .unwrap()
            .missing_bodies(folder.id, PREFETCH_BODIES)
        else {
            return;
        };
        if !missing.is_empty() {
            tracing::debug!(
                folder = folder.path,
                count = missing.len(),
                "prefetching bodies"
            );
        }
        for (id, uid) in missing {
            match imap::fetch_raw(session, &folder.path, uid).await {
                Ok(raw) => {
                    let _ = self.store_body(id, &raw);
                }
                Err(e) => tracing::debug!("prefetch of uid {uid} failed: {e}"),
            }
        }
    }

    fn store_body(&self, id: MessageId, raw: &[u8]) -> Result<MessageBody> {
        let body = parse::body(id, raw);
        self.db
            .lock()
            .unwrap()
            .store_body(id, raw, &parse::preview(&body.text))?;
        Ok(body)
    }

    // ---- messages ------------------------------------------------------

    /// The message body, from the cache or downloaded.
    pub async fn body(&self, id: MessageId) -> Result<MessageBody> {
        if let Some(body) = self.cached_body(id)? {
            return Ok(body);
        }
        let (account, folder, uid) = self.locate(id)?;
        let mut session = self.session(&account).await?;
        let raw = imap::fetch_raw(&mut session, &folder.path, uid).await?;
        let _ = session.logout().await;
        self.store_body(id, &raw)
    }

    pub async fn set_unread(&self, id: MessageId, unread: bool) -> Result<()> {
        self.set_flag(id, "\\Seen", !unread, |db| db.set_unread(id, unread))
            .await
    }

    pub async fn set_flagged(&self, id: MessageId, flagged: bool) -> Result<()> {
        self.set_flag(id, "\\Flagged", flagged, |db| db.set_flagged(id, flagged))
            .await
    }

    /// Updates the cache first so the UI responds at once, then the server.
    async fn set_flag(
        &self,
        id: MessageId,
        flag: &str,
        on: bool,
        local: impl FnOnce(&Db) -> Result<()>,
    ) -> Result<()> {
        local(&self.db.lock().unwrap())?;
        let (account, folder, uid) = self.locate(id)?;
        self.emit(Event::MailboxChanged(account.id));
        let mut session = self.session(&account).await?;
        imap::store_flag(&mut session, &folder.path, uid, flag, on).await?;
        let _ = session.logout().await;
        Ok(())
    }

    /// Moves messages; they may come from different folders and accounts.
    pub async fn move_messages(&self, ids: &[MessageId], dest: Destination) -> Result<()> {
        for ((account, folder), uids) in self.group(ids)? {
            let (account, folder) = self.account_folder(account, folder)?;
            let mut session = self.session(&account).await?;
            let result = self
                .move_group(&mut session, &account, &folder, &uids, dest)
                .await;
            let _ = session.logout().await;
            result?;
            self.forget(&folder, &uids)?;
            self.emit(Event::MailboxChanged(account.id));
        }
        Ok(())
    }

    /// Moves messages to Trash, or deletes them for good if they are
    /// already there or the account has no Trash.
    pub async fn delete_messages(&self, ids: &[MessageId]) -> Result<()> {
        for ((account, folder), uids) in self.group(ids)? {
            let (account, folder) = self.account_folder(account, folder)?;
            let trash = self
                .db
                .lock()
                .unwrap()
                .folder_by_role(account.id, FolderRole::Trash)?;
            let mut session = self.session(&account).await?;
            let result = match trash {
                Some(trash) if trash.id != folder.id => {
                    imap::move_uids(&mut session, &folder.path, &uids, &trash.path).await
                }
                _ => imap::delete_uids(&mut session, &folder.path, &uids).await,
            };
            let _ = session.logout().await;
            result?;
            self.forget(&folder, &uids)?;
            self.emit(Event::MailboxChanged(account.id));
        }
        Ok(())
    }

    fn account_folder(&self, account: AccountId, folder: FolderId) -> Result<(Account, Folder)> {
        let db = self.db.lock().unwrap();
        Ok((db.account(account)?, db.folder(folder)?))
    }

    async fn move_group(
        &self,
        session: &mut Session,
        account: &Account,
        folder: &Folder,
        uids: &[u32],
        dest: Destination,
    ) -> Result<()> {
        let role = match dest {
            Destination::Inbox => Some(FolderRole::Inbox),
            Destination::Archive => Some(FolderRole::Archive),
            Destination::Junk => Some(FolderRole::Junk),
            Destination::Trash => Some(FolderRole::Trash),
            Destination::Folder(_) => None,
        };
        let target = match (dest, role) {
            (Destination::Folder(id), _) => Some(self.db.lock().unwrap().folder(id)?),
            (_, Some(role)) => self.db.lock().unwrap().folder_by_role(account.id, role)?,
            _ => None,
        };
        let target = match target {
            Some(t) if t.account_id != account.id => {
                return Err(Error::NotFound("folder in this account"));
            }
            Some(t) => t.path,
            // Gmail archives by removing the Inbox label; the message stays in All Mail.
            None if dest == Destination::Archive && is_gmail(account) => {
                return imap::delete_uids(session, &folder.path, uids).await;
            }
            None if dest == Destination::Archive => {
                imap::create_folder(session, "Archive").await?;
                let remote = imap::list_folders(session).await?;
                self.db
                    .lock()
                    .unwrap()
                    .replace_folders(account.id, &remote)?;
                "Archive".to_owned()
            }
            None => return Err(Error::NotFound("destination folder")),
        };
        if target == folder.path {
            return Ok(());
        }
        imap::move_uids(session, &folder.path, uids, &target).await
    }

    /// Groups message ids by (account, folder) with their UIDs.
    fn group(&self, ids: &[MessageId]) -> Result<BTreeMap<(AccountId, FolderId), Vec<u32>>> {
        let db = self.db.lock().unwrap();
        let mut groups: BTreeMap<_, Vec<u32>> = BTreeMap::new();
        for id in ids {
            let m = db.message(*id)?;
            groups
                .entry((m.account_id, m.folder_id))
                .or_default()
                .push(m.uid);
        }
        Ok(groups)
    }

    /// Drops moved or deleted messages from the cache.
    fn forget(&self, folder: &Folder, uids: &[u32]) -> Result<()> {
        let mut db = self.db.lock().unwrap();
        let ids: Vec<MessageId> = db
            .messages(folder.id, i32::MAX as usize)?
            .into_iter()
            .filter(|m| uids.contains(&m.uid))
            .map(|m| m.id)
            .collect();
        db.delete_messages(&ids)
    }

    fn locate(&self, id: MessageId) -> Result<(Account, Folder, u32)> {
        let db = self.db.lock().unwrap();
        let message = db.message(id)?;
        let folder = db.folder(message.folder_id)?;
        let account = db.account(folder.account_id)?;
        Ok((account, folder, message.uid))
    }

    /// Sends a message and files a copy in the Sent folder.
    pub async fn send(&self, account: AccountId, out: Outgoing) -> Result<()> {
        let account = self.db.lock().unwrap().account(account)?;
        let password = self.secrets.get(account.id)?;
        let message = smtp::build(&account.config, &out)?;
        tracing::info!(
            account = account.id,
            recipients = out.to.len() + out.cc.len() + out.bcc.len(),
            "sending message"
        );
        smtp::send(&account.config, &password, &message).await?;

        // Gmail files sent mail itself; elsewhere the client must.
        if account.config.smtp.host.ends_with("gmail.com") {
            return Ok(());
        }
        let sent = self
            .db
            .lock()
            .unwrap()
            .folder_by_role(account.id, FolderRole::Sent)?;
        if let Some(sent) = sent {
            let result = async {
                let mut session = self.session(&account).await?;
                imap::append(&mut session, &sent.path, &message.formatted()).await?;
                let _ = session.logout().await;
                Ok::<_, Error>(())
            }
            .await;
            if let Err(e) = result {
                tracing::warn!("sent, but could not save to Sent: {e}");
            }
        }
        Ok(())
    }
}

fn is_gmail(account: &Account) -> bool {
    account
        .config
        .imap
        .host
        .eq_ignore_ascii_case("imap.gmail.com")
}

pub fn default_db_path() -> PathBuf {
    dirs::data_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("cosmic-mail")
        .join("mail.sqlite3")
}
