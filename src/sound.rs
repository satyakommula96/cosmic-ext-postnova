// SPDX-License-Identifier: GPL-3.0-only

//! The new-mail sound, looked up in the desktop sound theme (freedesktop
//! sound theme spec) and played through PipeWire or PulseAudio.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Sound names to try, most specific first.
const NEW_MAIL: &[&str] = &["message-new-email", "message-new-instant", "message"];
/// Themes to search, in order. Pop is COSMIC's default sound theme.
const THEMES: &[&str] = &["Pop", "freedesktop"];
const PLAYERS: &[&str] = &["pw-play", "paplay"];

/// Plays the new-mail sound without blocking.
pub fn play_new_mail() {
    std::thread::spawn(|| {
        let Some(file) = find(NEW_MAIL) else {
            tracing::debug!("no new-mail sound found in the sound theme");
            return;
        };
        for player in PLAYERS {
            match Command::new(player)
                .arg(&file)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
            {
                Ok(status) => {
                    tracing::debug!(player, ok = status.success(), "played new-mail sound");
                    return;
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                Err(e) => {
                    tracing::warn!(player, "could not play sound: {e}");
                    return;
                }
            }
        }
        tracing::debug!("no sound player (pw-play or paplay) installed");
    });
}

fn find(names: &[&str]) -> Option<PathBuf> {
    let mut bases: Vec<PathBuf> = dirs::data_dir()
        .map(|d| d.join("sounds"))
        .into_iter()
        .collect();
    let data_dirs =
        std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    bases.extend(
        data_dirs
            .split(':')
            .filter(|d| !d.is_empty())
            .map(|d| Path::new(d).join("sounds")),
    );

    for name in names {
        for theme in THEMES {
            for base in &bases {
                if let Some(found) = search(&base.join(theme).join("stereo"), name, 2) {
                    return Some(found);
                }
            }
        }
    }
    None
}

/// Looks for `name.{oga,ogg,wav}` in `dir` and its subfolders.
fn search(dir: &Path, name: &str, depth: u8) -> Option<PathBuf> {
    for ext in ["oga", "ogg", "wav"] {
        let candidate = dir.join(format!("{name}.{ext}"));
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    if depth == 0 {
        return None;
    }
    let mut subdirs: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .collect();
    subdirs.sort();
    subdirs
        .into_iter()
        .find_map(|d| search(&d, name, depth - 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_sound_in_nested_theme_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("Pop/stereo/notification");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("message-new-email.oga"), b"x").unwrap();
        let found = search(&tmp.path().join("Pop/stereo"), "message-new-email", 2).unwrap();
        assert!(found.ends_with("notification/message-new-email.oga"));
        assert!(search(&tmp.path().join("Pop/stereo"), "missing", 2).is_none());
    }
}
