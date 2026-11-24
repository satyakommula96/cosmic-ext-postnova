// SPDX-License-Identifier: GPL-3.0-only

//! Finding server settings for an email address.
//!
//! Sources are tried in order and the first answer wins:
//! 1. built-in presets (no network);
//! 2. the provider's own autoconfig file (`autoconfig.<domain>`,
//!    `<domain>/.well-known/autoconfig/...`);
//! 3. Mozilla's ISP database, which is sent only the domain;
//! 4. the domain's MX records, mapped to a preset or the ISP database
//!    (Google Workspace, Microsoft 365 and other hosted mail);
//! 5. DNS SRV records (RFC 6186);
//! 6. probing common host names and ports;
//! 7. a plain guess of `imap.<domain>` / `smtp.<domain>`.

use std::time::Duration;

use hickory_resolver::TokioResolver;
use hickory_resolver::proto::rr::{RData, RecordType};
use quick_xml::Reader;
use quick_xml::events::Event as XmlEvent;
use tokio::net::TcpStream;

use crate::config::{self, AccountConfig, Security, ServerConfig};

const HTTP_TIMEOUT: Duration = Duration::from_secs(8);
const PROBE_TIMEOUT: Duration = Duration::from_secs(4);
const ISPDB: &str = "https://autoconfig.thunderbird.net/v1.1/";

/// Where the settings came from, so the UI can say how sure it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    Preset(&'static str),
    /// The provider's autoconfig file or the ISP database; holds its name.
    Provider(String),
    /// The domain's mail is hosted elsewhere; holds the host's domain.
    MailHost(String),
    Srv,
    Probe,
    Guess,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Discovered {
    pub config: AccountConfig,
    pub source: Source,
    /// The provider only offers OAuth sign-in, which passwords cannot use.
    pub oauth_only: bool,
}

/// Looks up settings for `email`. Never fails: the last resort is a guess.
pub async fn discover(name: &str, email: &str) -> Discovered {
    let started = std::time::Instant::now();
    let found = discover_inner(name, email).await;
    tracing::info!(
        imap = found.config.imap.host,
        smtp = found.config.smtp.host,
        source = ?found.source,
        oauth_only = found.oauth_only,
        ms = started.elapsed().as_millis() as u64,
        "server settings discovered"
    );
    found
}

async fn discover_inner(name: &str, email: &str) -> Discovered {
    let Some(domain) = domain_of(email) else {
        return guess(name, email);
    };
    let found = |config, source| Discovered {
        config,
        source,
        oauth_only: false,
    };

    if let Some(preset) = config::preset_for_email(email) {
        return found(preset.config(name, email), Source::Preset(preset.label));
    }

    let http = http_client();
    if let Some(http) = &http {
        let local = [
            format!(
                "https://autoconfig.{domain}/mail/config-v1.1.xml?emailaddress={}",
                urlencode(email)
            ),
            format!("https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml"),
        ];
        for url in &local {
            if let Some(d) = fetch_xml(http, url, name, email).await {
                return d;
            }
        }
        if let Some(d) = fetch_xml(http, &format!("{ISPDB}{domain}"), name, email).await {
            return d;
        }
    }

    let resolver = TokioResolver::builder_tokio()
        .ok()
        .and_then(|b| b.build().ok());
    if let Some(resolver) = &resolver {
        if let Some(host_domain) = mx_domain(resolver, &domain).await
            && host_domain != domain
        {
            if let Some(preset) = config::preset_for_mail_host(&host_domain) {
                let mut d = found(preset.config(name, email), Source::MailHost(host_domain));
                d.oauth_only = preset.oauth_only;
                return d;
            }
            if let Some(http) = &http
                && let Some(mut d) =
                    fetch_xml(http, &format!("{ISPDB}{host_domain}"), name, email).await
            {
                d.source = Source::MailHost(host_domain);
                return d;
            }
        }
        if let Some(config) = srv(resolver, name, email).await {
            return found(config, Source::Srv);
        }
    }

    if let Some(config) = probe(name, email, &domain).await {
        return found(config, Source::Probe);
    }
    guess(name, email)
}

fn guess(name: &str, email: &str) -> Discovered {
    Discovered {
        config: config::guess_config(name, email),
        source: Source::Guess,
        oauth_only: false,
    }
}

fn domain_of(email: &str) -> Option<String> {
    let domain = email
        .trim()
        .rsplit_once('@')?
        .1
        .trim()
        .trim_end_matches('.')
        .to_ascii_lowercase();
    (domain.contains('.') && !domain.contains(['/', ' ', '?', '#'])).then_some(domain)
}

fn urlencode(s: &str) -> String {
    s.bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

// ---- autoconfig XML ------------------------------------------------------

fn http_client() -> Option<reqwest::Client> {
    let mut tls = (*crate::tls::config().ok()?).clone();
    tls.alpn_protocols = vec![b"h2".to_vec(), b"http/1.1".to_vec()];
    reqwest::Client::builder()
        .tls_backend_preconfigured(tls)
        .timeout(HTTP_TIMEOUT)
        .user_agent("cosmic-mail")
        .build()
        .ok()
}

async fn fetch_xml(
    http: &reqwest::Client,
    url: &str,
    name: &str,
    email: &str,
) -> Option<Discovered> {
    let response = match http.get(url).send().await {
        Ok(r) => r,
        Err(e) => {
            tracing::debug!(url = without_query(url), "autoconfig request failed: {e}");
            return None;
        }
    };
    if !response.status().is_success() {
        tracing::debug!(
            url = without_query(url),
            status = response.status().as_u16(),
            "no autoconfig"
        );
        return None;
    }
    let body = response.text().await.ok()?;
    let d = parse_autoconfig(&body, name, email);
    tracing::debug!(url = without_query(url), found = d.is_some(), "autoconfig");
    d
}

/// Strips the query so the email address does not end up in logs.
fn without_query(url: &str) -> &str {
    url.split('?').next().unwrap_or(url)
}

#[derive(Default, Debug)]
struct XmlServer {
    kind: String,
    hostname: String,
    port: String,
    socket: String,
    username: String,
    auth: Vec<String>,
}

/// Parses a Thunderbird `config-v1.1.xml` document.
pub fn parse_autoconfig(xml: &str, name: &str, email: &str) -> Option<Discovered> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(true);
    let mut provider = String::new();
    let mut incoming: Vec<XmlServer> = Vec::new();
    let mut outgoing: Vec<XmlServer> = Vec::new();
    let mut current: Option<(bool, XmlServer)> = None;
    let mut path: Vec<String> = Vec::new();

    loop {
        match reader.read_event().ok()? {
            XmlEvent::Start(e) => {
                let tag = e.local_name().as_ref().to_owned();
                if tag == "incomingServer" || tag == "outgoingServer" {
                    let kind = e
                        .attributes()
                        .flatten()
                        .find(|a| a.key.local_name().as_ref() == "type")
                        .map(|a| a.value.to_string())
                        .unwrap_or_default();
                    current = Some((
                        tag == "incomingServer",
                        XmlServer {
                            kind,
                            ..Default::default()
                        },
                    ));
                }
                path.push(tag);
            }
            XmlEvent::End(e) => {
                let tag = e.local_name();
                if (tag.as_ref() == "incomingServer" || tag.as_ref() == "outgoingServer")
                    && let Some((is_in, server)) = current.take()
                {
                    if is_in {
                        incoming.push(server)
                    } else {
                        outgoing.push(server)
                    }
                }
                path.pop();
            }
            XmlEvent::Text(t) => {
                let text = t.xml10_content().trim().to_owned();
                let tag = path.last().map(String::as_str).unwrap_or_default();
                match (&mut current, tag) {
                    (Some((_, s)), "hostname") => s.hostname = text,
                    (Some((_, s)), "port") => s.port = text,
                    (Some((_, s)), "socketType") => s.socket = text,
                    (Some((_, s)), "username") => s.username = text,
                    (Some((_, s)), "authentication") => s.auth.push(text),
                    (None, "displayName")
                        if provider.is_empty() && path.iter().any(|p| p == "emailProvider") =>
                    {
                        provider = text
                    }
                    _ => {}
                }
            }
            XmlEvent::Eof => break,
            _ => {}
        }
    }

    // Prefer implicit TLS, then STARTTLS; never pick plain text from a file.
    let rank = |s: &XmlServer| match s.socket.as_str() {
        "SSL" => 0,
        "STARTTLS" => 1,
        _ => 2,
    };
    let pick = |list: &[XmlServer], kind: &str| -> Option<(ServerConfig, String, bool)> {
        let s = list
            .iter()
            .filter(|s| s.kind == kind && !s.hostname.is_empty() && rank(s) < 2)
            .min_by_key(|s| rank(s))?;
        let security = if s.socket == "SSL" {
            Security::Tls
        } else {
            Security::StartTls
        };
        let oauth_only = !s.auth.is_empty() && s.auth.iter().all(|a| a == "OAuth2");
        let server = ServerConfig {
            host: fill(&s.hostname, email),
            port: s.port.parse().ok()?,
            security,
        };
        Some((server, fill(&s.username, email), oauth_only))
    };
    let (imap, username, imap_oauth) = pick(&incoming, "imap")?;
    let (smtp, _, smtp_oauth) = pick(&outgoing, "smtp")?;

    Some(Discovered {
        config: AccountConfig {
            name: name.into(),
            email: email.into(),
            username: if username.is_empty() {
                email.into()
            } else {
                username
            },
            imap,
            smtp,
        },
        source: Source::Provider(provider),
        oauth_only: imap_oauth || smtp_oauth,
    })
}

/// Expands `%EMAILADDRESS%`, `%EMAILLOCALPART%` and `%EMAILDOMAIN%`.
fn fill(template: &str, email: &str) -> String {
    let (local, domain) = email.rsplit_once('@').unwrap_or((email, ""));
    template
        .replace("%EMAILADDRESS%", email)
        .replace("%EMAILLOCALPART%", local)
        .replace("%EMAILDOMAIN%", domain)
}

// ---- DNS ------------------------------------------------------------------

/// The registrable domain of the preferred MX host, e.g. `google.com` for
/// `aspmx.l.google.com`.
async fn mx_domain(resolver: &TokioResolver, domain: &str) -> Option<String> {
    let lookup = match resolver.mx_lookup(format!("{domain}.")).await {
        Ok(l) => l,
        Err(e) => {
            tracing::debug!(domain, "MX lookup failed: {e}");
            return None;
        }
    };
    let host = lookup
        .answers()
        .iter()
        .filter_map(|r| match &r.data {
            RData::MX(mx) => Some((mx.preference, mx.exchange.to_ascii())),
            _ => None,
        })
        .min_by_key(|(pref, _)| *pref)?
        .1;
    tracing::debug!(domain, mx = host, "MX found");
    registrable_domain(&host)
}

fn registrable_domain(host: &str) -> Option<String> {
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    psl::domain_str(&host).map(str::to_owned)
}

async fn srv(resolver: &TokioResolver, name: &str, email: &str) -> Option<AccountConfig> {
    let domain = domain_of(email)?;
    let lookup = |service: &'static str, security: Security| {
        let query = format!("{service}.{domain}.");
        async move {
            let answer = resolver.lookup(query, RecordType::SRV).await.ok()?;
            answer
                .answers()
                .iter()
                .filter_map(|r| match &r.data {
                    // A target of "." means the service is not offered.
                    RData::SRV(s) if !s.target.is_root() => Some((
                        s.priority,
                        ServerConfig {
                            host: s.target.to_ascii().trim_end_matches('.').into(),
                            port: s.port,
                            security,
                        },
                    )),
                    _ => None,
                })
                .min_by_key(|(p, _)| *p)
                .map(|(_, s)| s)
        }
    };
    let imap = match lookup("_imaps._tcp", Security::Tls).await {
        Some(s) => s,
        None => lookup("_imap._tcp", Security::StartTls).await?,
    };
    let smtp = match lookup("_submissions._tcp", Security::Tls).await {
        Some(s) => s,
        None => lookup("_submission._tcp", Security::StartTls).await?,
    };
    Some(AccountConfig {
        name: name.into(),
        email: email.into(),
        username: email.into(),
        imap,
        smtp,
    })
}

// ---- probing ----------------------------------------------------------------

/// Tries common host names and ports; first that accepts a connection wins.
async fn probe(name: &str, email: &str, domain: &str) -> Option<AccountConfig> {
    let hosts = |prefixes: &[&str]| -> Vec<String> {
        prefixes
            .iter()
            .map(|p| {
                if p.is_empty() {
                    domain.to_owned()
                } else {
                    format!("{p}.{domain}")
                }
            })
            .collect()
    };
    let (imap_hosts, smtp_hosts) = (hosts(&["imap", "mail", ""]), hosts(&["smtp", "mail", ""]));
    let imap = first_open(
        &imap_hosts,
        &[(993, Security::Tls), (143, Security::StartTls)],
    );
    let smtp = first_open(
        &smtp_hosts,
        &[(465, Security::Tls), (587, Security::StartTls)],
    );
    let (imap, smtp) = tokio::join!(imap, smtp);
    Some(AccountConfig {
        name: name.into(),
        email: email.into(),
        username: email.into(),
        imap: imap?,
        smtp: smtp?,
    })
}

async fn first_open(hosts: &[String], ports: &[(u16, Security)]) -> Option<ServerConfig> {
    let candidates: Vec<ServerConfig> = hosts
        .iter()
        .flat_map(|h| {
            ports.iter().map(move |(port, security)| ServerConfig {
                host: h.clone(),
                port: *port,
                security: *security,
            })
        })
        .collect();
    let attempts = candidates.iter().map(|c| async move {
        tokio::time::timeout(PROBE_TIMEOUT, TcpStream::connect((c.host.as_str(), c.port)))
            .await
            .is_ok_and(|r| r.is_ok())
    });
    let open = futures::future::join_all(attempts).await;
    // Candidates are in preference order; take the first that answered.
    candidates
        .into_iter()
        .zip(open)
        .find_map(|(c, ok)| ok.then_some(c))
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<?xml version="1.0"?>
<clientConfig version="1.1">
  <emailProvider id="example.org">
    <domain>example.org</domain>
    <displayName>Example Mail</displayName>
    <incomingServer type="pop3">
      <hostname>pop.example.org</hostname><port>995</port><socketType>SSL</socketType>
    </incomingServer>
    <incomingServer type="imap">
      <hostname>imap.example.org</hostname><port>143</port><socketType>STARTTLS</socketType>
      <username>%EMAILLOCALPART%</username><authentication>password-cleartext</authentication>
    </incomingServer>
    <incomingServer type="imap">
      <hostname>imap.example.org</hostname><port>993</port><socketType>SSL</socketType>
      <username>%EMAILLOCALPART%</username><authentication>password-cleartext</authentication>
    </incomingServer>
    <outgoingServer type="smtp">
      <hostname>smtp.%EMAILDOMAIN%</hostname><port>587</port><socketType>STARTTLS</socketType>
      <username>%EMAILADDRESS%</username><authentication>password-cleartext</authentication>
    </outgoingServer>
  </emailProvider>
</clientConfig>"#;

    #[test]
    fn parses_autoconfig_preferring_tls() {
        let d = parse_autoconfig(XML, "Ada", "ada@example.org").unwrap();
        assert_eq!(d.source, Source::Provider("Example Mail".into()));
        assert_eq!(
            d.config.imap,
            ServerConfig {
                host: "imap.example.org".into(),
                port: 993,
                security: Security::Tls
            }
        );
        assert_eq!(
            d.config.smtp,
            ServerConfig {
                host: "smtp.example.org".into(),
                port: 587,
                security: Security::StartTls
            }
        );
        assert_eq!(d.config.username, "ada");
        assert!(!d.oauth_only);
    }

    #[test]
    fn flags_oauth_only_providers() {
        let xml = XML.replace("password-cleartext", "OAuth2");
        assert!(
            parse_autoconfig(&xml, "Ada", "ada@example.org")
                .unwrap()
                .oauth_only
        );
    }

    #[test]
    fn rejects_plaintext_only_and_garbage() {
        let plain = XML.replace("SSL", "plain").replace("STARTTLS", "plain");
        assert!(parse_autoconfig(&plain, "Ada", "ada@example.org").is_none());
        assert!(parse_autoconfig("<html>not found</html>", "Ada", "ada@example.org").is_none());
    }

    #[test]
    fn domain_helpers() {
        assert_eq!(
            domain_of(" Ada@Example.ORG ").as_deref(),
            Some("example.org")
        );
        assert_eq!(domain_of("ada@localhost"), None);
        assert_eq!(domain_of("no-at-sign"), None);
        assert_eq!(
            registrable_domain("aspmx.l.google.com.").as_deref(),
            Some("google.com")
        );
        assert_eq!(
            registrable_domain("mx.example.co.uk").as_deref(),
            Some("example.co.uk")
        );
        assert_eq!(urlencode("a+b@x.org"), "a%2Bb%40x.org");
    }

    #[tokio::test]
    async fn presets_need_no_network() {
        let d = discover("Ada", "ada@gmail.com").await;
        assert_eq!(d.source, Source::Preset("Gmail"));
    }

    /// `cargo test -p mail-core autoconfig -- --ignored` (needs internet).
    #[tokio::test]
    #[ignore = "needs internet"]
    async fn live_lookups() {
        let d = discover("Ada", "someone@posteo.de").await;
        assert!(matches!(d.source, Source::Provider(_)), "{d:?}");
        assert_eq!(d.config.imap.host, "posteo.de");

        // A custom domain hosted on Google Workspace, found through its MX.
        let d = discover("Ada", "someone@golang.org").await;
        assert_eq!(d.source, Source::MailHost("google.com".into()), "{d:?}");
        assert_eq!(d.config.imap.host, "imap.gmail.com");
    }
}
