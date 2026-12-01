# COSMIC Mail roadmap

Linux (COSMIC) first; Windows and macOS later. Written from scratch in Rust.

## Stack

| Area | Choice |
| --- | --- |
| UI | libcosmic (iced); a separate libcosmic panel applet for the unread count |
| Protocols | `async-imap` (with IDLE), `lettre` (SMTP and message building), `mail-parser` |
| Storage | `rusqlite` + FTS5; settings as JSON in `~/.config/cosmic-mail` |
| Auth | OAuth 2.0 with a loopback redirect (Google, Microsoft, custom); Secret Service via `keyring` |
| HTML mail | Blitz (`blitz-dom`, `blitz-html`, `blitz-paint`) → `vello_cpu` raster → iced images, painted in strips, first screen first; no WebView, no scripts, remote content blocked until allowed |
| Composer | Markdown in a text editor, sent as plain text plus HTML (`pulldown-cmark`) |
| Calendar | Own iCalendar / iTIP code for invitations (time zones from the invitation's VTIMEZONE) |
| Desktop | D-Bus via `zbus`: single instance, launcher badge, logind wake-up; XDG autostart |
| Contacts | Collected from mail; CardDAV (`reqwest` + `quick-xml`) planned |
| Crypto | GnuPG: `gpg` (OpenPGP) and `gpgsm` (S/MIME) processes |
| i18n | Fluent |

## Phases

| # | Phase | Scope | Status |
| --- | --- | --- | --- |
| 0 | Bootstrap | Workspace, app skeleton, three-pane layout on sample data, CI, desktop file | ✅ |
| 0.5 | Core | Accounts + keyring, automatic server lookup, IMAP sync into SQLite (CONDSTORE quick sync, parallel folders, session pool), IDLE push, bodies + prefetch, read/flag/move/archive/junk/delete, SMTP + save to Sent, OAuth 2.0 (Google, Microsoft, custom), conversations | ✅ |
| 1 | Read-only UI | Real accounts in the sidebar, message list, plain-text reader, add-account form, core events → iced `Subscription`, sync every 5 min | ✅ |
| 2 | Reader + actions | Rust-native HTML+CSS renderer (Blitz) with progressive painting and the next message rendered ahead, dark mode, remote images blocked until allowed (per message, sender or domain), conversations, cards, archive/junk/delete/move, undo for list actions and Mark all as read | ✅ |
| 3 | Search, notifications, keyboard | Local + IMAP search with operators (`from:` `to:` `subject:` `has:attachment` `is:` `before:` `after:` `in:` `-word` `"phrases"`); notifications that open the message, with Reply / Mark as read / Archive and per-folder choice; sync on resume (logind); vim-style shortcuts | ✅ |
| 4 | Composer | Separate window (optional), recipient chips with autocomplete, attachments, Markdown formatting toolbar, signatures, reply/forward quoting, drafts, undo send, send later, offline outbox, `mailto:` links | ✅ — a WYSIWYG editor would replace Markdown later |
| 5 | Security | Through GnuPG (`gpg`, `gpgsm`: the user's keys, smartcards and passphrase prompt): PGP/MIME and S/MIME signing, encryption (to every recipient and the sender), signature checks with a banner, decryption on opening (kept in memory only), inline PGP; replies to encrypted mail are encrypted; drafts of encrypted mail are not saved to the server (they live only in the open composer) | ✅ — key lookup (WKD/HKP) and in-app key import to come |
| 6 | Polish | Settings drawer, custom OAuth endpoints, running in the background with login start, unread count in the window title, launcher badge and a panel applet, calendar invitations (Accept / Maybe / Decline) | 🚧 — CardDAV contacts and a full calendar to come |

## Quality

- CI: format, clippy (`-D warnings`), tests and a release build on every push; a Debian package
  per push to `main`; test coverage (`cargo llvm-cov`) summarised on each run.
- Renderer changes are checked against real cached mail with
  `cargo run --release -p mail-render --example render_cached` (timings and pixel checksums).

## Risks

- **Rich-text editing**: iced has no rich-text editor; the composer uses Markdown until one is
  built on `cosmic-text`.
- **HTML view**: text in a rasterised Blitz page cannot be selected; the simple view (plain
  blocks) is offered for copying text.
- **COSMIC dock badges**: the dock does not show launcher counts yet
  ([pop-os/cosmic-applets#1563](https://github.com/pop-os/cosmic-applets/issues/1563)); the
  applet and the window title carry the count meanwhile.
