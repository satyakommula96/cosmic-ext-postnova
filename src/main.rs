// SPDX-License-Identifier: GPL-3.0-only

mod app;
mod background;
mod badge;
mod i18n;
mod logging;
mod logos;
mod migrate;
mod notifications;
mod pages;
mod resume;
mod screenshots;
mod settings;
mod shortcuts;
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

    // Data from before the rename to Postnova, moved before anything opens it.
    migrate::run();
    let log = logging::init();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        log = ?log,
        db = %mail_core::service::default_db_path().display(),
        "Postnova starting"
    );

    let requested = i18n_embed::DesktopLanguageRequester::requested_languages();
    i18n::init(&requested);

    // `--background` (login), `--refresh`, `--compose`, `--open <id>`, or a
    // `mailto:` link (the desktop entry's %u).
    let flags = app::Flags::from_args(std::env::args().skip(1));
    let hidden = flags.without_window();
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
    cosmic::app::run_single_instance::<app::App>(settings, flags)
}
