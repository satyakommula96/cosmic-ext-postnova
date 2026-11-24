# COSMIC Mail

A lightweight email client for the [COSMIC](https://system76.com/cosmic) desktop, built with
[libcosmic](https://github.com/pop-os/libcosmic) (iced) and Rust.

> **Status:** early development. The UI currently runs against built-in sample data;
> real IMAP/SMTP accounts arrive in Phase 0.5 (see [docs/PLAN.md](docs/PLAN.md)).

## Building

System packages (Debian/Ubuntu/Pop!_OS):

```sh
sudo apt install cargo just libxkbcommon-dev libwayland-dev libexpat1-dev libfontconfig-dev libfreetype-dev pkg-config
```

```sh
just run          # build and run (release)
just check        # fmt + clippy + tests
sudo just install # install binary, desktop file, metainfo and icon
```

## Layout

| Path | What |
|---|---|
| `src/` | The COSMIC application: sidebar, message list, reader |
| `crates/mail-core/` | Accounts, sync, storage and sending (UI-independent) |
| `i18n/` | Fluent translations |
| `res/` | Desktop file, metainfo, icon |

## License

GPL-3.0-only. See [LICENSE](LICENSE).
