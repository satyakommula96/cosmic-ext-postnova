// SPDX-License-Identifier: GPL-3.0-only

//! OAuth 2.0 sign-in for IMAP/SMTP (XOAUTH2): the browser-based
//! authorization-code flow with PKCE and a loopback redirect (RFC 8252),
//! token refresh, and token storage in the keyring.
//!
//! Google and Microsoft need a client ID registered for this app; it is read
//! from the environment at run time or build time (see `docs/oauth.md`).
//! Any other provider can be configured with its own endpoints.

use std::time::Duration;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, Utc};
use ring::rand::SecureRandom;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

use crate::error::{Error, Result};

/// How long to wait for the user to finish signing in.
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Tokens this close to expiry are refreshed before use.
const REFRESH_MARGIN: chrono::TimeDelta = chrono::TimeDelta::seconds(120);

/// Endpoints and client registration for one OAuth provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Provider {
    pub name: String,
    pub auth_url: String,
    pub token_url: String,
    pub scopes: Vec<String>,
    pub client_id: String,
    /// Installed-app "secrets" are not secret (Google requires one anyway).
    #[serde(default)]
    pub client_secret: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Builtin {
    Google,
    Microsoft,
}

impl Builtin {
    pub fn label(self) -> &'static str {
        match self {
            Builtin::Google => "Google",
            Builtin::Microsoft => "Microsoft",
        }
    }

    /// The provider, or why it cannot be used in this build.
    pub fn provider(self) -> std::result::Result<Provider, String> {
        // POSTNOVA_* names, at run time or build time; the COSMIC_MAIL_* names
        // from before the rename still work.
        let (id_var, values) = match self {
            Builtin::Google => (
                "POSTNOVA_GOOGLE_CLIENT_ID",
                [
                    (
                        std::env::var("POSTNOVA_GOOGLE_CLIENT_ID").ok(),
                        std::env::var("POSTNOVA_GOOGLE_CLIENT_SECRET").ok(),
                    ),
                    (
                        std::env::var("COSMIC_MAIL_GOOGLE_CLIENT_ID").ok(),
                        std::env::var("COSMIC_MAIL_GOOGLE_CLIENT_SECRET").ok(),
                    ),
                    (
                        option_env!("POSTNOVA_GOOGLE_CLIENT_ID").map(str::to_owned),
                        option_env!("POSTNOVA_GOOGLE_CLIENT_SECRET").map(str::to_owned),
                    ),
                    (
                        option_env!("COSMIC_MAIL_GOOGLE_CLIENT_ID").map(str::to_owned),
                        option_env!("COSMIC_MAIL_GOOGLE_CLIENT_SECRET").map(str::to_owned),
                    ),
                ],
            ),
            Builtin::Microsoft => (
                "POSTNOVA_MICROSOFT_CLIENT_ID",
                [
                    (
                        std::env::var("POSTNOVA_MICROSOFT_CLIENT_ID").ok(),
                        std::env::var("POSTNOVA_MICROSOFT_CLIENT_SECRET").ok(),
                    ),
                    (
                        std::env::var("COSMIC_MAIL_MICROSOFT_CLIENT_ID").ok(),
                        std::env::var("COSMIC_MAIL_MICROSOFT_CLIENT_SECRET").ok(),
                    ),
                    (
                        option_env!("POSTNOVA_MICROSOFT_CLIENT_ID").map(str::to_owned),
                        option_env!("POSTNOVA_MICROSOFT_CLIENT_SECRET").map(str::to_owned),
                    ),
                    (
                        option_env!("COSMIC_MAIL_MICROSOFT_CLIENT_ID").map(str::to_owned),
                        option_env!("COSMIC_MAIL_MICROSOFT_CLIENT_SECRET").map(str::to_owned),
                    ),
                ],
            ),
        };
        // The first place with a client ID gives both the ID and its secret.
        let (client_id, client_secret) = values
            .into_iter()
            .find_map(|(id, secret)| {
                id.filter(|s| !s.trim().is_empty())
                    .map(|id| (id, secret.filter(|s| !s.is_empty())))
            })
            .ok_or_else(|| {
                format!(
                    "{} sign-in is not set up in this build ({id_var} is missing).",
                    self.label()
                )
            })?;
        Ok(match self {
            Builtin::Google => Provider {
                name: "Google".into(),
                auth_url: "https://accounts.google.com/o/oauth2/v2/auth".into(),
                token_url: "https://oauth2.googleapis.com/token".into(),
                scopes: vec!["https://mail.google.com/".into()],
                client_id,
                client_secret,
            },
            Builtin::Microsoft => Provider {
                name: "Microsoft".into(),
                auth_url: "https://login.microsoftonline.com/common/oauth2/v2.0/authorize".into(),
                token_url: "https://login.microsoftonline.com/common/oauth2/v2.0/token".into(),
                scopes: vec![
                    "https://outlook.office.com/IMAP.AccessAsUser.All".into(),
                    "https://outlook.office.com/SMTP.Send".into(),
                    "offline_access".into(),
                ],
                client_id,
                client_secret,
            },
        })
    }

    /// The built-in provider for a mail server, if any.
    pub fn for_imap_host(host: &str) -> Option<Self> {
        let host = host.to_ascii_lowercase();
        if host == "imap.gmail.com" {
            Some(Builtin::Google)
        } else if host == "outlook.office365.com" || host.ends_with(".outlook.com") {
            Some(Builtin::Microsoft)
        } else {
            None
        }
    }
}

/// Tokens as stored in the keyring.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    pub refresh_token: Option<String>,
    pub expires_at: Option<DateTime<Utc>>,
}

impl Tokens {
    pub fn needs_refresh(&self) -> bool {
        self.expires_at
            .is_some_and(|at| at - Utc::now() < REFRESH_MARGIN)
    }

    pub fn to_secret(&self) -> String {
        serde_json::to_string(self).expect("tokens serialize")
    }

    pub fn from_secret(s: &str) -> Result<Self> {
        serde_json::from_str(s)
            .map_err(|e| Error::Secret(format!("stored sign-in is unreadable: {e}")))
    }
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: Option<i64>,
}

#[derive(Deserialize)]
struct TokenError {
    error: String,
    error_description: Option<String>,
}

/// Runs the browser sign-in: opens the provider's page and waits for the
/// redirect back to a one-shot local listener. `open_browser` receives the
/// URL to show.
pub async fn sign_in(
    provider: &Provider,
    login_hint: &str,
    open_browser: impl FnOnce(&str),
) -> Result<Tokens> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let redirect_uri = format!("http://127.0.0.1:{}/", listener.local_addr()?.port());
    let verifier = random_token(48)?;
    let challenge = URL_SAFE_NO_PAD.encode(ring::digest::digest(
        &ring::digest::SHA256,
        verifier.as_bytes(),
    ));
    let state = random_token(24)?;

    let mut url = url::Url::parse(&provider.auth_url).map_err(|e| Error::Auth(e.to_string()))?;
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("client_id", &provider.client_id)
        .append_pair("redirect_uri", &redirect_uri)
        .append_pair("scope", &provider.scopes.join(" "))
        .append_pair("state", &state)
        .append_pair("code_challenge", &challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("access_type", "offline")
        .append_pair("prompt", "consent")
        .append_pair("login_hint", login_hint);
    tracing::info!(provider = provider.name, "opening browser for sign-in");
    open_browser(url.as_str());

    let code = tokio::time::timeout(SIGN_IN_TIMEOUT, wait_for_code(&listener, &state))
        .await
        .map_err(|_| Error::Auth("sign-in was not finished in time".into()))??;

    let mut form = vec![
        ("grant_type", "authorization_code".to_owned()),
        ("code", code),
        ("redirect_uri", redirect_uri),
        ("client_id", provider.client_id.clone()),
        ("code_verifier", verifier),
    ];
    if let Some(secret) = &provider.client_secret {
        form.push(("client_secret", secret.clone()));
    }
    let tokens = token_request(provider, &form, None).await?;
    tracing::info!(
        provider = provider.name,
        has_refresh = tokens.refresh_token.is_some(),
        "signed in"
    );
    Ok(tokens)
}

/// Gets a new access token with the refresh token.
pub async fn refresh(provider: &Provider, tokens: &Tokens) -> Result<Tokens> {
    let refresh_token = tokens
        .refresh_token
        .clone()
        .ok_or_else(|| Error::Auth("sign-in expired; please sign in again".into()))?;
    let mut form = vec![
        ("grant_type", "refresh_token".to_owned()),
        ("refresh_token", refresh_token.clone()),
        ("client_id", provider.client_id.clone()),
    ];
    if let Some(secret) = &provider.client_secret {
        form.push(("client_secret", secret.clone()));
    }
    let fresh = token_request(provider, &form, Some(refresh_token)).await?;
    tracing::debug!(provider = provider.name, "access token refreshed");
    Ok(fresh)
}

/// No answer from the provider: the network, not the sign-in, so a sync
/// that needed a fresh token counts as offline and is tried again.
fn unreachable(provider: &Provider, e: &reqwest::Error) -> Error {
    if e.is_timeout() {
        return Error::Timeout;
    }
    Error::Io(std::io::Error::other(format!(
        "could not reach {}: {e}",
        provider.name
    )))
}

async fn token_request(
    provider: &Provider,
    form: &[(&str, String)],
    keep_refresh: Option<String>,
) -> Result<Tokens> {
    let http = crate::http::client().ok_or_else(|| Error::Tls("could not set up HTTPS".into()))?;
    let body = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(form)
        .finish();
    let response = http
        .post(&provider.token_url)
        .header("Content-Type", "application/x-www-form-urlencoded")
        .body(body)
        .send()
        .await
        .map_err(|e| unreachable(provider, &e))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| unreachable(provider, &e))?;
    if !status.is_success() {
        let detail = serde_json::from_str::<TokenError>(&body)
            .map(|e| e.error_description.unwrap_or(e.error))
            .unwrap_or_else(|_| status.to_string());
        return Err(Error::Auth(format!(
            "{} refused the sign-in: {detail}",
            provider.name
        )));
    }
    let parsed: TokenResponse = serde_json::from_str(&body)
        .map_err(|e| Error::Auth(format!("unexpected token response: {e}")))?;
    Ok(Tokens {
        access_token: parsed.access_token,
        // Providers may omit the refresh token on refresh; keep the old one.
        refresh_token: parsed.refresh_token.or(keep_refresh),
        expires_at: parsed
            .expires_in
            .map(|s| Utc::now() + chrono::TimeDelta::seconds(s)),
    })
}

/// Accepts connections until one carries the redirect with our `state`.
async fn wait_for_code(listener: &TcpListener, state: &str) -> Result<String> {
    loop {
        let (mut stream, _) = listener.accept().await?;
        let mut buf = vec![0u8; 8192];
        let n = stream.read(&mut buf).await?;
        let request = String::from_utf8_lossy(&buf[..n]);
        let target = request
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .unwrap_or("/");
        let params = parse_query(target);
        let get = |k: &str| {
            params
                .iter()
                .find(|(key, _)| key == k)
                .map(|(_, v)| v.clone())
        };

        if get("state").as_deref() != Some(state) {
            // Favicon requests and strays.
            let _ = stream
                .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\n\r\n")
                .await;
            continue;
        }
        let (title, result) = match (get("code"), get("error")) {
            (Some(code), _) => ("Signed in", Ok(code)),
            (None, error) => (
                "Sign-in failed",
                Err(Error::Auth(format!(
                    "sign-in was cancelled ({})",
                    error.unwrap_or_else(|| "no code".into())
                ))),
            ),
        };
        let page = format!(
            "<!doctype html><meta charset=utf-8><title>{title}</title>\
             <body style=\"font-family:sans-serif;text-align:center;margin-top:20vh\">\
             <h1>{title}</h1><p>You can close this tab and return to Postnova.</p></body>"
        );
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
            page.len()
        );
        let _ = stream.write_all(response.as_bytes()).await;
        return result;
    }
}

fn parse_query(target: &str) -> Vec<(String, String)> {
    let query = target.split_once('?').map(|(_, q)| q).unwrap_or("");
    url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect()
}

fn random_token(bytes: usize) -> Result<String> {
    let mut buf = vec![0u8; bytes];
    ring::rand::SystemRandom::new()
        .fill(&mut buf)
        .map_err(|_| Error::Auth("no secure random numbers available".into()))?;
    Ok(URL_SAFE_NO_PAD.encode(buf))
}

/// The SASL XOAUTH2 initial response.
pub fn xoauth2(user: &str, access_token: &str) -> String {
    format!("user={user}\x01auth=Bearer {access_token}\x01\x01")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn an_unreachable_provider_counts_as_offline() {
        // A port nothing listens on: the connection is refused at once.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let provider = Provider {
            name: "Test".into(),
            auth_url: String::new(),
            token_url: format!("http://127.0.0.1:{port}/token"),
            scopes: Vec::new(),
            client_id: "id".into(),
            client_secret: None,
        };
        let tokens = Tokens {
            access_token: "old".into(),
            refresh_token: Some("refresh".into()),
            expires_at: None,
        };
        let error = refresh(&provider, &tokens).await.unwrap_err();
        assert!(error.is_network(), "{error:?}");
    }

    #[test]
    fn xoauth2_format() {
        assert_eq!(
            xoauth2("a@b.c", "tok"),
            "user=a@b.c\u{1}auth=Bearer tok\u{1}\u{1}"
        );
    }

    #[test]
    fn tokens_round_trip_and_expiry() {
        let t = Tokens {
            access_token: "a".into(),
            refresh_token: Some("r".into()),
            expires_at: Some(Utc::now() + chrono::TimeDelta::seconds(60)),
        };
        assert_eq!(Tokens::from_secret(&t.to_secret()).unwrap(), t);
        assert!(t.needs_refresh());
        let later = Tokens {
            expires_at: Some(Utc::now() + chrono::TimeDelta::hours(1)),
            ..t
        };
        assert!(!later.needs_refresh());
    }

    #[test]
    fn builtin_for_hosts() {
        assert_eq!(
            Builtin::for_imap_host("imap.gmail.com"),
            Some(Builtin::Google)
        );
        assert_eq!(
            Builtin::for_imap_host("outlook.office365.com"),
            Some(Builtin::Microsoft)
        );
        assert_eq!(Builtin::for_imap_host("imap.example.org"), None);
    }

    #[test]
    fn query_parsing() {
        let q = parse_query("/?state=abc&code=4%2F0Ab&scope=x+y");
        assert_eq!(q[1], ("code".into(), "4/0Ab".into()));
        assert_eq!(q[2], ("scope".into(), "x y".into()));
    }

    /// The loopback listener hands back the code only with the right state.
    #[tokio::test]
    async fn loopback_redirect() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = tokio::spawn(async move {
            for target in [
                "/favicon.ico",
                "/?state=wrong&code=bad",
                "/?state=good&code=the-code",
            ] {
                let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port))
                    .await
                    .unwrap();
                s.write_all(format!("GET {target} HTTP/1.1\r\nHost: x\r\n\r\n").as_bytes())
                    .await
                    .unwrap();
                let mut out = String::new();
                let _ = s.read_to_string(&mut out).await;
            }
        });
        let code = wait_for_code(&listener, "good").await.unwrap();
        assert_eq!(code, "the-code");
        client.await.unwrap();
    }
}
