// SPDX-License-Identifier: GPL-3.0-only

//! The document's loader: `data:` URLs always, remote images only when allowed.

use super::*;

/// The document's only way to the outside world.
pub(crate) struct Loader {
    pub(crate) allow_remote: bool,
    pub(crate) runtime: tokio::runtime::Handle,
    pub(crate) in_flight: Arc<AtomicUsize>,
    pub(crate) started: AtomicUsize,
    pub(crate) blocked: AtomicUsize,
}

impl NetProvider for Loader {
    fn fetch(&self, _doc_id: usize, request: Request, handler: Box<dyn NetHandler>) {
        let url = request.url.clone();
        match url.scheme() {
            "data" => match data_url::DataUrl::process(url.as_str())
                .ok()
                .and_then(|d| d.decode_to_vec().ok())
            {
                Some((bytes, _)) => handler.bytes(url.to_string(), Bytes::from(bytes)),
                None => handler.error(url.to_string(), "bad data URL".into()),
            },
            "http" | "https"
                if self.allow_remote
                    && self.started.fetch_add(1, Ordering::SeqCst) < MAX_REMOTE =>
            {
                let Some(client) = mail_core::http::client() else {
                    handler.error(url.to_string(), "no HTTPS client".into());
                    return;
                };
                self.in_flight.fetch_add(1, Ordering::SeqCst);
                let in_flight = self.in_flight.clone();
                self.runtime.spawn(async move {
                    match fetch_limited(&client, url.as_str()).await {
                        Ok(bytes) => handler.bytes(url.to_string(), bytes),
                        Err(e) => handler.error(url.to_string(), e),
                    }
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                });
            }
            _ => {
                self.blocked.fetch_add(1, Ordering::SeqCst);
                handler.error(url.to_string(), "blocked".into());
            }
        }
    }
}

pub(crate) async fn fetch_limited(client: &reqwest::Client, url: &str) -> Result<Bytes, String> {
    let mut response = client.get(url).send().await.map_err(|e| e.to_string())?;
    if !response.status().is_success() {
        return Err(response.status().to_string());
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|e| e.to_string())? {
        body.extend_from_slice(&chunk);
        if body.len() > MAX_REMOTE_BYTES {
            return Err("too large".into());
        }
    }
    Ok(Bytes::from(body))
}
