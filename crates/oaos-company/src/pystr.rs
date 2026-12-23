// SPDX-License-Identifier: BUSL-1.1
// Company edition: see LICENSE-COMPANY at the repository root.
//! Python `str` rules that `editions/company/app/vault.py` relies on, so files and psql output
//! are split, trimmed and parsed the same way (docs/spec/company-vault.md V-03).

/// `str.isspace()`: Unicode White_Space plus the ASCII separators U+001C..U+001F.
pub fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// `str.strip()` without arguments.
pub fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// `str.splitlines()` (no line ends kept). Text-mode reading (universal newlines) followed by
/// `splitlines()` gives the same list, since `\r\n` and `\r` are line breaks here too.
pub fn splitlines(s: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = s.char_indices().peekable();
    while let Some((index, c)) = chars.next() {
        let end = match c {
            '\r' => {
                if let Some(&(_, '\n')) = chars.peek() {
                    chars.next();
                    index + 2
                } else {
                    index + 1
                }
            }
            '\n' | '\u{0b}' | '\u{0c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}'
            | '\u{2029}' => index + c.len_utf8(),
            _ => continue,
        };
        lines.push(&s[start..index]);
        start = end;
    }
    if start < s.len() {
        lines.push(&s[start..]);
    }
    lines
}

/// `str.isdigit()` limited to ASCII digits. Python also accepts other Unicode digits; such a
/// file is rejected here instead (V-03, deliberate).
pub fn is_ascii_digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// `int(s)` for base-10 text: surrounding whitespace, an optional sign and single underscores
/// between digits. Values outside i64 are rejected (Python has no limit; PostgreSQL key
/// versions and counts are integers).
pub fn int(s: &str) -> Result<i64, String> {
    let invalid = || format!("invalid literal for int() with base 10: {}", repr(s));
    let body = strip(s);
    let (negative, digits) = match body.as_bytes().first() {
        Some(b'-') => (true, &body[1..]),
        Some(b'+') => (false, &body[1..]),
        _ => (false, body),
    };
    if digits.is_empty()
        || digits.starts_with('_')
        || digits.ends_with('_')
        || digits.contains("__")
        || !digits.bytes().all(|b| b.is_ascii_digit() || b == b'_')
    {
        return Err(invalid());
    }
    let mut value: i64 = 0;
    for b in digits.bytes().filter(u8::is_ascii_digit) {
        value = value
            .checked_mul(10)
            .and_then(|v| v.checked_add(i64::from(b - b'0')))
            .ok_or_else(invalid)?;
    }
    Ok(if negative { -value } else { value })
}

/// `repr(str)` for messages: single quotes unless the text has a single quote and no double.
pub fn repr(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(s.len() + 2);
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `os.path.dirname` (posixpath) on raw path bytes.
pub fn dirname(path: &[u8]) -> &[u8] {
    let cut = path.iter().rposition(|&b| b == b'/').map_or(0, |i| i + 1);
    let head = &path[..cut];
    if !head.is_empty() && head.iter().any(|&b| b != b'/') {
        let mut end = head.len();
        while end > 0 && head[end - 1] == b'/' {
            end -= 1;
        }
        &head[..end]
    } else {
        head
    }
}

/// `os.path.join(directory, name)` for a plain name.
pub fn join(directory: &[u8], name: &[u8]) -> Vec<u8> {
    let mut out = directory.to_vec();
    if !out.is_empty() && !out.ends_with(b"/") {
        out.push(b'/');
    }
    out.extend_from_slice(name);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splitlines_matches_python() {
        // Expected lists come from Python 3 str.splitlines().
        assert_eq!(splitlines(""), Vec::<&str>::new());
        assert_eq!(splitlines("a\n"), vec!["a"]);
        assert_eq!(splitlines("a\n\nb"), vec!["a", "", "b"]);
        assert_eq!(
            splitlines("a\r\nb\rc\x0bd\x0ce"),
            vec!["a", "b", "c", "d", "e"]
        );
        assert_eq!(
            splitlines("a\x1cb\x1dc\x1ed\x1ff"),
            vec!["a", "b", "c", "d\x1ff"]
        );
        assert_eq!(splitlines("a\u{85}b\u{2028}c\u{2029}"), vec!["a", "b", "c"]);
        assert_eq!(splitlines("a\r\r\nb"), vec!["a", "", "b"]);
    }

    #[test]
    fn strip_and_int_match_python() {
        assert_eq!(strip("\x1c x \u{a0}\t"), "x");
        assert_eq!(int(" 1_0 "), Ok(10));
        assert_eq!(int("+3"), Ok(3));
        assert_eq!(int("-2"), Ok(-2));
        assert_eq!(
            int("x"),
            Err("invalid literal for int() with base 10: 'x'".to_owned())
        );
        for bad in [
            "",
            "_1",
            "1_",
            "1__0",
            "1.0",
            "\u{663}",
            "99999999999999999999",
        ] {
            assert!(int(bad).is_err(), "{bad:?}");
        }
        assert_eq!(repr("it's"), "\"it's\"");
        assert_eq!(repr("a'\"b\n"), "'a\\'\"b\\n'");
    }

    #[test]
    fn dirname_matches_posixpath() {
        for (path, expected) in [
            ("company.env", ""),
            ("/a/b", "/a"),
            ("/a", "/"),
            ("a//b", "a"),
            ("//a", "//"),
            ("a/", "a"),
            ("/", "/"),
        ] {
            assert_eq!(dirname(path.as_bytes()), expected.as_bytes(), "{path}");
        }
        assert_eq!(join(b"", b"x"), b"x");
        assert_eq!(join(b"/", b"x"), b"/x");
        assert_eq!(join(b"/d", b"x"), b"/d/x");
    }
}
