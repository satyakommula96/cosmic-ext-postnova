// SPDX-License-Identifier: GPL-3.0-only

//! User preferences, kept in `~/.config/cosmic-mail/settings.json`.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Show a desktop notification for new mail.
    pub notifications: bool,
    /// Play a sound with new-mail notifications.
    pub notification_sound: bool,
    /// One line per message, using the full width; the reader replaces
    /// the list while a message is open.
    pub compact_list: bool,
    /// Column widths in logical pixels, set by dragging the dividers.
    /// Show conversations as chat bubbles instead of stacked messages.
    pub chat_view: bool,
    /// Senders and domains whose remote images load automatically.
    pub trusted_image_senders: Vec<String>,
    pub trusted_image_domains: Vec<String>,
    pub sidebar_width: f32,
    pub list_width: f32,
    /// How HTML emails are coloured.
    pub email_theme: EmailTheme,
    /// Show senders' website icons instead of initials (downloads them).
    pub sender_logos: bool,
    /// Download every folder's older mail (headers), not just the newest.
    pub full_history: bool,
    /// New messages are written in a window of their own.
    pub composer_window: bool,
    /// Folders besides the inboxes that notify of new mail.
    pub notify_folders: Vec<mail_core::models::FolderId>,
    /// Keep syncing and notifying after the window is closed.
    pub run_in_background: bool,
    /// The note about still running after the window closes was shown.
    pub background_hint_shown: bool,
}

/// Colouring of HTML emails.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum EmailTheme {
    /// As the sender designed them (usually light).
    #[default]
    Original,
    /// Always darkened.
    Dark,
    /// Darkened when the app uses a dark theme.
    MatchApp,
}

impl EmailTheme {
    pub const ALL: [Self; 3] = [Self::Original, Self::Dark, Self::MatchApp];

    /// Whether emails are painted dark, given the app theme.
    pub fn dark(self, app_is_dark: bool) -> bool {
        match self {
            Self::Original => false,
            Self::Dark => true,
            Self::MatchApp => app_is_dark,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            notifications: true,
            notification_sound: true,
            compact_list: false,
            chat_view: false,
            trusted_image_senders: Vec::new(),
            trusted_image_domains: Vec::new(),
            sidebar_width: 270.0,
            list_width: 400.0,
            email_theme: EmailTheme::Original,
            sender_logos: false,
            full_history: false,
            composer_window: false,
            notify_folders: Vec::new(),
            run_in_background: true,
            background_hint_shown: false,
        }
    }
}

impl Settings {
    /// Whether remote images from this address load without asking.
    pub fn trusts_images_from(&self, email: &str) -> bool {
        let email = email.trim().to_lowercase();
        let domain = email
            .rsplit_once('@')
            .map(|(_, d)| d.to_owned())
            .unwrap_or_default();
        self.trusted_image_senders.contains(&email)
            || (!domain.is_empty() && self.trusted_image_domains.contains(&domain))
    }

    fn path() -> Option<PathBuf> {
        Some(
            dirs::config_dir()?
                .join("cosmic-mail")
                .join("settings.json"),
        )
    }

    pub fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::default();
        };
        match std::fs::read_to_string(&path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                tracing::warn!("settings file is invalid, using defaults: {e}");
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    pub fn save(&self) {
        let Some(path) = Self::path() else { return };
        let result = path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| {
                std::fs::write(
                    &path,
                    serde_json::to_string_pretty(self).expect("settings serialize"),
                )
            });
        if let Err(e) = result {
            tracing::warn!("could not save settings: {e}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{EmailTheme, Settings};

    #[test]
    fn email_theme_follows_the_app_when_asked() {
        assert!(!EmailTheme::Original.dark(true));
        assert!(EmailTheme::Dark.dark(false));
        assert!(EmailTheme::MatchApp.dark(true) && !EmailTheme::MatchApp.dark(false));
    }

    #[test]
    fn trusted_images_by_sender_or_domain() {
        let mut s = Settings::default();
        assert!(!s.trusts_images_from("news@shop.example"));
        s.trusted_image_senders.push("ada@x.org".into());
        s.trusted_image_domains.push("shop.example".into());
        assert!(s.trusts_images_from("Ada@X.org"));
        assert!(s.trusts_images_from("offers@shop.example"));
        assert!(!s.trusts_images_from("bob@x.org"));
        assert!(!s.trusts_images_from("x@evilshop.example"));
    }
}
