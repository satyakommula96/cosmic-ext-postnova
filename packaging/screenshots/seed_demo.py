#!/usr/bin/env python3
# SPDX-License-Identifier: GPL-3.0-only
"""Fills a GreenMail mailbox with realistic, fictional mail for screenshots.

    docker run -d --rm --name cm-greenmail -p 3025:3025 -p 3143:3143 \
      -e GREENMAIL_OPTS='-Dgreenmail.setup.test.all -Dgreenmail.hostname=0.0.0.0 -Dgreenmail.users=alex:demo@example.com' \
      greenmail/standalone:2.1.2
    python3 packaging/screenshots/seed_demo.py

Every person, company and address here is made up.
"""

import imaplib
import struct
import zlib
from datetime import datetime, timedelta, timezone
from email.message import EmailMessage
from email.utils import format_datetime, make_msgid, parsedate_to_datetime

HOST, PORT, USER, PASSWORD = "127.0.0.1", 3143, "alex", "demo"
ME = ("Alex Morgan", "alex@example.com")
NOW = datetime.now(timezone.utc).replace(second=0, microsecond=0)


def png(width, height, top, bottom):
    """A vertical gradient PNG (no image library needed)."""
    rows = b""
    for y in range(height):
        t = y / max(height - 1, 1)
        pixel = bytes(round(a + (b - a) * t) for a, b in zip(top, bottom))
        rows += b"\x00" + pixel * width

    def chunk(kind, data):
        body = kind + data
        return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    return (b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header)
            + chunk(b"IDAT", zlib.compress(rows, 9)) + chunk(b"IEND", b""))


def pdf(text):
    """A one-page PDF with a line of text."""
    stream = f"BT /F1 18 Tf 72 720 Td ({text}) Tj ET".encode()
    objects = [
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R "
        b"/Resources << /Font << /F1 5 0 R >> >> >>",
        b"<< /Length %d >>\nstream\n" % len(stream) + stream + b"\nendstream",
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>",
    ]
    out, offsets = b"%PDF-1.4\n", []
    for i, body in enumerate(objects, 1):
        offsets.append(len(out))
        out += b"%d 0 obj\n" % i + body + b"\nendobj\n"
    xref = len(out)
    out += b"xref\n0 %d\n0000000000 65535 f \n" % (len(objects) + 1)
    out += b"".join(b"%010d 00000 n \n" % o for o in offsets)
    out += b"trailer\n<< /Size %d /Root 1 0 R >>\nstartxref\n%d\n%%%%EOF\n" % (len(objects) + 1, xref)
    return out


def message(sender, subject, text, ago, to=ME, html=None, reply_to=None, cc=()):
    m = EmailMessage()
    m["From"] = f"{sender[0]} <{sender[1]}>"
    m["To"] = f"{to[0]} <{to[1]}>"
    if cc:
        m["Cc"] = ", ".join(f"{n} <{a}>" for n, a in cc)
    m["Subject"] = subject
    m["Date"] = format_datetime(NOW - ago)
    m["Message-ID"] = make_msgid(domain=sender[1].split("@")[1])
    if reply_to is not None:
        m["In-Reply-To"] = reply_to["Message-ID"]
        m["References"] = " ".join(filter(None, [reply_to.get("References"), reply_to["Message-ID"]]))
    m.set_content(text)
    if html:
        m.add_alternative(html, subtype="html")
    return m


PRIYA = ("Priya Raman", "priya@lumenworks.example")
MARCO = ("Marco Bellini", "marco@lumenworks.example")
LENA = ("Lena Okafor", "lena@lumenworks.example")
SAM = ("Sam Lee", "sam.lee@example.net")
JONAS = ("Jonas Weber", "jonas@fernweh-travel.example")
NORTHWIND = ("Northwind Hosting", "billing@northwind-hosting.example")
DIGEST = ("The Orbit Digest", "hello@orbit-digest.example")
BUILD = ("Build Bot", "ci@lumenworks.example")

inbox = []  # (message, flags)

roadmap = message(PRIYA, "Q1 roadmap review",
    "Hi Alex,\n\nAttached is the draft roadmap for Q1. The big items are offline sync, "
    "the new onboarding flow and the accessibility pass.\n\nCould you look at the "
    "timeline for offline sync before Thursday? I think we may need an extra week.\n\n"
    "Thanks,\nPriya", timedelta(days=1, hours=5))
roadmap.add_attachment(pdf("Q1 Roadmap - draft"), maintype="application",
                       subtype="pdf", filename="Q1 roadmap (draft).pdf")
inbox.append((roadmap, r"(\Seen)"))
marco = message(MARCO, "Re: Q1 roadmap review",
    "Agreed on the extra week. Offline sync touches the storage layer, and I'd rather "
    "we land the migration tests first.\n\nI can pair with Alex on Tuesday.\n\n— Marco",
    timedelta(days=1, hours=2), reply_to=roadmap, cc=(PRIYA,))
inbox.append((marco, r"(\Seen)"))
priya2 = message(PRIYA, "Re: Q1 roadmap review",
    "Perfect, thank you both! I've moved offline sync to week 6 and booked Tuesday "
    "afternoon for the pairing session.\n\nPriya", timedelta(hours=3), reply_to=marco)
inbox.append((priya2, "()"))

invite = message(LENA, "Invitation: Design review — Thursday 10:00",
    "Hi Alex,\n\nLet's walk through the new compose window and the settings layout.\n\n"
    "Lena", timedelta(hours=6))
# Next Thursday, 10:00 local time (as the subject says).
local = datetime.now().astimezone()
days = (3 - local.weekday()) % 7 or 7
start = (local + timedelta(days=days)).replace(hour=10, minute=0, second=0, microsecond=0)
start = start.astimezone(timezone.utc)
fmt = "%Y%m%dT%H%M%SZ"
ics = (
    "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nPRODID:-//Demo//EN\r\nMETHOD:REQUEST\r\n"
    "BEGIN:VEVENT\r\nUID:design-review-demo@lumenworks.example\r\n"
    f"DTSTAMP:{NOW.strftime(fmt)}\r\nDTSTART:{start.strftime(fmt)}\r\n"
    f"DTEND:{(start + timedelta(hours=1)).strftime(fmt)}\r\n"
    "SUMMARY:Design review\r\nLOCATION:Room Andromeda / video call\r\n"
    "ORGANIZER;CN=Lena Okafor:mailto:lena@lumenworks.example\r\n"
    "ATTENDEE;CN=Alex Morgan;PARTSTAT=NEEDS-ACTION;RSVP=TRUE:mailto:alex@example.com\r\n"
    "END:VEVENT\r\nEND:VCALENDAR\r\n")
invite.add_attachment(ics.encode(), maintype="text", subtype="calendar",
                      params={"method": "REQUEST"}, filename="invite.ics")
inbox.append((invite, "()"))

inbox.append((message(SAM, "Lunch tomorrow? 🌮",
    "Hey! The new taco place on 5th street finally opened. Tomorrow at 12:30?\n\nSam",
    timedelta(minutes=40)), "()"))

photos = message(JONAS, "Photos from the mountain trip",
    "Hi Alex,\n\nHere are the photos from the trip, and the itinerary for next time. "
    "The sunrise from the ridge was unreal.\n\nCheers,\nJonas", timedelta(days=2, hours=1))
photos.add_attachment(png(320, 200, (255, 169, 77), (110, 86, 232)), maintype="image",
                      subtype="png", filename="sunrise-ridge.png")
photos.add_attachment(png(320, 200, (195, 206, 247), (40, 60, 120)), maintype="image",
                      subtype="png", filename="lake-camp.png")
inbox.append((photos, r"(\Seen \Flagged)"))

inbox.append((message(NORTHWIND, "Your invoice #2048 is ready",
    "Hello Alex,\n\nYour invoice for November is ready: 12.00 EUR for the Starter plan.\n"
    "It will be charged to the card ending in 4242 on December 5.\n\nNorthwind Hosting",
    timedelta(days=3)), r"(\Seen)"))

newsletter_html = """<html><body style="margin:0;background:#f4f5fb;font-family:sans-serif">
<table width="100%" cellpadding="0" cellspacing="0"><tr><td align="center">
<table width="560" cellpadding="0" cellspacing="0" style="background:#ffffff;border-radius:12px;margin:24px 0">
<tr><td style="background:#6e56e8;color:#fff;padding:28px 32px;border-radius:12px 12px 0 0">
<div style="font-size:13px;opacity:.85">ISSUE 42</div>
<div style="font-size:26px;font-weight:bold">The Orbit Digest</div></td></tr>
<tr><td style="padding:24px 32px;color:#222;line-height:1.5">
<h2 style="margin:0 0 8px;font-size:19px">Why small tools win</h2>
<p style="margin:0 0 16px">This week we look at apps that do one thing well, start instantly and
stay out of the way — and what that means for your desktop.</p>
<h2 style="margin:0 0 8px;font-size:19px">Five keyboard shortcuts worth learning</h2>
<p style="margin:0 0 20px">From tiling windows to quick search: small habits that add up to hours.</p>
<a href="https://orbit-digest.example/42" style="background:#ffa94d;color:#222;padding:10px 18px;
border-radius:8px;text-decoration:none;font-weight:bold">Read the issue</a>
</td></tr><tr><td style="padding:16px 32px;color:#888;font-size:12px">
You get this because you subscribed at orbit-digest.example.</td></tr>
</table></td></tr></table></body></html>"""
inbox.append((message(DIGEST, "Issue 42: Why small tools win",
    "Why small tools win — and five keyboard shortcuts worth learning.",
    timedelta(hours=9), html=newsletter_html), "()"))

inbox.append((message(BUILD, "✅ main passed: Faster message rendering (#128)",
    "All checks passed on main.\n\nLint: passed\nTests: 312 passed\nBuild: passed",
    timedelta(hours=1, minutes=10)), r"(\Seen)"))

inbox.append((message(LENA, "Mockups for the settings page",
    "Alex, here are the updated mockups with the tabs we discussed. Fewer toggles on "
    "the first screen, and the advanced options moved into their own section.\n\nLena",
    timedelta(days=4, hours=3)), r"(\Seen)"))

sent = [
    message(ME, "Re: Lunch tomorrow? 🌮", "Count me in! See you at 12:30.",
            timedelta(minutes=20), to=SAM),
    message(ME, "Draft timeline for offline sync",
            "Priya, Marco — here's my estimate: storage migration in week 5, sync engine in "
            "week 6, polish in week 7.", timedelta(days=1), to=PRIYA),
]


def main():
    imap = imaplib.IMAP4(HOST, PORT)
    imap.login(USER, PASSWORD)
    for folder in ("Sent", "Drafts", "Trash", "Archive"):
        imap.create(folder)
    for folder, items in (("INBOX", inbox), ("Sent", [(m, r"(\Seen)") for m in sent])):
        for msg, flags in items:
            date = imaplib.Time2Internaldate(parsedate_to_datetime(msg["Date"]))
            imap.append(folder, flags, date, msg.as_bytes())
    imap.logout()
    print(f"seeded {len(inbox)} inbox and {len(sent)} sent messages for {ME[1]}")


if __name__ == "__main__":
    main()
