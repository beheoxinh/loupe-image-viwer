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

use std::borrow::Cow;
use std::fmt::{Display, Write};

pub use gettextrs::gettext;

fn freplace(s: String, args: impl IntoIterator<Item = impl Display>) -> String {
    if !s.contains('{') {
        return s;
    }

    let Some((mut before, mut rest)) = s.split_once("{}") else {
        return s;
    };

    let mut out = String::with_capacity(s.len());
    let mut args = args.into_iter();

    loop {
        out.push_str(before);
        if let Some(arg) = args.next() {
            let _ = write!(out, "{arg}");
        } else {
            out.push_str("{}");
        }

        if let Some((next_before, next_rest)) = rest.split_once("{}") {
            before = next_before;
            rest = next_rest;
        } else {
            out.push_str(rest);
            return out;
        }
    }
}

pub fn gettext_f(format: &str, args: impl IntoIterator<Item = impl Display>) -> String {
    let s = ugettext(format);
    freplace(s, args)
}

pub fn ngettext(format: &str, format_plural: &str, n: u32) -> String {
    let s = gettextrs::ngettext(format, format_plural, n);
    freplace(apply_unicode_escapes_owned(s), [n])
}

/// Same as `gettext` but evaluates unicode escape sequences
pub fn ugettext(msgid: &str) -> String {
    let msg = gettext(msgid);
    apply_unicode_escapes_owned(msg)
}

fn apply_unicode_escapes_owned(s: String) -> String {
    match apply_unicode_escapes_cow(&s) {
        Some(Cow::Owned(new)) => new,
        Some(Cow::Borrowed(_)) | None => s,
    }
}

fn apply_unicode_escapes_cow(s: &str) -> Option<Cow<'_, str>> {
    if !s.contains('\\') {
        return Some(Cow::Borrowed(s));
    }

    let Some((mut before, mut after)) = s.split_once(r"\u{") else {
        return Some(Cow::Borrowed(s));
    };

    let mut out = String::with_capacity(s.len());

    loop {
        out.push_str(before);
        let (hex, rest) = after.split_once('}')?;
        out.push(hex_to_char(hex)?);

        if let Some((next_before, next_after)) = rest.split_once(r"\u{") {
            before = next_before;
            after = next_after;
        } else {
            out.push_str(rest);
            return Some(Cow::Owned(out));
        }
    }
}

/// Replace unicode escape sequences with the actual `char`
///
/// ```
/// assert_eq!(
///    loupe::util::gettext::apply_unicode_escapes(r"abc \u{03a6} \u{2764} d"),
///    Some("abc \u{03a6} \u{2764} d".into())
/// );
pub fn apply_unicode_escapes(s: impl AsRef<str>) -> Option<String> {
    apply_unicode_escapes_cow(s.as_ref()).map(Cow::into_owned)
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
        assert_eq!(
            freplace("{single} {braces}".to_string(), ["unused"]),
            "{single} {braces}"
        );
    }

    #[test]
    fn fast_paths_handle_no_backslash_and_escaped_backslash() {
        assert_eq!(
            apply_unicode_escapes("plain text without escapes"),
            Some("plain text without escapes".to_string())
        );
        assert_eq!(
            apply_unicode_escapes(r"\\u{03a6}"),
            Some(r"\Φ".to_string())
        );
        assert_eq!(
            apply_unicode_escapes_owned("no backslash".to_string()),
            "no backslash"
        );
        assert_eq!(
            apply_unicode_escapes_owned(r"\n kept".to_string()),
            r"\n kept"
        );
    }
}
