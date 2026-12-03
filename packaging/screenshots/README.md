# Screenshots

The store screenshots in `resources/screenshots/` come from a demo mailbox
(fictional people and companies) on a local GreenMail server, never from
real mail. To make them again:

```sh
docker run -d --rm --name cm-greenmail -p 3025:3025 -p 3143:3143 \
  -e GREENMAIL_OPTS='-Dgreenmail.setup.test.all -Dgreenmail.hostname=0.0.0.0 -Dgreenmail.users=alex:demo@example.com' \
  greenmail/standalone:2.1.2
python3 packaging/screenshots/seed_demo.py

# A separate profile, with its own keyring entry (required: passwords are
# keyed by account number, so the demo would replace your real account's).
D=$(mktemp -d)
export XDG_DATA_HOME=$D/data XDG_CONFIG_HOME=$D/config XDG_CACHE_HOME=$D/cache \
       XDG_STATE_HOME=$D/state POSTNOVA_KEYRING_SERVICE=io.github.satyakommula96.Postnova.Demo
cargo run -p mail-core --example demo_account
POSTNOVA_SCREENSHOTS=$PWD/resources/screenshots cargo run
```

The app opens each view in turn (`src/screenshots.rs`), saves the window
as a PNG and quits.
