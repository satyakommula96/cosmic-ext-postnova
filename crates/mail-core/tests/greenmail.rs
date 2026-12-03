// SPDX-License-Identifier: GPL-3.0-only

//! End-to-end test against a real IMAP/SMTP server. Opt-in:
//!
//! ```sh
//! docker run -d --rm --name cm-greenmail -p 3025:3025 -p 3143:3143 \
//!   -e GREENMAIL_OPTS="-Dgreenmail.setup.test.all -Dgreenmail.hostname=0.0.0.0 -Dgreenmail.users=$(echo {me,add,idle,drafts,outbox,offline,search,invite,older,unicode,attach,others,online,replies}:secret@localhost | tr ' ' ,)" \
//!   greenmail/standalone:2.1.2
//! cargo test -p mail-core --test greenmail -- --ignored
//! ```

use std::sync::Arc;

use mail_core::MailService;
use mail_core::config::{AccountConfig, Security, ServerConfig};
use mail_core::db::Db;
use mail_core::models::{
    AccountId, Address, FolderRole, MessageSummary, Outgoing, OutgoingAttachment,
};
use mail_core::secrets::MemoryStore;
use mail_core::service::Destination;

thread_local! {
    static MAILBOX: std::cell::Cell<&'static str> = const { std::cell::Cell::new("me") };
}

/// Gives the running test a mailbox of its own: GreenMail refuses commands
/// on a mailbox while another session deletes from it, so tests sharing one
/// would fail each other. Each name must be among the server's users (see
/// the command above and `.github/workflows/ci.yml`).
fn mailbox(user: &'static str) {
    MAILBOX.with(|m| m.set(user));
}

/// The running test's address.
fn me() -> String {
    format!("{}@localhost", MAILBOX.with(std::cell::Cell::get))
}

fn config() -> AccountConfig {
    let host = std::env::var("GREENMAIL_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    AccountConfig {
        auth: Default::default(),
        signature: String::new(),
        label: String::new(),
        name: "Me".into(),
        email: me(),
        username: MAILBOX.with(std::cell::Cell::get).into(),
        imap: ServerConfig {
            host: host.clone(),
            port: 3143,
            security: Security::None,
        },
        smtp: ServerConfig {
            host,
            port: 3025,
            security: Security::None,
        },
    }
}

#[tokio::test]
#[ignore = "needs a GreenMail server"]
async fn add_send_sync_read_flag() {
    mailbox("add");
    let service = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));

    // A wrong password is rejected and nothing is saved.
    assert!(service.add_account(config(), "wrong".into()).await.is_err());
    assert!(service.accounts().unwrap().is_empty());

    let account = service
        .add_account(config(), "secret".into())
        .await
        .unwrap();

    let subject = format!("hello {}", std::process::id());
    service
        .send(
            account.id,
            Outgoing {
                to: vec![Address {
                    name: None,
                    email: me(),
                }],
                subject: subject.clone(),
                text: "First line\nSecond line".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    service.sync_account(account.id).await.unwrap();
    let folders = service.folders(account.id).unwrap();
    let inbox = folders
        .iter()
        .find(|f| f.role == Some(FolderRole::Inbox))
        .expect("inbox");
    let msg = service
        .messages(inbox.id, 50)
        .unwrap()
        .into_iter()
        .find(|m| m.subject == subject)
        .expect("sent message arrives in inbox");
    assert!(msg.unread);
    assert_eq!(
        msg.preview, "First line Second line",
        "inbox bodies are prefetched"
    );

    let body = service.body(msg.id).await.unwrap();
    assert!(body.text.contains("Second line"));

    // Flags go to the server: a fresh cache sees them after syncing.
    service.set_unread(msg.id, false).await.unwrap();
    service.set_flagged(msg.id, true).await.unwrap();

    let fresh = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let again = fresh.add_account(config(), "secret".into()).await.unwrap();
    fresh.sync_account(again.id).await.unwrap();
    let inbox = fresh
        .folders(again.id)
        .unwrap()
        .into_iter()
        .find(|f| f.role == Some(FolderRole::Inbox))
        .unwrap();
    let seen = fresh
        .messages(inbox.id, 50)
        .unwrap()
        .into_iter()
        .find(|m| m.subject == subject)
        .unwrap();
    assert!(!seen.unread && seen.flagged);

    // Removing the star reaches the server too.
    service.set_flagged(msg.id, false).await.unwrap();
    fresh.sync_account(again.id).await.unwrap();
    let unstarred = fresh
        .messages(inbox.id, 50)
        .unwrap()
        .into_iter()
        .find(|m| m.subject == subject)
        .unwrap();
    assert!(!unstarred.flagged, "the star is removed on the server");

    // Archive creates the folder when missing and moves the message there.
    service
        .move_messages(&[msg.id], Destination::Archive)
        .await
        .unwrap();
    assert!(
        service
            .messages(inbox.id, 50)
            .unwrap()
            .iter()
            .all(|m| m.subject != subject)
    );
    service.sync_account(account.id).await.unwrap();
    let find = |role: FolderRole| {
        let folder = service
            .folders(account.id)
            .unwrap()
            .into_iter()
            .find(|f| f.role == Some(role));
        folder.and_then(|f| {
            service
                .messages(f.id, 50)
                .unwrap()
                .into_iter()
                .find(|m| m.subject == subject)
        })
    };
    let archived = find(FolderRole::Archive).expect("message is in Archive");

    // Delete moves to Trash when there is one, else removes for good.
    service.delete_messages(&[archived.id]).await.unwrap();
    service.sync_account(account.id).await.unwrap();
    assert!(find(FolderRole::Archive).is_none());
    if let Some(trashed) = find(FolderRole::Trash) {
        service.delete_messages(&[trashed.id]).await.unwrap();
        service.sync_account(account.id).await.unwrap();
        assert!(find(FolderRole::Trash).is_none());
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn idle_pushes_new_mail() {
    mailbox("idle");
    use mail_core::events::Event;

    let service = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let account = service
        .add_account(config(), "secret".into())
        .await
        .unwrap();
    service.sync_account(account.id).await.unwrap();
    let mut events = service.subscribe();
    service.watch(account.id);
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;

    let subject = format!("push {}", std::process::id());
    service
        .send(
            account.id,
            Outgoing {
                to: vec![Address {
                    name: None,
                    email: me(),
                }],
                subject: subject.clone(),
                text: "pushed".into(),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    let arrived = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            if let Ok(Event::NewMail(_, messages)) = events.recv().await
                && messages.iter().any(|m| m.subject == subject)
            {
                return;
            }
        }
    })
    .await;
    service.unwatch(account.id);
    assert!(arrived.is_ok(), "new mail was not pushed within 20 s");
}

#[tokio::test]
#[ignore = "needs a GreenMail server"]
async fn drafts_save_replace_and_delete() {
    mailbox("drafts");
    let service = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let account = service
        .add_account(config(), "secret".into())
        .await
        .unwrap();
    service.sync_account(account.id).await.unwrap();
    let Some(drafts) = service
        .folders(account.id)
        .unwrap()
        .into_iter()
        .find(|f| f.role == Some(FolderRole::Drafts))
    else {
        eprintln!("server has no Drafts folder; skipping");
        return;
    };
    let id = format!("draft-{}@localhost", std::process::id());
    let mut out = Outgoing {
        subject: "First".into(),
        text: "one".into(),
        ..Default::default()
    };
    service.save_draft(account.id, &out, &id).await.unwrap();
    out.subject = "Second".into();
    service.save_draft(account.id, &out, &id).await.unwrap();
    let saved: Vec<_> = service
        .messages(drafts.id, 50)
        .unwrap()
        .into_iter()
        .filter(|m| m.message_id.as_deref() == Some(id.as_str()))
        .collect();
    assert_eq!(saved.len(), 1, "saving again replaces the draft");
    assert_eq!(saved[0].subject, "Second");
    service.delete_draft(account.id, &id).await.unwrap();
    assert!(
        service
            .messages(drafts.id, 50)
            .unwrap()
            .iter()
            .all(|m| m.message_id.as_deref() != Some(id.as_str()))
    );
}

/// A unique subject for this run, so parallel tests and earlier runs on the
/// same server do not confuse each other.
fn unique(label: &str) -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    format!(
        "{label} {} {}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}

fn to_me(subject: &str) -> Outgoing {
    Outgoing {
        to: vec![Address {
            name: None,
            email: me(),
        }],
        subject: subject.to_owned(),
        text: format!("Body of {subject}"),
        ..Default::default()
    }
}

/// The account's inbox message with `subject`, after syncing. The list
/// shows one row per conversation, so replies are looked for inside them.
async fn find_in_inbox(
    service: &MailService,
    account: AccountId,
    subject: &str,
) -> Option<MessageSummary> {
    service.sync_account(account).await.expect("sync");
    let inbox = service
        .folders(account)
        .unwrap()
        .into_iter()
        .find(|f| f.role == Some(FolderRole::Inbox))?;
    let rows = service.messages(inbox.id, 2000).unwrap();
    if let Some(m) = rows.iter().find(|m| m.subject == subject) {
        return Some(m.clone());
    }
    rows.iter().find_map(|row| {
        service
            .conversation(row.id)
            .unwrap()
            .into_iter()
            .find(|m| m.subject == subject && m.folder_id == inbox.id)
    })
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn outbox_sends_scheduled_mail() {
    mailbox("outbox");
    use mail_core::events::Event;
    let service = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let account = service
        .add_account(config(), "secret".into())
        .await
        .unwrap();
    let mut events = service.subscribe();
    let subject = unique("scheduled");
    // Due a moment ago: the outbox sends it as soon as it runs.
    service
        .queue_message(
            account.id,
            &to_me(&subject),
            chrono::Utc::now() - chrono::Duration::seconds(1),
        )
        .unwrap();
    service.run_outbox();
    let sent = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            if let Ok(Event::OutboxSent(_, s)) = events.recv().await
                && s == subject
            {
                return;
            }
        }
    })
    .await;
    assert!(sent.is_ok(), "the outbox did not send the message");
    assert!(
        service
            .outbox()
            .unwrap()
            .iter()
            .all(|q| q.message.subject != subject)
    );
    assert!(
        find_in_inbox(&service, account.id, &subject)
            .await
            .is_some(),
        "the scheduled message arrived"
    );
}

#[tokio::test]
#[ignore = "needs a GreenMail server"]
async fn sending_without_a_server_keeps_the_message() {
    mailbox("offline");
    let service = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let account = service
        .add_account(config(), "secret".into())
        .await
        .unwrap();
    // Point SMTP at a port nobody listens on: "no network".
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut offline = config();
    offline.smtp.port = closed.local_addr().unwrap().port();
    drop(closed);
    service
        .update_account(account.id, offline, None, account.color)
        .await
        .unwrap();
    let subject = unique("offline");
    let queued = service
        .send_or_queue(account.id, to_me(&subject))
        .await
        .unwrap();
    assert!(queued, "kept in the outbox instead of failing");
    let waiting = service.outbox().unwrap();
    let item = waiting
        .iter()
        .find(|q| q.message.subject == subject)
        .expect("in the outbox");
    assert_eq!(item.attempts, 1);
    assert!(item.last_error.is_some());
}

#[tokio::test]
#[ignore = "needs a GreenMail server"]
async fn server_search_accepts_every_operator() {
    mailbox("search");
    let service = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let account = service
        .add_account(config(), "secret".into())
        .await
        .unwrap();
    let subject = unique("searchable");
    service.send(account.id, to_me(&subject)).await.unwrap();
    assert!(
        find_in_inbox(&service, account.id, &subject)
            .await
            .is_some()
    );
    let word = subject.split(' ').next_back().unwrap().to_owned();
    let today = chrono::Local::now().date_naive();
    let tomorrow = today.succ_opt().unwrap();
    // Each becomes IMAP SEARCH criteria the server must accept.
    for query in [
        format!("subject:searchable {word}"),
        format!("from:{} {word}", me()),
        format!("to:{} is:unread {word}", me()),
        format!("{word} after:{today} before:{tomorrow}"),
        format!("\"Body of searchable\" -nothinglikethis {word}"),
        format!("in:inbox is:starred {word}"),
    ] {
        service
            .server_search(&query)
            .await
            .unwrap_or_else(|e| panic!("server refused `{query}`: {e}"));
    }
    let hits = service
        .search(&format!("subject:searchable {word}"), 10)
        .unwrap();
    assert!(hits.iter().any(|m| m.subject == subject));
}

#[tokio::test]
#[ignore = "needs a GreenMail server"]
async fn invitation_answer_reaches_the_organizer() {
    mailbox("invite");
    use mail_core::calendar::{Method, PartStat};
    let service = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let account = service
        .add_account(config(), "secret".into())
        .await
        .unwrap();
    let title = unique("Planning");
    let uid = format!("{}@test", title.replace(' ', "-"));
    let ics = format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\nBEGIN:VEVENT\r\nUID:{uid}\r\n\
         DTSTART:20270105T100000Z\r\nDTEND:20270105T110000Z\r\nSUMMARY:{title}\r\n\
         ORGANIZER;CN=Me:mailto:{me}\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:{me}\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n",
        me = me()
    );
    let mut invite = to_me(&title);
    invite.calendar = Some(ics);
    service.send(account.id, invite).await.unwrap();

    let message = find_in_inbox(&service, account.id, &title)
        .await
        .expect("invitation arrived");
    let body = service.body(message.id).await.unwrap();
    let parsed = body.invite.expect("invitation parsed");
    assert_eq!(parsed.method, Method::Request);
    assert_eq!(parsed.uid, uid);

    service
        .respond_to_invite(
            message.id,
            PartStat::Accepted,
            format!("Accepted: {title}"),
            "Me has accepted.".into(),
        )
        .await
        .unwrap();
    let answer = find_in_inbox(&service, account.id, &format!("Accepted: {title}"))
        .await
        .expect("the answer reached the organizer");
    let reply = service
        .body(answer.id)
        .await
        .unwrap()
        .invite
        .expect("the answer carries the iCalendar reply");
    assert_eq!(reply.method, Method::Reply);
    assert_eq!(reply.uid, uid);
    assert_eq!(reply.attendees[0].status, PartStat::Accepted);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn older_mail_is_downloaded_when_asked() {
    mailbox("older");
    // More than the newest-300 window a first sync fetches.
    let sender = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let me = sender.add_account(config(), "secret".into()).await.unwrap();
    for i in 0..310 {
        sender
            .send(me.id, to_me(&unique(&format!("bulk {i}"))))
            .await
            .unwrap();
    }

    let service = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let account = service
        .add_account(config(), "secret".into())
        .await
        .unwrap();
    let cached = |service: &MailService| {
        let inbox = service
            .folders(account.id)
            .unwrap()
            .into_iter()
            .find(|f| f.role == Some(FolderRole::Inbox))
            .unwrap();
        service.messages(inbox.id, 100_000).unwrap().len()
    };
    service.sync_account(account.id).await.unwrap();
    let window = cached(&service);
    assert!(
        window <= 300,
        "a first sync fetches the newest only, got {window}"
    );
    service.set_full_history(true);
    service.sync_account(account.id).await.unwrap();
    let all = cached(&service);
    assert!(all >= 310, "older mail was downloaded: {window} -> {all}");
}

// Edge cases: non-English text, attachments, changes made by another
// email app, sending once back online, reply threading.

fn uniq(l: &str) -> String {
    use std::sync::atomic::{AtomicU32, Ordering};
    static N: AtomicU32 = AtomicU32::new(0);
    format!(
        "{l} {} {}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    )
}
async fn new_service() -> (MailService, AccountId) {
    let s = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let a = s.add_account(config(), "secret".into()).await.unwrap();
    (s, a.id)
}
fn to_me_named(subject: &str, text: &str) -> Outgoing {
    Outgoing {
        to: vec![Address {
            name: Some("Ünïcødé Ñame 🦀".into()),
            email: me(),
        }],
        subject: subject.into(),
        text: text.into(),
        ..Default::default()
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn unicode_round_trip_and_search() {
    mailbox("unicode");
    let (s, a) = new_service().await;
    let subject = uniq("Grüße 🚀 日本語 crème brûlée");
    s.send(
        a,
        to_me_named(&subject, "Zeile eins — naïve café 🙂\nलाइन दो"),
    )
    .await
    .unwrap();
    let m = find_in_inbox(&s, a, &subject)
        .await
        .expect("unicode subject arrives intact");
    assert_eq!(
        m.to[0].name.as_deref(),
        Some("Ünïcødé Ñame 🦀"),
        "display name intact: {:?}",
        m.to
    );
    let body = s.body(m.id).await.unwrap();
    assert!(
        body.text.contains("naïve café 🙂") && body.text.contains("लाइन दो"),
        "body: {:?}",
        body.text
    );
    s.server_search("brûlée")
        .await
        .expect("non-ASCII server search accepted");
    assert!(
        s.search("brûlée", 50)
            .unwrap()
            .iter()
            .any(|x| x.subject == subject),
        "local search finds accents"
    );
    assert!(
        s.search("日本語", 50)
            .unwrap()
            .iter()
            .any(|x| x.subject == subject),
        "local search finds CJK"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn attachments_round_trip() {
    mailbox("attach");
    let (s, a) = new_service().await;
    let subject = uniq("with files");
    let binary: Vec<u8> = (0..=255u8).cycle().take(300_000).collect();
    let mut out = to_me_named(&subject, "see attached");
    out.attachments = vec![
        OutgoingAttachment {
            name: "my report é.pdf".into(),
            mime_type: "application/pdf".into(),
            data: Arc::new(binary.clone()),
        },
        OutgoingAttachment {
            name: "notes.txt".into(),
            mime_type: "text/plain".into(),
            data: Arc::new(b"plain\r\ntext\n".to_vec()),
        },
    ];
    s.send(a, out).await.unwrap();
    let m = find_in_inbox(&s, a, &subject).await.expect("arrives");
    let body = s.body(m.id).await.unwrap();
    let names: Vec<&str> = body.attachments.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(names, ["my report é.pdf", "notes.txt"], "attachment names");
    let (name, mime, bytes) = s.attachment(m.id, 0).unwrap();
    assert_eq!(
        (name.as_str(), mime.as_str()),
        ("my report é.pdf", "application/pdf")
    );
    assert_eq!(bytes, binary, "binary attachment intact");
    let (_, _, text) = s.attachment(m.id, 1).unwrap();
    assert!(
        String::from_utf8_lossy(&text).contains("plain"),
        "text attachment"
    );
    assert!(m.has_attachments, "list marks it as having attachments");
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn changes_by_another_client_are_picked_up() {
    mailbox("others");
    let (s, a) = new_service().await;
    let subject = uniq("other client");
    s.send(a, to_me_named(&subject, "x")).await.unwrap();
    let mine = find_in_inbox(&s, a, &subject).await.expect("arrives");
    assert!(mine.unread);
    // Another app marks it read and starred.
    let (other, b) = new_service().await;
    let theirs = find_in_inbox(&other, b, &subject).await.unwrap();
    other.set_unread(theirs.id, false).await.unwrap();
    other.set_flagged(theirs.id, true).await.unwrap();
    let again = find_in_inbox(&s, a, &subject).await.unwrap();
    assert!(
        !again.unread && again.flagged,
        "flags from another client: unread={} flagged={}",
        again.unread,
        again.flagged
    );
    // Another app deletes it.
    other.delete_messages(&[theirs.id]).await.unwrap();
    assert!(
        find_in_inbox(&s, a, &subject).await.is_none(),
        "deleted elsewhere: gone here too"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn outbox_message_goes_out_once_the_server_is_back() {
    mailbox("online");
    use mail_core::events::Event;
    let (s, a) = new_service().await;
    let account = s
        .accounts()
        .unwrap()
        .into_iter()
        .find(|x| x.id == a)
        .unwrap();
    let closed = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let mut off = config();
    off.smtp.port = closed.local_addr().unwrap().port();
    drop(closed);
    s.update_account(a, off, None, account.color).await.unwrap();
    let subject = uniq("queued while offline");
    assert!(
        s.send_or_queue(a, to_me_named(&subject, "later"))
            .await
            .unwrap()
    );
    // The server is reachable again.
    s.update_account(a, config(), None, account.color)
        .await
        .unwrap();
    let mut events = s.subscribe();
    s.run_outbox();
    let id = s
        .outbox()
        .unwrap()
        .iter()
        .find(|q| q.message.subject == subject)
        .unwrap()
        .id;
    s.send_queued_now(id).unwrap();
    let sent = tokio::time::timeout(std::time::Duration::from_secs(20), async {
        loop {
            if let Ok(Event::OutboxSent(_, x)) = events.recv().await
                && x == subject
            {
                return;
            }
        }
    })
    .await;
    assert!(sent.is_ok(), "sent once back online");
    assert!(find_in_inbox(&s, a, &subject).await.is_some(), "arrived");
    assert!(
        s.outbox()
            .unwrap()
            .iter()
            .all(|q| q.message.subject != subject),
        "outbox emptied"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn replies_join_the_conversation_and_bulk_read() {
    mailbox("replies");
    let (s, a) = new_service().await;
    let subject = uniq("thread");
    s.send(a, to_me_named(&subject, "first")).await.unwrap();
    let first = find_in_inbox(&s, a, &subject).await.expect("first");
    let mid = first.message_id.clone().expect("message id");
    let mut reply = to_me_named(&format!("Re: {subject}"), "second");
    reply.in_reply_to = Some(mid.clone());
    reply.references = vec![mid];
    s.send(a, reply).await.unwrap();
    let second = find_in_inbox(&s, a, &format!("Re: {subject}"))
        .await
        .expect("reply");
    let conv = s.conversation(second.id).unwrap();
    assert!(
        conv.iter().any(|m| m.id == first.id) && conv.iter().any(|m| m.id == second.id),
        "both in one conversation: {:?}",
        conv.iter().map(|m| &m.subject).collect::<Vec<_>>()
    );
    s.set_unread_many(&[first.id, second.id], false)
        .await
        .unwrap();
    let (fresh, b) = new_service().await;
    let latest = find_in_inbox(&fresh, b, &format!("Re: {subject}"))
        .await
        .unwrap();
    let thread = fresh.conversation(latest.id).unwrap();
    assert_eq!(thread.len(), 2);
    assert!(
        thread.iter().all(|m| !m.unread),
        "bulk read reached the server"
    );
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn folders_can_be_deleted_but_not_system_ones() {
    mailbox("folders");
    let cfg = config();
    let credential = mail_core::imap::Credential::Password("secret".into());
    let mut session = mail_core::imap::connect(&cfg.imap, &cfg.username, &credential)
        .await
        .unwrap();
    mail_core::imap::create_folder(&mut session, "Receipts")
        .await
        .unwrap();
    let _ = session.logout().await;

    let (s, a) = new_service().await;
    s.sync_account(a).await.unwrap();
    let folders = s.folders(a).unwrap();
    let receipts = folders
        .iter()
        .find(|f| f.path == "Receipts")
        .expect("the new folder is listed");
    let inbox = folders
        .iter()
        .find(|f| f.role == Some(FolderRole::Inbox))
        .unwrap();

    assert!(
        s.delete_folder(inbox.id).await.is_err(),
        "the inbox cannot be deleted"
    );
    s.delete_folder(receipts.id).await.unwrap();
    assert!(
        !s.folders(a).unwrap().iter().any(|f| f.path == "Receipts"),
        "the folder is gone locally"
    );
    s.sync_account(a).await.unwrap();
    assert!(
        !s.folders(a).unwrap().iter().any(|f| f.path == "Receipts"),
        "and on the server"
    );
}
