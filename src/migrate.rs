// SPDX-License-Identifier: GPL-3.0-only

//! Moves data from when the app was called "COSMIC Mail" (renamed to
//! Postnova to follow the COSMIC trademark policy): the mail cache, cached
//! files, logs, settings and the login entry. Runs once, at start-up, before
//! anything opens them; a folder already moved is left alone. Passwords are
//! taken over by `mail_core::secrets` when first read.

use std::path::Path;

/// The app ID and folder name it had before.
pub const OLD_APP_ID: &str = "io.github.satyakommula96.CosmicMail";
const OLD_DIR: &str = "cosmic-mail";
const NEW_DIR: &str = "postnova";

pub fn run() {
    for base in [dirs::data_dir(), dirs::cache_dir(), dirs::state_dir()]
        .into_iter()
        .flatten()
    {
        move_dir(&base.join(OLD_DIR), &base.join(NEW_DIR));
    }
    if let Some(config) = dirs::config_dir() {
        // Settings (cosmic-config keeps one folder per app ID).
        move_dir(
            &config.join("cosmic").join(OLD_APP_ID),
            &config.join("cosmic").join(crate::app::APP_ID),
        );
        // The login entry: written again under the new name and command.
        let old = config
            .join("autostart")
            .join(format!("{OLD_APP_ID}.desktop"));
        if old.exists() {
            match crate::background::set_start_at_login(true) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&old);
                }
                Err(e) => eprintln!("could not move the login entry: {e}"),
            }
        }
    }
}

/// Renames `old` to `new` unless `new` already exists.
fn move_dir(old: &Path, new: &Path) {
    if !old.exists() || new.exists() {
        return;
    }
    if let Err(e) = std::fs::rename(old, new) {
        eprintln!("could not move {} to {}: {e}", old.display(), new.display());
    }
}

#[cfg(test)]
mod tests {
    use super::move_dir;

    #[test]
    fn moves_once_and_never_over_newer_data() {
        let dir = tempfile::tempdir().unwrap();
        let (old, new) = (dir.path().join("old"), dir.path().join("new"));
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("mail.sqlite3"), b"cache").unwrap();
        move_dir(&old, &new);
        assert!(!old.exists());
        assert_eq!(std::fs::read(new.join("mail.sqlite3")).unwrap(), b"cache");
        // Nothing to move any more, and newer data is never replaced.
        std::fs::create_dir(&old).unwrap();
        std::fs::write(old.join("mail.sqlite3"), b"stale").unwrap();
        move_dir(&old, &new);
        assert_eq!(std::fs::read(new.join("mail.sqlite3")).unwrap(), b"cache");
    }
}
