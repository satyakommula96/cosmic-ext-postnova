# Browser sign-in (OAuth 2.0)

Google and Microsoft accounts sign in through the browser. Each needs a
client ID registered for Postnova. They are read at **run time** from the
environment, or baked in at **build time** from the same variables.

| Variable | Needed for |
|---|---|
| `POSTNOVA_GOOGLE_CLIENT_ID` | Gmail / Google Workspace |
| `POSTNOVA_GOOGLE_CLIENT_SECRET` | Gmail (Google requires it even for desktop apps; it is not secret) |
| `POSTNOVA_MICROSOFT_CLIENT_ID` | Outlook.com / Microsoft 365 |

Without them, Gmail falls back to an app password and Microsoft accounts
cannot be added.

## Google

1. Google Cloud Console → APIs & Services → Credentials → *Create OAuth client ID* → **Desktop app**.
2. OAuth consent screen: add the scope `https://mail.google.com/`. While the
   app is in *Testing*, add your Google account as a test user.
3. Use the client ID and secret above.

## Microsoft

1. Azure portal → App registrations → New registration.
   Supported account types: *personal and organizational accounts*.
2. Authentication → Add a platform → **Mobile and desktop applications** →
   redirect URI `http://localhost`. Allow public client flows.
3. API permissions → *Office 365 Exchange Online* (or "APIs my organization uses")
   → delegated `IMAP.AccessAsUser.All`, `SMTP.Send`, plus `offline_access`.

## Other servers

For servers with their own OAuth (e.g. Stalwart), pick *Sign in with → Browser*
in the account form and fill in the authorization URL, token URL, client ID
and scopes under *Server settings*.

## How it works

Authorization-code flow with PKCE and a one-shot loopback redirect on
`127.0.0.1` (RFC 8252). Tokens are stored in the desktop keyring and the
access token is refreshed automatically before it expires.

The names used before the rename (`COSMIC_MAIL_GOOGLE_CLIENT_ID` and so on) still work.
