// SPDX-License-Identifier: GPL-3.0-only

//! Keyboard shortcuts: one table drives both the key handling and the
//! shortcuts help, so they cannot drift apart.

use cosmic::iced::keyboard::{Key, Modifiers, key::Named};

use crate::fl;

/// What a shortcut does.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Shortcut {
    Compose,
    Reply,
    ReplyAll,
    Forward,
    Archive,
    Delete,
    Junk,
    MoveToInbox,
    Star,
    ToggleRead,
    CopySender,
    Next,
    Previous,
    Search,
    Refresh,
    SelectAll,
    /// Copies text selected in a message.
    Copy,
    /// The n-th combined folder (Inbox, Sent, Archive, Junk, Trash, Drafts).
    Folder(u8),
    CloseMessage,
    Settings,
    Help,
    Quit,
    // While writing.
    Send,
    SaveDraft,
    Attach,
    Discard,
}

/// Modifier keys a binding needs. Shift is ignored for `None`, so keys
/// typed with it (`#`, `!`, `?`) work on every layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mods {
    None,
    Ctrl,
    CtrlShift,
    Alt,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum K {
    Char(&'static str),
    Named(Named),
}

#[derive(Debug, Clone, Copy)]
struct Binding {
    mods: Mods,
    key: K,
    shortcut: Shortcut,
}

const fn b(mods: Mods, key: K, shortcut: Shortcut) -> Binding {
    Binding {
        mods,
        key,
        shortcut,
    }
}

use K::{Char, Named as N};
use Mods::{Alt, Ctrl, CtrlShift, None as Plain};

/// Every binding, in the order the help lists them.
const BINDINGS: &[Binding] = &[
    b(Plain, Char("c"), Shortcut::Compose),
    b(Ctrl, Char("n"), Shortcut::Compose),
    b(Plain, Char("r"), Shortcut::Reply),
    b(Plain, Char("a"), Shortcut::ReplyAll),
    b(Plain, Char("f"), Shortcut::Forward),
    b(Plain, Char("e"), Shortcut::Archive),
    b(Plain, Char("#"), Shortcut::Delete),
    b(Plain, N(Named::Delete), Shortcut::Delete),
    b(Plain, Char("!"), Shortcut::Junk),
    b(CtrlShift, Char("i"), Shortcut::MoveToInbox),
    b(Plain, Char("s"), Shortcut::Star),
    b(Plain, Char("u"), Shortcut::ToggleRead),
    b(CtrlShift, Char("c"), Shortcut::CopySender),
    b(Plain, Char("j"), Shortcut::Next),
    b(Plain, N(Named::ArrowDown), Shortcut::Next),
    b(Plain, Char("k"), Shortcut::Previous),
    b(Plain, N(Named::ArrowUp), Shortcut::Previous),
    b(Plain, Char("/"), Shortcut::Search),
    b(Ctrl, Char("f"), Shortcut::Search),
    b(Plain, N(Named::F5), Shortcut::Refresh),
    b(Ctrl, Char("r"), Shortcut::Refresh),
    b(Ctrl, Char("a"), Shortcut::SelectAll),
    b(Ctrl, Char("c"), Shortcut::Copy),
    b(Alt, Char("1"), Shortcut::Folder(1)),
    b(Alt, Char("2"), Shortcut::Folder(2)),
    b(Alt, Char("3"), Shortcut::Folder(3)),
    b(Alt, Char("4"), Shortcut::Folder(4)),
    b(Alt, Char("5"), Shortcut::Folder(5)),
    b(Alt, Char("6"), Shortcut::Folder(6)),
    b(Ctrl, Char("w"), Shortcut::CloseMessage),
    b(Ctrl, Char(","), Shortcut::Settings),
    b(Plain, Char("?"), Shortcut::Help),
    b(Ctrl, Char("q"), Shortcut::Quit),
    b(Ctrl, N(Named::Enter), Shortcut::Send),
    b(Ctrl, Char("s"), Shortcut::SaveDraft),
    b(CtrlShift, Char("a"), Shortcut::Attach),
    b(CtrlShift, N(Named::Delete), Shortcut::Discard),
];

impl Shortcut {
    /// Works while a text field has the keyboard (typing a message or a
    /// search). Plain keys never do; Ctrl+A selects text there.
    fn while_typing(self, mods: Mods) -> bool {
        mods != Plain && !matches!(self, Shortcut::SelectAll | Shortcut::Copy)
    }

    fn describe(self) -> String {
        match self {
            Self::Compose => fl!("new-message"),
            Self::Reply => fl!("reply"),
            Self::ReplyAll => fl!("reply-all"),
            Self::Forward => fl!("forward"),
            Self::Archive => fl!("archive"),
            Self::Delete => fl!("delete"),
            Self::Junk => fl!("junk"),
            Self::MoveToInbox => fl!("shortcut-move-to-inbox"),
            Self::Star => fl!("flag"),
            Self::ToggleRead => fl!("mark-unread"),
            Self::CopySender => fl!("menu-copy-address"),
            Self::Next => fl!("next"),
            Self::Previous => fl!("previous"),
            Self::Search => fl!("search-placeholder"),
            Self::Refresh => fl!("refresh"),
            Self::SelectAll => fl!("select-all"),
            Self::Copy => fl!("copy-selection"),
            Self::Folder(_) => fl!("shortcut-folders"),
            Self::CloseMessage => fl!("shortcut-close-message"),
            Self::Settings => fl!("settings"),
            Self::Help => fl!("keyboard-shortcuts"),
            Self::Quit => fl!("quit"),
            Self::Send => fl!("send"),
            Self::SaveDraft => fl!("save-draft"),
            Self::Attach => fl!("attach-files"),
            Self::Discard => fl!("discard"),
        }
    }

    /// Only while writing a message.
    pub fn composing(self) -> bool {
        matches!(
            self,
            Self::Send | Self::SaveDraft | Self::Attach | Self::Discard
        )
    }
}

fn mods_of(m: Modifiers) -> Option<Mods> {
    match (m.control(), m.shift(), m.alt(), m.logo()) {
        (_, _, _, true) => None,
        (false, _, false, false) => Some(Plain),
        (true, false, false, false) => Some(Ctrl),
        (true, true, false, false) => Some(CtrlShift),
        (false, false, true, false) => Some(Alt),
        _ => None,
    }
}

/// The shortcut for a key press; `typing` when a text field took it.
pub fn shortcut_for(key: &Key, modifiers: Modifiers, typing: bool) -> Option<Shortcut> {
    let mods = mods_of(modifiers)?;
    BINDINGS
        .iter()
        .find(|binding| {
            binding.mods == mods
                && match (binding.key, key) {
                    (Char(c), Key::Character(k)) => k.as_str().eq_ignore_ascii_case(c),
                    (N(n), Key::Named(k)) => n == *k,
                    _ => false,
                }
        })
        .map(|binding| binding.shortcut)
        .filter(|s| !typing || s.while_typing(mods))
}

fn key_label(binding: &Binding) -> String {
    let key = match binding.key {
        Char(c) => c.to_uppercase(),
        N(Named::Delete) => "Delete".into(),
        N(Named::ArrowDown) => "↓".into(),
        N(Named::ArrowUp) => "↑".into(),
        N(Named::Enter) => "Enter".into(),
        N(Named::F5) => "F5".into(),
        N(other) => format!("{other:?}"),
    };
    let key = if binding.mods == Plain {
        key.to_lowercase()
    } else {
        key
    };
    match binding.mods {
        Plain => key,
        Ctrl => format!("Ctrl+{key}"),
        CtrlShift => format!("Ctrl+Shift+{key}"),
        Alt => format!("Alt+{key}"),
    }
}

/// Help rows: the keys for an action, and what it does.
pub type HelpRows = Vec<(String, String)>;

/// The help's rows; the second list is for the composer.
pub fn help_rows() -> (HelpRows, HelpRows) {
    let mut mail: Vec<(Shortcut, Vec<String>)> = Vec::new();
    for binding in BINDINGS {
        // Alt+1…6 are one row.
        let shortcut = match binding.shortcut {
            Shortcut::Folder(_) => Shortcut::Folder(0),
            s => s,
        };
        let label = key_label(binding);
        match mail.iter_mut().find(|(s, _)| *s == shortcut) {
            Some((_, keys)) => keys.push(label),
            None => mail.push((shortcut, vec![label])),
        }
    }
    let row = |(s, keys): (Shortcut, Vec<String>)| {
        let keys = if s == Shortcut::Folder(0) {
            "Alt+1…6".to_owned()
        } else {
            keys.join(", ")
        };
        (keys, s.describe())
    };
    let (composer, mail): (Vec<_>, Vec<_>) = mail.into_iter().partition(|(s, _)| s.composing());
    (
        mail.into_iter().map(row).collect(),
        composer.into_iter().map(row).collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_are_unique() {
        for (i, a) in BINDINGS.iter().enumerate() {
            for other in &BINDINGS[i + 1..] {
                assert!(
                    !(a.mods == other.mods && a.key == other.key),
                    "{:?} is bound twice",
                    a.key
                );
            }
        }
    }

    #[test]
    fn keys_map_to_shortcuts() {
        let ch = |c: &str| Key::Character(c.into());
        assert_eq!(
            shortcut_for(&ch("r"), Modifiers::empty(), false),
            Some(Shortcut::Reply)
        );
        // Plain keys do nothing while typing.
        assert_eq!(shortcut_for(&ch("r"), Modifiers::empty(), true), None);
        assert_eq!(
            shortcut_for(&ch("R"), Modifiers::CTRL, true),
            Some(Shortcut::Refresh)
        );
        assert_eq!(
            shortcut_for(&ch("A"), Modifiers::CTRL | Modifiers::SHIFT, true),
            Some(Shortcut::Attach)
        );
        // Ctrl+A selects text in a field, the list elsewhere.
        assert_eq!(shortcut_for(&ch("a"), Modifiers::CTRL, true), None);
        assert_eq!(
            shortcut_for(&ch("a"), Modifiers::CTRL, false),
            Some(Shortcut::SelectAll)
        );
        assert_eq!(
            shortcut_for(&ch("3"), Modifiers::ALT, false),
            Some(Shortcut::Folder(3))
        );
        // `#` needs Shift on most layouts.
        assert_eq!(
            shortcut_for(&ch("#"), Modifiers::SHIFT, false),
            Some(Shortcut::Delete)
        );
        assert_eq!(shortcut_for(&ch("r"), Modifiers::LOGO, false), None);
    }

    #[test]
    fn help_lists_every_action() {
        let (mail, composer) = help_rows();
        assert!(mail.iter().any(|(k, _)| k == "c, Ctrl+N"));
        assert!(mail.iter().any(|(k, _)| k == "Alt+1…6"));
        assert!(composer.iter().any(|(k, _)| k == "Ctrl+S"));
    }
}
