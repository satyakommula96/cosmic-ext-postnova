// SPDX-License-Identifier: GPL-3.0-only

//! End-to-end test against a real IMAP/SMTP server. Opt-in:
//!
//! ```sh
//! docker run -d --rm --name cm-greenmail -p 3025:3025 -p 3143:3143 \
//!   -e GREENMAIL_OPTS='-Dgreenmail.setup.test.all -Dgreenmail.hostname=0.0.0.0 -Dgreenmail.users=me:secret@localhost' \
//!   greenmail/standalone:2.1.2
//! cargo test -p mail-core --test greenmail -- --ignored
//! ```

use std::sync::Arc;

use mail_core::MailService;
use mail_core::config::{AccountConfig, Security, ServerConfig};
use mail_core::db::Db;
use mail_core::models::{Address, FolderRole, Outgoing};
use mail_core::secrets::MemoryStore;
use mail_core::service::Destination;

fn config() -> AccountConfig {
    let host = std::env::var("GREENMAIL_HOST").unwrap_or_else(|_| "127.0.0.1".into());
    AccountConfig {
        auth: Default::default(),
        signature: String::new(),
        label: String::new(),
        name: "Me".into(),
        email: "me@localhost".into(),
        username: "me".into(),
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
                    email: "me@localhost".into(),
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
                    email: "me@localhost".into(),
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
            email: "me@localhost".into(),
        }],
        subject: subject.to_owned(),
        text: format!("Body of {subject}"),
        ..Default::default()
    }
}

/// The account's inbox message with `subject`, after syncing.
async fn find_in_inbox(
    service: &MailService,
    account: mail_core::models::AccountId,
    subject: &str,
) -> Option<mail_core::models::MessageSummary> {
    service.sync_account(account).await.ok()?;
    let inbox = service
        .folders(account)
        .ok()?
        .into_iter()
        .find(|f| f.role == Some(FolderRole::Inbox))?;
    service
        .messages(inbox.id, 1000)
        .ok()?
        .into_iter()
        .find(|m| m.subject == subject)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs a GreenMail server"]
async fn outbox_sends_scheduled_mail() {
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
        format!("from:me@localhost {word}"),
        format!("to:me@localhost is:unread {word}"),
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
         ORGANIZER;CN=Me:mailto:me@localhost\r\n\
         ATTENDEE;PARTSTAT=NEEDS-ACTION:mailto:me@localhost\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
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
