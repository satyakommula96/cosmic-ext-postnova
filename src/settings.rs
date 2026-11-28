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
    use super::Settings;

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
