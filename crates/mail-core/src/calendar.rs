//! Meeting invitations (iCalendar, RFC 5545) and replies to them (iTIP,
//! RFC 5546): just what an email client needs to show an invite and say
//! yes, maybe or no.

use chrono::{DateTime, Datelike, FixedOffset, Local, NaiveDate, NaiveDateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};

use crate::models::Address;

/// What the invitation asks.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Method {
    /// A new or updated meeting: answer it.
    Request,
    /// The organizer cancelled it.
    Cancel,
    /// An attendee answered (an invitation the user sent).
    Reply,
    /// Anything else (`PUBLISH`: just information).
    Other,
}

/// An attendee's answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PartStat {
    Accepted,
    Tentative,
    Declined,
    NeedsAction,
}

impl PartStat {
    pub fn as_ical(self) -> &'static str {
        match self {
            Self::Accepted => "ACCEPTED",
            Self::Tentative => "TENTATIVE",
            Self::Declined => "DECLINED",
            Self::NeedsAction => "NEEDS-ACTION",
        }
    }

    fn from_ical(s: &str) -> Self {
        match s.to_ascii_uppercase().as_str() {
            "ACCEPTED" => Self::Accepted,
            "TENTATIVE" => Self::Tentative,
            "DECLINED" => Self::Declined,
            _ => Self::NeedsAction,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attendee {
    pub address: Address,
    pub status: PartStat,
}

/// A point in time as the invitation gives it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum When {
    /// An exact moment.
    At(DateTime<Utc>),
    /// A time in a zone the invitation did not describe: shown as given.
    Unzoned(NaiveDateTime),
    /// A whole day.
    Day(NaiveDate),
}

impl When {
    /// In the computer's time zone, when known.
    pub fn local(&self) -> Option<DateTime<Local>> {
        match self {
            Self::At(t) => Some(t.with_timezone(&Local)),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Invite {
    pub method: Method,
    pub uid: String,
    pub sequence: u32,
    pub summary: String,
    pub location: Option<String>,
    pub description: Option<String>,
    pub start: Option<When>,
    pub end: Option<When>,
    pub organizer: Option<Address>,
    pub attendees: Vec<Attendee>,
    /// The ORGANIZER line as received, repeated in replies.
    organizer_line: Option<String>,
    /// DTSTART and DTEND lines and the time zones they use, repeated in
    /// replies so the organizer's calendar matches them up.
    time_lines: Vec<String>,
}

impl Invite {
    /// Reads the first event of an iCalendar object; `None` without one.
    pub fn parse(ics: &str) -> Option<Self> {
        let lines = unfold(ics);
        let method = lines
            .iter()
            .find(|l| l.name == "METHOD")
            .map_or(Method::Other, |l| {
                match l.value.to_ascii_uppercase().as_str() {
                    "REQUEST" => Method::Request,
                    "CANCEL" => Method::Cancel,
                    "REPLY" => Method::Reply,
                    _ => Method::Other,
                }
            });
        let zones = zones(&lines);
        let begin = lines
            .iter()
            .position(|l| l.name == "BEGIN" && l.value.eq_ignore_ascii_case("VEVENT"))?;
        let mut invite = Invite {
            method,
            uid: String::new(),
            sequence: 0,
            summary: String::new(),
            location: None,
            description: None,
            start: None,
            end: None,
            organizer: None,
            attendees: Vec::new(),
            organizer_line: None,
            time_lines: Vec::new(),
        };
        let mut depth = 0;
        let mut used_zones: Vec<String> = Vec::new();
        for line in &lines[begin + 1..] {
            match line.name.as_str() {
                "BEGIN" => depth += 1,
                "END" if depth == 0 => break,
                "END" => depth -= 1,
                // Alarms and other parts inside the event.
                _ if depth > 0 => {}
                "UID" => invite.uid = line.value.clone(),
                "SEQUENCE" => invite.sequence = line.value.trim().parse().unwrap_or(0),
                "SUMMARY" => invite.summary = unescape(&line.value),
                "LOCATION" => {
                    invite.location = Some(unescape(&line.value)).filter(|l| !l.trim().is_empty());
                }
                "DESCRIPTION" => invite.description = Some(unescape(&line.value)),
                "DTSTART" | "DTEND" => {
                    let when = time(line, &zones);
                    if line.name == "DTSTART" {
                        invite.start = when;
                    } else {
                        invite.end = when;
                    }
                    if let Some(tz) = line.param("TZID") {
                        used_zones.push(tz.to_owned());
                    }
                    invite.time_lines.push(line.raw.clone());
                }
                "ORGANIZER" => {
                    invite.organizer = address(line);
                    invite.organizer_line = Some(line.raw.clone());
                }
                "ATTENDEE" => {
                    if let Some(address) = address(line) {
                        invite.attendees.push(Attendee {
                            address,
                            status: PartStat::from_ical(line.param("PARTSTAT").unwrap_or("")),
                        });
                    }
                }
                _ => {}
            }
        }
        // The time zone definitions the times refer to.
        for tz in used_zones {
            if let Some(block) = zone_block(&lines, &tz) {
                invite.time_lines.splice(0..0, block);
            }
        }
        (!invite.uid.is_empty()).then_some(invite)
    }

    /// The attendee entry for one of `addresses` (the user's), if invited.
    pub fn attendee(&self, addresses: &[String]) -> Option<&Attendee> {
        self.attendees.iter().find(|a| {
            addresses
                .iter()
                .any(|m| m.eq_ignore_ascii_case(&a.address.email))
        })
    }

    /// The iTIP REPLY telling the organizer `me` answered `status`.
    pub fn reply(&self, me: &Address, status: PartStat) -> String {
        let stamp = Utc::now().format("%Y%m%dT%H%M%SZ");
        let mut attendee = format!("ATTENDEE;PARTSTAT={}", status.as_ical());
        if let Some(name) = me.name.as_deref().filter(|n| !n.is_empty()) {
            attendee.push_str(&format!(";CN=\"{}\"", name.replace('"', "")));
        }
        attendee.push_str(&format!(":mailto:{}", me.email));
        let mut out = vec![
            "BEGIN:VCALENDAR".to_owned(),
            "PRODID:-//COSMIC Mail//EN".to_owned(),
            "VERSION:2.0".to_owned(),
            "METHOD:REPLY".to_owned(),
        ];
        let (zones, times): (Vec<&String>, Vec<&String>) = self
            .time_lines
            .iter()
            .partition(|l| !l.starts_with("DTSTART") && !l.starts_with("DTEND"));
        out.extend(zones.into_iter().cloned());
        out.push("BEGIN:VEVENT".to_owned());
        out.push(format!("UID:{}", self.uid));
        out.push(format!("SEQUENCE:{}", self.sequence));
        out.push(format!("DTSTAMP:{stamp}"));
        out.extend(times.into_iter().cloned());
        if !self.summary.is_empty() {
            out.push(format!("SUMMARY:{}", escape(&self.summary)));
        }
        if let Some(organizer) = &self.organizer_line {
            out.push(organizer.clone());
        }
        out.push(attendee);
        out.push("END:VEVENT".to_owned());
        out.push("END:VCALENDAR".to_owned());
        out.iter().map(|l| fold(l)).collect::<Vec<_>>().join("\r\n") + "\r\n"
    }
}

/// One content line: name, parameters and value.
#[derive(Debug, Clone)]
struct Line {
    name: String,
    params: Vec<(String, String)>,
    value: String,
    raw: String,
}

impl Line {
    fn param(&self, name: &str) -> Option<&str> {
        self.params
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }
}

/// Joins folded lines and splits each into its parts.
fn unfold(ics: &str) -> Vec<Line> {
    let mut joined: Vec<String> = Vec::new();
    for raw in ics.split('\n') {
        let raw = raw.strip_suffix('\r').unwrap_or(raw);
        match (raw.strip_prefix([' ', '\t']), joined.last_mut()) {
            (Some(rest), Some(last)) => last.push_str(rest),
            _ if raw.is_empty() => {}
            _ => joined.push(raw.to_owned()),
        }
    }
    joined
        .into_iter()
        .filter_map(|raw| split_line(&raw))
        .collect()
}

fn split_line(raw: &str) -> Option<Line> {
    // The value starts at the first colon outside quotes.
    let mut quoted = false;
    let colon = raw.char_indices().find_map(|(i, c)| {
        match c {
            '"' => quoted = !quoted,
            ':' if !quoted => return Some(i),
            _ => {}
        }
        None
    })?;
    let (head, value) = (&raw[..colon], &raw[colon + 1..]);
    let mut parts = head.split(';');
    let name = parts.next()?.trim().to_ascii_uppercase();
    let params = parts
        .filter_map(|p| {
            let (k, v) = p.split_once('=')?;
            Some((
                k.trim().to_ascii_uppercase(),
                v.trim_matches('"').to_owned(),
            ))
        })
        .collect();
    Some(Line {
        name,
        params,
        value: value.to_owned(),
        raw: raw.to_owned(),
    })
}

fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n' | 'N') => out.push('\n'),
                Some(other) => out.push(other),
                None => {}
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace(';', "\\;")
        .replace(',', "\\,")
        .replace('\n', "\\n")
}

/// Folds a line at 75 octets, on character boundaries.
fn fold(line: &str) -> String {
    let mut out = String::with_capacity(line.len() + line.len() / 70 * 3);
    let mut width = 0;
    for c in line.chars() {
        let len = c.len_utf8();
        if width + len > 75 {
            out.push_str("\r\n ");
            width = 1;
        }
        out.push(c);
        width += len;
    }
    out
}

fn address(line: &Line) -> Option<Address> {
    let value = line.value.trim();
    let email = value
        .get(..7)
        .filter(|s| s.eq_ignore_ascii_case("mailto:"))
        .map_or(value, |_| &value[7..]);
    (!email.is_empty()).then(|| Address {
        name: line
            .param("CN")
            .map(str::to_owned)
            .filter(|n| !n.is_empty()),
        email: email.to_owned(),
    })
}

/// A time zone from the invitation's VTIMEZONE: its standard offset and,
/// for zones with summer time, the summer offset and the months it starts
/// and ends in (enough to place meetings; the exact switch day is not
/// worked out).
#[derive(Debug, Clone)]
struct Zone {
    id: String,
    standard: Option<(i32, u32)>,
    daylight: Option<(i32, u32)>,
}

impl Zone {
    fn offset(&self, at: NaiveDateTime) -> Option<FixedOffset> {
        let seconds = match (self.standard, self.daylight) {
            (Some((std, std_month)), Some((dst, dst_month))) => {
                let m = at.month();
                let summer = if dst_month < std_month {
                    (dst_month..std_month).contains(&m)
                } else {
                    m >= dst_month || m < std_month
                };
                if summer { dst } else { std }
            }
            (Some((std, _)), None) => std,
            (None, Some((dst, _))) => dst,
            (None, None) => return None,
        };
        FixedOffset::east_opt(seconds)
    }
}

fn zones(lines: &[Line]) -> Vec<Zone> {
    let mut zones = Vec::new();
    let mut current: Option<Zone> = None;
    let mut part: Option<(bool, Option<i32>, Option<u32>)> = None;
    for line in lines {
        match (line.name.as_str(), line.value.to_ascii_uppercase().as_str()) {
            ("BEGIN", "VTIMEZONE") => {
                current = Some(Zone {
                    id: String::new(),
                    standard: None,
                    daylight: None,
                })
            }
            ("END", "VTIMEZONE") => zones.extend(current.take()),
            ("TZID", _) => {
                if let Some(z) = &mut current {
                    z.id = line.value.clone();
                }
            }
            ("BEGIN", "STANDARD") => part = Some((false, None, None)),
            ("BEGIN", "DAYLIGHT") => part = Some((true, None, None)),
            ("TZOFFSETTO", _) => {
                if let Some(p) = &mut part {
                    p.1 = offset_seconds(&line.value);
                }
            }
            ("DTSTART", _) => {
                if let Some(p) = &mut part {
                    p.2 = NaiveDateTime::parse_from_str(&line.value, "%Y%m%dT%H%M%S")
                        .ok()
                        .map(|t| t.month());
                }
            }
            ("RRULE", _) => {
                // BYMONTH= is the month of the switch.
                if let Some(p) = &mut part
                    && let Some(month) = line
                        .value
                        .split(';')
                        .find_map(|r| r.strip_prefix("BYMONTH="))
                        .and_then(|m| m.parse().ok())
                {
                    p.2 = Some(month);
                }
            }
            ("END", "STANDARD" | "DAYLIGHT") => {
                if let (Some(z), Some((daylight, Some(offset), month))) =
                    (&mut current, part.take())
                {
                    let value = Some((offset, month.unwrap_or(1)));
                    if daylight {
                        z.daylight = value;
                    } else {
                        z.standard = value;
                    }
                }
            }
            _ => {}
        }
    }
    zones
}

/// The lines of the VTIMEZONE block for `id`.
fn zone_block(lines: &[Line], id: &str) -> Option<Vec<String>> {
    let mut block: Option<Vec<String>> = None;
    for line in lines {
        let upper = line.value.to_ascii_uppercase();
        if line.name == "BEGIN" && upper == "VTIMEZONE" {
            block = Some(vec![line.raw.clone()]);
            continue;
        }
        let Some(b) = &mut block else { continue };
        b.push(line.raw.clone());
        if line.name == "END" && upper == "VTIMEZONE" {
            let is_it = lines
                .iter()
                .any(|l| l.name == "TZID" && l.value == id && b.contains(&l.raw));
            if is_it {
                return block;
            }
            block = None;
        }
    }
    None
}

/// `+0530` or `-0800` (seconds east of UTC).
fn offset_seconds(s: &str) -> Option<i32> {
    let s = s.trim();
    let (sign, digits) = match s.chars().next()? {
        '+' => (1, &s[1..]),
        '-' => (-1, &s[1..]),
        _ => (1, s),
    };
    let hours: i32 = digits.get(..2)?.parse().ok()?;
    let minutes: i32 = digits.get(2..4)?.parse().ok()?;
    Some(sign * (hours * 3600 + minutes * 60))
}

fn time(line: &Line, zones: &[Zone]) -> Option<When> {
    let value = line.value.trim();
    if line
        .param("VALUE")
        .is_some_and(|v| v.eq_ignore_ascii_case("DATE"))
        || value.len() == 8
    {
        return NaiveDate::parse_from_str(value, "%Y%m%d")
            .ok()
            .map(When::Day);
    }
    if let Some(utc) = value.strip_suffix('Z') {
        let t = NaiveDateTime::parse_from_str(utc, "%Y%m%dT%H%M%S").ok()?;
        return Some(When::At(Utc.from_utc_datetime(&t)));
    }
    let t = NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S").ok()?;
    let zoned = line
        .param("TZID")
        .and_then(|id| zones.iter().find(|z| z.id == id))
        .and_then(|z| z.offset(t))
        .and_then(|offset| offset.from_local_datetime(&t).single());
    Some(match zoned {
        Some(at) => When::At(at.with_timezone(&Utc)),
        None => When::Unzoned(t),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const INVITE: &str = "BEGIN:VCALENDAR\r
PRODID:-//Google Inc//Google Calendar 70.9054//EN\r
VERSION:2.0\r
METHOD:REQUEST\r
BEGIN:VTIMEZONE\r
TZID:Asia/Kolkata\r
BEGIN:STANDARD\r
TZOFFSETFROM:+0530\r
TZOFFSETTO:+0530\r
TZNAME:IST\r
DTSTART:19700101T000000\r
END:STANDARD\r
END:VTIMEZONE\r
BEGIN:VEVENT\r
DTSTART;TZID=Asia/Kolkata:20261202T100000\r
DTEND;TZID=Asia/Kolkata:20261202T110000\r
DTSTAMP:20261201T120000Z\r
ORGANIZER;CN=Ada Lovelace:mailto:ada@example.org\r
UID:abc123@google.com\r
ATTENDEE;CUTYPE=INDIVIDUAL;ROLE=REQ-PARTICIPANT;PARTSTAT=NEEDS-ACTION;CN=Bob\r
  Builder;X-NUM-GUESTS=0:mailto:bob@example.org\r
SEQUENCE:2\r
SUMMARY:Design review\\, round 2\r
LOCATION:Room 4\r
BEGIN:VALARM\r
SUMMARY:Alarm\r
END:VALARM\r
END:VEVENT\r
END:VCALENDAR\r
";

    #[test]
    fn reads_an_invitation() {
        let i = Invite::parse(INVITE).unwrap();
        assert_eq!(i.method, Method::Request);
        assert_eq!(i.uid, "abc123@google.com");
        assert_eq!(i.sequence, 2);
        assert_eq!(i.summary, "Design review, round 2");
        assert_eq!(i.location.as_deref(), Some("Room 4"));
        assert_eq!(i.organizer.as_ref().unwrap().email, "ada@example.org");
        assert_eq!(
            i.organizer.as_ref().unwrap().name.as_deref(),
            Some("Ada Lovelace")
        );
        let bob = i.attendee(&["BOB@example.org".into()]).unwrap();
        assert_eq!(bob.address.name.as_deref(), Some("Bob Builder"));
        assert_eq!(bob.status, PartStat::NeedsAction);
        // 10:00 in India is 04:30 UTC.
        assert_eq!(
            i.start,
            Some(When::At(
                Utc.with_ymd_and_hms(2026, 12, 2, 4, 30, 0).unwrap()
            ))
        );
    }

    #[test]
    fn replies_with_the_answer() {
        let i = Invite::parse(INVITE).unwrap();
        let me = Address {
            name: Some("Bob Builder".into()),
            email: "bob@example.org".into(),
        };
        let reply = i.reply(&me, PartStat::Accepted);
        assert!(reply.contains("METHOD:REPLY\r\n"));
        assert!(reply.contains("UID:abc123@google.com\r\n"));
        assert!(reply.contains("SEQUENCE:2\r\n"));
        assert!(
            reply.contains("ATTENDEE;PARTSTAT=ACCEPTED;CN=\"Bob Builder\":mailto:bob@example.org")
        );
        assert!(reply.contains("DTSTART;TZID=Asia/Kolkata:20261202T100000\r\n"));
        assert!(reply.contains("BEGIN:VTIMEZONE\r\nTZID:Asia/Kolkata"));
        assert!(reply.lines().all(|l| l.len() <= 76), "lines are folded");
        // The reply reads back.
        let back = Invite::parse(&reply).unwrap();
        assert_eq!(back.method, Method::Reply);
        assert_eq!(back.attendees[0].status, PartStat::Accepted);
    }

    #[test]
    fn utc_all_day_and_summer_time() {
        let utc = Invite::parse(
            "BEGIN:VEVENT\nUID:1\nDTSTART:20260101T090000Z\nDTEND;VALUE=DATE:20260102\nEND:VEVENT\n",
        )
        .unwrap();
        assert_eq!(
            utc.start,
            Some(When::At(Utc.with_ymd_and_hms(2026, 1, 1, 9, 0, 0).unwrap()))
        );
        assert_eq!(
            utc.end,
            Some(When::Day(NaiveDate::from_ymd_opt(2026, 1, 2).unwrap()))
        );
        let zone = "BEGIN:VTIMEZONE\nTZID:Berlin\nBEGIN:DAYLIGHT\nTZOFFSETTO:+0200\nDTSTART:19700329T020000\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\nEND:DAYLIGHT\nBEGIN:STANDARD\nTZOFFSETTO:+0100\nDTSTART:19701025T030000\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\nEND:STANDARD\nEND:VTIMEZONE\n";
        let summer = Invite::parse(&format!(
            "{zone}BEGIN:VEVENT\nUID:2\nDTSTART;TZID=Berlin:20260701T120000\nEND:VEVENT\n"
        ))
        .unwrap();
        assert_eq!(
            summer.start,
            Some(When::At(
                Utc.with_ymd_and_hms(2026, 7, 1, 10, 0, 0).unwrap()
            ))
        );
        let winter = Invite::parse(&format!(
            "{zone}BEGIN:VEVENT\nUID:3\nDTSTART;TZID=Berlin:20261201T120000\nEND:VEVENT\n"
        ))
        .unwrap();
        assert_eq!(
            winter.start,
            Some(When::At(
                Utc.with_ymd_and_hms(2026, 12, 1, 11, 0, 0).unwrap()
            ))
        );
        // An unknown zone keeps the time as written.
        let unknown =
            Invite::parse("BEGIN:VEVENT\nUID:4\nDTSTART;TZID=Mars:20261201T120000\nEND:VEVENT\n")
                .unwrap();
        assert!(matches!(unknown.start, Some(When::Unzoned(_))));
        assert!(Invite::parse("BEGIN:VCALENDAR\nEND:VCALENDAR\n").is_none());
    }
}
