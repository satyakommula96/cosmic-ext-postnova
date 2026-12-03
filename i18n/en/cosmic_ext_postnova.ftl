app-title = Postnova
app-comment = Read and send email
app-keywords = Email;Mail;IMAP;SMTP;
applet-comment = Unread mail in the panel
applet-keywords = COSMIC;Applet;Mail;Email;Unread;
app-title-unread = Postnova ({ $count })
all-inboxes = All Inboxes
no-messages = No messages
select-message = Select a message to read it
from = From
to = To
mark-read = Mark as read
mark-unread = Mark as unread
reply = Reply
compose = New message
folder-inbox = Inbox
folder-drafts = Drafts
folder-sent = Sent
folder-archive = Archive
folder-junk = Junk
folder-trash = Trash
flag = Star
unflag = Unstar
refresh = Check for new mail
add-account = Add account
welcome = Welcome to Postnova
welcome-body = Add an email account to get started.
loading = Loading…
syncing = Syncing…
attachments = Attachments
your-name = Your name
email-address = Email address
password = Password
server-settings = Server settings
hide-server-settings = Hide server settings
incoming-imap = Incoming mail (IMAP)
outgoing-smtp = Outgoing mail (SMTP)
server = Server
port = Port
security = Security
username = User name
security-tls = SSL/TLS
security-starttls = STARTTLS
security-none = None (unencrypted)
connect = Connect
connecting = Connecting…
cancel = Cancel
error-email = Enter a valid email address.
error-password = Enter your password.
error-port = Ports must be numbers between 1 and 65535.
error-host = Enter a server name.
storage-error = Could not open the mail database: { $error }
lookup-searching = Looking up server settings…
lookup-found = Found settings for { $provider }.
lookup-found-domain = Found settings published by your provider.
lookup-hosted = Your mail is hosted by { $host }; using its settings.
lookup-dns = Found settings in your domain's DNS records.
lookup-probe = Found servers that accept connections; check them below.
lookup-guess = Could not find settings automatically. Please check the servers below.
lookup-oauth-only = This provider only allows signing in through its website. That is coming soon; password sign-in will likely be refused.
open = Open
new-messages = { $count } new messages
archive = Archive
junk = Junk
not-junk = Not junk
delete = Delete
delete-forever = Delete forever
move-to-inbox = Move to Inbox
remove = Remove
remove-account = Remove account…
remove-account-title = Remove this account?
remove-account-body = { $email } and its downloaded mail will be removed from this computer. Mail on the server is not affected.
no-subject = (no subject)
sign-in-method = Sign in with
sign-in-password = Password
sign-in-browser = Browser (OAuth)
sign-in-with = Sign in with { $provider }
sign-in-in-browser = Sign in in browser
waiting-for-browser = Waiting for browser sign-in…
oauth-settings = Sign-in (OAuth 2.0)
oauth-auth-url = Authorization URL
oauth-token-url = Token URL
oauth-client-id = Client ID
oauth-scopes = Scopes
error-oauth = Enter the sign-in URLs (https) and a client ID.
conversation-count = { $count } messages
cc = Cc
bcc = Bcc
cc-bcc = Cc/Bcc
subject = Subject
recipients = Recipients, separated by commas
write-message = Write your message…
send = Send
sending = Sending…
discard = Discard
new-message = New message
reply-all = Reply all
forward = Forward
replying = Reply
forwarding = Forward
message-sent = Message sent
sending-soon = Sending…
send-undone = Sending cancelled
error-address = { $field }: “{ $value }” is not a valid address.
error-no-recipients = Add at least one recipient.
error-no-account = Add an account first.
settings = Settings
notifications = Notifications
show-notifications = Show notifications for new mail
notification-sound = Play a sound for new mail
notify-folders = Notify for other folders
notify-folder-in-account = { $folder } ({ $account })
background = Background
run-in-background = Keep checking for mail after the window is closed
start-at-login = Start in the background at login
autostart-comment = Checks for new mail in the background
background-hint-title = Postnova is still running
background-hint-body = You will still be notified of new mail. To stop, open it and choose Quit in the menu (Ctrl+Q), or turn this off in Settings.
quit = Quit
quit-app = Quit Postnova (stops checking for mail)
search-placeholder = Search mail
search-help-fields = Search a header (quote names: from:"Ada Lovelace")
search-help-state = Search with files, unread or starred
search-help-when = Search by date (YYYY-MM-DD) or folder
search-help-words = Leave out a word, or search an exact phrase
no-results = No messages match your search
find-folder = Find folder
all-accounts = All accounts
accounts = Accounts
starred = Starred
close = Close
previous = Previous
next = Next
show-sidebar = Show folders
hide-sidebar = Hide folders
code-copied = Code copied
appearance = Appearance
compact-list = Compact full-width list
rendering = Rendering…
render-failed = This message could not be rendered ({ $error }). Showing the simple view.
remote-blocked = { $count ->
    [one] 1 remote image was blocked to protect your privacy.
   *[other] { $count } remote images were blocked to protect your privacy.
}
load-images = Load images
simple-view = Simple view
original-view = Original view
page-truncated = This message is very long and was cut off. Use the simple view to read all of it.
me = me
to-list = to { $names }
to-list-more = to { $names } and { $count ->
    [one] 1 other
   *[other] { $count } others
}
details = Details
hide-details = Hide details
show-original = Show original
chat-view = Chat-style conversations
filter = Filter
filter-all = All
filter-unread = Unread
always-from = Always from { $who }
remote-images = Remote images
trusted-senders = { $count ->
    [0] No senders are trusted to load images
    [one] 1 sender or domain loads images automatically
   *[other] { $count } senders and domains load images automatically
}
forget-all = Forget all
save-draft = Save draft
saving = Saving…
draft-saved = Draft saved
draft-saved-at = Saved { $time }
draft-unsaved = Unsaved changes
edit-draft = Edit draft
paragraph-normal = Paragraph
heading-1 = Heading 1
heading-2 = Heading 2
heading-3 = Heading 3
bold = Bold
italic = Italic
underline = Underline
strikethrough = Strikethrough
code = Code
bullet-list = Bulleted list
numbered-list = Numbered list
quote = Quote
outdent = Remove list or quote
insert-link = Insert link
emoji = Emoji
preview = Preview
edit = Edit
attach-files = Attach files
attachments-too-large = “{ $name }” was not attached: attachments are limited to 25 MB in total.
file-picker-failed = The file picker could not be opened ({ $error }).
file-read-failed = Could not read “{ $name }” ({ $error }).
fit-width = Fit width
actual-size = 100%
show-quoted = - Show quoted text -
hide-quoted = - Hide quoted text -
save-as = Save as…
attachment-open-failed = Could not open the attachment ({ $error }).
attachment-save-failed = Could not save the attachment ({ $error }).
keyboard-shortcuts = Keyboard shortcuts
undo = Undo
undo-archived = { $count ->
    [one] Conversation archived
   *[other] { $count } conversations archived
}
undo-junk = { $count ->
    [one] Moved to Junk
   *[other] { $count } conversations moved to Junk
}
undo-moved = { $count ->
    [one] Conversation moved
   *[other] { $count } conversations moved
}
undo-deleted = { $count ->
    [one] Conversation deleted
   *[other] { $count } conversations deleted
}
mark-all-read = Mark all as read
undo-marked-read = { $count ->
    [one] Conversation marked as read
   *[other] { $count } conversations marked as read
}
picked-count = { $count } selected
select-all = Select all
clear-selection = Clear selection
move-to = Move to…
signature = Signature
signature-placeholder = Your name, title, phone… (added below new messages and replies)
signature-saved = Signature saved
account = Account
save = Save
unsubscribe = Unsubscribe
unsubscribed = Unsubscribed
unsubscribe-title = Unsubscribe from { $sender }?
unsubscribe-body = The sender will be asked to stop sending you these emails. It can take a few days to take effect.
unsubscribe-failed = Could not unsubscribe ({ $error }).
search-server = Search on server
searching-server = Searching the server…
server-search-none = Nothing more found on the server
server-search-found = { $count ->
    [one] 1 more message found on the server
   *[other] { $count } more messages found on the server
}
server-search-failed = Server search failed ({ $error }).
select-text = Select text
select-text-hint = Select with the mouse or Ctrl+A, then copy with Ctrl+C.
copy-all = Copy all
text-copied = Text copied
copy-selection = Copy selected text
link-copied = Link copied
done = Done
edit-account = Edit account
account-label = Account name (e.g. Work)
account-color = Colour
new-password = New password (leave empty to keep)
account-saved = Account saved
replied = Replied
has-attachments = Has attachments
select-messages = Select messages
email-theme = Email colours
email-theme-original = Original
email-theme-dark = Dark
email-theme-match = Match app theme
sender-logos = Sender logos
sender-logos-hint = Downloads icons from senders' websites, which can tell them you read mail.
older-messages = { $count ->
    [one] 1 older message
   *[other] { $count } older messages
}
quoted-message = Quoted message
quoted-with-formatting = Quoted message, sent with its original formatting
remove-quote = Remove
invite-untitled = Meeting
invite-where = Where: { $place }
invite-organizer = Organizer: { $name }
invite-accept = Accept
invite-maybe = Maybe
invite-decline = Decline
invite-sending = Sending your answer…
invite-you-accepted = You accepted.
invite-you-maybe = You said maybe.
invite-you-declined = You declined.
invite-cancelled = This meeting was cancelled.
invite-they-accepted = { $name } accepted.
invite-they-maybe = { $name } said maybe.
invite-they-declined = { $name } declined.
invite-they-replied = { $name } replied.
invite-all-day = { $day }, all day
invite-days = { $first } – { $last }
invite-their-time = { $time } (the organizer's time zone)
invite-someone = The invitee
invite-subject-accepted = Accepted: { $title }
invite-subject-maybe = Tentative: { $title }
invite-subject-declined = Declined: { $title }
invite-text-accepted = { $name } has accepted this invitation.
invite-text-maybe = { $name } might attend.
invite-text-declined = { $name } has declined this invitation.
invite-answer-sent = Answer sent
send-later = Send later
send-later-placeholder = YYYY-MM-DD HH:MM
schedule = Schedule
send-in-hour = In 1 hour
send-tomorrow = Tomorrow morning
send-monday = Monday morning
edit-scheduled = Edit message
outbox = Outbox
outbox-empty = Nothing waiting to be sent.
outbox-sends-at = Sends { $when }
outbox-waiting = Waiting to send: { $error }
outbox-to = To: { $who }
outbox-no-subject = (no subject)
send-now = Send now
scheduled-for = Scheduled for { $when }
scheduled-sent = Scheduled message sent: { $subject }
sent-when-online = No connection: the message is in the Outbox and will be sent when you are back online.
pop-out = Open in a separate window
composer-window = Write messages in a separate window
sign = Sign
encrypt = Encrypt
openpgp = OpenPGP
smime = S/MIME
draft-not-saved-encrypted = Drafts of encrypted messages are not saved to the server.
secure-opening = Checking the signature or decrypting…
secure-failed = Could not open this message: { $error }
secure-encrypted = Encrypted: only you and the other recipients can read it.
secure-signed = Signed by { $signer }
secure-signed-trusted = Signed by { $signer } (key verified)
secure-signed-other = Signed by { $signer }, not by the sender
secure-bad = The signature does not match: the message was changed or forged.
secure-expired = Signed by { $signer }, but the key has expired or was revoked.
secure-no-key = Signed, but the signer's key ({ $key }) is not in your keyring.
secure-check-failed = The signature could not be checked: { $error }
sign-or-encrypt = Sign or encrypt
keys-checking = Checking keys…
keys-no-gpg = { $program } is not installed, so messages cannot be signed or encrypted here.
keys-no-own-secret = You have no key of your own for { $email }, so the message cannot be signed. Create one in a key manager such as Kleopatra or Seahorse (or run: gpg --quick-generate-key { $email }), or import yours.
keys-no-own-public = Your own key for { $email } is missing, so you could not read the copy kept in Sent. Create or import a key for this address.
keys-missing = No key for { $emails }: they could not read an encrypted message. Import their public key, or send without encryption.
keys-ok = Keys found for everyone.
import-key = Import key…
import-key-attachment = Import key
import-key-title = Import an OpenPGP key or S/MIME certificate
encryption-keys = Encryption keys
encryption-keys-hint = Import your own key to sign mail, and other people's public keys to encrypt to them. Keys in GnuPG, Kleopatra or Seahorse are used too.
key-imported = { $secret ->
    [0] Imported the key for { $addresses }
   *[other] Imported your key for { $addresses }: you can now sign mail
}
key-unchanged = The key for { $addresses } was already imported
key-import-failed = Could not import the key: { $error }
search-results = Search results
unread-count = { $count ->
    [one] 1 unread
   *[other] { $count } unread
}
menu-open = Open
menu-open-in-tab = Open in new tab
menu-copy-address = Copy sender's address
menu-write-to = Write to sender
menu-star = Star
menu-unstar = Unstar
address-copied = Address copied
copy-all-addresses = Copy all addresses
shortcut-move-to-inbox = Move to Inbox
shortcut-folders = Go to Inbox, Sent, Archive, Junk, Trash, Drafts
shortcut-close-message = Close the open message
shortcut-while-writing = While writing a message
menu = Menu
about = About
about-comments = A mail client for the COSMIC™ desktop: push mail, a built-in HTML renderer without JavaScript, encryption and calendar invitations.
about-repository = Source code
about-report-issue = Report an issue
about-releases = Releases
show-dark = Show this message dark
show-light = Show this message light
full-history = Download all older mail
full-history-hint = So search and the list reach back further (not Junk or Trash).
full-history-progress = Downloading older mail: { $folder }, { $have } of { $total }
settings-general = General
settings-privacy = Mail & privacy
privacy = Privacy
notify-folders-count = { $on } of { $all } folders notify
reply-placeholder = Reply to everyone…
offline-title = You're offline
offline-retrying = Can't reach the mail server. Trying again automatically.
offline-outbox = { $count ->
    [one] 1 message in the Outbox will be sent when you're back online.
   *[other] { $count } messages in the Outbox will be sent when you're back online.
}
retry-now = Retry now
delete-folder-title = Delete “{ $name }”?
delete-folder-body = The folder and the mail in it are deleted on the server. This cannot be undone.
delete-label-body = The label is removed in Gmail. Its mail stays in All Mail and keeps any other labels.
folder-deleting = Deleting “{ $name }”… Large Gmail labels can take a few minutes.
folder-deleted = Deleted “{ $name }”
folder-delete-failed = Could not delete “{ $name }”: { $error }
