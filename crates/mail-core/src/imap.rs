// SPDX-License-Identifier: GPL-3.0-only

//! IMAP access: connecting, listing folders and syncing them into the cache.

use std::collections::HashSet;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use async_imap::types::{Flag, NameAttribute};
use chrono::Utc;
use futures::TryStreamExt;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;

use crate::config::{Security, ServerConfig};
use crate::db::{Db, Flags, NewMessage};
use crate::error::{Error, Result};
use crate::models::{Folder, FolderRole};
use crate::parse;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// How many of the newest messages to fetch the first time a folder syncs.
pub const INITIAL_WINDOW: u32 = 300;
/// Only the headers the cache uses; full Gmail headers are 5-10 KB each.
const HEADER_QUERY: &str = "(UID FLAGS INTERNALDATE BODY.PEEK[HEADER.FIELDS (FROM TO CC SUBJECT DATE MESSAGE-ID IN-REPLY-TO REFERENCES CONTENT-TYPE)])";
/// [`HEADER_QUERY`] plus Gmail's labels.
const GMAIL_HEADER_QUERY: &str = "(UID FLAGS X-GM-LABELS INTERNALDATE BODY.PEEK[HEADER.FIELDS (FROM TO CC SUBJECT DATE MESSAGE-ID IN-REPLY-TO REFERENCES CONTENT-TYPE)])";

/// Whether the folder's account is on Gmail, which has labels.
fn is_gmail(db: &std::sync::Mutex<Db>, folder: &Folder) -> bool {
    db.lock()
        .unwrap()
        .account(folder.account_id)
        .is_ok_and(|a| {
            let host = a.config.imap.host.to_ascii_lowercase();
            host.ends_with("gmail.com") || host.ends_with("googlemail.com")
        })
}

fn header_query(gmail: bool) -> &'static str {
    if gmail {
        GMAIL_HEADER_QUERY
    } else {
        HEADER_QUERY
    }
}

fn flags_query(gmail: bool) -> &'static str {
    if gmail {
        "(UID FLAGS X-GM-LABELS)"
    } else {
        "(UID FLAGS)"
    }
}
/// Bodies larger than this are not downloaded ahead of time.
const PREFETCH_MAX_BYTES: u32 = 512 * 1024;

/// How long a server may stay silent while an answer is awaited. A
/// connection a network change left open but dead would otherwise hang the
/// operation (and every sync behind it) forever.
pub const READ_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug)]
enum Transport {
    Plain(TcpStream),
    Tls(Box<TlsStream<TcpStream>>),
}

/// A connection to the server that fails an operation when the server
/// answers nothing for `timeout` while it is awaited (not while the
/// connection merely waits unused in the pool).
#[derive(Debug)]
pub struct Stream {
    transport: Transport,
    timeout: Option<Duration>,
    read_deadline: Option<Pin<Box<tokio::time::Sleep>>>,
    write_deadline: Option<Pin<Box<tokio::time::Sleep>>>,
}

impl Stream {
    fn new(transport: Transport, timeout: Option<Duration>) -> Self {
        Self {
            transport,
            timeout,
            read_deadline: None,
            write_deadline: None,
        }
    }
}

/// `Pending` turns into a timeout error once the deadline passes.
fn guard<T>(
    poll: Poll<std::io::Result<T>>,
    deadline: &mut Option<Pin<Box<tokio::time::Sleep>>>,
    timeout: Option<Duration>,
    cx: &mut Context<'_>,
) -> Poll<std::io::Result<T>> {
    use std::future::Future;
    match poll {
        Poll::Ready(result) => {
            *deadline = None;
            Poll::Ready(result)
        }
        Poll::Pending => {
            let Some(limit) = timeout else {
                return Poll::Pending;
            };
            let sleep = deadline.get_or_insert_with(|| Box::pin(tokio::time::sleep(limit)));
            if sleep.as_mut().poll(cx).is_ready() {
                *deadline = None;
                return Poll::Ready(Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "the mail server stopped answering",
                )));
            }
            Poll::Pending
        }
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let poll = match &mut this.transport {
            Transport::Plain(s) => Pin::new(s).poll_read(cx, buf),
            Transport::Tls(s) => Pin::new(s).poll_read(cx, buf),
        };
        guard(poll, &mut this.read_deadline, this.timeout, cx)
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let this = self.get_mut();
        let poll = match &mut this.transport {
            Transport::Plain(s) => Pin::new(s).poll_write(cx, buf),
            Transport::Tls(s) => Pin::new(s).poll_write(cx, buf),
        };
        guard(poll, &mut this.write_deadline, this.timeout, cx)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let poll = match &mut this.transport {
            Transport::Plain(s) => Pin::new(s).poll_flush(cx),
            Transport::Tls(s) => Pin::new(s).poll_flush(cx),
        };
        guard(poll, &mut this.write_deadline, this.timeout, cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        match &mut self.get_mut().transport {
            Transport::Plain(s) => Pin::new(s).poll_shutdown(cx),
            Transport::Tls(s) => Pin::new(s).poll_shutdown(cx),
        }
    }
}

pub type Session = async_imap::Session<Stream>;

/// Connects and logs in.
/// What to log in with.
#[derive(Clone)]
pub enum Credential {
    Password(String),
    /// OAuth 2.0 access token, sent with SASL XOAUTH2.
    Token(String),
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Credential::Password(_) => "Password(***)",
            Credential::Token(_) => "Token(***)",
        })
    }
}

struct XOAuth2 {
    payload: String,
    sent: bool,
}

impl async_imap::Authenticator for XOAuth2 {
    type Response = String;

    fn process(&mut self, _challenge: &[u8]) -> String {
        // On failure the server sends an error challenge; an empty reply
        // ends the exchange so the NO comes back.
        if std::mem::replace(&mut self.sent, true) {
            String::new()
        } else {
            self.payload.clone()
        }
    }
}

/// TCP keepalive: a connection a network change left open but dead (common
/// after long idle periods, e.g. a router forgetting it) fails within about
/// two minutes instead of hanging.
fn keep_alive(tcp: &TcpStream) {
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(Duration::from_secs(60))
        .with_interval(Duration::from_secs(15))
        .with_retries(4);
    if let Err(e) = socket2::SockRef::from(tcp).set_tcp_keepalive(&keepalive) {
        tracing::debug!("TCP keepalive not set: {e}");
    }
}

pub async fn connect(
    server: &ServerConfig,
    username: &str,
    credential: &Credential,
) -> Result<Session> {
    connect_with(server, username, credential, Some(READ_TIMEOUT)).await
}

/// [`connect`] with a chosen silence limit; `None` for an IDLE connection,
/// which is silent by design (its commands are timed by the caller).
pub async fn connect_with(
    server: &ServerConfig,
    username: &str,
    credential: &Credential,
    timeout: Option<Duration>,
) -> Result<Session> {
    let started = std::time::Instant::now();
    tracing::debug!(host = server.host, port = server.port, security = ?server.security, "IMAP connecting");
    let result = tokio::time::timeout(CONNECT_TIMEOUT, async {
        let tcp = TcpStream::connect((server.host.as_str(), server.port)).await?;
        keep_alive(&tcp);
        let client = match server.security {
            Security::Tls => {
                let tls = crate::tls::connect(tcp, &server.host).await?;
                let mut client =
                    async_imap::Client::new(Stream::new(Transport::Tls(Box::new(tls)), timeout));
                read_greeting(&mut client).await?;
                client
            }
            Security::StartTls => {
                let mut client =
                    async_imap::Client::new(Stream::new(Transport::Plain(tcp), timeout));
                read_greeting(&mut client).await?;
                client.run_command_and_check_ok("STARTTLS", None).await?;
                let Transport::Plain(tcp) = client.into_inner().transport else {
                    unreachable!()
                };
                let tls = crate::tls::connect(tcp, &server.host).await?;
                async_imap::Client::new(Stream::new(Transport::Tls(Box::new(tls)), timeout))
            }
            Security::None => {
                let mut client =
                    async_imap::Client::new(Stream::new(Transport::Plain(tcp), timeout));
                read_greeting(&mut client).await?;
                client
            }
        };
        let logged_in = match credential {
            Credential::Password(password) => client.login(username, password).await,
            Credential::Token(token) => {
                let auth = XOAuth2 {
                    payload: crate::oauth::xoauth2(username, token),
                    sent: false,
                };
                client.authenticate("XOAUTH2", auth).await
            }
        };
        logged_in.map_err(|(e, _)| match e {
            async_imap::error::Error::No(msg) | async_imap::error::Error::Bad(msg) => {
                Error::Auth(msg)
            }
            other => Error::Imap(other),
        })
    })
    .await
    .map_err(|_| Error::Timeout)
    .flatten();
    match &result {
        Ok(_) => tracing::info!(
            host = server.host,
            ms = started.elapsed().as_millis() as u64,
            "IMAP logged in"
        ),
        Err(e) => tracing::warn!(
            host = server.host,
            port = server.port,
            "IMAP connect failed: {e}"
        ),
    }
    result
}

async fn read_greeting(client: &mut async_imap::Client<Stream>) -> Result<()> {
    client
        .read_response()
        .await?
        .ok_or_else(|| Error::Io(std::io::ErrorKind::UnexpectedEof.into()))?;
    Ok(())
}

/// Lists selectable folders as (path, display name, role).
pub async fn list_folders(
    session: &mut Session,
) -> Result<Vec<(String, String, Option<FolderRole>)>> {
    let names: Vec<_> = session
        .list(Some(""), Some("*"))
        .await?
        .try_collect()
        .await?;
    drain(session);

    let mut folders: Vec<(String, String, Option<FolderRole>)> = Vec::new();
    for n in &names {
        let attrs = n.attributes();
        // Virtual folders duplicate everything else; skip them for now.
        // Gmail's "Important" is one too (RFC 8457 \Important).
        let important = attrs.iter().any(
            |a| matches!(a, NameAttribute::Extension(e) if e.trim_start_matches('\\').eq_ignore_ascii_case("Important")),
        );
        if important
            || attrs.iter().any(|a| {
                matches!(
                    a,
                    NameAttribute::NoSelect | NameAttribute::All | NameAttribute::Flagged
                )
            })
        {
            continue;
        }
        let path = n.name().to_owned();
        let role = if path.eq_ignore_ascii_case("INBOX") {
            Some(FolderRole::Inbox)
        } else {
            attrs.iter().find_map(|a| match a {
                NameAttribute::Sent => Some(FolderRole::Sent),
                NameAttribute::Drafts => Some(FolderRole::Drafts),
                NameAttribute::Trash => Some(FolderRole::Trash),
                NameAttribute::Junk => Some(FolderRole::Junk),
                NameAttribute::Archive => Some(FolderRole::Archive),
                _ => None,
            })
        };
        let leaf = match n.delimiter() {
            Some(d) if !d.is_empty() => path.rsplit(d).next().unwrap_or(&path),
            _ => &path,
        };
        folders.push((path.clone(), decode_utf7(leaf), role));
    }
    tracing::debug!(
        listed = names.len(),
        selectable = folders.len(),
        "IMAP folders"
    );

    // Servers without SPECIAL-USE: guess roles from common names.
    for (role, guesses) in [
        (
            FolderRole::Sent,
            &["sent", "sent items", "sent messages", "sent mail"][..],
        ),
        (FolderRole::Drafts, &["drafts"][..]),
        (
            FolderRole::Trash,
            &["trash", "deleted items", "deleted messages", "bin"][..],
        ),
        (
            FolderRole::Junk,
            &["junk", "spam", "junk e-mail", "junk email"][..],
        ),
        (FolderRole::Archive, &["archive", "archives"][..]),
    ] {
        if folders.iter().any(|f| f.2 == Some(role)) {
            continue;
        }
        if let Some(f) = folders
            .iter_mut()
            .find(|f| f.2.is_none() && guesses.contains(&f.1.to_lowercase().as_str()))
        {
            f.2 = Some(role);
        }
    }
    Ok(folders)
}

/// Brings one folder's cache up to date: new headers, changed flags and
/// removed messages. Returns how many new messages arrived.
/// Syncs a folder: flags of cached messages, removals, and new messages.
/// With `recent_flags`, flags are re-read for the newest messages only
/// (the caller catches the rest with CONDSTORE's CHANGEDSINCE).
pub async fn sync_folder(
    session: &mut Session,
    db: &std::sync::Mutex<Db>,
    folder: &Folder,
    recent_flags: bool,
) -> Result<usize> {
    let started = std::time::Instant::now();
    let gmail = is_gmail(db, folder);
    let mailbox = session.examine(&folder.path).await?;
    drain(session);
    if let Some(v) = mailbox.uid_validity {
        db.lock().unwrap().set_uid_validity(folder.id, v)?;
    }
    if mailbox.exists == 0 {
        db.lock().unwrap().retain_uids(folder.id, &HashSet::new())?;
        return Ok(0);
    }

    let known_max = db.lock().unwrap().max_uid(folder.id)?;

    // Flags of everything we already know, and which UIDs still exist.
    if let Some(max) = known_max {
        // Flags are re-read for the newest messages only: re-reading those of
        // a whole 20k-message folder (with older mail downloaded) on every
        // sync is what makes syncs slow.
        let mut cached = db.lock().unwrap().uids(folder.id)?;
        cached.sort_unstable();
        let lowest = match cached.len().checked_sub(INITIAL_WINDOW as usize) {
            Some(i) if recent_flags => cached[i],
            _ => cached.first().copied().unwrap_or(max),
        };
        let fetches: Vec<_> = session
            .uid_fetch(format!("{lowest}:{max}"), flags_query(gmail))
            .await?
            .try_collect()
            .await?;
        let flags: Vec<(u32, Flags)> = fetches
            .iter()
            .filter_map(|f| Some((f.uid?, flag_state(f))))
            .collect();
        let mut alive: HashSet<u32> = flags.iter().map(|f| f.0).collect();
        // Older cached mail: which still exists, from one cheap search.
        if cached.first().is_some_and(|&first| first < lowest) {
            let all = session.uid_search("ALL").await?;
            drain(session);
            alive.extend(all.into_iter().filter(|u| *u < lowest));
        }
        // Messages inside our window that the cache lacks (e.g. a failed
        // insert, or one moved back here) are fetched again.
        let mut missing: Vec<u32> = {
            let mut cache = db.lock().unwrap();
            cache.update_flags(folder.id, &flags)?;
            let removed = cache.retain_uids(folder.id, &alive)?;
            if removed > 0 {
                tracing::debug!(folder = folder.path, removed, "messages gone from server");
            }
            let known: HashSet<u32> = cache.uids(folder.id)?.into_iter().collect();
            alive
                .iter()
                .filter(|u| **u >= lowest && !known.contains(u))
                .copied()
                .collect()
        };
        if !missing.is_empty() {
            missing.sort_unstable();
            tracing::debug!(
                folder = folder.path,
                count = missing.len(),
                "refetching missing headers"
            );
            let fetches: Vec<_> = session
                .uid_fetch(uid_set(&missing), header_query(gmail))
                .await?
                .try_collect()
                .await?;
            let refetched: Vec<NewMessage> = fetches.iter().filter_map(header_from_fetch).collect();
            db.lock().unwrap().insert_messages(folder.id, &refetched)?;
        }
    }

    // New messages.
    let fetches: Vec<_> = match known_max {
        Some(max) => {
            session
                .uid_fetch(format!("{}:*", max + 1), header_query(gmail))
                .await?
                .try_collect()
                .await?
        }
        None => {
            let start = mailbox.exists.saturating_sub(INITIAL_WINDOW - 1).max(1);
            session
                .fetch(format!("{start}:*"), header_query(gmail))
                .await?
                .try_collect()
                .await?
        }
    };
    drain(session);

    let new: Vec<NewMessage> = fetches
        .iter()
        // `max+1:*` always returns the last message, even if already known.
        .filter(|f| !known_max.is_some_and(|max| f.uid.is_some_and(|uid| uid <= max)))
        .filter_map(header_from_fetch)
        .collect();
    db.lock().unwrap().insert_messages(folder.id, &new)?;
    tracing::info!(
        folder = folder.path,
        exists = mailbox.exists,
        new = new.len(),
        first_sync = known_max.is_none(),
        ms = started.elapsed().as_millis() as u64,
        "folder synced"
    );
    Ok(new.len())
}

/// Downloads a full message without marking it read.
pub async fn fetch_raw(session: &mut Session, folder: &str, uid: u32) -> Result<Vec<u8>> {
    session.examine(folder).await?;
    let fetches: Vec<_> = session
        .uid_fetch(uid.to_string(), "BODY.PEEK[]")
        .await?
        .try_collect()
        .await?;
    drain(session);
    let raw = fetches
        .iter()
        .find_map(|f| f.body().map(<[u8]>::to_vec))
        .ok_or(Error::NotFound("message on server"))?;
    tracing::debug!(folder, uid, bytes = raw.len(), "message downloaded");
    Ok(raw)
}

/// Applies flag changes made since `since` (a CONDSTORE mod-sequence) to
/// the cached window. Used when nothing arrived or left the folder.
pub async fn sync_flags_since(
    session: &mut Session,
    db: &std::sync::Mutex<Db>,
    folder: &Folder,
    since: u64,
) -> Result<usize> {
    let window = {
        let uids = db.lock().unwrap().uids(folder.id)?;
        uids.iter().min().copied().zip(uids.iter().max().copied())
    };
    let Some((lowest, max)) = window else {
        return Ok(0);
    };
    let gmail = is_gmail(db, folder);
    session.examine(&folder.path).await?;
    let fetches: Vec<_> = session
        .uid_fetch(
            format!("{lowest}:{max}"),
            format!("{} (CHANGEDSINCE {since})", flags_query(gmail)),
        )
        .await?
        .try_collect()
        .await?;
    drain(session);
    let flags: Vec<(u32, Flags)> = fetches
        .iter()
        .filter_map(|f| Some((f.uid?, flag_state(f))))
        .collect();
    db.lock().unwrap().update_flags(folder.id, &flags)?;
    tracing::debug!(
        folder = folder.path,
        changed = flags.len(),
        "flags updated since modseq"
    );
    Ok(flags.len())
}

/// Asks the server for messages in `folder` containing `query`, and caches
/// the headers of up to `limit` of the newest that are not cached yet.
/// Returns how many were added.
pub async fn search_and_cache(
    session: &mut Session,
    db: &std::sync::Mutex<Db>,
    folder: &Folder,
    query: &str,
    limit: usize,
) -> Result<usize> {
    let gmail = is_gmail(db, folder);
    // Words and operators (see `search`); nothing is asked when the query
    // would not narrow the folder down.
    let Some(criteria) = crate::search::Query::parse(query).imap_criteria(gmail) else {
        return Ok(0);
    };
    let charset = if criteria.is_ascii() {
        ""
    } else {
        "CHARSET UTF-8 "
    };
    session.examine(&folder.path).await?;
    let found = session.uid_search(format!("{charset}{criteria}")).await?;
    drain(session);
    let known: HashSet<u32> = db.lock().unwrap().uids(folder.id)?.into_iter().collect();
    let mut missing: Vec<u32> = found.into_iter().filter(|u| !known.contains(u)).collect();
    missing.sort_unstable_by(|a, b| b.cmp(a));
    missing.truncate(limit);
    if missing.is_empty() {
        return Ok(0);
    }
    let fetches: Vec<_> = session
        .uid_fetch(uid_set(&missing), header_query(gmail))
        .await?
        .try_collect()
        .await?;
    drain(session);
    let new: Vec<NewMessage> = fetches.iter().filter_map(header_from_fetch).collect();
    db.lock().unwrap().insert_messages(folder.id, &new)?;
    tracing::info!(
        folder = folder.path,
        added = new.len(),
        "server search results cached"
    );
    Ok(new.len())
}

/// Downloads the headers of up to `batch` messages older than any cached
/// ("Download all older mail"). Returns (fetched, cached, total): cached
/// reaches total when everything is in.
pub async fn backfill(
    session: &mut Session,
    db: &std::sync::Mutex<Db>,
    folder: &Folder,
    batch: u32,
) -> Result<(usize, u32, u32)> {
    let gmail = is_gmail(db, folder);
    let mailbox = session.examine(&folder.path).await?;
    drain(session);
    let total = mailbox.exists;
    let have = db.lock().unwrap().uids(folder.id)?.len() as u32;
    if have >= total {
        return Ok((0, total, total));
    }
    // The cache holds the newest messages, sequence numbers
    // total-have+1 … total; the batch ends just below them.
    let end = total - have;
    let start = end.saturating_sub(batch.saturating_sub(1)).max(1);
    let fetches: Vec<_> = session
        .fetch(format!("{start}:{end}"), header_query(gmail))
        .await?
        .try_collect()
        .await?;
    drain(session);
    let older: Vec<NewMessage> = fetches.iter().filter_map(header_from_fetch).collect();
    if older.is_empty() {
        // Nothing more to get (the counts disagree): stop asking.
        return Ok((0, total, total));
    }
    db.lock().unwrap().insert_messages(folder.id, &older)?;
    let have = db.lock().unwrap().uids(folder.id)?.len() as u32;
    tracing::debug!(folder = folder.path, have, total, "older mail downloaded");
    Ok((older.len(), have.min(total), total))
}

/// Downloads several messages in one round trip, skipping very large ones.
pub async fn fetch_raw_many(
    session: &mut Session,
    folder: &str,
    uids: &[u32],
) -> Result<Vec<(u32, Vec<u8>)>> {
    if uids.is_empty() {
        return Ok(vec![]);
    }
    session.examine(folder).await?;
    let sizes: Vec<_> = session
        .uid_fetch(uid_set(uids), "(UID RFC822.SIZE)")
        .await?
        .try_collect()
        .await?;
    let small: Vec<u32> = sizes
        .iter()
        .filter(|f| f.size.is_some_and(|s| s <= PREFETCH_MAX_BYTES))
        .filter_map(|f| f.uid)
        .collect();
    if small.is_empty() {
        return Ok(vec![]);
    }
    let fetches: Vec<_> = session
        .uid_fetch(uid_set(&small), "(UID BODY.PEEK[])")
        .await?
        .try_collect()
        .await?;
    drain(session);
    let bodies: Vec<(u32, Vec<u8>)> = fetches
        .iter()
        .filter_map(|f| Some((f.uid?, f.body()?.to_vec())))
        .collect();
    tracing::debug!(
        folder,
        requested = uids.len(),
        fetched = bodies.len(),
        "bodies downloaded"
    );
    Ok(bodies)
}

/// Adds or removes a system flag such as `\Seen` or `\Flagged`.
pub async fn store_flag(
    session: &mut Session,
    folder: &str,
    uid: u32,
    flag: &str,
    on: bool,
) -> Result<()> {
    store_flags(session, folder, &[uid], flag, on).await
}

/// Adds or removes a flag on many messages of a folder in one command.
pub async fn store_flags(
    session: &mut Session,
    folder: &str,
    uids: &[u32],
    flag: &str,
    on: bool,
) -> Result<()> {
    if uids.is_empty() {
        return Ok(());
    }
    session.select(folder).await?;
    let op = if on { "+FLAGS.SILENT" } else { "-FLAGS.SILENT" };
    let _: Vec<_> = session
        .uid_store(uid_set(uids), format!("{op} ({flag})"))
        .await?
        .try_collect()
        .await?;
    tracing::debug!(
        folder,
        count = uids.len(),
        flag,
        on,
        "flags stored on server"
    );
    drain(session);
    Ok(())
}

/// Saves a sent message into a folder.
pub async fn append(session: &mut Session, folder: &str, raw: &[u8]) -> Result<()> {
    append_flagged(session, folder, "(\\Seen)", raw).await
}

/// Saves a message into a folder with the given flags, e.g. `(\Draft \Seen)`.
pub async fn append_flagged(
    session: &mut Session,
    folder: &str,
    flags: &str,
    raw: &[u8],
) -> Result<()> {
    session.append(folder, Some(flags), None, raw).await?;
    drain(session);
    Ok(())
}

/// Permanently removes messages with this Message-ID from a folder.
/// Returns how many were removed.
pub async fn delete_by_message_id(
    session: &mut Session,
    folder: &str,
    message_id: &str,
) -> Result<usize> {
    let id = message_id
        .trim()
        .trim_matches(['<', '>'])
        .replace(['"', '\\'], "");
    if id.is_empty() {
        return Ok(0);
    }
    session.select(folder).await?;
    let uids: Vec<u32> = session
        .uid_search(format!("HEADER Message-ID \"{id}\""))
        .await?
        .into_iter()
        .collect();
    drain(session);
    if uids.is_empty() {
        return Ok(0);
    }
    expunge_uids(session, &uid_set(&uids)).await?;
    drain(session);
    Ok(uids.len())
}

fn header_from_fetch(f: &async_imap::types::Fetch) -> Option<NewMessage> {
    let uid = f.uid?;
    let flags = flag_state(f);
    let date = f.internal_date().map(|d| d.with_timezone(&Utc));
    let mut message = parse::headers(
        uid,
        f.header().unwrap_or_default(),
        date,
        flags.unread,
        flags.flagged,
    );
    message.answered = flags.answered;
    message.labels = flags.labels.unwrap_or_default();
    Some(message)
}

/// `1,5,7` style UID set.
pub fn uid_set(uids: &[u32]) -> String {
    uids.iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",")
}

/// Cheap check of a folder's state without selecting it.
pub async fn status(
    session: &mut Session,
    path: &str,
    condstore: bool,
) -> Result<crate::db::FolderState> {
    let items = if condstore {
        "(MESSAGES UIDNEXT HIGHESTMODSEQ)"
    } else {
        "(MESSAGES UIDNEXT)"
    };
    let mailbox = session.status(path, items).await?;
    drain(session);
    Ok(crate::db::FolderState {
        uid_next: mailbox.uid_next,
        modseq: mailbox.highest_modseq,
        messages: Some(mailbox.exists),
    })
}

pub async fn has_capability(session: &mut Session, name: &str) -> Result<bool> {
    let caps = session.capabilities().await?;
    drain(session);
    Ok(caps.has_str(name))
}

/// Moves messages to another folder: `UID MOVE` when the server has it,
/// otherwise copy, mark deleted and expunge.
pub async fn move_uids(session: &mut Session, from: &str, uids: &[u32], to: &str) -> Result<()> {
    let set = uid_set(uids);
    let can_move = has_capability(session, "MOVE").await?;
    session.select(from).await?;
    if can_move {
        session.uid_mv(&set, to).await?;
    } else {
        session.uid_copy(&set, to).await?;
        expunge_uids(session, &set).await?;
    }
    drain(session);
    tracing::info!(
        from,
        to,
        count = uids.len(),
        via_move = can_move,
        "messages moved"
    );
    Ok(())
}

/// Permanently removes messages from a folder.
pub async fn delete_uids(session: &mut Session, folder: &str, uids: &[u32]) -> Result<()> {
    session.select(folder).await?;
    expunge_uids(session, &uid_set(uids)).await?;
    drain(session);
    tracing::info!(folder, count = uids.len(), "messages deleted");
    Ok(())
}

/// Marks `set` deleted in the selected folder and expunges it. Without
/// UIDPLUS a plain EXPUNGE also removes other messages already marked
/// deleted, which is what other clients expect anyway.
async fn expunge_uids(session: &mut Session, set: &str) -> Result<()> {
    let _: Vec<_> = session
        .uid_store(set, "+FLAGS.SILENT (\\Deleted)")
        .await?
        .try_collect()
        .await?;
    if has_capability(session, "UIDPLUS").await? {
        let _: Vec<_> = session.uid_expunge(set).await?.try_collect().await?;
    } else {
        let _: Vec<_> = session.expunge().await?.try_collect().await?;
    }
    Ok(())
}

/// Creates a folder and subscribes to it.
pub async fn create_folder(session: &mut Session, path: &str) -> Result<()> {
    session.create(path).await?;
    let _ = session.subscribe(path).await;
    drain(session);
    tracing::info!(path, "folder created");
    Ok(())
}

fn flag_state(fetch: &async_imap::types::Fetch) -> Flags {
    let mut state = Flags {
        unread: true,
        labels: fetch.gmail_labels().map(|labels| user_labels(labels)),
        ..Flags::default()
    };
    for f in fetch.flags() {
        match f {
            Flag::Seen => state.unread = false,
            Flag::Flagged => state.flagged = true,
            Flag::Answered => state.answered = true,
            _ => {}
        }
    }
    state
}

/// Gmail labels worth showing: system ones (`\\Inbox`, `\\Important`, …)
/// are left out, the rest decoded from modified UTF-7.
fn user_labels(labels: &[std::borrow::Cow<'_, str>]) -> Vec<String> {
    labels
        .iter()
        .filter(|l| !l.starts_with('\\') && !l.is_empty())
        .map(|l| decode_utf7(l))
        .collect()
}

/// The library queues untagged responses on a bounded channel; empty it so a
/// long session never stalls.
pub(crate) fn drain(session: &mut Session) {
    while session.unsolicited_responses.try_recv().is_ok() {}
}

/// Decodes IMAP's modified UTF-7 folder names (RFC 3501 §5.1.3).
pub fn decode_utf7(s: &str) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+,";
    let mut out = String::new();
    let mut rest = s;
    while let Some(start) = rest.find('&') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('-') else {
            out.push_str(&rest[start..]);
            return out;
        };
        let encoded = &after[..end];
        if encoded.is_empty() {
            out.push('&');
        } else {
            let mut bits = 0u32;
            let mut nbits = 0;
            let mut units = Vec::new();
            for c in encoded.bytes() {
                let Some(v) = ALPHABET.iter().position(|&a| a == c) else {
                    continue;
                };
                bits = (bits << 6) | v as u32;
                nbits += 6;
                if nbits >= 16 {
                    nbits -= 16;
                    units.push((bits >> nbits) as u16);
                    bits &= (1 << nbits) - 1;
                }
            }
            out.push_str(&String::from_utf16_lossy(&units));
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::decode_utf7;

    #[test]
    fn decodes_modified_utf7() {
        assert_eq!(decode_utf7("INBOX"), "INBOX");
        assert_eq!(decode_utf7("Entw&APw-rfe"), "Entwürfe");
        assert_eq!(decode_utf7("&ZeVnLIqe-"), "日本語");
        assert_eq!(decode_utf7("Tom &- Jerry"), "Tom & Jerry");
    }
}
