// SPDX-License-Identifier: GPL-3.0-only

//! A server that goes silent (a connection left open but dead, as after a
//! network change during a long idle) must make syncs fail and recover, not
//! hang. Manual: it pauses the GreenMail container from the greenmail tests
//! (named cm-greenmail), so it is not run in CI:
//!
//! ```sh
//! cargo test -p mail-core --test dead_connection -- --ignored
//! ```

use mail_core::MailService;
use mail_core::config::{AccountConfig, Security, ServerConfig};
use mail_core::db::Db;
use mail_core::secrets::MemoryStore;
use std::sync::Arc;

fn config() -> AccountConfig {
    AccountConfig {
        auth: Default::default(),
        signature: String::new(),
        label: String::new(),
        name: "Me".into(),
        email: "me@localhost".into(),
        username: "me".into(),
        imap: ServerConfig {
            host: "127.0.0.1".into(),
            port: 3143,
            security: Security::None,
        },
        smtp: ServerConfig {
            host: "127.0.0.1".into(),
            port: 3025,
            security: Security::None,
        },
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "pauses the GreenMail container"]
async fn a_silent_server_does_not_hang_sync() {
    let service = MailService::with_db(Db::in_memory().unwrap(), Arc::new(MemoryStore::default()));
    let account = service
        .add_account(config(), "secret".into())
        .await
        .unwrap();
    service.sync_account(account.id).await.unwrap();
    assert!(
        std::process::Command::new("docker")
            .args(["pause", "cm-greenmail"])
            .status()
            .unwrap()
            .success()
    );
    let started = std::time::Instant::now();
    let stuck = tokio::time::timeout(
        std::time::Duration::from_secs(150),
        service.sync_account(account.id),
    )
    .await;
    let waited = started.elapsed().as_secs();
    std::process::Command::new("docker")
        .args(["unpause", "cm-greenmail"])
        .status()
        .unwrap();
    eprintln!(
        "RESULT waited={waited}s outcome={:?}",
        stuck
            .as_ref()
            .map(|r| r.as_ref().map_err(|e| e.to_string()))
    );
    assert!(stuck.is_ok(), "sync hung for 150 s");
    assert!(
        stuck.unwrap().is_err(),
        "a silent server makes the sync fail"
    );
    // Afterwards, syncing works again.
    service
        .sync_account(account.id)
        .await
        .expect("sync works after the server answers again");
    eprintln!("RESULT recovered");
}
