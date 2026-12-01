//! Search queries: words and `"phrases"` plus operators, the same for the
//! local cache and the server.
//!
//! | Operator | Matches |
//! | --- | --- |
//! | `from:ada` `to:bob` `cc:` `subject:report` | that header (`to:` includes Cc) |
//! | `has:attachment` | messages with files |
//! | `is:unread` `is:read` `is:starred` | flags (`is:flagged` = starred) |
//! | `before:2024-05-01` `after:2024-04-01` | sent before / on or after a day (`/` works too) |
//! | `in:inbox` `in:sent` `in:jira` | a folder, by role or name |
//! | `-word` | messages without the word |
//!
//! Values may be quoted: `from:"Ada Lovelace"`. Anything not understood is
//! searched for as text.

use chrono::{DateTime, Local, NaiveDate, TimeZone, Utc};

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Query {
    pub words: Vec<String>,
    pub without: Vec<String>,
    pub from: Vec<String>,
    pub to: Vec<String>,
    pub cc: Vec<String>,
    pub subject: Vec<String>,
    pub has_attachment: bool,
    pub unread: Option<bool>,
    pub starred: bool,
    /// Messages sent before the start of this day.
    pub before: Option<NaiveDate>,
    /// Messages sent on or after this day.
    pub after: Option<NaiveDate>,
    /// `in:` folder names or roles, lowercase.
    pub folder: Option<String>,
}

impl Query {
    pub fn parse(input: &str) -> Self {
        let mut q = Self::default();
        for token in tokens(input) {
            let (negated, token) = match token.strip_prefix('-') {
                Some(rest) if !rest.is_empty() => (true, rest.to_owned()),
                _ => (false, token),
            };
            let (key, value) = match token.split_once(':') {
                Some((k, v)) if !v.is_empty() => (k.to_ascii_lowercase(), unquote(v)),
                _ => (String::new(), unquote(&token)),
            };
            if negated {
                // Text is excluded (`-from:x` excludes the text "x").
                q.without.push(value);
                continue;
            }
            let lower = value.to_ascii_lowercase();
            match key.as_str() {
                "from" => q.from.push(value),
                "to" => q.to.push(value),
                "cc" => q.cc.push(value),
                "subject" => q.subject.push(value),
                "has" if matches!(lower.as_str(), "attachment" | "attachments") => {
                    q.has_attachment = true;
                }
                "is" if lower == "unread" => q.unread = Some(true),
                "is" if lower == "read" => q.unread = Some(false),
                "is" if matches!(lower.as_str(), "starred" | "flagged") => q.starred = true,
                "before" if date(&value).is_some() => q.before = date(&value),
                "after" | "since" if date(&value).is_some() => q.after = date(&value),
                "in" => q.folder = Some(lower),
                "" => q.words.push(value),
                // Unknown operator: search for it as typed.
                _ => q.words.push(token),
            }
        }
        q
    }

    /// Nothing to search for.
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Start of `before:`'s day, as a timestamp.
    pub fn before_ts(&self) -> Option<i64> {
        self.before.map(day_start)
    }

    pub fn after_ts(&self) -> Option<i64> {
        self.after.map(day_start)
    }

    /// IMAP SEARCH criteria (RFC 3501), or `None` when nothing could be
    /// asked of the server. `gmail` adds Gmail's own search for what IMAP
    /// lacks (attachments).
    pub fn imap_criteria(&self, gmail: bool) -> Option<String> {
        let mut parts: Vec<String> = Vec::new();
        for w in &self.words {
            parts.push(format!("TEXT {}", imap_string(w)));
        }
        for w in &self.without {
            parts.push(format!("NOT TEXT {}", imap_string(w)));
        }
        for v in &self.from {
            parts.push(format!("FROM {}", imap_string(v)));
        }
        for v in &self.to {
            let v = imap_string(v);
            parts.push(format!("OR TO {v} CC {v}"));
        }
        for v in &self.cc {
            parts.push(format!("CC {}", imap_string(v)));
        }
        for v in &self.subject {
            parts.push(format!("SUBJECT {}", imap_string(v)));
        }
        match self.unread {
            Some(true) => parts.push("UNSEEN".into()),
            Some(false) => parts.push("SEEN".into()),
            None => {}
        }
        if self.starred {
            parts.push("FLAGGED".into());
        }
        if let Some(d) = self.before {
            parts.push(format!("BEFORE {}", d.format("%-d-%b-%Y")));
        }
        if let Some(d) = self.after {
            parts.push(format!("SINCE {}", d.format("%-d-%b-%Y")));
        }
        if self.has_attachment && gmail {
            parts.push("X-GM-RAW \"has:attachment\"".into());
        }
        // Flags or dates alone would download whole folders.
        let narrows = !self.words.is_empty()
            || !self.from.is_empty()
            || !self.to.is_empty()
            || !self.cc.is_empty()
            || !self.subject.is_empty()
            || (self.has_attachment && gmail);
        narrows.then(|| parts.join(" "))
    }
}

/// Splits on spaces outside double quotes.
fn tokens(input: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for c in input.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                current.push(c);
            }
            c if c.is_whitespace() && !quoted => {
                if !current.is_empty() {
                    out.push(std::mem::take(&mut current));
                }
            }
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        out.push(current);
    }
    out
}

fn unquote(s: &str) -> String {
    s.trim_matches('"').to_owned()
}

fn date(s: &str) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(s, "%Y-%m-%d")
        .or_else(|_| NaiveDate::parse_from_str(s, "%Y/%m/%d"))
        .ok()
}

/// Local midnight of `day`, as a Unix timestamp.
fn day_start(day: NaiveDate) -> i64 {
    let midnight = day.and_hms_opt(0, 0, 0).expect("midnight exists");
    Local
        .from_local_datetime(&midnight)
        .earliest()
        .map(|t| t.with_timezone(&Utc))
        .unwrap_or_else(|| DateTime::<Utc>::from_naive_utc_and_offset(midnight, Utc))
        .timestamp()
}

/// An IMAP quoted string. Quotes and backslashes are dropped rather than
/// escaped: some servers mishandle escapes.
fn imap_string(s: &str) -> String {
    format!("\"{}\"", s.replace(['"', '\\'], ""))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn operators_and_words() {
        let q = Query::parse(
            r#"report from:"Ada Lovelace" to:bob has:attachment is:unread before:2024-05-01 after:2024/04/01 in:JIRA -draft "exact phrase" foo:bar"#,
        );
        assert_eq!(q.words, ["report", "exact phrase", "foo:bar"]);
        assert_eq!(q.from, ["Ada Lovelace"]);
        assert_eq!(q.to, ["bob"]);
        assert!(q.has_attachment);
        assert_eq!(q.unread, Some(true));
        assert_eq!(q.before, NaiveDate::from_ymd_opt(2024, 5, 1));
        assert_eq!(q.after, NaiveDate::from_ymd_opt(2024, 4, 1));
        assert_eq!(q.folder.as_deref(), Some("jira"));
        assert_eq!(q.without, ["draft"]);
    }

    #[test]
    fn imap_criteria() {
        let q = Query::parse("from:ada is:starred after:2024-04-01 report");
        assert_eq!(
            q.imap_criteria(false).unwrap(),
            r#"TEXT "report" FROM "ada" FLAGGED SINCE 1-Apr-2024"#
        );
        // Flags alone are not sent to the server.
        assert_eq!(Query::parse("is:unread").imap_criteria(false), None);
        assert!(Query::parse("has:attachment").imap_criteria(true).is_some());
        assert!(Query::parse("").is_empty());
    }
}
