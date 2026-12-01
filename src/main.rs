// SPDX-License-Identifier: GPL-3.0-only

mod app;
mod i18n;
mod logging;
mod logos;
mod notifications;
mod pages;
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

    let settings = cosmic::app::Settings::default()
        .size(cosmic::iced::Size::new(1200.0, 800.0))
        .size_limits(
            cosmic::iced::Limits::NONE
                .min_width(480.0)
                .min_height(360.0),
        );

    cosmic::app::run::<app::App>(settings, ())
}
