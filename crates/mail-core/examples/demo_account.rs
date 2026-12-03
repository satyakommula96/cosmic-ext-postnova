// SPDX-License-Identifier: GPL-3.0-only

//! Adds the demo account (the GreenMail mailbox filled by
//! `packaging/screenshots/seed_demo.py`) to a separate profile, for
//! screenshots. Run it with that profile's environment:
//!
//! ```sh
//! export XDG_DATA_HOME=/tmp/postnova-demo/data XDG_CONFIG_HOME=/tmp/postnova-demo/config \
//!        XDG_CACHE_HOME=/tmp/postnova-demo/cache XDG_STATE_HOME=/tmp/postnova-demo/state \
//!        POSTNOVA_KEYRING_SERVICE=io.github.satyakommula96.Postnova.Demo
//! cargo run -p mail-core --example demo_account
//! ```
//!
//! `POSTNOVA_KEYRING_SERVICE` is required: passwords are keyed by account
//! number, so the demo's account 1 would otherwise replace the real one's.

use mail_core::MailService;
use mail_core::config::{AccountConfig, Security, ServerConfig};

fn main() {
    if std::env::var_os("POSTNOVA_KEYRING_SERVICE").is_none()
        || std::env::var_os("XDG_DATA_HOME").is_none()
    {
        eprintln!("set XDG_DATA_HOME and POSTNOVA_KEYRING_SERVICE to a separate profile first");
        std::process::exit(1);
    }
    let server = |port| ServerConfig {
        host: "127.0.0.1".into(),
        port,
        security: Security::None,
    };
    let config = AccountConfig {
        auth: Default::default(),
        signature: "Alex Morgan\nLumenworks".into(),
        label: "Work".into(),
        name: "Alex Morgan".into(),
        email: "alex@example.com".into(),
        username: "alex".into(),
        imap: server(3143),
        smtp: server(3025),
    };
    let runtime = tokio::runtime::Runtime::new().unwrap();
    runtime.block_on(async {
        let service = MailService::open_default().unwrap();
        if service.accounts().unwrap().is_empty() {
            let account = service.add_account(config, "demo".into()).await.unwrap();
            service.sync_account(account.id).await.unwrap();
        }
        println!(
            "demo profile ready: {} account(s)",
            service.accounts().unwrap().len()
        );
    });
}
