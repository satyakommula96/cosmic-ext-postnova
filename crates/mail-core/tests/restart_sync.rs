// SPDX-License-Identifier: GPL-3.0-only

//! Retry (or the network coming back) must not wait behind a sync that is
//! stuck on a server that never answers: `restart_syncs` stops it at once.

use std::sync::Arc;
use std::time::Duration;

use mail_core::MailService;
use mail_core::config::{AccountConfig, Security, ServerConfig};
use mail_core::db::Db;
use mail_core::secrets::{MemoryStore, SecretStore};

#[tokio::test(flavor = "multi_thread")]
async fn a_restart_stops_a_stuck_sync() {
    // Takes connections and never says a word, like a dead link.
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = silent.local_addr().unwrap().port();
    tokio::spawn(async move {
        let mut open = Vec::new();
        while let Ok((socket, _)) = silent.accept().await {
            open.push(socket);
        }
    });
    let server = ServerConfig {
        host: "127.0.0.1".into(),
        port,
        security: Security::None,
    };
    let config = AccountConfig {
        auth: Default::default(),
        signature: String::new(),
        label: String::new(),
        name: "Me".into(),
        email: "me@localhost".into(),
        username: "me".into(),
        imap: server.clone(),
        smtp: server,
    };
    let db = Db::in_memory().unwrap();
    let account = db.insert_account(&config).unwrap();
    let secrets = Arc::new(MemoryStore::default());
    secrets.set(account.id, "secret").unwrap();
    let service = MailService::with_db(db, secrets);
    let mut events = service.subscribe();

    let sync = tokio::spawn({
        let service = service.clone();
        async move { service.sync_account(account.id).await }
    });
    // Let it reach the silent server.
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!sync.is_finished(), "the sync should be waiting");
    service.restart_syncs();
    let stopped = tokio::time::timeout(Duration::from_secs(2), sync).await;
    assert!(stopped.is_ok(), "the sync kept waiting after a restart");
    // It says it stopped (so the app stops showing it as under way), and
    // nothing about how it went.
    let mut seen = Vec::new();
    while let Ok(event) = events.try_recv() {
        seen.push(event);
    }
    assert_eq!(
        seen,
        vec![
            mail_core::events::Event::SyncStarted(account.id),
            mail_core::events::Event::SyncStopped(account.id),
        ]
    );
}
