// SPDX-License-Identifier: GPL-3.0-only

//! Running without a window: the app keeps syncing and notifying after its
//! window is closed, and can start hidden at login through an XDG autostart
//! entry (`~/.config/autostart`).

use std::path::PathBuf;

use crate::app::APP_ID;

/// Command-line flag for starting without a window.
pub const FLAG: &str = "--background";

/// Main window size and limits, shared by the first window and any
/// window reopened later.
pub const WINDOW_SIZE: cosmic::iced::Size = cosmic::iced::Size::new(1200.0, 800.0);
pub const MIN_SIZE: cosmic::iced::Size = cosmic::iced::Size::new(480.0, 360.0);

/// Settings for a main window opened after the first one was closed; the
/// same as libcosmic gives the first (client-side decorations, resizable).
pub fn window_settings() -> cosmic::iced::window::Settings {
    let mut settings = cosmic::iced::window::Settings {
        size: WINDOW_SIZE,
        min_size: Some(MIN_SIZE),
        decorations: false,
        resizable: true,
        resize_border: 8,
        transparent: true,
        exit_on_close_request: false,
        ..Default::default()
    };
    settings.platform_specific.application_id = APP_ID.to_owned();
    settings
}

/// A window of its own for writing a message, with the desktop's title
/// bar (libcosmic draws its header only on the main window).
pub fn composer_window_settings() -> cosmic::iced::window::Settings {
    let mut settings = cosmic::iced::window::Settings {
        size: cosmic::iced::Size::new(760.0, 720.0),
        min_size: Some(cosmic::iced::Size::new(420.0, 360.0)),
        decorations: true,
        resizable: true,
        exit_on_close_request: false,
        // Like the main window: nothing shows until the composer is drawn
        // (an opaque window flashed a plain colour first).
        transparent: true,
        ..Default::default()
    };
    settings.platform_specific.application_id = APP_ID.to_owned();
    settings
}

fn autostart_path() -> Option<PathBuf> {
    Some(
        dirs::config_dir()?
            .join("autostart")
            .join(format!("{APP_ID}.desktop")),
    )
}

/// Running inside a Flatpak sandbox (where `~/.config/autostart` is out of
/// reach and the Background portal starts the app at login instead).
pub fn in_flatpak() -> bool {
    std::path::Path::new("/.flatpak-info").exists()
}

/// Asks the Background portal to start the app at login (hidden), or to
/// stop doing so. The desktop may ask the user the first time.
pub async fn request_portal_autostart(on: bool) -> Result<(), String> {
    use std::collections::HashMap;
    use zbus::Variant;
    let connection = zbus::Connection::session()
        .await
        .map_err(|e| e.to_string())?;
    let mut options: HashMap<&str, Variant<'_>> = HashMap::new();
    options.insert("reason", Variant::from(crate::fl!("autostart-comment")));
    options.insert("autostart", Variant::from(on));
    options.insert(
        "commandline",
        Variant::from(vec!["cosmic-ext-postnova".to_owned(), FLAG.to_owned()]),
    );
    options.insert("dbus-activatable", Variant::from(false));
    connection
        .call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Background"),
            "RequestBackground",
            &("", options),
        )
        .await
        .map_err(|e| e.to_string())?;
    tracing::info!(on, "asked the Background portal to start at login");
    Ok(())
}

/// Whether the app starts at login. Read from the entry itself, so removing
/// it in the desktop's startup settings shows here too.
pub fn starts_at_login() -> bool {
    autostart_path().is_some_and(|p| p.exists())
}

/// Adds or removes the autostart entry. In a Flatpak the entry stays in
/// the sandbox and only records the choice; call
/// [`request_portal_autostart`] too.
pub fn set_start_at_login(on: bool) -> std::io::Result<()> {
    let Some(path) = autostart_path() else {
        return Ok(());
    };
    if !on {
        return match std::fs::remove_file(&path) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&path, autostart_entry(&executable()))
}

/// The installed command when it is the one running, else this binary's
/// full path (a development build).
fn executable() -> String {
    let exe = std::env::current_exe().ok();
    let installed = exe
        .as_deref()
        .is_some_and(|p| p.starts_with("/usr") || p.starts_with("/app"));
    match exe {
        Some(path) if !installed => path.display().to_string(),
        _ => "cosmic-ext-postnova".to_owned(),
    }
}

fn autostart_entry(exec: &str) -> String {
    // Exec quoting rules of the Desktop Entry spec.
    let exec = if exec.contains([' ', '"', '\\', '$', '`']) {
        let escaped: String = exec
            .chars()
            .flat_map(|c| {
                let escape = matches!(c, '"' | '`' | '$' | '\\');
                escape.then_some('\\').into_iter().chain([c])
            })
            .collect();
        format!("\"{escaped}\"")
    } else {
        exec.to_owned()
    };
    format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name={name}\n\
         Comment={comment}\n\
         Exec={exec} {FLAG}\n\
         Icon={APP_ID}\n\
         Terminal=false\n\
         NoDisplay=true\n\
         X-GNOME-Autostart-enabled=true\n",
        name = crate::fl!("app-title"),
        comment = crate::fl!("autostart-comment"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autostart_entry_starts_hidden() {
        let entry = autostart_entry("/usr/bin/cosmic-ext-postnova");
        assert!(entry.contains("\nExec=/usr/bin/cosmic-ext-postnova --background\n"));
        assert!(entry.contains("\nNoDisplay=true\n"));
    }

    #[test]
    fn autostart_paths_with_spaces_are_quoted() {
        let entry = autostart_entry("/home/a b/cosmic-ext-postnova");
        assert!(entry.contains("\nExec=\"/home/a b/cosmic-ext-postnova\" --background\n"));
    }
}
