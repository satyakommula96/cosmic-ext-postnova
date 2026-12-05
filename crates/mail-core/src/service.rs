// SPDX-License-Identifier: GPL-3.0-only

//! The façade the UI talks to. Reads come from the local cache; anything
//! that touches the network is async and reports progress as [`Event`]s.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::broadcast;

use crate::config::AccountConfig;
use crate::db::Db;
use crate::error::{Error, Result};
use crate::events::Event;
use crate::imap::{self, Session};

/// How long deleting a folder may take; Gmail is slow with large labels.
const DELETE_FOLDER_TIMEOUT: Duration = Duration::from_secs(10 * 60);
use crate::models::*;
use crate::parse;
use crate::secrets::{Keyring, SecretStore};
use crate::smtp;

/// How many bodies to download ahead of time after each inbox sync, so the
/// newest messages open instantly and get a preview line.
const PREFETCH_BODIES: usize = 30;
/// Folders other than the inbox sync over this many connections at once.
const PARALLEL_SYNCS: usize = 3;
/// Pooled sessions per account.
const POOL_SIZE: usize = 4;
/// A pooled session unused this long is checked with NOOP before reuse.
const POOL_CHECK_AFTER: Duration = Duration::from_secs(60);
/// Servers drop idle sessions after ~30 minutes; do not reuse older ones.
const POOL_MAX_IDLE: Duration = Duration::from_secs(20 * 60);
/// IDLE is re-issued this often; RFC 2177 asks for less than 29 minutes.
const IDLE_REFRESH: Duration = Duration::from_secs(10 * 60);
/// A connection that answered nothing for this long is taken for dead
/// (a network change can leave it open but silent): the operation fails,
/// the connection is dropped, and the next sync starts afresh.
const NOOP_TIMEOUT: Duration = Duration::from_secs(15);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// One folder's full sync (with older mail, it may download thousands of
/// headers).
const FOLDER_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Changes arriving together (e.g. several messages) are synced once.
const IDLE_DEBOUNCE: Duration = Duration::from_millis(800);
/// Inbox polling interval for servers without IDLE.
const POLL_INTERVAL: Duration = Duration::from_secs(2 * 60);
const RECONNECT_MIN: Duration = Duration::from_secs(5);
const RECONNECT_MAX: Duration = Duration::from_secs(5 * 60);

/// Idle sessions per account, with when each was last used.
type SessionPool = HashMap<AccountId, Vec<(Session, Instant)>>;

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
    /// Logged-in IMAP sessions kept for reuse; a login costs about a second.
    pool: Arc<Mutex<SessionPool>>,
    /// Background inbox watchers (IDLE), one per account.
    watchers: Arc<Mutex<HashMap<AccountId, tokio::task::JoinHandle<()>>>>,
    /// Whether each account's server supports CONDSTORE.
    condstore: Arc<Mutex<HashMap<AccountId, bool>>>,
    /// Serializes OAuth token refreshes.
    refresh_lock: Arc<tokio::sync::Mutex<()>>,
    /// One sync at a time per account.
    sync_locks: Arc<Mutex<HashMap<AccountId, Arc<tokio::sync::Mutex<()>>>>>,
    /// Stops the syncs under way (see [`Self::restart_syncs`]).
    sync_restart: Arc<tokio::sync::Notify>,
    secrets: Arc<dyn SecretStore>,
    events: broadcast::Sender<Event>,
    /// Wakes the outbox sender (a message was queued or is wanted now).
    outbox_wake: Arc<tokio::sync::Notify>,
    outbox_started: Arc<std::sync::atomic::AtomicBool>,
    /// Download every folder's older mail too, not just the newest.
    full_history: Arc<std::sync::atomic::AtomicBool>,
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
            pool: Arc::default(),
            watchers: Arc::default(),
            condstore: Arc::default(),
            refresh_lock: Arc::default(),
            sync_locks: Arc::default(),
            sync_restart: Arc::default(),
            secrets,
            events: broadcast::channel(64).0,
            outbox_wake: Arc::default(),
            outbox_started: Arc::default(),
            full_history: Arc::default(),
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

    /// Conversations in a folder (one entry each, newest first).
    pub fn threads(&self, folder: FolderId, limit: usize) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().threads(folder, limit)
    }

    /// Conversations in every inbox.
    pub fn unified_threads(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().unified_threads(limit)
    }

    /// Conversations in the folders with `role`, across all accounts.
    pub fn role_threads(&self, role: FolderRole, limit: usize) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().role_threads(role, limit)
    }

    /// Flagged conversations across all accounts.
    pub fn starred_threads(&self, limit: usize) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().starred_threads(limit)
    }

    pub fn starred_count(&self) -> Result<u32> {
        self.db.lock().unwrap().starred_count()
    }

    /// Searches every account's Inbox, Sent and Archive on the server and
    /// caches matches that were not downloaded yet, so local search finds
    /// them. Returns how many were added.
    pub async fn server_search(&self, query: &str) -> Result<usize> {
        const PER_FOLDER: usize = 25;
        let mut added = 0;
        // `in:` picks the folder; otherwise Inbox, Sent and Archive.
        let wanted = crate::search::Query::parse(query).folder;
        for account in self.accounts()? {
            let folders: Vec<Folder> = self
                .folders(account.id)?
                .into_iter()
                .filter(|f| match &wanted {
                    Some(name) => {
                        f.role.is_some_and(|r| r.as_str() == name)
                            || f.name.to_lowercase() == *name
                            || f.path.to_lowercase() == *name
                    }
                    None => matches!(
                        f.role,
                        Some(FolderRole::Inbox | FolderRole::Sent | FolderRole::Archive)
                    ),
                })
                .collect();
            let mut session = match self.session(&account).await {
                Ok(s) => s,
                Err(e) => {
                    tracing::warn!(account = account.id, "server search skipped: {e}");
                    continue;
                }
            };
            let mut result = Ok(());
            for folder in &folders {
                match imap::search_and_cache(&mut session, &self.db, folder, query, PER_FOLDER)
                    .await
                {
                    Ok(n) => added += n,
                    Err(e) => {
                        tracing::warn!(folder = folder.path, "server search failed: {e}");
                        result = Err(e);
                        break;
                    }
                }
            }
            self.release(account.id, session, &result);
            if added > 0 {
                self.emit(Event::MailboxChanged(account.id));
            }
        }
        Ok(added)
    }

    /// Address suggestions for the composer.
    pub fn contacts(&self, query: &str, limit: usize) -> Result<Vec<Address>> {
        self.db.lock().unwrap().contacts(query, limit)
    }

    /// Local search across all accounts (see [`Db::search`]).
    pub fn search(&self, query: &str, limit: usize) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().search(query, limit)
    }

    /// All messages of a conversation, oldest first.
    pub fn conversation(&self, id: MessageId) -> Result<Vec<MessageSummary>> {
        self.db.lock().unwrap().conversation(id)
    }

    /// An attachment's (file name, MIME type, bytes), from the cached message.
    pub fn attachment(&self, id: MessageId, index: usize) -> Result<(String, String, Vec<u8>)> {
        let raw = self
            .db
            .lock()
            .unwrap()
            .raw_body(id)?
            .ok_or(Error::NotFound("downloaded message"))?;
        parse::attachment(&raw, index).ok_or(Error::NotFound("attachment"))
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

    /// Checks the signature of and/or decrypts a signed or encrypted
    /// message (may ask for the passphrase). The opened body is not stored.
    pub async fn unlock(&self, id: MessageId) -> Result<crate::crypto::Unlocked> {
        let raw = self
            .db
            .lock()
            .unwrap()
            .raw_body(id)?
            .ok_or(Error::NotFound("downloaded message"))?;
        tokio::task::spawn_blocking(move || {
            crate::crypto::unlock(&crate::crypto::Gpg::default(), id, &raw)
        })
        .await
        .map_err(|e| Error::Message(e.to_string()))?
    }

    // ---- accounts ------------------------------------------------------

    /// Checks the IMAP login, then saves the account and its password.
    pub async fn add_account(&self, config: AccountConfig, password: String) -> Result<Account> {
        let credential = imap::Credential::Password(password.clone());
        let mut session = imap::connect(&config.imap, &config.username, &credential).await?;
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
        self.watch(account.id);
        Ok(account)
    }

    /// Saves edited account settings and colour. When the servers, user
    /// name or password change, the new login is checked first and the
    /// account's connections are restarted. The sign-in method and
    /// signature are kept as they are.
    pub async fn update_account(
        &self,
        id: AccountId,
        mut config: AccountConfig,
        password: Option<String>,
        color: [u8; 3],
    ) -> Result<Account> {
        let current = self.db.lock().unwrap().account(id)?;
        config.auth = current.config.auth.clone();
        config.signature = current.config.signature.clone();
        let password = password.filter(|p| !p.is_empty() && !config.auth.is_oauth());
        let login_changed = config.imap != current.config.imap
            || config.username != current.config.username
            || password.is_some();
        if login_changed {
            let credential = match &password {
                Some(p) => imap::Credential::Password(p.clone()),
                None => self.credential(&current).await?,
            };
            let mut session = imap::connect(&config.imap, &config.username, &credential).await?;
            let _ = session.logout().await;
        }
        if let Some(p) = &password {
            self.secrets.set(id, p)?;
        }
        {
            let db = self.db.lock().unwrap();
            db.update_account_config(id, &config)?;
            db.set_account_color(id, color)?;
        }
        if login_changed {
            self.unwatch(id);
            self.pool.lock().unwrap().remove(&id);
            self.watch(id);
        }
        tracing::info!(account = id, login_changed, "account updated");
        self.emit(Event::MailboxChanged(id));
        Ok(Account { id, config, color })
    }

    pub fn set_signature(&self, id: AccountId, signature: &str) -> Result<()> {
        let db = self.db.lock().unwrap();
        let mut account = db.account(id)?;
        account.config.signature = signature.trim_end().to_owned();
        db.update_account_config(id, &account.config)?;
        drop(db);
        self.emit(Event::MailboxChanged(id));
        Ok(())
    }

    pub fn remove_account(&self, id: AccountId) -> Result<()> {
        self.unwatch(id);
        self.pool.lock().unwrap().remove(&id);
        self.secrets.delete(id)?;
        self.db.lock().unwrap().delete_account(id)?;
        self.emit(Event::MailboxChanged(id));
        Ok(())
    }

    /// A logged-in session: reused from the pool when one is alive,
    /// otherwise a new login. Give it back with [`Self::release`].
    async fn session(&self, account: &Account) -> Result<Session> {
        loop {
            let pooled = self
                .pool
                .lock()
                .unwrap()
                .get_mut(&account.id)
                .and_then(Vec::pop);
            let Some((mut session, last_used)) = pooled else {
                break;
            };
            let idle = last_used.elapsed();
            if idle > POOL_MAX_IDLE {
                continue;
            }
            let alive = idle < POOL_CHECK_AFTER
                || tokio::time::timeout(NOOP_TIMEOUT, session.noop())
                    .await
                    .is_ok_and(|r| r.is_ok());
            if alive {
                tracing::debug!(
                    account = account.id,
                    idle_s = idle.as_secs(),
                    "reusing IMAP session"
                );
                return Ok(session);
            }
        }
        let credential = self.credential(account).await?;
        imap::connect(&account.config.imap, &account.config.username, &credential).await
    }

    /// The password, or a fresh OAuth access token (refreshed and saved
    /// when close to expiry).
    async fn credential(&self, account: &Account) -> Result<imap::Credential> {
        if !account.config.auth.is_oauth() {
            return Ok(imap::Credential::Password(self.secrets.get(account.id)?));
        }
        let _refreshing = self.refresh_lock.lock().await;
        let tokens = crate::oauth::Tokens::from_secret(&self.secrets.get(account.id)?)?;
        if !tokens.needs_refresh() {
            return Ok(imap::Credential::Token(tokens.access_token));
        }
        let provider = account.config.auth.provider().map_err(Error::Auth)?;
        let fresh = crate::oauth::refresh(&provider, &tokens).await?;
        self.secrets.set(account.id, &fresh.to_secret())?;
        Ok(imap::Credential::Token(fresh.access_token))
    }

    /// Adds an account that signs in through the browser. `open_browser`
    /// gets the provider's sign-in page URL.
    pub async fn add_oauth_account(
        &self,
        config: AccountConfig,
        open_browser: impl FnOnce(&str) + Send,
    ) -> Result<Account> {
        let provider = config.auth.provider().map_err(Error::Auth)?;
        let tokens = crate::oauth::sign_in(&provider, &config.email, open_browser).await?;
        let credential = imap::Credential::Token(tokens.access_token.clone());
        let mut session = imap::connect(&config.imap, &config.username, &credential).await?;
        let _ = session.logout().await;

        let account = self.db.lock().unwrap().insert_account(&config)?;
        tracing::info!(
            account = account.id,
            host = config.imap.host,
            provider = provider.name,
            "account added"
        );
        if let Err(e) = self.secrets.set(account.id, &tokens.to_secret()) {
            self.db.lock().unwrap().delete_account(account.id)?;
            return Err(e);
        }
        self.emit(Event::MailboxChanged(account.id));
        self.watch(account.id);
        Ok(account)
    }

    /// Returns a session to the pool. Sessions that saw a network or protocol
    /// failure are dropped instead, since their state is unknown.
    fn release<T>(&self, account: AccountId, session: Session, result: &Result<T>) {
        let healthy = match result {
            Ok(_) => true,
            Err(Error::Imap(
                async_imap::error::Error::No(_) | async_imap::error::Error::Bad(_),
            )) => true,
            Err(Error::NotFound(_) | Error::Db(_)) => true,
            Err(_) => false,
        };
        if !healthy {
            return;
        }
        let mut pool = self.pool.lock().unwrap();
        let sessions = pool.entry(account).or_default();
        if sessions.len() < POOL_SIZE {
            sessions.push((session, Instant::now()));
        }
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

    /// Stops every sync under way, for one started right after: when the
    /// network comes back, or on Retry, one may be stuck waiting on a dead
    /// connection. A stopped sync reports only that it stopped
    /// ([`Event::SyncStopped`]); the new one reports how it went.
    pub fn restart_syncs(&self) {
        self.sync_restart.notify_waiters();
    }

    pub async fn sync_account(&self, id: AccountId) -> Result<()> {
        // Listening before the sync starts, so a restart is never missed.
        let restart = self.sync_restart.notified();
        tokio::pin!(restart);
        restart.as_mut().enable();
        self.emit(Event::SyncStarted(id));
        let result = tokio::select! {
            result = self.sync_account_inner(id) => result,
            () = restart => {
                tracing::info!(account = id, "sync stopped, to start again");
                self.emit(Event::SyncStopped(id));
                return Ok(());
            }
        };
        match result {
            Ok(()) => {
                self.emit(Event::SyncFinished(id));
                Ok(())
            }
            Err(e) if e.is_network() => {
                tracing::info!(account = id, "sync: server not reachable: {e}");
                // The account's other pooled connections went the same way.
                self.pool.lock().unwrap().remove(&id);
                self.emit(Event::SyncOffline(id));
                Err(e)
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

        let remote = imap::list_folders(&mut session).await;
        let remote = match remote {
            Ok(r) => {
                self.release(id, session, &Ok(()));
                r
            }
            Err(e) => return Err(e),
        };
        self.db.lock().unwrap().replace_folders(id, &remote)?;
        self.emit(Event::MailboxChanged(id));

        // Inbox first so it is usable (and notifies) as early as possible.
        // Then a cheap STATUS for every other folder on the same connection;
        // only folders that really changed get a full sync, spread over a
        // few extra connections.
        let folders = self.folders(id)?;
        let (inboxes, rest): (Vec<&Folder>, Vec<&Folder>) = folders
            .iter()
            .partition(|f| f.role == Some(FolderRole::Inbox));
        let mut session = self.session(&account).await?;
        let condstore = self.has_condstore(id, &mut session).await;
        let mut full: Vec<&Folder> = Vec::new();
        let mut result = Ok(());
        for folder in inboxes.iter().chain(&rest) {
            match within(
                COMMAND_TIMEOUT,
                self.quick_sync(&mut session, id, folder, condstore),
            )
            .await
            {
                Ok(true) => {}
                Ok(false) if folder.role == Some(FolderRole::Inbox) => {
                    result = within(
                        FOLDER_TIMEOUT,
                        self.full_sync(&mut session, id, folder, condstore),
                    )
                    .await;
                    if let Err(e) = &result {
                        tracing::warn!(folder = folder.path, "inbox sync failed: {e}");
                        break;
                    }
                }
                Ok(false) => full.push(folder),
                Err(e) => {
                    tracing::warn!(folder = folder.path, "status check failed: {e}");
                    result = Err(e);
                    break;
                }
            }
        }
        self.release(id, session, &result);
        result?;

        if !full.is_empty() {
            let lanes = PARALLEL_SYNCS.min(full.len());
            let mut chunks: Vec<Vec<&Folder>> = vec![Vec::new(); lanes];
            for (i, folder) in full.into_iter().enumerate() {
                chunks[i % lanes].push(folder);
            }
            let results = futures::future::join_all(
                chunks
                    .iter()
                    .map(|chunk| self.sync_lane(&account, chunk, condstore)),
            )
            .await;
            if let Some(Err(e)) = results.into_iter().find(Result::is_err) {
                tracing::warn!(account = id, "some folders did not sync: {e}");
            }
        }

        tracing::info!(
            account = id,
            folders = folders.len(),
            ms = started.elapsed().as_millis() as u64,
            "sync finished"
        );
        Ok(())
    }

    /// Syncs folders one after another on one connection.
    /// Syncs only the inbox; used when IDLE reports a change.
    pub async fn sync_inbox(&self, id: AccountId) -> Result<()> {
        let lock = self.sync_lock(id);
        let _guard = lock.lock().await;
        let account = self.db.lock().unwrap().account(id)?;
        let Some(inbox) = self
            .db
            .lock()
            .unwrap()
            .folder_by_role(id, FolderRole::Inbox)?
        else {
            return Ok(());
        };
        let started = Instant::now();
        let mut session = self.session(&account).await?;
        let condstore = self.has_condstore(id, &mut session).await;
        let result = match within(
            COMMAND_TIMEOUT,
            self.quick_sync(&mut session, id, &inbox, condstore),
        )
        .await
        {
            Ok(true) => Ok(()),
            Ok(false) => {
                within(
                    FOLDER_TIMEOUT,
                    self.full_sync(&mut session, id, &inbox, condstore),
                )
                .await
            }
            Err(e) => Err(e),
        };
        self.release(id, session, &result);
        tracing::debug!(
            account = id,
            ms = started.elapsed().as_millis() as u64,
            ok = result.is_ok(),
            "inbox synced"
        );
        result
    }

    async fn has_condstore(&self, id: AccountId, session: &mut Session) -> bool {
        if let Some(known) = self.condstore.lock().unwrap().get(&id) {
            return *known;
        }
        let supported = imap::has_capability(session, "CONDSTORE")
            .await
            .unwrap_or(false);
        self.condstore.lock().unwrap().insert(id, supported);
        supported
    }

    // ---- push (IDLE) -----------------------------------------------------

    /// Starts watching every account's inbox. Must be called from within
    /// the tokio runtime.
    pub fn watch_all(&self) {
        for account in self.accounts().unwrap_or_default() {
            self.watch(account.id);
        }
    }

    /// Starts a background task that keeps an IDLE connection on the
    /// account's inbox and syncs it as soon as the server reports a change.
    pub fn watch(&self, id: AccountId) {
        let mut watchers = self.watchers.lock().unwrap();
        if watchers.get(&id).is_some_and(|h| !h.is_finished()) {
            return;
        }
        let service = self.clone();
        watchers.insert(
            id,
            tokio::spawn(async move { service.watch_loop(id).await }),
        );
    }

    /// Downloads every folder's older mail too (headers), a few thousand
    /// messages per sync, or only the newest (the default).
    pub fn set_full_history(&self, on: bool) {
        self.full_history
            .store(on, std::sync::atomic::Ordering::Relaxed);
    }

    /// Part of a folder's older mail, when asked for; Junk and Trash are
    /// left alone.
    async fn backfill(&self, session: &mut Session, account: AccountId, folder: &Folder) {
        const BATCH: u32 = 500;
        const BATCHES_PER_SYNC: usize = 10;
        if !self.full_history.load(std::sync::atomic::Ordering::Relaxed)
            || matches!(folder.role, Some(FolderRole::Junk | FolderRole::Trash))
        {
            return;
        }
        let mut fetched_any = false;
        for _ in 0..BATCHES_PER_SYNC {
            match imap::backfill(session, &self.db, folder, BATCH).await {
                Ok((fetched, have, total)) => {
                    if fetched == 0 {
                        break;
                    }
                    fetched_any = true;
                    self.emit(Event::Backfill(account, folder.name.clone(), have, total));
                    if have >= total {
                        break;
                    }
                }
                Err(e) => {
                    tracing::debug!(folder = folder.path, "older mail not downloaded: {e}");
                    break;
                }
            }
        }
        if fetched_any {
            self.emit(Event::MailboxChanged(account));
        }
    }

    // ---- outbox -----------------------------------------------------------

    /// Keeps `out` in the outbox, sent from `account` at `send_at` (now, for
    /// a message that could not go out yet).
    pub fn queue_message(
        &self,
        account: AccountId,
        out: &Outgoing,
        send_at: chrono::DateTime<chrono::Utc>,
    ) -> Result<i64> {
        let id = self.db.lock().unwrap().queue(account, out, send_at)?;
        tracing::info!(id, at = %send_at, "message queued");
        self.emit(Event::OutboxChanged);
        self.outbox_wake.notify_one();
        Ok(id)
    }

    /// Sends `out` now; when the server cannot be reached, keeps it in the
    /// outbox to try again. `Ok(true)` when it was queued.
    pub async fn send_or_queue(&self, account: AccountId, out: Outgoing) -> Result<bool> {
        match self.send(account, out.clone()).await {
            Ok(()) => Ok(false),
            Err(e) if e.is_retryable() => {
                tracing::info!("could not send now, keeping it in the outbox: {e}");
                let now = chrono::Utc::now();
                let id = self.db.lock().unwrap().queue(account, &out, now)?;
                self.db.lock().unwrap().queue_failed(
                    id,
                    &e.to_string(),
                    now + chrono::Duration::seconds(60),
                )?;
                self.emit(Event::OutboxChanged);
                self.outbox_wake.notify_one();
                Ok(true)
            }
            // Not queued: it may already have been delivered.
            Err(e) if e.may_have_been_sent() => Err(Error::Message(format!(
                "{e}. The message may have been sent anyway: check Sent before sending it again."
            ))),
            Err(e) => Err(e),
        }
    }

    /// Messages waiting to be sent.
    pub fn outbox(&self) -> Result<Vec<crate::db::Queued>> {
        self.db.lock().unwrap().outbox()
    }

    /// Takes a message out of the outbox, returning it (to edit).
    pub fn unqueue(&self, id: i64) -> Result<Option<crate::db::Queued>> {
        let db = self.db.lock().unwrap();
        let item = db.outbox()?.into_iter().find(|q| q.id == id);
        db.unqueue(id)?;
        drop(db);
        self.emit(Event::OutboxChanged);
        Ok(item)
    }

    /// Sends a queued message at once (or tries again after a failure).
    pub fn send_queued_now(&self, id: i64) -> Result<()> {
        self.db.lock().unwrap().queue_now(id)?;
        self.outbox_wake.notify_one();
        Ok(())
    }

    /// Starts the task that sends due outbox messages, retrying ones that
    /// could not reach the server. Must be called from within the tokio
    /// runtime; later calls do nothing.
    pub fn run_outbox(&self) {
        use std::sync::atomic::Ordering;
        if self.outbox_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let service = self.clone();
        tokio::spawn(async move { service.outbox_loop().await });
    }

    async fn outbox_loop(&self) {
        const LONGEST_WAIT: Duration = Duration::from_secs(60);
        loop {
            let now = chrono::Utc::now();
            let items = self.outbox().unwrap_or_default();
            for item in items
                .iter()
                .filter(|q| q.send_at <= now && q.next_try <= now)
            {
                let subject = item.message.subject.clone();
                match self.send(item.account, item.message.clone()).await {
                    Ok(()) => {
                        let _ = self.db.lock().unwrap().unqueue(item.id);
                        tracing::info!(id = item.id, "queued message sent");
                        self.emit(Event::OutboxSent(item.account, subject));
                    }
                    Err(e) => {
                        // Network trouble: try again, less and less often.
                        // A rejection waits for the user (Send now, or edit).
                        // A send that broke part-way may have been delivered:
                        // never repeated without the user.
                        let wait = if e.is_retryable() {
                            chrono::Duration::seconds((60_i64 << item.attempts.min(6)).min(3600))
                        } else {
                            chrono::Duration::days(365 * 100)
                        };
                        let note = if e.may_have_been_sent() {
                            format!(
                                "{e}. It may have been sent anyway: check Sent before Send now."
                            )
                        } else {
                            e.to_string()
                        };
                        tracing::warn!(
                            id = item.id,
                            retry = e.is_retryable(),
                            "queued message not sent: {e}"
                        );
                        let _ = self.db.lock().unwrap().queue_failed(
                            item.id,
                            &note,
                            chrono::Utc::now() + wait,
                        );
                    }
                }
                self.emit(Event::OutboxChanged);
            }
            // Sleep until the next message is due, or something changes.
            let next = self
                .outbox()
                .unwrap_or_default()
                .iter()
                .map(|q| q.send_at.max(q.next_try))
                .min();
            let wait = next
                .map(|at| (at - chrono::Utc::now()).to_std().unwrap_or_default())
                .unwrap_or(LONGEST_WAIT)
                .min(LONGEST_WAIT);
            let _ = tokio::time::timeout(wait, self.outbox_wake.notified()).await;
        }
    }

    /// Restarts every inbox watcher, e.g. after the computer wakes up: an
    /// IDLE connection from before suspend may be silently dead.
    pub fn rewatch_all(&self) {
        // The network is probably back: try waiting messages too.
        self.outbox_wake.notify_one();
        // Pooled connections are as likely dead. One used in the last
        // minute is reused unchecked, so the next sync would wait out the
        // read timeout on it and report being offline again.
        self.pool.lock().unwrap().clear();
        for account in self.accounts().unwrap_or_default() {
            self.unwatch(account.id);
            self.watch(account.id);
        }
    }

    pub fn unwatch(&self, id: AccountId) {
        if let Some(handle) = self.watchers.lock().unwrap().remove(&id) {
            handle.abort();
            tracing::debug!(account = id, "stopped watching");
        }
    }

    async fn watch_loop(&self, id: AccountId) {
        let mut backoff = RECONNECT_MIN;
        loop {
            let started = Instant::now();
            match self.watch_once(id).await {
                Ok(()) => tracing::debug!(account = id, "watch connection ended"),
                Err(Error::NotFound("account")) => return,
                // Waited for the folder list: try again at once.
                Err(Error::NotFound("inbox")) => continue,
                Err(e) => tracing::warn!(
                    account = id,
                    retry_s = backoff.as_secs(),
                    "inbox watch failed: {e}"
                ),
            }
            if started.elapsed() > Duration::from_secs(120) {
                backoff = RECONNECT_MIN;
            }
            tokio::time::sleep(backoff).await;
            backoff = (backoff * 2).min(RECONNECT_MAX);
        }
    }

    async fn watch_once(&self, id: AccountId) -> Result<()> {
        // Listened to first, so a folder list made in between is not missed.
        let mut events = self.subscribe();
        let account = self.db.lock().unwrap().account(id)?;
        let Some(inbox) = self
            .db
            .lock()
            .unwrap()
            .folder_by_role(id, FolderRole::Inbox)?
        else {
            // Folders not listed yet (a new account): start as soon as the
            // first sync lists them, rather than after a fixed wait.
            let _ = tokio::time::timeout(Duration::from_secs(30), async {
                loop {
                    match events.recv().await {
                        Ok(Event::MailboxChanged(a)) if a == id => return,
                        Err(broadcast::error::RecvError::Closed) => return,
                        _ => {}
                    }
                }
            })
            .await;
            return Err(Error::NotFound("inbox"));
        };
        // A dedicated connection: an IDLE session cannot do other work. It
        // is silent while waiting, so its commands are timed one by one.
        let credential = self.credential(&account).await?;
        let mut session = imap::connect_with(
            &account.config.imap,
            &account.config.username,
            &credential,
            None,
        )
        .await?;

        if !within(COMMAND_TIMEOUT, imap::has_capability(&mut session, "IDLE")).await? {
            tracing::info!(
                account = id,
                every_s = POLL_INTERVAL.as_secs(),
                "server has no IDLE; polling inbox"
            );
            drop(session);
            loop {
                tokio::time::sleep(POLL_INTERVAL).await;
                self.sync_inbox(id).await?;
            }
        }

        within(COMMAND_TIMEOUT, session.select(&inbox.path)).await?;
        tracing::info!(account = id, "watching inbox with IDLE");
        // IDLE reports only changes from now on: catch up on mail that came
        // while this connection was being set up (at start, after a dropped
        // connection, after waking up).
        if let Err(e) = self.sync_inbox(id).await {
            tracing::warn!(account = id, "inbox catch-up before IDLE failed: {e}");
        }
        loop {
            let mut idle = session.idle();
            within(COMMAND_TIMEOUT, idle.init()).await?;
            let response = {
                let (wait, _stop) = idle.wait_with_timeout(IDLE_REFRESH);
                wait.await?
            };
            session = within(COMMAND_TIMEOUT, idle.done()).await?;
            imap::drain(&mut session);
            match response {
                async_imap::extensions::idle::IdleResponse::NewData(_) => {
                    tracing::debug!(account = id, "IDLE: inbox changed");
                    tokio::time::sleep(IDLE_DEBOUNCE).await;
                    if let Err(e) = self.sync_inbox(id).await {
                        tracing::warn!(account = id, "inbox sync after IDLE failed: {e}");
                    }
                }
                async_imap::extensions::idle::IdleResponse::Timeout => {
                    tracing::debug!(account = id, "IDLE refresh");
                }
                async_imap::extensions::idle::IdleResponse::ManualInterrupt => {
                    // The stream ended: the server closed the connection.
                    return Err(Error::Io(std::io::ErrorKind::ConnectionAborted.into()));
                }
            }
        }
    }

    /// Fully syncs folders one after another on one connection.
    async fn sync_lane(
        &self,
        account: &Account,
        folders: &[&Folder],
        condstore: bool,
    ) -> Result<()> {
        let mut session = self.session(account).await?;
        let mut result = Ok(());
        for folder in folders {
            result = within(
                FOLDER_TIMEOUT,
                self.full_sync(&mut session, account.id, folder, condstore),
            )
            .await;
            if let Err(e) = &result {
                tracing::warn!(folder = folder.path, "folder sync failed: {e}");
                if !matches!(e, Error::Imap(async_imap::error::Error::No(_))) {
                    break; // the connection is probably gone
                }
                result = Ok(());
            }
        }
        self.release(account.id, session, &result);
        result
    }

    /// Handles a folder with STATUS alone when possible. Returns false when
    /// it needs a full sync (new or removed messages, or no CONDSTORE).
    ///
    /// Gmail's mod-sequence is account-wide, so it moves whenever anything
    /// changes anywhere; same UIDNEXT and count then means only flags can
    /// differ, which CHANGEDSINCE fetches cheaply.
    async fn quick_sync(
        &self,
        session: &mut Session,
        account: AccountId,
        folder: &Folder,
        condstore: bool,
    ) -> Result<bool> {
        if !condstore {
            return Ok(false);
        }
        let now = imap::status(session, &folder.path, condstore).await?;
        let before = self.db.lock().unwrap().folder_state(folder.id)?;
        let Some(since) = before.modseq else {
            return Ok(false);
        };
        if now.uid_next != before.uid_next
            || now.messages != before.messages
            || now.modseq.is_none()
        {
            return Ok(false);
        }
        if now.modseq != Some(since) {
            let changed = imap::sync_flags_since(session, &self.db, folder, since).await?;
            if changed > 0 {
                self.emit(Event::MailboxChanged(account));
            }
        } else {
            tracing::debug!(folder = folder.path, "unchanged, skipped");
        }
        self.db.lock().unwrap().set_folder_state(folder.id, now)?;
        Ok(true)
    }

    /// Full sync, then records the server state for the next quick check.
    async fn full_sync(
        &self,
        session: &mut Session,
        account: AccountId,
        folder: &Folder,
        condstore: bool,
    ) -> Result<()> {
        let now = imap::status(session, &folder.path, condstore).await?;
        let since = self.db.lock().unwrap().folder_state(folder.id)?.modseq;
        // With CONDSTORE only the newest messages' flags are re-read; flag
        // changes to older ones since the last sync come from CHANGEDSINCE.
        let changes_since = since.filter(|_| condstore);
        self.sync_one(session, account, folder, changes_since.is_some())
            .await?;
        if let Some(since) = changes_since
            && imap::sync_flags_since(session, &self.db, folder, since).await? > 0
        {
            self.emit(Event::MailboxChanged(account));
        }
        // Changes after the STATUS show up as a difference next time.
        self.db.lock().unwrap().set_folder_state(folder.id, now)?;
        Ok(())
    }

    async fn sync_one(
        &self,
        session: &mut Session,
        account: AccountId,
        folder: &Folder,
        recent_flags: bool,
    ) -> Result<()> {
        // Never synced (no UIDVALIDITY recorded yet): its mail is the initial
        // download, not new mail. An empty folder that was synced before
        // still announces its first arrival.
        let first_sync = self.db.lock().unwrap().uid_validity(folder.id)?.is_none();
        let new = imap::sync_folder(session, &self.db, folder, recent_flags).await?;
        if new > 0 {
            self.emit(Event::MailboxChanged(account));
        }
        self.backfill(session, account, folder).await;
        match folder.role {
            Some(FolderRole::Inbox) => {
                // Bodies first, so notifications can show a preview.
                self.prefetch(session, folder).await;
                self.emit(Event::MailboxChanged(account));
            }
            // The user's own folders (and Gmail labels) report new mail
            // too; the app notifies for the ones it was asked to.
            None => {}
            Some(_) => return Ok(()),
        }
        if new > 0 && !first_sync {
            let fresh: Vec<MessageSummary> = self
                .messages(folder.id, new)?
                .into_iter()
                .filter(|m| m.unread)
                .collect();
            if !fresh.is_empty() {
                tracing::info!(account, count = fresh.len(), "new mail");
                self.emit(Event::NewMail(account, fresh));
            }
        }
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
        if missing.is_empty() {
            return;
        }
        let uids: Vec<u32> = missing.iter().map(|(_, uid)| *uid).collect();
        match imap::fetch_raw_many(session, &folder.path, &uids).await {
            Ok(bodies) => {
                for (uid, raw) in bodies {
                    if let Some((id, _)) = missing.iter().find(|(_, u)| *u == uid) {
                        let _ = self.store_body(*id, &raw);
                    }
                }
            }
            Err(e) => tracing::debug!(folder = folder.path, "prefetch failed: {e}"),
        }
    }

    fn store_body(&self, id: MessageId, raw: &[u8]) -> Result<MessageBody> {
        let body = parse::body(id, raw);
        let db = self.db.lock().unwrap();
        db.store_body(id, raw, &parse::preview(&body.text), &body.text)?;
        db.set_has_attachments(id, !body.attachments.is_empty())?;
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
        let raw = imap::fetch_raw(&mut session, &folder.path, uid).await;
        self.release(account.id, session, &raw);
        self.store_body(id, &raw?)
    }

    /// Bodies for several messages: cached ones at once, the rest in one
    /// request per folder. Very large messages are skipped (open them to
    /// load them); failures just leave a message out.
    pub async fn load_bodies(&self, ids: &[MessageId]) -> Vec<MessageBody> {
        let mut out = Vec::new();
        let mut missing: Vec<MessageId> = Vec::new();
        for id in ids {
            match self.cached_body(*id) {
                Ok(Some(body)) => out.push(body),
                _ => missing.push(*id),
            }
        }
        let Ok(groups) = self.group(&missing) else {
            return out;
        };
        for ((account, folder), uids) in groups {
            let Ok((account, folder)) = self.account_folder(account, folder) else {
                continue;
            };
            let Ok(mut session) = self.session(&account).await else {
                continue;
            };
            let result = imap::fetch_raw_many(&mut session, &folder.path, &uids).await;
            self.release(account.id, session, &result);
            let Ok(raws) = result else { continue };
            let by_uid: HashMap<u32, MessageId> = {
                let db = self.db.lock().unwrap();
                missing
                    .iter()
                    .filter_map(|id| db.message(*id).ok())
                    .filter(|m| m.folder_id == folder.id)
                    .map(|m| (m.uid, m.id))
                    .collect()
            };
            for (uid, raw) in raws {
                if let Some(id) = by_uid.get(&uid)
                    && let Ok(body) = self.store_body(*id, &raw)
                {
                    out.push(body);
                }
            }
        }
        out
    }

    pub async fn set_unread(&self, id: MessageId, unread: bool) -> Result<()> {
        self.set_flag(id, "\\Seen", !unread, |db| db.set_unread(id, unread))
            .await
    }

    /// Marks many messages read or unread: one cache update, then one
    /// `UID STORE` per folder.
    pub async fn set_unread_many(&self, ids: &[MessageId], unread: bool) -> Result<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let groups = self.group(ids)?;
        {
            let db = self.db.lock().unwrap();
            for id in ids {
                db.set_unread(*id, unread)?;
            }
        }
        for (account, _) in groups.keys() {
            self.emit(Event::MailboxChanged(*account));
        }
        tracing::info!(count = ids.len(), unread, "marking messages");
        let mut result = Ok(());
        for ((account, folder), uids) in groups {
            let (account, folder) = self.account_folder(account, folder)?;
            let mut session = self.session(&account).await?;
            let stored =
                imap::store_flags(&mut session, &folder.path, &uids, "\\Seen", !unread).await;
            self.release(account.id, session, &stored);
            if let Err(e) = stored {
                tracing::warn!(folder = folder.path, "could not store flags: {e}");
                result = Err(e);
            }
        }
        result
    }

    pub async fn set_flagged(&self, id: MessageId, flagged: bool) -> Result<()> {
        self.set_flag(id, "\\Flagged", flagged, |db| db.set_flagged(id, flagged))
            .await
    }

    /// Flags the message a reply was sent to as `\Answered`, best effort.
    async fn mark_answered(&self, account: AccountId, message_id: &str) {
        let ids = match self
            .db
            .lock()
            .unwrap()
            .ids_by_message_id(account, message_id)
        {
            Ok(ids) => ids,
            Err(e) => {
                tracing::warn!("could not find the replied message: {e}");
                return;
            }
        };
        for id in ids {
            let result = self
                .set_flag(id, "\\Answered", true, |db| db.set_answered(id, true))
                .await;
            if let Err(e) = result {
                tracing::warn!("could not mark the message replied: {e}");
            }
        }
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
        let result = imap::store_flag(&mut session, &folder.path, uid, flag, on).await;
        self.release(account.id, session, &result);
        result
    }

    /// Deletes a folder (a label, on Gmail) on the server and forgets it.
    /// Inbox, Sent, Drafts, Trash, Junk and Archive cannot be deleted.
    pub async fn delete_folder(&self, folder: FolderId) -> Result<()> {
        let folder = self.db.lock().unwrap().folder(folder)?;
        if folder.role.is_some() {
            return Err(Error::Message(format!(
                "{} is a system folder and cannot be deleted",
                folder.name
            )));
        }
        let account = self.db.lock().unwrap().account(folder.account_id)?;
        // Gmail removes a label from every message before answering, which
        // can take minutes: a session of its own, with a long silence limit.
        let credential = self.credential(&account).await?;
        let deleted = async {
            let mut session = imap::connect_with(
                &account.config.imap,
                &account.config.username,
                &credential,
                Some(DELETE_FOLDER_TIMEOUT),
            )
            .await?;
            imap::delete_folder(&mut session, &folder.path).await?;
            let _ = session.logout().await;
            Ok::<_, Error>(())
        }
        .await;
        // Whatever the answer (or none), the folder list says what happened:
        // a timed-out delete may have gone through, and a folder that is
        // already gone needs no deleting.
        let mut session = self.session(&account).await?;
        let listed = imap::list_folders(&mut session).await;
        self.release(account.id, session, &listed);
        let remote = listed?;
        let gone = !remote.iter().any(|(path, _, _)| *path == folder.path);
        self.db
            .lock()
            .unwrap()
            .replace_folders(account.id, &remote)?;
        match deleted {
            Err(e) if !gone => return Err(e),
            Err(e) => tracing::info!(path = folder.path, "folder is gone despite: {e}"),
            Ok(()) => {}
        }
        self.emit(Event::MailboxChanged(account.id));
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
            self.release(account.id, session, &result);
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
            self.release(account.id, session, &result);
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

    /// Unsubscribes using the message's List-Unsubscribe method. Web-only
    /// links are returned for the caller to open in a browser.
    pub async fn unsubscribe(&self, id: MessageId) -> Result<Option<String>> {
        let body = self
            .cached_body(id)?
            .ok_or(Error::NotFound("downloaded message"))?;
        match body
            .unsubscribe
            .ok_or(Error::NotFound("unsubscribe link"))?
        {
            crate::models::Unsubscribe::OneClick(url) => {
                let http = crate::http::client()
                    .ok_or_else(|| Error::Tls("could not set up HTTPS".into()))?;
                let response = http
                    .post(&url)
                    .header("Content-Type", "application/x-www-form-urlencoded")
                    .body("List-Unsubscribe=One-Click")
                    .send()
                    .await
                    .map_err(|e| Error::Message(format!("unsubscribe request failed: {e}")))?;
                if !response.status().is_success() {
                    return Err(Error::Message(format!(
                        "unsubscribe was refused ({})",
                        response.status()
                    )));
                }
                tracing::info!("unsubscribed with one click");
                Ok(None)
            }
            crate::models::Unsubscribe::Mail(to) => {
                let account = self.db.lock().unwrap().message(id)?.account_id;
                let out = Outgoing {
                    to: vec![Address {
                        name: None,
                        email: to,
                    }],
                    subject: "unsubscribe".into(),
                    text: "unsubscribe".into(),
                    ..Default::default()
                };
                self.send(account, out).await?;
                tracing::info!("unsubscribed by email");
                Ok(None)
            }
            crate::models::Unsubscribe::Web(url) => Ok(Some(url)),
        }
    }

    /// Answers the meeting invitation in message `id`: an iTIP reply to its
    /// organizer from the account it arrived in (as the invited address,
    /// when the account has several). `subject` and `text` are the
    /// human-readable part, e.g. "Accepted: Design review".
    pub async fn respond_to_invite(
        &self,
        id: MessageId,
        status: crate::calendar::PartStat,
        subject: String,
        text: String,
    ) -> Result<()> {
        let body = self
            .cached_body(id)?
            .ok_or(Error::NotFound("downloaded message"))?;
        let invite = body.invite.ok_or(Error::NotFound("invitation"))?;
        let organizer = invite
            .organizer
            .clone()
            .ok_or(Error::NotFound("meeting organizer"))?;
        let (account, _, _) = self.locate(id)?;
        let me = invite
            .attendee(std::slice::from_ref(&account.config.email))
            .map(|a| a.address.clone())
            .unwrap_or_else(|| Address {
                name: Some(account.config.name.clone()).filter(|n| !n.is_empty()),
                email: account.config.email.clone(),
            });
        let out = Outgoing {
            to: vec![organizer],
            subject,
            text,
            calendar: Some(invite.reply(&me, status)),
            ..Default::default()
        };
        self.send(account.id, out).await?;
        tracing::info!(status = status.as_ical(), "answered an invitation");
        Ok(())
    }

    /// Saves a draft to the account's Drafts folder, replacing the previous
    /// save with the same `draft_id`.
    pub async fn save_draft(
        &self,
        account: AccountId,
        out: &Outgoing,
        draft_id: &str,
    ) -> Result<()> {
        let account = self.db.lock().unwrap().account(account)?;
        let drafts = self
            .db
            .lock()
            .unwrap()
            .folder_by_role(account.id, FolderRole::Drafts)?
            .ok_or(Error::NotFound("Drafts folder"))?;
        let message = smtp::build_draft(&account.config, out, draft_id)?;
        let mut session = self.session(&account).await?;
        let result = async {
            imap::delete_by_message_id(&mut session, &drafts.path, draft_id).await?;
            imap::append_flagged(
                &mut session,
                &drafts.path,
                "(\\Draft \\Seen)",
                &message.formatted(),
            )
            .await?;
            imap::sync_folder(&mut session, &self.db, &drafts, false).await
        }
        .await;
        self.release(account.id, session, &result);
        result?;
        tracing::debug!(account = account.id, "draft saved");
        self.emit(Event::MailboxChanged(account.id));
        Ok(())
    }

    /// Removes a saved draft.
    pub async fn delete_draft(&self, account: AccountId, draft_id: &str) -> Result<()> {
        let account = self.db.lock().unwrap().account(account)?;
        let Some(drafts) = self
            .db
            .lock()
            .unwrap()
            .folder_by_role(account.id, FolderRole::Drafts)?
        else {
            return Ok(());
        };
        let mut session = self.session(&account).await?;
        let result = async {
            imap::delete_by_message_id(&mut session, &drafts.path, draft_id).await?;
            imap::sync_folder(&mut session, &self.db, &drafts, false).await
        }
        .await;
        self.release(account.id, session, &result);
        result?;
        self.emit(Event::MailboxChanged(account.id));
        Ok(())
    }

    /// Sends a message and files a copy in the Sent folder.
    pub async fn send(&self, account: AccountId, out: Outgoing) -> Result<()> {
        let account = self.db.lock().unwrap().account(account)?;
        let credential = self.credential(&account).await?;
        // Signing and encrypting run GnuPG, which may wait for the user's
        // passphrase: off the async threads.
        let message = if out.sign || out.encrypt {
            let config = account.config.clone();
            let out = out.clone();
            tokio::task::spawn_blocking(move || smtp::build(&config, &out))
                .await
                .map_err(|e| Error::Message(e.to_string()))??
        } else {
            smtp::build(&account.config, &out)?
        };
        tracing::info!(
            account = account.id,
            recipients = out.to.len() + out.cc.len() + out.bcc.len(),
            "sending message"
        );
        smtp::send(&account.config, &credential, &message).await?;
        if let Some(original) = &out.in_reply_to {
            self.mark_answered(account.id, original).await;
        }
        if let Some(draft) = &out.draft_id
            && let Err(e) = self.delete_draft(account.id, draft).await
        {
            tracing::warn!("sent, but the draft was not removed: {e}");
        }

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
                let result = imap::append(&mut session, &sent.path, &message.formatted()).await;
                self.release(account.id, session, &result);
                result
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
        .join("postnova")
        .join("mail.sqlite3")
}

/// `fut`, or [`Error::Timeout`] when it takes longer than `limit`.
async fn within<T, E: Into<Error>>(
    limit: Duration,
    fut: impl std::future::Future<Output = std::result::Result<T, E>>,
) -> Result<T> {
    tokio::time::timeout(limit, fut)
        .await
        .map_err(|_| Error::Timeout)?
        .map_err(Into::into)
}
