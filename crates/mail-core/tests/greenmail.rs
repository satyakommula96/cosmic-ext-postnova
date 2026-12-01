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
