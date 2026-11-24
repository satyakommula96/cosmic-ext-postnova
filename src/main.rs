// SPDX-License-Identifier: GPL-3.0-only

mod app;
mod i18n;
mod pages;

fn main() -> cosmic::iced::Result {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "warn,cosmic_mail=info".into()),
        )
        .init();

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
