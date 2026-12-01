// SPDX-License-Identifier: GPL-3.0-only

mod app;
mod background;
mod badge;
mod i18n;
mod logging;
mod logos;
mod notifications;
mod pages;
mod resume;
mod settings;
mod sound;

fn main() -> cosmic::iced::Result {
    if std::env::args().any(|a| a == "--test-notification") {
        let requested = i18n_embed::DesktopLanguageRequester::requested_languages();
        i18n::init(&requested);
        if let Err(e) = notifications::test() {
            eprintln!("notification failed: {e}");
            std::process::exit(1);
        }
        return Ok(());
    }

    let log = logging::init();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        log = ?log,
        db = %mail_core::service::default_db_path().display(),
        "COSMIC Mail starting"
    );

    let requested = i18n_embed::DesktopLanguageRequester::requested_languages();
    i18n::init(&requested);

    // Started at login: no window until the app is opened.
    let hidden = std::env::args().any(|a| a == background::FLAG);
    // Opened as the mail handler: `cosmic-mail mailto:…` (the desktop
    // entry's %u).
    let mailto = std::env::args().skip(1).find(|a| {
        a.get(..7)
            .is_some_and(|s| s.eq_ignore_ascii_case("mailto:"))
    });
    let settings = cosmic::app::Settings::default()
        .size(background::WINDOW_SIZE)
        .size_limits(
            cosmic::iced::Limits::NONE
                .min_width(background::MIN_SIZE.width)
                .min_height(background::MIN_SIZE.height),
        )
        // Closing the window decides between quitting and running on.
        .exit_on_close(false)
        .no_main_window(hidden);

    // A second launch shows the running instance's window instead.
    cosmic::app::run_single_instance::<app::App>(settings, app::Flags { hidden, mailto })
}
