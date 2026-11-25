# COSMIC Mail roadmap

Linux (COSMIC) first; Windows and macOS later. Written from scratch in Rust.

## Stack

| Area | Choice |
| --- | --- |
| UI | libcosmic (iced) |
| Protocols | `async-imap` (with IDLE), `lettre` (SMTP), `mail-parser`, `mail-builder` |
| Storage | `rusqlite` + FTS5 |
| Auth | `oauth2` with loopback redirect; Secret Service via `keyring` |
| HTML mail | Blitz (`blitz-dom`, `blitz-html`) → CPU raster → iced image; `ammonia` sanitising |
| Rich-text composer | Custom widget on `cosmic-text` styled spans, exporting HTML + plain text |
| Contacts | CardDAV (`reqwest` + `quick-xml`) |
| Crypto | `sequoia-openpgp`; RustCrypto `cms` / `p12` for S/MIME |
| Config / i18n | `cosmic-config`, Fluent |

## Phases

| # | Phase | Scope | Status |
| --- | --- | --- | --- |
| 0 | Bootstrap | Workspace, app skeleton, three-pane layout on sample data, CI, desktop file | ✅ |
| 0.5 | Core | Accounts + keyring, automatic server lookup, IMAP sync into SQLite (CONDSTORE quick sync, parallel folders, session pool), IDLE push, bodies + prefetch, read/flag/move/archive/junk/delete, SMTP + save to Sent, OAuth 2.0 (Google, Microsoft, custom), conversations | ✅ |
| 1 | Read-only UI | ✅ real accounts in the sidebar, message list, plain-text reader, add-account form, core events → iced `Subscription`, sync every 5 min | ✅ |
| 2 | Reader + actions | ✅ native themed HTML reader, conversations, cards, archive/junk/delete. **Next:** Rust-native HTML+CSS renderer (Blitz, no WebView, no scripts), remote images blocked until allowed, undo | 🚧 |
| 3 | Search, notifications, keyboard | Local + IMAP search, notifications that open the message, sync on resume (logind), vim-style shortcuts | |
| 4 | Composer | Separate window, recipient autocomplete, attachments, rich editor, signatures, reply/forward quoting, drafts, outbox | |
| 5 | Security | PGP (sign/encrypt/verify, WKD/HKP), S/MIME (PKCS#12 import, sign/encrypt) | |
| 6 | Polish | Settings pages, custom OAuth endpoints, unread-count panel applet, calendar/contacts | |

## Risks

- **Rich-text editor**: iced has none; we build one on `cosmic-text`.
- **HTML view**: input, text selection and HiDPI on a rasterised Blitz page need early prototyping.
