// SPDX-License-Identifier: GPL-3.0-only

//! Server settings for an account, plus presets for common providers.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Security {
    /// TLS from the first byte (IMAPS 993, SMTPS 465).
    Tls,
    /// Plain connection upgraded with STARTTLS (IMAP 143, SMTP 587).
    StartTls,
    /// No encryption. Only for local bridges and test servers.
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    pub security: Security,
}

/// How the account signs in to its servers.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Auth {
    /// Password (or app password) kept in the keyring.
    #[default]
    Password,
    /// Browser sign-in with Google.
    Google,
    /// Browser sign-in with Microsoft.
    Microsoft,
    /// Browser sign-in with another OAuth 2.0 server.
    Custom(crate::oauth::Provider),
}

impl Auth {
    pub fn is_oauth(&self) -> bool {
        !matches!(self, Auth::Password)
    }

    /// The OAuth provider to use, or why there is none.
    pub fn provider(&self) -> std::result::Result<crate::oauth::Provider, String> {
        match self {
            Auth::Password => Err("this account uses a password".into()),
            Auth::Google => crate::oauth::Builtin::Google.provider(),
            Auth::Microsoft => crate::oauth::Builtin::Microsoft.provider(),
            Auth::Custom(p) => Ok(p.clone()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountConfig {
    /// Display name used in the From header.
    pub name: String,
    pub email: String,
    /// Login user name; usually the email address.
    pub username: String,
    pub imap: ServerConfig,
    pub smtp: ServerConfig,
    #[serde(default)]
    pub auth: Auth,
    /// Added below new messages and replies, after a "-- " line.
    #[serde(default)]
    pub signature: String,
    /// Short name for the account in the app ("Work", "Personal"); the
    /// display name is used when empty.
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Preset {
    pub label: &'static str,
    pub domains: &'static [&'static str],
    /// Registrable domains of the provider's MX hosts, for custom domains
    /// hosted there (e.g. Google Workspace).
    pub mail_hosts: &'static [&'static str],
    pub imap: (&'static str, u16, Security),
    pub smtp: (&'static str, u16, Security),
    /// Shown next to the password field, e.g. that an app password is needed.
    pub hint: Option<&'static str>,
    /// Password sign-in is switched off; only OAuth works.
    pub oauth_only: bool,
}

pub const PRESETS: &[Preset] = &[
    Preset {
        label: "Outlook / Microsoft 365",
        domains: &["outlook.com", "hotmail.com", "live.com", "msn.com"],
        mail_hosts: &["outlook.com"],
        imap: ("outlook.office365.com", 993, Security::Tls),
        smtp: ("smtp.office365.com", 587, Security::StartTls),
        hint: Some("Microsoft accounts need Microsoft sign-in, which is coming soon."),
        oauth_only: true,
    },
    Preset {
        label: "Zoho Mail",
        domains: &["zoho.com", "zohomail.com"],
        mail_hosts: &["zoho.com", "zoho.eu"],
        imap: ("imap.zoho.com", 993, Security::Tls),
        smtp: ("smtp.zoho.com", 465, Security::Tls),
        hint: Some("Use an app password if two-factor sign-in is on."),
        oauth_only: false,
    },
    Preset {
        label: "Gmail",
        mail_hosts: &["google.com", "googlemail.com"],
        domains: &["gmail.com", "googlemail.com"],
        imap: ("imap.gmail.com", 993, Security::Tls),
        smtp: ("smtp.gmail.com", 465, Security::Tls),
        hint: Some("Use an app password until Google sign-in is supported."),
        oauth_only: false,
    },
    Preset {
        label: "Fastmail",
        mail_hosts: &["messagingengine.com"],
        domains: &["fastmail.com", "fastmail.fm"],
        imap: ("imap.fastmail.com", 993, Security::Tls),
        smtp: ("smtp.fastmail.com", 465, Security::Tls),
        hint: Some("Use an app password."),
        oauth_only: false,
    },
    Preset {
        label: "iCloud",
        mail_hosts: &["icloud.com"],
        domains: &["icloud.com", "me.com", "mac.com"],
        imap: ("imap.mail.me.com", 993, Security::Tls),
        smtp: ("smtp.mail.me.com", 587, Security::StartTls),
        hint: Some("Use an app-specific password."),
        oauth_only: false,
    },
    Preset {
        label: "Yahoo",
        mail_hosts: &["yahoodns.net"],
        domains: &["yahoo.com", "ymail.com"],
        imap: ("imap.mail.yahoo.com", 993, Security::Tls),
        smtp: ("smtp.mail.yahoo.com", 465, Security::Tls),
        hint: Some("Use an app password."),
        oauth_only: false,
    },
    Preset {
        label: "Mailbox.org",
        mail_hosts: &["mailbox.org"],
        domains: &["mailbox.org"],
        imap: ("imap.mailbox.org", 993, Security::Tls),
        smtp: ("smtp.mailbox.org", 465, Security::Tls),
        hint: None,
        oauth_only: false,
    },
    Preset {
        label: "Proton Mail Bridge",
        mail_hosts: &["protonmail.ch"],
        domains: &[],
        imap: ("127.0.0.1", 1143, Security::StartTls),
        smtp: ("127.0.0.1", 1025, Security::StartTls),
        hint: Some("Use the password shown in Proton Mail Bridge."),
        oauth_only: false,
    },
];

/// The preset whose domain matches the address, if any.
pub fn preset_for_email(email: &str) -> Option<&'static Preset> {
    let domain = email.rsplit_once('@')?.1.to_ascii_lowercase();
    PRESETS
        .iter()
        .find(|p| p.domains.contains(&domain.as_str()))
}

/// The preset for a custom domain whose mail is hosted by a known provider,
/// given the registrable domain of its MX host.
pub fn preset_for_mail_host(host_domain: &str) -> Option<&'static Preset> {
    PRESETS.iter().find(|p| p.mail_hosts.contains(&host_domain))
}

impl Preset {
    pub fn config(&self, name: &str, email: &str) -> AccountConfig {
        let server = |(host, port, security): (&str, u16, Security)| ServerConfig {
            host: host.into(),
            port,
            security,
        };
        AccountConfig {
            auth: Default::default(),
            signature: String::new(),
            label: String::new(),
            name: name.into(),
            email: email.into(),
            username: email.into(),
            imap: server(self.imap),
            smtp: server(self.smtp),
        }
    }
}

/// A best guess for unknown domains: imap.<domain> and smtp.<domain>.
pub fn guess_config(name: &str, email: &str) -> AccountConfig {
    let domain = email.rsplit_once('@').map(|(_, d)| d).unwrap_or_default();
    AccountConfig {
        auth: Default::default(),
        signature: String::new(),
        label: String::new(),
        name: name.into(),
        email: email.into(),
        username: email.into(),
        imap: ServerConfig {
            host: format!("imap.{domain}"),
            port: 993,
            security: Security::Tls,
        },
        smtp: ServerConfig {
            host: format!("smtp.{domain}"),
            port: 465,
            security: Security::Tls,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_preset_case_insensitively() {
        assert_eq!(
            preset_for_email("Someone@GMail.com").unwrap().label,
            "Gmail"
        );
        assert!(preset_for_email("me@example.org").is_none());
        assert_eq!(preset_for_mail_host("google.com").unwrap().label, "Gmail");
        assert!(preset_for_mail_host("outlook.com").unwrap().oauth_only);
    }

    #[test]
    fn guesses_hosts_from_domain() {
        let c = guess_config("Me", "me@example.org");
        assert_eq!(c.imap.host, "imap.example.org");
        assert_eq!(c.smtp.host, "smtp.example.org");
    }
}
