// SPDX-License-Identifier: GPL-3.0-only

//! Store screenshots. With `POSTNOVA_SCREENSHOTS=<dir>` the app walks
//! through its main views, saves the window as a PNG at each step and
//! quits. Run it on the demo profile (see
//! `packaging/screenshots/README.md`), never on real mail.

use std::path::PathBuf;
use std::time::Duration;

/// Where to save the screenshots, when taking them.
pub fn dir() -> Option<PathBuf> {
    std::env::var_os("POSTNOVA_SCREENSHOTS")
        .filter(|d| !d.is_empty())
        .map(PathBuf::from)
}

/// One view to show and capture: the conversation whose subject contains
/// `subject`, its HTML scaled to the pane's width when `fit`.
#[derive(Debug, Clone, Copy)]
pub struct Step {
    pub subject: &'static str,
    pub fit: bool,
}

const fn open(subject: &'static str, fit: bool) -> Step {
    Step { subject, fit }
}

/// The views, and the file each is saved to. (The composer is left out:
/// window captures do not include a text editor's text.)
pub const TOUR: &[(Step, &str)] = &[
    (open("Q1 roadmap review", false), "1-conversation.png"),
    (open("Issue 42", true), "2-newsletter.png"),
    (open("Design review", false), "3-invitation.png"),
    (
        open("Photos from the mountain trip", false),
        "4-attachments.png",
    ),
];

/// Time for a view to load and render before it is captured.
pub const SETTLE: Duration = Duration::from_millis(2500);

/// Time for the first sync before the tour starts.
pub const START: Duration = Duration::from_secs(6);

/// Saves a window capture as a PNG.
pub fn save(shot: &cosmic::iced::window::Screenshot, file: &str) -> Result<PathBuf, String> {
    let dir = dir().ok_or("POSTNOVA_SCREENSHOTS is not set")?;
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let path = dir.join(file);
    image::save_buffer(
        &path,
        &shot.rgba,
        shot.size.width,
        shot.size.height,
        image::ExtendedColorType::Rgba8,
    )
    .map_err(|e| e.to_string())?;
    Ok(path)
}
