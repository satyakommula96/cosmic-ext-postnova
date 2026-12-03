<div align="center">
  <img src="resources/icons/hicolor/scalable/apps/io.github.satyakommula96.Postnova.svg" width="128" height="128" alt="Postnova icon: an envelope in orbit" />
  <h1>Postnova</h1>
  <p><strong>Private, fast email for the COSMIC™ desktop.</strong></p>
  <p>
    Push mail · no JavaScript in your inbox · PGP / S/MIME · calendar invites · send later
  </p>
</div>

A lightweight email client for the [COSMIC™](https://system76.com/cosmic) desktop, built with
[libcosmic](https://github.com/pop-os/libcosmic) (iced) and Rust.

> Postnova is an independent project. It is not affiliated with, endorsed by, or official
> software of System76; COSMIC™ is a trademark of System76, used here only to name the desktop
> Postnova is made for ([trademark policy](https://github.com/pop-os/cosmic-epoch/blob/master/TRADEMARK.md)).
> It was first released as "COSMIC Mail" and renamed to follow that policy; data from it is moved
> over on first start.

> **Status:** in active development and usable day to day: IMAP accounts (password, Google or
> Microsoft sign-in) with push, a native HTML renderer, conversations, search with operators,
> a composer with send later and an offline outbox, calendar invitations, notifications and a
> panel applet, and PGP / S/MIME signing and encryption through GnuPG. See
> [docs/PLAN.md](docs/PLAN.md).

Mail is cached in `~/.local/share/postnova/`; passwords are kept in the desktop keyring.

Closing the window keeps Postnova checking for new mail (turn this off in Settings →
Background, or quit with Ctrl+Q). Launching it again reopens the window. Settings can also add
a login entry that starts it hidden (`cosmic-ext-postnova --background`). The inbox's unread count is
published for docks that read the Unity launcher API. COSMIC's dock doesn't read it yet
([pop-os/cosmic-applets#1563](https://github.com/pop-os/cosmic-applets/issues/1563)), so the
window title carries it, and the **Postnova panel applet** (`cosmic-ext-postnova-applet`, installed with
the package) shows it in the panel: add it in Settings → Desktop → Panel → Applets.

## Debugging

Logs go to the terminal and to `~/.local/state/postnova/postnova.log`
(the previous run is kept as `postnova.log.1`). Passwords and message contents are never logged.

```sh
POSTNOVA_DEBUG=1 cargo run        # detailed logs for Postnova
RUST_LOG=debug cargo run             # everything, including libraries
cargo run -- --test-notification     # check desktop notifications work
```

Test coverage: `just coverage` (needs `cargo install cargo-llvm-cov`) opens an HTML report; CI
shows a summary on each run and uploads `lcov.info` as the `coverage-lcov` artifact.

## Testing against a real server

```sh
docker run -d --rm --name cm-greenmail -p 3025:3025 -p 3143:3143 \
  -e GREENMAIL_OPTS='-Dgreenmail.setup.test.all -Dgreenmail.hostname=0.0.0.0 -Dgreenmail.users=me:secret@localhost' \
  greenmail/standalone:2.1.2
cargo test -p mail-core --test greenmail -- --ignored
```

## Building

System packages (Debian/Ubuntu/Pop!_OS):

```sh
sudo apt install cargo just libxkbcommon-dev libwayland-dev libexpat1-dev libfontconfig-dev libfreetype-dev libdbus-1-dev pkg-config
```

```sh
just run          # build and run (release)
just check        # fmt + clippy + tests
sudo just install # install binary, desktop file, metainfo and icon
```

### Debian package

```sh
just deb                                        # target/debian/cosmic-ext-postnova_<version>_<arch>.deb
sudo apt install ./target/debian/cosmic-ext-postnova_*.deb
sudo apt remove cosmic-ext-postnova                     # uninstall; mail cache and settings stay in ~/.local/share and ~/.config
```

Passwords are stored in the desktop keyring (Secret Service), so a keyring
such as gnome-keyring needs to be running.

## Layout

| Path | What |
| --- | --- |
| `src/` | The COSMIC application: sidebar, message list, reader |
| `crates/mail-core/` | Accounts, sync, storage and sending (UI-independent) |
| `i18n/` | Fluent translations |
| `resources/` | Desktop entries and AppStream metadata (templates; `build.rs` adds translations into `target/xdgen/`), icons |

## License

GPL-3.0-only. See [LICENSE](LICENSE).
