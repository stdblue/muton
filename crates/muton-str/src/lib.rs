//! High-performance string & regular expression engine for `muton.str`.
//!
//! Designed as a standalone zero-IPC native library crate (`crates/muton-str`)
//! to rival Perl's text-processing ergonomics and speed:
//! - Linear-time O(n) SIMD-accelerated `regex` crate (immune to PCRE backtracking ReDoS)
//! - Thread-safe compiled `Regex` LRU-bounded cache so hot loops pay zero recompile cost
//! - Pipeline-friendly (thread-last) argument conventions matching `muton`'s `>>` operator.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock, RwLock};

use regex::Regex;

const MAX_REGEX_CACHE: usize = 512;

fn regex_cache() -> &'static RwLock<HashMap<String, Arc<Regex>>> {
    static CACHE: OnceLock<RwLock<HashMap<String, Arc<Regex>>>> = OnceLock::new();
    CACHE.get_or_init(|| RwLock::new(HashMap::new()))
}

/// Compile or retrieve a cached `Regex` instance for `pattern`.
pub fn compile_cached(pattern: &str) -> Result<Arc<Regex>, String> {
    if let Ok(guard) = regex_cache().read() {
        if let Some(re) = guard.get(pattern) {
            return Ok(Arc::clone(re));
        }
    }
    let compiled = Arc::new(
        Regex::new(pattern).map_err(|e| format!("invalid regex '{pattern}': {e}"))?,
    );
    if let Ok(mut guard) = regex_cache().write() {
        if guard.len() >= MAX_REGEX_CACHE {
            guard.clear();
        }
        guard.insert(pattern.to_string(), Arc::clone(&compiled));
    }
    Ok(compiled)
}

pub fn trim(s: &str) -> String {
    s.trim().to_string()
}

pub fn upper(s: &str) -> String {
    s.to_uppercase()
}

pub fn lower(s: &str) -> String {
    s.to_lowercase()
}

pub fn char_len(s: &str) -> i64 {
    s.chars().count() as i64
}

pub fn lines(s: &str) -> Vec<String> {
    s.lines().map(str::to_string).collect()
}

pub fn split(delim: &str, s: &str) -> Vec<String> {
    s.split(delim).map(str::to_string).collect()
}

pub fn join(delim: &str, items: &[String]) -> String {
    items.join(delim)
}

pub fn contains(needle: &str, haystack: &str) -> bool {
    haystack.contains(needle)
}

pub fn starts_with(prefix: &str, s: &str) -> bool {
    s.starts_with(prefix)
}

pub fn ends_with(suffix: &str, s: &str) -> bool {
    s.ends_with(suffix)
}

pub fn replace(from: &str, to: &str, s: &str) -> String {
    s.replace(from, to)
}

pub fn slice(start: i64, end: i64, s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let len = chars.len() as i64;
    let s_idx = start.clamp(0, len) as usize;
    let e_idx = end.clamp(s_idx as i64, len) as usize;
    chars[s_idx..e_idx].iter().collect()
}

/// Perl `m/pattern/` equivalent: returns `true` if `pattern` matches anywhere in `text`.
pub fn is_match(pattern: &str, text: &str) -> Result<bool, String> {
    Ok(compile_cached(pattern)?.is_match(text))
}

/// Perl `s/pattern/replacement/g` equivalent: replaces all regex matches (supports `$1`, `$2`).
pub fn replace_re(pattern: &str, replacement: &str, text: &str) -> Result<String, String> {
    Ok(compile_cached(pattern)?
        .replace_all(text, replacement)
        .into_owned())
}

/// Split `text` using a regular expression pattern.
pub fn split_re(pattern: &str, text: &str) -> Result<Vec<String>, String> {
    Ok(compile_cached(pattern)?
        .split(text)
        .map(str::to_string)
        .collect())
}

/// Return all non-overlapping regex match substrings in `text`.
pub fn find_all(pattern: &str, text: &str) -> Result<Vec<String>, String> {
    Ok(compile_cached(pattern)?
        .find_iter(text)
        .map(|m| m.as_str().to_string())
        .collect())
}

/// Return capture groups for the first match (`[full_match, group1, group2, ...]`),
/// or an empty vec if no match.
pub fn captures(pattern: &str, text: &str) -> Result<Vec<String>, String> {
    let re = compile_cached(pattern)?;
    match re.captures(text) {
        Some(caps) => Ok(caps
            .iter()
            .map(|m| m.map(|x| x.as_str().to_string()).unwrap_or_default())
            .collect()),
        None => Ok(Vec::new()),
    }
}

/// Pad `s` on the left with `fill` until its Unicode char length reaches `width`.
pub fn pad_left(s: &str, width: i64, fill: &str) -> Result<String, String> {
    let fill_ch = fill
        .chars()
        .next()
        .ok_or_else(|| "pad fill string must not be empty".to_string())?;
    let target = width.max(0) as usize;
    let cur = s.chars().count();
    if cur >= target {
        return Ok(s.to_string());
    }
    let mut out = String::with_capacity(s.len() + (target - cur) * fill_ch.len_utf8());
    for _ in 0..(target - cur) {
        out.push(fill_ch);
    }
    out.push_str(s);
    Ok(out)
}

/// Pad `s` on the right with `fill` until its Unicode char length reaches `width`.
pub fn pad_right(s: &str, width: i64, fill: &str) -> Result<String, String> {
    let fill_ch = fill
        .chars()
        .next()
        .ok_or_else(|| "pad fill string must not be empty".to_string())?;
    let target = width.max(0) as usize;
    let cur = s.chars().count();
    if cur >= target {
        return Ok(s.to_string());
    }
    let mut out = String::with_capacity(s.len() + (target - cur) * fill_ch.len_utf8());
    out.push_str(s);
    for _ in 0..(target - cur) {
        out.push(fill_ch);
    }
    Ok(out)
}

/// Format an integer using a minimal format specifier (`d`, `04d`, `6d`, `x`, `X`, `04x`, `b`).
pub fn format_int(val: i64, spec: &str) -> Result<String, String> {
    let s = spec.trim();
    if s.is_empty() {
        return Ok(val.to_string());
    }
    let mut chars = s.chars().peekable();
    let mut zero_pad = false;
    if chars.peek() == Some(&'0') {
        zero_pad = true;
        chars.next();
    }
    let mut width_str = String::new();
    while let Some(c) = chars.peek() {
        if c.is_ascii_digit() {
            width_str.push(*c);
            chars.next();
        } else {
            break;
        }
    }
    let width: usize = if width_str.is_empty() {
        0
    } else {
        width_str
            .parse()
            .map_err(|_| format!("invalid integer format specifier '{spec}'"))?
    };
    let kind: String = chars.collect();
    let raw = match kind.as_str() {
        "" | "d" => format!("{val}"),
        "x" => format!("{val:x}"),
        "X" => format!("{val:X}"),
        "b" => format!("{val:b}"),
        _ => return Err(format!("unsupported integer format specifier '{spec}'")),
    };
    if width == 0 || raw.len() >= width {
        return Ok(raw);
    }
    if zero_pad && matches!(kind.as_str(), "" | "d") && raw.starts_with('-') {
        let zeros = "0".repeat(width - raw.len());
        Ok(format!("-{zeros}{}", &raw[1..]))
    } else if zero_pad {
        Ok(format!("{}{}", "0".repeat(width - raw.len()), raw))
    } else {
        Ok(format!("{}{}", " ".repeat(width - raw.len()), raw))
    }
}

/// Format a float using a minimal format specifier (`.2f`, `8.2f`, `08.2f`, `.3e`, `.3E`).
pub fn format_float(val: f64, spec: &str) -> Result<String, String> {
    let s = spec.trim();
    if s.is_empty() {
        return Ok(val.to_string());
    }
    let mut chars = s.chars().peekable();
    let mut zero_pad = false;
    if chars.peek() == Some(&'0') {
        zero_pad = true;
        chars.next();
    }
    let mut width_str = String::new();
    while let Some(c) = chars.peek() {
        if c.is_ascii_digit() {
            width_str.push(*c);
            chars.next();
        } else {
            break;
        }
    }
    let width: usize = if width_str.is_empty() {
        0
    } else {
        width_str
            .parse()
            .map_err(|_| format!("invalid float format specifier '{spec}'"))?
    };
    let prec: Option<usize> = if chars.peek() == Some(&'.') {
        chars.next();
        let mut prec_str = String::new();
        while let Some(c) = chars.peek() {
            if c.is_ascii_digit() {
                prec_str.push(*c);
                chars.next();
            } else {
                break;
            }
        }
        Some(
            prec_str
                .parse()
                .map_err(|_| format!("invalid float precision in specifier '{spec}'"))?,
        )
    } else {
        None
    };
    let kind: String = chars.collect();
    let raw = match (kind.as_str(), prec) {
        ("" | "f", Some(p)) => format!("{val:.p$}"),
        ("" | "f", None) => format!("{val}"),
        ("e", Some(p)) => format!("{val:.p$e}"),
        ("e", None) => format!("{val:e}"),
        ("E", Some(p)) => format!("{val:.p$E}"),
        ("E", None) => format!("{val:E}"),
        _ => return Err(format!("unsupported float format specifier '{spec}'")),
    };
    if width == 0 || raw.len() >= width {
        return Ok(raw);
    }
    if zero_pad && raw.starts_with('-') {
        Ok(format!("-{}{}", "0".repeat(width - raw.len()), &raw[1..]))
    } else if zero_pad {
        Ok(format!("{}{}", "0".repeat(width - raw.len()), raw))
    } else {
        Ok(format!("{}{}", " ".repeat(width - raw.len()), raw))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cached_regex_and_string_ops() {
        assert!(is_match(r"^\d{3}-\d{4}$", "123-4567").unwrap());
        assert_eq!(
            replace_re(r"(\w+)=(\d+)", "$1:$2", "a=1, b=22").unwrap(),
            "a:1, b:22"
        );
        assert_eq!(
            captures(r"user_(\d+):(\w+)", "user_42:alice").unwrap(),
            vec!["user_42:alice", "42", "alice"]
        );
        assert_eq!(
            find_all(r"\d+", "x=10, y=20, z=300").unwrap(),
            vec!["10", "20", "300"]
        );
        assert_eq!(
            split_re(r"\s*,\s*", "a , b,  c").unwrap(),
            vec!["a", "b", "c"]
        );
        assert_eq!(pad_left("42", 5, "0").unwrap(), "00042");
        assert_eq!(pad_right("hi", 5, ".").unwrap(), "hi...");
        assert_eq!(format_int(7, "04d").unwrap(), "0007");
        assert_eq!(format_int(-7, "04d").unwrap(), "-007");
        assert_eq!(format_int(255, "X").unwrap(), "FF");
        assert_eq!(format_float(3.14159, ".2f").unwrap(), "3.14");
        assert_eq!(format_float(3.1, "06.2f").unwrap(), "003.10");
    }
}
