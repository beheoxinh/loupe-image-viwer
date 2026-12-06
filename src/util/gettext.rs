// Copyright (c) 2023-2026 Sophie Herold
//
// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.
//
// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
// GNU General Public License for more details.
//
// You should have received a copy of the GNU General Public License
// along with this program.  If not, see <http://www.gnu.org/licenses/>.
//
// SPDX-License-Identifier: GPL-3.0-or-later

use std::fmt::{Display, Write};

pub use gettextrs::gettext;

fn freplace(s: String, args: impl IntoIterator<Item = impl Display>) -> String {
    if !s.contains("{}") {
        return s;
    }

    let mut out = String::with_capacity(s.len());
    let mut rest = s.as_str();
    let mut args = args.into_iter();

    while let Some((before, after)) = rest.split_once("{}") {
        out.push_str(before);
        if let Some(arg) = args.next() {
            let _ = write!(out, "{arg}");
        } else {
            out.push_str("{}");
        }
        rest = after;
    }

    out.push_str(rest);
    out
}

pub fn gettext_f(format: &str, args: impl IntoIterator<Item = impl Display>) -> String {
    let s = ugettext(format);
    freplace(s, args)
}

pub fn ngettext(format: &str, format_plural: &str, n: u32) -> String {
    let s = gettextrs::ngettext(format, format_plural, n);
    freplace(apply_unicode_escapes(&s).unwrap_or(s), [n])
}

/// Same as `gettext` but evaluates unicode escape sequences
pub fn ugettext(msgid: &str) -> String {
    let msg = gettext(msgid);
    apply_unicode_escapes(&msg).unwrap_or(msg)
}

enum State {
    None,
    UnicodeHex,
}

/// Replace unicode escape sequences with the actual `char`
///
/// ```
/// assert_eq!(
///    loupe::util::gettext::apply_unicode_escapes(r"abc \u{03a6} \u{2764} d"),
///    Some("abc \u{03a6} \u{2764} d".into())
/// );
pub fn apply_unicode_escapes(s: impl AsRef<str>) -> Option<String> {
    let mut state = State::None;
    let mut new = String::new();
    let mut hex = String::new();
    let mut char_iter = s.as_ref().chars();
    while let Some(c) = char_iter.next() {
        match state {
            State::None if c == '\\' => {
                let mut lookahead = char_iter.clone();
                if lookahead.next() == Some('u') && lookahead.next() == Some('{') {
                    char_iter = lookahead;
                    state = State::UnicodeHex;
                } else {
                    new.push('\\');
                }
            }
            State::None => new.push(c),
            State::UnicodeHex => {
                if c == '}' {
                    new.push(hex_to_char(&hex)?);
                    hex.clear();
                    state = State::None;
                } else {
                    hex.push(c);
                }
            }
        }
    }

    match state {
        State::None => Some(new),
        State::UnicodeHex => None,
    }
}

/// Convert hex string to char
///
/// ```
/// assert_eq!(loupe::util::gettext::hex_to_char("03a6"), Some('Φ'))
/// ```
pub fn hex_to_char(hex: &str) -> Option<char> {
    let u = u32::from_str_radix(hex, 16).ok()?;
    char::from_u32(u)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unicode_escapes_preserve_non_unicode_backslashes() {
        assert_eq!(
            apply_unicode_escapes(r"abc \u{03a6} \u{2764} d"),
            Some("abc Φ ❤ d".to_string())
        );
        assert_eq!(apply_unicode_escapes(r"\n"), Some(r"\n".to_string()));
        assert_eq!(apply_unicode_escapes(r"\"), Some(r"\".to_string()));
        assert_eq!(apply_unicode_escapes(r"\u"), Some(r"\u".to_string()));
        assert_eq!(apply_unicode_escapes(r"\ux"), Some(r"\ux".to_string()));
        assert_eq!(
            apply_unicode_escapes(r"\a\u{03a6}\u\u{2764}"),
            Some(r"\aΦ\u❤".to_string())
        );
    }

    #[test]
    fn unicode_escapes_unclosed_at_eof_returns_none() {
        assert_eq!(apply_unicode_escapes(r"abc \u{03a6"), None);
        assert_eq!(apply_unicode_escapes(r"\u{"), None);
        assert_eq!(apply_unicode_escapes(r"\u{}"), None);
    }

    #[test]
    fn freplace_does_not_resubstitute_placeholders_in_args() {
        assert_eq!(
            freplace("{} and {}".to_string(), ["foo{}", "bar"]),
            "foo{} and bar"
        );
        assert_eq!(
            freplace("a {} b {} c".to_string(), ["1", "2"]),
            "a 1 b 2 c"
        );
        assert_eq!(freplace("{} and {}".to_string(), ["only"]), "only and {}");
        assert_eq!(
            freplace("no placeholders".to_string(), ["unused"]),
            "no placeholders"
        );
    }
}
