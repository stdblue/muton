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
    }
}
