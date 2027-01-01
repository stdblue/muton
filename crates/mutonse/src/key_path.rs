//! Object keys inside dotted memory paths.
//!
//! Objects are stored flat (`o.meta.n`), so a key that contains `.`, is empty, or would break
//! the line format of `MUTON_TEXT_V1` cannot be used as a path segment as it is. Such a key
//! (they come from JSON, e.g. `"lodash.merge"` or `""`) is stored with the offending characters
//! written as `ESC <hex code point> ;`. Ordinary keys are stored unchanged.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::ops::Bound;

use crate::value::Value;

const ESC: char = '\u{1}';

/// Path segment that stores `key`. Different keys always give different segments.
pub fn encode_key(key: &str) -> Cow<'_, str> {
    let special = |c: char| matches!(c, '.' | '=' | '\n' | '\r' | ESC);
    // The text format trims each line.
    let edge_space = key.starts_with(char::is_whitespace) || key.ends_with(char::is_whitespace);
    if key.is_empty() {
        return Cow::Owned(format!("{ESC};"));
    }
    if !edge_space && !key.contains(special) {
        return Cow::Borrowed(key);
    }
    let mut out = String::with_capacity(key.len() + 8);
    for c in key.chars() {
        if special(c) || (edge_space && c.is_whitespace()) {
            out.push_str(&format!("{ESC}{:x};", c as u32));
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// Inverse of `encode_key`. Also accepts a whole relative path: the separators stay dots.
pub fn decode_key(segment: &str) -> Cow<'_, str> {
    if !segment.contains(ESC) {
        return Cow::Borrowed(segment);
    }
    let mut out = String::with_capacity(segment.len());
    let mut rest = segment;
    while let Some(at) = rest.find(ESC) {
        out.push_str(&rest[..at]);
        rest = &rest[at + 1..];
        let code = rest.split_once(';').and_then(|(hex, tail)| {
            let ch = match hex {
                "" => None,
                _ => Some(u32::from_str_radix(hex, 16).ok().and_then(char::from_u32)?),
            };
            Some((ch, tail))
        });
        match code {
            Some((ch, tail)) => {
                out.extend(ch);
                rest = tail;
            }
            // Not written by `encode_key`: keep it as it is.
            None => out.push(ESC),
        }
    }
    out.push_str(rest);
    Cow::Owned(out)
}

/// Path for people to read: a segment that had to be escaped is shown in quotes.
pub fn display_path(path: &str) -> Cow<'_, str> {
    if !path.contains(ESC) {
        return Cow::Borrowed(path);
    }
    let shown: Vec<String> = path
        .split('.')
        .map(|seg| match decode_key(seg) {
            Cow::Borrowed(s) => s.to_string(),
            Cow::Owned(s) => format!("{s:?}"),
        })
        .collect();
    Cow::Owned(shown.join("."))
}

/// Path that `base[key]` means: the member whose key is exactly `key` if there is one,
/// then a nested member (`o["a.b"]` for `o.a.b`), then any member that `:keys` lists as `key`.
pub fn resolve_key(memory: &BTreeMap<String, Value>, base: &str, key: &str) -> String {
    let exact = format!("{base}.{}", encode_key(key));
    if !key.contains('.') {
        return exact;
    }
    let inside = format!("{exact}.");
    let exact_exists = memory.contains_key(&exact)
        || memory
            .range::<str, _>((Bound::Included(inside.as_str()), Bound::Unbounded))
            .next()
            .is_some_and(|(k, _)| k.starts_with(&inside));
    if exact_exists {
        return exact;
    }
    let nested = format!("{base}.{key}");
    if memory.contains_key(&nested) {
        return nested;
    }
    let under = format!("{base}.");
    memory
        .range::<str, _>((Bound::Included(under.as_str()), Bound::Unbounded))
        .map(|(k, _)| k)
        .take_while(|k| k.starts_with(&under))
        .find(|k| k.contains(ESC) && decode_key(&k[under.len()..]) == key)
        .cloned()
        .unwrap_or(nested)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_round_trip_and_stay_distinct() {
        let keys = [
            "", ".", "..", "a.b", "a", "k=v", "x\ny", " lead", "trail ", "a b", "\u{1}", "\u{1};",
            "\u{1}2e;", "日本語.キー",
        ];
        let mut seen = std::collections::BTreeSet::new();
        for k in keys {
            let enc = encode_key(k);
            assert_eq!(decode_key(&enc), k);
            assert!(!enc.is_empty() && !enc.contains(['.', '=', '\n']));
            assert_eq!(enc.trim(), enc);
            assert!(seen.insert(enc.into_owned()), "{k:?}");
        }
        assert_eq!(encode_key("a b"), "a b");
        assert_eq!(display_path("o.a\u{1}2e;b.c"), "o.\"a.b\".c");
    }
}
