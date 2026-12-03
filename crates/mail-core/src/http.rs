// SPDX-License-Identifier: GPL-3.0-only

//! Shared HTTPS client (system trust store, ring crypto).

use std::time::Duration;

const TIMEOUT: Duration = Duration::from_secs(15);

pub fn client() -> Option<reqwest::Client> {
    let mut tls = (*crate::tls::config().ok()?).clone();
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .timeout(TIMEOUT)
        .user_agent("cosmic-ext-postnova")
        .build()
        .ok()
}
