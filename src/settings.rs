// SPDX-License-Identifier: GPL-3.0-only

//! User preferences, kept with cosmic-config like other COSMIC apps
//! (`~/.config/cosmic/io.github.satyakommula96.Postnova/v1/`, one file
//! per setting). Settings from earlier versions
//! (`~/.config/postnova/settings.json`) are taken over once.

use std::path::PathBuf;

use cosmic::cosmic_config::{self, CosmicConfigEntry, cosmic_config_derive::CosmicConfigEntry};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, CosmicConfigEntry)]
#[version = 1]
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

    /// Where earlier versions kept settings.
    fn legacy_path() -> Option<PathBuf> {
        Some(
            dirs::config_dir()?
                .join("cosmic-mail")
                .join("settings.json"),
        )
    }

    fn config() -> Option<cosmic_config::Config> {
        cosmic_config::Config::new(crate::app::APP_ID, Self::VERSION)
            .map_err(|e| tracing::warn!("settings are not available: {e}"))
            .ok()
    }

    pub fn load() -> Self {
        let Some(config) = Self::config() else {
            return Self::default();
        };
        // Nothing stored yet (cosmic-config makes the folder, empty): take
        // over an earlier version's file.
        let stored = dirs::config_dir()
            .map(|d| {
                d.join("cosmic")
                    .join(crate::app::APP_ID)
                    .join(format!("v{}", Self::VERSION))
            })
            .and_then(|d| std::fs::read_dir(d).ok())
            .is_some_and(|mut entries| entries.next().is_some());
        if !stored && let Some(legacy) = Self::load_legacy() {
            tracing::info!("settings taken over from settings.json");
            legacy.save();
            return legacy;
        }
        match Self::get_entry(&config) {
            Ok(settings) => settings,
            // Settings never changed are "not found" and keep their defaults.
            Err((errors, settings)) => {
                for e in errors.iter().filter(|e| e.is_err()) {
                    tracing::warn!("a setting could not be read: {e}");
                }
                settings
            }
        }
    }

    fn load_legacy() -> Option<Self> {
        let text = std::fs::read_to_string(Self::legacy_path()?).ok()?;
        serde_json::from_str(&text)
            .map_err(|e| tracing::warn!("old settings file is invalid: {e}"))
            .ok()
    }

    /// Stores the settings. The files are written on a thread of their own
    /// (one per setting, which can take a while), the latest settings when
    /// several saves come quickly.
    pub fn save(&self) {
        if writer().send(Write::Save(Box::new(self.clone()))).is_err() {
            self.write_now();
        }
    }

    /// Waits (briefly) for saved settings to be written, before quitting.
    pub fn flush() {
        let (done, wait) = std::sync::mpsc::channel();
        if writer().send(Write::Flush(done)).is_ok() {
            let _ = wait.recv_timeout(std::time::Duration::from_secs(2));
        }
    }

    fn write_now(&self) {
        if let Some(config) = Self::config()
            && let Err(e) = self.write_entry(&config)
        {
            tracing::warn!("could not save settings: {e}");
        }
    }
}

enum Write {
    Save(Box<Settings>),
    Flush(std::sync::mpsc::Sender<()>),
}

/// The thread settings are written on.
fn writer() -> &'static std::sync::mpsc::Sender<Write> {
    static WRITER: std::sync::OnceLock<std::sync::mpsc::Sender<Write>> = std::sync::OnceLock::new();
    WRITER.get_or_init(|| {
        let (send, receive) = std::sync::mpsc::channel::<Write>();
        let spawned = std::thread::Builder::new()
            .name("settings".into())
            .spawn(move || {
                let mut next = receive.recv().ok();
                while let Some(write) = next.take() {
                    match write {
                        Write::Save(mut settings) => {
                            // Only the latest of saves made meanwhile.
                            loop {
                                match receive.try_recv() {
                                    Ok(Write::Save(newer)) => settings = newer,
                                    Ok(other) => {
                                        next = Some(other);
                                        break;
                                    }
                                    Err(_) => break,
                                }
                            }
                            settings.write_now();
                        }
                        Write::Flush(done) => {
                            let _ = done.send(());
                        }
                    }
                    if next.is_none() {
                        next = receive.recv().ok();
                    }
                }
            });
        if let Err(e) = spawned {
            tracing::warn!("settings are written on the main thread: {e}");
        }
        send
    })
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
