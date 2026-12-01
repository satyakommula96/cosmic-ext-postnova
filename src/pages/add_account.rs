// SPDX-License-Identifier: GPL-3.0-only

//! The "Add account" form shown in the context drawer, also used to edit
//! an existing account (name, colour, password and servers).

use cosmic::iced::Length;
use cosmic::prelude::*;
use cosmic::widget::{self, settings};
use mail_core::autoconfig::{Discovered, Source};
use mail_core::config::{self, AccountConfig, Auth, Security, ServerConfig};
use mail_core::db::ACCOUNT_COLORS;
use mail_core::models::{Account, AccountId};
use mail_core::oauth::{Builtin, Provider};

use crate::fl;

const SECURITY: [Security; 3] = [Security::Tls, Security::StartTls, Security::None];

#[derive(Debug, Clone)]
pub enum Msg {
    Name(String),
    Email(String),
    Password(String),
    TogglePassword,
    ToggleAdvanced,
    Username(String),
    ImapHost(String),
    ImapPort(String),
    ImapSecurity(usize),
    SmtpHost(String),
    SmtpPort(String),
    SmtpSecurity(usize),
    SignIn(usize),
    OAuthAuthUrl(String),
    OAuthTokenUrl(String),
    OAuthClientId(String),
    OAuthScopes(String),
    Label(String),
    Color([u8; 3]),
}

/// How to sign in, as offered in the form.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignIn {
    Password,
    Browser,
}

/// Progress of the automatic server lookup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lookup {
    Idle,
    Searching,
    Found { source: Source, oauth_only: bool },
}

#[derive(Debug, Clone)]
pub struct Form {
    /// Bumped on every address change so stale lookups are ignored.
    pub lookup_gen: u64,
    pub lookup: Lookup,
    pub name: String,
    pub email: String,
    pub password: String,
    hide_password: bool,
    advanced: bool,
    /// Server fields were typed by hand; stop overwriting them from presets.
    edited_servers: bool,
    username: String,
    imap_host: String,
    imap_port: String,
    imap_security: usize,
    smtp_host: String,
    smtp_port: String,
    smtp_security: usize,
    security_labels: Vec<String>,
    sign_in: SignIn,
    /// The sign-in method was chosen by hand; stop changing it automatically.
    chose_sign_in: bool,
    sign_in_labels: Vec<String>,
    oauth_auth_url: String,
    oauth_token_url: String,
    oauth_client_id: String,
    oauth_scopes: String,
    pub busy: bool,
    pub error: Option<String>,
    /// The account being edited; `None` when adding one.
    pub editing: Option<AccountId>,
    label: String,
    pub color: [u8; 3],
}

impl Default for Form {
    fn default() -> Self {
        Self {
            lookup_gen: 0,
            lookup: Lookup::Idle,
            name: String::new(),
            email: String::new(),
            password: String::new(),
            hide_password: true,
            advanced: false,
            edited_servers: false,
            username: String::new(),
            imap_host: String::new(),
            imap_port: "993".into(),
            imap_security: 0,
            smtp_host: String::new(),
            smtp_port: "465".into(),
            smtp_security: 0,
            security_labels: vec![
                fl!("security-tls"),
                fl!("security-starttls"),
                fl!("security-none"),
            ],
            sign_in: SignIn::Password,
            chose_sign_in: false,
            sign_in_labels: vec![fl!("sign-in-password"), fl!("sign-in-browser")],
            oauth_auth_url: String::new(),
            oauth_token_url: String::new(),
            oauth_client_id: String::new(),
            oauth_scopes: String::new(),
            busy: false,
            error: None,
            editing: None,
            label: String::new(),
            color: ACCOUNT_COLORS[0],
        }
    }
}

impl Form {
    /// A form filled with `account`'s settings, for editing it. The
    /// password stays empty, meaning "keep the saved one".
    pub fn for_account(account: &Account) -> Self {
        let c = &account.config;
        let index = |s: Security| SECURITY.iter().position(|x| *x == s).unwrap_or(0);
        Self {
            name: c.name.clone(),
            email: c.email.clone(),
            username: c.username.clone(),
            imap_host: c.imap.host.clone(),
            imap_port: c.imap.port.to_string(),
            imap_security: index(c.imap.security),
            smtp_host: c.smtp.host.clone(),
            smtp_port: c.smtp.port.to_string(),
            smtp_security: index(c.smtp.security),
            sign_in: if c.auth.is_oauth() {
                SignIn::Browser
            } else {
                SignIn::Password
            },
            chose_sign_in: true,
            edited_servers: true,
            advanced: true,
            editing: Some(account.id),
            label: c.label.clone(),
            color: account.color,
            ..Self::default()
        }
    }

    /// A new password typed while editing, if any.
    pub fn new_password(&self) -> Option<String> {
        (!self.password.is_empty() && !self.uses_browser()).then(|| self.password.clone())
    }

    pub fn update(&mut self, msg: Msg) {
        self.error = None;
        match msg {
            Msg::Name(v) => self.name = v,
            Msg::Email(v) => {
                if self.username.is_empty() || self.username == self.email {
                    self.username = v.clone();
                }
                self.email = v;
                self.lookup_gen += 1;
                self.lookup = Lookup::Idle;
                if !self.edited_servers {
                    self.fill_servers();
                }
            }
            Msg::Password(v) => self.password = v,
            Msg::TogglePassword => self.hide_password = !self.hide_password,
            Msg::ToggleAdvanced => self.advanced = !self.advanced,
            Msg::Username(v) => self.username = v,
            Msg::ImapHost(v) => self.edit(|f| f.imap_host = v),
            Msg::ImapPort(v) => self.edit(|f| f.imap_port = v),
            Msg::ImapSecurity(i) => self.edit(|f| f.imap_security = i),
            Msg::SmtpHost(v) => self.edit(|f| f.smtp_host = v),
            Msg::SmtpPort(v) => self.edit(|f| f.smtp_port = v),
            Msg::SmtpSecurity(i) => self.edit(|f| f.smtp_security = i),
            Msg::SignIn(i) => {
                self.chose_sign_in = true;
                self.sign_in = if i == 1 {
                    SignIn::Browser
                } else {
                    SignIn::Password
                };
            }
            Msg::OAuthAuthUrl(v) => self.oauth_auth_url = v,
            Msg::OAuthTokenUrl(v) => self.oauth_token_url = v,
            Msg::OAuthClientId(v) => self.oauth_client_id = v,
            Msg::OAuthScopes(v) => self.oauth_scopes = v,
            Msg::Label(v) => self.label = v,
            Msg::Color(c) => self.color = c,
        }
        self.default_sign_in();
    }

    /// Browser sign-in for Google and Microsoft when this build has their
    /// client IDs; passwords otherwise.
    fn default_sign_in(&mut self) {
        if self.chose_sign_in {
            return;
        }
        let builtin = Builtin::for_imap_host(&self.imap_host);
        self.sign_in = match builtin.map(Builtin::provider) {
            Some(Ok(_)) => SignIn::Browser,
            _ => SignIn::Password,
        };
    }

    pub fn uses_browser(&self) -> bool {
        self.sign_in == SignIn::Browser
    }

    /// Label for the connect button.
    pub fn connect_label(&self) -> String {
        if self.editing.is_some() {
            return fl!("save");
        }
        match (self.sign_in, Builtin::for_imap_host(&self.imap_host)) {
            (SignIn::Browser, Some(b)) => fl!("sign-in-with", provider = b.label()),
            (SignIn::Browser, None) => fl!("sign-in-in-browser"),
            (SignIn::Password, _) => fl!("connect"),
        }
    }

    fn edit(&mut self, f: impl FnOnce(&mut Self)) {
        self.edited_servers = true;
        f(self);
    }

    fn fill_servers(&mut self) {
        let c = match config::preset_for_email(&self.email) {
            Some(p) => p.config(&self.name, &self.email),
            None => config::guess_config(&self.name, &self.email),
        };
        let index = |s: Security| SECURITY.iter().position(|x| *x == s).unwrap_or(0);
        self.imap_host = c.imap.host;
        self.imap_port = c.imap.port.to_string();
        self.imap_security = index(c.imap.security);
        self.smtp_host = c.smtp.host;
        self.smtp_port = c.smtp.port.to_string();
        self.smtp_security = index(c.smtp.security);
    }

    /// Whether the address is complete enough to look up its servers.
    pub fn wants_lookup(&self) -> bool {
        !self.edited_servers
            && self
                .email
                .trim()
                .rsplit_once('@')
                .is_some_and(|(local, domain)| {
                    !local.is_empty() && domain.contains('.') && !domain.ends_with('.')
                })
    }

    /// Fills the server fields from a finished lookup.
    pub fn apply(&mut self, d: Discovered) {
        self.lookup = Lookup::Found {
            source: d.source,
            oauth_only: d.oauth_only,
        };
        if self.edited_servers {
            return;
        }
        let index = |s: Security| SECURITY.iter().position(|x| *x == s).unwrap_or(0);
        let c = d.config;
        self.username = c.username;
        self.imap_host = c.imap.host;
        self.imap_port = c.imap.port.to_string();
        self.imap_security = index(c.imap.security);
        self.smtp_host = c.smtp.host;
        self.smtp_port = c.smtp.port.to_string();
        self.smtp_security = index(c.smtp.security);
        self.default_sign_in();
        // A guess is unverified: show the fields so they can be checked.
        if matches!(
            self.lookup,
            Lookup::Found {
                source: Source::Guess,
                ..
            }
        ) {
            self.advanced = true;
        }
    }

    fn lookup_status(&self) -> Option<String> {
        Some(match &self.lookup {
            Lookup::Idle => return None,
            Lookup::Searching => fl!("lookup-searching"),
            Lookup::Found { source, .. } => match source {
                Source::Preset(name) => fl!("lookup-found", provider = name.to_string()),
                Source::Provider(name) if !name.is_empty() => {
                    fl!("lookup-found", provider = name.as_str())
                }
                Source::Provider(_) => fl!("lookup-found-domain"),
                Source::MailHost(host) => fl!("lookup-hosted", host = host.as_str()),
                Source::Srv => fl!("lookup-dns"),
                Source::Probe => fl!("lookup-probe"),
                Source::Guess => fl!("lookup-guess"),
            },
        })
    }

    /// The account settings, or a message saying what is missing.
    pub fn config(&self) -> Result<AccountConfig, String> {
        let email = self.email.trim();
        if !email.contains('@') {
            return Err(fl!("error-email"));
        }
        // The sign-in method of an existing account is kept as it is.
        let auth = match self.sign_in {
            _ if self.editing.is_some() => Auth::default(),
            SignIn::Password if self.password.is_empty() => return Err(fl!("error-password")),
            SignIn::Password => Auth::Password,
            SignIn::Browser => match Builtin::for_imap_host(&self.imap_host) {
                Some(builtin) => {
                    builtin.provider()?;
                    match builtin {
                        Builtin::Google => Auth::Google,
                        Builtin::Microsoft => Auth::Microsoft,
                    }
                }
                None => {
                    let (auth_url, token_url, client_id) = (
                        self.oauth_auth_url.trim(),
                        self.oauth_token_url.trim(),
                        self.oauth_client_id.trim(),
                    );
                    if !auth_url.starts_with("https://")
                        || !token_url.starts_with("https://")
                        || client_id.is_empty()
                    {
                        return Err(fl!("error-oauth"));
                    }
                    Auth::Custom(Provider {
                        name: self.imap_host.trim().to_owned(),
                        auth_url: auth_url.into(),
                        token_url: token_url.into(),
                        scopes: self
                            .oauth_scopes
                            .split_whitespace()
                            .map(str::to_owned)
                            .collect(),
                        client_id: client_id.into(),
                        client_secret: None,
                    })
                }
            },
        };
        let port = |s: &str| s.trim().parse::<u16>().map_err(|_| fl!("error-port"));
        let server = |host: &str, p: &str, sec: usize| -> Result<ServerConfig, String> {
            if host.trim().is_empty() {
                return Err(fl!("error-host"));
            }
            Ok(ServerConfig {
                host: host.trim().into(),
                port: port(p)?,
                security: SECURITY[sec],
            })
        };
        let name = if self.name.trim().is_empty() {
            email
        } else {
            self.name.trim()
        };
        Ok(AccountConfig {
            signature: String::new(),
            label: self.label.trim().to_owned(),
            name: name.into(),
            email: email.into(),
            username: if self.username.trim().is_empty() {
                email.into()
            } else {
                self.username.trim().into()
            },
            imap: server(&self.imap_host, &self.imap_port, self.imap_security)?,
            smtp: server(&self.smtp_host, &self.smtp_port, self.smtp_security)?,
            auth,
        })
    }

    pub fn view(&self) -> Element<'_, Msg> {
        let spacing = cosmic::theme::spacing();
        let hint = config::preset_for_email(&self.email).and_then(|p| p.hint);

        let mut account = settings::section();
        if self.editing.is_some() {
            account = account
                .add(settings::item_row(vec![
                    widget::text_input(fl!("account-label"), &self.label)
                        .on_input(Msg::Label)
                        .width(Length::Fill)
                        .into(),
                ]))
                .add(settings::item(fl!("account-color"), self.swatches()));
        }
        account = account
            .add(settings::item_row(vec![
                widget::text_input(fl!("your-name"), &self.name)
                    .on_input(Msg::Name)
                    .width(Length::Fill)
                    .into(),
            ]))
            .add(settings::item_row(vec![
                widget::text_input(fl!("email-address"), &self.email)
                    .on_input(Msg::Email)
                    .width(Length::Fill)
                    .into(),
            ]));
        if self.editing.is_none() {
            account = account.add(settings::item(
                fl!("sign-in-method"),
                widget::dropdown(
                    &self.sign_in_labels,
                    Some(if self.uses_browser() { 1 } else { 0 }),
                    Msg::SignIn,
                ),
            ));
        }
        if !self.uses_browser() {
            account = account.add(settings::item_row(vec![
                widget::secure_input(
                    if self.editing.is_some() {
                        fl!("new-password")
                    } else {
                        fl!("password")
                    },
                    &self.password,
                    Some(Msg::TogglePassword),
                    self.hide_password,
                )
                .on_input(Msg::Password)
                .width(Length::Fill)
                .into(),
            ]));
        } else if let Some(Err(why)) =
            Builtin::for_imap_host(&self.imap_host).map(Builtin::provider)
        {
            account = account.add(widget::warning(why));
        }
        if let Some(status) = self.lookup_status() {
            account = account.add(widget::text::caption(status));
        }
        if let (Some(hint), false) = (hint, self.uses_browser()) {
            account = account.add(widget::text::caption(hint));
        }
        if matches!(
            self.lookup,
            Lookup::Found {
                oauth_only: true,
                ..
            }
        ) {
            account = account.add(widget::warning(fl!("lookup-oauth-only")));
        }

        let mut column = widget::column::with_capacity(4)
            .spacing(spacing.space_m)
            .push(account)
            .push(
                widget::button::text(if self.advanced {
                    fl!("hide-server-settings")
                } else {
                    fl!("server-settings")
                })
                .on_press(Msg::ToggleAdvanced),
            );

        if self.advanced {
            let input = |value: &'_ str, msg: fn(String) -> Msg| {
                widget::text_input("", value.to_owned())
                    .on_input(msg)
                    .width(Length::Fixed(220.0))
            };
            let security = |sel: usize, msg: fn(usize) -> Msg| {
                widget::dropdown(&self.security_labels, Some(sel), msg)
            };
            column = column
                .push(
                    settings::section()
                        .title(fl!("incoming-imap"))
                        .add(settings::item(
                            fl!("server"),
                            input(&self.imap_host, Msg::ImapHost),
                        ))
                        .add(settings::item(
                            fl!("port"),
                            input(&self.imap_port, Msg::ImapPort),
                        ))
                        .add(settings::item(
                            fl!("security"),
                            security(self.imap_security, Msg::ImapSecurity),
                        ))
                        .add(settings::item(
                            fl!("username"),
                            input(&self.username, Msg::Username),
                        )),
                )
                .push(
                    settings::section()
                        .title(fl!("outgoing-smtp"))
                        .add(settings::item(
                            fl!("server"),
                            input(&self.smtp_host, Msg::SmtpHost),
                        ))
                        .add(settings::item(
                            fl!("port"),
                            input(&self.smtp_port, Msg::SmtpPort),
                        ))
                        .add(settings::item(
                            fl!("security"),
                            security(self.smtp_security, Msg::SmtpSecurity),
                        )),
                );
            if self.uses_browser()
                && self.editing.is_none()
                && Builtin::for_imap_host(&self.imap_host).is_none()
            {
                column = column.push(
                    settings::section()
                        .title(fl!("oauth-settings"))
                        .add(settings::item(
                            fl!("oauth-auth-url"),
                            input(&self.oauth_auth_url, Msg::OAuthAuthUrl),
                        ))
                        .add(settings::item(
                            fl!("oauth-token-url"),
                            input(&self.oauth_token_url, Msg::OAuthTokenUrl),
                        ))
                        .add(settings::item(
                            fl!("oauth-client-id"),
                            input(&self.oauth_client_id, Msg::OAuthClientId),
                        ))
                        .add(settings::item(
                            fl!("oauth-scopes"),
                            input(&self.oauth_scopes, Msg::OAuthScopes),
                        )),
                );
            }
        }

        if let Some(error) = &self.error {
            column = column.push(widget::warning(error.as_str()));
        }
        column.into()
    }

    /// A row of colour dots to pick the account's colour from.
    fn swatches(&self) -> Element<'_, Msg> {
        let dots = ACCOUNT_COLORS.iter().map(|&[r, g, b]| {
            let selected = self.color == [r, g, b];
            let dot = widget::container(widget::space::horizontal())
                .width(Length::Fixed(20.0))
                .height(Length::Fixed(20.0))
                .class(cosmic::theme::Container::custom(move |theme| {
                    cosmic::iced::widget::container::Style {
                        background: Some(cosmic::iced::Color::from_rgb8(r, g, b).into()),
                        border: cosmic::iced::Border {
                            radius: 10.0.into(),
                            width: if selected { 3.0 } else { 0.0 },
                            color: theme.cosmic().on_bg_color().into(),
                        },
                        ..Default::default()
                    }
                }));
            widget::button::custom(dot)
                .padding(2)
                .class(cosmic::theme::Button::Text)
                .on_press(Msg::Color([r, g, b]))
                .into()
        });
        widget::row::with_children(dots).spacing(4).into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account() -> Account {
        let mut config = config::guess_config("Ada", "ada@example.org");
        config.label = "Work".into();
        config.signature = "Ada".into();
        Account {
            id: 4,
            config,
            color: ACCOUNT_COLORS[2],
        }
    }

    #[test]
    fn editing_keeps_settings_without_a_new_password() {
        let account = account();
        let mut form = Form::for_account(&account);
        assert_eq!(form.editing, Some(4));
        assert_eq!(form.new_password(), None);
        let config = form.config().expect("no password needed when editing");
        assert_eq!(config.imap, account.config.imap);
        assert_eq!(config.smtp, account.config.smtp);
        assert_eq!(config.label, "Work");

        form.update(Msg::ImapPort("143".into()));
        form.update(Msg::ImapSecurity(1));
        form.update(Msg::Password("secret".into()));
        form.update(Msg::Color(ACCOUNT_COLORS[0]));
        let config = form.config().unwrap();
        assert_eq!(config.imap.port, 143);
        assert_eq!(config.imap.security, Security::StartTls);
        assert_eq!(form.new_password().as_deref(), Some("secret"));
        assert_eq!(form.color, ACCOUNT_COLORS[0]);
    }
}
